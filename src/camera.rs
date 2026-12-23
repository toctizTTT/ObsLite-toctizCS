//! Webcam sources and the picture-in-picture overlay maths. Capturing from the device is
//! platform code (`platform::camera`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use crate::i18n::tr;

pub use crate::platform::camera::list_devices;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraDevice {
    pub id: String,
    pub name: String,
}

/// Where the webcam overlay goes on the recorded picture, and how big it is, independent of the
/// picture's size. `x` and `y` place it within the room left around it (0 at the left or top
/// edge, 1 at the right or bottom one), so it never leaves the picture; `width` is its share of
/// the picture's width (its height follows the camera's aspect).
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub width: f32,
}

impl Default for Place {
    /// Bottom right, 30 % of the width.
    fn default() -> Self {
        Self { x: 1.0, y: 1.0, width: 0.3 }
    }
}

impl Place {
    /// Smaller than this, the overlay is hard to see and to grab again.
    const MIN_WIDTH: f32 = 0.05;

    /// Within 0–1 (a hand-edited file may say anything).
    fn within(self) -> Self {
        let unit = |v: f32, default: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { default };
        let width = if self.width.is_finite() { self.width.clamp(Self::MIN_WIDTH, 1.0) } else { 0.3 };
        Self { x: unit(self.x, 1.0), y: unit(self.y, 1.0), width }
    }

    /// The place of an overlay drawn at `left`, `top`, `width` × `height` pixels on `picture`
    /// (what dragging it there means).
    pub fn at(picture: (u32, u32), (left, top): (f32, f32), (width, height): (f32, f32)) -> Self {
        let margin = margin(picture) as f32;
        let share = |offset: f32, room: f32| if room > 0.0 { (offset - margin) / room } else { 0.0 };
        let (room_x, room_y) = (picture.0 as f32 - width - 2.0 * margin, picture.1 as f32 - height - 2.0 * margin);
        Self { x: share(left, room_x), y: share(top, room_y), width: width / picture.0.max(1) as f32 }.within()
    }
}

/// The webcam source: which device, and where its overlay goes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "SavedCamera")]
pub struct CameraConfig {
    /// Platform device id (on Windows, the Media Foundation symbolic link).
    pub device: String,
    pub name: String,
    pub place: Place,
}

/// A camera as saved, by older versions too: they had one of four corners and three sizes.
#[derive(Deserialize)]
struct SavedCamera {
    device: String,
    name: String,
    place: Option<Place>,
    corner: Option<String>,
    size: Option<String>,
}

impl From<SavedCamera> for CameraConfig {
    fn from(saved: SavedCamera) -> Self {
        let place = saved.place.unwrap_or_else(|| {
            let (x, y) = match saved.corner.as_deref() {
                Some("TopLeft") => (0.0, 0.0),
                Some("TopRight") => (1.0, 0.0),
                Some("BottomLeft") => (0.0, 1.0),
                _ => (1.0, 1.0),
            };
            let width = match saved.size.as_deref() {
                Some("Small") => 0.2,
                Some("Large") => 0.4,
                _ => 0.3,
            };
            Place { x, y, width }
        });
        Self { device: saved.device, name: saved.name, place: place.within() }
    }
}

/// `(x, y, width, height)` in pixels.
pub type PixelRect = (u32, u32, u32, u32);

/// Space kept between the overlay and the picture's edges.
fn margin(picture: (u32, u32)) -> u32 {
    (picture.0.min(picture.1) as f32 * 0.02) as u32
}

/// The widest an overlay of `aspect` (width / height) can be on `picture`.
pub fn widest(picture: (u32, u32), aspect: f32) -> f32 {
    let room = |side: u32| side.saturating_sub(2 * margin(picture)) as f32;
    room(picture.0).min(room(picture.1) * aspect)
}

