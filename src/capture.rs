//! Capture sources, recording settings and picture helpers shared by every platform. The
//! capture session itself is platform code (`platform::capture`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::camera::{CameraShared, Place};
use crate::config::{EncoderPreference, EncoderPreset, Quality, RateControl, Region, Resolution};
use crate::i18n::tr;

pub use crate::platform::capture::{Session, app_running, list_audio_apps, list_sources};
#[cfg(any(windows, target_os = "macos"))]
pub use crate::platform::capture::{window_open, window_owner};
#[cfg(target_os = "linux")]
pub use crate::platform::capture::forget_choice;
#[cfg(target_os = "macos")]
pub use crate::platform::capture::audio_app;
#[cfg(target_os = "macos")]
pub use crate::platform::capture::{listed_audio_apps, listed_sources, listing, set_listing_repaint};

/// The process of the application called `exe`, if it has a window.
#[cfg(not(target_os = "macos"))]
pub fn audio_app(exe: &str) -> Option<u32> {
    list_audio_apps().into_iter().find(|a| a.exe.eq_ignore_ascii_case(exe)).map(|a| a.pid)
}

/// Asks for one repaint, for a new picture to show. egui answers an immediate request with two
/// repaints (to let layout settle), which a picture does not need; pictures arrive several times
/// a second, so the second one would be most of the idle drawing.
pub fn repaint_for_picture(ctx: &eframe::egui::Context) {
    ctx.request_repaint_after(Duration::from_millis(1));
}

/// The part of a `size` source that is recorded or captured: all of it without a region. A region
/// that no longer fits the source (a window made smaller) is an error: recording the whole
/// source instead would show what the region was drawn to leave out.
pub fn recorded_area(region: Option<Region>, size: (u32, u32)) -> Result<Option<Region>, String> {
    match region {
        None => Ok(None),
        Some(region) => region
            .fit(size)
            .map(Some)
            .ok_or_else(|| tr!("la región ya no cabe en la fuente; selecciónala de nuevo", "the region no longer fits the source; select it again").to_owned()),
    }
}

/// Preview width until the UI reports how wide the preview is drawn.
pub(crate) const PREVIEW_DEFAULT_WIDTH: usize = 640;

/// When the next preview picture is due if the frame captured `now` makes one, or `None` if it
/// does not, with frames captured `fps` times a second and the last picture due at `next`. A frame
/// up to half a capture frame early counts: frames come a little early or late, and a preview at
/// the capture rate would otherwise skip about every other one. The schedule advances on the
/// preview's own clock, so late frames do not lower its rate; after a whole interval without a
/// picture it starts again from `now` instead of catching up.
pub(crate) fn next_preview_deadline(
    now: Instant,
    next: Option<Instant>,
    interval: Duration,
    fps: u32,
) -> Option<Instant> {
    let due = next.unwrap_or(now);
    if now + Duration::from_secs_f64(0.5 / f64::from(fps.max(1))) < due {
        return None;
    }
    let following = due + interval;
    Some(if following > now { following } else { now + interval })
}

// Windows and macOS list displays and windows themselves; on Linux the portal picks them.
#[cfg_attr(target_os = "linux", allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceId {
    Monitor(isize),
    Window(isize),
    /// Chosen by the user in the ScreenCast portal's dialog.
    #[cfg(target_os = "linux")]
    Portal,
}

#[derive(Clone, Debug)]
pub struct Source {
    pub id: SourceId,
    pub label: String,
}

/// An application whose audio can be captured on its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioApp {
    pub pid: u32,
    /// Executable name, e.g. "Spotify.exe": what the settings remember.
    pub exe: String,
    pub title: String,
}

/// Advanced encoder tuning options passed through to the platform encoder.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct EncoderOptions {
    pub preference: EncoderPreference,
    /// Custom video bitrate in Kbps (`0` = automatic from `Quality`).
    pub video_bitrate_kbps: u32,
    pub rate_control: RateControl,
    pub keyframe_interval_secs: u32,
    pub preset: EncoderPreset,
    pub audio_bitrate_kbps: u32,
    pub log_enabled: bool,
}

