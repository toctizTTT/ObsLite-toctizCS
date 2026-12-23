//! Webcams through AVFoundation: built-in, USB and Continuity cameras, in BGRA.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVCaptureConnection, AVCaptureDeviceDiscoverySession, AVCaptureDeviceInput,
    AVCaptureDevicePosition, AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeContinuityCamera, AVCaptureDeviceTypeExternal,
    AVCaptureOutput, AVCaptureSession, AVCaptureSessionPreset1280x720, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeVideo,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMSampleBuffer, CMVideoFormatDescriptionGetDimensions};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferHeightKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSString};

use crate::camera::{CameraDevice, CameraFrame, CameraShared};
use crate::i18n::tr;

/// The first time a camera is opened, macOS asks the user for access.
pub const OPENING_ASKS_USER: bool = true;

fn discovery() -> Retained<AVCaptureDeviceDiscoverySession> {
    unsafe {
        let types = NSArray::from_slice(&[AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeExternal, AVCaptureDeviceTypeContinuityCamera]);
        AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(&types, AVMediaTypeVideo, AVCaptureDevicePosition::Unspecified)
    }
}

pub fn list_devices() -> Vec<CameraDevice> {
    unsafe { discovery().devices() }
        .iter()
        .map(|d| CameraDevice { id: unsafe { d.uniqueID() }.to_string(), name: unsafe { d.localizedName() }.to_string() })
        .collect()
}

/// Whether the app may use the camera, asking the user the first time.
fn access(shared: &CameraShared) -> Result<(), String> {
    let video = unsafe { AVMediaTypeVideo }.ok_or("no video media type")?;
    super::media_access(
        video,
        tr!(
            "Obs Lite no tiene acceso a la cámara: actívalo en Ajustes del Sistema > Privacidad y seguridad > Cámara",
            "Obs Lite has no access to the camera: turn it on in System Settings > Privacy & Security > Camera"
        ),
        || shared.stopped(),
    )
}

/// A camera picture as AVFoundation gave it, handed to the capture loop, which copies it.
struct Picture(CFRetained<CVPixelBuffer>);
// Pixel buffers may be read from any thread.
unsafe impl Send for Picture {}

type OnFrame = Box<dyn Fn(Picture) + Send + Sync>;

define_class!(
    /// Receives the camera's pictures.
    #[unsafe(super(NSObject))]
    #[name = "ObsLiteCameraOutput"]
    #[ivars = OnFrame]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Output {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn did_output(&self, _output: &AVCaptureOutput, sample: &CMSampleBuffer, _connection: &AVCaptureConnection) {
            if let Some(buffer) = unsafe { sample.image_buffer() } {
                (self.ivars())(Picture(buffer));
            }
        }
    }
);

impl Output {
    fn new(on_frame: OnFrame) -> Retained<Self> {
        let this = Self::alloc().set_ivars(on_frame);
        unsafe { msg_send![super(this), init] }
    }
}

/// A BGRA picture as a tightly packed camera frame, copied into `bgra` (the last picture's
/// pixels, given back by `deliver`): a new buffer of a picture's size for each one is freed again
/// at once, and macOS keeps such freed buffers in the app's memory for a while.
fn to_frame(buffer: &CVPixelBuffer, bgra: Vec<u8>) -> Option<CameraFrame> {
    unsafe {
        if CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return None;
        }
        let base = CVPixelBufferGetBaseAddress(buffer) as *const u8;
        let (width, height, stride) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer), CVPixelBufferGetBytesPerRow(buffer));
        let frame = (!base.is_null() && stride >= width * 4 && height > 0).then(|| {
            let data = std::slice::from_raw_parts(base, stride * (height - 1) + width * 4);
            let mut bgra = reuse(bgra, width * 4 * height);
            for row in data.chunks(stride).take(height) {
                bgra.extend_from_slice(&row[..width * 4]);
            }
            CameraFrame { width: width as u32, height: height as u32, bgra }
        });
        CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        frame
    }
}

/// `bgra` emptied, to copy a picture of `size` bytes into, if it holds exactly that many: a
/// larger one (from a picture before the camera was scaled down) would keep its size for good,
/// passed from picture to picture, and a smaller one would grow past it.
fn reuse(mut bgra: Vec<u8>, size: usize) -> Vec<u8> {
    if bgra.capacity() != size {
        return Vec::with_capacity(size);
    }
    bgra.clear();
    bgra
}