/// Overlay rectangle `(x, y, width, height)` for a `camera`-sized image at `place` on a `picture`.
/// Keeps the camera's aspect ratio and even sides, inside the picture with a small margin.
pub fn overlay_rect(picture: (u32, u32), camera: (u32, u32), place: Place) -> PixelRect {
    let margin = margin(picture);
    let mut w = ((picture.0 as f32 * place.width) as u32).min(picture.0.saturating_sub(2 * margin));
    let mut h = (w as u64 * camera.1 as u64 / camera.0.max(1) as u64) as u32;
    let max_h = picture.1.saturating_sub(2 * margin);
    if h > max_h {
        w = (w as u64 * max_h as u64 / h.max(1) as u64) as u32;
        h = max_h;
    }
    let (w, h) = ((w & !1).max(2), (h & !1).max(2));
    let room = |size: u32, side: u32, at: f32| (size.saturating_sub(side + 2 * margin) as f32 * at) as u32;
    let x = (margin + room(picture.0, w, place.x)).min(picture.0.saturating_sub(w));
    let y = (margin + room(picture.1, h, place.y)).min(picture.1.saturating_sub(h));
    (x, y, w, h)
}

/// Bilinear resize of a packed 4-bytes-per-pixel image. It runs for every webcam picture while
/// recording, so where each output column samples from is worked out once, not per pixel and
/// channel, and each pixel's 4 channels are read from two source rows taken as slices.
pub fn resize(src: &[u8], (sw, sh): (u32, u32), (dw, dh): (u32, u32)) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if dw == 0 || dh == 0 {
        return Vec::new();
    }
    let fx = sw as f32 / dw as f32;
    let fy = sh as f32 / dh as f32;
    // For each output column: the byte offsets of its two source pixels in a row, and the
    // weight of the second.
    let columns: Vec<(usize, usize, f32)> = (0..dw)
        .map(|x| {
            let sx = ((x as f32 + 0.5) * fx - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx as usize;
            (x0 * 4, (x0 + 1).min(sw - 1) * 4, sx.fract())
        })
        .collect();
    let mut out = vec![0; dw * dh * 4];
    for (y, row) in out.chunks_exact_mut(dw * 4).enumerate() {
        let sy = ((y as f32 + 0.5) * fy - 0.5).clamp(0.0, (sh - 1) as f32);
        let (y0, ty) = (sy as usize, sy.fract());
        let y1 = (y0 + 1).min(sh - 1);
        let (upper, lower) = (&src[y0 * sw * 4..][..sw * 4], &src[y1 * sw * 4..][..sw * 4]);
        for (pixel, &(x0, x1, tx)) in row.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            let (a, b, c, d) = (&upper[x0..x0 + 4], &upper[x1..x1 + 4], &lower[x0..x0 + 4], &lower[x1..x1 + 4]);
            for i in 0..4 {
                let top = a[i] as f32 + (b[i] as f32 - a[i] as f32) * tx;
                let bottom = c[i] as f32 + (d[i] as f32 - c[i] as f32) * tx;
                pixel[i] = round_byte(top + (bottom - top) * ty);
            }
        }
    }
    out
}

/// Hands a new `encoder` the camera's newest picture, once, before its first frame. Otherwise
/// the webcam only came with the camera's next picture, up to 33 ms later at 30 fps, and the
/// first frames of a recording had no webcam.
pub(crate) fn first_overlay(camera: &CameraShared, encoder: &crate::platform::encoder::Encoder) {
    let Some(frame) = camera.latest.lock().unwrap().clone() else { return };
    let size = (frame.width, frame.height);
    if let Some(rect) = encoder.overlay_rect(size) {
        encoder.push_overlay(rect, resize(&frame.bgra, size, (rect.2, rect.3)));
    }
}

/// `v.round() as u8` for `v` from 0 to 255, without the call to the C library that `round`
/// becomes on x86-64: the whole part, plus one when the rest is a half or more. Both steps are
/// exact, so the result is always the same as `round`'s.
fn round_byte(v: f32) -> u8 {
    let whole = v as u8;
    whole.saturating_add(u8::from(v - whole as f32 >= 0.5))
}

