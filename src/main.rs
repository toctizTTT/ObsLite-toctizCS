#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod i18n;

mod app;
mod audio;
mod bg;
mod camera;
mod capture;
mod clips;
mod config;
mod media;
mod theme;
#[cfg(any(windows, target_os = "macos"))]
mod fmp4;
mod mp4;
mod hotkeys;
mod tray;
mod report;
mod update;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as platform;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as platform;

use std::path::PathBuf;
use std::time::Duration;

pub(crate) const ICON_RGBA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icon64.rgba"));

fn main() -> eframe::Result {
    #[cfg(target_os = "linux")]
    platform::sys::register_app();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--selftest") {
        platform::sys::attach_console();
        std::process::exit(match selftest(&args[2..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("selftest failed: {e}");
                1
            }
        });
    }

    // Started again while it runs (hidden in the tray, say): the open window comes back instead.
    #[cfg(windows)]
    if !platform::sys::single_instance(config::path()) {
        return Ok(());
    }
    let start_minimized = args.iter().any(|a| a == "--minimized");
    let config = config::Config::load();
    let place = config.window.filter(|w| w.size.iter().all(|s| s.is_finite() && *s > 0.0));
    let icon = eframe::egui::IconData { rgba: ICON_RGBA.to_vec(), width: 64, height: 64 };
    // As big as when it closed (eframe keeps it within the largest screen), maximized if it was;
    // `App::new` puts it back where it was before it is first shown.
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Obs Lite")
        .with_icon(icon)
        .with_inner_size(place.map_or([1180.0, 800.0], |w| w.size))
        .with_min_inner_size([900.0, 620.0])
        .with_visible(!start_minimized)
        .with_maximized(!start_minimized && place.is_some_and(|w| w.maximized));
    // The desktop matches the window to the registered app by this id; GNOME only lets the
    // focused app ask for permissions (camera access).
    #[cfg(target_os = "linux")]
    let viewport = viewport.with_app_id(platform::APP_ID);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let result = eframe::run_native("obs-lite", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, config, start_minimized)))));
    // After the window and everything in it are gone, the installer can replace this copy.
    #[cfg(windows)]
    update::run_pending_install();
    result
}

