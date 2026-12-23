//! Webcam capture through Media Foundation.

use std::thread;

use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFActivate, IMFMediaSource, IMFMediaType, IMFSourceReaderEx, IMFTransform, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MFNominalRange_16_235, MFVideoFormat_ARGB32, MFVideoFormat_RGB24,
    MFVideoPrimaries_SMPTE170M, MFVideoTransferMatrix_BT601, MF2DBuffer_LockFlags_Read, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    IMFSourceReader, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MFCreateAttributes,
    MFCreateMediaType, MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFMediaType_Video,
    MFVideoFormat_RGB32, MF_E_HW_MFT_FAILED_START_STREAMING, MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED,
    MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED,
};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{GUID, Interface, PWSTR};

use crate::camera::{CameraDevice, CameraFrame, CameraShared};
use crate::i18n::tr;

/// Video capture devices, from a thread of its own (COM and Media Foundation are per thread).
pub fn list_devices() -> Vec<CameraDevice> {
    let list = || {
        with_media_foundation(|| {
            Ok(devices()?.iter().filter_map(|a| Some(CameraDevice { id: link(a)?, name: name(a)? })).collect())
        })
    };
    thread::spawn(list).join().ok().and_then(Result::ok).unwrap_or_default()
}

fn with_media_foundation<T>(f: impl FnOnce() -> windows::core::Result<T>) -> windows::core::Result<T> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _media = super::mf::Media::start()?;
    f()
}

fn devices() -> windows::core::Result<Vec<IMFActivate>> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.expect("MFCreateAttributes returned nothing");
        attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let mut array = std::ptr::null_mut();
        let mut count = 0;
        MFEnumDeviceSources(&attributes, &mut array, &mut count)?;
        // With no camera the array may be null, which a slice must never be.
        if array.is_null() {
            return Ok(Vec::new());
        }
        let activates = std::slice::from_raw_parts_mut(array, count as usize).iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(array as *const _));
        Ok(activates)
    }
}

fn string(activate: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let mut value = PWSTR::null();
        let mut len = 0;
        activate.GetAllocatedString(key, &mut value, &mut len).ok()?;
        let text = value.to_string().ok();
        CoTaskMemFree(Some(value.0 as *const _));
        text
    }
}

