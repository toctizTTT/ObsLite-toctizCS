//! Hardware H.264 encoder producing constant-frame-rate MP4.
//!
//! Windows Graphics Capture only delivers frames when the screen changes, so the capture side
//! (and the webcam) just draw into a GPU "canvas" texture. Like OBS's video thread, a producer
//! thread converts the canvas to NV12 at the output size every 1/fps of recording time and
//! queues it; the hardware encoder of the same GPU takes frames from the queue (see `mf`), and
//! the encoded packets are written to the MP4 (see `fmp4`). Pausing leaves the time out of the file
//! only (see `media::Outputs`), so the replay buffer goes on.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_FENCE_FLAG_NONE, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11Device5, ID3D11DeviceContext,
    ID3D11DeviceContext4, ID3D11Fence, ID3D11Multithread, ID3D11Query, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, ResetEvent, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::{BOOL, Interface, PCWSTR};

use crate::camera::{self, PixelRect, Place};
use crate::capture::{EncoderOptions, Placement, placement};
use crate::i18n::tr;
use crate::fmp4::{Format, Mp4};
use crate::media::{self, Audio, Clock, Packet, TICKS_PER_SECOND};
use super::mf::{Aac, Converter, H264, Media, Scaler, VideoEvent, diag_log};
pub use super::mf::list_hardware_encoders_early;

/// Queued NV12 frames (200 ms at 60 fps, about 3 MB each at 1080p), made as they are first
/// needed. If the encoder falls further behind, the oldest queued frame is dropped and counted
/// as lagged.
const FRAME_TEXTURES: usize = 12;
/// Frames kept out of reuse after the encoder takes them: it reads them on another GPU engine
/// and does not report when it is done.
const IN_FLIGHT: usize = 4;
/// How long a conversion is waited for: Windows restarts a GPU that does not answer for 2 s.
const CONVERT_WAIT: Duration = Duration::from_secs(1);
/// How long stopping waits for the encoding threads: draining the encoder takes well under a
/// second.
const STOP_WAIT: Duration = Duration::from_secs(10);

pub struct EncoderSettings {
    /// The recorded part of the source, the frame the recording was set up for.
    pub area: (u32, u32),
    pub input: (u32, u32),
    pub output: (u32, u32),
    pub fps: u32,
    pub bitrate: u32,
    /// Audio tracks to encode: none, the mix, or the mix and each source on its own.
    pub audio_tracks: usize,
    /// Where the webcam goes, if there is one.
    pub overlay: Option<Place>,
    /// Stretch a source narrower than 16:9 to the 16:9 frame at its height.
    pub stretch_16_9: bool,
    /// Advanced encoder tuning options.
    pub options: EncoderOptions,
}

/// A scaler and the frame size it was made for; no scaler if the GPU cannot scale.
type SizedScaler = ((u32, u32), Option<Com<Scaler>>);

/// COM pointer used from several threads; D3D11 devices are free-threaded and the
/// immediate context is multithread-protected (see `capture::keep_last_frame`).
#[derive(Clone)]
pub struct Com<T>(pub T);
unsafe impl<T> Send for Com<T> {}
unsafe impl<T> Sync for Com<T> {}

pub type Outputs = media::Outputs<Mp4>;
pub type PendingFile = media::PendingFile<Mp4>;

/// Synchronization primitive used to wait until the GPU has finished converting a canvas frame.
/// Prefers an OS event-backed `ID3D11Fence` (zero polling) with a `D3D11_QUERY_EVENT` fallback.
enum GpuSync {
    Fence {
        fence: Com<ID3D11Fence>,
        context: Com<ID3D11DeviceContext4>,
        event: HANDLE,
        seq: AtomicU64,
    },
    Query(Com<ID3D11Query>),
}

unsafe impl Send for GpuSync {}
unsafe impl Sync for GpuSync {}

impl Drop for GpuSync {
    fn drop(&mut self) {
        if let Self::Fence { event, .. } = self
            && !event.is_invalid()
        {
            unsafe {
                let _ = CloseHandle(*event);
            }
        }
    }
}

/// The picture being recorded: capture plus webcam, at the capture (or region) size.
struct Canvas {
    texture: Com<ID3D11Texture2D>,
    target: Com<ID3D11RenderTargetView>,
    context: Com<ID3D11DeviceContext>,
    converter: Com<Converter>,
    /// Signals when the GPU has finished a conversion.
    converted: GpuSync,
    /// Set once the first frame has been drawn.
    ready: AtomicBool,
    /// Counts what is drawn on the canvas (a frame, the webcam), under `lock`: a frame due when
    /// it has not changed since the last conversion is that conversion again.
    drawn: AtomicU64,
    /// Keeps each group of GPU commands (a frame with its overlay, or a conversion) together.
    lock: Mutex<()>,
}

/// The newest webcam picture, scaled, where it goes on the canvas, and the screen under it.
struct Overlay {
    picture: Com<ID3D11Texture2D>,
    /// What the screen shows at `rect`, to put back when the webcam moves or stops. A copy of
    /// the webcam's size, made once per screen frame on the GPU.
    under: Com<ID3D11Texture2D>,
    rect: PixelRect,
    /// `under` holds a screen frame (not before the first one).
    saved: bool,
}

impl Overlay {
    /// Keeps what the freshly drawn screen shows at `rect` (with the canvas lock held).
    fn save_under(&mut self, ctx: &ID3D11DeviceContext, canvas: &ID3D11Texture2D) {
        let (x, y, w, h) = self.rect;
        let area = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        unsafe { ctx.CopySubresourceRegion(&self.under.0, 0, 0, 0, 0, canvas, 0, Some(&area)) };
        self.saved = true;
    }

