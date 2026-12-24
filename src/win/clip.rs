//! Video frame, thumbnail & smooth 30 FPS editor decoding via Windows Media Foundation.

use std::mem::ManuallyDrop;
use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFMediaType, IMFSample, IMFSourceReader, MF2DBuffer_LockFlags_Read,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MFMediaType_Video, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface};

/// Scoped Media Foundation initialization for a worker/player thread (start once, shutdown on drop).
pub struct MfSession(super::mf::Media);

impl MfSession {
    pub fn start() -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        super::mf::Media::start()
            .map(Self)
            .map_err(|e| format!("MFStartup: {e}"))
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

fn downscale_bgra_to_rgba(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    stride: isize,
    top_ptr_is_bottom: bool,
    max_width: u32,
    sx_scratch: &mut Vec<usize>,
) -> (u32, u32, Vec<u8>) {
    let target_w = src_w.min(max_width.max(32)).max(1);
    let target_h = ((u64::from(src_h) * u64::from(target_w)) / u64::from(src_w.max(1))).max(1) as u32;
    sx_scratch.clear();
    sx_scratch.extend(
        (0..target_w).map(|tx| (((u64::from(tx) * u64::from(src_w)) / u64::from(target_w)) as usize) * 4),
    );
    let row_bytes = target_w as usize * 4;
    let mut out = vec![0u8; row_bytes * target_h as usize];
    for (ty, dst_row) in out.chunks_exact_mut(row_bytes).enumerate() {
        let sy = ((u64::from(ty as u32) * u64::from(src_h)) / u64::from(target_h)) as isize;
        let row_idx = if top_ptr_is_bottom { src_h as isize - 1 - sy } else { sy };
        let row_off = (row_idx * stride) as usize;
        if row_off + src_w as usize * 4 > src.len() {
            continue;
        }
        let src_row = &src[row_off..];
        for (dst_px, &sx) in dst_row.as_chunks_mut::<4>().0.iter_mut().zip(sx_scratch.iter()) {
            if sx + 3 < src_row.len() {
                dst_px[0] = src_row[sx + 2];
                dst_px[1] = src_row[sx + 1];
                dst_px[2] = src_row[sx];
                dst_px[3] = 255;
            }
        }
    }
    (target_w, target_h, out)
}

unsafe fn extract_sample_rgba(
    sample: &IMFSample,
    width: u32,
    height: u32,
    stride: i32,
    max_width: u32,
    sx_scratch: &mut Vec<usize>,
) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    if width == 0 || height == 0 {
        return Ok(None);
    }
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().map_err(|e| format!("ContiguousBuffer: {e}"))?;
        if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
            let (mut scan0, mut pitch, mut start, mut length) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
            two_d
                .Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut length)
                .map_err(|e| format!("Lock2DSize: {e}"))?;
            let slice = std::slice::from_raw_parts(start, length as usize);
            let top_off = scan0.offset_from(start);
            let res = if pitch >= 0 && top_off >= 0 && top_off as usize + (pitch as usize) * height as usize <= slice.len() {
                Some(downscale_bgra_to_rgba(&slice[top_off as usize..], width, height, pitch as isize, false, max_width, sx_scratch))
            } else if pitch < 0 {
                let abs_pitch = pitch.unsigned_abs() as isize;
                let bottom_off = top_off - abs_pitch * (height as isize - 1);
                if bottom_off >= 0 && (top_off as usize) + width as usize * 4 <= slice.len() {
                    Some(downscale_bgra_to_rgba(&slice[bottom_off as usize..], width, height, abs_pitch, true, max_width, sx_scratch))
                } else {
                    None
                }
            } else {
                None
            };
            let _ = two_d.Unlock2D();
            Ok(res)
        } else {
            let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut data, None, Some(&mut length)).map_err(|e| format!("Lock buffer: {e}"))?;
            let abs_stride = stride.unsigned_abs().max(width * 4) as usize;
            let needed = abs_stride * height as usize;
            let frame = if (length as usize) >= needed {
                let slice = std::slice::from_raw_parts(data, length as usize);
                Some(downscale_bgra_to_rgba(slice, width, height, abs_stride as isize, stride < 0, max_width, sx_scratch))
            } else {
                None
            };
            let _ = buffer.Unlock();
            Ok(frame)
        }
    }
}

unsafe fn open_source_reader(path: &Path) -> Result<(IMFSourceReader, u32, u32, i32), String> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2).map_err(|e| format!("MFCreateAttributes: {e}"))?;
        let attrs = attrs.ok_or_else(|| "MFCreateAttributes returned null".to_owned())?;
        attrs
            .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
            .map_err(|e| format!("enable video processing: {e}"))?;
        let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);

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
        Ok((reader, width, height, stride))
    }
}

/// Persistent single-file Media Foundation reader for smooth 24–30 FPS Clip Editor playback & seeking.
/// Dropping this struct closes `IMFSourceReader` and releases the Windows file handle immediately.
pub type TimedFrame = (u32, u32, u64, Vec<u8>);

pub struct PersistentClipReader {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    stride: i32,
    max_width: u32,
    last_emitted_ms: Option<u64>,
    sx_scratch: Vec<usize>,
    // Dropped last so `IMFSourceReader` always releases before `MFShutdown()`.
    _mf: MfSession,
}

