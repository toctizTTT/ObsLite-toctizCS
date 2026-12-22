//! Screen/window capture: the ScreenCast portal gives a PipeWire stream, which GStreamer turns
//! into BGRx frames for the preview, screenshots and the encoder. A recording VA-API can encode
//! takes the frames as DMA-BUFs instead, which stay on the GPU (`gpu`). On X11 each monitor can
//! also be read directly (`x11`), for desktops without the portal.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use super::encoder::{Encoder, EncoderSettings, FrameRef, Outputs, swap_red_blue};
use super::{gpu, portal, x11};
use crate::capture::{
    AudioApp, PREVIEW_DEFAULT_WIDTH, PreviewFrame, RecordConfig, SessionOptions, Source, SourceId, bgra_to_rgba, downscale,
};
use crate::i18n::tr;
use crate::media::Clock;

type Size = (u32, u32);

/// How long a capture taking frames on the GPU waits for the first before taking them in memory.
const NO_GPU_FRAMES: Duration = Duration::from_secs(3);

/// On X11 each monitor, read directly; then the portal's source, whose dialog lets the user
/// choose a screen or window.
pub fn list_sources() -> Vec<Source> {
    let mut sources: Vec<Source> = x11::monitors()
        .into_iter()
        .enumerate()
        .map(|(i, m)| Source {
            id: SourceId::Monitor(i as isize),
            label: tr!("Pantalla {} ({}×{}) {}", "Display {} ({}×{}) {}", i + 1, m.width, m.height, m.name).trim_end().to_owned(),
        })
        .collect();
    sources.push(Source { id: SourceId::Portal, label: tr!("Pantalla o ventana", "Screen or window").to_owned() });
    sources
}

/// Capturing one application's audio is not available on Linux.
pub fn list_audio_apps() -> Vec<AudioApp> {
    Vec::new()
}

pub fn app_running(_pid: u32, _exe: &str) -> bool {
    false
}

/// Forgets the screen or window chosen in the portal, so the next session asks again.
pub fn forget_choice() {
    portal::forget();
}

/// State shared between the capture thread, the audio mixer and the UI (as on Windows).
pub struct Shared {
    pub preview: Mutex<Option<PreviewFrame>>,
    /// Width in screen pixels the preview is drawn at; frames are scaled down to it, not further.
    pub preview_width: AtomicUsize,
    /// Set while the window is not shown (minimized, or covered where the system says so):
    /// nothing would draw the preview, so no preview pictures are made.
    pub preview_hidden: AtomicBool,
    pub frames: AtomicU64,
    /// Drives video and audio timestamps. A pause leaves it running: only the file leaves it out.
    pub clock: Arc<Clock>,
    /// Set once the encoder is running and the clock has started.
    pub encoder_ready: Arc<AtomicBool>,
    pub encoder: Mutex<Option<Encoder>>,
    /// The recording file and replay buffer; they can be turned on before the encoder exists.
    pub outputs: Arc<Mutex<Outputs>>,
    /// Capture size and encoded size, known once the encoder exists.
    pub sizes: Mutex<Option<(Size, Size)>>,
    /// The size the recording was set up for, known once the encoder exists.
    pub recorded_area: Mutex<Option<(u32, u32)>>,
    /// The newest frame, for screenshots: PipeWire only sends frames when something changes.
    last_frame: Mutex<Option<gst::Sample>>,
    finished: AtomicBool,
    error: Mutex<Option<String>>,
    repaint: Option<eframe::egui::Context>,
}

impl Shared {
    fn new(repaint: Option<eframe::egui::Context>) -> Self {
        Self {
            preview: Mutex::new(None),
            preview_width: AtomicUsize::new(PREVIEW_DEFAULT_WIDTH),
            preview_hidden: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            clock: Arc::new(Clock::new()),
            encoder_ready: Arc::new(AtomicBool::new(false)),
            encoder: Mutex::new(None),
            outputs: Arc::default(),
            sizes: Mutex::new(None),
            recorded_area: Mutex::new(None),
            last_frame: Mutex::new(None),
            finished: AtomicBool::new(false),
            error: Mutex::new(None),
            repaint,
        }
    }
}