/// Records the first monitor plus system audio without UI, using the same pipeline as the app.
///
/// Usage: `--selftest [seconds] [out.mp4] [pause] [720] [replay] [preview] [shot] [fps=N]`. With `pause`,
/// the middle third of the recording is paused, so the file should be one third shorter. With
/// `replay`, the last 3 s are also saved from the replay buffer, next to `out.mp4` as
/// `out-replay.mp4`. With `preview`, preview pictures are made as in the app, 5 a second
/// (`preview=30` for 30). With `shot`, a screenshot is taken halfway, next to `out.mp4` as
/// `out-shot.png` (replacing one from an earlier run). With `region`, a 960×540 region from (480, 270) is recorded; with `webcam`, a
/// magenta 1280×720 webcam sending 30 pictures a second is scaled into the bottom-right corner, as
/// in a recording. With `window=TEXT`, the first window whose name has TEXT in it is recorded
/// instead of the monitor. With `fps=N`, it is recorded at N frames a second instead of 60. With
/// `mic`, the default microphone is recorded too; with `tracks`, also each source on its own track
/// and then the mix (three audio tracks).
fn selftest(args: &[String]) -> Result<(), String> {
    let seconds = selftest_seconds(args.first().map(String::as_str));
    let out = args.get(1).map_or_else(|| PathBuf::from("selftest.mp4"), PathBuf::from);
    let pause = args.iter().any(|a| a == "pause");
    let replay = args.iter().any(|a| a == "replay");
    let preview = match args.iter().find(|a| *a == "preview" || a.starts_with("preview=")) {
        Some(a) if a == "preview" => Some(5),
        Some(a) => Some(a["preview=".len()..].parse().ok().filter(|n| (1..=30).contains(n)).ok_or(format!("{a}: 1 to 30"))?),
        None => None,
    };
    let fps = match args.iter().find_map(|a| a.strip_prefix("fps=")) {
        Some(n) => n.parse().ok().filter(|n| (1..=240).contains(n)).ok_or(format!("fps={n}: 1 to 240"))?,
        None => 60,
    };
    let shot = args.iter().any(|a| a == "shot");
    let region = args.iter().any(|a| a == "region").then_some(config::Region { x: 480, y: 270, width: 960, height: 540 });
    let webcam = args.iter().any(|a| a == "webcam");
    let tracks = args.iter().any(|a| a == "tracks");
    let resolution = if args.iter().any(|a| a == "720") { config::Resolution::P720 } else { config::Resolution::Native };

    let window = args.iter().find_map(|a| a.strip_prefix("window="));
    // macOS lists sources in the background for the interface; the self-test waits for them.
    #[cfg(target_os = "macos")]
    let sources = platform::capture::list_sources_now()?;
    #[cfg(not(target_os = "macos"))]
    let sources = capture::list_sources();
    let source = sources
        .into_iter()
        .find(|s| window.is_none_or(|w| matches!(s.id, capture::SourceId::Window(_)) && s.label.contains(w)))
        .ok_or("no capture sources")?;
    let system = audio::Input::start(audio::InputKind::System, None, 1.0, None);
    let mic = (tracks || args.iter().any(|a| a == "mic")).then(|| audio::Input::start(audio::InputKind::Microphone, None, 1.0, None));
    let inputs: Vec<_> = std::iter::once(&system).chain(&mic).map(|i| i.shared.clone()).collect();
    let session = capture::Session::start(
        capture::SessionOptions {
            source: source.id,
            fps,
            cursor: true,
            preview_fps: preview.unwrap_or(0),
            record: Some(capture::RecordConfig {
                quality: config::Quality::Medium,
                resolution,
                stretch_16_9: false,
                audio_tracks: if tracks { 1 + inputs.len() } else { 1 },
                region,
                overlay: webcam.then_some(camera::Place::default()),
                // Its pictures come from the thread below.
                camera: None,
                encoder: capture::EncoderOptions::default(),
            }),
        },
        None,
    )?;
    // Replaced on each run, since a recording never overwrites a file.
    let _ = std::fs::remove_file(&out);
    {
        let mut outputs = session.shared.outputs.lock().unwrap();
        outputs.start_file(out.clone());
        outputs.set_replay(replay.then_some(3));
    }
    let shared = session.shared.clone();
    let mixer = audio::Mixer::start(inputs, tracks, shared.encoder_ready.clone(), shared.clock.clone(), move |track, pcm| {
        if let Some(enc) = shared.encoder.lock().unwrap().as_ref() {
            enc.push_audio(track, pcm);
        }
    });
    let third = Duration::from_secs_f64(seconds / 3.0);
    // A 1280×720 webcam sending 30 pictures a second, each scaled and placed as a recording does.
    let camera_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let camera = webcam.then(|| {
        let (shared, stop) = (session.shared.clone(), camera_stop.clone());
        std::thread::spawn(move || {
            let size = (1280, 720);
            let magenta = [255u8, 0, 255, 255].repeat(size.0 as usize * size.1 as usize);
            let mut next = std::time::Instant::now();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let rect = shared.encoder.lock().unwrap().as_ref().and_then(|e| e.overlay_rect(size));
                if let Some(rect) = rect {
                    let pixels = camera::resize(&magenta, size, (rect.2, rect.3));
                    if let Some(enc) = shared.encoder.lock().unwrap().as_ref() {
                        enc.push_overlay(rect, pixels);
                    }
                }
                next += Duration::from_secs_f64(1.0 / 30.0);
                std::thread::sleep(next.saturating_duration_since(std::time::Instant::now()));
            }
        })
    });
    std::thread::sleep(third);
    if pause {
        session.shared.outputs.lock().unwrap().set_file_paused(true);
    }
    if shot {
        let (width, height, rgba) = session.snapshot()?;
        let path = out.with_file_name(format!("{}-shot.png", out.file_stem().unwrap_or_default().display()));
        // Replaced on each run, like `out.mp4`.
        let _ = std::fs::remove_file(&path);
        capture::write_png(&path, width, height, &rgba)?;
        println!("screenshot: {} ({width}x{height})", path.display());
    }
    std::thread::sleep(third);
    session.shared.outputs.lock().unwrap().set_file_paused(false);
    std::thread::sleep(third);
    let replay = replay.then(|| session.shared.outputs.lock().unwrap().replay());
    drop(mixer);
    camera_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(camera) = camera {
        let _ = camera.join();
    }

    let captured = session.shared.frames.load(std::sync::atomic::Ordering::Relaxed);
    let last_preview = session.shared.preview.lock().unwrap().take();
    let sizes = *session.shared.sizes.lock().unwrap();
    let (encoder, err) = session.stop();
    let encoder = encoder.ok_or_else(|| err.unwrap_or_else(|| "no frames captured".into()))?;
    let (encoded, lagged) = encoder.stats();
    let encoder_name = encoder.name().to_owned();
    encoder.finish().ok_or("nothing was recorded")?.finish()?;
    if let Some(replay) = replay {
        let path = out.with_file_name(format!("{}-replay.mp4", out.file_stem().unwrap_or_default().display()));
        // Replaced on each run, like `out.mp4`.
        let _ = std::fs::remove_file(&path);
        println!("replay: {}", replay?.save(path)?.display());
    }
    println!("source: {}", source.label);
    println!("sizes (capture, output): {sizes:?}");
    println!("encoder: {encoder_name}");
    println!("captured frames: {captured}");
    println!("encoded: {encoded}  lagged: {lagged}");
    if let Some(p) = last_preview {
        println!("preview: {} pictures, the last {}x{}", p.seq + 1, p.size[0], p.size[1]);
    }
    println!("file: {}", out.display());
    if let Some(e) = system.shared.error() {
        println!("system audio error: {e}");
    }
    if let Some(e) = mic.as_ref().and_then(|m| m.shared.error()) {
        println!("microphone error: {e}");
    }
    Ok(())
}

/// The self-test's length: 5 s unless a positive number of seconds is given (a negative,
/// infinite or NaN one would make the sleeps panic, which aborts mid-recording).
fn selftest_seconds(arg: Option<&str>) -> f64 {
    arg.and_then(|s| s.parse::<f64>().ok()).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(5.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_self_test_lasts_a_positive_time() {
        assert_eq!(selftest_seconds(Some("6")), 6.0);
        assert_eq!(selftest_seconds(Some("2.5")), 2.5);
        for bad in ["-5", "0", "nan", "inf", "x"] {
            assert_eq!(selftest_seconds(Some(bad)), 5.0, "{bad}");
        }
        assert_eq!(selftest_seconds(None), 5.0);
    }
}