/// One camera picture, top-down BGRA.
pub struct CameraFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

type Sink = Box<dyn Fn(&CameraFrame) + Send>;

pub struct CameraShared {
    pub latest: Mutex<Option<Arc<CameraFrame>>>,
    pub seq: AtomicU64,
    pub error: Mutex<Option<String>>,
    /// Receives every frame while recording.
    pub sink: Mutex<Option<Sink>>,
    /// Set while the window is not shown: pictures are kept but do not wake it.
    pub hidden: AtomicBool,
    /// When the window next wants a picture (`None`: at once), and whether it was already woken
    /// for it since it last said: one wake-up per preview picture, not per camera picture.
    preview_due: Mutex<Option<Instant>>,
    woken: AtomicBool,
    /// Half the time between two preview pictures, in nanoseconds (0 until the window says):
    /// without a recording, camera pictures closer together than that are not needed.
    picture_gap: AtomicU64,
    /// The camera is open: stopping its thread takes a moment. Before (on Linux, while the user
    /// is asked for access) it could take any time.
    opened: AtomicBool,
    stop: AtomicBool,
}

pub struct Camera {
    pub shared: Arc<CameraShared>,
    thread: Option<JoinHandle<()>>,
    /// Disconnected when the thread has ended.
    ended: Receiver<()>,
}

/// How long a camera that stopped while recorded waits before it is opened again.
const RETRY: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });

/// How long removing a camera waits for it to close. It closes within a picture or two, but a
/// driver that stops sending pictures without an error leaves it waiting for the next one.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

impl Camera {
    pub fn start(device: String, repaint: Option<eframe::egui::Context>) -> Self {
        let opened = !crate::platform::camera::OPENING_ASKS_USER;
        Self::start_with(move |shared, repaint| crate::platform::camera::capture(&device, shared, repaint), opened, repaint)
    }

    /// Runs `capture` on a thread of its own: it delivers pictures until it is stopped. If it ends
    /// by itself while it is recorded, it is started again every `RETRY`, so a camera plugged back
    /// in is seen again in the same recording; otherwise the next recording starts it again.
    pub(crate) fn start_with(
        capture: impl Fn(&CameraShared, Option<&eframe::egui::Context>) -> Result<(), String> + Send + 'static,
        opened: bool,
        repaint: Option<eframe::egui::Context>,
    ) -> Self {
        let shared = Arc::new(CameraShared {
            latest: Mutex::new(None),
            seq: AtomicU64::new(0),
            error: Mutex::new(None),
            sink: Mutex::new(None),
            hidden: AtomicBool::new(false),
            preview_due: Mutex::new(None),
            woken: AtomicBool::new(false),
            picture_gap: AtomicU64::new(0),
            opened: AtomicBool::new(opened),
            stop: AtomicBool::new(false),
        });
        let (still_running, ended) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("camera".into())
            .spawn({
                let shared = shared.clone();
                move || {
                    let _still_running = still_running;
                    loop {
                        let result = capture(&shared, repaint.as_ref());
                        if shared.stopped() {
                            break;
                        }
                        // Unplugged, access taken away, or the stream ended: no picture to keep.
                        let why = result.err().unwrap_or_else(|| tr!("la cámara dejó de enviar imágenes", "the camera stopped sending pictures").to_owned());
                        shared.end(why, repaint.as_ref());
                        // Not one the user did not allow (`opened`): it would be asked for again.
                        let ended = Instant::now();
                        let again = || shared.opened.load(Ordering::Relaxed) && shared.sink.lock().unwrap().is_some();
                        // Dropping the camera wakes it.
                        while !shared.stopped() && (ended.elapsed() < RETRY || !again()) {
                            thread::park_timeout(RETRY);
                        }
                        if shared.stopped() {
                            break;
                        }
                    }
                }
            })
            .expect("spawn camera thread");
        Self { shared, thread: Some(thread), ended }
    }
}

impl CameraShared {
    /// Whether the capture thread should stop.
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Called by the capture once the camera is open (the user has answered).
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn set_opened(&self) {
        self.opened.store(true, Ordering::Relaxed);
    }