    /// Puts the screen back over the webcam's picture (with the canvas lock held).
    fn restore_under(&self, ctx: &ID3D11DeviceContext, canvas: &ID3D11Texture2D) {
        if self.saved {
            let (x, y, _, _) = self.rect;
            unsafe { ctx.CopySubresourceRegion(canvas, 0, x, y, 0, &self.under.0, 0, None) };
        }
    }
}

/// Draws a webcam picture already scaled to `rect` onto the canvas (with the canvas lock held),
/// once it has a screen frame (`ready`). Moved or resized, the screen first goes back where the
/// webcam was, so a still screen keeps no copy of it there.
fn draw_overlay(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    canvas: &ID3D11Texture2D,
    ready: bool,
    overlay: &mut Option<Overlay>,
    rect: PixelRect,
    pixels: &[u8],
) {
    let (x, y, w, _) = rect;
    if overlay.as_ref().is_none_or(|o| o.rect != rect) {
        if let Some(old) = overlay.take() {
            old.restore_under(ctx, canvas);
        }
        let (Some(picture), Some(under)) = (bgra_texture(device, rect), bgra_texture(device, rect)) else { return };
        let mut new = Overlay { picture, under, rect, saved: false };
        if ready {
            new.save_under(ctx, canvas);
        }
        *overlay = Some(new);
    }
    let picture = &overlay.as_ref().expect("set above").picture.0;
    unsafe {
        ctx.UpdateSubresource(picture, 0, None, pixels.as_ptr().cast(), w * 4, 0);
        if ready {
            ctx.CopySubresourceRegion(canvas, 0, x, y, 0, picture, 0, None);
        }
        ctx.Flush();
    }
}

/// A BGRA texture of `rect`'s size, like the canvas.
fn bgra_texture(device: &ID3D11Device, (_, _, w, h): PixelRect) -> Option<Com<ID3D11Texture2D>> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        ..Default::default()
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.ok()?;
    texture.map(Com)
}

impl Canvas {
    /// Converts the canvas into NV12 frame `slot` and waits until the GPU has done it: the
    /// hardware encoder reads the frame on another GPU engine, without waiting for this
    /// context, so handing it over earlier showed up as half-drawn frames. A GPU that cannot
    /// convert fails the recording: its frames would be empty (green). Returns `drawn` as it was
    /// converted, or `None` if the GPU did not finish (a game that keeps it busy for longer than
    /// `CONVERT_WAIT`) or `stop` came first: the slot may still hold an older picture.
    fn snapshot(&self, slot: usize, stop: &AtomicBool) -> windows::core::Result<Option<u64>> {
        let ctx = &self.context.0;
        let drawn;
        let mut fence_target = None;
        unsafe {
            {
                let _gpu = self.lock.lock().unwrap();
                drawn = self.drawn.load(Ordering::Relaxed);
                self.converter.0.convert(slot)?;
                match &self.converted {
                    GpuSync::Fence { fence, context, event, seq } => {
                        let next = seq.fetch_add(1, Ordering::Relaxed) + 1;
                        let _ = ResetEvent(*event);
                        context.0.Signal(&fence.0, next)?;
                        fence.0.SetEventOnCompletion(next, *event)?;
                        fence_target = Some((fence, *event, next));
                    }
                    GpuSync::Query(query) => {
                        ctx.End(&query.0);
                    }
                }
                ctx.Flush();
            }
            if let Some((fence, event, next)) = fence_target {
                let deadline = Instant::now() + CONVERT_WAIT;
                loop {
                    let _ = WaitForSingleObject(event, 50);
                    if fence.0.GetCompletedValue() >= next {
                        return Ok((!stop.load(Ordering::Acquire)).then_some(drawn));
                    }
                    if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return Ok(None);
                    }
                }
            } else if let GpuSync::Query(query) = &self.converted {
                let deadline = Instant::now() + CONVERT_WAIT;
                loop {
                    let mut done = BOOL(0);
                    ctx.GetData(&query.0, Some((&raw mut done).cast()), size_of::<BOOL>() as u32, 0)?;
                    if done.as_bool() {
                        return Ok(Some(drawn));
                    }
                    if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return Ok(None);
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(Some(drawn))
        }
    }
}

struct Inner {
    canvas: Canvas,
    clock: Arc<Clock>,
    /// Set when the encoder is running; the clock starts then.
    started: Arc<AtomicBool>,
    /// Frames handed to the encoder.
    encoded: AtomicU64,
    /// Frame slots skipped because the machine or the encoder fell behind real time.
    lagged: AtomicU64,
    stop: AtomicBool,
    fps: u64,
    queue: Mutex<FrameQueue>,
    queued: Condvar,
    output: Arc<Mutex<Outputs>>,
    log_enabled: bool,
}

pub struct Encoder {
    inner: Arc<Inner>,
    /// PCM blocks for the audio thread, with their track.
    audio_tx: Option<Sender<(u8, Vec<u8>)>>,
    threads: Vec<JoinHandle<()>>,
    /// The recorded part of the source, the frame the recording was set up for.
    area: (u32, u32),
    input: (u32, u32),
    device: Com<ID3D11Device>,
    /// Where the webcam goes; it can move while recording (see `set_overlay_place`).
    overlay: Mutex<Option<Place>>,
    overlay_texture: Mutex<Option<Overlay>>,
    /// For frames of another size than the recording (a resized window).
    scaler: Mutex<Option<SizedScaler>>,
    /// Stretch a source narrower than 16:9 to the 16:9 frame at its height.
    stretch_16_9: bool,
    /// Name of the H.264 encoder in use, for diagnostics.
    encoder_name: String,
    is_hardware: bool,
    /// Dropped last, after everything that uses Media Foundation.
    _media: Media,
}

impl Encoder {
    /// Creates the encoder and starts `clock` (setting `started`); from then on the clock
    /// drives both video and audio.
    pub fn new(
        device: &ID3D11Device,
        s: EncoderSettings,
        clock: Arc<Clock>,
        started: Arc<AtomicBool>,
        outputs: Arc<Mutex<Outputs>>,
    ) -> Result<Self, String> {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let media = Media::start().map_err(|e| e.to_string())?;
        Self::create(device, s, clock, started, outputs, media)
    }