impl Default for EncoderOptions {
    fn default() -> Self {
        Self {
            preference: EncoderPreference::Auto,
            video_bitrate_kbps: 0,
            rate_control: RateControl::Vbr,
            keyframe_interval_secs: 2,
            preset: EncoderPreset::LowLatency,
            audio_bitrate_kbps: 192,
            log_enabled: false,
        }
    }
}

#[derive(Clone)]
pub struct RecordConfig {
    pub quality: Quality,
    pub resolution: Resolution,
    /// Stretch a source narrower than 16:9 to the 16:9 frame at its height.
    // Not on macOS yet: the option is hidden there.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub stretch_16_9: bool,
    /// Audio tracks: none, the mix, or the mix and each source on its own.
    pub audio_tracks: usize,
    pub region: Option<Region>,
    pub overlay: Option<Place>,
    /// The camera whose picture goes there: its newest picture is handed to the encoder as soon
    /// as it is made (see `camera::first_overlay`).
    pub camera: Option<Arc<CameraShared>>,
    /// Advanced encoder settings (Windows Media Foundation consumes all fields).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub encoder: EncoderOptions,
}

pub struct PreviewFrame {
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
    pub seq: u64,
}

/// Puts a new preview picture in `preview`, unless it is the one already there; says whether it
/// did. Drawing our window makes the desktop present a new frame, even with the window hidden
/// from capture, so a picture that only repeats the last one would draw the window again, and
/// that would bring the next one: on a still screen this kept the window drawing at the
/// preview's rate.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn set_preview(preview: &mut Option<PreviewFrame>, rgba: Vec<u8>, size: [usize; 2]) -> bool {
    if preview.as_ref().is_some_and(|p| p.size == size && p.rgba == rgba) {
        return false;
    }
    let seq = preview.as_ref().map_or(0, |p| p.seq + 1);
    *preview = Some(PreviewFrame { size, rgba, seq });
    true
}

pub struct SessionOptions {
    pub source: SourceId,
    pub fps: u32,
    pub cursor: bool,
    /// Preview updates per second; 0 disables the preview.
    pub preview_fps: u32,
    pub record: Option<RecordConfig>,
}

/// Area-average downscale of BGRA rows (`pitch` bytes apart) to `size` opaque RGBA. Every
/// source pixel counts, so text stays legible; picking one pixel per block did not. This runs
/// for every preview picture, so the rows of each output row are first added up as plain
/// numbers (which the compiler vectorizes), and only then grouped into output columns.
pub(crate) fn downscale(bgra: &[u8], (w, h): (usize, usize), pitch: usize, size: (usize, usize)) -> Vec<u8> {
    let (pw, ph) = size;
    // Source column x belongs to output column x * pw / w; `starts[c]..starts[c + 1]` are
    // the source columns of output column c (empty when the preview is wider than the source).
    let starts: Vec<usize> = (0..=pw).map(|c| (c * w).div_ceil(pw)).collect();
    // The mean is the sum divided by the rows, then by the columns (each rounded down, the same
    // as dividing by both at once), by multiplying: a division per colour took half the time.
    let column_magic: Vec<u64> = starts.windows(2).map(|span| magic(span[1] - span[0])).collect();
    let columns = starts.windows(2).map(|s| s[1] - s[0]).max().unwrap_or(0) as u64;
    let mut rows = vec![0u32; w * 4];
    let mut rgba = Vec::with_capacity(pw * ph * 4);
    for y in 0..ph {
        let (top, bottom) = (y * h / ph, ((y + 1) * h / ph).max(y * h / ph + 1));
        // A preview is at least 64 pixels wide (or as wide as the source) and keeps its shape, so
        // for a source up to 65536 wide an output pixel covers at most 2049 rows and 1024 columns,
        // and `magic` is exact (see its comment).
        let r = (bottom - top) as u64;
        debug_assert!(255 * r * r * columns < 1 << MAGIC_SHIFT && 255 * columns * columns < 1 << MAGIC_SHIFT && columns <= 1024);
        let row_magic = magic(bottom - top);
        rows.fill(0);
        for sy in top..bottom {
            for (sum, &v) in rows.iter_mut().zip(&bgra[sy * pitch..sy * pitch + w * 4]) {
                *sum += v as u32;
            }
        }
        for (span, &column_magic) in starts.windows(2).zip(&column_magic) {
            let mut bgr = [0u32; 3];
            for px in rows[span[0] * 4..span[1] * 4].as_chunks::<4>().0 {
                bgr = [bgr[0] + px[0], bgr[1] + px[1], bgr[2] + px[2]];
            }
            let mean = |sum: u32| ((((sum as u64 * row_magic) >> MAGIC_SHIFT) * column_magic) >> MAGIC_SHIFT) as u8;
            rgba.extend_from_slice(&[mean(bgr[2]), mean(bgr[1]), mean(bgr[0]), 255]);
        }
    }
    rgba
}

