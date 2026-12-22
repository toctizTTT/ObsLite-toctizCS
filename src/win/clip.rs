//! Video frame & thumbnail decoding via Windows Media Foundation (`IMFSourceReader`).

use std::mem::ManuallyDrop;
use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFMediaType, IMFSourceReader, MF2DBuffer_LockFlags_Read, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFCreateAttributes,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video, MFSTARTUP_FULL, MFShutdown,
    MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface};

struct MfGuard;

impl MfGuard {
    unsafe fn start() -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| format!("MFStartup: {e}"))?;
        }
        Ok(Self)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

fn prop_i64(value: i64) -> PROPVARIANT {
    PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_I8,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { hVal: value },
            }),
        },
    }
}

unsafe fn reader_video_layout(reader: &IMFSourceReader, stream: u32) -> Result<(u32, u32, i32), String> {
    unsafe {
        let current: IMFMediaType = reader.GetCurrentMediaType(stream).map_err(|e| format!("GetCurrentMediaType: {e}"))?;
        let size = current.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|e| format!("MF_MT_FRAME_SIZE: {e}"))?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(width as i32 * 4, |s| s as i32);
        Ok((width, height, stride))
    }
}

fn downscale_bgra_to_rgba(src: &[u8], src_w: u32, src_h: u32, stride: isize, top_ptr_is_bottom: bool, max_width: u32) -> (u32, u32, Vec<u8>) {
    let target_w = src_w.min(max_width.max(32)).max(1);
    let target_h = ((u64::from(src_h) * u64::from(target_w)) / u64::from(src_w.max(1))).max(1) as u32;
    let mut out = vec![0u8; target_w as usize * target_h as usize * 4];
    for ty in 0..target_h {
        let sy = ((u64::from(ty) * u64::from(src_h)) / u64::from(target_h)) as isize;
        let row_idx = if top_ptr_is_bottom { src_h as isize - 1 - sy } else { sy };
        let row_off = (row_idx * stride) as usize;
        for tx in 0..target_w {
            let sx = ((u64::from(tx) * u64::from(src_w)) / u64::from(target_w)) as usize;
            let p = row_off + sx * 4;
            let dst = (ty as usize * target_w as usize + tx as usize) * 4;
            if p + 3 < src.len() {
                out[dst] = src[p + 2];
                out[dst + 1] = src[p + 1];
                out[dst + 2] = src[p];
                out[dst + 3] = 255;
            }
        }
    }
    (target_w, target_h, out)
}

/// Decodes one video frame near `at_ms` from an MP4 file as RGBA8, scaled to at most `max_width`.
pub fn decode_frame_rgba(path: &Path, at_ms: u64, max_width: u32) -> Result<(u32, u32, Vec<u8>), String> {
    unsafe {
        let _guard = MfGuard::start()?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1).map_err(|e| format!("MFCreateAttributes: {e}"))?;
        let attrs = attrs.ok_or_else(|| "MFCreateAttributes returned null".to_owned())?;
        attrs
            .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
            .map_err(|e| format!("enable video processing: {e}"))?;

        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)
            .map_err(|e| format!("open clip with Media Foundation: {e}"))?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

        let wanted = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| format!("SetGUID major: {e}"))?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| format!("SetGUID rgb32: {e}"))?;
        reader
            .SetCurrentMediaType(stream, None, &wanted)
            .map_err(|e| format!("SetCurrentMediaType(RGB32): {e}"))?;

        let (width, height, stride) = reader_video_layout(&reader, stream)?;
        if width == 0 || height == 0 {
            return Err("clip video dimensions are zero".into());
        }

        if at_ms > 0 {
            let pos = prop_i64(i64::try_from(at_ms).unwrap_or(i64::MAX).saturating_mul(10_000));
            let _ = reader.SetCurrentPosition(&GUID::zeroed(), &pos);
        }

        for _ in 0..48 {
            let (mut flags, mut sample) = (0u32, None);
            reader
                .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
                .map_err(|e| format!("ReadSample: {e}"))?;
            if let Some(sample) = sample {
                let buffer = sample.ConvertToContiguousBuffer().map_err(|e| format!("ContiguousBuffer: {e}"))?;
                if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
                    let (mut scan0, mut pitch, mut start, mut length) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
                    two_d
                        .Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut length)
                        .map_err(|e| format!("Lock2DSize: {e}"))?;
                    let slice = std::slice::from_raw_parts(start, length as usize);
                    let top_off = scan0.offset_from(start);
                    let res = if pitch >= 0 && top_off >= 0 && top_off as usize + (pitch as usize) * height as usize <= slice.len() {
                        Some(downscale_bgra_to_rgba(&slice[top_off as usize..], width, height, pitch as isize, false, max_width))
                    } else if pitch < 0 {
                        let abs_pitch = pitch.unsigned_abs() as isize;
                        let bottom_off = top_off - abs_pitch * (height as isize - 1);
                        if bottom_off >= 0 && (top_off as usize) + width as usize * 4 <= slice.len() {
                            Some(downscale_bgra_to_rgba(&slice[bottom_off as usize..], width, height, abs_pitch, true, max_width))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let _ = two_d.Unlock2D();
                    if let Some(frame) = res {
                        return Ok(frame);
                    }
                } else {
                    let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
                    buffer.Lock(&mut data, None, Some(&mut length)).map_err(|e| format!("Lock buffer: {e}"))?;
                    let abs_stride = stride.unsigned_abs().max(width * 4) as usize;
                    let needed = abs_stride * height as usize;
                    let frame = if (length as usize) >= needed {
                        let slice = std::slice::from_raw_parts(data, length as usize);
                        Some(downscale_bgra_to_rgba(slice, width, height, abs_stride as isize, stride < 0, max_width))
                    } else {
                        None
                    };
                    let _ = buffer.Unlock();
                    if let Some(frame) = frame {
                        return Ok(frame);
                    }
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        Err("no decoded video frame available".into())
    }
}