    fn create(
        device: &ID3D11Device,
        s: EncoderSettings,
        clock: Arc<Clock>,
        started: Arc<AtomicBool>,
        outputs: Arc<Mutex<Outputs>>,
        media: Media,
    ) -> Result<Self, String> {
        let fps = s.fps.max(1);
        let log_enabled = s.options.log_enabled;
        let h264 = H264::new(device, s.output, fps, s.bitrate, s.options)
            .map_err(|e| {
                diag_log(log_enabled, &format!("H.264 encoder init failed: {e}"));
                tr!("no se pudo iniciar el codificador H.264: {}", "could not start the H.264 encoder: {}", e)
            })?;
        let encoder_name = h264.name.clone();
        let is_hardware = h264.is_hardware;
        let requested_aac = s.options.audio_bitrate_kbps.max(96) * 1000;
        let aacs = (0..s.audio_tracks)
            .map(|_| Aac::new(requested_aac, log_enabled).map(Com))
            .collect::<windows::core::Result<Vec<_>>>()
            .map_err(|e| {
                diag_log(log_enabled, &format!("AAC encoder init failed: {e}"));
                e.to_string()
            })?;
        let aac_bitrate = aacs.first().map_or(requested_aac, |a| a.0.bitrate);
        let audio = (!aacs.is_empty()).then(|| Audio { format: Format::aac(aac_bitrate), tracks: aacs.len() });
        outputs.lock().unwrap().set_audio_format(audio);
        let canvas = create_canvas(device, s.input, s.output)?;
        let inner = Arc::new(Inner {
            canvas,
            clock,
            started,
            encoded: AtomicU64::new(0),
            lagged: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            fps: fps as u64,
            queue: Mutex::new(FrameQueue::default()),
            queued: Condvar::new(),
            output: outputs,
            log_enabled,
        });

        let mut threads: Vec<JoinHandle<()>> = Vec::new();
        // A thread that cannot be started stops those already running, which would otherwise
        // hold the hardware encoder and the GPU device for good.
        let spawn = |threads: &mut Vec<JoinHandle<()>>, name: &str, work: Box<dyn FnOnce() + Send>| {
            match thread::Builder::new().name(name.into()).spawn(work) {
                Ok(t) => {
                    threads.push(t);
                    Ok(())
                }
                Err(e) => {
                    inner.stop.store(true, Ordering::Release);
                    inner.queued.notify_all();
                    for t in threads.drain(..) {
                        let _ = t.join();
                    }
                    Err(e.to_string())
                }
            }
        };
        let h264 = Com(h264);
        spawn(&mut threads, "video-encoder", Box::new({
            let inner = inner.clone();
            move || encode_video(&inner, h264)
        }))?;
        spawn(&mut threads, "video-frames", Box::new({
            let inner = inner.clone();
            move || produce_frames(&inner)
        }))?;
        let (audio_tx, audio_rx) = mpsc::channel();
        if !aacs.is_empty() {
            spawn(&mut threads, "audio-encoder", Box::new({
                let inner = inner.clone();
                move || encode_audio(&inner, aacs, audio_rx)
            }))?;
        }

        Ok(Self {
            inner,
            audio_tx: (s.audio_tracks > 0).then_some(audio_tx),
            threads,
            area: s.area,
            input: s.input,
            device: Com(device.clone()),
            overlay: Mutex::new(s.overlay),
            overlay_texture: Mutex::new(None),
            scaler: Mutex::new(None),
            stretch_16_9: s.stretch_16_9,
            encoder_name,
            is_hardware,
            _media: media,
        })
    }