fn name(activate: &IMFActivate) -> Option<String> {
    string(activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
}

fn link(activate: &IMFActivate) -> Option<String> {
    string(activate, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
}

/// The size of the reader's pictures and the distance between their rows (negative when the
/// picture is stored bottom-up).
unsafe fn picture_format(reader: &IMFSourceReader, stream: u32) -> windows::core::Result<(u32, u32, i32)> {
    unsafe {
        let current = reader.GetCurrentMediaType(stream)?;
        let size = current.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        // Uncompressed RGB is bottom-up (negative stride) unless the type says otherwise.
        let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(-(width as i32 * 4), |s| s as i32);
        Ok((width, height, stride))
    }
}

/// Opening never waits for the user.
pub const OPENING_ASKS_USER: bool = false;

/// Captures from `device` until asked to stop, handing every picture to `shared`.
pub fn capture(device: &str, shared: &CameraShared, repaint: Option<&eframe::egui::Context>) -> Result<(), String> {
    with_media_foundation(|| capture_loop(device, shared, repaint)).map_err(|e| explain(&e))
}

/// Says why the camera could not be used, where the user can fix it.
fn explain(e: &windows::core::Error) -> String {
    let in_use = tr!("la cámara no pudo empezar: puede que otra aplicación la esté usando", "the camera could not start: another app may be using it");
    super::sys::explain(
        e,
        &[
            (
                E_ACCESSDENIED,
                tr!(
                    "Obs Lite no tiene acceso a la cámara: actívalo en Configuración > Privacidad y seguridad > Cámara",
                    "Obs Lite has no access to the camera: turn it on in Settings > Privacy & security > Camera"
                ),
            ),
            (MF_E_HW_MFT_FAILED_START_STREAMING, in_use),
            (MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED, in_use),
            (MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED, tr!("la cámara se desconectó o se desactivó", "the camera was unplugged or turned off")),
        ],
    )
}

fn capture_loop(device: &str, shared: &CameraShared, repaint: Option<&eframe::egui::Context>) -> windows::core::Result<()> {
    struct SourceShutdown(IMFMediaSource);
    impl Drop for SourceShutdown {
        fn drop(&mut self) {
            unsafe {
                let _ = self.0.Shutdown();
            }
        }
    }

    let not_found = || windows::core::Error::new(windows::core::HRESULT(-1), tr!("cámara no encontrada", "camera not found"));
    let activate = devices()?.into_iter().find(|a| link(a).as_deref() == Some(device)).ok_or_else(not_found)?;
    unsafe {
        let source = SourceShutdown(activate.ActivateObject()?);
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.expect("MFCreateAttributes returned nothing");
        // Lets the reader convert whatever the camera delivers (YUY2, NV12, MJPG…) to RGB32. The
        // advanced converter takes about a quarter of the CPU of the simple one.
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source.0, &attributes)?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

        let mut natives = Vec::new();
        for i in 0.. {
            let Ok(native) = reader.GetNativeMediaType(stream, i) else { break };
            let Ok(size) = native.GetUINT64(&MF_MT_FRAME_SIZE) else { continue };
            // Numerator and denominator; a mode that does not say counts as slow.
            let rate = native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
            let fps = (rate >> 32) as f64 / (rate as u32).max(1) as f64;
            natives.push((native, ((size >> 32) as u32, size as u32, fps)));
        }
        if let Some(i) = crate::camera::best_mode(natives.iter().map(|(_, mode)| *mode)) {
            reader.SetCurrentMediaType(stream, None, &natives[i].0)?;
        }
        let rgb = MFCreateMediaType()?;
        rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(stream, None, &rgb)?;
        keep_colours(&reader, stream);
        let (mut width, mut height, mut stride) = picture_format(&reader, stream)?;
        // The last picture's pixels, given back once nothing shows them, to copy the next into.
        let mut spare = Vec::new();

        while !shared.stopped() {
            let mut flags = 0u32;
            let mut sample = None;
            reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
            // The camera may change its picture size mid-stream.
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                (width, height, stride) = picture_format(&reader, stream)?;
                keep_colours(&reader, stream);
            }
            let Some(sample) = sample else { continue };
            if width == 0 || height == 0 {
                continue;
            }
            // Never read past the picture: a sample that is not the size expected is skipped.
            let needed = width as usize * 4 * height as usize;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut bgra = std::mem::take(&mut spare);
            bgra.clear();
            bgra.reserve(needed);
            // Rows are `pitch` bytes apart starting from the top row; negative for bottom-up images.
            let mut copy = |top: *const u8, pitch: isize| {
                for y in 0..height as isize {
                    let row = std::slice::from_raw_parts(top.offset(y * pitch), width as usize * 4);
                    bgra.extend(row.as_chunks::<4>().0.iter().flat_map(|&[b, g, r, _]| [b, g, r, 255]));
                }
            };
            if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
                let (mut scan0, mut pitch, mut start, mut length) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
                two_d.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut length)?;
                let fits = rows_fit(scan0 as usize, pitch as isize, (width, height), (start as usize, length as usize));
                if fits {
                    copy(scan0, pitch as isize);
                }
                two_d.Unlock2D()?;
                if !fits {
                    continue;
                }
            } else {
                let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut data, None, Some(&mut length))?;
                let fits = (length as usize) >= needed.max(stride.unsigned_abs() as usize * height as usize);
                if fits {
                    let top = if stride < 0 { data.offset(-stride as isize * (height as isize - 1)) } else { data };
                    copy(top, stride as isize);
                }
                buffer.Unlock()?;
                if !fits {
                    continue;
                }
            }
            spare = shared.deliver(CameraFrame { width, height, bgra }, repaint).unwrap_or_default();
        }
        // Explicitly release reader before `source` shuts down on drop.
        drop(reader);
    }
    Ok(())
}