/// What the capture pipeline does with each frame.
struct Handler {
    shared: Arc<Shared>,
    record: Option<RecordConfig>,
    fps: u32,
    preview_interval: Option<Duration>,
    next_preview: Option<Instant>,
    /// Why handling a frame failed (the encoder could not be made, say), which ends the stream.
    failed: Option<String>,
    /// The GPU could not encode the frames it was sent, so they are taken in memory.
    gpu_failed: bool,
    /// Scales frames on the GPU down for the preview, while they come so.
    scaler: Option<gpu::Scaler>,
}

impl Handler {
    fn new(shared: Arc<Shared>, record: Option<RecordConfig>, fps: u32, preview_fps: u32) -> Self {
        Self {
            shared,
            record,
            fps,
            preview_interval: (preview_fps > 0).then(|| Duration::from_secs_f64(1.0 / preview_fps as f64)),
            next_preview: None,
            failed: None,
            gpu_failed: false,
            scaler: None,
        }
    }

    fn on_frame(&mut self, sample: &gst::Sample) -> Result<(), String> {
        let shared = self.shared.clone();
        let (Some(buffer), Some(size)) = (sample.buffer(), frame_size(sample)) else { return Ok(()) };
        // PipeWire before 1.4 hands on empty buffers, flagged corrupted (GNOME sends them when only
        // the pointer moved, for one): they hold no picture, and reading one past its end panicked.
        if buffer.flags().contains(gst::BufferFlags::CORRUPTED) {
            return Ok(());
        }
        let on_gpu = gpu::on_gpu(sample);
        let layout = rows(buffer, size);
        if !on_gpu && layout.is_none() {
            return Ok(());
        }
        shared.frames.fetch_add(1, Ordering::Relaxed);
        *shared.last_frame.lock().unwrap() = Some(sample.clone());
        if on_gpu {
            self.ensure_encoder(sample, size)?;
            let encoder = shared.encoder.lock().unwrap();
            let Some(enc) = encoder.as_ref() else { return Ok(()) };
            enc.push_gpu_frame(sample);
            if let Some(to) = self.preview_due(size)
                && let Some(scaler) = &mut self.scaler
                && let Some(source) = enc.newest_source()
            {
                scaler.push(&source, to);
            }
            return Ok(());
        }
        let (offset, stride) = layout.expect("checked above");
        let map = buffer.map_readable().map_err(|e| e.to_string())?;
        let frame = FrameRef { data: &map.as_slice()[offset..], size, stride };

        if self.record.is_some() {
            self.ensure_encoder(sample, size)?;
            // Take the push handle out of the encoder's lock and release it before
            // pushing: the stretch runs inside push_frame, and the audio mixer, the
            // webcam and the UI take that lock every frame.
            let handle = shared.encoder.lock().unwrap().as_ref().map(Encoder::push_handle);
            if let Some(handle) = handle {
                handle.push_frame(&frame);
            }
        }

        if let Some((pw, ph)) = self.preview_due(size) {
            let (w, h) = (size.0 as usize, size.1 as usize);
            let mut rgba = downscale(frame.data, (w, h), frame.stride, (pw as usize, ph as usize));
            // `downscale` takes blue first; swapping the small result is cheaper than the frame.
            if red_first(sample) {
                swap_red_blue(&mut rgba);
            }
            show_preview(&shared, (pw, ph), rgba);
        }
        Ok(())
    }

    /// Makes the encoder, if there is none yet, for frames like `sample` (`size`). Not under
    /// `shared.encoder`'s lock: the window, the mixer and the webcam take it every frame, and
    /// making the encoder tries the installed encoders out, which can take seconds.
    fn ensure_encoder(&mut self, sample: &gst::Sample, size: Size) -> Result<(), String> {
        if self.shared.encoder.lock().unwrap().is_some() {
            return Ok(());
        }
        let encoder = self.new_encoder(sample, size)?;
        *self.shared.encoder.lock().unwrap() = Some(encoder);
        Ok(())
    }