    /// Draws a captured frame onto the canvas, with the webcam on top (capture thread only):
    /// the part of it starting at `region`'s origin, or all of it, scaled to fit if the source
    /// changed size (a resized window).
    pub fn push_frame(&self, source: &ID3D11Texture2D, (w, h): (u32, u32), region: Option<(u32, u32)>) {
        let canvas = &self.inner.canvas;
        let (ctx, dst) = (&canvas.context.0, &canvas.texture.0);
        let _gpu = canvas.lock.lock().unwrap();
        unsafe {
            let placement = placement((w, h), self.input, region);
            if placement == Placement::Copy {
                ctx.CopyResource(dst, source);
            } else if placement == Placement::Scale && self.draw_scaled(source, (w, h)) {
            } else {
                // A region, an odd-sized frame, or a resized window the GPU cannot scale: crop,
                // padding with black what is missing.
                let (left, top) = if let Placement::Crop(origin) = placement { origin } else { (0, 0) };
                let (right, bottom) = ((left + self.input.0).min(w), (top + self.input.1).min(h));
                if (right.saturating_sub(left), bottom.saturating_sub(top)) != self.input {
                    ctx.ClearRenderTargetView(&canvas.target.0, &[0.0, 0.0, 0.0, 1.0]);
                }
                if right > left && bottom > top {
                    let region = D3D11_BOX { left, top, front: 0, right, bottom, back: 1 };
                    ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, source, 0, Some(&region));
                }
            }
            if let Some(overlay) = self.overlay_texture.lock().unwrap().as_mut() {
                // The screen under the webcam first, to put back if it moves before the next frame.
                overlay.save_under(ctx, dst);
                let (x, y, _, _) = overlay.rect;
                ctx.CopySubresourceRegion(dst, 0, x, y, 0, &overlay.picture.0, 0, None);
            }
        }
        canvas.drawn.fetch_add(1, Ordering::Release);
        canvas.ready.store(true, Ordering::Release);
    }

    /// Draws a `size`-sized frame onto the canvas, placed by Stretch to 16:9 when on; false if
    /// the GPU cannot. The scaler is made again only when the size changes.
    fn draw_scaled(&self, source: &ID3D11Texture2D, size: (u32, u32)) -> bool {
        let mut scaler = self.scaler.lock().unwrap();
        if scaler.as_ref().is_none_or(|(made_for, _)| *made_for != size) {
            let canvas = &self.inner.canvas.texture.0;
            let made = Scaler::new(&self.device.0, canvas, size, self.input, place(size, self.input, self.stretch_16_9, self.area)).ok().map(Com);
            *scaler = Some((size, made));
        }
        let Some((_, Some(scaler))) = scaler.as_ref() else { return false };
        scaler.0.draw(&self.inner.canvas.context.0, source).is_ok()
    }

    /// Where a `camera`-sized webcam picture goes on the recording, if there is an overlay.
    pub fn overlay_rect(&self, camera: (u32, u32)) -> Option<PixelRect> {
        self.overlay.lock().unwrap().map(|place| camera::overlay_rect(self.input, camera, place))
    }

    /// Moves or resizes the webcam on the recording: the next webcam picture goes to `place`.
    pub fn set_overlay_place(&self, place: Place) {
        if let Some(current) = self.overlay.lock().unwrap().as_mut() {
            *current = place;
        }
    }

    /// The camera stopped: its last picture is no longer drawn, and the screen under it is put
    /// back at once.
    pub fn clear_overlay(&self) {
        let canvas = &self.inner.canvas;
        let _gpu = canvas.lock.lock().unwrap();
        if let Some(overlay) = self.overlay_texture.lock().unwrap().take() {
            overlay.restore_under(&canvas.context.0, &canvas.texture.0);
            unsafe { canvas.context.0.Flush() };
            canvas.drawn.fetch_add(1, Ordering::Release);
        }
    }

    /// Takes a webcam picture already scaled to `rect` (see `overlay_rect`) and draws it onto
    /// the canvas right away, so the camera keeps moving while the screen does not.
    pub fn push_overlay(&self, rect: PixelRect, pixels: Vec<u8>) {
        let canvas = &self.inner.canvas;
        // In the same order as `push_frame`, which runs on another thread.
        let _gpu = canvas.lock.lock().unwrap();
        let ready = canvas.ready.load(Ordering::Acquire);
        let mut overlay = self.overlay_texture.lock().unwrap();
        draw_overlay(&self.device.0, &canvas.context.0, &canvas.texture.0, ready, &mut overlay, rect, &pixels);
        canvas.drawn.fetch_add(1, Ordering::Release);
    }

    pub fn name(&self) -> &str {
        &self.encoder_name
    }

    pub fn is_hardware(&self) -> bool {
        self.is_hardware
    }

    /// A block of 16-bit PCM for audio track `track` (see `audio::Mixer`).
    pub fn push_audio(&self, track: u8, pcm: Vec<u8>) {
        if let Some(tx) = &self.audio_tx {
            let _ = tx.send((track, pcm));
        }
    }

    /// (frames encoded, frame slots skipped because the machine fell behind).
    pub fn stats(&self) -> (u64, u64) {
        (self.inner.encoded.load(Ordering::Relaxed), self.inner.lagged.load(Ordering::Relaxed))
    }

    /// Ends both streams; what was being recorded still has to be finished.
    pub fn finish(mut self) -> Option<PendingFile> {
        self.stop_threads();
        self.inner.output.lock().unwrap().take_file()
    }