/// The advanced converter takes its colour formula from the camera's primaries (BT.709 on most)
/// and honours a full brightness range, where the simple one used before always took BT.601 and
/// 16-235. Told the same, it gives the colours the pictures always had. Should that fail, the
/// converter is left as it was: the pictures still come, only a little lighter.
fn keep_colours(reader: &IMFSourceReader, stream: u32) {
    unsafe {
        let Some(converter) = last_transform(reader, stream) else { return };
        let (Ok(input), Ok(output)) = (converter.GetInputCurrentType(0), converter.GetOutputCurrentType(0)) else { return };
        // RGB from the camera has no YUV formula to change.
        let rgb = [MFVideoFormat_RGB32, MFVideoFormat_ARGB32, MFVideoFormat_RGB24];
        if input.GetGUID(&MF_MT_SUBTYPE).is_ok_and(|subtype| rgb.contains(&subtype)) {
            return;
        }
        let Ok(changed) = studio_bt601(&input) else { return };
        if converter.SetInputType(0, &changed, 0).is_ok() && converter.SetOutputType(0, &output, 0).is_err() {
            let _ = converter.SetInputType(0, &input, 0);
            let _ = converter.SetOutputType(0, &output, 0);
        }
    }
}

/// A copy of `input` saying BT.601 and 16-235.
fn studio_bt601(input: &IMFMediaType) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let changed = MFCreateMediaType()?;
        input.CopyAllItems(&changed)?;
        // The converter picks its formula by the primaries, not by the matrix.
        changed.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_SMPTE170M.0 as u32)?;
        changed.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
        changed.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(changed)
    }
}

/// The reader's last transform on `stream`, the one that makes RGB32.
fn last_transform(reader: &IMFSourceReader, stream: u32) -> Option<IMFTransform> {
    let reader: IMFSourceReaderEx = reader.cast().ok()?;
    let mut last = None;
    for i in 0.. {
        let mut transform = None;
        if unsafe { reader.GetTransformForStream(stream, i, None, &mut transform) }.is_err() {
            break;
        }
        last = transform;
    }
    last
}