    /// Called by the window on every pass: when it wants the next picture (`None`: at once).
    pub fn want_picture_at(&self, due: Option<Instant>) {
        *self.preview_due.lock().unwrap() = due;
        self.woken.store(false, Ordering::Relaxed);
    }

    /// Called by the window: it shows a camera picture every `interval` at most.
    pub fn set_preview_interval(&self, interval: Duration) {
        self.picture_gap.store(u64::try_from((interval / 2).as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// How far apart the camera's pictures need to be at least: two for each preview picture,
    /// so that a new one is always ready, or all of them while recording.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn picture_gap(&self) -> Duration {
        if self.sink.lock().unwrap().is_some() {
            return Duration::ZERO;
        }
        Duration::from_nanos(self.picture_gap.load(Ordering::Relaxed))
    }

    /// The camera stopped by itself; `error` says why, until it sends a picture again.
    pub fn ended(&self) -> bool {
        self.error.lock().unwrap().is_some()
    }

    fn end(&self, why: String, repaint: Option<&eframe::egui::Context>) {
        *self.error.lock().unwrap() = Some(why);
        *self.latest.lock().unwrap() = None;
        self.seq.fetch_add(1, Ordering::Relaxed);
        if let Some(ctx) = repaint {
            ctx.request_repaint();
        }
    }

    /// A captured picture: to the recording (if any), then to the preview. Gives back the pixels
    /// of the picture it replaces when nothing else holds them any more, for the next picture to
    /// be copied into: a new buffer of a picture's size for each one cost as much as the copy.
    pub(crate) fn deliver(&self, frame: CameraFrame, repaint: Option<&eframe::egui::Context>) -> Option<Vec<u8>> {
        // Before the picture is drawn: one that is back is not taken off the recording.
        self.error.lock().unwrap().take();
        if let Some(sink) = self.sink.lock().unwrap().as_ref() {
            sink(&frame);
        }
        let replaced = self.latest.lock().unwrap().replace(Arc::new(frame));
        self.seq.fetch_add(1, Ordering::Relaxed);
        if let Some(ctx) = repaint.filter(|_| !self.hidden.load(Ordering::Relaxed))
            && !self.woken.swap(true, Ordering::Relaxed)
        {
            let due = *self.preview_due.lock().unwrap();
            let wait = due.map_or(Duration::ZERO, |d| d.saturating_duration_since(Instant::now()));
            // At least 1 ms: egui answers an immediate request with two repaints.
            ctx.request_repaint_after(wait.max(Duration::from_millis(1)));
        }
        replaced.and_then(|old| Arc::try_unwrap(old).ok()).map(|old| old.bgra)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Nothing more from it goes into a recording, even if its thread lingers.
        *self.shared.sink.lock().unwrap() = None;
        if let Some(t) = &self.thread {
            t.thread().unpark();
        }
        // Waited for, so that it can be opened again at once; but not for long. A camera still
        // waiting for the user's answer, or stuck in its driver, is left to end by itself: waiting
        // for it froze the window, until the user answered or for good.
        if let Some(t) = self.thread.take()
            && self.shared.opened.load(Ordering::Relaxed)
            && self.ended.recv_timeout(CLOSE_WAIT) == Err(RecvTimeoutError::Disconnected)
        {
            let _ = t.join();
        }
    }
}

/// Which camera mode to use, of `modes` as (width, height, frames per second): one at least 25
/// fps if there is one (many webcams offer 720p uncompressed at only 10 fps, and compressed at
/// 30), then the largest up to 1280 wide, which is plenty for an overlay, then the fastest.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn best_mode(modes: impl IntoIterator<Item = (u32, u32, f64)>) -> Option<usize> {
    let rank = |(w, h, fps): (u32, u32, f64)| (fps >= 25.0, u64::from(w) * u64::from(h), (fps * 1000.0) as u64);
    let mut best: Option<(usize, (bool, u64, u64))> = None;
    for (i, mode) in modes.into_iter().enumerate() {
        if mode.0 <= 1280 && best.is_none_or(|(_, b)| rank(mode) > b) {
            best = Some((i, rank(mode)));
        }
    }
    best.map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn picture() -> CameraFrame {
        CameraFrame { width: 2, height: 2, bgra: vec![9; 16] }
    }

    /// Waits up to a second for `done`.
    fn wait_for(done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() && start.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn without_a_recording_camera_pictures_are_needed_twice_per_preview_picture() {
        let camera = Camera::start_with(|shared, _| {
            while !shared.stopped() {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }, true, None);
        let shared = &camera.shared;
        assert_eq!(shared.picture_gap(), Duration::ZERO, "before the window says, all of them");
        shared.set_preview_interval(Duration::from_millis(200));
        assert_eq!(shared.picture_gap(), Duration::from_millis(100));
        *shared.sink.lock().unwrap() = Some(Box::new(|_| {}));
        assert_eq!(shared.picture_gap(), Duration::ZERO, "while recording, all of them");
        *shared.sink.lock().unwrap() = None;
        assert_eq!(shared.picture_gap(), Duration::from_millis(100));
    }

    #[test]
    fn a_camera_that_stopped_comes_back_while_it_is_recorded() {
        for allowed in [true, false] {
            let times = Arc::new(AtomicU64::new(0));
            let camera = Camera::start_with(
                {
                    let times = times.clone();
                    move |shared, _| {
                        if times.fetch_add(1, Ordering::Relaxed) == 0 {
                            return Err("unplugged".into());
                        }
                        while !shared.stopped() {
                            shared.deliver(CameraFrame { width: 2, height: 2, bgra: vec![0; 16] }, None);
                            thread::sleep(Duration::from_millis(5));
                        }
                        Ok(())
                    }
                },
                allowed,
                None,
            );
            thread::sleep(RETRY * 3);
            assert!(camera.shared.ended() && times.load(Ordering::Relaxed) == 1, "opened again with nothing recording it");
            let drawn = Arc::new(AtomicU64::new(0));
            *camera.shared.sink.lock().unwrap() = Some(Box::new({
                let drawn = drawn.clone();
                move |_| _ = drawn.fetch_add(1, Ordering::Relaxed)
            }));
            wait_for(|| drawn.load(Ordering::Relaxed) > 0 || !allowed && times.load(Ordering::Relaxed) > 1);
            // One the user did not allow is not asked for again.
            assert_eq!((camera.shared.ended(), drawn.load(Ordering::Relaxed) > 0), (!allowed, allowed));
        }
    }

    #[test]
    fn removing_a_camera_still_asking_for_access_does_not_wait_for_the_answer() {
        // Linux asks the user for the cameras: the answer may take any time.
        let (answer, answered) = std::sync::mpsc::channel::<()>();
        let camera = Camera::start_with(
            move |shared, _| {
                let _ = answered.recv_timeout(Duration::from_secs(2));
                shared.set_opened();
                Ok(())
            },
            false,
            None,
        );
        let removed = Instant::now();
        drop(camera);
        assert!(removed.elapsed() < Duration::from_millis(500), "the window froze for {:?}", removed.elapsed());
        drop(answer);
    }

    #[test]
    fn removing_a_camera_stuck_in_its_driver_does_not_freeze_the_window() {
        // Waiting for a picture that never comes, without looking at whether it should stop.
        let (release, released) = std::sync::mpsc::channel::<()>();
        let camera = Camera::start_with(
            move |_, _| {
                let _ = released.recv_timeout(Duration::from_secs(10));
                Ok(())
            },
            true,
            None,
        );
        *camera.shared.sink.lock().unwrap() = Some(Box::new(|_| {}));
        let shared = camera.shared.clone();
        let removed = Instant::now();
        drop(camera);
        assert!(removed.elapsed() < CLOSE_WAIT + Duration::from_millis(500), "the window froze for {:?}", removed.elapsed());
        assert!(shared.sink.lock().unwrap().is_none(), "its pictures would still go into the recording");
        drop(release);
    }

    #[test]
    fn a_replaced_picture_gives_its_pixels_back_once_nothing_holds_them() {
        let camera = Camera::start_with(
            |shared, _| {
                while !shared.stopped() {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
            true,
            None,
        );
        let shared = &camera.shared;
        assert_eq!(shared.deliver(picture(), None), None, "nothing replaced");
        assert_eq!(shared.deliver(picture(), None), Some(vec![9; 16]), "the first picture's pixels");
        // The window still holds the newest picture: its pixels stay with it.
        let shown = shared.latest.lock().unwrap().clone();
        assert_eq!(shared.deliver(picture(), None), None);
        assert_eq!(shown.map(|p| p.bgra.len()), Some(16));
    }

    #[test]
    fn a_hidden_window_is_not_woken_for_every_camera_picture() {
        for hidden in [false, true] {
            // A camera that runs until it is removed.
            let camera = Camera::start_with(
                |shared, _| {
                    while !shared.stopped() {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                },
                true,
                None,
            );
            camera.shared.hidden.store(hidden, Ordering::Relaxed);
            let ctx = eframe::egui::Context::default();
            let woken = Arc::new(AtomicU64::new(0));
            ctx.set_request_repaint_callback({
                let woken = woken.clone();
                move |_| {
                    woken.fetch_add(1, Ordering::Relaxed);
                }
            });
            camera.shared.deliver(picture(), Some(&ctx));
            // Minimized or in the tray, about 30 wake-ups a second for nothing.
            assert_eq!(woken.load(Ordering::Relaxed) > 0, !hidden, "hidden: {hidden}");
            assert!(camera.shared.latest.lock().unwrap().is_some(), "kept for when the window shows");
        }
    }

    #[test]
    fn the_window_is_woken_at_the_preview_rate_not_the_cameras() {
        let camera = Camera::start_with(
            |shared, _| {
                while !shared.stopped() {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
            true,
            None,
        );
        camera.shared.want_picture_at(Some(Instant::now() + Duration::from_millis(200)));
        let ctx = eframe::egui::Context::default();
        let delays = Arc::new(Mutex::new(Vec::new()));
        ctx.set_request_repaint_callback({
            let delays = delays.clone();
            move |info| delays.lock().unwrap().push(info.delay)
        });
        // A camera at 30 a second, before the window draws again: woken once, when it is due.
        for _ in 0..6 {
            camera.shared.deliver(picture(), Some(&ctx));
        }
        let woken = delays.lock().unwrap().clone();
        assert_eq!(woken.len(), 1, "woken for every camera picture: {woken:?}");
        assert!(woken[0] > Duration::from_millis(150) && woken[0] <= Duration::from_millis(200), "woken at {:?}", woken[0]);
        assert_eq!(camera.shared.seq.load(Ordering::Relaxed), 6, "pictures are still all kept");
        // The window drew again (for another reason) and still wants it then: the next picture
        // asks again, since that pass may have replaced the wake-up (sooner here, as egui keeps
        // the soonest one asked for since its last pass).
        camera.shared.want_picture_at(Some(Instant::now() + Duration::from_millis(100)));
        camera.shared.deliver(picture(), Some(&ctx));
        assert_eq!(delays.lock().unwrap().len(), 2, "a wake-up replaced by another pass is lost");
    }

    #[test]
    fn a_camera_that_stops_leaves_no_frozen_picture() {
        // Unplugged (an error), or its stream ended (no error).
        for result in [Err("unplugged".to_owned()), Ok(())] {
            let camera = Camera::start_with(
                move |shared, repaint| {
                    shared.deliver(picture(), repaint);
                    result.clone()
                },
                true,
                None,
            );
            wait_for(|| camera.shared.ended());
            assert!(camera.shared.latest.lock().unwrap().is_none(), "its last picture would stay on screen and in recordings");
            assert!(camera.shared.error.lock().unwrap().is_some(), "the user is not told");
            assert_eq!(camera.shared.seq.load(Ordering::Relaxed), 2, "the preview is not told");
        }
    }

    #[test]
    fn a_camera_mode_fast_enough_wins_over_a_slow_one() {
        // Uncompressed 720p at 10 fps listed before compressed 720p at 30.
        assert_eq!(best_mode([(1280, 720, 10.0), (1280, 720, 30.0), (640, 480, 30.0)]), Some(1));
        // Nothing fast enough: the largest.
        assert_eq!(best_mode([(640, 480, 15.0), (1280, 720, 10.0)]), Some(1));
        // Fast enough beats larger, and nothing wider than 1280.
        assert_eq!(best_mode([(1280, 720, 10.0), (640, 360, 30.0), (1920, 1080, 30.0)]), Some(1));
        assert_eq!(best_mode([(1920, 1080, 30.0)]), None);
    }

    #[test]
    fn the_webcam_goes_anywhere_and_stays_inside_the_picture() {
        let pic = (1920, 1080);
        // In the middle, half the width.
        assert_eq!(overlay_rect(pic, (640, 480), Place { x: 0.5, y: 0.5, width: 0.5 }), (480, 180, 960, 720));
        // As large as it goes: the height limits it, and it stays inside.
        let (x, y, w, h) = overlay_rect(pic, (640, 480), Place { x: 1.0, y: 1.0, width: 1.0 });
        assert!(x + w <= 1920 && y + h <= 1080 && h == 1080 - 2 * 21, "{x},{y} {w}×{h}");
        // Where it is drawn gives back where it is.
        for place in [Place::default(), Place { x: 0.25, y: 0.75, width: 0.2 }, Place { x: 0.0, y: 0.0, width: 0.6 }] {
            let (x, y, w, h) = overlay_rect(pic, (1280, 720), place);
            let back = Place::at(pic, (x as f32, y as f32), (w as f32, h as f32));
            assert!((back.x - place.x).abs() < 0.01 && (back.y - place.y).abs() < 0.01, "{place:?} → {back:?}");
            assert!((back.width - place.width).abs() < 0.01, "{place:?} → {back:?}");
        }
        // Dragged past an edge: stopped there.
        assert_eq!(Place::at(pic, (5000.0, -300.0), (384.0, 216.0)), Place { x: 1.0, y: 0.0, width: 0.2 });
    }

    #[test]
    fn a_camera_saved_in_a_corner_stays_there() {
        // Settings from before the webcam could go anywhere: four corners, three sizes.
        let old: CameraConfig = serde_json::from_str(r#"{"device": "d", "name": "Cam", "corner": "TopRight", "size": "Large"}"#).unwrap();
        assert_eq!(old.place, Place { x: 1.0, y: 0.0, width: 0.4 });
        let saved = serde_json::to_string(&old).unwrap();
        assert!(!saved.contains("corner"), "{saved}");
        assert_eq!(serde_json::from_str::<CameraConfig>(&saved).unwrap(), old);
        // A hand edit out of range is brought back.
        let wild: CameraConfig = serde_json::from_str(r#"{"device": "d", "name": "Cam", "place": {"x": 7, "y": -1, "width": 0}}"#).unwrap();
        assert_eq!(wild.place, Place { x: 1.0, y: 0.0, width: 0.05 });
    }

    #[test]
    fn overlay_sits_in_the_corner_with_the_camera_aspect() {
        let pic = (1920, 1080);
        assert_eq!(overlay_rect(pic, (640, 480), Place::default()), (1323, 627, 576, 432));
        assert_eq!(overlay_rect(pic, (1280, 720), Place { x: 0.0, y: 0.0, width: 0.2 }), (21, 21, 384, 216));
        // A tall picture: the overlay is limited by the height.
        let (_, _, w, h) = overlay_rect((400, 200), (640, 480), Place { x: 0.0, y: 0.0, width: 0.4 });
        assert!(h <= 200 - 2 * 4 && w <= 160, "{w}×{h}");
    }

    /// The resize as it was written first, one channel at a time: the reference.
    fn reference_resize(src: &[u8], (sw, sh): (u32, u32), (dw, dh): (u32, u32)) -> Vec<u8> {
        let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
        let mut out = Vec::with_capacity(dw * dh * 4);
        let fx = sw as f32 / dw as f32;
        let fy = sh as f32 / dh as f32;
        for y in 0..dh {
            let sy = ((y as f32 + 0.5) * fy - 0.5).clamp(0.0, (sh - 1) as f32);
            let (y0, ty) = (sy as usize, sy.fract());
            let y1 = (y0 + 1).min(sh - 1);
            for x in 0..dw {
                let sx = ((x as f32 + 0.5) * fx - 0.5).clamp(0.0, (sw - 1) as f32);
                let (x0, tx) = (sx as usize, sx.fract());
                let x1 = (x0 + 1).min(sw - 1);
                for c in 0..4 {
                    let p = |x: usize, y: usize| src[(y * sw + x) * 4 + c] as f32;
                    let top = p(x0, y0) + (p(x1, y0) - p(x0, y0)) * tx;
                    let bottom = p(x0, y1) + (p(x1, y1) - p(x0, y1)) * tx;
                    out.push((top + (bottom - top) * ty).round() as u8);
                }
            }
        }
        out
    }

    #[test]
    fn resize_gives_the_same_bytes_as_the_reference() {
        // Down and up, odd sizes, one pixel wide or high, and the webcam's own sizes.
        for (src, dst) in [
            ((1280, 720), (576, 324)),
            ((1280, 720), (1152, 648)),
            ((640, 480), (1921, 1081)),
            ((7, 5), (3, 2)),
            ((3, 2), (7, 5)),
            ((1, 1), (4, 4)),
            ((5, 1), (2, 3)),
            ((1, 6), (3, 2)),
            ((2, 2), (2, 2)),
        ] {
            let image: Vec<u8> = (0..src.0 as usize * src.1 as usize * 4).map(|i| (i * 7919 % 256) as u8).collect();
            assert!(resize(&image, src, dst) == reference_resize(&image, src, dst), "{src:?} to {dst:?}");
        }
        // Every value from 0 to 255 between two pixels, at many weights, rounds as `round` does.
        for a in 0..=255u8 {
            let image = [a, 255 - a, a / 2, 255, 255 - a, a, 128, 0];
            for w in [2, 3, 5, 9, 17, 100] {
                assert_eq!(resize(&image, (2, 1), (w, 1)), reference_resize(&image, (2, 1), (w, 1)));
            }
        }
        assert!(resize(&[1, 2, 3, 4], (1, 1), (0, 3)).is_empty());
    }

    #[test]
    #[ignore = "timing, run by hand: cargo test --release resize_speed -- --ignored --nocapture"]
    fn resize_speed() {
        let image: Vec<u8> = (0..1280 * 720 * 4).map(|i| (i * 7 % 251) as u8).collect();
        for dst in [(576, 324), (1152, 648), (1920, 1080)] {
            for (name, f) in [("new", resize as fn(&[u8], (u32, u32), (u32, u32)) -> Vec<u8>), ("reference", reference_resize)] {
                let start = std::time::Instant::now();
                for _ in 0..30 {
                    std::hint::black_box(f(&image, (1280, 720), dst));
                }
                println!("1280x720 to {dst:?} {name}: {:.2} ms", start.elapsed().as_secs_f64() * 1e3 / 30.0);
            }
        }
    }

    #[test]
    fn resize_keeps_flat_colour_and_identity() {
        let flat = [10, 20, 30, 255].repeat(4 * 3);
        assert_eq!(resize(&flat, (4, 3), (7, 5)), [10, 20, 30, 255].repeat(7 * 5));
        let img: Vec<u8> = (0..16).collect();
        assert_eq!(resize(&img, (2, 2), (2, 2)), img);
    }
}