    fn stop_threads(&mut self) {
        self.audio_tx = None;
        self.inner.stop.store(true, Ordering::Release);
        self.inner.queued.notify_all();
        // A hardware encoder that stops answering (a hung driver) would keep its thread waiting
        // for good, and with it the end of the recording and Obs Lite's exit. After a while it is
        // left behind, and the file is finished with what was written.
        let deadline = Instant::now() + STOP_WAIT;
        while self.threads.iter().any(|t| !t.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        for t in self.threads.drain(..).filter(JoinHandle::is_finished) {
            let _ = t.join();
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.stop_threads();
            if let Some(file) = self.inner.output.lock().unwrap().take_file() {
                let _ = file.finish();
            }
        }
    }
}

/// Where a `size`-sized frame goes on a `canvas`-sized one: scaled down to fit, never
/// up, centred (the current behaviour); with Stretch to 16:9 on, the whole canvas, stretching
/// non-uniformly when the shapes differ, as in OBS's Transform > Stretch to 16:9, but only
/// for the frame the recording was set up for (`area`). A window resized while recording
/// no longer matches it, and filling the canvas would squash a widened window or blow up
/// a shrunk one, so it is fitted like Fit instead and keeps its shape. The frame size is
/// made even before the comparison: `area` is always even, so an odd-sized window matches
/// the setup size it is.
fn place(size: (u32, u32), canvas: (u32, u32), stretch: bool, area: (u32, u32)) -> RECT {
    if stretch && (size.0 & !1, size.1 & !1) == area {
        RECT {
            left: 0,
            top: 0,
            right: canvas.0 as i32,
            bottom: canvas.1 as i32,
        }
    } else {
        fit(size, canvas)
    }
}

/// Where a `picture`-sized frame goes on a `canvas`-sized one: scaled down to fit, never up
/// (so text stays sharp), and centred.
fn fit((w, h): (u32, u32), (cw, ch): (u32, u32)) -> RECT {
    let (w, h, cw, ch) = (u64::from(w.max(1)), u64::from(h.max(1)), u64::from(cw), u64::from(ch));
    let (fw, fh) = if w <= cw && h <= ch {
        (w, h)
    } else if cw * h <= ch * w {
        (cw, h * cw / w)
    } else {
        (w * ch / h, ch)
    };
    let (left, top) = ((cw - fw) / 2, (ch - fh) / 2);
    RECT { left: left as i32, top: top as i32, right: (left + fw) as i32, bottom: (top + fh) as i32 }
}

/// The canvas, and its converter to what the encoder takes. A graphics driver that cannot convert
/// it (no proper driver, or a card too old for one) says so, not only its error code.
fn create_canvas(device: &ID3D11Device, size: (u32, u32), output: (u32, u32)) -> Result<Canvas, String> {
    let (texture, target, converted, context) = canvas_texture(device, size).map_err(|e| e.to_string())?;
    let converter = Converter::new(device, &texture, size, output, FRAME_TEXTURES)
        .map_err(|e| tr!("el controlador gráfico no puede convertir el vídeo: {}", "the graphics driver cannot convert the video: {}", e))?;
    Ok(Canvas {
        texture: Com(texture),
        target: Com(target),
        context: Com(context),
        converter: Com(converter),
        converted,
        ready: AtomicBool::new(false),
        drawn: AtomicU64::new(0),
        lock: Mutex::new(()),
    })
}

/// Tries to create a fence + OS event for zero-polling GPU wait; falls back to `D3D11_QUERY_EVENT`.
fn make_gpu_sync(device: &ID3D11Device, context: &ID3D11DeviceContext) -> windows::core::Result<GpuSync> {
    if let (Ok(dev5), Ok(ctx4)) = (device.cast::<ID3D11Device5>(), context.cast::<ID3D11DeviceContext4>()) {
        let mut fence: Option<ID3D11Fence> = None;
        if unsafe { dev5.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence) }.is_ok()
            && let Some(fence) = fence
            && let Ok(event) = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
        {
            return Ok(GpuSync::Fence {
                fence: Com(fence),
                context: Com(ctx4),
                event,
                seq: AtomicU64::new(0),
            });
        }
    }
    let mut query = None;
    unsafe { device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query))? };
    Ok(GpuSync::Query(Com(query.expect("CreateQuery returned no query"))))
}

/// The canvas's texture, the view to draw into it, the sync primitive that tells when a conversion is done
/// and the device's immediate context.
fn canvas_texture(
    device: &ID3D11Device,
    (w, h): (u32, u32),
) -> windows::core::Result<(ID3D11Texture2D, ID3D11RenderTargetView, GpuSync, ID3D11DeviceContext)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    let mut target = None;
    let context;
    let sync;
    unsafe {
        // Capture, the frame producer, the encoder and the window all use this device's immediate
        // context: safe only with its own lock on. Turned on here, not left to the screenshot copy
        // that also needs it, whose failure is ignored.
        context = device.GetImmediateContext()?;
        let _ = context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.as_ref().expect("CreateTexture2D returned no texture");
        device.CreateRenderTargetView(texture, None, Some(&mut target))?;
        sync = make_gpu_sync(device, &context)?;
    }
    Ok((
        texture.expect("CreateTexture2D returned no texture"),
        target.expect("CreateRenderTargetView returned no view"),
        sync,
        context,
    ))
}

/// The video thread: every 1/fps of recording time, converts the canvas into the queue. A
/// canvas nothing was drawn on since the last conversion (a still screen sends no frames) is
/// queued again from that conversion's slot: the same picture, without converting it again.
/// Sub-millisecond waitable timer (Windows 10 1803+) to avoid ~15.6 ms `thread::sleep` jitter.
pub(crate) struct HiResTimer(Option<HANDLE>);

impl HiResTimer {
    pub(crate) fn new() -> Self {
        let h = unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
        }
        .ok();
        Self(h)
    }

    pub(crate) fn sleep(&self, dur: Duration) {
        if dur.is_zero() {
            return;
        }
        if let Some(h) = self.0 {
            let ticks = -(i64::try_from(dur.as_nanos() / 100).unwrap_or(i64::MAX).max(1));
            if unsafe { SetWaitableTimer(h, &ticks, 0, None, None, false) }.is_ok() {
                unsafe { WaitForSingleObject(h, u32::try_from(dur.as_millis()).unwrap_or(u32::MAX).saturating_add(50)) };
                return;
            }
        }
        thread::sleep(dur);
    }
}