impl PersistentClipReader {
    pub fn open(path: &Path, max_width: u32) -> Result<Self, String> {
        let mf = MfSession::start()?;
        let (reader, width, height, stride) = unsafe { open_source_reader(path)? };
        Ok(Self {
            reader,
            width,
            height,
            stride,
            max_width,
            last_emitted_ms: None,
            sx_scratch: Vec::new(),
            _mf: mf,
        })
    }

    /// Reads the next sequential frame paced to ~30 FPS (skipping pixel lock/downscale on intermediate
    /// frames closer than 28 ms apart on 60+ FPS sources). Returns `Ok(None)` at end of stream.
    pub fn next_frame_paced(&mut self) -> Result<Option<TimedFrame>, String> {
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        unsafe {
            let mut last_skipped: Option<(u64, IMFSample)> = None;
            for _ in 0..96 {
                let (mut flags, mut ts_hns, mut sample) = (0u32, 0i64, None);
                self.reader
                    .ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts_hns), Some(&mut sample))
                    .map_err(|e| format!("ReadSample: {e}"))?;
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0
                    && let Ok(layout) = reader_video_layout(&self.reader, stream)
                {
                    (self.width, self.height, self.stride) = layout;
                }
                let eos = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
                if let Some(sample) = sample {
                    let ts_ms = (ts_hns.max(0) / 10_000) as u64;
                    if !eos && self.last_emitted_ms.is_some_and(|prev| ts_ms < prev.saturating_add(28)) {
                        last_skipped = Some((ts_ms, sample));
                        continue;
                    }
                    if let Some((w, h, rgba)) = extract_sample_rgba(
                        &sample,
                        self.width,
                        self.height,
                        self.stride,
                        self.max_width,
                        &mut self.sx_scratch,
                    )? {
                        self.last_emitted_ms = Some(ts_ms);
                        return Ok(Some((w, h, ts_ms, rgba)));
                    }
                }
                if eos {
                    return Ok(None);
                }
            }
            if let Some((ts_ms, sample)) = last_skipped
                && let Some((w, h, rgba)) = extract_sample_rgba(
                    &sample,
                    self.width,
                    self.height,
                    self.stride,
                    self.max_width,
                    &mut self.sx_scratch,
                )?
            {
                self.last_emitted_ms = Some(ts_ms);
                return Ok(Some((w, h, ts_ms, rgba)));
            }
        }
        Ok(None)
    }

    /// Seeks cleanly on the open reader.
    /// - `exact == false` (dragging): returns the very first decoded frame after keyframe seek for instant response.
    /// - `exact == true` (click / drop / step): advances without pixel conversion until `ts_ms >= target_ms`.
    pub fn seek_frame(&mut self, target_ms: u64, exact: bool) -> Result<(u32, u32, u64, Vec<u8>), String> {
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        self.last_emitted_ms = None;
        unsafe {
            let pos = prop_i64(i64::try_from(target_ms).unwrap_or(i64::MAX).saturating_mul(10_000));
            let _ = self.reader.SetCurrentPosition(&GUID::zeroed(), &pos);

            let mut best: Option<(u64, IMFSample)> = None;
            for _ in 0..64 {
                let (mut flags, mut ts_hns, mut sample) = (0u32, 0i64, None);
                self.reader
                    .ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts_hns), Some(&mut sample))
                    .map_err(|e| format!("ReadSample: {e}"))?;
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0
                    && let Ok(layout) = reader_video_layout(&self.reader, stream)
                {
                    (self.width, self.height, self.stride) = layout;
                }
                let eos = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
                if let Some(sample) = sample {
                    let ts_ms = (ts_hns.max(0) / 10_000) as u64;
                    best = Some((ts_ms, sample));
                    if !exact || ts_ms >= target_ms || eos {
                        break;
                    }
                } else if eos {
                    break;
                }
            }
            if let Some((ts_ms, sample)) = best
                && let Some((w, h, rgba)) = extract_sample_rgba(
                    &sample,
                    self.width,
                    self.height,
                    self.stride,
                    self.max_width,
                    &mut self.sx_scratch,
                )?
            {
                self.last_emitted_ms = Some(ts_ms);
                return Ok((w, h, ts_ms, rgba));
            }
        }
        Err("no decoded video frame available".into())
    }
}

/// Decodes one video frame near `at_ms` reusing an existing `MfSession` (for thumbnail worker).
pub fn decode_frame_rgba_with_session(_session: &MfSession, path: &Path, at_ms: u64, max_width: u32) -> Result<(u32, u32, Vec<u8>), String> {
    unsafe {
        let (reader, mut width, mut height, mut stride) = open_source_reader(path)?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        if at_ms > 0 {
            let pos = prop_i64(i64::try_from(at_ms).unwrap_or(i64::MAX).saturating_mul(10_000));
            let _ = reader.SetCurrentPosition(&GUID::zeroed(), &pos);
        }
        let mut sx_scratch = Vec::new();
        for _ in 0..48 {
            let (mut flags, mut sample) = (0u32, None);
            reader
                .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
                .map_err(|e| format!("ReadSample: {e}"))?;
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0
                && let Ok(layout) = reader_video_layout(&reader, stream)
            {
                (width, height, stride) = layout;
            }
            if let Some(sample) = sample
                && let Some(frame) = extract_sample_rgba(&sample, width, height, stride, max_width, &mut sx_scratch)?
            {
                return Ok(frame);
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        Err("no decoded video frame available".into())
    }
}