    /// The encoder for frames like `sample` (`size`), which starts the recording's clock.
    fn new_encoder(&mut self, sample: &gst::Sample, size: Size) -> Result<Encoder, String> {
        let rec = self.record.as_ref().ok_or("not recording")?;
        // A region is pixel-exact, so the recording is the region itself; Stretch to 16:9
        // only applies to the whole source, as on Windows.
        let (origin, area, is_region) = match crate::capture::recorded_area(rec.region, size)? {
            Some(r) => ((r.x, r.y), (r.width, r.height), true),
            None => ((0, 0), (size.0 & !1, size.1 & !1), false),
        };
        let input = if is_region { area } else { crate::config::canvas_size(rec.stretch_16_9, area) };
        let output = rec.resolution.apply(input);
        let fps = crate::config::fitting_fps(self.fps, output);
        let settings = EncoderSettings {
            origin,
            area,
            input,
            output,
            fps,
            bitrate: rec.quality.bitrate(output.0, output.1, fps),
            audio_tracks: rec.audio_tracks,
            overlay: rec.overlay,
            stretch_16_9: rec.stretch_16_9,
            red_first: red_first(sample),
            gpu: gpu::on_gpu(sample).then(|| sample.clone()),
        };
        let shared = &self.shared;
        let encoder = Encoder::new(settings, shared.clock.clone(), shared.encoder_ready.clone(), shared.outputs.clone())?;
        if let Some(camera) = &rec.camera {
            crate::camera::first_overlay(camera, &encoder);
        }
        *shared.sizes.lock().unwrap() = Some((input, output));
        *shared.recorded_area.lock().unwrap() = Some(area);
        Ok(encoder)
    }

    /// The size to make a preview picture of a `size` frame at, if one is due.
    fn preview_due(&mut self, size: Size) -> Option<Size> {
        let interval = self.preview_interval?;
        if self.shared.preview_hidden.load(Ordering::Relaxed) {
            return None;
        }
        self.next_preview = Some(crate::capture::next_preview_deadline(Instant::now(), self.next_preview, interval, self.fps)?);
        let (w, h) = (size.0 as usize, size.1 as usize);
        let pw = self.shared.preview_width.load(Ordering::Relaxed).clamp(64.min(w), w);
        Some((pw as u32, (h * pw / w).max(1) as u32))
    }

    /// Whether frames can come as DMA-BUFs, and in which formats: when recording, on a GPU that
    /// has encoded such frames, if it has had any.
    fn gpu_formats(&self) -> Option<String> {
        if self.record.is_none() || self.gpu_failed {
            return None;
        }
        if self.shared.encoder.lock().unwrap().as_ref().is_some_and(|e| !e.on_gpu()) {
            return None;
        }
        gpu::formats()
    }
}

/// Shows an RGBA preview picture of `size`.
fn show_preview(shared: &Shared, (w, h): Size, rgba: Vec<u8>) {
    let mut preview = shared.preview.lock().unwrap();
    let changed = crate::capture::set_preview(&mut preview, rgba, [w as usize, h as usize]);
    drop(preview);
    if changed && let Some(ctx) = &shared.repaint {
        crate::capture::repaint_for_picture(ctx);
    }
}

/// Whether the desktop sent red first (RGBx or RGBA) rather than blue (BGRx or BGRA).
fn red_first(sample: &gst::Sample) -> bool {
    let format = sample.caps().and_then(|c| c.structure(0)).and_then(|s| s.get::<&str>("format").ok());
    format.is_some_and(|f| f.starts_with("RGB"))
}

fn frame_size(sample: &gst::Sample) -> Option<Size> {
    let s = sample.caps()?.structure(0)?;
    Some((s.get::<i32>("width").ok()? as u32, s.get::<i32>("height").ok()? as u32))
}