impl Drop for HiResTimer {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

fn produce_frames(inner: &Inner) {
    let fps = inner.fps;
    let timer = HiResTimer::new();
    let mut n = 0u64;
    // `drawn` at the last conversion, and its slot.
    let mut last: Option<(u64, usize)> = None;
    while !inner.stop.load(Ordering::Acquire) {
        if !inner.started.load(Ordering::Acquire) || !inner.canvas.ready.load(Ordering::Acquire) {
            timer.sleep(Duration::from_millis(2));
            continue;
        }
        // Read once started: the clock is restarted then.
        let now = inner.clock.elapsed();
        let due = Duration::from_nanos(n * 1_000_000_000 / fps);
        if now < due {
            // Straight to the frame due, but at most 100 ms at a time, so a stop is seen soon.
            timer.sleep((due - now).min(Duration::from_millis(100)));
            continue;
        }
        // Descheduled for more than a frame: skip ahead rather than drift from real time.
        let current = (now.as_nanos() * fps as u128 / 1_000_000_000) as u64;
        if current > n + 1 {
            inner.lagged.fetch_add(current - n, Ordering::Relaxed);
            n = current;
        }
        let unchanged = last.filter(|&(drawn, _)| drawn == inner.canvas.drawn.load(Ordering::Acquire));
        let slot = if let Some((_, slot)) = unchanged {
            let dropped = inner.queue.lock().unwrap().make_room();
            inner.lagged.fetch_add(dropped, Ordering::Relaxed);
            slot
        } else {
            let (slot, dropped) = inner.queue.lock().unwrap().free_slot();
            inner.lagged.fetch_add(dropped, Ordering::Relaxed);
            match inner.canvas.snapshot(slot, &inner.stop) {
                Ok(Some(drawn)) => last = Some((drawn, slot)),
                // Left out: the frames due meanwhile count as lagged, and the last one stays.
                Ok(None) => continue,
                Err(e) => {
                    let what = tr!("la GPU no pudo convertir la imagen", "the GPU could not convert the picture");
                    inner.output.lock().unwrap().record_error(format!("{what}: {e}"));
                    break;
                }
            }
            slot
        };
        inner.queue.lock().unwrap().frames.push_back((n, slot));
        inner.queued.notify_one();
        n += 1;
    }
    inner.queued.notify_all();
}

/// Frames waiting for the encoder, and which NV12 slot each one is in.
#[derive(Default)]
struct FrameQueue {
    /// (frame number, NV12 slot), oldest first.
    frames: VecDeque<(u64, usize)>,
    /// Slots of the last `IN_FLIGHT` frames the encoder took: it may still be reading them.
    taken: VecDeque<usize>,
}

impl FrameQueue {
    /// The first slot no queued or in-flight frame uses, dropping the oldest queued frames if the
    /// encoder is that far behind; also how many were dropped. At most
    /// `FRAME_TEXTURES - IN_FLIGHT - 1` frames stay queued, so with the in-flight ones a slot is
    /// always free. The first, so that while the encoder keeps up the same few are used (and only
    /// those are made).
    fn free_slot(&mut self) -> (usize, u64) {
        let dropped = self.make_room();
        let slot = (0..FRAME_TEXTURES)
            .find(|slot| !self.taken.contains(slot) && !self.frames.iter().any(|&(_, s)| s == *slot))
            .expect("with at most FRAME_TEXTURES - 1 slots in use, one is free");
        (slot, dropped)
    }

    /// Drops the oldest queued frames while there are too many to queue one more; how many.
    fn make_room(&mut self) -> u64 {
        let mut dropped = 0;
        while self.frames.len() >= FRAME_TEXTURES - IN_FLIGHT {
            self.frames.pop_front();
            dropped += 1;
        }
        dropped
    }

