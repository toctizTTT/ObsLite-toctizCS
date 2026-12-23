//! H.264 with VideoToolbox and AAC with AudioToolbox, producing constant-frame-rate packets for
//! the shared outputs (`media`), written by `fmp4`.
//!
//! ScreenCaptureKit only sends frames when the picture changes, so, as on the other platforms, a
//! producer thread hands the newest picture to the encoder every 1/fps of recording time. The
//! pictures stay in GPU memory (IOSurfaces) all the way: ScreenCaptureKit's own frame goes to the
//! encoder as it is, which converts and scales it on the GPU's media engine. Only a region or a
//! webcam needs a picture of its own, which VideoToolbox crops and scales into, at the
//! recording's size, on the GPU too; the webcam is then written over its own small rectangle.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use objc2_audio_toolbox::{
    AudioConverterDispose, AudioConverterFillComplexBuffer, AudioConverterGetProperty, AudioConverterNew, AudioConverterPrimeInfo,
    AudioConverterRef, AudioConverterSetProperty, kAudioConverterEncodeBitRate, kAudioConverterPrimeInfo,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioStreamPacketDescription, kAudioFormatFlagIsPacked,
    kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC,
};
use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMSampleBuffer, CMTime, CMTimeFlags, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_H264,
};
use objc2_core_video::{
    CVAttachmentMode, CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool, CVPixelBufferUnlockBaseAddress, kCVImageBufferCleanApertureHeightKey,
    kCVImageBufferCleanApertureHorizontalOffsetKey, kCVImageBufferCleanApertureKey, kCVImageBufferCleanApertureVerticalOffsetKey,
    kCVImageBufferCleanApertureWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA, kCVReturnSuccess,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTPixelTransferSession, VTSessionCopyProperty, VTSessionSetProperty,
    kVTPixelTransferPropertyKey_ScalingMode, kVTScalingMode_CropSourceToCleanAperture, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ColorPrimaries, kVTCompressionPropertyKey_DataRateLimits,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTCompressionPropertyKey_TransferFunction, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
    kVTCompressionPropertyKey_YCbCrMatrix, kVTEncodeFrameOptionKey_ForceKeyFrame, kVTProfileLevel_H264_High_AutoLevel,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
};

use crate::fmp4::{Format, Mp4};
use crate::audio::{CHANNELS, SAMPLE_RATE};
use crate::camera::{self, PixelRect, Place};
use crate::i18n::tr;
use crate::media::{self, Audio, Clock, Packet, TICKS_PER_SECOND};

pub type Outputs = media::Outputs<Mp4>;
pub type PendingFile = media::PendingFile<Mp4>;

/// Frames handed to the encoder and not yet encoded it may fall behind by before frames are
/// dropped (and counted). They are ScreenCaptureKit's own, which has only so many
/// (`capture::QUEUE_DEPTH`): holding more would make it drop frames.
const QUEUED_FRAMES: u64 = 3;
/// AAC bit rate.
const AAC_BITRATE: u32 = 192_000;
/// Samples in an AAC packet.
const AAC_FRAMES: usize = 1024;

pub struct EncoderSettings {
    /// Top-left corner of the recorded part of each frame (a region), and its size.
    pub origin: (u32, u32),
    pub input: (u32, u32),
    pub output: (u32, u32),
    pub fps: u32,
    pub bitrate: u32,
    /// Audio tracks to encode: none, the mix, or the mix and each source on its own.
    pub audio_tracks: usize,
    /// Where the webcam goes, if there is one.
    pub overlay: Option<Place>,
}

/// A picture in GPU memory, held while the encoder may still read it.
#[derive(Clone)]
pub(super) struct Picture(pub(super) CFRetained<CVPixelBuffer>);
// Pixel buffers may be read from any thread, and these are only read once made, with one
// exception: `Composer::compose` sets the clean aperture on ScreenCaptureKit's own buffer and
// removes it again after the transfer. That happens on the producer thread alone, and the
// attachment is never read anywhere else (the encoder gets the composed copy).
unsafe impl Send for Picture {}
unsafe impl Sync for Picture {}

/// A captured picture: rows of BGRA pixels `stride` bytes apart.
pub struct FrameRef<'a> {
    pub data: &'a [u8],
    pub size: (u32, u32),
    pub stride: usize,
}

/// A VideoToolbox session, used from the producer thread and the stopping one.
struct Session(CFRetained<VTCompressionSession>);
// VideoToolbox sessions may be used from any thread.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

/// What the encoder's output callback reaches.
struct Delivery {
    output: Arc<Mutex<Outputs>>,
    /// Frames handed to the encoder and not yet out of it.
    in_flight: AtomicU64,
    /// Frames that came out of it.
    out: AtomicU64,
}

/// The webcam picture (BGRA, already scaled), where it goes, and how many came before it.
type Overlay = (Arc<Vec<u8>>, PixelRect, u64);

struct Inner {
    /// The newest captured frame, and how many came before it (so a new one is told apart).
    latest: Mutex<Option<(Picture, u64)>>,
    overlay: Mutex<Option<Overlay>>,
    clock: Arc<Clock>,
    encoded: AtomicU64,
    lagged: AtomicU64,
    stop: AtomicBool,
    fps: u64,
    origin: (u32, u32),
    input: (u32, u32),
    /// The size recorded, which a region or a webcam is composed at.
    output: (u32, u32),
    session: Session,
    hardware: bool,
    delivery: Arc<Delivery>,
}

pub struct Encoder {
    inner: Arc<Inner>,
    producer: Option<JoinHandle<()>>,
    /// One AAC encoder per audio track.
    audio: Vec<Mutex<Aac>>,
    /// Where the webcam goes; it can move while recording (see `set_overlay_place`).
    overlay: Mutex<Option<Place>>,
    name: String,
}