/// Captures from `device` (the first camera if empty) until asked to stop, handing every
/// picture to `shared`.
pub fn capture(device: &str, shared: &CameraShared, repaint: Option<&eframe::egui::Context>) -> Result<(), String> {
    let found = access(shared).map(|()| {
        let devices = unsafe { discovery().devices() };
        devices.iter().find(|d| device.is_empty() || unsafe { d.uniqueID() }.to_string() == device)
    });
    shared.set_opened();
    let camera = found?.ok_or_else(|| tr!("cámara no encontrada", "camera not found").to_owned())?;
    // Removed while the user was being asked: nothing to start.
    if shared.stopped() {
        return Ok(());
    }
    let input = unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&camera) }.map_err(|e| e.localizedDescription().to_string())?;
    let session = unsafe { AVCaptureSession::new() };
    let output = unsafe { AVCaptureVideoDataOutput::new() };
    // The sizes AVFoundation was asked to scale the pictures to, the one in use last: each one
    // is asked for once at most, so a camera that ignores the request and keeps changing size
    // does not have it reconfigured over and over.
    let mut asked_for = Vec::new();
    // The active format's size, whose shape any size asked for keeps.
    let format;
    unsafe {
        if !session.canAddInput(&input) {
            return Err(tr!("no se pudo abrir la cámara", "could not open the camera").to_owned());
        }
        session.addInput(&input);
        // Plenty for an overlay, and cameras offer it at full frame rate.
        if session.canSetSessionPreset(AVCaptureSessionPreset1280x720) {
            session.setSessionPreset(AVCaptureSessionPreset1280x720);
        }
        // A camera whose active format is wider than 1280 whatever the preset (a 4K USB camera
        // without a 720p format) is scaled down by AVFoundation, on the GPU, from the very first
        // picture, instead of each picture being copied at that size: asked for here, before it
        // starts, it costs nothing. Effects such as Background Replacement can deliver larger
        // pictures than the format says (1920×1080 on the MacBook Air (M4) with the 1280×720
        // format), so the pictures' own size is checked again below.
        let dims = CMVideoFormatDescriptionGetDimensions(&camera.activeFormat().formatDescription());
        format = (dims.width, dims.height);
        asked_for.extend(smaller_size(format));
        output.setVideoSettings(Some(&video_settings(asked_for.last().copied())));
        output.setAlwaysDiscardsLateVideoFrames(true);
    }
    // The pictures come on a queue of their own; they are handed over from there.
    // One waiting at most: each holds one of the camera's buffers.
    let (tx, rx) = mpsc::sync_channel::<Picture>(1);
    let receiver = Output::new(Box::new(move |picture| {
        let _ = tx.try_send(picture);
    }));
    let queue = DispatchQueue::new("io.github.25dark25.obslite.camera", None);
    unsafe {
        output.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*receiver)), Some(&queue));
        if !session.canAddOutput(&output) {
            return Err(tr!("no se pudo abrir la cámara", "could not open the camera").to_owned());
        }
        session.addOutput(&output);
        session.startRunning();
    }
    let mut result = Ok(());
    // The last picture's pixels, given back once nothing shows them, to copy the next into.
    let mut spare = Vec::new();
    // When the last picture was handed over.
    let mut last: Option<Instant> = None;
    // When the pictures were last asked to be scaled down.
    let mut asked = Instant::now();
    while !shared.stopped() {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(picture) => {
                // The active format can report the preset's size while the camera's effects
                // (Background Replacement) deliver a larger picture, so the scaling above was
                // not asked for: asked for now, once the picture is handed over.
                let size = (CVPixelBufferGetWidth(&picture.0), CVPixelBufferGetHeight(&picture.0));
                let to_apply = size_to_apply(size, format, &asked_for);
                if let Some(smaller) = to_apply {
                    asked_for.push(smaller);
                    asked = Instant::now();
                }
                // Fewer copies while only the preview shows them; all of them while recording.
                let gap = shared.picture_gap();
                let now = Instant::now();
                let skip = left_out_while_scaling(size.0, asked_for.last().copied(), asked.elapsed(), gap.is_zero())
                    || too_soon(last, now, gap);
                if !skip && let Some(frame) = to_frame(&picture.0, std::mem::take(&mut spare)) {
                    last = Some(now);
                    spare = shared.deliver(frame, repaint).unwrap_or_default();
                }
                // Not held while the output changes its buffers. The camera's thread waits
                // for that (100 to 300 ms, once for each size): while recording, the webcam
                // holds its last picture that long.
                drop(picture);
                if let Some(smaller) = to_apply {
                    unsafe {
                        session.beginConfiguration();
                        output.setVideoSettings(Some(&video_settings(Some(smaller))));
                        session.commitConfiguration();
                    }
                }
            }
            // Unplugged, or taken by another application.
            Err(_) if !unsafe { session.isRunning() && camera.isConnected() } => {
                result = Err(tr!("la cámara dejó de enviar imágenes", "the camera stopped sending pictures").to_owned());
                break;
            }
            Err(_) => {}
        }
    }
    // Releases the camera (its light goes off).
    unsafe {
        session.stopRunning();
        output.setSampleBufferDelegate_queue(None, None);
    }
    result
}