    /// The oldest queued frame, for the encoder.
    fn take(&mut self) -> Option<(u64, usize)> {
        let frame = self.frames.pop_front()?;
        self.taken.push_back(frame.1);
        if self.taken.len() > IN_FLIGHT {
            self.taken.pop_front();
        }
        Some(frame)
    }
}

/// The next queued frame; once stopped and empty, `None`.
fn next_frame(inner: &Inner) -> Option<(u64, usize)> {
    let mut queue = inner.queue.lock().unwrap();
    loop {
        if let Some(frame) = queue.take() {
            return Some(frame);
        }
        if inner.stop.load(Ordering::Acquire) {
            return None;
        }
        queue = inner.queued.wait_timeout(queue, Duration::from_millis(20)).unwrap().0;
    }
}

/// Feeds queued frames to the hardware encoder and passes its packets on.
fn encode_video(inner: &Inner, h264: Com<H264>) {
    let h264 = h264.0;
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // Time starts now, so encoder start-up is not counted as lag.
    inner.clock.restart();
    inner.started.store(true, Ordering::Release);
    let fps = inner.fps as i64;
    let mut draining = false;
    loop {
        let event = match h264.next_event() {
            Ok(event) => event,
            Err(e) => {
                diag_log(inner.log_enabled, &format!("video next_event error: {e}"));
                inner.output.lock().unwrap().record_error(e.to_string());
                break;
            }
        };
        match event {
            VideoEvent::NeedInput if !draining => match next_frame(inner) {
                Some((n, slot)) => {
                    if inner.output.lock().unwrap().take_keyframe_request() {
                        h264.force_keyframe();
                    }
                    let texture = inner.canvas.converter.0.texture(slot);
                    // The encoder would not ask again: stop, keeping what was encoded.
                    if let Err(e) = h264.push(texture, n as i64 * TICKS_PER_SECOND / fps, TICKS_PER_SECOND / fps) {
                        diag_log(inner.log_enabled, &format!("video push error: {e}"));
                        inner.output.lock().unwrap().record_error(e.to_string());
                        break;
                    }
                    inner.encoded.fetch_add(1, Ordering::Relaxed);
                }
                None => {
                    draining = true;
                    if h264.drain().is_err() {
                        break;
                    }
                }
            },
            VideoEvent::HaveOutput => match h264.pull() {
                Ok(Some(packet)) => inner.output.lock().unwrap().video(packet, || h264.format()),
                Ok(None) => {}
                // Asking again would fail the same way, forever on the software encoder.
                Err(e) => {
                    diag_log(inner.log_enabled, &format!("video pull error: {e}"));
                    inner.output.lock().unwrap().record_error(e.to_string());
                    break;
                }
            },
            VideoEvent::Drained => break,
            _ => {}
        }
    }
}

/// Encodes the mixer's PCM to AAC until the encoder is finished.
/// The audio thread: encodes each track's PCM blocks with that track's encoder.
fn encode_audio(inner: &Inner, aacs: Vec<Com<Aac>>, rx: Receiver<(u8, Vec<u8>)>) {
    let mut aacs: Vec<Aac> = aacs.into_iter().map(|a| a.0).collect();
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let tagged = |track: u8, packets: Vec<Packet>| packets.into_iter().map(|p| Packet { track, ..p }).collect();
    for (track, pcm) in rx {
        let Some(aac) = aacs.get_mut(usize::from(track)) else { continue };
        match aac.encode(&pcm) {
            Ok(packets) => inner.output.lock().unwrap().audio(tagged(track, packets)),
            Err(e) => {
                diag_log(inner.log_enabled, &format!("audio encode error (track {track}): {e}"));
                inner.output.lock().unwrap().record_error(e.to_string());
            }
        }
    }
    for (track, aac) in (0..).zip(&mut aacs) {
        if let Ok(packets) = aac.drain() {
            inner.output.lock().unwrap().audio(tagged(track, packets));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(r: RECT) -> (i32, i32, i32, i32) {
        (r.left, r.top, r.right, r.bottom)
    }

    #[test]
    fn the_canvas_turns_on_the_device_lock_itself() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
        unsafe {
            let mut device = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None)
                .is_err()
            {
                return eprintln!("skipped, no GPU");
            }
            let device = device.unwrap();
            let lock = device.GetImmediateContext().unwrap().cast::<ID3D11Multithread>().unwrap();
            // As when the screenshot copy, which used to be the only one to turn it on, failed.
            assert!(!lock.GetMultithreadProtected().as_bool());
            if let Err(e) = create_canvas(&device, (320, 180), (320, 180)) {
                return eprintln!("skipped, no GPU video processor: {e}");
            }
            assert!(lock.GetMultithreadProtected().as_bool());
        }
    }

    #[test]
    fn a_moved_webcam_leaves_the_screen_behind_it() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
            D3D11_USAGE_STAGING, D3D11CreateDevice,
        };
        const GREY: [u8; 4] = [128, 128, 128, 255];
        const MAGENTA: [u8; 4] = [255, 0, 255, 255];
        let mut device = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        if unsafe { D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None) }
            .is_err()
        {
            return eprintln!("skipped, no GPU");
        }
        let device = device.unwrap();
        let ctx = unsafe { device.GetImmediateContext() }.unwrap();
        // A still 64×64 screen, all grey.
        let canvas = bgra_texture(&device, (0, 0, 64, 64)).unwrap();
        unsafe { ctx.UpdateSubresource(&canvas.0, 0, None, GREY.repeat(64 * 64).as_ptr().cast(), 64 * 4, 0) };
        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 64,
                Height: 64,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut staging = None;
            unsafe {
                device.CreateTexture2D(&desc, None, Some(&mut staging)).unwrap();
                let staging = staging.unwrap();
                ctx.CopyResource(&staging, &canvas.0);
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
                let at = map.pData.cast::<u8>().add(y * map.RowPitch as usize + x * 4);
                let value = [*at, *at.add(1), *at.add(2), *at.add(3)];
                ctx.Unmap(&staging, 0);
                value
            }
        };
        let mut overlay = None;
        let draw = |overlay: &mut Option<Overlay>, rect: PixelRect| {
            let pixels = MAGENTA.repeat(rect.2 as usize * rect.3 as usize);
            draw_overlay(&device, &ctx, &canvas.0, true, overlay, rect, &pixels);
        };
        draw(&mut overlay, (0, 0, 16, 16));
        assert_eq!(pixel(5, 5), MAGENTA);
        // Moved, then resized, with no new screen frame in between.
        draw(&mut overlay, (32, 32, 16, 16));
        assert_eq!(pixel(5, 5), GREY, "the first place shows the screen again");
        assert_eq!(pixel(40, 40), MAGENTA);
        draw(&mut overlay, (32, 32, 24, 24));
        assert_eq!(pixel(52, 52), MAGENTA);
        // The camera stops: the screen comes back at once.
        overlay.take().unwrap().restore_under(&ctx, &canvas.0);
        assert_eq!(pixel(40, 40), GREY);
        assert_eq!(pixel(52, 52), GREY);
    }

    #[test]
    fn a_slot_is_never_reused_while_queued_or_in_flight() {
        // The encoder falls behind for 20 frames (the queue fills and drops), then catches up.
        let mut queue = FrameQueue::default();
        let mut taken: Vec<usize> = Vec::new();
        for n in 0..2000u64 {
            let (slot, _) = queue.free_slot();
            assert!(!queue.frames.iter().any(|&(_, s)| s == slot), "frame {n}: slot {slot} is queued");
            let in_flight = &taken[taken.len().saturating_sub(IN_FLIGHT)..];
            assert!(!in_flight.contains(&slot), "frame {n}: slot {slot} is still being read");
            queue.frames.push_back((n, slot));
            for _ in 0..if n / 20 % 2 == 0 { 0 } else { 1 + n % 2 } {
                if let Some((_, s)) = queue.take() {
                    taken.push(s);
                }
            }
        }
    }

    #[test]
    fn an_encoder_that_keeps_up_uses_only_the_slots_in_flight_and_one_more() {
        // Each frame is taken as soon as it is queued: only these slots' textures are ever made.
        let mut queue = FrameQueue::default();
        let mut used = std::collections::BTreeSet::new();
        for n in 0..1000u64 {
            let (slot, dropped) = queue.free_slot();
            assert_eq!(dropped, 0);
            used.insert(slot);
            queue.frames.push_back((n, slot));
            queue.take();
        }
        assert_eq!(used, (0..=IN_FLIGHT).collect());
    }

    #[test]
    fn a_slot_queued_again_for_an_unchanged_canvas_is_not_overwritten() {
        // As the frame producer does: the canvas changes every 7th frame, and in between the
        // last conversion's slot is queued again. The encoder falls behind now and then.
        let mut queue = FrameQueue::default();
        let mut taken: Vec<usize> = Vec::new();
        let mut last = None;
        for n in 0..2000u64 {
            let slot = match last {
                Some(slot) if n % 7 != 0 => {
                    queue.make_room();
                    slot
                }
                _ => {
                    let (slot, _) = queue.free_slot();
                    // A new conversion: nothing may still use the slot it overwrites.
                    assert!(!queue.frames.iter().any(|&(_, s)| s == slot), "frame {n}: slot {slot} is queued");
                    let in_flight = &taken[taken.len().saturating_sub(IN_FLIGHT)..];
                    assert!(!in_flight.contains(&slot), "frame {n}: slot {slot} is still being read");
                    last = Some(slot);
                    slot
                }
            };
            queue.frames.push_back((n, slot));
            assert!(queue.frames.len() < FRAME_TEXTURES - IN_FLIGHT + 1, "frame {n}: the queue keeps its limit");
            for _ in 0..if n / 20 % 2 == 0 { 0 } else { 1 + n % 2 } {
                if let Some((_, s)) = queue.take() {
                    taken.push(s);
                }
            }
        }
    }

    #[test]
    fn a_resized_window_is_scaled_down_to_fit_and_centred() {
        let canvas = (1280, 720);
        assert_eq!(rect(fit((1280, 720), canvas)), (0, 0, 1280, 720), "same size");
        assert_eq!(rect(fit((2560, 1440), canvas)), (0, 0, 1280, 720), "larger, same shape");
        assert_eq!(rect(fit((2560, 720), canvas)), (0, 180, 1280, 540), "wider: bands above and below");
        assert_eq!(rect(fit((1280, 1440), canvas)), (320, 0, 960, 720), "taller: bands at the sides");
        assert_eq!(rect(fit((640, 360), canvas)), (320, 180, 960, 540), "smaller: centred, not enlarged");
        assert_eq!(rect(fit((1600, 500), canvas)), (0, 160, 1280, 560), "wider than the canvas only: 1280 × 400");
    }

    #[test]
    fn stretch_to_screen_fills_the_whole_canvas() {
        let canvas = (1920, 1080);
        let area = (1350, 1080);
        assert_eq!(
            rect(place((1350, 1080), canvas, true, area)),
            (0, 0, 1920, 1080)
        );
        // An odd-sized window: the frame is made even before it is compared with the
        // setup size, so it is stretched like the even frame it is.
        assert_eq!(
            rect(place((1351, 1081), canvas, true, area)),
            (0, 0, 1920, 1080)
        );
        assert_eq!(
            rect(place((2560, 1440), canvas, true, (2560, 1440))),
            (0, 0, 1920, 1080)
        );
        assert_eq!(
            rect(place((1350, 1080), canvas, false, area)),
            (285, 0, 1635, 1080),
            "fit centres the narrower source"
        );
        assert_eq!(
            rect(place((640, 360), canvas, false, (640, 360))),
            (640, 360, 1280, 720),
            "fit never enlarges"
        );
        // A portrait source on its 16:9 frame, capped at 3840x2160 by the macroblock budget.
        assert_eq!(
            rect(place((1440, 2560), (3840, 2160), true, (1440, 2560))),
            (0, 0, 3840, 2160)
        );
        // A window resized while recording no longer matches the setup size: it is fitted,
        // not stretched to fill, so a widened window is not squashed and a shrunk one is
        // not blown up.
        assert_eq!(rect(place((1600, 1080), canvas, true, area)), (160, 0, 1760, 1080), "widened window fitted, centred");
        assert_eq!(rect(place((1000, 1080), canvas, true, area)), (460, 0, 1460, 1080), "shrunk window fitted, centred");
    }
}