impl Encoder {
    /// Creates the encoder and starts `clock` (setting `started`); from then on the clock
    /// drives both video and audio.
    pub fn new(s: EncoderSettings, clock: Arc<Clock>, started: Arc<AtomicBool>, outputs: Arc<Mutex<Outputs>>) -> Result<Self, String> {
        let fps = s.fps.max(1);
        let delivery = Arc::new(Delivery { output: outputs.clone(), in_flight: AtomicU64::new(0), out: AtomicU64::new(0) });
        let session = h264_session(s.output, fps, s.bitrate, &delivery)?;
        let hardware = copy_property(&session.0, unsafe { kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder })
            .and_then(|v| v.downcast::<CFBoolean>().ok())
            .is_some_and(|b| b.as_bool());
        let name = if hardware { "VideoToolbox H.264 (hardware)" } else { "VideoToolbox H.264 (software)" }.to_owned();
        let audio = (0..s.audio_tracks).map(|_| Aac::new().map(Mutex::new)).collect::<Result<Vec<_>, String>>()?;
        if !audio.is_empty() {
            outputs.lock().unwrap().set_audio_format(Some(Audio { format: Format::aac(AAC_BITRATE), tracks: audio.len() }));
        }
        let inner = Arc::new(Inner {
            latest: Mutex::new(None),
            overlay: Mutex::new(None),
            clock,
            encoded: AtomicU64::new(0),
            lagged: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            fps: fps as u64,
            origin: s.origin,
            input: s.input,
            output: s.output,
            session,
            hardware,
            delivery,
        });
        // Time starts now, so encoder start-up is not counted as lag.
        inner.clock.restart();
        started.store(true, Ordering::Release);
        let producer = thread::Builder::new()
            .name("video-frames".into())
            .spawn({
                let inner = inner.clone();
                move || produce_frames(&inner)
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { inner, producer: Some(producer), audio, overlay: Mutex::new(s.overlay), name })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_hardware(&self) -> bool {
        self.inner.hardware
    }

    /// Takes a captured frame (ScreenCaptureKit's, in GPU memory) as the newest, without copying
    /// it: the producer hands it to the encoder, or crops it for a region or the webcam.
    pub fn push_frame(&self, frame: &CVPixelBuffer) {
        let picture = Picture(unsafe { CFRetained::retain(frame.into()) });
        let mut latest = self.inner.latest.lock().unwrap();
        let count = latest.as_ref().map_or(0, |(_, n)| n + 1);
        *latest = Some((picture, count));
    }

    /// Where a `camera`-sized webcam picture goes on the recording, if there is an overlay: in
    /// the recording's own pixels, as the webcam is drawn after the screen is scaled to them.
    pub fn overlay_rect(&self, camera: (u32, u32)) -> Option<PixelRect> {
        self.overlay.lock().unwrap().map(|place| camera::overlay_rect(self.inner.output, camera, place))
    }

    /// Moves or resizes the webcam on the recording: the next webcam picture goes to `place`.
    /// Each frame is composed afresh from the screen, so the old place leaves nothing behind.
    pub fn set_overlay_place(&self, place: Place) {
        if let Some(current) = self.overlay.lock().unwrap().as_mut() {
            *current = place;
        }
    }

    /// The camera stopped: its last picture is no longer put on the recording.
    pub fn clear_overlay(&self) {
        *self.inner.overlay.lock().unwrap() = None;
    }

    /// Takes a webcam picture (BGRA) already scaled to `rect` (see `overlay_rect`), as it is.
    pub fn push_overlay(&self, rect: PixelRect, pixels: Vec<u8>) {
        let mut overlay = self.inner.overlay.lock().unwrap();
        let count = overlay.as_ref().map_or(0, |(_, _, n)| n + 1);
        *overlay = Some((Arc::new(pixels), rect, count));
    }

    /// Interleaved 16-bit stereo PCM from the mixer, for audio track `track` (see `audio::Mixer`).
    pub fn push_audio(&self, track: u8, pcm: Vec<u8>) {
        let Some(aac) = self.audio.get(usize::from(track)) else { return };
        let packets = match aac.lock().unwrap().encode(&pcm) {
            Ok(packets) => packets.into_iter().map(|p| Packet { track, ..p }).collect::<Vec<_>>(),
            Err(e) => {
                self.inner.delivery.output.lock().unwrap().record_error(e);
                return;
            }
        };
        if !packets.is_empty() {
            self.inner.delivery.output.lock().unwrap().audio(packets);
        }
    }

    /// (frames encoded, frame slots skipped because the machine fell behind).
    pub fn stats(&self) -> (u64, u64) {
        (self.inner.encoded.load(Ordering::Relaxed), self.inner.lagged.load(Ordering::Relaxed))
    }

    /// Ends both streams, waiting for the encoder to hand over its last packets; what was being
    /// recorded still has to be finished.
    pub fn finish(mut self) -> Option<PendingFile> {
        self.stop();
        self.inner.delivery.output.lock().unwrap().take_file()
    }

    fn stop(&mut self) {
        let Some(producer) = self.producer.take() else { return };
        self.inner.stop.store(true, Ordering::Release);
        let _ = producer.join();
        // Hands over every frame still in the encoder, through the callback, before returning.
        let session = &self.inner.session.0;
        unsafe {
            session.complete_frames(kCMTimeInvalid);
            session.invalidate();
        }
        // The AAC encoders' last packets too.
        for (track, aac) in (0..).zip(&self.audio) {
            let mut output = self.inner.delivery.output.lock().unwrap();
            match aac.lock().unwrap().finish() {
                Ok(packets) if !packets.is_empty() => output.audio(packets.into_iter().map(|p| Packet { track, ..p }).collect()),
                Ok(_) => {}
                Err(e) => output.record_error(e),
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stop();
        if let Some(file) = self.inner.delivery.output.lock().unwrap().take_file() {
            let _ = file.finish();
        }
    }
}

fn number(value: i64) -> CFRetained<CFNumber> {
    CFNumber::new_i64(value)
}

fn set_property(session: &VTCompressionSession, key: &CFString, value: &CFType) -> Result<(), String> {
    let status = unsafe { VTSessionSetProperty(session, key, Some(value)) };
    if status == 0 { Ok(()) } else { Err(format!("VideoToolbox: {key} ({status})")) }
}

fn copy_property(session: &VTCompressionSession, key: &CFString) -> Option<CFRetained<CFType>> {
    let mut value: *const CFType = std::ptr::null();
    let status = unsafe { VTSessionCopyProperty(session, key, None, (&raw mut value).cast()) };
    let value = NonNull::new(value.cast_mut()).filter(|_| status == 0)?;
    Some(unsafe { CFRetained::from_raw(value) })
}

/// A hardware H.264 encoder (the software one where there is none) for `size` pictures: High
/// profile, no B-frames, a keyframe every 2 s, BT.709.
fn h264_session(size: (u32, u32), fps: u32, bitrate: u32, delivery: &Arc<Delivery>) -> Result<Session, String> {
    let spec = CFDictionary::<CFString, CFType>::from_slices(
        &[unsafe { kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder }],
        &[CFBoolean::new(true).as_ref()],
    );
    let mut session: *mut VTCompressionSession = std::ptr::null_mut();
    let status = unsafe {
        VTCompressionSession::create(
            None,
            size.0 as i32,
            size.1 as i32,
            kCMVideoCodecType_H264,
            Some(spec.as_opaque()),
            None,
            None,
            Some(encoded),
            Arc::as_ptr(delivery).cast_mut().cast(),
            NonNull::from(&mut session),
        )
    };
    let session = NonNull::new(session)
        .filter(|_| status == 0)
        .map(|s| Session(unsafe { CFRetained::from_raw(s) }))
        .ok_or_else(|| format!("{} ({status})", tr!("no se pudo crear el codificador H.264", "could not create the H.264 encoder")))?;
    let s = &session.0;
    let no: &CFType = CFBoolean::new(false).as_ref();
    unsafe {
        // Not real time, as in OBS, FFmpeg and HandBrake: with it, at the screen's size (a
        // 3420×2224 display) a frame took longer than `QUEUED_FRAMES` at 60 fps to come out of
        // the encoder, so about a quarter of them were dropped. The frames are still timed by
        // the clock and keep up with it.
        set_property(s, kVTCompressionPropertyKey_RealTime, no)?;
        set_property(s, kVTCompressionPropertyKey_AllowFrameReordering, no)?;
        set_property(s, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel.as_ref())?;
        set_property(s, kVTCompressionPropertyKey_AverageBitRate, number(bitrate as i64).as_ref())?;
        // Peaks of at most 1.5 times the average over a second, as players' buffers expect.
        let limits = objc2_core_foundation::CFArray::<CFType>::from_retained_objects(&[
            CFRetained::<CFType>::from(number(bitrate as i64 * 3 / 2 / 8)),
            CFRetained::<CFType>::from(number(1)),
        ]);
        let _ = set_property(s, kVTCompressionPropertyKey_DataRateLimits, limits.as_ref());
        // A keyframe every 2 s: where a replay or a new recording can start.
        set_property(s, kVTCompressionPropertyKey_MaxKeyFrameInterval, number(fps as i64 * 2).as_ref())?;
        set_property(s, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, number(2).as_ref())?;
        let _ = set_property(s, kVTCompressionPropertyKey_ExpectedFrameRate, number(fps as i64).as_ref());
        let _ = set_property(s, kVTCompressionPropertyKey_ColorPrimaries, objc2_core_video::kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref());
        let _ = set_property(s, kVTCompressionPropertyKey_TransferFunction, objc2_core_video::kCVImageBufferTransferFunction_ITU_R_709_2.as_ref());
        let _ = set_property(s, kVTCompressionPropertyKey_YCbCrMatrix, objc2_core_video::kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref());
        let status = s.prepare_to_encode_frames();
        if status != 0 {
            s.invalidate();
            return Err(format!("{} ({status})", tr!("el codificador H.264 no arrancó", "the H.264 encoder did not start")));
        }
    }
    Ok(session)
}

/// The encoder's output callback: one encoded frame (or none, if it was dropped).
unsafe extern "C-unwind" fn encoded(refcon: *mut c_void, _frame: *mut c_void, status: i32, _flags: VTEncodeInfoFlags, sample: *mut CMSampleBuffer) {
    // The session is invalidated before the encoder (and so this) goes away.
    let delivery = unsafe { &*(refcon as *const Delivery) };
    delivery.in_flight.fetch_sub(1, Ordering::AcqRel);
    delivery.out.fetch_add(1, Ordering::Relaxed);
    if status != 0 {
        let e = format!("{} ({status})", tr!("el codificador H.264 falló", "the H.264 encoder failed"));
        delivery.output.lock().unwrap().record_error(e);
        return;
    }
    let Some(sample) = (unsafe { sample.as_ref() }) else { return };
    let Some(packet) = (unsafe { video_packet(sample) }) else { return };
    delivery.output.lock().unwrap().video(packet, || unsafe { video_format(sample) });
}

/// An encoded frame as a packet: its AVCC NAL units, time and whether it is a keyframe.
unsafe fn video_packet(sample: &CMSampleBuffer) -> Option<Packet> {
    unsafe {
        let data = sample.data_buffer()?;
        let length = data.data_length();
        let mut bytes = vec![0u8; length];
        if data.copy_data_bytes(0, length, NonNull::from(&mut bytes[..]).cast()) != 0 {
            return None;
        }
        let not_sync = super::attachment(sample, kCMSampleAttachmentKey_NotSync)
            .and_then(|v| v.downcast::<CFBoolean>().ok())
            .is_some_and(|v| v.as_bool());
        let to_ticks = |t: CMTime| if t.timescale > 0 { (t.value as i128 * TICKS_PER_SECOND as i128 / t.timescale as i128) as i64 } else { 0 };
        Some(Packet {
            data: bytes.into(),
            time: to_ticks(sample.presentation_time_stamp()),
            duration: to_ticks(sample.duration()),
            key: !not_sync,
            track: 0,
        })
    }
}

/// The H.264 stream's description, from the encoder's first frame.
unsafe fn video_format(sample: &CMSampleBuffer) -> Result<Format, String> {
    let missing = || "no H.264 decoder configuration".to_owned();
    unsafe {
        let format = sample.format_description().ok_or_else(missing)?;
        let dimensions = objc2_core_media::CMVideoFormatDescriptionGetDimensions(&format);
        let atoms = format
            .extension(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms)
            .and_then(|a| a.downcast::<CFDictionary>().ok())
            .ok_or_else(missing)?;
        let atoms: &CFDictionary<CFString, CFType> = atoms.cast_unchecked();
        let avcc = atoms.get(&CFString::from_static_str("avcC")).and_then(|d| d.downcast::<CFData>().ok()).ok_or_else(missing)?;
        Ok(Format::Video { width: dimensions.width as u32, height: dimensions.height as u32, avcc: avcc.to_vec() })
    }
}

/// Makes the pictures a region or the webcam needs: the recorded part of a frame, cropped and
/// scaled to the recording's size (and converted, if need be) by VideoToolbox on the GPU, in one
/// pass, into a picture from a pool of that size, with the webcam written over its rectangle.
/// A smaller recording so never holds pictures the size of the screen.
struct Composer {
    transfer: CFRetained<VTPixelTransferSession>,
    pool: CFRetained<CVPixelBufferPool>,
}

impl Composer {
    fn new(size: (u32, u32)) -> Result<Self, String> {
        let failed = |what: &str, status: i32| format!("{} ({what} {status})", tr!("no se pudo preparar la imagen", "could not prepare the picture"));
        let mut transfer: *mut VTPixelTransferSession = std::ptr::null_mut();
        let status = unsafe { VTPixelTransferSession::create(None, NonNull::from(&mut transfer)) };
        let transfer = NonNull::new(transfer).filter(|_| status == 0).ok_or_else(|| failed("transfer", status))?;
        let transfer = unsafe { CFRetained::from_raw(transfer) };
        // The source's clean aperture (set for each frame) is the part that is kept, stretched to
        // the picture's size.
        let mode: &CFType = unsafe { kVTScalingMode_CropSourceToCleanAperture }.as_ref();
        let status = unsafe { VTSessionSetProperty(&transfer, kVTPixelTransferPropertyKey_ScalingMode, Some(mode)) };
        if status != 0 {
            return Err(failed("scaling", status));
        }
        let iosurface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let attributes = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey],
                &[number(i64::from(kCVPixelFormatType_32BGRA)).as_ref(), number(i64::from(size.0)).as_ref(), number(i64::from(size.1)).as_ref(), iosurface.as_ref()],
            )
        };
        let mut pool: *mut CVPixelBufferPool = std::ptr::null_mut();
        let status = unsafe { CVPixelBufferPool::create(None, None, Some(attributes.as_opaque()), NonNull::from(&mut pool)) };
        let pool = NonNull::new(pool).filter(|_| status == kCVReturnSuccess).ok_or_else(|| failed("pool", status))?;
        Ok(Self { transfer, pool: unsafe { CFRetained::from_raw(pool) } })
    }

    /// The `area` (origin and size) of `frame`, scaled to the pool's size, with `overlay` drawn on it.
    fn compose(&self, frame: &CVPixelBuffer, area: ((u32, u32), (u32, u32)), overlay: Option<(&[u8], PixelRect)>) -> Result<Picture, String> {
        let failed = |what: &str, status: i32| format!("{} ({what} {status})", tr!("no se pudo preparar la imagen", "could not prepare the picture"));
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        let status = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &self.pool, NonNull::from(&mut out)) };
        let out = NonNull::new(out).filter(|_| status == kCVReturnSuccess).ok_or_else(|| failed("picture", status))?;
        let out = unsafe { CFRetained::from_raw(out) };
        // The clean aperture is given by its size and its centre's offset from the frame's.
        let (fw, fh) = (CVPixelBufferGetWidth(frame) as f64, CVPixelBufferGetHeight(frame) as f64);
        let ((x, y), (w, h)) = area;
        let (x, y, w, h) = (f64::from(x), f64::from(y), f64::from(w), f64::from(h));
        let float = |v: f64| CFNumber::new_f64(v);
        let aperture = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kCVImageBufferCleanApertureWidthKey,
                    kCVImageBufferCleanApertureHeightKey,
                    kCVImageBufferCleanApertureHorizontalOffsetKey,
                    kCVImageBufferCleanApertureVerticalOffsetKey,
                ],
                &[float(w).as_ref(), float(h).as_ref(), float(x + w / 2.0 - fw / 2.0).as_ref(), float(y + h / 2.0 - fh / 2.0).as_ref()],
            )
        };
        let status = unsafe {
            frame.set_attachment(kCVImageBufferCleanApertureKey, aperture.as_ref(), CVAttachmentMode::ShouldNotPropagate);
            let status = self.transfer.transfer_image(frame, &out);
            // ScreenCaptureKit's frame goes back to it as it came.
            frame.remove_attachment(kCVImageBufferCleanApertureKey);
            status
        };
        if status != 0 {
            return Err(failed("crop", status));
        }
        if let Some((pixels, rect)) = overlay {
            with_rows_mut(&out, |rows, stride| paste(rows, stride, rect, pixels)).ok_or_else(|| failed("webcam", 0))?;
        }
        Ok(Picture(out))
    }
}