const MAGIC_SHIFT: u32 = 42;

/// `(x * magic(d)) >> MAGIC_SHIFT` is `x / d` (rounded down) for every `x` with `x * d` below
/// 2^42: a sum of `r` rows of `c` pixels is at most 255·r·c, divided first by `r`, and
/// 255·2049²·1024 is below that; the product stays below 2^64 while `c` is at most 1024.
fn magic(d: usize) -> u64 {
    (1u64 << MAGIC_SHIFT).div_ceil(d.max(1) as u64)
}

/// Converts BGRA rows (`pitch` bytes apart) into tightly packed opaque RGBA.
pub(crate) fn bgra_to_rgba(bgra: &[u8], width: usize, height: usize, pitch: usize) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in bgra.chunks(pitch).take(height) {
        for px in row[..width * 4].as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    rgba
}

/// Cuts `region` out of a packed RGBA image that is `width` pixels wide.
pub fn crop_rgba(rgba: &[u8], width: u32, region: Region) -> Vec<u8> {
    let (x, w) = (region.x as usize * 4, region.width as usize * 4);
    let rows = rgba.chunks(width as usize * 4).skip(region.y as usize).take(region.height as usize);
    rows.flat_map(|row| &row[x..x + w]).copied().collect()
}

/// How a captured frame goes onto a recording `input` pixels in size.
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    /// The frame is the recording's size.
    Copy,
    /// Copy what fits from this corner of the frame, black where it does not cover.
    Crop((u32, u32)),
    /// A window resized while recording: scale it to fit.
    Scale,
}

/// Where a `frame`-sized picture goes: `region` is the top-left corner of the recorded region,
/// if there is one. A recording is even-sized, so an odd frame loses its last column or row.
#[cfg(any(windows, test))]
pub(crate) fn placement(frame: (u32, u32), input: (u32, u32), region: Option<(u32, u32)>) -> Placement {
    match region {
        Some((0, 0)) | None if frame == input => Placement::Copy,
        Some(origin) => Placement::Crop(origin),
        None if (frame.0 & !1, frame.1 & !1) == input => Placement::Crop((0, 0)),
        None => Placement::Scale,
    }
}