/// The output's settings: BGRA pictures, scaled to `size` if given (only ever one from
/// `smaller_size` of the active format's shape: see `size_to_apply`).
fn video_settings(size: Option<(u32, u32)>) -> Retained<NSDictionary<NSString, AnyObject>> {
    let key = |k: &objc2_core_foundation::CFString| unsafe { &*(k as *const _ as *const NSString) };
    let mut keys = vec![key(unsafe { kCVPixelBufferPixelFormatTypeKey })];
    let mut values = vec![NSNumber::new_u32(kCVPixelFormatType_32BGRA)];
    if let Some((w, h)) = size {
        keys.extend([key(unsafe { kCVPixelBufferWidthKey }), key(unsafe { kCVPixelBufferHeightKey })]);
        values.extend([NSNumber::new_u32(w), NSNumber::new_u32(h)]);
    }
    let values: Vec<&AnyObject> = values.iter().map(|v| &**v as &AnyObject).collect();
    NSDictionary::from_slices(&keys, &values)
}

/// The size to have AVFoundation scale the camera's pictures to now that they arrive at
/// `delivered` (width, height), if it was not asked for already (`asked_for`). Only for the
/// shape of the active `format`: AVFoundation's header says another shape throws, which would end
/// the app. That rule is written for iOS, and macOS 27 took every size tried, but keeping the
/// format's shape costs nothing.
fn size_to_apply(delivered: (usize, usize), format: (i32, i32), asked_for: &[(u32, u32)]) -> Option<(u32, u32)> {
    let (width, height) = (u64::try_from(delivered.0).ok()?, u64::try_from(delivered.1).ok()?);
    let (format_width, format_height) = (u64::try_from(format.0).ok()?, u64::try_from(format.1).ok()?);
    if format_width == 0 || width * format_height != height * format_width {
        return None;
    }
    let size = smaller_size((i32::try_from(width).ok()?, i32::try_from(height).ok()?))?;
    (!asked_for.contains(&size)).then_some(size)
}

/// Whether a picture `width` wide is left out as one from before AVFoundation scaled the
/// pictures down to `scaled`, asked for `since` ago. Never while `recording`, which needs every
/// picture more than it needs the memory.
fn left_out_while_scaling(width: usize, scaled: Option<(u32, u32)>, since: Duration, recording: bool) -> bool {
    !recording && scaled.is_some_and(|(w, _)| width > w as usize) && since < SCALING_WAIT
}

/// Whether a picture that came `now` is left out, as less than `gap` after the `last` one
/// handed over (none are while it is zero, recording).
fn too_soon(last: Option<Instant>, now: Instant, gap: Duration) -> bool {
    last.is_some_and(|last| now.saturating_duration_since(last) < gap)
}

/// How long the larger pictures still on their way are left out after asking for smaller ones:
/// each copy, its preview and its overlay would take buffers of the larger size, and macOS keeps
/// those in the app's memory once freed. The first smaller one comes within a few pictures; a
/// camera that ignores the request is shown after this.
const SCALING_WAIT: Duration = Duration::from_millis(750);