/// The rows of `picture` for writing, `stride` bytes apart, while locked.
fn with_rows_mut<T>(picture: &CVPixelBuffer, write: impl FnOnce(&mut [u8], usize) -> T) -> Option<T> {
    unsafe {
        if CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags(0)) != kCVReturnSuccess {
            return None;
        }
        let base = CVPixelBufferGetBaseAddress(picture) as *mut u8;
        let (stride, height) = (CVPixelBufferGetBytesPerRow(picture), CVPixelBufferGetHeight(picture));
        let result = (!base.is_null()).then(|| write(std::slice::from_raw_parts_mut(base, stride * height), stride));
        CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags(0));
        result
    }
}

fn produce_frames(inner: &Inner) {
    let fps = inner.fps;
    let mut n = 0u64;
    let force_key = CFDictionary::<CFString, CFType>::from_slices(&[unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }], &[CFBoolean::new(true).as_ref()]);
    // Made the first time a region or the webcam needs it.
    let mut composer: Option<Composer> = None;
    // The last picture composed, and from which frame and webcam picture: a still screen and
    // webcam are composed once, not every 1/fps.
    let mut composed: Option<(Picture, u64, Option<u64>)> = None;
    let fail = |e: String| inner.delivery.output.lock().unwrap().record_error(e);
    let interval = Duration::from_nanos(1_000_000_000 / fps);
    // Since when the encoder has been full with nothing coming out, and how many had by then.
    let mut full: Option<(Instant, u64)> = None;
    // It keeps more frames than it is given before the first one comes out.
    let mut hoards = false;
    while !inner.stop.load(Ordering::Acquire) {
        let now = inner.clock.elapsed();
        let due = Duration::from_nanos(n * 1_000_000_000 / fps);
        // Sleeps until the slot is due, waking once a frame rather than every few ms.
        if now < due {
            thread::sleep((due - now).min(interval));
            continue;
        }
        let latest = inner.latest.lock().unwrap().clone();
        let Some((frame, frame_number)) = latest else {
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        // Descheduled for more than a frame: skip ahead rather than drift from real time.
        let current = (now.as_nanos() * fps as u128 / 1_000_000_000) as u64;
        if current > n + 1 {
            inner.lagged.fetch_add(current - n, Ordering::Relaxed);
            n = current;
        }
        // The encoder is falling behind: drop this slot rather than queue without bound.
        if inner.delivery.in_flight.load(Ordering::Acquire) >= QUEUED_FRAMES {
            // The one in software, which macOS uses above 4096×2304, waits for a dozen frames
            // before it hands over the first, and holding so many would stop the capture: nothing
            // ever came out. It is told to finish those it has.
            let out = inner.delivery.out.load(Ordering::Relaxed);
            let since = full.filter(|&(_, n)| n == out).map_or_else(Instant::now, |(since, _)| since);
            full = Some((since, out));
            hoards |= !inner.hardware && since.elapsed() >= Duration::from_millis(300);
            if hoards {
                unsafe { inner.session.0.complete_frames(kCMTimeInvalid) };
                full = None;
                if inner.delivery.in_flight.load(Ordering::Acquire) < QUEUED_FRAMES {
                    continue;
                }
            }
            inner.lagged.fetch_add(1, Ordering::Relaxed);
            n += 1;
            continue;
        }
        let overlay = inner.overlay.lock().unwrap().clone();
        let whole = (CVPixelBufferGetWidth(&frame.0) as u32 & !1, CVPixelBufferGetHeight(&frame.0) as u32 & !1);
        // The frame itself when it is all that is recorded (the encoder only reads it).
        let picture = if overlay.is_none() && inner.origin == (0, 0) && whole == inner.input
            && (CVPixelBufferGetWidth(&frame.0) as u32, CVPixelBufferGetHeight(&frame.0) as u32) == whole
        {
            frame
        } else {
            let key = (frame_number, overlay.as_ref().map(|(_, _, n)| *n));
            match &composed {
                Some((picture, f, o)) if (*f, *o) == key => picture.clone(),
                _ => {
                    if composer.is_none() {
                        match Composer::new(inner.output) {
                            Ok(c) => composer = Some(c),
                            Err(e) => {
                                fail(e);
                                break;
                            }
                        }
                    }
                    let composer = composer.as_ref().expect("made above");
                    match composer.compose(&frame.0, (inner.origin, inner.input), overlay.as_ref().map(|(p, r, _)| (&p[..], *r))) {
                        Ok(picture) => {
                            composed = Some((picture.clone(), key.0, key.1));
                            picture
                        }
                        Err(e) => {
                            fail(e);
                            break;
                        }
                    }
                }
            }
        };
        let keyframe = inner.delivery.output.lock().unwrap().take_keyframe_request();
        let time = CMTime { value: n as i64, timescale: fps as i32, flags: CMTimeFlags::Valid, epoch: 0 };
        let duration = CMTime { value: 1, timescale: fps as i32, flags: CMTimeFlags::Valid, epoch: 0 };
        inner.delivery.in_flight.fetch_add(1, Ordering::AcqRel);
        let status = unsafe {
            inner.session.0.encode_frame(
                &picture.0,
                time,
                duration,
                keyframe.then(|| force_key.as_opaque()),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            inner.delivery.in_flight.fetch_sub(1, Ordering::AcqRel);
            fail(format!("{} ({status})", tr!("el codificador H.264 falló", "the H.264 encoder failed")));
            break;
        }
        inner.encoded.fetch_add(1, Ordering::Relaxed);
        n += 1;
    }
}

/// Draws `pixels` (packed BGRA, `rect` sized) onto rows `stride` bytes apart.
fn paste(rows: &mut [u8], stride: usize, rect: PixelRect, pixels: &[u8]) {
    let (x, y, w, h) = (rect.0 as usize, rect.1 as usize, rect.2 as usize, rect.3 as usize);
    for row in 0..h {
        let start = (y + row) * stride + x * 4;
        let Some(dst) = rows.get_mut(start..start + w * 4) else { break };
        dst.copy_from_slice(&pixels[row * w * 4..(row + 1) * w * 4]);
    }
}

/// AAC-LC, 48 kHz stereo: the AudioSpecificConfig, so the file's audio stream can be declared
/// before the first packet arrives.
/// An AAC encoder fed 16-bit stereo PCM, which hands back whole packets.
struct Aac {
    converter: AudioConverterRef,
    /// PCM not yet encoded (less than a packet's worth, between calls).
    pending: Vec<u8>,
    /// Packets made so far, and the samples of silence the encoder puts first.
    packets: u64,
    leading: u64,
}

// The converter is only used under the encoder's lock.
unsafe impl Send for Aac {}

/// What the converter's input callback reads: one packet's worth of PCM, or, at the end,
/// nothing more ever, which makes the converter hand over what it still holds.
struct Input<'a> {
    pcm: &'a [u8],
    given: bool,
    end: bool,
}