/// Writes an RGBA image as a new PNG, refusing a path another save already took.
pub fn write_png(path: &std::path::Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create_new(path).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(rgba).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_picture_that_repeats_the_last_one_is_not_shown_again() {
        let mut preview = None;
        assert!(set_preview(&mut preview, vec![1; 16], [2, 2]));
        assert_eq!(preview.as_ref().map(|p| p.seq), Some(0));
        // The same picture again: nothing to draw.
        assert!(!set_preview(&mut preview, vec![1; 16], [2, 2]));
        assert_eq!(preview.as_ref().map(|p| p.seq), Some(0));
        // A changed pixel, or the same pixels at another size, is a new picture.
        let mut changed = vec![1; 16];
        changed[5] = 2;
        assert!(set_preview(&mut preview, changed, [2, 2]));
        assert!(set_preview(&mut preview, vec![1; 16], [4, 1]));
        let p = preview.unwrap();
        assert_eq!((p.seq, p.size), (2, [4, 1]));
    }

    #[test]
    fn a_preview_picture_is_due_half_a_capture_frame_early() {
        let ms = Duration::from_millis;
        let fps30 = Duration::from_secs_f64(1.0 / 30.0);
        let start = Instant::now();
        // Whether a frame `since` the last picture makes the next one.
        let preview_is_due = |since, interval, fps| next_preview_deadline(start + since, Some(start + interval), interval, fps).is_some();
        // A preview at the capture rate: a frame 3 ms early still counts.
        assert!(preview_is_due(ms(30), fps30, 30));
        // A 60 fps recording with a 30 fps preview: the next frame (16.7 ms) is not due, the one
        // after it is, even a little early.
        assert!(!preview_is_due(ms(17), fps30, 60));
        assert!(preview_is_due(ms(32), fps30, 60));
        // The default 5 a second at 60.
        assert!(!preview_is_due(ms(183), Duration::from_millis(200), 60));
        assert!(preview_is_due(ms(196), Duration::from_millis(200), 60));
    }

    #[test]
    fn a_late_frame_does_not_push_the_preview_clock_back() {
        let start = Instant::now();
        let interval = Duration::from_secs_f64(1.0 / 30.0);
        let mut next = None;
        let mut shown = Vec::new();
        for ms in (0..=198).step_by(22) {
            if let Some(deadline) = next_preview_deadline(start + Duration::from_millis(ms), next, interval, 60) {
                next = Some(deadline);
                shown.push(ms);
            }
        }
        assert_eq!(shown, [0, 44, 66, 110, 132, 176, 198]);
    }

    #[test]
    fn a_preview_resuming_after_a_stall_does_not_try_to_catch_up() {
        let start = Instant::now();
        let interval = Duration::from_millis(200);
        let next = next_preview_deadline(start, None, interval, 60);
        let resumed = start + Duration::from_secs(2);
        let next = next_preview_deadline(resumed, next, interval, 60);
        assert_eq!(next, Some(resumed + interval));
        assert_eq!(next_preview_deadline(resumed + Duration::from_millis(17), next, interval, 60), None);
    }

    #[test]
    fn a_region_that_no_longer_fits_is_refused_not_dropped() {
        let region = Region { x: 800, y: 100, width: 400, height: 300 };
        assert_eq!(recorded_area(None, (1920, 1080)), Ok(None));
        assert_eq!(recorded_area(Some(region), (1920, 1080)), Ok(Some(region)));
        // The window was made narrower than where the region starts: the whole window was
        // recorded, what the region was drawn to leave out included.
        assert!(recorded_area(Some(region), (640, 1080)).is_err());
    }

    #[test]
    fn an_odd_sized_frame_is_cropped_not_scaled() {
        assert_eq!(placement((1001, 701), (1000, 700), None), Placement::Crop((0, 0)));
        assert_eq!(placement((1000, 700), (1000, 700), None), Placement::Copy);
        assert_eq!(placement((1000, 700), (1000, 700), Some((0, 0))), Placement::Copy);
        assert_eq!(placement((1920, 1080), (1000, 700), Some((8, 4))), Placement::Crop((8, 4)));
        // A window resized while recording.
        assert_eq!(placement((1200, 800), (1000, 700), None), Placement::Scale);
        assert_eq!(placement((999, 700), (1000, 700), None), Placement::Scale);
    }

    #[test]
    fn bgra_rows_with_padding_become_packed_rgba() {
        // 2×2 image, rows padded to 12 bytes.
        let bgra = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0];
        assert_eq!(
            bgra_to_rgba(&bgra, 2, 2, 12),
            [3, 2, 1, 255, 7, 6, 5, 255, 11, 10, 9, 255, 15, 14, 13, 255]
        );
    }

    #[test]
    fn preview_downscale_averages_every_pixel() {
        // 4×2 BGRA, rows padded to 20 bytes: left half black/white columns, right half grey.
        let mut bgra = Vec::new();
        for _ in 0..2 {
            bgra.extend_from_slice(&[0, 0, 0, 255, 255, 255, 255, 255, 100, 100, 100, 255, 100, 100, 100, 255, 9, 9, 9, 9]);
        }
        // Half size: each output pixel is the mean of a 2×2 block.
        assert_eq!(downscale(&bgra, (4, 2), 20, (2, 1)), [127, 127, 127, 255, 100, 100, 100, 255]);
        // Same size: a plain BGRA to RGBA copy.
        let same = downscale(&bgra, (4, 2), 20, (4, 2));
        assert_eq!(same, bgra_to_rgba(&bgra, 4, 2, 20));
    }

    /// The straightforward version `downscale` must match: each source pixel added to its
    /// output column one by one.
    fn reference_downscale(bgra: &[u8], (w, h): (usize, usize), pitch: usize, size: (usize, usize)) -> Vec<u8> {
        let (pw, ph) = size;
        let column: Vec<usize> = (0..w).map(|x| x * pw / w).collect();
        let mut sums = vec![0u32; pw * 3];
        let mut counts = vec![0u32; pw];
        let mut rgba = Vec::with_capacity(pw * ph * 4);
        for y in 0..ph {
            let (top, bottom) = (y * h / ph, ((y + 1) * h / ph).max(y * h / ph + 1));
            sums.fill(0);
            counts.fill(0);
            for sy in top..bottom {
                let row = &bgra[sy * pitch..sy * pitch + w * 4];
                for (&c, &[b, g, r, _]) in column.iter().zip(row.as_chunks::<4>().0) {
                    sums[c * 3] += r as u32;
                    sums[c * 3 + 1] += g as u32;
                    sums[c * 3 + 2] += b as u32;
                    counts[c] += 1;
                }
            }
            for (rgb, &n) in sums.as_chunks::<3>().0.iter().zip(&counts) {
                let n = n.max(1);
                rgba.extend_from_slice(&[(rgb[0] / n) as u8, (rgb[1] / n) as u8, (rgb[2] / n) as u8, 255]);
            }
        }
        rgba
    }

    #[test]
    fn preview_downscale_matches_the_straightforward_average() {
        // Odd sizes and ratios, padded rows, varied pixel values.
        let (w, h, pitch) = (37, 23, 37 * 4 + 12);
        let bgra: Vec<u8> = (0..pitch * h).map(|i| (i * 7 % 251) as u8).collect();
        for size in [(37, 23), (36, 22), (20, 11), (13, 8), (5, 3), (1, 1)] {
            assert_eq!(downscale(&bgra, (w, h), pitch, size), reference_downscale(&bgra, (w, h), pitch, size), "{size:?}");
        }
        // The largest blocks a Windows preview can have (511 rows by 256 columns, from the widest
        // texture), a tall source, and a usual screen, at 64 pixels wide, all white (the largest
        // sums) and varied.
        for ((w, h), size) in [((16384, 511), (64, 1)), ((300, 16384), (64, 3495)), ((4096, 2160), (64, 33))] {
            for pixels in [vec![255; w * h * 4], (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect()] {
                assert_eq!(downscale(&pixels, (w, h), w * 4, size), reference_downscale(&pixels, (w, h), w * 4, size), "{w}x{h} to {size:?}");
            }
        }
    }

    #[test]
    fn preview_downscale_divides_exactly_up_to_the_largest_blocks() {
        // Up to 2049 rows by 1024 columns (a source 65536 pixels wide at 64), every sum the
        // division by the rows and then by the columns can meet is divided exactly, without
        // overflowing: `magic(d)` = (2^42 + e) / d gives x / d for every x with x·e below 2^42.
        for d in 1..=2049u64 {
            let m = magic(d as usize);
            let e = m * d - (1 << MAGIC_SHIFT);
            let largest = 255 * d * 1024;
            assert!(largest * e < 1 << MAGIC_SHIFT, "rows {d}");
            assert!(largest.checked_mul(m).is_some(), "rows {d}");
            if d <= 1024 {
                assert!(255 * d * e < 1 << MAGIC_SHIFT, "columns {d}");
            }
        }
    }

    #[test]
    #[ignore = "timing, run by hand: cargo test --release preview_downscale_speed -- --ignored --nocapture"]
    fn preview_downscale_speed() {
        let (w, h) = (1920, 1080);
        let bgra: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        for (name, f) in [("new", downscale as fn(&[u8], (usize, usize), usize, (usize, usize)) -> Vec<u8>), ("reference", reference_downscale)] {
            let start = Instant::now();
            for _ in 0..50 {
                std::hint::black_box(f(&bgra, (w, h), w * 4, (868, 488)));
            }
            println!("{name}: {:.2} ms", start.elapsed().as_secs_f64() * 1e3 / 50.0);
        }
    }

    #[test]
    fn crop_keeps_only_the_region() {
        // 3×2 image whose pixels are numbered 0..6 in the red channel.
        let rgba: Vec<u8> = (0..6).flat_map(|i| [i, 0, 0, 255]).collect();
        let region = Region { x: 1, y: 0, width: 2, height: 2 };
        assert_eq!(crop_rgba(&rgba, 3, region), [1, 0, 0, 255, 2, 0, 0, 255, 4, 0, 0, 255, 5, 0, 0, 255]);
    }

    #[test]
    fn a_screenshot_does_not_overwrite_an_existing_file() {
        let path = std::env::temp_dir().join(format!("obs-lite-existing-shot-{}.png", std::process::id()));
        let original = b"a file created after the screenshot was named";
        std::fs::write(&path, original).unwrap();
        let result = write_png(&path, 1, 1, &[255; 4]);
        let contents = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err(), "the save must report that the path is already taken");
        assert_eq!(contents, original);
    }

    #[test]
    fn a_failed_screenshot_does_not_leave_a_partial_file() {
        let path = std::env::temp_dir().join(format!("obs-lite-failed-shot-{}.png", std::process::id()));
        let result = write_png(&path, 2, 2, &[255; 4]);
        assert!(result.is_err());
        assert!(!path.exists(), "a failed save left a partial PNG");
    }

    #[test]
    fn concurrent_screenshots_cannot_take_the_same_file() {
        let path = std::env::temp_dir().join(format!("obs-lite-concurrent-shot-{}.png", std::process::id()));
        let gate = std::sync::Barrier::new(2);
        let colors = [[255, 0, 0, 255], [0, 0, 255, 255]];
        let results = std::thread::scope(|scope| {
            let jobs: Vec<_> = colors.iter().map(|color| {
                let (path, gate) = (&path, &gate);
                scope.spawn(move || {
                    gate.wait();
                    write_png(path, 1, 1, color)
                })
            }).collect();
            jobs.into_iter().map(|job| job.join().unwrap()).collect::<Vec<_>>()
        });
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut out).unwrap();
        drop(reader);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "only one save may own the file");
        let winner = results.iter().position(Result::is_ok).unwrap();
        assert_eq!(out, colors[winner], "the successful save keeps its own pixels");
    }

    #[test]
    fn png_round_trips() {
        let path = std::env::temp_dir().join(format!("obs-lite-test-{}.png", std::process::id()));
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
        write_png(&path, 2, 2, &rgba).unwrap();
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut out).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(out, rgba);
    }
}