/// The size to have AVFoundation scale a camera's `(width, height)` pictures to, if they are
/// wider than 1280: the same shape (AVFoundation's header asks for it; see `size_to_apply`), so
/// only when it comes out in whole, even pixels.
fn smaller_size((width, height): (i32, i32)) -> Option<(u32, u32)> {
    let (w, h) = (u64::try_from(width).ok()?, u64::try_from(height).ok()?);
    (w > 1280 && h > 0 && (h * 1280) % w == 0 && (h * 1280 / w) % 2 == 0).then(|| (1280, (h * 1280 / w) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_cameras_are_scaled_to_1280_keeping_their_shape() {
        assert_eq!(smaller_size((1920, 1080)), Some((1280, 720)));
        assert_eq!(smaller_size((1920, 1440)), Some((1280, 960)));
        assert_eq!(smaller_size((3840, 2160)), Some((1280, 720)));
        // Small enough already, or no exact smaller size of the same shape.
        assert_eq!(smaller_size((1280, 720)), None);
        assert_eq!(smaller_size((640, 480)), None);
        assert_eq!(smaller_size((1921, 1080)), None);
        // Whole but odd (1280×721).
        assert_eq!(smaller_size((2560, 1442)), None);
        assert_eq!(smaller_size((0, 0)), None);
    }

    #[test]
    fn larger_pictures_than_expected_are_scaled_once() {
        let format = (1280, 720);
        // The format said 1280×720, so nothing was asked for, but 1920×1080 arrives.
        assert_eq!(size_to_apply((1920, 1080), format, &[]), Some((1280, 720)));
        // Asked for already: asking again would not help.
        assert_eq!(size_to_apply((1920, 1080), format, &[(1280, 720)]), None);
        // Another shape than the format's: left alone (see size_to_apply).
        assert_eq!(size_to_apply((1920, 1440), format, &[]), None);
        assert_eq!(size_to_apply((1920, 1440), (640, 480), &[]), Some((1280, 960)));
        // A camera that ignores the request and keeps changing size: each one once at most.
        assert_eq!(size_to_apply((3840, 2160), format, &[(1280, 720)]), None);
        assert_eq!(size_to_apply((1920, 1440), (640, 480), &[(1280, 720), (1280, 960)]), None);
        // Small enough, or no exact smaller size.
        assert_eq!(size_to_apply((1280, 720), format, &[]), None);
        assert_eq!(size_to_apply((1921, 1080), (1921, 1080), &[]), None);
        assert_eq!(size_to_apply((1920, 1080), (0, 0), &[]), None);
    }

    #[test]
    fn larger_pictures_are_left_out_only_while_scaling() {
        let short = Duration::from_millis(100);
        assert!(left_out_while_scaling(1920, Some((1280, 720)), short, false));
        // At the size asked for, nothing asked for, or a camera that keeps them large.
        assert!(!left_out_while_scaling(1280, Some((1280, 720)), short, false));
        assert!(!left_out_while_scaling(1920, None, short, false));
        assert!(!left_out_while_scaling(1920, Some((1280, 720)), SCALING_WAIT, false));
        // Recording: the webcam in the file does not stop for them.
        assert!(!left_out_while_scaling(1920, Some((1280, 720)), short, true));
    }

    #[test]
    fn pictures_are_handed_over_at_least_the_gap_apart() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        // A camera at 30 fps for a second.
        let passed = |gap: Duration| {
            let mut last = None;
            (0..30u64)
                .map(|i| t + ms(i * 100 / 3))
                .filter(|&now| {
                    let pass = !too_soon(last, now, gap);
                    if pass {
                        last = Some(now);
                    }
                    pass
                })
                .count()
        };
        assert_eq!(passed(Duration::ZERO), 30, "recording: all of them");
        let some = passed(ms(50));
        assert!((14..=16).contains(&some), "{some} a second with a 50 ms gap");
        let some = passed(ms(100));
        assert!((7..=10).contains(&some), "{some} a second with a 100 ms gap");
        // A clock read before the last picture's does not underflow.
        assert!(too_soon(Some(t + ms(10)), t, ms(50)));
    }

    #[test]
    fn spare_buffers_of_another_size_are_not_reused() {
        let (large, small) = (1920 * 1080 * 4, 1280 * 720 * 4);
        // A picture from before the camera was scaled down: freed, not kept at its size.
        let spare = reuse(Vec::with_capacity(large), small);
        assert_eq!((spare.len(), spare.capacity()), (0, small));
        // The right size: the same buffer, emptied.
        let mut right = vec![7u8; small];
        let at = right.as_mut_ptr();
        let spare = reuse(right, small);
        assert_eq!((spare.len(), spare.capacity()), (0, small));
        assert_eq!(spare.as_ptr(), at as *const u8);
        // Too small: a new one of the right size, not one grown past it.
        assert_eq!(reuse(Vec::with_capacity(small / 2), small).capacity(), small);
    }
}