/// Status the input callback answers with when it has nothing more for now (not the end).
const NO_MORE_NOW: i32 = 0x6d6f7265; // 'more'

unsafe extern "C-unwind" fn feed(
    _converter: AudioConverterRef,
    packets: NonNull<u32>,
    data: NonNull<AudioBufferList>,
    _descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> i32 {
    let input = unsafe { &mut *(user as *mut Input) };
    unsafe {
        if input.given {
            *packets.as_ptr() = 0;
            // Zero packets and no error is the end of the stream.
            return if input.end { 0 } else { NO_MORE_NOW };
        }
        input.given = true;
        let list = &mut *data.as_ptr();
        list.mNumberBuffers = 1;
        list.mBuffers[0] = AudioBuffer {
            mNumberChannels: CHANNELS as u32,
            mDataByteSize: input.pcm.len() as u32,
            mData: input.pcm.as_ptr().cast_mut().cast(),
        };
        *packets.as_ptr() = (input.pcm.len() / (CHANNELS * 2)) as u32;
    }
    0
}

impl Aac {
    fn new() -> Result<Self, String> {
        let mut pcm = AudioStreamBasicDescription {
            mSampleRate: SAMPLE_RATE as f64,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
            mBytesPerPacket: CHANNELS as u32 * 2,
            mFramesPerPacket: 1,
            mBytesPerFrame: CHANNELS as u32 * 2,
            mChannelsPerFrame: CHANNELS as u32,
            mBitsPerChannel: 16,
            mReserved: 0,
        };
        let mut aac = AudioStreamBasicDescription {
            mSampleRate: SAMPLE_RATE as f64,
            mFormatID: kAudioFormatMPEG4AAC,
            mFormatFlags: 2, // kMPEG4Object_AAC_LC
            mBytesPerPacket: 0,
            mFramesPerPacket: AAC_FRAMES as u32,
            mBytesPerFrame: 0,
            mChannelsPerFrame: CHANNELS as u32,
            mBitsPerChannel: 0,
            mReserved: 0,
        };
        let mut converter: AudioConverterRef = std::ptr::null_mut();
        let status = unsafe { AudioConverterNew(NonNull::from(&mut pcm), NonNull::from(&mut aac), NonNull::from(&mut converter)) };
        if status != 0 || converter.is_null() {
            return Err(format!("{} ({status})", tr!("no se pudo crear el codificador AAC", "could not create the AAC encoder")));
        }
        let mut bitrate = AAC_BITRATE;
        unsafe { AudioConverterSetProperty(converter, kAudioConverterEncodeBitRate, 4, NonNull::from(&mut bitrate).cast()) };
        let mut prime = AudioConverterPrimeInfo { leadingFrames: 0, trailingFrames: 0 };
        let mut size = std::mem::size_of::<AudioConverterPrimeInfo>() as u32;
        let status = unsafe { AudioConverterGetProperty(converter, kAudioConverterPrimeInfo, NonNull::from(&mut size), NonNull::from(&mut prime).cast()) };
        let leading = if status == 0 { u64::from(prime.leadingFrames) } else { 2112 };
        Ok(Self { converter, pending: Vec::new(), packets: 0, leading })
    }

    /// Encodes `pcm` with what was left over; the packets this completes, timed from the
    /// first sample given.
    fn encode(&mut self, pcm: &[u8]) -> Result<Vec<Packet>, String> {
        self.pending.extend_from_slice(pcm);
        let chunk = AAC_FRAMES * CHANNELS * 2;
        let mut packets = Vec::new();
        let mut done = 0;
        while self.pending.len() - done >= chunk {
            let pcm = std::mem::take(&mut self.pending);
            let packet = self.convert(Input { pcm: &pcm[done..done + chunk], given: false, end: false });
            self.pending = pcm;
            done += chunk;
            packets.extend(packet?);
        }
        self.pending.drain(..done);
        Ok(packets)
    }

    /// Encodes what is left, padded with silence to a whole packet, then takes the packets the
    /// encoder still holds (it runs about two packets behind), so the recording keeps its last
    /// samples.
    fn finish(&mut self) -> Result<Vec<Packet>, String> {
        let chunk = AAC_FRAMES * CHANNELS * 2;
        let mut packets = Vec::new();
        if !self.pending.is_empty() {
            let padding = chunk - self.pending.len() % chunk;
            packets.extend(self.encode(&vec![0; padding % chunk])?);
        }
        // Bounded: the encoder holds a few packets, not more.
        for _ in 0..8 {
            match self.convert(Input { pcm: &[], given: true, end: true })? {
                Some(packet) => packets.push(packet),
                None => break,
            }
        }
        Ok(packets)
    }

    /// Runs the converter once on `input`: the packet it makes, if it makes one yet.
    fn convert(&mut self, mut input: Input) -> Result<Option<Packet>, String> {
        let mut out = vec![0u8; 8192];
        let mut list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer { mNumberChannels: CHANNELS as u32, mDataByteSize: out.len() as u32, mData: out.as_mut_ptr().cast() }],
        };
        let mut count = 1u32;
        let mut description = AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: 0 };
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                self.converter,
                Some(feed),
                (&raw mut input).cast(),
                NonNull::from(&mut count),
                NonNull::from(&mut list),
                &mut description,
            )
        };
        if status != 0 && status != NO_MORE_NOW {
            return Err(format!("{} ({status})", tr!("el codificador AAC falló", "the AAC encoder failed")));
        }
        if count == 0 {
            return Ok(None); // still priming, or nothing more at the end
        }
        let bytes = list.mBuffers[0].mDataByteSize as usize;
        // Packet k decodes to the samples from k × 1024 minus the encoder's lead.
        let first = (self.packets * AAC_FRAMES as u64) as i64 - self.leading as i64;
        self.packets += 1;
        Ok(Some(Packet {
            data: out[..bytes].into(),
            time: first * TICKS_PER_SECOND / SAMPLE_RATE as i64,
            duration: AAC_FRAMES as i64 * TICKS_PER_SECOND / SAMPLE_RATE as i64,
            key: true,
            track: 0,
        }))
    }
}