/// Where a picture of `size` has its rows in `buffer`: (where the first starts, bytes from one to
/// the next). The desktop says so with the buffer (`VideoMeta`): rows may be padded, or start further
/// in. Without that they fill it evenly. `None` if they are not all in it.
fn rows(buffer: &gst::BufferRef, (width, height): Size) -> Option<(usize, usize)> {
    let (offset, stride) = match buffer.meta::<gst_video::VideoMeta>() {
        Some(meta) => (*meta.offset().first()?, usize::try_from(*meta.stride().first()?).ok()?),
        None => (0, buffer.size() / height.max(1) as usize),
    };
    let row = width as usize * 4;
    let end = offset.checked_add(stride.checked_mul((height as usize).checked_sub(1)?)?)?.checked_add(row)?;
    (stride >= row && end <= buffer.size()).then_some((offset, stride))
}

pub struct Session {
    pub shared: Arc<Shared>,
    /// Asks the portal and then runs the pipeline; the portal may show a dialog, so this
    /// does not run on the UI thread.
    thread: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    /// The thread is waiting for the portal, which may be the user's answer to its dialog.
    asking: Arc<AtomicBool>,
}

impl Session {
    pub fn start(opts: SessionOptions, repaint: Option<eframe::egui::Context>) -> Result<Self, String> {
        let unavailable = || tr!("esta fuente no está disponible", "this source is not available").to_owned();
        // The portal's source, or a monitor of this X11 desktop (a window is a Windows source).
        let monitor = match opts.source {
            SourceId::Portal => None,
            SourceId::Monitor(i) if (i as usize) < x11::monitors().len() => Some(i as usize),
            SourceId::Monitor(_) | SourceId::Window(_) => return Err(unavailable()),
        };
        gst::init().map_err(|e| e.to_string())?;
        let shared = Arc::new(Shared::new(repaint));
        let stop = Arc::new(AtomicBool::new(false));
        let asking = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new()
            .name("capture".into())
            .spawn({
                let (shared, stop, asking) = (shared.clone(), stop.clone(), asking.clone());
                move || {
                    let result = match monitor {
                        Some(monitor) => screen(monitor, opts, &shared, &stop),
                        None => run(opts, &shared, &stop, &asking),
                    };
                    if let Err(e) = result {
                        *shared.error.lock().unwrap() = Some(e);
                    }
                    shared.finished.store(true, Ordering::Release);
                    if let Some(ctx) = &shared.repaint {
                        ctx.request_repaint();
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { shared, thread: Some(thread), stop, asking })
    }

    /// The capture ended: the source went away, sharing was stopped, or the portal failed.
    pub fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }

    /// Size of the source, once a frame has arrived.
    pub fn source_size(&self) -> Option<(u32, u32)> {
        self.shared.last_frame.lock().unwrap().as_ref().and_then(frame_size)
    }

    /// The size the recording was set up for, once its encoder exists.
    pub fn recorded_area(&self) -> Option<(u32, u32)> {
        *self.shared.recorded_area.lock().unwrap()
    }

    /// The newest captured frame as RGBA pixels: (width, height, pixels).
    pub fn snapshot(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let last = self.shared.last_frame.lock().unwrap();
        let none = || tr!("todavía no hay imagen de la fuente", "there is no image from the source yet").to_owned();
        let sample = last.as_ref().ok_or_else(none)?;
        let (w, h) = frame_size(sample).ok_or_else(none)?;
        if gpu::on_gpu(sample) {
            drop(last);
            let source = self.shared.encoder.lock().unwrap().as_ref().and_then(Encoder::newest_source).ok_or_else(none)?;
            return gpu::download(&source);
        }
        let buffer = sample.buffer().ok_or_else(none)?;
        let (offset, stride) = rows(buffer, (w, h)).ok_or_else(none)?;
        let map = buffer.map_readable().map_err(|e| e.to_string())?;
        let mut rgba = bgra_to_rgba(&map.as_slice()[offset..], w as usize, h as usize, stride);
        if red_first(sample) {
            swap_red_blue(&mut rgba);
        }
        Ok((w, h, rgba))
    }

    /// Stops capturing and hands back the encoder (if recording) so it can be finalized.
    /// The error is whatever made the capture end, if anything.
    pub fn stop(mut self) -> (Option<Encoder>, Option<String>) {
        self.halt();
        let error = self.shared.error.lock().unwrap().take();
        (self.shared.encoder.lock().unwrap().take(), error)
    }

    /// Waits for the capture thread, unless it is waiting for the portal: the user may take any
    /// time to answer its dialog, and waiting froze the window until then. That thread ends by
    /// itself once the portal answers.
    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take()
            && !self.asking.load(Ordering::SeqCst)
        {
            let _ = t.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Portal, then pipeline, until asked to stop or the stream ends. A portal that crashes ends the
/// stream without closing the session (COSMIC's did, every few seconds to minutes): then a new
/// session is started, from the remembered choice so without the dialog, and capture goes on.
fn run(opts: SessionOptions, shared: &Arc<Shared>, stop: &AtomicBool, asking: &AtomicBool) -> Result<(), String> {
    let handler = Arc::new(Mutex::new(Handler::new(shared.clone(), opts.record, opts.fps, opts.preview_fps)));
    loop {
        // Set before looking at `stop`, which `halt` sets before looking at this: either this
        // sees the stop, or `halt` sees the portal is being asked and does not wait for it.
        asking.store(true, Ordering::SeqCst);
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let cast = portal::start(opts.cursor);
        asking.store(false, Ordering::SeqCst);
        let mut cast = cast?;
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let frames = shared.frames.load(Ordering::Relaxed);
        let result = stream(&cast, &handler, stop);
        // Our own failure would only happen again with a new session.
        if stop.load(Ordering::Acquire) || handler.lock().unwrap().failed.is_some() {
            return result;
        }
        // The desktop's `Closed` can come just after the end of the stream. A session that sent
        // no frames is not started again, so a source that cannot work does not loop.
        thread::sleep(Duration::from_millis(500));
        if stop.load(Ordering::Acquire) || cast.was_closed() || shared.frames.load(Ordering::Relaxed) == frames {
            return result;
        }
    }
}

/// Reads the X11 screen's monitor `index` (in `x11::monitors`) until asked to stop, at the
/// session's frame rate: unlike PipeWire, X11 does not say when the picture changes. Without the
/// preview, a session not recording still reads one picture a second, for screenshots.
fn screen(index: usize, opts: SessionOptions, shared: &Arc<Shared>, stop: &AtomicBool) -> Result<(), String> {
    let mut handler = Handler::new(shared.clone(), opts.record, opts.fps, opts.preview_fps);
    let mut grabber = x11::Grabber::new(index, opts.cursor)?;
    let (width, height) = grabber.size();
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", if grabber.red_first() { "RGBx" } else { "BGRx" })
        .field("width", width as i32)
        .field("height", height as i32)
        .build();
    let interval = Duration::from_secs_f64(1.0 / opts.fps.max(1) as f64);
    let mut next = Instant::now();
    while !stop.load(Ordering::Acquire) {
        // Waited for in short steps, so a stop is not kept waiting for up to a second.
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            thread::sleep(wait.min(Duration::from_millis(100)));
            continue;
        }
        let buffer = gst::Buffer::from_mut_slice(grabber.grab()?);
        handler.on_frame(&gst::Sample::builder().buffer(&buffer).caps(&caps).build())?;
        // When behind, pictures are skipped, not made up for.
        next = (next + interval).max(Instant::now());
    }
    Ok(())
}

/// How PipeWire hands frames over.
enum Frames<'a> {
    /// As DMA-BUFs in one of these formats, on the GPU.
    Gpu(&'a str),
    /// In memory, in a format used as it is.
    AsIs,
    /// In memory, converted.
    Converted,
}

/// Runs the pipeline for one portal session until asked to stop or the stream ends.
fn stream(cast: &portal::Cast, handler: &Arc<Mutex<Handler>>, stop: &AtomicBool) -> Result<(), String> {
    // Frames on the GPU spare copying and converting them. When the desktop cannot send them, the
    // GPU cannot encode them, or none come, they come in memory, before anything is recorded.
    let formats = handler.lock().unwrap().gpu_formats();
    if let Some(formats) = formats {
        match stream_as(cast, handler, stop, Frames::Gpu(&formats)) {
            Err(_) if !stop.load(Ordering::Acquire) && handler.lock().unwrap().shared.encoder.lock().unwrap().is_none() => {}
            result => return result,
        }
    }
    // BGRx, BGRA, RGBx and RGBA are used as they are (the canvas keeps the desktop's order), so the
    // only conversion is the encoder's. A desktop that can send none of them gets the picture
    // converted.
    let frames = handler.lock().unwrap().shared.frames.load(Ordering::Relaxed);
    match stream_as(cast, handler, stop, Frames::AsIs) {
        Err(_) if !stop.load(Ordering::Acquire)
            && handler.lock().unwrap().failed.is_none()
            && handler.lock().unwrap().shared.frames.load(Ordering::Relaxed) == frames =>
        {
            stream_as(cast, handler, stop, Frames::Converted)
        }
        result => result,
    }
}

/// `stream`, taking frames as `how` says.
fn stream_as(cast: &portal::Cast, handler: &Arc<Mutex<Handler>>, stop: &AtomicBool, how: Frames) -> Result<(), String> {
    // A desktop may send frames at the display's refresh rate (144 Hz here, on COSMIC) even for
    // a still picture: no more than the session uses are converted or copied.
    let fps = handler.lock().unwrap().fps.max(1);
    let (before, after) = match how {
        Frames::Gpu(formats) => (format!("! video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format={formats} "), ""),
        Frames::AsIs => ("! video/x-raw,format=(string){BGRx,BGRA,RGBx,RGBA} ".to_owned(), ""),
        Frames::Converted => (String::new(), "! videoconvert ! video/x-raw,format=BGRx "),
    };
    let on_gpu = matches!(how, Frames::Gpu(_));
    let pipeline = gst::parse::launch(&format!(
        "pipewiresrc fd={fd} path={node} do-timestamp=true keepalive-time=1000 {before}! videorate max-rate={fps} \
         {after}! appsink name=sink max-buffers=2 drop=true sync=false",
        fd = cast.fd.as_raw_fd(),
        node = cast.node,
    ))
    .map_err(|e| e.to_string())?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "not a pipeline".to_owned())?;
    let sink = pipeline.by_name("sink").and_then(|e| e.downcast::<gst_app::AppSink>().ok()).ok_or("no sink")?;
    {
        let mut handler = handler.lock().unwrap();
        handler.scaler = None;
        if on_gpu && handler.preview_interval.is_some() {
            let shared = handler.shared.clone();
            // Without one there is no preview; the recording goes on.
            handler.scaler = gpu::Scaler::new(move |size, rgba| show_preview(&shared, size, rgba)).ok();
        }
    }
    let frames = handler.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let mut handler = frames.lock().unwrap();
                if let Err(e) = handler.on_frame(&sample) {
                    // Frames on the GPU fail only when it cannot encode them: they come in memory instead.
                    if gpu::on_gpu(&sample) {
                        handler.gpu_failed = true;
                    } else {
                        handler.failed = Some(e);
                    }
                    return Err(gst::FlowError::Error);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let result = watch(&pipeline, handler, stop, on_gpu);
    let _ = pipeline.set_state(gst::State::Null);
    handler.lock().unwrap().scaler = None;
    result
}

/// Plays a capture pipeline until asked to stop or the stream ends. One taking frames on the GPU
/// (`on_gpu`) ends if none comes in its first seconds, before recording.
fn watch(pipeline: &gst::Pipeline, handler: &Arc<Mutex<Handler>>, stop: &AtomicBool, on_gpu: bool) -> Result<(), String> {
    super::encoder::play(pipeline)?;
    let bus = pipeline.bus().ok_or("no bus")?;
    let started = Instant::now();
    let shared = handler.lock().unwrap().shared.clone();
    let frames = shared.frames.load(Ordering::Relaxed);
    let mut result = Ok(());
    while !stop.load(Ordering::Acquire) {
        if on_gpu
            && started.elapsed() > NO_GPU_FRAMES
            && shared.frames.load(Ordering::Relaxed) == frames
            && shared.encoder.lock().unwrap().is_none()
        {
            return Err(tr!("no llegan imágenes a la GPU", "no frames reach the GPU").to_owned());
        }
        let Some(message) = bus.timed_pop_filtered(gst::ClockTime::from_mseconds(100), &[gst::MessageType::Eos, gst::MessageType::Error]) else {
            continue;
        };
        if let gst::MessageView::Error(e) = message.view() {
            result = Err(handler.lock().unwrap().failed.clone().unwrap_or_else(|| e.error().to_string()));
        }
        // End of stream: the window was closed, sharing was stopped from the desktop, or the
        // portal went away.
        break;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Place;
    use crate::config::{Quality, Region, Resolution};

    #[test]
    fn rows_are_read_where_the_desktop_says_they_are() {
        gst::init().unwrap();
        let with_meta = |size: usize, offset: usize, stride: i32| {
            let mut buffer = gst::Buffer::with_size(size).unwrap();
            gst_video::VideoMeta::add_full(buffer.get_mut().unwrap(), gst_video::VideoFrameFlags::empty(), gst_video::VideoFormat::Bgrx, 10, 5, &[offset], &[stride])
                .unwrap();
            buffer
        };
        // 10×5 pixels: rows of 40 bytes, padded to 48.
        assert_eq!(rows(&with_meta(48 * 5, 0, 48), (10, 5)), Some((0, 48)));
        // Starting 64 bytes in: guessed from the size, the rows were 52 bytes apart, a sheared
        // picture.
        assert_eq!(rows(&with_meta(64 + 40 * 5, 64, 40), (10, 5)), Some((64, 40)));
        // No meta: rows fill the buffer evenly; one too small is not read.
        assert_eq!(rows(&gst::Buffer::with_size(40 * 5).unwrap(), (10, 5)), Some((0, 40)));
        assert_eq!(rows(&gst::Buffer::with_size(40 * 5 - 1).unwrap(), (10, 5)), None);
    }

    #[test]
    fn a_recording_takes_frames_on_the_gpu() {
        gst::init().unwrap();
        let recording = |region, overlay| RecordConfig { quality: Quality::Medium, resolution: Resolution::Native, stretch_16_9: false, audio_tracks: 0, region, overlay, camera: None, encoder: crate::capture::EncoderOptions::default() };
        let handler = |record| Handler::new(Arc::new(Shared::new(None)), record, 30, 5);
        // Where VA-API can record them (not in CI), in as many formats as it reads, with a region
        // and the webcam too.
        let region = Region { x: 0, y: 0, width: 640, height: 360 };
        let webcam = Some(Place { x: 1.0, y: 1.0, width: 0.2 });
        for (region, overlay) in [(None, None), (Some(region), None), (None, webcam), (Some(region), webcam)] {
            assert_eq!(handler(Some(recording(region, overlay))).gpu_formats(), gpu::formats());
        }
        // The preview alone is small, and a GPU that failed is not asked again.
        assert_eq!(handler(None).gpu_formats(), None);
        let mut failed = handler(Some(recording(None, None)));
        failed.gpu_failed = true;
        assert_eq!(failed.gpu_formats(), None);
    }

    #[test]
    fn an_empty_or_short_frame_is_skipped_not_read_past_its_end() {
        gst::init().unwrap();
        let caps = gst::Caps::builder("video/x-raw").field("format", "BGRx").field("width", 64i32).field("height", 64i32).build();
        // PipeWire before 1.4 hands on empty buffers (GNOME sends them when only the pointer
        // moved), which made the preview read past the end: a panic, so the whole app ended.
        for buffer in [gst::Buffer::new(), gst::Buffer::with_size(64 * 4 * 10).unwrap()] {
            let mut handler = Handler::new(Arc::new(Shared::new(None)), None, 30, 5);
            let sample = gst::Sample::builder().buffer(&buffer).caps(&caps).build();
            assert!(handler.on_frame(&sample).is_ok());
            assert!(handler.shared.last_frame.lock().unwrap().is_none(), "a screenshot would read it");
        }
    }
}