/// Whether `height` rows of `width` pixels, `pitch` bytes apart from the top row at `scan0`
/// (negative for a bottom-up picture, whose top row is last in memory), all lie in the buffer of
/// `length` bytes at `start`. Rows can be padded past `width * 4`; and the picture's size comes
/// from the media type, which a driver may not keep in step with the buffer.
fn rows_fit(scan0: usize, pitch: isize, (width, height): (u32, u32), (start, length): (usize, usize)) -> bool {
    let row = width as usize * 4;
    let span = pitch.unsigned_abs().checked_mul((height as usize).saturating_sub(1));
    let first = span.and_then(|span| if pitch < 0 { scan0.checked_sub(span) } else { Some(scan0) });
    let last = span.and_then(|span| if pitch < 0 { Some(scan0) } else { scan0.checked_add(span) });
    match (first, last.and_then(|last| last.checked_add(row))) {
        (Some(first), Some(end)) => pitch.unsigned_abs() >= row && first >= start && end <= start.saturating_add(length),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Media::MediaFoundation::MFCreate2DMediaBuffer;

    use super::*;

    #[test]
    fn rows_outside_the_buffer_are_not_read() {
        // 10 pixels wide, rows 48 bytes apart, in a buffer of 400 bytes at 1000, larger than the
        // 5 rows it holds (the old check compared only the rows' total to the length).
        let buffer = (1000, 400);
        assert!(rows_fit(1000, 48, (10, 5), buffer));
        assert!(rows_fit(1000 + 48 * 4, -48, (10, 5), buffer), "bottom-up");
        // A media type saying 6 rows: bottom-up, the 6th would be read before the buffer.
        assert!(!rows_fit(1000 + 48 * 4, -48, (10, 6), buffer));
        assert!(!rows_fit(1000, 48, (10, 9), buffer));
        assert!(!rows_fit(1000, 36, (10, 5), buffer), "rows narrower than the picture");
    }

    #[test]
    fn a_picture_with_padded_rows_is_used() {
        let _media = super::super::mf::Media::start().unwrap();
        // 424 pixels wide: Media Foundation pads each row to 1728 bytes, past 424 * 4. Such
        // pictures were all skipped, and the camera never showed.
        for (width, height) in [(424, 240), (640, 480)] {
            for bottom_up in [false, true] {
                unsafe {
                    let buffer = MFCreate2DMediaBuffer(width, height, 22 /* D3DFMT_X8R8G8B8 */, bottom_up).unwrap();
                    let two_d: IMF2DBuffer2 = buffer.cast().unwrap();
                    let (mut scan0, mut pitch, mut start, mut length) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
                    two_d.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut length).unwrap();
                    let fits = rows_fit(scan0 as usize, pitch as isize, (width, height), (start as usize, length as usize));
                    // One row more than the buffer holds.
                    let over = rows_fit(scan0 as usize, pitch as isize, (width, height + 1), (start as usize, length as usize));
                    two_d.Unlock2D().unwrap();
                    assert!(fits, "{width}x{height}, pitch {pitch}");
                    assert!(!over, "{width}x{height}, pitch {pitch}: a row outside the buffer");
                }
            }
        }
    }

    /// Converts one flat NV12 picture of `yuv`, described as a camera describes it, to RGB with
    /// the advanced converter.
    fn advanced_rgb(yuv: [u8; 3], kept: bool) -> [u8; 3] {
        unsafe {
            use windows::Win32::Media::MediaFoundation::*;
            use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
            let (width, height) = (64u32, 32u32);
            let kind = |subtype: &GUID| {
                let t = MFCreateMediaType().unwrap();
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
                t.SetGUID(&MF_MT_SUBTYPE, subtype).unwrap();
                t.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(width) << 32) | u64::from(height)).unwrap();
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
                t
            };
            let input = kind(&MFVideoFormat_NV12);
            // As the camera this was measured with describes its pictures.
            input.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32).unwrap();
            input.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32).unwrap();
            input.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32).unwrap();
            let input = if kept { studio_bt601(&input).unwrap() } else { input };
            let converter: IMFTransform = CoCreateInstance(&CLSID_VideoProcessorMFT, None, CLSCTX_INPROC_SERVER).unwrap();
            converter.SetInputType(0, &input, 0).unwrap();
            converter.SetOutputType(0, &kind(&MFVideoFormat_RGB32), 0).unwrap();
            let mut nv12 = vec![yuv[0]; (width * height) as usize];
            nv12.extend([yuv[1], yuv[2]].repeat((width * height / 4) as usize));
            let buffer = MFCreateMemoryBuffer(nv12.len() as u32).unwrap();
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None).unwrap();
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), data, nv12.len());
            buffer.Unlock().unwrap();
            buffer.SetCurrentLength(nv12.len() as u32).unwrap();
            let sample = MFCreateSample().unwrap();
            sample.AddBuffer(&buffer).unwrap();
            sample.SetSampleTime(0).unwrap();
            sample.SetSampleDuration(333_333).unwrap();
            converter.ProcessInput(0, &sample, 0).unwrap();
            let out = MFCreateMemoryBuffer(width * height * 4).unwrap();
            let out_sample = MFCreateSample().unwrap();
            out_sample.AddBuffer(&out).unwrap();
            let mut output = [MFT_OUTPUT_DATA_BUFFER { pSample: std::mem::ManuallyDrop::new(Some(out_sample)), ..Default::default() }];
            let mut status = 0;
            converter.ProcessOutput(0, &mut output, &mut status).unwrap();
            std::mem::ManuallyDrop::drop(&mut output[0].pSample);
            let mut data = std::ptr::null_mut();
            out.Lock(&mut data, None, None).unwrap();
            let [b, g, r] = *std::slice::from_raw_parts(data, 3).as_array().unwrap();
            out.Unlock().unwrap();
            [r, g, b]
        }
    }

    #[test]
    fn the_advanced_converter_keeps_the_colours_of_the_simple_one() {
        let _media = super::super::mf::Media::start().unwrap();
        // BT.601 with 16-235, as the simple converter always took.
        let simple = |[y, u, v]: [u8; 3]| {
            let (y, u, v) = (1.164 * (f32::from(y) - 16.0), f32::from(u) - 128.0, f32::from(v) - 128.0);
            [y + 1.596 * v, y - 0.392 * u - 0.813 * v, y + 2.017 * u].map(|c| c.round().clamp(0.0, 255.0) as u8)
        };
        let close = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3);
        for yuv in [[16, 128, 128], [128, 128, 128], [235, 128, 128], [100, 90, 200], [150, 200, 90], [180, 160, 160]] {
            let kept = advanced_rgb(yuv, true);
            assert!(close(kept, simple(yuv)), "{yuv:?}: {kept:?}, not {:?}", simple(yuv));
        }
        // Without being told, it shows them otherwise.
        let yuv = [100, 90, 200];
        assert!(!close(advanced_rgb(yuv, false), simple(yuv)));
    }
}