impl Drop for Aac {
    fn drop(&mut self) {
        unsafe { AudioConverterDispose(self.converter) };
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A `size` picture in GPU memory whose pixel (x, y) is [x, y, 7, 255].
    pub fn picture(size: (u32, u32)) -> Picture {
        let pool = Composer::new(size).unwrap();
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        assert_eq!(unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool.pool, NonNull::from(&mut out)) }, kCVReturnSuccess);
        let picture = Picture(unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) });
        with_rows_mut(&picture.0, |rows, stride| {
            for y in 0..size.1 as usize {
                for x in 0..size.0 as usize {
                    rows[y * stride + x * 4..][..4].copy_from_slice(&[x as u8, y as u8, 7, 255]);
                }
            }
        })
        .unwrap();
        picture
    }

    fn pixel(picture: &Picture, x: usize, y: usize) -> [u8; 4] {
        with_rows_mut(&picture.0, |rows, stride| rows[y * stride + x * 4..][..4].try_into().unwrap()).unwrap()
    }

    #[test]
    fn a_region_is_cropped_and_the_webcam_drawn_on_the_gpu_picture() {
        let frame = picture((64, 32));
        // The region 16×8 at (10, 4), a 2×2 white webcam at (3, 5) in it.
        let composer = Composer::new((16, 8)).unwrap();
        let webcam = [255u8; 2 * 2 * 4];
        let out = composer.compose(&frame.0, ((10, 4), (16, 8)), Some((&webcam, (3, 5, 2, 2)))).unwrap();
        assert_eq!((CVPixelBufferGetWidth(&out.0), CVPixelBufferGetHeight(&out.0)), (16, 8));
        assert_eq!(pixel(&out, 0, 0), [10, 4, 7, 255]);
        assert_eq!(pixel(&out, 15, 7), [25, 11, 7, 255]);
        assert_eq!(pixel(&out, 3, 5), [255; 4]);
        assert_eq!(pixel(&out, 4, 6), [255; 4]);
        assert_eq!(pixel(&out, 5, 5), [15, 9, 7, 255]);
        // The captured frame is left as it was, without the crop on it.
        assert!(unsafe { frame.0.attachment(kCVImageBufferCleanApertureKey, std::ptr::null_mut()) }.is_none());
        assert_eq!(pixel(&frame, 13, 9), [13, 9, 7, 255]);
    }

    #[test]
    fn a_region_is_scaled_to_a_smaller_recording_in_the_same_pass() {
        let frame = picture((64, 32));
        // The region 32×16 at (8, 8), recorded at half its size, a 2×2 white webcam at (5, 3).
        let composer = Composer::new((16, 8)).unwrap();
        let webcam = [255u8; 2 * 2 * 4];
        let out = composer.compose(&frame.0, ((8, 8), (32, 16)), Some((&webcam, (5, 3, 2, 2)))).unwrap();
        assert_eq!((CVPixelBufferGetWidth(&out.0), CVPixelBufferGetHeight(&out.0)), (16, 8));
        // Each picture pixel covers two of the region's in each direction: (x, y) comes from
        // around (8 + 2x + 0.5, 8 + 2y + 0.5), whatever filter VideoToolbox uses.
        for (x, y) in [(0, 0), (15, 7), (10, 1)] {
            let [b, g, r, a] = pixel(&out, x, y);
            let near = |got: u8, want: f32| (f32::from(got) - want).abs() <= 1.5;
            assert!(near(b, 8.5 + 2.0 * x as f32) && near(g, 8.5 + 2.0 * y as f32), "({x}, {y}): {b}, {g}");
            assert_eq!((r, a), (7, 255));
        }
        // The webcam goes on after scaling, at its own size.
        assert_eq!(pixel(&out, 5, 3), [255; 4]);
        assert_eq!(pixel(&out, 6, 4), [255; 4]);
        assert_ne!(pixel(&out, 7, 3), [255; 4]);
    }

    #[test]
    fn a_new_encoder_gets_the_cameras_newest_picture_at_once() {
        let settings =
            EncoderSettings { origin: (0, 0), input: (640, 480), output: (320, 240), fps: 30, bitrate: 1_000_000, audio_tracks: 0, overlay: Some(Place::default()) };
        let encoder = Encoder::new(settings, Arc::new(Clock::new()), Arc::new(AtomicBool::new(false)), Arc::default()).unwrap();
        // No picture yet: nothing to hand over.
        let camera = camera::Camera::start_with(|shared, _| {
            while !shared.stopped() {
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }, true, None);
        camera::first_overlay(&camera.shared, &encoder);
        assert!(encoder.inner.overlay.lock().unwrap().is_none());
        // One picture, kept as the newest: the encoder has it, scaled to its place, at once.
        camera.shared.deliver(camera::CameraFrame { width: 64, height: 48, bgra: vec![200; 64 * 48 * 4] }, None);
        camera::first_overlay(&camera.shared, &encoder);
        let (pixels, rect, _) = encoder.inner.overlay.lock().unwrap().clone().expect("handed over");
        assert_eq!(rect, encoder.overlay_rect((64, 48)).unwrap());
        assert_eq!(pixels.len(), rect.2 as usize * rect.3 as usize * 4);
        assert!(pixels.iter().all(|&v| v == 200));
    }

    #[test]
    fn the_webcam_is_placed_in_the_recordings_pixels() {
        let outputs: Arc<Mutex<Outputs>> = Arc::default();
        let settings =
            EncoderSettings { origin: (0, 0), input: (640, 480), output: (320, 240), fps: 30, bitrate: 1_000_000, audio_tracks: 0, overlay: Some(Place::default()) };
        let encoder = Encoder::new(settings, Arc::new(Clock::new()), Arc::new(AtomicBool::new(false)), outputs).unwrap();
        let rect = encoder.overlay_rect((640, 480)).unwrap();
        assert_eq!(rect, camera::overlay_rect((320, 240), (640, 480), Place::default()));
        assert!(rect.0 + rect.2 <= 320 && rect.1 + rect.3 <= 240, "{rect:?}");
    }

    #[test]
    fn aac_packets_come_timed_from_the_first_sample() {
        let mut aac = Aac::new().unwrap();
        // One second of a quiet tone, given in uneven blocks as the mixer does.
        let pcm: Vec<u8> = (0..SAMPLE_RATE as usize)
            .flat_map(|i| {
                let v = ((i as f32 * 0.05).sin() * 3000.0) as i16;
                [v.to_le_bytes(), v.to_le_bytes()].concat()
            })
            .collect();
        let mut packets = Vec::new();
        for block in pcm.chunks(1234 * 4) {
            packets.extend(aac.encode(block).unwrap());
        }
        assert!(packets.len() >= 40, "{} packets", packets.len());
        let step = AAC_FRAMES as i64 * TICKS_PER_SECOND / SAMPLE_RATE as i64;
        // The encoder's lead goes first, so the real start of the sound is at time 0.
        assert_eq!(packets[0].time, -(aac.leading as i64) * TICKS_PER_SECOND / SAMPLE_RATE as i64);
        for pair in packets.windows(2) {
            assert!((pair[1].time - pair[0].time - step).abs() <= 1);
            assert!(!pair[1].data.is_empty());
        }
    }

    #[test]
    fn finishing_the_aac_encoder_keeps_the_last_samples() {
        let mut aac = Aac::new().unwrap();
        // Half a second and a bit, not a whole number of packets.
        let samples = SAMPLE_RATE as usize / 2 + 300;
        let pcm: Vec<u8> = (0..samples).flat_map(|i| [((i as f32 * 0.05).sin() * 3000.0) as i16; 2]).flat_map(i16::to_le_bytes).collect();
        let mut packets = aac.encode(&pcm).unwrap();
        let before = packets.len();
        packets.extend(aac.finish().unwrap());
        assert!(packets.len() > before, "nothing came out at the end");
        // The packets cover every sample given, from time 0 (after the encoder's lead).
        let covered = packets.len() as i64 * AAC_FRAMES as i64 - aac.leading as i64;
        assert!(covered >= samples as i64, "{covered} of {samples} samples");
        let step = AAC_FRAMES as i64 * TICKS_PER_SECOND / SAMPLE_RATE as i64;
        for pair in packets.windows(2) {
            assert!((pair[1].time - pair[0].time - step).abs() <= 1);
        }
    }

    #[test]
    fn a_frame_is_encoded_as_h264() {
        encodes((320, 240));
    }

    /// The size of a 27-inch 5K display, more than the encoder in hardware takes.
    #[test]
    fn a_frame_too_large_for_the_hardware_is_encoded_too() {
        encodes((5120, 2880));
    }

    fn encodes(size: (u32, u32)) {
        let outputs: Arc<Mutex<Outputs>> = Arc::default();
        let settings = EncoderSettings { origin: (0, 0), input: size, output: size, fps: 30, bitrate: 1_000_000, audio_tracks: 0, overlay: None };
        let encoder = Encoder::new(settings, Arc::new(Clock::new()), Arc::new(AtomicBool::new(false)), outputs.clone()).unwrap();
        outputs.lock().unwrap().set_replay(Some(5));
        encoder.push_frame(&picture(size).0);
        // Waits for the encoder's output rather than for a set time: a slow or busy machine (a
        // CI virtual machine) only takes longer. The frame repeats at 30 fps until then.
        let deadline = Instant::now() + Duration::from_secs(30);
        while outputs.lock().unwrap().replay().is_err() {
            assert!(Instant::now() < deadline, "nothing came out of the encoder in 30 s ({:?} frames)", encoder.stats());
            thread::sleep(Duration::from_millis(20));
        }
        let (encoded, _) = encoder.stats();
        drop(encoder);
        assert!(encoded >= 1, "{encoded} frames");
    }
}
