//! UI and recording lifecycle.
//!
//! The layout follows OBS Studio (preview on top; Sources, Audio Mixer and Controls
//! docks below; status bar; Settings dialog) and uses its Yami palette and Spanish
//! wording, so OBS users find everything where they expect it.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Button, Color32, ComboBox, CornerRadius, FontId, Layout, Margin, Rect, RichText, Sense,
    Stroke, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};

use crate::audio::{self, Device, Input, InputKind, METER_FLOOR, METER_FRAME, Mixer};
use crate::bg::BackgroundCache;
use crate::camera::{self, Camera, CameraConfig, CameraDevice, CameraFrame, PixelRect, Place};
use crate::capture::{self, EncoderOptions, RecordConfig, Session, SessionOptions, Source, SourceId};
use crate::clips::{ClipsAction, ClipsState};
use crate::platform::encoder::{Encoder, Outputs, PendingFile};
use crate::config::{
    AUDIO_BITRATES_KBPS, BackgroundMode, Config, EncoderPreference, EncoderPreset, HOTKEY_ACTIONS, Hotkeys, MAX_VOLUME,
    ProcessPriority, Quality, RateControl, Region, ReplayProfile, Resolution, SECONDS_MOVE_UP, ThemePreset,
    ToastAccentBar, ToastAnimation, ToastBgKind, ToastConfig, ToastFontWeight, ToastLayout, ToastLogoShape,
    ToastLogoSide, ToastLogoSource, ToastMonitor, ToastPosition, ToastPreset, ToastRequest, ToastSoundKind,
    WindowPlace, estimate_replay_ram_mb, expand_toast_template, sanitize_replay_prefix,
};
use crate::hotkeys::{self, Binding, GlobalHotkeys};
use crate::i18n::{self, Language, tr};
use crate::tray::{Tray, TrayCommand, TrayState};
use crate::theme::{
    self, CARD_BORDER, CARD_BORDER_HOVER, CARD_RADIUS, CONTROL_RADIUS, GREEN, GREEN_DIM, MODAL_RADIUS, PILL_BTN,
    PILL_BTN_HOVER, RAIL_RADIUS, RECORDING, RED, RED_DIM, SPECULAR_RIM, ThemePalette, WELL_BORDER, YELLOW, YELLOW_DIM,
};
#[allow(unused_imports)]
use crate::update;

const DOCK_HEIGHT: f32 = 240.0;
const RAIL_PANEL_WIDTH: f32 = 60.0;

// Fallback semantic palette constants used only by small self-contained helpers without Config context.
const DEFAULT_PAL: ThemePalette = theme::palette(ThemePreset::ObsidianFrost);
const GREY1: Color32 = DEFAULT_PAL.grey1;
const GREY3: Color32 = DEFAULT_PAL.grey3;
const GREY4: Color32 = DEFAULT_PAL.widget_inactive;
const GREY6: Color32 = DEFAULT_PAL.btn_dark;
const GREY7: Color32 = DEFAULT_PAL.modal_solid;
const PRIMARY_LIGHT: Color32 = DEFAULT_PAL.accent_light;
const TEXT_MUTED: Color32 = DEFAULT_PAL.text_sub;
const TEXT_LIGHT: Color32 = DEFAULT_PAL.text_main;
/// The font family of titles: Segoe UI Semibold on Windows, the normal font elsewhere.
const TITLE_FONT: &str = "title";

/// What was chosen in the + menu of the Sources dock.
enum AddChoice {
    Source(SourceId),
    // Not offered on Linux yet.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    AppAudio(String),
    Camera(CameraDevice),
}

#[derive(Clone, Copy)]
enum Action {
    ToggleRecording,
    TogglePause,
    ToggleReplay,
    SaveReplay,
    Screenshot,
    ToggleMicMute,
    /// A push-to-talk hotkey (the first or second combination) went down (`true`) or up.
    Talk(usize, bool),
}

/// What each action with hotkeys is, in the order of `Hotkeys::slots`: its name, what it does,
/// and the ids of its first and second combination (the Linux desktop keeps shortcuts by id).
fn hotkey_actions() -> [(&'static str, Action, [&'static str; 2]); HOTKEY_ACTIONS] {
    [
        (tr!("Iniciar / Detener Grabación", "Start / Stop Recording"), Action::ToggleRecording, ["record", "record-2"]),
        (tr!("Pausar / Reanudar Grabación", "Pause / Resume Recording"), Action::TogglePause, ["pause", "pause-2"]),
        (tr!("Iniciar / Detener búfer de repetición", "Start / Stop Replay Buffer"), Action::ToggleReplay, ["replay", "replay-2"]),
        (tr!("Guardar repetición", "Save Replay"), Action::SaveReplay, ["save-replay", "save-replay-2"]),
        (tr!("Hacer captura de pantalla", "Take Screenshot"), Action::Screenshot, ["screenshot", "screenshot-2"]),
        (tr!("Silenciar / Activar Mic/Aux", "Mute / Unmute Mic/Aux"), Action::ToggleMicMute, ["mute-mic", "mute-mic-2"]),
        (tr!("Pulsar para hablar Mic/Aux", "Push-to-Talk Mic/Aux"), Action::Talk(0, false), [hotkeys::PUSH_TO_TALK, hotkeys::PUSH_TO_TALK_2]),
    ]
}

/// The hotkeys to register, and what each does. A combination given twice (by hand in
/// settings.json) is registered once: the second registration would fail.
fn hotkey_bindings(hotkeys: &Hotkeys) -> (Vec<Binding>, Vec<Action>) {
    let mut bindings: Vec<Binding> = Vec::new();
    let mut actions = Vec::new();
    for ((name, action, ids), texts) in hotkey_actions().into_iter().zip(hotkeys.slots()) {
        for (n, text) in texts.into_iter().enumerate() {
            let Some(text) = text.clone() else { continue };
            if bindings.iter().any(|b| b.text == text) {
                continue;
            }
            let description = if n == 0 { name.to_owned() } else { format!("{name} (2)") };
            bindings.push(Binding { id: ids[n], description, text });
            actions.push(match action {
                Action::Talk(_, down) => Action::Talk(n, down),
                action => action,
            });
        }
    }
    (bindings, actions)
}

/// The indexes of the push-to-talk hotkeys that were registered. With none, push-to-talk stays off:
/// it would keep Mic/Aux silent for good.
fn registered_talks(bindings: &[Binding], actions: &[Action], failed: &[String]) -> Vec<usize> {
    let talks = bindings.iter().zip(actions).enumerate();
    talks.filter(|(_, (binding, action))| matches!(action, Action::Talk(..)) && !failed.contains(&binding.text)).map(|(i, _)| i).collect()
}

/// The notice for a hotkey that started or stopped the recording or the replay buffer, from
/// whether each ran before and after it: its text, and whether something started.
fn hotkey_notice(before: (bool, bool), after: (bool, bool)) -> Option<(&'static str, bool)> {
    match (before, after) {
        ((false, _), (true, _)) => Some((tr!("Grabación iniciada", "Recording started"), true)),
        ((true, _), (false, _)) => Some((tr!("Grabación detenida", "Recording stopped"), false)),
        ((_, false), (_, true)) => Some((tr!("Búfer de repetición iniciado", "Replay buffer started"), true)),
        ((_, true), (_, false)) => Some((tr!("Búfer de repetición detenido", "Replay buffer stopped"), false)),
        _ => None,
    }
}

/// What a bound hotkey asks for when it goes down or up: push-to-talk acts on both, the others
/// only when pressed.
fn hotkey_action(bound: Action, down: bool) -> Option<Action> {
    match bound {
        Action::Talk(n, _) => Some(Action::Talk(n, down)),
        action => down.then_some(action),
    }
}

enum RecState {
    Idle,
    /// Capturing and encoding, for a recording, the replay buffer or both.
    Active { session: Session, mixer: Option<Mixer>, recording: Option<Recording>, replay: bool },
    /// The last output was stopped and the recording is being written out.
    Saving(Receiver<Result<PathBuf, String>>),
}

/// A recording in progress (the session may also be running for the replay buffer).
struct Recording;

struct Status {
    text: String,
    file: Option<PathBuf>,
    error: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WorkspaceTab {
    Studio,
    Clips,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum SettingsPage {
    General,
    Output,
    ReplayBuffer,
    Popup,
    Audio,
    Video,
    Hotkeys,
    Advanced,
}

/// Non-blocking startup retry state for automatically launching the Replay Buffer.
struct AutoReplayState {
    retries_left: u8,
    next_try: Instant,
}

/// The Settings dialog edits a copy; tr!("Aceptar", "OK") applies it, tr!("Cancelar", "Cancel") discards it.
struct SettingsDialog {
    draft: Config,
    page: SettingsPage,
    /// The hotkey row waiting for a key combination.
    capturing: Option<usize>,
}

/// The webcam overlay being dragged on the preview.
struct CameraDrag {
    /// Where it was when the drag started (pixels of the recorded area).
    from: PixelRect,
    /// By its corner: resizing it rather than moving it.
    resize: bool,
    /// How far the pointer has gone, in points.
    moved: egui::Vec2,
}

impl CameraDrag {
    /// Where the overlay goes for the pointer `moved` that far (pixels) on an `area`-sized picture.
    fn place(&self, area: (u32, u32), moved: egui::Vec2) -> Place {
        let (x, y, w, h) = (self.from.0 as f32, self.from.1 as f32, self.from.2 as f32, self.from.3 as f32);
        if self.resize {
            // The corner follows the pointer, the camera keeping its aspect and its top left.
            // No wider than fits: past that only its place changed, and it slid to the edge.
            let width = (w + (moved.x + moved.y * w / h) / 2.0).min(camera::widest(area, w / h)).max(1.0);
            Place::at(area, (x, y), (width, width * h / w))
        } else {
            Place::at(area, (x + moved.x, y + moved.y), (w, h))
        }
    }
}

/// The last replay buffer, which stopped by itself (see `App::kept_replay`).
struct KeptReplay {
    outputs: Arc<Mutex<Outputs>>,
    /// Where it was last asked to be saved.
    path: Option<PathBuf>,
}

/// A selected display that was disconnected.
#[cfg(not(target_os = "linux"))]
struct DisplayGone {
    /// Its `display_id`.
    id: String,
    /// It was the saved source.
    saved: bool,
    /// When it is looked for next.
    next: Instant,
    /// What the status bar said of it, no longer so once it is back.
    said: String,
}

/// The selected window was closed (see `App::follow_window`).
#[cfg_attr(target_os = "linux", allow(dead_code))]
struct WindowGone {
    /// Until when a new window of the same name is looked for.
    until: Instant,
    /// When it is looked for next.
    next: Instant,
    /// The sources listed when it was first missed: a new window is one not among them.
    known: Vec<SourceId>,
    /// The error shown then, if any.
    error: Option<String>,
}

/// Process CPU usage as a share of all cores, like the OBS status bar.
struct CpuMeter {
    last: Option<(Instant, u64)>,
    percent: f64,
}

/// The space free on the recordings' disk, asked for every few seconds while recording.
#[derive(Default)]
struct DiskMeter {
    checked: Option<Instant>,
    free: Option<u64>,
    /// The answer to come. Not waited for: a network drive that stops answering takes many
    /// seconds, which would hold the window up, and Stop with it.
    asked: Option<Receiver<Option<u64>>>,
}

/// Less free space than this is shown as a warning while recording.
const LOW_DISK: u64 = 5 << 30;

pub struct App {
    config: Config,
    sources: Vec<Source>,
    selected: Option<SourceId>,
    system_devices: Vec<Device>,
    mic_devices: Vec<Device>,
    preview: Option<Session>,
    rec: RecState,
    system: Option<Input>,
    mic: Option<Input>,
    /// Application Audio Capture, when its application is running.
    app_audio: Option<Input>,
    audio_apps: Vec<capture::AudioApp>,
    cameras: Vec<CameraDevice>,
    camera: Option<Camera>,
    camera_texture: Option<TextureHandle>,
    camera_seq: Option<u64>,
    /// When the camera's next picture is due on screen: with the screen's next picture, or at
    /// the preview's rate on its own clock while the screen sends none.
    camera_due: Instant,
    /// The settings as last saved, and when they were last compared with them.
    saved_settings: String,
    settings_checked: Instant,
    /// The error OK in Settings showed when the file could not be written, until a retry saves it.
    settings_error: Option<String>,
    /// The camera stopping by itself has been dealt with (see `camera_ended`).
    camera_ended_shown: bool,
    /// The same for the audio inputs, in the mixer's order (see `audio_ended`).
    audio_ended_shown: [bool; 3],
    /// The replay buffer that a capture or an encoder ending by itself stopped, until it is saved or
    /// another one starts: a game that crashes is just when it is wanted.
    kept_replay: Option<KeptReplay>,
    /// Why the capture ended by itself, for when the recording it cut short is saved.
    capture_error: Option<String>,
    meters: [f32; 3],
    meter_db: [[f32; 2]; 3],
    meter_peak_db: [[f32; 2]; 3],
    meter_peak_hold: [[f32; 2]; 3],
    meter_last: Instant,
    /// Whether the meters can be seen: not while the window is hidden or covered.
    meters_shown: bool,
    /// For audio inputs to wake the UI when they start to make sound.
    ctx: egui::Context,
    /// When the window was last drawn, to tell when it is not shown (see `preview_hidden`).
    last_drawn: Instant,
    texture: Option<TextureHandle>,
    texture_seq: Option<u64>,
    /// The selected window was closed: a new one of the same name is looked for.
    window_gone: Option<WindowGone>,
    /// The selected display was disconnected: it is looked for until it is back.
    #[cfg(not(target_os = "linux"))]
    display_gone: Option<DisplayGone>,
    /// The selected display's `display_id`.
    #[cfg(not(target_os = "linux"))]
    display_id: Option<String>,
    /// The one that came back, until its preview works: on macOS a capture that cannot start says so
    /// only a moment later.
    #[cfg(target_os = "macos")]
    display_back: Option<DisplayGone>,
    /// The preview was started again after a recording, whose place the status bar shows.
    preview_after_saving: bool,
    /// What the status bar said of the last source that was lost, no longer so with another one.
    source_lost_said: Option<String>,
    /// The process of the window last selected, to know its new one by.
    #[cfg(not(target_os = "linux"))]
    window_owner: Option<u32>,
    /// macOS lists sources in the background: the listing last read, and whether the saved
    /// source is still to be picked once the first listing is there.
    #[cfg(target_os = "macos")]
    listing: u64,
    #[cfg(target_os = "macos")]
    pick_pending: bool,
    /// A listing that failed is asked for again then, this many times more at most.
    #[cfg(target_os = "macos")]
    list_again: (Option<Instant>, u32),
    /// When a preview that broke off was last started again (see `retry_display`).
    display_retried: Option<Instant>,
    /// Choosing a region on the preview, and the drag in progress (start, end).
    picking_region: bool,
    /// Whether the last pass made no preview pictures (window hidden or preview disabled).
    preview_was_off: bool,
    region_drag: Option<(egui::Pos2, egui::Pos2)>,
    /// The webcam overlay being dragged on the preview (see `CameraDrag`).
    camera_drag: Option<CameraDrag>,
    status: Option<Status>,
    /// The window title last set: the recording's length while recording.
    title: String,
    settings: Option<SettingsDialog>,
    cpu: CpuMeter,
    disk: DiskMeter,
    actions: Arc<Mutex<Vec<Action>>>,
    hotkeys: Option<GlobalHotkeys>,
    /// The global hotkeys are registered (see `sync_hotkeys`).
    hotkeys_bound: bool,
    /// The action of each bound hotkey, by index, shared with the hotkey handler.
    bound_actions: Arc<Mutex<Vec<Action>>>,
    /// A push-to-talk hotkey is registered: Mic/Aux is heard only while it is held.
    push_to_talk: bool,
    /// Push-to-talk was turned off because the desktop said it has no key. A press of it says
    /// otherwise (Hyprland never tells which key a shortcut has) and turns it on again.
    talk_keyless: bool,
    /// Each push-to-talk hotkey (first and second combination) is held.
    talking: [bool; 2],
    /// The indexes, among the bound hotkeys, of the push-to-talk ones that were registered.
    talk_bindings: Vec<usize>,
    /// The main window, for excluding it from capture.
    native_window: Option<isize>,
    /// Where the window is, kept as it moves and saved when Obs Lite closes.
    window_place: Option<WindowPlace>,
    tray: Option<Tray>,
    tray_commands: Arc<Mutex<Vec<TrayCommand>>>,
    /// Minimized to the tray.
    hidden: bool,
    /// Launched with `--minimized` and not yet shown once.
    started_minimized: bool,
    /// When the window was last sent to the tray by its close button (`None`: not by it).
    closed_at: Option<Instant>,
    /// True only when the user explicitly chose Exit/Quit (or updater restarts),
    /// so clicking the window's X hides to tray instead of quitting.
    quitting: bool,
    /// Pending automatic Replay Buffer startup retries.
    auto_replay: Option<AutoReplayState>,
    /// Cached custom background image texture (decoded once per path change).
    bg: BackgroundCache,
    /// Active top-level UI workspace (`Studio` vs Discord-style `Clips` gallery).
    workspace: WorkspaceTab,
    /// Clips gallery state, cached thumbnails, and MP4 trimmer editor.
    clips: ClipsState,
    /// Clip paths created in this session (marked `NEW` in the Clips library).
    saved_clips_session: HashSet<PathBuf>,
    /// Recordings to repair since the last start (see `repair_recordings`), and the one being
    /// repaired now.
    to_repair: VecDeque<PathBuf>,
    repairing: Option<JoinHandle<(PathBuf, std::io::Result<bool>)>>,
    /// Files being written in the background (a stopped recording, a replay).
    jobs: Vec<JoinHandle<Status>>,
    /// Why the recordings' folder could not be opened, once it is known (see `show_recordings`).
    folder_error: Option<Receiver<String>>,
    /// Output files named this run, which may not exist yet.
    named: HashSet<PathBuf>,
    /// Whether the active encoder's hardware/software status has been checked for fallback warning.
    encoder_checked: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, config: Config, start_minimized: bool) -> Self {
        // Apply configured process priority right away on Windows.
        #[cfg(windows)]
        let _ = crate::platform::sys::set_process_priority(config.process_priority);
        // In the background: otherwise the first recording would start more than a second late.
        #[cfg(windows)]
        crate::platform::encoder::list_hardware_encoders_early();
        apply_theme_preset(&cc.egui_ctx, config.theme);
        let font_warning = apply_language(&cc.egui_ctx, config.language, crate::platform::sys::ui_fonts(), crate::platform::sys::cjk_font);
        let actions = Arc::new(Mutex::new(Vec::new()));
        let bound_actions: Arc<Mutex<Vec<Action>>> = Arc::default();
        let on_key = {
            let (actions, bound, ctx) = (actions.clone(), bound_actions.clone(), cc.egui_ctx.clone());
            move |index: usize, down: bool| {
                if let Some(action) = bound.lock().unwrap().get(index).and_then(|&bound| hotkey_action(bound, down)) {
                    actions.lock().unwrap().push(action);
                    ctx.request_repaint();
                }
            }
        };
        let (hotkeys, hotkey_error) = match GlobalHotkeys::new(on_key) {
            Ok(hotkeys) => (Some(hotkeys), None),
            Err(e) => (None, Some(e)),
        };

        let auto_start_replay = config.auto_start_replay;
        let mut app = Self {
            system: None,
            mic: None,
            app_audio: None,
            audio_apps: Vec::new(),
            cameras: Vec::new(),
            camera: None,
            camera_texture: None,
            camera_seq: None,
            camera_due: Instant::now(),
            saved_settings: serde_json::to_string(&config).unwrap_or_default(),
            settings_checked: Instant::now(),
            settings_error: None,
            camera_ended_shown: false,
            audio_ended_shown: [false; 3],
            kept_replay: None,
            capture_error: None,
            config,
            sources: Vec::new(),
            selected: None,
            system_devices: Vec::new(),
            mic_devices: Vec::new(),
            preview: None,
            rec: RecState::Idle,
            meters: [0.0; 3],
            meter_db: [[-60.0; 2]; 3],
            meter_peak_db: [[-60.0; 2]; 3],
            meter_peak_hold: [[0.0; 2]; 3],
            meter_last: Instant::now(),
            meters_shown: true,
            ctx: cc.egui_ctx.clone(),
            last_drawn: Instant::now(),
            texture: None,
            texture_seq: None,
            window_gone: None,
            #[cfg(target_os = "macos")]
            display_back: None,
            preview_after_saving: false,
            source_lost_said: None,
            #[cfg(not(target_os = "linux"))]
            display_gone: None,
            #[cfg(not(target_os = "linux"))]
            display_id: None,
            #[cfg(not(target_os = "linux"))]
            window_owner: None,
            #[cfg(target_os = "macos")]
            listing: 0,
            #[cfg(target_os = "macos")]
            pick_pending: false,
            #[cfg(target_os = "macos")]
            list_again: (None, 3),
            display_retried: None,
            picking_region: false,
            preview_was_off: false,
            region_drag: None,
            camera_drag: None,
            status: font_warning.map(|text| Status { text, file: None, error: true }),
            title: "Obs Lite".to_owned(),
            settings: None,
            cpu: CpuMeter { last: None, percent: 0.0 },
            disk: DiskMeter::default(),
            actions,
            hotkeys,
            hotkeys_bound: false,
            bound_actions,
            push_to_talk: false,
            talk_keyless: false,
            talking: [false; 2],
            talk_bindings: Vec::new(),
            native_window: crate::platform::sys::window_handle(cc),
            window_place: None,
            tray: None,
            tray_commands: Arc::new(Mutex::new(Vec::new())),
            hidden: start_minimized,
            started_minimized: start_minimized,
            closed_at: None,
            quitting: false,
            auto_replay: auto_start_replay.then(|| AutoReplayState {
                retries_left: 3,
                next_try: Instant::now() + Duration::from_millis(600),
            }),
            bg: BackgroundCache::default(),
            workspace: WorkspaceTab::Studio,
            clips: ClipsState::default(),
            saved_clips_session: HashSet::new(),
            to_repair: VecDeque::new(),
            repairing: None,
            jobs: Vec::new(),
            folder_error: None,
            named: HashSet::new(),
            encoder_checked: false,
        };
        // Still hidden: shown where it was, not first where the system puts a new window.
        #[cfg(windows)]
        if !start_minimized
            && let (Some(window), Some(place)) = (app.native_window, app.config.window)
            && let Some(position) = place.position
        {
            crate::platform::sys::move_window(window, position, place.maximized);
        }
        if start_minimized {
            // Created hidden so nothing shows; minimized with no taskbar button is how the tray
            // keeps working (see `hide_to_tray`).
            app.set_taskbar_button(false);
            app.closed_at = Some(Instant::now());
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        } else {
            app.bg.sync(&cc.egui_ctx, app.config.background_image.as_deref(), app.config.theme);
        }
        // The Run entry holds the path of the exe when the switch was turned on: a moved or
        // renamed copy would otherwise never start with Windows again.
        #[cfg(windows)]
        if app.config.start_with_windows {
            let _ = crate::platform::sys::set_start_with_windows(true);
        }
        // An installer downloaded by the last update has been run by now.
        #[cfg(windows)]
        let _ = std::fs::remove_file(update::installer_path());
        let commands = app.tray_commands.clone();
        match Tray::new(&cc.egui_ctx, crate::ICON_RGBA, 64, move |c| commands.lock().unwrap().push(c)) {
            Ok(tray) => app.tray = Some(tray),
            Err(e) => app.set_status(tr!("Icono de la bandeja no disponible: {}", "Tray icon unavailable: {}", e), None, true),
        }
        // Obs Lite started again: as if its tray icon were clicked.
        #[cfg(windows)]
        {
            let (commands, ctx) = (app.tray_commands.clone(), cc.egui_ctx.clone());
            crate::platform::sys::on_show_request(move || {
                commands.lock().unwrap().push(TrayCommand::Show);
                ctx.request_repaint();
            });
        }
        app.apply_capture_visibility();
        app.refresh_devices();
        // The application first: desktop audio leaves it out.
        app.restart_app_audio();
        app.restart_input(InputKind::System);
        app.restart_input(InputKind::Microphone);
        #[cfg(target_os = "macos")]
        capture::set_listing_repaint(cc.egui_ctx.clone());
        app.pick_saved_source();
        if !(start_minimized && app.config.auto_disable_preview_in_tray) {
            app.restart_preview(&cc.egui_ctx);
            app.restart_camera(&cc.egui_ctx);
        }
        app.bind_hotkeys();
        if let Some(e) = hotkey_error {
            app.set_status(tr!("Atajos globales no disponibles: {}", "Global hotkeys unavailable: {}", e), None, true);
        }
        if let Some(e) = app.config.unreadable().map(str::to_owned) {
            app.set_status(tr!("No se pudieron leer los ajustes: {}. Se usan los predeterminados hasta reiniciar Obs Lite.", "Could not read the settings: {}. The defaults are used until Obs Lite restarts.", e), None, true);
        }
        // Another Obs Lite may still be writing that recording.
        if crate::config::first_instance() {
            app.to_repair = app.config.unfinished.iter().map(|u| u.path.clone()).collect();
            app.repair_recordings();
        }
        crate::platform::sys::sync_favorite_locks(&app.config.favorite_clips);
        app
    }

    /// Recordings Obs Lite was writing when it stopped (a crash, a power cut) are still fragmented
    /// MP4s: makes them regular ones, one after another, on a thread of its own, as a slow drive or
    /// one on the network can take its time. A finished recording is left as it is.
    fn repair_recordings(&mut self) {
        if self.repairing.as_ref().is_some_and(|repair| !repair.is_finished()) {
            return;
        }
        if let Some(Ok((path, result))) = self.repairing.take().map(JoinHandle::join) {
            self.recording_repaired(path, result);
        }
        let Some(path) = self.to_repair.pop_front() else { return };
        // Saved before the repair: a file that crashes it must not crash every start. A repair that
        // did not end is tried once more, as Obs Lite may only have been killed meanwhile.
        match self.config.unfinished.iter_mut().find(|u| u.path == path) {
            Some(unfinished) if !unfinished.tried => unfinished.tried = true,
            _ => self.config.recording_finished(&path),
        }
        let _ = self.config.save();
        let ctx = self.ctx.clone();
        self.repairing = Some(thread::spawn(move || {
            let result = crate::mp4::repair(&path);
            ctx.request_repaint();
            (path, result)
        }));
    }

    fn recording_repaired(&mut self, path: PathBuf, result: std::io::Result<bool>) {
        match result {
            // Kept to be tried again at the next start, unless the file is gone or is no recording
            // it can repair. Another Obs Lite may still be writing it (WouldBlock), the disk may still
            // be full, the drive it is on may not be plugged in.
            Err(e) if !repair_given_up(&e, &path) => self.config.recording_started(path),
            result => {
                self.config.recording_finished(&path);
                // An error shown meanwhile stays.
                if matches!(result, Ok(true)) && self.status.as_ref().is_none_or(|s| !s.error) {
                    let shown = crate::platform::sys::display_path(&path);
                    self.set_status(tr!("Se recuperó la grabación interrumpida '{}'", "Recovered the interrupted recording '{}'", shown.display()), Some(path), false);
                }
            }
        }
        // Saved now too: Windows shutting down ends Obs Lite without its exit.
        let _ = self.config.save();
    }

    fn is_recording(&self) -> bool {
        matches!(self.rec, RecState::Active { recording: Some(_), .. })
    }

    fn is_replaying(&self) -> bool {
        matches!(self.rec, RecState::Active { replay: true, .. })
    }

    /// Whether there is a replay buffer to save, running or kept.
    fn can_save_replay(&self) -> bool {
        self.is_replaying() || self.kept_replay.is_some()
    }

    fn is_session_active(&self) -> bool {
        matches!(self.rec, RecState::Active { .. })
    }

    /// The capture session of a recording or the replay buffer.
    fn active_session(&self) -> Option<&Session> {
        match &self.rec {
            RecState::Active { session, .. } => Some(session),
            _ => None,
        }
    }

    fn is_paused(&self) -> bool {
        self.is_recording() && self.active_session().is_some_and(|s| s.shared.outputs.lock().unwrap().file_paused())
    }

    /// Recording and the encoder clock is running (pausing before that would be lost).
    fn is_live(&self) -> bool {
        self.is_recording() && self.active_session().is_some_and(|s| s.shared.encoder_ready.load(Ordering::Acquire))
    }

    /// Lists the sources again (windows come and go). The selection is left as it is: only the
    /// user changes it, and a source that went away is noticed when its capture ends.
    fn refresh_source_list(&mut self) {
        self.sources = capture::list_sources();
    }

    /// At start-up: selects the saved source, or else the first one.
    fn pick_saved_source(&mut self) {
        self.refresh_source_list();
        // Not listed yet: picked when the listing comes (see `read_listing`).
        #[cfg(target_os = "macos")]
        if capture::listing().0 == 0 {
            self.pick_pending = true;
            return;
        }
        let saved = self.config.source_label.as_deref().and_then(|label| saved_source(&self.sources, label));
        match saved.map(|s| (s.id, s.label.clone())) {
            Some((id, label)) => {
                self.selected = Some(id);
                // A window found by its application has another title now: follow_window looks
                // for that one if the window closes and opens again.
                self.config.source_label = Some(label);
                self.config.region = self.config.region.or(self.config.absent_region.take());
            }
            None => {
                self.selected = self.sources.first().map(|s| s.id);
                // A region belongs to the source it was drawn on, and is kept for it.
                if let Some(region) = self.config.region.take() {
                    self.config.absent_region = Some(region);
                }
            }
        }
    }

    fn refresh_devices(&mut self) {
        self.system_devices = audio::list_devices(InputKind::System);
        self.mic_devices = audio::list_devices(InputKind::Microphone);
    }

    /// The chosen desktop audio device, if it is connected. One that is not (unplugged, a dock not
    /// seen yet) stays chosen, to be used again once it is back; the default device is used
    /// meanwhile.
    fn system_device(&self) -> Option<&str> {
        connected(&self.config.system_device, &self.system_devices)
    }

    /// Whether the selected source is the saved one, and not one that stands in for it while it is
    /// not there: the saved name is what finds it once it is back. Asked before listing again.
    fn on_saved_source(&self) -> bool {
        self.config.source_label.is_none() || self.selected_source().map(|s| &s.label) == self.config.source_label.as_ref()
    }

    fn selected_source(&self) -> Option<&Source> {
        self.selected.and_then(|id| self.sources.iter().find(|s| s.id == id))
    }

    fn select_source(&mut self, ctx: &egui::Context, id: SourceId) {
        self.selected = Some(id);
        #[cfg(not(target_os = "linux"))]
        {
            (self.display_gone, self.display_id, self.window_owner) = (None, None, None);
        }
        #[cfg(target_os = "macos")]
        {
            (self.pick_pending, self.display_back) = (false, None);
        }
        self.preview_after_saving = false;
        // A region belongs to the source it was drawn on.
        (self.config.region, self.config.absent_region) = (None, None);
        self.config.source_label = self.selected_source().map(|s| s.label.clone());
        // The last picture is of the previous source, and so is the message that it was gone.
        self.texture = None;
        let said = self.source_lost_said.take();
        self.status.take_if(|s| said.as_ref() == Some(&s.text));
        self.restart_preview(ctx);
    }

    fn set_status(&mut self, text: impl Into<String>, file: Option<PathBuf>, error: bool) {
        self.status = Some(Status { text: text.into(), file, error });
    }

    /// Shows how something that ended out of sight went, also as a notification if they are on.
    fn announce(&mut self, status: Status) {
        if self.config.notifications {
            crate::platform::sys::notify(&status.text);
        }
        self.status = Some(status);
    }

    fn channel(&self, kind: InputKind) -> (bool, Option<String>, f32) {
        let c = &self.config;
        match kind {
            InputKind::System | InputKind::SystemExcept(_) => {
                (c.system_audio, self.system_device().map(str::to_owned), channel_gain(c.system_volume, c.system_muted))
            }
            InputKind::Microphone => (c.mic, connected(&c.mic_device, &self.mic_devices).map(str::to_owned), self.mic_gain()),
            InputKind::Application(_) => (c.app_audio.is_some(), None, channel_gain(c.app_volume, c.app_muted)),
        }
    }

    /// The process whose audio is captured now as the configured application's.
    fn captured_app(&self) -> Option<u32> {
        self.app_audio.as_ref().and_then(|a| match a.kind {
            InputKind::Application(pid) => Some(pid),
            _ => None,
        })
    }

    /// The process of the configured application, if it is running. The one captured, while it
    /// runs: closed to the notification area or on another desktop it has no window to list but
    /// plays on, and without its channel its sound would go into desktop audio; and a second copy
    /// of the program is not taken for it.
    fn running_app(&self) -> Option<u32> {
        let exe = self.config.app_audio.as_deref()?;
        self.captured_app()
            .filter(|&pid| capture::app_running(pid, exe))
            .or_else(|| capture::audio_app(exe))
    }

    /// Captures the configured application's audio, if that application is running now.
    fn start_app_audio(&mut self) {
        let running = self.running_app();
        self.app_audio = None; // release the capture before starting it again
        let Some(kind) = running.map(InputKind::Application) else { return };
        let (_, _, gain) = self.channel(kind);
        self.app_audio = Some(Input::start(kind, None, gain, Some(self.ctx.clone())));
    }

    /// Restarts the application's capture and, when that changes what desktop audio has to
    /// leave out, desktop audio too.
    fn restart_app_audio(&mut self) {
        self.start_app_audio();
        let wanted = system_kind(self.app_audio.as_ref().map(|a| a.kind), self.system_device());
        if self.system.as_ref().is_some_and(|s| s.kind != wanted) {
            self.restart_input(InputKind::System);
        }
    }

    fn restart_input(&mut self, kind: InputKind) {
        let kind = match kind {
            InputKind::System | InputKind::SystemExcept(_) => {
                system_kind(self.app_audio.as_ref().map(|a| a.kind), self.system_device())
            }
            other => other,
        };
        let (enabled, device, gain) = self.channel(kind);
        let slot = match kind {
            InputKind::System | InputKind::SystemExcept(_) => &mut self.system,
            InputKind::Microphone => &mut self.mic,
            InputKind::Application(_) => &mut self.app_audio,
        };
        *slot = None; // release the device before reopening it
        *slot = enabled.then(|| Input::start(kind, device, gain, Some(self.ctx.clone())));
        if kind == InputKind::Microphone
            && let Some(mic) = &self.mic
        {
            mic.shared.set_denoise(self.config.mic_denoise);
        }
    }

    fn restart_camera(&mut self, ctx: &egui::Context) {
        (self.camera, self.camera_texture, self.camera_seq, self.camera_ended_shown) = (None, None, None, false);
        if let Some(c) = &self.config.camera {
            self.camera = Some(Camera::start(c.device.clone(), Some(ctx.clone())));
        }
    }

    /// The camera overlay, when a camera is configured and running.
    fn overlay(&self) -> Option<Place> {
        self.camera.as_ref().filter(|c| !c.shared.ended()).and(self.config.camera.as_ref()).map(|c| c.place)
    }

    /// A camera that stopped by itself (unplugged, say): its picture leaves a recording going on
    /// until it sends one again, and the user is told of both.
    fn camera_ended(&mut self) {
        let Some(camera) = &self.camera else { return };
        let ended = camera.shared.ended();
        // On every pass: a camera can be back and gone again between two, leaving a picture.
        if ended
            && let Some(session) = self.active_session()
            && let Some(encoder) = session.shared.encoder.lock().unwrap().as_ref()
        {
            encoder.clear_overlay();
        }
        if ended == self.camera_ended_shown {
            return;
        }
        self.camera_ended_shown = ended;
        if !ended {
            return self.set_status(tr!("La cámara vuelve a funcionar.", "The camera works again."), None, false);
        }
        let error = camera.shared.error.lock().unwrap().clone().unwrap_or_default();
        self.set_status(tr!("La cámara se detuvo: {}", "The camera stopped: {}", error), None, true);
    }

    /// An audio input that failed while its sound was wanted, in a recording or the replay buffer:
    /// they go on without it until it works again, and the user is told of both.
    fn audio_ended(&mut self) {
        if !self.is_session_active() {
            return;
        }
        let names = [tr!("Audio del escritorio", "Desktop Audio"), "Mic/Aux", self.config.app_audio.as_deref().unwrap_or_default()];
        let mut told = Vec::new();
        for (i, input) in [&self.system, &self.mic, &self.app_audio].into_iter().enumerate() {
            // Desktop audio is on by default: a computer with no output has none to miss (macOS has
            // no list of them). One told as failed is not back because its device is gone.
            let missed = i != 0 || cfg!(target_os = "macos") || !self.system_devices.is_empty() || self.audio_ended_shown[i];
            let error = input.as_ref().and_then(|input| input.shared.error()).filter(|_| missed);
            let shown = std::mem::replace(&mut self.audio_ended_shown[i], error.is_some());
            match error {
                Some(e) if !shown => told.push(failed(tr!("Sin sonido de {}: {}", "No sound from {}: {}", names[i], e))),
                None if shown => told.push(Status { text: tr!("Vuelve el sonido de {}.", "Sound from {} is back.", names[i]), file: None, error: false }),
                _ => {}
            }
        }
        for status in told {
            self.announce(status);
        }
    }

    fn restart_preview(&mut self, ctx: &egui::Context) {
        self.preview = None;
        self.texture_seq = None;
        if self.active_session().is_some() {
            return;
        }
        #[cfg(not(target_os = "linux"))]
        if let Some(SourceId::Window(w)) = self.selected
            && !capture::window_open(w)
            && !self.follow_window(ctx)
        {
            return;
        }
        self.window_gone = None;
        let Some(source) = self.selected else { return };
        #[cfg(not(target_os = "linux"))]
        if let SourceId::Window(w) = source {
            self.window_owner = capture::window_owner(w);
        }
        #[cfg(not(target_os = "linux"))]
        if let SourceId::Monitor(m) = source
            && let Some(id) = crate::platform::capture::display_id(m)
        {
            self.display_id = Some(id);
        }
        let opts = SessionOptions {
            source,
            fps: self.config.preview_fps,
            cursor: self.config.cursor,
            preview_fps: self.config.preview_fps,
            record: None,
        };
        match Session::start(opts, Some(ctx.clone())) {
            Ok(s) => self.preview = Some(s),
            Err(e) => self.source_lost(tr!("No se pudo capturar la fuente: {}", "Could not capture the source: {}", e)),
        }
    }

    /// The selected window was closed. A game switching between full screen and a window closes
    /// its window and opens a new one with the same name, maybe a moment later: that one is
    /// selected instead. It is looked for every 250 ms for 2 s; then the source is lost.
    #[cfg(not(target_os = "linux"))]
    fn follow_window(&mut self, ctx: &egui::Context) -> bool {
        // Only a window that was not there before: not another one already open with that name.
        // Those listed when the window was first missed: by the next try a listing taken in the
        // background (macOS) may already hold the new window.
        let now = Instant::now();
        let sources = &self.sources;
        let gone = self.window_gone.get_or_insert_with(|| WindowGone {
            until: now + Duration::from_secs(2),
            next: now,
            known: sources.iter().map(|s| s.id).collect(),
            error: self.status.as_ref().filter(|s| s.error).map(|s| s.text.clone()),
        });
        let known = std::mem::take(&mut gone.known);
        self.refresh_source_list();
        let label = self.config.source_label.as_deref();
        if let Some(new) = new_window(&self.sources, &known, label, self.window_owner, capture::window_owner) {
            self.selected = Some(new);
            // Said to a hotkey pressed between the two windows; no longer so.
            self.status = self.status.take().filter(|s| s.text != source_gone());
            return true;
        }
        let gone = self.window_gone.as_mut().expect("set above");
        gone.known = known;
        if now < gone.until {
            gone.next = now + Duration::from_millis(250);
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            let error = self.window_gone.take().and_then(|gone| gone.error);
            // A message shown meanwhile, such as where the recording of that window went or why it
            // could not be saved, stays; an error from before does not.
            let shown = self.status.take().filter(|s| !s.error || Some(&s.text) != error.as_ref());
            self.source_lost(
                source_gone().into(),
            );
            if shown.is_some() {
                self.status = shown;
            }
        }
        false
    }

    /// The selected source cannot be captured (e.g. its window was closed): stop showing
    /// it as the source and drop its last frame from the preview.
    fn source_lost(&mut self, message: String) {
        #[cfg(not(target_os = "linux"))]
        if matches!(self.selected, Some(SourceId::Monitor(m)) if !crate::platform::capture::display_connected(m)) {
            // One that stands in for the saved source stays that.
            let saved = self.on_saved_source();
            self.display_gone = self.display_id.clone().map(|id| DisplayGone { id, saved, next: Instant::now(), said: message.clone() });
        }
        self.preview = None;
        self.selected = None;
        self.texture = None;
        self.texture_seq = None;
        self.source_lost_said = Some(message.clone());
        self.set_status(message, None, true);
    }

    /// Selects the display that was disconnected if it is back. A monitor on DisplayPort goes also
    /// when it is switched off or sleeps, and one on a dock or a KVM switch with it: a hotkey
    /// pressed later in a game recorded nothing.
    #[cfg(not(target_os = "linux"))]
    fn find_display(&mut self) -> bool {
        use crate::platform::capture::{display_id, list_displays};
        let Some(gone) = &self.display_gone else { return false };
        let is_it = |s: &Source| matches!(s.id, SourceId::Monitor(m) if display_id(m).as_ref() == Some(&gone.id));
        let (back, others): (Vec<Source>, Vec<Source>) = list_displays().into_iter().partition(is_it);
        // The saved source it stood in for goes first, with its region.
        let label = self.config.source_label.as_deref().filter(|_| !gone.saved);
        let saved = label.and_then(|label| saved_source(&others, label)).cloned();
        if saved.is_some() {
            self.config.region = self.config.region.or(self.config.absent_region.take());
        }
        let is_saved = gone.saved || saved.is_some();
        let Some(back) = saved.or(back.into_iter().next()) else { return false };
        let (id, label) = (back.id, back.label.clone());
        // Its number or its size may be others now.
        if is_saved && self.config.source_label.is_some() {
            self.config.source_label = Some(label);
        }
        self.status.take_if(|s| s.text == gone.said);
        #[cfg(target_os = "macos")]
        {
            self.display_back = self.display_gone.take();
        }
        self.display_gone = None;
        self.refresh_source_list();
        // Not in the last listing, on macOS: the new one is still being made.
        if !self.sources.iter().any(|s| s.id == id) {
            self.sources.push(back);
        }
        self.selected = Some(id);
        true
    }

    /// Looks for the display that was disconnected every few seconds, and shows it once it is back.
    #[cfg(not(target_os = "linux"))]
    fn follow_display(&mut self, ctx: &egui::Context) {
        const EVERY: Duration = Duration::from_secs(5);
        let now = Instant::now();
        let Some(gone) = self.display_gone.as_mut().filter(|gone| now >= gone.next) else { return };
        gone.next = now + EVERY;
        let (id, saved) = (gone.id.clone(), gone.saved);
        if self.find_display() {
            self.restart_preview(ctx);
            // Back, but not to be captured yet.
            if self.selected.is_none() {
                let said = self.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
                self.display_gone = Some(DisplayGone { id, saved, next: now + EVERY, said });
            }
        }
        if self.display_gone.is_some() {
            ctx.request_repaint_after(EVERY);
        }
    }

    fn handle(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            // The buttons are off meanwhile; a hotkey or the tray must not be left without an answer.
            Action::ToggleRecording | Action::ToggleReplay if matches!(self.rec, RecState::Saving(_)) => self.wait_until_saved(),
            Action::ToggleRecording => match self.rec {
                RecState::Active { recording: Some(_), .. } => self.stop_recording(ctx),
                _ => self.start_recording(ctx),
            },
            Action::ToggleReplay => match self.rec {
                RecState::Active { replay: true, .. } => self.stop_replay(ctx),
                _ => self.start_replay(ctx),
            },
            Action::SaveReplay => self.save_replay(ctx),
            Action::TogglePause => {
                if self.is_live()
                    && let Some(session) = self.active_session()
                {
                    let mut outputs = session.shared.outputs.lock().unwrap();
                    let paused = outputs.file_paused();
                    outputs.set_file_paused(!paused);
                }
            }
            Action::Screenshot => self.take_screenshot(ctx),
            Action::ToggleMicMute => {
                self.config.mic_muted = !self.config.mic_muted;
                self.apply_mic_gain();
            }
            Action::Talk(n, down) => {
                if down && self.talk_keyless {
                    self.set_push_to_talk(true);
                }
                self.talking[n] = down;
                self.apply_mic_gain();
            }
        }
    }

    /// Does what a hotkey asks for and returns the notice to show over whatever is on screen, as
    /// hotkeys work while the window is out of sight: what started or stopped (`true` for
    /// started), or why nothing did.
    fn handle_hotkey(&mut self, ctx: &egui::Context, action: Action) -> Option<(String, bool)> {
        let before = (self.is_recording(), self.is_replaying());
        // Out of the way, so that an error found there after is this hotkey's.
        let shown = self.status.take();
        #[cfg(not(target_os = "linux"))]
        let gone = self.display_gone.as_ref().map(|gone| gone.said.clone());
        self.handle(ctx, action);
        // The display it said was gone is back.
        #[cfg(not(target_os = "linux"))]
        let shown = shown.filter(|s| self.display_gone.is_some() || Some(&s.text) != gone.as_ref());
        // Push-to-talk has a key after all.
        let shown = shown.filter(|s| self.talk_keyless || s.text != talk_without_a_key());
        let after = (self.is_recording(), self.is_replaying());
        let error = self.status.as_ref().filter(|s| s.error).map(|s| (s.text.clone(), false));
        // Starting a recording clears the message on purpose.
        if self.status.is_none() && (before.0 || !after.0) {
            self.status = shown;
        }
        hotkey_notice(before, after).map(|(text, on)| (text.to_owned(), on)).or(error)
    }

    /// Does what the tray menu asks for. The window may be out of sight: why it could not be done
    /// is also a notification, if they are on.
    fn handle_tray(&mut self, ctx: &egui::Context, action: Action) {
        let Some((text, _)) = self.handle_hotkey(ctx, action) else { return };
        if let Some(status) = self.status.take_if(|s| s.error && s.text == text) {
            self.announce(status);
        }
    }

    fn wait_until_saved(&mut self) {
        self.set_status(tr!("Espera a que se guarde la grabación.", "Wait until the recording is saved."), None, true);
    }

    /// Mic/Aux is silent while push-to-talk is set up and its hotkey is not held.
    fn mic_waiting_to_talk(&self) -> bool {
        self.push_to_talk && !self.talking.contains(&true)
    }

    fn mic_gain(&self) -> f32 {
        channel_gain(self.config.mic_volume, self.config.mic_muted || self.mic_waiting_to_talk())
    }

    fn apply_mic_gain(&self) {
        if let Some(mic) = &self.mic {
            mic.shared.set_gain(self.mic_gain());
        }
    }

    fn start_recording(&mut self, ctx: &egui::Context) {
        if let Some(problem) = self.output_dir_problem() {
            return self.set_status(problem, None, true);
        }
        if let Err(e) = std::fs::create_dir_all(&self.config.output_dir) {
            return self.set_status(tr!("No se puede usar la ruta de grabación: {}", "Cannot use the recording path: {}", e), None, true);
        }
        if !self.start_session(ctx) {
            return;
        }
        let RecState::Active { session, recording, .. } = &mut self.rec else { return };
        let path = new_output(&self.config.output_dir, None, "mp4", &mut self.named);
        session.shared.outputs.lock().unwrap().start_file(path.clone());
        *recording = Some(Recording);
        self.status = None;
        // Saved now, so the next start can repair the file if Obs Lite stops while writing it.
        self.config.recording_started(path);
        let _ = self.config.save();
    }

    fn start_replay(&mut self, ctx: &egui::Context) {
        if !self.start_session(ctx) {
            return;
        }
        let RecState::Active { session, replay, .. } = &mut self.rec else { return };
        let max_bytes = (self.config.replay_max_ram_mb as usize).saturating_mul(1024 * 1024);
        session.shared.outputs.lock().unwrap().set_replay_with_limit(Some(self.config.replay_seconds), Some(max_bytes));
        *replay = true;
        self.kept_replay = None;
    }

    /// Opens the recordings' folder, made now if nothing has been saved in it yet: the file manager
    /// opened another one, or none, without a word. Not waited for, as in `DiskMeter`, and nor does
    /// exit, unlike with `spawn_job`.
    fn show_recordings(&mut self, ctx: &egui::Context) {
        if let Some(problem) = self.output_dir_problem() {
            return self.set_status(problem, None, true);
        }
        let (tx, rx) = mpsc::channel();
        self.folder_error = Some(rx);
        let (dir, ctx) = (self.config.output_dir.clone(), ctx.clone());
        thread::spawn(move || match std::fs::create_dir_all(&dir) {
            Ok(()) => crate::platform::sys::open_folder(&dir),
            Err(e) => {
                let _ = tx.send(tr!("No se puede usar la ruta de grabación: {}", "Cannot use the recording path: {}", e));
                ctx.request_repaint();
            }
        });
    }

    /// Why files cannot go to the recordings folder, if they cannot.
    fn output_dir_problem(&self) -> Option<String> {
        crate::platform::sys::volatile(&self.config.output_dir).then(|| {
            tr!(
                "La ruta de grabación no está compartida con Obs Lite: lo que se guardara ahí se perdería al cerrarlo. Elige la carpeta con Examinar.",
                "The recording path is not shared with Obs Lite: anything saved there would be lost when it closes. Choose the folder with Browse."
            )
            .to_owned()
        })
    }

    /// Saves the replay buffer as a new file, in the background.
    fn save_replay(&mut self, ctx: &egui::Context) {
        let toast_cfg = self.config.toast.clone();
        let theme_preset = self.config.theme;
        let notify_err = |msg: &str| {
            if toast_cfg.enabled && toast_cfg.on_error {
                dispatch_toast(&toast_cfg, theme_preset, tr!("Error al guardar clip", "Clip save failed"), msg, true, None, false);
            }
        };
        let running = self.active_session().filter(|_| self.is_replaying()).map(|session| &session.shared.outputs);
        let Some(outputs) = running.or(self.kept_replay.as_ref().map(|kept| &kept.outputs)) else {
            let msg = tr!("Inicia el búfer de repetición para poder guardar repeticiones.", "Start the replay buffer to save replays.");
            notify_err(msg);
            return self.set_status(msg, None, true);
        };
        let dir = self.config.replay_dir.as_ref().filter(|p| p.is_absolute()).unwrap_or(&self.config.output_dir).clone();
        if crate::platform::sys::volatile(&dir) {
            let msg = tr!(
                "La ruta de grabación no está compartida con Obs Lite: lo que se guardara ahí se perdería al cerrarlo. Elige la carpeta con Examinar.",
                "The recording path is not shared with Obs Lite: anything saved there would be lost when it closes. Choose the folder with Browse."
            )
            .to_owned();
            notify_err(&msg);
            return self.set_status(msg, None, true);
        }
        if self.config.replay_low_disk_guard_mb > 0 {
            let probe_dir = if dir.exists() { dir.as_path() } else { dir.parent().unwrap_or(&dir) };
            let min_bytes = u64::from(self.config.replay_low_disk_guard_mb) * 1024 * 1024;
            if let Some(free) = crate::platform::sys::free_space(probe_dir)
                && free < min_bytes
            {
                let free_mb = free / (1024 * 1024);
                let msg = tr!(
                    "Espacio libre insuficiente ({} MB < límite {} MB).",
                    "Low disk space ({} MB free < {} MB guard).",
                    free_mb,
                    self.config.replay_low_disk_guard_mb
                );
                notify_err(&msg);
                return self.set_status(msg, None, true);
            }
        }
        let max_secs = (self.config.replay_quick_save_seconds > 0).then_some(self.config.replay_quick_save_seconds);
        let replay = outputs.lock().unwrap().replay_last(max_secs);
        let replay = match replay {
            Ok(replay) => replay,
            Err(e) => {
                notify_err(&e);
                return self.set_status(tr!("No se pudo guardar la repetición: {}", "Could not save the replay: {}", e), None, true);
            }
        };
        let prefix = sanitize_replay_prefix(&self.config.replay_prefix);
        let path = new_output_joined(&dir, Some(&prefix), "mp4", &mut self.named);
        if let Some(kept) = &mut self.kept_replay {
            kept.path = Some(path.clone());
        }
        self.spawn_job(ctx, move || match std::fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(|e| e.to_string()).and_then(|()| replay.save(path)) {
            Ok(path) => {
                if toast_cfg.enabled && toast_cfg.on_replay {
                    let short = path.file_name().and_then(|n| n.to_str()).unwrap_or("replay.mp4");
                    dispatch_toast(&toast_cfg, theme_preset, tr!("Clip guardado", "Clip saved"), short, false, Some(&path), true);
                }
                saved(tr!("Repetición guardada en '{}'", "Replay saved to '{}'", crate::platform::sys::display_path(&path).display()), path)
            }
            Err(e) => {
                if toast_cfg.enabled && toast_cfg.on_error {
                    dispatch_toast(&toast_cfg, theme_preset, tr!("Error al guardar clip", "Clip save failed"), &e, true, None, false);
                }
                failed(tr!("No se pudo guardar la repetición: {}", "Could not save the replay: {}", e))
            }
        });
    }

    /// Runs `job` on another thread; its status is shown when it ends, and exit waits for it.
    fn spawn_job(&mut self, ctx: &egui::Context, job: impl FnOnce() -> Status + Send + 'static) {
        let ctx = ctx.clone();
        self.jobs.push(thread::spawn(move || {
            let status = job();
            ctx.request_repaint();
            status
        }));
    }

    /// Starts capturing and encoding for a recording or the replay buffer, unless already
    /// doing so. Returns whether the session is running.
    fn start_session(&mut self, ctx: &egui::Context) -> bool {
        match self.rec {
            RecState::Active { .. } => {
                // What is not working is told again: the session goes on without it, and so does
                // a recording started in it.
                (self.camera_ended_shown, self.audio_ended_shown) = (false, [false; 3]);
                return true;
            }
            RecState::Saving(_) => return false,
            RecState::Idle => {}
        }
        #[cfg(not(target_os = "linux"))]
        self.find_display();
        let Some(source) = self.selected else {
            self.set_status(tr!("Añade una fuente con el botón + del panel Fuentes.", "Add a source with the + button in the Sources dock."), None, true);
            return false;
        };
        self.audio_ended_shown = [false; 3];
        // One capture session at a time: the recording session also feeds the preview. Its
        // pictures are counted from 0 again, so the one on screen is not taken for its first.
        self.preview = None;
        self.texture_seq = None;
        // A menu left open (the session started from a hotkey) would still change the sources.
        egui::Popup::close_all(ctx);
        // So would a region still being drawn, which would show on the preview but not be in the
        // file: the session takes the one set now.
        (self.picking_region, self.region_drag) = (false, None);

        // The application may have started, restarted or exited since, and a device that failed
        // (unplugged) may be back.
        if self.config.app_audio.is_some() && app_audio_stale(self.captured_app(), self.running_app(), input_failed(&self.app_audio)) {
            self.restart_app_audio();
        }
        // A chosen device may have been plugged in or out since the lists were made: one that is
        // back is used again, and one that is gone gives way to the default device. Inputs on the
        // default device follow it by themselves, so the lists are only made for a chosen one.
        if self.config.system_device.is_some() || self.config.mic_device.is_some() {
            self.refresh_devices();
        }
        let mic_device = connected(&self.config.mic_device, &self.mic_devices);
        let (system_stale, mic_stale) = (
            input_failed(&self.system) || on_other_device(&self.system, self.system_device()),
            input_failed(&self.mic) || on_other_device(&self.mic, mic_device),
        );
        if system_stale {
            self.restart_input(InputKind::System);
        }
        if mic_stale {
            self.restart_input(InputKind::Microphone);
        }
        // A camera that stopped (unplugged, say) or was paused while hidden may need restarting.
        if self.config.camera.is_some() && self.camera.as_ref().is_none_or(|c| c.shared.ended()) {
            self.restart_camera(ctx);
        }
        // A game that just changed between full screen and a window closed the one selected: the new
        // one is recorded.
        #[cfg(not(target_os = "linux"))]
        let source = match source {
            SourceId::Window(w) if !capture::window_open(w) => match self.follow_window(ctx).then_some(self.selected).flatten() {
                Some(new) => {
                    self.window_gone = None;
                    new
                }
                None => {
                    self.set_status(source_gone(), None, true);
                    return false;
                }
            },
            source => source,
        };
        let inputs: Vec<_> =
            [&self.system, &self.mic, &self.app_audio].into_iter().flatten().map(|i| i.shared.clone()).collect();
        self.encoder_checked = false;
        let opts = SessionOptions {
            source,
            fps: self.config.fps,
            cursor: self.config.cursor,
            preview_fps: self.config.preview_fps,
            record: Some(RecordConfig {
                quality: self.config.quality,
                resolution: self.config.resolution,
                stretch_16_9: self.config.stretch_16_9,
                audio_tracks: audio_tracks(inputs.len(), self.config.separate_audio_tracks),
                region: self.config.region,
                overlay: self.overlay(),
                camera: self.overlay().and(self.camera.as_ref()).map(|c| c.shared.clone()),
                encoder: EncoderOptions {
                    preference: self.config.encoder_preference,
                    video_bitrate_kbps: self.config.video_bitrate_kbps,
                    rate_control: self.config.rate_control,
                    keyframe_interval_secs: self.config.keyframe_interval_secs,
                    preset: self.config.encoder_preset,
                    audio_bitrate_kbps: self.config.audio_bitrate_kbps,
                    log_enabled: self.config.encoder_log,
                },
            }),
        };
        let session = match Session::start(opts, Some(ctx.clone())) {
            Ok(s) => s,
            Err(e) => {
                self.restart_preview(ctx);
                self.set_status(tr!("No se pudo iniciar la grabación: {}", "Could not start recording: {}", e), None, true);
                return false;
            }
        };
        let mixer = (!inputs.is_empty()).then(|| {
            let shared = session.shared.clone();
            let separate = audio_tracks(inputs.len(), self.config.separate_audio_tracks) > 1;
            Mixer::start(inputs, separate, shared.encoder_ready.clone(), shared.clock.clone(), move |track, pcm| {
                if let Some(enc) = shared.encoder.lock().unwrap().as_ref() {
                    enc.push_audio(track, pcm);
                }
            })
        });
        if let Some(camera) = &self.camera {
            let shared = session.shared.clone();
            *camera.shared.sink.lock().unwrap() = Some(Box::new(move |frame: &CameraFrame| {
                // Scale outside the encoder lock: audio and screen frames wait on it, and audio
                // arriving late made the encoder emit black frames.
                let size = (frame.width, frame.height);
                let Some(rect) = shared.encoder.lock().unwrap().as_ref().and_then(|e| e.overlay_rect(size)) else { return };
                let pixels = camera::resize(&frame.bgra, size, (rect.2, rect.3));
                if let Some(enc) = shared.encoder.lock().unwrap().as_ref() {
                    enc.push_overlay(rect, pixels);
                }
            }));
        }
        self.rec = RecState::Active { session, mixer, recording: None, replay: false };
        true
    }

    fn stop_recording(&mut self, ctx: &egui::Context) {
        let RecState::Active { session, recording, replay, .. } = &mut self.rec else { return };
        if recording.is_none() {
            return;
        }
        if !*replay {
            return self.stop_session(ctx, StopReason::User);
        }
        *recording = None;
        // The replay buffer keeps the session going: only the file ends.
        let file = session.shared.outputs.lock().unwrap().take_file();
        let toast_cfg = self.config.toast.clone();
        let theme_preset = self.config.theme;
        self.set_status(tr!("Guardando grabación…", "Saving recording…"), None, false);
        self.spawn_job(ctx, move || match file.map(PendingFile::finish) {
            Some(Ok(path)) => {
                if toast_cfg.enabled && toast_cfg.on_recording {
                    let short = path.file_name().and_then(|n| n.to_str()).unwrap_or("recording.mp4");
                    dispatch_toast(&toast_cfg, theme_preset, tr!("Grabación guardada", "Recording saved"), short, false, Some(&path), false);
                }
                saved(tr!("Grabación guardada en '{}'", "Recording saved to '{}'", crate::platform::sys::display_path(&path).display()), path)
            }
            Some(Err(e)) => {
                if toast_cfg.enabled && toast_cfg.on_error {
                    dispatch_toast(&toast_cfg, theme_preset, tr!("Error al guardar grabación", "Recording save failed"), &e, true, None, false);
                }
                failed(tr!("Error al guardar la grabación: {}", "Error saving the recording: {}", e))
            }
            None => failed(tr!("no se capturó ningún fotograma", "no frames were captured").into()),
        });
    }

    fn stop_replay(&mut self, ctx: &egui::Context) {
        let RecState::Active { session, recording, replay, .. } = &mut self.rec else { return };
        *replay = false;
        if recording.is_none() {
            return self.stop_session(ctx, StopReason::User);
        }
        session.shared.outputs.lock().unwrap().set_replay(None);
    }

    /// Ends capture and encoding, writing out the recording if there is one.
    fn stop_session(&mut self, ctx: &egui::Context, why: StopReason) {
        let RecState::Active { session, mixer, recording, replay } = std::mem::replace(&mut self.rec, RecState::Idle) else {
            return;
        };
        drop(mixer);
        if let Some(camera) = &self.camera {
            *camera.shared.sink.lock().unwrap() = None;
        }
        // What the encoder still has goes there too, as it is finished below.
        let outputs = session.shared.outputs.clone();
        let (encoder, stop_error) = session.stop();
        let mut reason = stop_message(&why, stop_error.as_deref(), recording.is_some());
        if replay && !matches!(why, StopReason::User) && outputs.lock().unwrap().replay().is_ok() {
            self.kept_replay = Some(KeptReplay { outputs, path: None });
            if recording.is_none() {
                let still = tr!("Aún puedes guardar la repetición.", "You can still save the replay.");
                reason = reason.map(|reason| format!("{reason} {still}"));
            }
        }
        // Sharing stopped from the desktop: a preview started now would ask the desktop for it again,
        // or be given it back without asking.
        #[cfg(target_os = "linux")]
        if matches!(why, StopReason::Ended) && stop_error.is_none() && self.selected == Some(SourceId::Portal) {
            (self.selected, self.texture) = (None, None);
        }
        self.capture_error = stop_error.clone().filter(|_| matches!(why, StopReason::Ended));
        if recording.is_none() {
            // Only the replay buffer: nothing to write; let the encoder wind down elsewhere.
            if let Some(encoder) = encoder {
                thread::spawn(move || encoder.finish().map(PendingFile::finish));
            }
            self.restart_preview(ctx);
            if let Some(reason) = reason {
                self.announce(failed(reason));
            }
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        // Finalizing the MP4 can take a moment; keep the UI responsive.
        thread::spawn(move || {
            let result = match encoder.map(Encoder::finish) {
                Some(Some(file)) => file.finish(),
                _ => Err(stop_error.unwrap_or_else(|| tr!("no se capturó ningún fotograma", "no frames were captured").into())),
            };
            let _ = tx.send(result);
            ctx2.request_repaint();
        });
        self.rec = RecState::Saving(rx);
        self.set_status(reason.unwrap_or_else(|| tr!("Guardando grabación…", "Saving recording…").into()), None, false);
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.started_minimized) {
            #[cfg(windows)]
            if let (Some(window), Some(place)) = (self.native_window, self.config.window)
                && let Some(position) = place.position
            {
                crate::platform::sys::move_window(window, position, place.maximized);
            }
            if self.config.window.is_some_and(|w| w.maximized) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }
        if std::mem::take(&mut self.hidden) {
            self.set_taskbar_button(true);
        }
        self.closed_at = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        // Wayland lets no app bring its own window back: the desktop points it out instead.
        #[cfg(target_os = "linux")]
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
    }

    /// Sends the window to the tray the way minimizing does: minimized, with no taskbar button.
    /// A window hidden outright (`Visible(false)`) would stop eframe from handling hotkeys and
    /// tray clicks, so Save Replay would do nothing.
    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        if self.tray.is_none() {
            return;
        }
        self.set_taskbar_button(false);
        self.hidden = true;
        self.closed_at = Some(Instant::now());
        self.clips.release_textures();
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }

    /// Keeps where the window is and how big, for `on_exit` to save. Minimized or full screen it
    /// is not where it should open again; maximized, its size and place are the ones from before.
    fn track_window_place(&mut self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        // The size from the area egui draws in, known everywhere: the window's own rectangles
        // need its position, which Wayland does not tell.
        let (minimized, maximized, fullscreen, outer, size, scale) = ctx.input(|i| {
            let v = i.viewport();
            (v.minimized, v.maximized, v.fullscreen, v.outer_rect, i.viewport_rect().size(), v.native_pixels_per_point)
        });
        if minimized == Some(true) || fullscreen == Some(true) {
            return;
        }
        let maximized = maximized == Some(true);
        let mut place = self.window_place.or(self.config.window).unwrap_or(WindowPlace { position: None, size: [1180.0, 800.0], maximized });
        place.maximized = maximized;
        if !maximized && size.x > 0.0 && size.y > 0.0 {
            place.size = [size.x * zoom, size.y * zoom];
            // egui's points are the desktop's pixels divided by the screen's scale and the zoom.
            let pixels = outer.zip(scale).map(|(outer, scale)| outer.min * scale * zoom);
            place.position = if cfg!(windows) { pixels.map(|p| [p.x.round() as i32, p.y.round() as i32]) } else { None };
        }
        self.window_place = Some(place);
    }

    fn set_taskbar_button(&self, visible: bool) {
        if let Some(window) = self.native_window {
            crate::platform::sys::set_taskbar_button(window, visible);
        }
    }

    /// File › Export Settings: a copy of the settings in use wherever the user chooses.
    fn export_settings(&mut self, frame: &eframe::Frame) {
        let mut dialog = file_dialog(frame).set_file_name("settings.json").add_filter("JSON", &["json"]);
        if let Some(folder) = crate::config::export_folder() {
            dialog = dialog.set_directory(folder);
        }
        let Some(target) = dialog.save_file() else { return };
        match self.config.export_to(&target) {
            Ok(()) => {
                let shown = crate::platform::sys::display_path(&target);
                self.set_status(tr!("Ajustes exportados a '{}'", "Settings exported to '{}'", shown.display()), Some(target), false);
            }
            Err(e) => self.set_status(tr!("No se pudieron exportar los ajustes: {}", "Could not export the settings: {}", e), None, true),
        }
    }

    /// Saves the newest frame of the current source as a PNG in the recordings folder.
    fn take_screenshot(&mut self, ctx: &egui::Context) {
        if matches!(self.rec, RecState::Saving(_)) {
            return self.wait_until_saved();
        }
        if let Some(problem) = self.output_dir_problem() {
            return self.set_status(problem, None, true);
        }
        let mut one_shot: Option<Session> = None;
        let (session, snapshot_result) = if let Some(session) = self.active_session().or(self.preview.as_ref()) {
            (session, session.snapshot())
        } else if let Some(source) = self.selected {
            let opts = SessionOptions {
                source,
                fps: self.config.preview_fps,
                cursor: self.config.cursor,
                preview_fps: self.config.preview_fps,
                record: None,
            };
            match Session::start(opts, None) {
                Ok(s) => {
                    one_shot = Some(s);
                    let s_ref = one_shot.as_ref().expect("set above");
                    let deadline = Instant::now() + Duration::from_millis(500);
                    let mut res = s_ref.snapshot();
                    while res.is_err() && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(15));
                        res = s_ref.snapshot();
                    }
                    (s_ref, res)
                }
                Err(e) => {
                    return self.set_status(tr!("No se pudo hacer la captura: {}", "Could not take the screenshot: {}", e), None, true);
                }
            }
        } else {
            return self.set_status(tr!("Añade una fuente con el botón + del panel Fuentes.", "Add a source with the + button in the Sources dock."), None, true);
        };
        let (mut width, mut height, mut rgba) = match snapshot_result {
            Ok(image) => image,
            Err(e) => return self.set_status(tr!("No se pudo hacer la captura: {}", "Could not take the screenshot: {}", e), None, true),
        };
        let stretch = self.stretch_applies(Some(session), Some((width, height)));
        drop(one_shot);
        let area = match capture::recorded_area(self.config.region, (width, height)) {
            Ok(area) => area,
            Err(e) => return self.set_status(tr!("No se pudo hacer la captura: {}", "Could not take the screenshot: {}", e), None, true),
        };
        if let Some(region) = area {
            rgba = capture::crop_rgba(&rgba, width, region);
            (width, height) = (region.width, region.height);
        }
        // Stretch to 16:9 records the source stretched to the frame, so the screenshot
        // shows that too, with the webcam placed as in the recording. The recording is
        // even-sized, so an odd-sized source loses its last row or column by cropping:
        // crop the snapshot to the recorded size first, or the resize would resample
        // the whole picture and blur it. A source under 2 pixels on a side has nothing left
        // after that crop, so it is saved as it is.
        if width >= 2 && height >= 2 && stretch {
            let even = (width & !1, height & !1);
            if (width, height) != even {
                rgba = capture::crop_rgba(&rgba, width, Region { x: 0, y: 0, width: even.0, height: even.1 });
                (width, height) = even;
            }
            let frame = crate::config::canvas_size(true, (width, height));
            if frame != (width, height) {
                rgba = camera::resize(&rgba, (width, height), frame);
                (width, height) = frame;
            }
        }
        if let (Some(place), Some(camera)) = (self.overlay(), self.camera.as_ref())
            && let Some(frame) = camera.shared.latest.lock().unwrap().clone()
        {
            paste_camera(&mut rgba, width, height, &frame, place);
        }
        self.save_screenshot(ctx, width, height, rgba);
    }

    /// Writes the picture as a PNG in the recordings folder. PNG encoding of a large frame takes
    /// a moment, so it happens on another thread; exit waits for it, or the file would be left
    /// cut short.
    fn save_screenshot(&mut self, ctx: &egui::Context, width: u32, height: u32, rgba: Vec<u8>) {
        let path = new_output(&self.config.output_dir, Some(tr!("Captura", "Screenshot")), "png", &mut self.named);
        let toast_cfg = self.config.toast.clone();
        let theme_preset = self.config.theme;
        self.spawn_job(ctx, move || {
            match std::fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(|e| e.to_string()).and_then(|()| capture::write_png(&path, width, height, &rgba)) {
                Ok(()) => {
                    if toast_cfg.enabled && toast_cfg.on_screenshot {
                        let short = path.file_name().and_then(|n| n.to_str()).unwrap_or("screenshot.png");
                        dispatch_toast(&toast_cfg, theme_preset, tr!("Captura guardada", "Screenshot saved"), short, false, Some(&path), false);
                    }
                    saved(tr!("Captura guardada en '{}'", "Screenshot saved to '{}'", crate::platform::sys::display_path(&path).display()), path)
                }
                Err(e) => {
                    if toast_cfg.enabled && toast_cfg.on_error {
                        dispatch_toast(&toast_cfg, theme_preset, tr!("Error al capturar", "Screenshot failed"), &e, true, None, false);
                    }
                    failed(tr!("No se pudo guardar la captura: {}", "Could not save the screenshot: {}", e))
                }
            }
        });
    }

    /// Saves the newest frame of the current source as a PNG in the recordings folder.
    /// first one picks the saved source and starts what needed the lists; a failed one (the
    /// Screen Recording permission) is said in the status bar, and asked for again a few times while
    /// that source is still to be picked.
    #[cfg(target_os = "macos")]
    fn read_listing(&mut self, ctx: &egui::Context) {
        let (generation, error) = capture::listing();
        if generation == self.listing {
            if self.list_again.0.take_if(|at| Instant::now() >= *at).is_some() {
                capture::list_sources();
            }
            return;
        }
        let first = self.listing == 0;
        let again = self.pick_pending && !first;
        self.listing = generation;
        let saved = self.on_saved_source();
        self.sources = capture::listed_sources();
        self.audio_apps = capture::listed_audio_apps();
        if self.pick_pending && error.is_some() {
            const AFTER: Duration = Duration::from_secs(5);
            if self.list_again.1 > 0 {
                self.list_again = (Some(Instant::now() + AFTER), self.list_again.1 - 1);
                ctx.request_repaint_after(AFTER);
            }
        } else if std::mem::take(&mut self.pick_pending) {
            let said = self.source_lost_said.take();
            self.status.take_if(|s| Some(&s.text) == said.as_ref());
            self.pick_saved_source();
            self.restart_preview(ctx);
        } else if let Some(display) = self.selected_source().filter(|s| saved && matches!(s.id, SourceId::Monitor(_))) {
            // Its name follows the language, and the listing with the new names comes after the
            // change: saved under the old one, the display would not be found at the next start. A
            // window keeps the name `follow_window` looks for.
            self.config.source_label = Some(display.label.clone());
        }
        if first && app_audio_stale(self.captured_app(), self.running_app(), input_failed(&self.app_audio)) {
            self.restart_app_audio();
        }
        if let Some(e) = error
            && (first || !again && self.status.as_ref().is_none_or(|s| s.text != e))
        {
            self.source_lost_said = Some(e.clone());
            self.set_status(e, None, true);
        }
    }

    /// Background bookkeeping; runs even while the window is minimized.
    fn poll(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        self.read_listing(ctx);
        let actions: Vec<Action> = self.actions.lock().unwrap().drain(..).collect();
        for action in actions {
            let notice = self.handle_hotkey(ctx, action);
            if self.config.notifications
                && let Some((text, on)) = notice
            {
                crate::platform::sys::flash(&text, on);
            }
        }
        if let Some(e) = self.hotkeys.as_ref().and_then(GlobalHotkeys::take_error) {
            // The desktop took none of them: push-to-talk would keep Mic/Aux silent for good.
            self.set_push_to_talk(false);
            self.set_status(tr!("Atajos globales no disponibles: {}", "Global hotkeys unavailable: {}", e), None, true);
        }
        let unassigned = self.hotkeys.as_ref().map(GlobalHotkeys::take_unassigned).unwrap_or_default();
        let talks = &self.talk_bindings;
        if self.push_to_talk && !talks.is_empty() && talks.iter().all(|talk| unassigned.contains(talk)) {
            // The desktop gave them no key: nothing could ever let Mic/Aux through.
            self.set_push_to_talk(false);
            self.talk_keyless = true;
            self.set_status(talk_without_a_key(), None, true);
        }
        let commands: Vec<TrayCommand> = self.tray_commands.lock().unwrap().drain(..).collect();
        for command in commands {
            match command {
                // Settings applies a copy of the config taken when it opened, which a session started
                // now would not be in; stopping is fine.
                TrayCommand::ToggleRecording | TrayCommand::ToggleReplay if self.settings.is_some() && !self.is_session_active() => {
                    self.announce(failed(tr!("Cierra los ajustes para empezar.", "Close Settings to start.").into()));
                }
                TrayCommand::ToggleRecording => self.handle_tray(ctx, Action::ToggleRecording),
                TrayCommand::TogglePause => self.handle_tray(ctx, Action::TogglePause),
                TrayCommand::ToggleReplay => self.handle_tray(ctx, Action::ToggleReplay),
                TrayCommand::SaveReplay => self.handle_tray(ctx, Action::SaveReplay),
                TrayCommand::Screenshot => self.handle_tray(ctx, Action::Screenshot),
                TrayCommand::Show => self.show_window(ctx),
                TrayCommand::Exit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        // Close to tray when clicking the window's X button; only explicit Exit quits.
        if !cfg!(test) && ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_to_tray(ctx);
        }
        // Non-blocking auto-start Replay Buffer with up to 3 retries spaced 2 seconds apart.
        if let Some(mut ar) = self.auto_replay.take() {
            if self.is_replaying() || self.is_session_active() {
                // Already running; nothing left to do.
            } else if Instant::now() < ar.next_try {
                let wait = ar.next_try.saturating_duration_since(Instant::now());
                self.auto_replay = Some(ar);
                ctx.request_repaint_after(wait);
            } else {
                self.start_replay(ctx);
                if !self.is_replaying() && ar.retries_left > 0 {
                    ar.retries_left -= 1;
                    ar.next_try = Instant::now() + Duration::from_secs(2);
                    self.auto_replay = Some(ar);
                    ctx.request_repaint_after(Duration::from_secs(2));
                }
            }
        }
        self.track_window_place(ctx);
        // Minimize to tray: the window stays minimized (a hidden window would stop eframe from
        // handling hotkeys and tray clicks) and only loses its taskbar button.
        let minimized = ctx.input(|i| i.viewport().minimized);
        // If creating the tray icon failed, the taskbar must still offer a way back.
        let minimize_to_tray = self.config.minimize_to_tray && self.tray.is_some();
        // Just closed to the tray: the window is not reported minimized for a moment yet.
        let settling = self.closed_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
        let keep_hidden = minimize_to_tray || self.closed_at.is_some();
        if minimize_to_tray && !self.hidden && minimized == Some(true) {
            self.set_taskbar_button(false);
            self.hidden = true;
        } else if self.hidden && !settling && (!keep_hidden || minimized == Some(false)) {
            // Restored some other way (e.g. Alt+Tab), or no longer minimizing to the tray.
            self.set_taskbar_button(true);
            self.hidden = false;
            self.closed_at = None;
        }
        let state = TrayState {
            recording: self.is_recording(),
            can_pause: self.is_live(),
            paused: self.is_paused(),
            replay: self.is_replaying(),
            can_save_replay: self.can_save_replay(),
            saving: matches!(self.rec, RecState::Saving(_)),
            language: i18n::current(),
        };
        if let Some(tray) = &mut self.tray {
            tray.update(state);
        }

        if let RecState::Saving(rx) = &self.rec
            && let Ok(result) = rx.try_recv()
        {
            self.rec = RecState::Idle;
            // Before the status: if the source is gone, its error must not hide where the file went.
            self.restart_preview(ctx);
            self.preview_after_saving = true;
            // Said again: why the recording is shorter than expected must not go with "saving…".
            let stopped = self.capture_error.take();
            match result {
                Ok(path) => {
                    self.config.recording_finished(&path);
                    if self.config.toast.enabled && self.config.toast.on_recording {
                        let (toast_cfg, theme_preset, toast_path) = (self.config.toast.clone(), self.config.theme, path.clone());
                        let title = tr!("Grabación guardada", "Recording saved");
                        std::thread::spawn(move || {
                            let short = toast_path.file_name().and_then(|n| n.to_str()).unwrap_or("recording.mp4");
                            dispatch_toast(&toast_cfg, theme_preset, title, short, false, Some(&toast_path), false);
                        });
                    }
                    let shown = crate::platform::sys::display_path(&path);
                    let msg = match stopped {
                        Some(e) => tr!("La captura se detuvo: {}. Grabación guardada en '{}'", "Capture stopped: {}. Recording saved to '{}'", e, shown.display()),
                        None => tr!("Grabación guardada en '{}'", "Recording saved to '{}'", shown.display()),
                    };
                    self.announce(saved(msg, path));
                }
                Err(e) => {
                    let e = stopped.filter(|stopped| *stopped != e).map(|stopped| format!("{stopped}; {e}")).unwrap_or(e);
                    if self.config.toast.enabled && self.config.toast.on_error {
                        dispatch_toast(&self.config.toast, self.config.theme, tr!("Error al guardar grabación", "Recording save failed"), &e, true, None, false);
                    }
                    self.announce(failed(tr!("Error al guardar la grabación: {}", "Error saving the recording: {}", e)));
                }
            }
        }

        self.repair_recordings();
        let (done, running) = std::mem::take(&mut self.jobs).into_iter().partition(JoinHandle::is_finished);
        self.jobs = running;
        // A recording saved while the replay buffer goes on, a replay or a screenshot. Errors
        // last: a file saved at the same moment must not hide them.
        let mut statuses: Vec<Status> = done.into_iter().filter_map(|job| job.join().ok()).collect();
        statuses.sort_by_key(|s| s.error);
        for status in statuses {
            if let Some(path) = &status.file {
                self.config.recording_finished(path);
                self.kept_replay.take_if(|kept| kept.path.as_ref() == Some(path));
                if !status.error {
                    self.saved_clips_session.insert(path.clone());
                    self.clips.mark_dirty();
                }
            }
            self.announce(status);
        }

        // An encoder that failed ends the session, replay buffer included: nothing more would be
        // encoded. A recording that cannot be written (its folder, a full disk) is stopped now,
        // not when the user stops it, so the error shows right away.
        if let RecState::Active { session, recording, .. } = &self.rec {
            let outputs = session.shared.outputs.lock().unwrap();
            if let Some(e) = outputs.encoder_error().map(str::to_owned) {
                drop(outputs);
                return self.stop_session(ctx, StopReason::EncoderFailed(e));
            }
            if recording.is_some() && outputs.failed() {
                drop(outputs);
                return self.stop_recording(ctx);
            }
        }
        if self.active_session().is_some_and(Session::is_finished) {
            return self.stop_session(ctx, StopReason::Ended);
        }
        if self.preview.as_ref().is_some_and(Session::is_finished) {
            let preview = self.preview.take().expect("checked");
            #[cfg(target_os = "macos")]
            let by_user = preview.stopped_by_user();
            #[cfg(not(target_os = "macos"))]
            let by_user = false;
            let started = preview.shared.frames.load(Ordering::Relaxed) > 0;
            if started {
                self.preview_after_saving = false;
            }
            let (_, error) = preview.stop();
            #[cfg(target_os = "macos")]
            if started || by_user {
                self.display_back = None;
            }
            match error {
                Some(_) if !by_user && retry_display(self.selected, self.display_retried) => {
                    self.display_retried = Some(Instant::now());
                    self.restart_preview(ctx);
                }
                Some(e) => {
                    // On macOS a capture that cannot start says so a moment later: where the
                    // recording just made went stays in sight.
                    let after_saving = std::mem::take(&mut self.preview_after_saving);
                    let shown = self.status.take_if(|s| after_saving && !started && !s.error);
                    self.source_lost(tr!("No se pudo capturar la fuente: {}", "Could not capture the source: {}", e));
                    // Back, but not to be captured yet: looked for again.
                    #[cfg(target_os = "macos")]
                    if let (Some(back), Some(said)) = (self.display_back.take(), self.source_lost_said.clone()) {
                        self.display_gone = Some(DisplayGone { next: Instant::now() + Duration::from_secs(5), said, ..back });
                    }
                    if shown.is_some() {
                        self.status = shown;
                    }
                }
                #[cfg(not(target_os = "linux"))]
                None if matches!(self.selected, Some(SourceId::Window(w)) if capture::window_open(w)) => self.source_lost(
                    if cfg!(target_os = "macos") {
                        tr!("macOS dejó de capturar esta ventana. Usa Captura de pantalla.", "macOS stopped capturing this window. Use Display Capture instead.")
                    } else {
                        tr!("Windows dejó de capturar esta ventana. Usa Captura de pantalla.", "Windows stopped capturing this window. Use Display Capture instead.")
                    }
                    .into(),
                ),
                // Its window was closed: a new one of the same name is looked for.
                #[cfg(not(target_os = "linux"))]
                None if matches!(self.selected, Some(SourceId::Window(_))) => self.restart_preview(ctx),
                None => self.source_lost(source_gone().into()),
            }
        }
        if self.window_gone.as_ref().is_some_and(|w| Instant::now() >= w.next) && self.preview.is_none() {
            self.restart_preview(ctx);
        }
        #[cfg(not(target_os = "linux"))]
        self.follow_display(ctx);
        self.camera_ended();
        self.audio_ended();
        let enc_is_hw = if !self.encoder_checked {
            self.active_session()
                .filter(|s| s.shared.encoder_ready.load(Ordering::Acquire))
                .and_then(|s| s.shared.encoder.lock().unwrap().as_ref().map(|enc| enc.is_hardware()))
        } else {
            None
        };
        if let Some(is_hw) = enc_is_hw {
            self.encoder_checked = true;
            if !is_hw && self.config.encoder_preference != EncoderPreference::Software {
                self.announce(failed(
                    tr!(
                        "Advertencia: se está usando el codificador CPU por software (el juego puede perder FPS).",
                        "Warning: falling back to CPU software encoder (may lower game FPS)."
                    )
                    .into(),
                ));
            }
        }
        if !self.hidden {
            self.cpu.update();
            let recording = matches!(self.rec, RecState::Active { recording: Some(_), .. });
            self.disk.update(recording.then_some(self.config.output_dir.as_path()));
        }
        if let Some(problem) = self.folder_error.as_ref().and_then(|error| error.try_recv().ok()) {
            self.set_status(problem, None, true);
        }
    }

    /// `with_screen`: a new picture of the screen goes on screen in this pass.
    fn update_camera_texture(&mut self, ctx: &egui::Context, with_screen: bool) {
        let Some(camera) = &self.camera else { return };
        // Not drawn while the preview is disabled; it catches up when enabled again.
        if !self.config.preview && !self.picking_region {
            return;
        }
        let seq = camera.shared.seq.load(Ordering::Relaxed);
        if self.camera_seq == Some(seq) {
            return;
        }
        let Some(frame) = camera.shared.latest.lock().unwrap().clone() else {
            // The camera stopped: its last picture goes.
            self.camera_seq = Some(seq);
            self.camera_texture = None;
            return;
        };
        // At the preview's rate, like the screen's picture, not the camera's 30 a second, however
        // often the window is drawn for other reasons (sound in the meters, the mouse).
        let now = Instant::now();
        let due = self.camera_texture.is_some().then_some(self.camera_due);
        let Some(due) = camera_picture_now(due, now, with_screen, preview_interval(self.config.preview_fps)) else { return };
        self.camera_due = due;
        // Told now, not at the next pass: `logic` ran before this, with the due time just passed.
        camera.shared.want_picture_at(Some(self.camera_due));
        self.camera_seq = Some(seq);
        let image = camera_image(&frame);
        match &mut self.camera_texture {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => self.camera_texture = Some(ctx.load_texture("camera", image, TextureOptions::LINEAR)),
        }
    }

    /// Whether a new picture of the screen went on screen.
    fn update_texture(&mut self, ctx: &egui::Context) -> bool {
        let Some(session) = self.active_session().or(self.preview.as_ref()) else { return false };
        let (seq, image) = {
            let guard = session.shared.preview.lock().unwrap();
            let Some(frame) = guard.as_ref() else { return false };
            if self.texture_seq == Some(frame.seq) && self.texture.is_some() {
                return false;
            }
            // Preview pictures are opaque, so as premultiplied they are the same pixels, without
            // egui's per-pixel look at the alpha.
            (frame.seq, egui::ColorImage::from_rgba_premultiplied(frame.size, &frame.rgba))
        };
        self.texture_seq = Some(seq);
        match &mut self.texture {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("preview", image, TextureOptions::LINEAR)),
        }
        true
    }

    fn open_settings(&mut self) {
        self.refresh_devices();
        self.settings = Some(SettingsDialog { draft: self.config.clone(), page: SettingsPage::General, capturing: None });
        self.sync_hotkeys();
    }

    fn apply_settings(&mut self, new: Config) {
        let old = self.config.clone();
        // Only Settings' fields come from its draft. Hotkeys and completed jobs can change
        // the live mute and recording state while the dialog is open.
        let c = &mut self.config;
        c.output_dir = typed_output_dir(new.output_dir, &c.output_dir);
        c.language = new.language;
        c.minimize_to_tray = new.minimize_to_tray;
        c.notifications = new.notifications;
        c.check_updates = new.check_updates;
        c.hide_from_capture = new.hide_from_capture;
        c.quality = new.quality;
        c.replay_seconds = new.replay_seconds.clamp(10, 900);
        c.replay_max_ram_mb = new.replay_max_ram_mb.clamp(64, 8192);
        c.replay_dir = new.replay_dir.filter(|p| p.is_absolute());
        c.replay_prefix = sanitize_replay_prefix(&new.replay_prefix);
        c.toast = new.toast.clamped();
        c.replay_toast_enabled = c.toast.enabled;
        c.replay_toast_blur = c.toast.blur;
        c.replay_toast_corner = c.toast.position.nearest_corner();
        c.replay_toast_duration_ms = c.toast.duration_ms;
        c.replay_quick_save_seconds = if new.replay_quick_save_seconds == 0 {
            0
        } else {
            new.replay_quick_save_seconds.clamp(5, c.replay_seconds)
        };
        c.replay_low_disk_guard_mb = new.replay_low_disk_guard_mb.min(50_000);
        c.start_with_windows = new.start_with_windows;
        c.auto_start_replay = new.auto_start_replay;
        c.theme = new.theme;
        c.glass_blur = new.glass_blur;
        c.background_image = new.background_image.filter(|p| p.is_absolute());
        c.background_dim = new.background_dim.clamp(0.0, 1.0);
        c.background_mode = new.background_mode;
        c.encoder_preference = new.encoder_preference;
        c.video_bitrate_kbps = if new.video_bitrate_kbps == 0 { 0 } else { new.video_bitrate_kbps.clamp(500, 100_000) };
        c.rate_control = new.rate_control;
        c.keyframe_interval_secs = new.keyframe_interval_secs.clamp(1, 10);
        c.encoder_preset = new.encoder_preset;
        c.audio_bitrate_kbps = if AUDIO_BITRATES_KBPS.contains(&new.audio_bitrate_kbps) { new.audio_bitrate_kbps } else { 192 };
        c.process_priority = new.process_priority;
        c.auto_disable_preview_in_tray = new.auto_disable_preview_in_tray;
        c.encoder_log = new.encoder_log;
        c.system_audio = new.system_audio;
        c.system_device = new.system_device;
        c.mic = new.mic;
        c.mic_device = new.mic_device;
        c.mic_denoise = new.mic_denoise;
        c.separate_audio_tracks = new.separate_audio_tracks;
        c.resolution = new.resolution;
        c.fps = new.fps;
        c.preview_fps = new.preview_fps;
        c.hotkeys = new.hotkeys;
        c.hotkeys.move_seconds_up();
        let c = &self.config;
        // Also when a chosen device was plugged in or out since its input started.
        let system_changed =
            (old.system_audio, &old.system_device) != (c.system_audio, &c.system_device) || on_other_device(&self.system, self.system_device());
        let mic_changed = (old.mic, &old.mic_device) != (c.mic, &c.mic_device) || on_other_device(&self.mic, connected(&c.mic_device, &self.mic_devices));
        if old.language != c.language {
            if let Some(warning) = apply_language(&self.ctx, c.language, crate::platform::sys::ui_fonts(), crate::platform::sys::cjk_font) {
                self.set_status(warning, None, true);
            }
            // Source names are translated ("Pantalla 1" / "Display 1").
            let saved = self.on_saved_source();
            self.refresh_source_list();
            // A window may not be listed now (on another virtual desktop); its name is no word of ours.
            if saved && let Some(source) = self.selected_source() {
                self.config.source_label = Some(source.label.clone());
            }
        }
        // OK also tries again a device that failed, when no session reads it.
        let active = self.is_session_active();
        if restart_on_ok(system_changed, input_failed(&self.system), active) {
            self.restart_input(InputKind::System);
        }
        if restart_on_ok(mic_changed, input_failed(&self.mic), active) {
            self.restart_input(InputKind::Microphone);
        }
        if let Some(mic) = &self.mic {
            mic.shared.set_denoise(self.config.mic_denoise);
        }
        self.apply_capture_visibility();
        if old.start_with_windows != self.config.start_with_windows
            && let Err(e) = crate::platform::sys::set_start_with_windows(self.config.start_with_windows)
        {
            self.set_status(tr!("No se pudo actualizar el inicio automático: {}", "Could not update Start with Windows: {}", e), None, true);
        }
        if old.process_priority != self.config.process_priority {
            let _ = crate::platform::sys::set_process_priority(self.config.process_priority);
        }
        if old.theme != self.config.theme {
            apply_theme_preset(&self.ctx, self.config.theme);
        }
        if old.theme != self.config.theme || old.background_image != self.config.background_image {
            self.bg.sync(&self.ctx, self.config.background_image.as_deref(), self.config.theme);
            if old.background_image != self.config.background_image
                && let Some(e) = self.bg.error().map(str::to_owned)
            {
                self.set_status(tr!("No se pudo cargar la imagen de fondo: {}", "Could not load background image: {}", e), None, true);
            }
        }
        // A recording keeps its preview rate until it stops.
        if old.preview_fps != self.config.preview_fps {
            let ctx = self.ctx.clone();
            self.restart_preview(&ctx);
        }
        if let Err(e) = self.config.save() {
            let text = tr!("No se pudieron guardar los ajustes: {}", "Could not save the settings: {}", e);
            self.settings_error = Some(text.clone());
            self.set_status(text, None, true);
        }
    }

    /// Saves the settings once a second when they changed (a volume, a mute, the region…):
    /// signing out or shutting down Windows ends Obs Lite without its exit, which saved them.
    fn save_changed_settings(&mut self) {
        if self.settings_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.settings_checked = Instant::now();
        let Ok(now) = serde_json::to_string(&self.config) else { return };
        if now != self.saved_settings && self.config.save().is_ok() {
            self.saved_settings = serde_json::to_string(&self.config).unwrap_or(now);
            // The error is no longer true; another message shown since stays.
            if let Some(text) = self.settings_error.take()
                && self.status.as_ref().is_some_and(|status| status.text == text)
            {
                self.status = None;
            }
        }
    }

    /// Registers the configured hotkeys, reporting the ones another application already uses.
    fn bind_hotkeys(&mut self) {
        self.hotkeys_bound = true;
        let Some(hotkeys) = &mut self.hotkeys else { return };
        let (bindings, actions) = hotkey_bindings(&self.config.hotkeys);
        // Before they are registered: a press of a new one must not be read as the old list's.
        *self.bound_actions.lock().unwrap() = actions.clone();
        let failed = hotkeys.bind(&bindings);
        self.talk_bindings = registered_talks(&bindings, &actions, &failed);
        self.set_push_to_talk(!self.talk_bindings.is_empty());
        if !failed.is_empty() {
            let list = failed.join(", ");
            self.set_status(tr!("Atajos no disponibles (¿los usa otra aplicación?): {}", "Hotkeys unavailable (used by another application?): {}", list), None, true);
        }
    }

    fn unbind_hotkeys(&mut self) {
        self.hotkeys_bound = false;
        if let Some(hotkeys) = &mut self.hotkeys {
            hotkeys.unbind();
        }
        self.set_push_to_talk(false);
    }

    /// Turns push-to-talk on or off; either way it starts with its hotkey up, as a release
    /// after the hotkeys changed is never told.
    fn set_push_to_talk(&mut self, on: bool) {
        self.push_to_talk = on;
        self.talk_keyless = false;
        self.talking = [false; 2];
        self.apply_mic_gain();
    }

    /// While Settings is open the global hotkeys are let go: registered combinations never reach
    /// the window, so they could not be typed again. But not while a recording or the replay
    /// buffer runs, which locks every setting: Stop and Pause must still work from a game.
    fn sync_hotkeys(&mut self) {
        let wanted = hotkeys_wanted(self.settings.is_some(), self.is_session_active());
        if wanted != self.hotkeys_bound {
            if wanted {
                self.bind_hotkeys();
            } else {
                self.unbind_hotkeys();
            }
        }
    }

    fn apply_capture_visibility(&self) {
        if let Some(window) = self.native_window {
            crate::platform::sys::exclude_from_capture(window, self.config.hide_from_capture);
        }
    }

    fn toggle_capture_visibility(&mut self) {
        self.config.hide_from_capture = !self.config.hide_from_capture;
        if let Some(s) = &mut self.settings {
            s.draft.hide_from_capture = self.config.hide_from_capture;
        }
        self.apply_capture_visibility();
        self.save_changed_settings();
    }

    // ------------------------------------------------------------------ main window

    fn menu_bar(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button(tr!("Archivo", "File"), |ui| {
                if ui.button(tr!("Hacer captura de pantalla", "Take Screenshot")).clicked() {
                    self.take_screenshot(ui.ctx());
                    ui.close();
                }
                if ui.button(tr!("Mostrar grabaciones", "Show Recordings")).clicked() {
                    self.show_recordings(ui.ctx());
                    ui.close();
                }
                if ui.button(tr!("Ajustes", "Settings")).clicked() {
                    self.open_settings();
                    ui.close();
                }
                // Its dialog holds the window up: no hotkey would stop a recording meanwhile.
                let idle = matches!(self.rec, RecState::Idle);
                if ui.add_enabled(idle, Button::new(tr!("Exportar ajustes…", "Export Settings…"))).clicked() {
                    ui.close();
                    self.export_settings(frame);
                }
                ui.separator();
                if ui.button(tr!("Salir", "Exit")).clicked() {
                    self.quitting = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button(tr!("Ayuda", "Help"), |ui| {
                let hint = tr!(
                    "Abre un informe nuevo en GitHub con la versión y el sistema ya escritos.",
                    "Opens a new report on GitHub with the version and system already filled in."
                );
                if ui.button(tr!("Reportar un error", "Report a bug")).on_hover_text(hint).clicked() {
                    open_url(&crate::report::bug_report_url());
                    ui.close();
                }
                ui.separator();
                ui.label(RichText::new(concat!("Obs Lite ", env!("CARGO_PKG_VERSION"))).small().color(TEXT_MUTED));
            });
            let pal = theme::palette(self.config.theme);
            ui.add_space(6.0);
            let workspace_name = if self.workspace == WorkspaceTab::Clips {
                tr!("Clips", "Clips")
            } else {
                tr!("Estudio", "Studio")
            };
            egui::Frame::new()
                .fill(PILL_BTN)
                .stroke(Stroke::new(1.0, CARD_BORDER))
                .corner_radius(10)
                .inner_margin(Margin::symmetric(9, 2))
                .show(ui, |ui| {
                    ui.label(RichText::new(workspace_name).small().strong().color(pal.text_main));
                });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(rec_elapsed) = self.timer() {
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(0xC4, 0x2B, 0x45, 72))
                        .stroke(Stroke::new(1.0, RED))
                        .corner_radius(10)
                        .inner_margin(Margin::symmetric(9, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                let (dot, _) = ui.allocate_exact_size(vec2(7.0, 7.0), Sense::hover());
                                ui.painter().circle_filled(dot.center(), 3.2, RED);
                                ui.label(RichText::new(format!("REC {}", clock(rec_elapsed))).small().strong().color(Color32::WHITE));
                            });
                        });
                } else if self.is_replaying() {
                    egui::Frame::new()
                        .fill(pal.accent_soft)
                        .stroke(Stroke::new(1.0, pal.accent))
                        .corner_radius(10)
                        .inner_margin(Margin::symmetric(9, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                let (dot, _) = ui.allocate_exact_size(vec2(7.0, 7.0), Sense::hover());
                                ui.painter().circle_filled(dot.center(), 3.2, GREEN);
                                ui.label(RichText::new("Replay Buffer").small().strong().color(pal.text_main));
                            });
                        });
                }
                if cfg!(windows) {
                    let hidden = self.config.hide_from_capture;
                    let (fill, stroke, fg, label) = if hidden {
                        (
                            PILL_BTN,
                            Stroke::new(1.0, CARD_BORDER),
                            pal.text_sub,
                            tr!("Oculto en captura", "Hidden in Capture"),
                        )
                    } else {
                        (
                            pal.accent_soft,
                            Stroke::new(1.0, pal.accent),
                            Color32::WHITE,
                            tr!("Visible en captura", "Visible in Capture"),
                        )
                    };
                    let tip = tr!(
                        "Evita que la propia ventana de Obs Lite aparezca en la grabación o en la vista previa (Windows 10 2004+ / Windows 11).",
                        "Excludes the Obs Lite window from screen captures and previews (requires Windows 10 2004+ / Windows 11)."
                    );
                    let resp = capture_visibility_pill(ui, hidden, label, fill, stroke, fg).on_hover_text(tip);
                    if resp.clicked() {
                        self.toggle_capture_visibility();
                    }
                }
            });
        });
    }

    fn left_rail(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, clips_badge: usize, frosted: bool, pal: ThemePalette) {
        let panel_rect = ui.available_rect_before_wrap();
        let pill_rect = Rect::from_min_max(
            pos2(panel_rect.left() + 8.0, panel_rect.top() + 8.0),
            pos2(panel_rect.right() - 6.0, panel_rect.bottom() - 8.0),
        );
        let screen = ctx.content_rect();
        let blur = if frosted {
            self.bg.panel_blur_sample(screen, pill_rect, self.config.background_mode, self.config.glass_blur)
        } else {
            None
        };
        let fill = if frosted { pal.rail_tint } else { pal.rail_solid };
        theme::paint_glass_panel(ui.painter(), pill_rect, CornerRadius::same(RAIL_RADIUS), fill, SPECULAR_RIM, blur, true);

        let studio_tip = tr!(
            "Vista previa, Sources, Audio Mixer y controles de grabación.",
            "Main recording studio: Capture Preview, Sources, Audio Mixer, and Controls."
        );
        let clips_tip = tr!(
            "Galería de clips del Replay Buffer con favoritos y editor de recorte sin pérdida.",
            "Replay Buffer Clips gallery with Favorites and lossless MP4 trimmer."
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(pill_rect.shrink2(vec2(3.0, 8.0))), |ui| {
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                if rail_icon_button(ui, RailIcon::Studio, self.workspace == WorkspaceTab::Studio, 0, pal)
                    .on_hover_text(format!("{}\n{studio_tip}", tr!("Estudio", "Studio")))
                    .clicked()
                {
                    self.workspace = WorkspaceTab::Studio;
                    self.clips.release_textures();
                }
                if rail_icon_button(ui, RailIcon::Clips, self.workspace == WorkspaceTab::Clips, clips_badge, pal)
                    .on_hover_text(format!("Clips\n{clips_tip}"))
                    .clicked()
                {
                    self.workspace = WorkspaceTab::Clips;
                    self.clips.mark_dirty();
                }

                let (div, _) = ui.allocate_exact_size(vec2(24.0, 6.0), Sense::hover());
                ui.painter().line_segment([pos2(div.left(), div.center().y), pos2(div.right(), div.center().y)], Stroke::new(1.0, CARD_BORDER));

                if rail_icon_button(ui, RailIcon::Screenshot, false, 0, pal)
                    .on_hover_text(tr!("Hacer captura de pantalla", "Take Screenshot"))
                    .clicked()
                {
                    self.take_screenshot(ctx);
                }
                if rail_icon_button(ui, RailIcon::Folder, false, 0, pal)
                    .on_hover_text(tr!("Mostrar grabaciones", "Show Recordings"))
                    .clicked()
                {
                    self.show_recordings(ctx);
                }
            });

            ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                if rail_icon_button(ui, RailIcon::Settings, self.settings.is_some(), 0, pal)
                    .on_hover_text(tr!("Ajustes", "Settings"))
                    .clicked()
                {
                    self.open_settings();
                }
            });
        });
    }

    /// Whether Stretch to 16:9 applies to a frame of `size` from `session`: the checkbox is
    /// on, no region is set or being picked, and, while recording, the frame is the size the
    /// recording was set up for. The preview and the screenshot use the same check, as the
    /// recording does, except on Linux with a GPU, where a resized window stays stretched.
    /// Never on macOS, whose recordings do not stretch yet.
    fn stretch_applies(&self, session: Option<&Session>, size: Option<(u32, u32)>) -> bool {
        !cfg!(target_os = "macos")
            && self.config.stretch_16_9
            && self.config.region.is_none()
            && !self.picking_region
            && session.and_then(Session::recorded_area).is_none_or(|area| {
                size.is_some_and(|s| (s.0 & !1, s.1 & !1) == area)
            })
    }

    fn preview_area(&mut self, ui: &mut egui::Ui) {
        let (card_rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let pal = theme::palette(self.config.theme);
        let frosted = !self.hidden && self.bg.has_texture();
        let screen = ui.ctx().content_rect();
        let blur = if frosted {
            self.bg.panel_blur_sample(screen, card_rect, self.config.background_mode, self.config.glass_blur)
        } else {
            None
        };
        let fill = if frosted { pal.card_tint } else { pal.card_solid };
        theme::paint_glass_panel(ui.painter(), card_rect, CornerRadius::same(CARD_RADIUS), fill, SPECULAR_RIM, blur, true);

        let rect = card_rect.shrink(8.0);
        let (source, stretch) = {
            let session = self.active_session().or(self.preview.as_ref());
            let source = session.and_then(Session::source_size);
            // Stretch to 16:9 shows the source filling the frame, as the recording will; a
            // region is pixel-exact and keeps the source shape, and one being picked is drawn
            // on the source as it is, so the picked region is in source pixels. While
            // recording, the stretch applies only while the frame is the size the recording
            // was set up for, as the recording does: a window resized during the recording
            // is shown as without Stretch (on Linux with a GPU the recording keeps stretching).
            let stretch = self.stretch_applies(session, source);
            (source, stretch)
        };
        let preview_source = if stretch {
            source.map(|s| crate::config::canvas_size(true, s))
        } else {
            source
        };
        let mut screenshot = false;
        response.context_menu(|ui| {
            if ui.button(tr!("Hacer captura de pantalla", "Take Screenshot")).clicked() {
                screenshot = true;
                ui.close();
            }
            if ui.checkbox(&mut self.config.preview, tr!("Habilitar vista previa", "Enable Preview")).clicked() {
                ui.close();
            }
        });
        if screenshot {
            self.take_screenshot(ui.ctx());
        }
        let painter = ui.painter_at(card_rect);
        let picture = self.texture.as_ref().map(|t| t.resolution());
        let (canvas, _) = preview_canvas(rect, ui.ctx().pixels_per_point(), preview_source, picture);
        // The capture thread makes the preview from the raw frame, so ask for the width the
        // source is drawn at, not the stretched width: for a narrow source the stretched
        // width asks it to read back and downscale up to three times more pixels than are
        // drawn. (Without Stretch the two widths are the same.)
        let (_, source_pixels) = preview_canvas(rect, ui.ctx().pixels_per_point(), source, picture);
        if let Some(session) = self.active_session().or(self.preview.as_ref()) {
            session.shared.preview_width.store(source_pixels.min(MAX_TEXTURE_SIDE), Ordering::Relaxed);
        }
        painter.rect_filled(canvas, CornerRadius::same(8), Color32::BLACK);
        if !self.config.preview && !self.picking_region && self.selected.is_some() {
            let msg = tr!("Vista previa desactivada · clic derecho para activarla", "Preview disabled · right-click to enable it");
            painter.text(canvas.center(), Align2::CENTER_CENTER, msg, FontId::proportional(15.0), TEXT_MUTED);
            return;
        }
        match &self.texture {
            Some(texture) => {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(texture.id(), canvas, uv, Color32::WHITE);
            }
            // Nothing to show yet: the first thing to do is right there.
            None if self.selected.is_none() => {
                let text = RichText::new(format!("+  {}", tr!("Añadir fuente", "Add Source"))).size(15.0).color(Color32::WHITE);
                let button = Button::new(text).fill(pal.accent).corner_radius(12).min_size(vec2(176.0, 40.0));
                let place = Rect::from_center_size(canvas.center(), vec2(canvas.width().min(400.0), 40.0));
                let mut area = ui.new_child(egui::UiBuilder::new().max_rect(place).layout(Layout::top_down(Align::Center)));
                let (add, menu) = egui::containers::menu::MenuButton::from_button(button).ui(&mut area, |ui| self.add_source_menu(ui));
                if add.clicked() {
                    self.refresh_add_menu();
                }
                if let Some(choice) = menu.and_then(|m| m.inner) {
                    self.add_source(ui.ctx(), choice);
                }
                return;
            }
            None => {}
        }
        let Some(source) = source.filter(|_| self.texture.is_some()) else { return };
        let area = self.config.region.and_then(|r| r.fit(source));
        // The frame the recording is on: the region, or the whole source stretched to 16:9.
        let frame = preview_source.unwrap_or(source);
        let camera = self.overlay().zip(self.camera_texture.as_ref().map(|t| (t.id(), t.resolution())));
        if let Some((place, (texture, size))) = camera
            && !self.picking_region
        {
            // The overlay sits in the recorded area, at the recording's size: the region, or
            // the whole frame. Placed on the source, the stretch would squash it and move it,
            // while the recording places it on the frame.
            let area = area.unwrap_or(Region { x: 0, y: 0, width: frame.0, height: frame.1 });
            let at = camera::overlay_rect((area.width, area.height), (size[0] as u32, size[1] as u32), place);
            let rect = region_rect(Region { x: area.x + at.0, y: area.y + at.1, width: at.2, height: at.3 }, canvas, frame);
            painter.image(texture, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            self.move_camera(ui, &painter, rect, at, (area.width, area.height), frame.0 as f32 / canvas.width());
        }
        if self.picking_region {
            self.pick_region(ui, &response, &painter, canvas, source);
        } else if let Some(region) = self.config.region.and_then(|r| r.fit(source)) {
            outline_region(&painter, canvas, region_rect(region, canvas, source));
        }
    }

    /// Drag the webcam on the preview to move it, or its corner to resize it. `at` is where it is
    /// on the recorded `area` (pixels), drawn at `rect`; `scale` is pixels per point.
    fn move_camera(&mut self, ui: &egui::Ui, painter: &egui::Painter, rect: Rect, at: PixelRect, area: (u32, u32), scale: f32) {
        let id = ui.scope_id().with("camera overlay");
        let body = ui.interact(rect, id, Sense::drag());
        let handle = Rect::from_center_size(rect.max, vec2(12.0, 12.0));
        let corner = ui.interact(handle, id.with("corner"), Sense::drag());
        let resizing = corner.hovered() || corner.dragged();
        if body.drag_started() || corner.drag_started() {
            self.camera_drag = Some(CameraDrag { from: at, resize: corner.drag_started(), moved: egui::Vec2::ZERO });
        }
        let mut moved_to = None;
        if let Some(drag) = &mut self.camera_drag {
            drag.moved += body.drag_delta() + corner.drag_delta();
            let place = drag.place(area, drag.moved * scale);
            if let Some(camera) = &mut self.config.camera {
                camera.place = place;
                moved_to = Some(place);
            }
            if body.drag_stopped() || corner.drag_stopped() || !(body.dragged() || corner.dragged()) {
                self.camera_drag = None;
            }
        }
        // While recording or with the replay buffer on, the webcam moves there too.
        if let Some(place) = moved_to
            && let Some(session) = self.active_session()
            && let Some(encoder) = session.shared.encoder.lock().unwrap().as_ref()
        {
            encoder.set_overlay_place(place);
        }
        if resizing || self.camera_drag.as_ref().is_some_and(|d| d.resize) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
        } else if body.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if body.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if body.hovered() || resizing || self.camera_drag.is_some() {
            painter.rect_stroke(rect, 0.0, Stroke::new(1.5, PRIMARY_LIGHT), egui::StrokeKind::Inside);
            painter.rect_filled(handle.shrink(2.0), 1.0, PRIMARY_LIGHT);
        }
        body.on_hover_text(tr!("Arrastra para mover la cámara; arrastra su esquina para cambiar el tamaño", "Drag to move the camera; drag its corner to resize it"));
    }

    /// Drag on the preview to choose the region to record; Escape cancels.
    fn pick_region(&mut self, ui: &egui::Ui, response: &egui::Response, painter: &egui::Painter, canvas: Rect, source: (u32, u32)) {
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            (self.picking_region, self.region_drag) = (false, None);
            return;
        }
        let pointer = response.interact_pointer_pos();
        // From where the button went down: a drag is told only once the pointer has moved a little.
        if response.drag_started()
            && let Some(p) = ui.input(|i| i.pointer.press_origin()).or(pointer)
        {
            self.region_drag = Some((p, p));
        }
        if let (Some(drag), Some(p)) = (&mut self.region_drag, pointer) {
            drag.1 = p;
        }
        match self.region_drag {
            Some((start, end)) => {
                let selection = Rect::from_two_pos(start, end).intersect(canvas);
                outline_region(painter, canvas, selection);
                if response.drag_stopped() {
                    self.config.region = picked_region(self.config.region, selection, canvas, source);
                    // The source it was drawn on, which may be there instead of the saved one.
                    if self.config.region.is_some()
                        && let Some(label) = self.selected_source().map(|s| s.label.clone())
                    {
                        (self.config.source_label, self.config.absent_region) = (Some(label), None);
                    }
                    (self.picking_region, self.region_drag) = (false, None);
                }
            }
            None => {
                painter.rect_filled(canvas, 0.0, Color32::from_black_alpha(90));
                let hint = tr!("Arrastra para elegir la región que se grabará · Esc para cancelar", "Drag to choose the region to record · Esc to cancel");
                painter.text(canvas.center(), Align2::CENTER_CENTER, hint, FontId::proportional(15.0), Color32::WHITE);
            }
        }
    }

    fn docks(&mut self, ui: &mut egui::Ui) {
        let gap = 8.0;
        let width = ui.available_width() - gap * 2.0;
        let height = ui.available_height();
        let pal = theme::palette(self.config.theme);
        let translucent = !self.hidden && self.bg.has_texture();
        let screen = ui.ctx().content_rect();
        let origin = ui.next_widget_position();
        let widths = [width * 0.285, width * 0.425, width * 0.290];
        let mut x = origin.x;
        let mut blurs = [None; 3];
        for (slot, &w) in blurs.iter_mut().zip(&widths) {
            if translucent {
                let r = Rect::from_min_size(pos2(x, origin.y), vec2(w, height));
                *slot = self.bg.panel_blur_sample(screen, r, self.config.background_mode, self.config.glass_blur);
            }
            x += w + gap;
        }
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            dock(ui, tr!("Fuentes", "Sources"), vec2(widths[0], height), translucent, blurs[0], pal, |ui| self.sources_dock(ui));
            dock(ui, tr!("Mezclador de audio", "Audio Mixer"), vec2(widths[1], height), translucent, blurs[1], pal, |ui| self.mixer_dock(ui));
            dock(ui, tr!("Controles", "Controls"), vec2(widths[2], height), translucent, blurs[2], pal, |ui| self.controls_dock(ui));
        });
    }

    /// The + menu of the Sources dock, also opened from the empty preview: what was chosen in it.
    fn add_source_menu(&self, ui: &mut egui::Ui) -> Option<AddChoice> {
        let mut chosen = None;
        // Without the Screen Recording permission nothing can be listed: say why,
        // rather than show empty menus.
        #[cfg(target_os = "macos")]
        if let (_, Some(e)) = capture::listing() {
            ui.set_max_width(320.0);
            ui.label(RichText::new(e).color(TEXT_MUTED));
            ui.separator();
        }
        // On Linux only an X11 desktop lists its screens; the portal's dialog is the other way.
        let monitors: Vec<&Source> = self.sources.iter().filter(|s| matches!(s.id, SourceId::Monitor(_))).collect();
        if cfg!(not(target_os = "linux")) || !monitors.is_empty() {
            ui.menu_button(tr!("Captura de pantalla", "Display Capture"), |ui| {
                for s in monitors {
                    if ui.button(&s.label).clicked() {
                        chosen = Some(AddChoice::Source(s.id));
                    }
                }
            });
        }
        // The portal's dialog lets the user pick the screen or window.
        #[cfg(target_os = "linux")]
        if ui.button(tr!("Captura de pantalla o ventana…", "Screen or Window Capture…")).clicked() {
            capture::forget_choice();
            chosen = Some(AddChoice::Source(SourceId::Portal));
        }
        #[cfg(not(target_os = "linux"))]
        ui.menu_button(tr!("Captura de ventana", "Window Capture"), |ui| {
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                for s in self.sources.iter().filter(|s| matches!(s.id, SourceId::Window(_))) {
                    if ui.add(egui::Button::new(&s.label).truncate()).on_hover_text(&s.label).clicked() {
                        chosen = Some(AddChoice::Source(s.id));
                    }
                }
            });
        });
        #[cfg(not(target_os = "linux"))]
        ui.menu_button(tr!("Captura de audio de aplicación", "Application Audio Capture"), |ui| {
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                for app in &self.audio_apps {
                    let text = format!("{}  ·  {}", app.exe, app.title);
                    if ui.add(egui::Button::new(&text).truncate()).on_hover_text(&text).clicked() {
                        chosen = Some(AddChoice::AppAudio(app.exe.clone()));
                    }
                }
            });
        });
        ui.menu_button(tr!("Dispositivo de captura de vídeo", "Video Capture Device"), |ui| {
            if self.cameras.is_empty() {
                ui.label(RichText::new(tr!("No se ha encontrado ninguna cámara", "No camera found")).color(TEXT_MUTED));
            }
            for device in &self.cameras {
                if ui.button(&device.name).clicked() {
                    chosen = Some(AddChoice::Camera(device.clone()));
                }
            }
        });
        chosen
    }

    /// Windows come and go; the + menu lists them again each time it opens.
    fn refresh_add_menu(&mut self) {
        self.refresh_source_list();
        self.cameras = camera::list_devices();
        self.audio_apps = capture::list_audio_apps();
    }

    fn add_source(&mut self, ctx: &egui::Context, choice: AddChoice) {
        match choice {
            AddChoice::Source(id) => self.select_source(ctx, id),
            AddChoice::AppAudio(exe) => {
                self.config.app_audio = Some(exe);
                self.restart_app_audio();
            }
            AddChoice::Camera(device) => {
                // Another camera goes where the last one was.
                let place = self.config.camera.as_ref().map_or_else(Place::default, |c| c.place);
                self.config.camera = Some(CameraConfig { device: device.id, name: device.name, place });
                self.restart_camera(ctx);
            }
        }
    }

    fn sources_dock(&mut self, ui: &mut egui::Ui) {
        let pal = theme::palette(self.config.theme);
        let recording = matches!(self.rec, RecState::Active { .. });
        let ctx = ui.ctx().clone();
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_enabled_ui(!recording, |ui| {
                let button = Button::new(format!("+  {}", tr!("Añadir fuente", "Add Source"))).min_size(vec2(0.0, 24.0));
                let add = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| self.add_source_menu(ui));
                if add.0.clicked() {
                    self.refresh_add_menu();
                }
                if let Some(Some(choice)) = add.1.map(|r| r.inner) {
                    self.add_source(&ctx, choice);
                    ui.close();
                }
            });
            ui.add_space(2.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                let Some(source) = self.selected_source() else {
                    ui.label(RichText::new(tr!("No hay ninguna fuente. Pulsa + para añadir una.", "No sources. Press + to add one.")).color(pal.text_sub));
                    return;
                };
                let (kind, icon) = match source.id {
                    SourceId::Monitor(_) => (tr!("Captura de pantalla", "Display Capture"), Icon::Display),
                    SourceId::Window(_) => (tr!("Captura de ventana", "Window Capture"), Icon::Window),
                    #[cfg(target_os = "linux")]
                    SourceId::Portal => (tr!("Captura de pantalla o ventana", "Screen or Window Capture"), Icon::Display),
                };
                // Before the label, which is often too long to show in full.
                let region = self.config.region.map_or(String::new(), |r| format!(" ({} {}×{})", tr!("región", "region"), r.width, r.height));
                let source_text = format!("{kind}{region}  ·  {}", source.label);
                // Each source's options on a click; none while recording, which locks them.
                let row = list_row(ui, icon, &source_text, !recording, pal);
                if !recording {
                    row_menu(&row, |ui| {
                        if ui.checkbox(&mut self.config.cursor, tr!("Capturar el cursor", "Capture Cursor")).changed() {
                            self.restart_preview(&ctx);
                        }
                        // One checkbox: stretch a narrower source to the 16:9 frame, as in
                        // OBS's Transform > Stretch to screen. A single global value, it stays
                        // on when the source changes. The stretch is only applied when drawing,
                        // so a repaint is enough, no restart of the preview. Not on macOS
                        // yet, whose recordings do not stretch.
                        #[cfg(not(target_os = "macos"))]
                        if ui.checkbox(&mut self.config.stretch_16_9, tr!("Estirar a 16:9", "Stretch to 16:9")).changed() {
                            ctx.request_repaint();
                        }
                        ui.separator();
                        if ui.button(tr!("Seleccionar región…", "Select Region…")).clicked() {
                            self.picking_region = true;
                            ui.close();
                        }
                        let whole = Button::new(tr!("Grabar toda la fuente", "Record Whole Source"));
                        if ui.add_enabled(self.config.region.is_some(), whole).clicked() {
                            self.config.region = None;
                            ui.close();
                        }
                    });
                }
                if let Some(exe) = self.config.app_audio.clone() {
                    ui.add_space(2.0);
                    let state = if self.app_audio.is_some() { "" } else { tr!(" (no se está ejecutando)", " (not running)") };
                    let text = format!("{}  ·  {exe}{state}", tr!("Captura de audio de aplicación", "Application Audio Capture"));
                    let row = list_row(ui, Icon::Speaker, &text, !recording, pal);
                    if !recording {
                        row_menu(&row, |ui| {
                            if ui.button(tr!("Quitar audio de aplicación", "Remove Application Audio")).clicked() {
                                self.config.app_audio = None;
                                self.restart_app_audio();
                                ui.close();
                            }
                        });
                    }
                }
                if let Some(name) = self.config.camera.as_ref().map(|c| c.name.clone()) {
                    ui.add_space(2.0);
                    let error = self.camera.as_ref().and_then(|c| c.shared.error.lock().unwrap().clone());
                    let text = format!("{}  ·  {name}", tr!("Dispositivo de captura de vídeo", "Video Capture Device"));
                    let mut row = list_row(ui, Icon::Camera, &text, !recording, pal);
                    if let Some(e) = error {
                        row = row.on_hover_text(tr!("Error de la cámara: {}", "Camera error: {}", e));
                    }
                    if !recording {
                        row_menu(&row, |ui| {
                            if ui.button(tr!("Quitar cámara", "Remove Camera")).clicked() {
                                self.config.camera = None;
                                self.restart_camera(&ctx);
                                ui.close();
                            }
                        });
                    }
                }
            });
        });
    }

    fn mixer_dock(&mut self, ui: &mut egui::Ui) {
        // Three channels do not always fit the dock's height.
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.mixer_channels(ui));
    }

    fn mixer_channels(&mut self, ui: &mut egui::Ui) {
        let pal = theme::palette(self.config.theme);
        let app_label = self.config.app_audio.clone().unwrap_or_default();
        let dt = self.meter_last.elapsed().as_secs_f32().clamp(0.0, 0.1);
        self.meter_last = Instant::now();
        let mut any = false;
        for i in 0..3 {
            // Waiting for the push-to-talk hotkey: shown and mixed as muted, but the mute button
            // keeps saying what it was set to.
            let waiting = i == 1 && self.mic_waiting_to_talk();
            let c = &mut self.config;
            let (label, volume, muted, input) = match i {
                0 => (tr!("Audio del escritorio", "Desktop Audio").to_owned(), &mut c.system_volume, &mut c.system_muted, &self.system),
                1 => ("Mic/Aux".to_owned(), &mut c.mic_volume, &mut c.mic_muted, &self.mic),
                _ => (app_label.clone(), &mut c.app_volume, &mut c.app_muted, &self.app_audio),
            };
            // Disabled devices are not shown, as in OBS.
            let Some(input) = input else {
                self.meters[i] = 0.0;
                self.meter_db[i] = [-60.0; 2];
                self.meter_peak_db[i] = [-60.0; 2];
                self.meter_peak_hold[i] = [0.0; 2];
                continue;
            };
            any = true;
            let gain = channel_gain(*volume, *muted || waiting);
            // Unseen, they stay at silence (and so do not keep the window drawing).
            let (pl, pr) = if self.meters_shown { input.shared.stereo_peaks() } else { (0.0, 0.0) };
            let stereo_peaks = [pl * gain, pr * gain];
            // OBS-style smooth exponential ballistics (magnitude integration) + peak hold per channel.
            const ATTACK_TAU: f32 = 0.045;
            const RELEASE_TAU: f32 = 0.25;
            const PEAK_FALLOFF_DB_PER_SEC: f32 = 23.53;
            let mut active_db = -60.0f32;
            for (ch, &peak) in stereo_peaks.iter().enumerate() {
                let target_db = (20.0 * peak.max(1e-6).log10()).clamp(-60.0, 0.0);
                let tau = if target_db >= self.meter_db[i][ch] { ATTACK_TAU } else { RELEASE_TAU };
                let alpha = 1.0 - (-dt / tau).exp();
                self.meter_db[i][ch] = (self.meter_db[i][ch] + (target_db - self.meter_db[i][ch]) * alpha).clamp(-60.0, 0.0);
                if self.meter_db[i][ch] < -59.9 && target_db <= -60.0 {
                    self.meter_db[i][ch] = -60.0;
                }
                if target_db >= self.meter_peak_db[i][ch] {
                    self.meter_peak_db[i][ch] = target_db;
                    self.meter_peak_hold[i][ch] = 1.5;
                } else if self.meter_peak_hold[i][ch] > 0.0 {
                    self.meter_peak_hold[i][ch] = (self.meter_peak_hold[i][ch] - dt).max(0.0);
                } else {
                    self.meter_peak_db[i][ch] =
                        (self.meter_peak_db[i][ch] - PEAK_FALLOFF_DB_PER_SEC * dt).max(self.meter_db[i][ch]).max(-60.0);
                }
                active_db = active_db.max(self.meter_db[i][ch]).max(self.meter_peak_db[i][ch]);
            }
            self.meters[i] = if active_db <= -60.0 { 0.0 } else { 10.0f32.powf(active_db / 20.0) };

            let vol_gain = channel_gain(*volume, false);
            let vol_db_text = if vol_gain <= 1e-6 {
                "-inf dB".to_owned()
            } else {
                let db = 20.0 * vol_gain.log10();
                // A drag that ends a hair off 100 % is still 0.0 dB, not -0.0.
                if db.abs() < 0.05 { "0.0 dB".to_owned() } else if db > 0.0 { format!("+{db:.1} dB") } else { format!("{db:.1} dB") }
            };

            egui::Frame::new()
                .fill(pal.well_fill)
                .stroke(Stroke::new(1.0, WELL_BORDER))
                .corner_radius(10)
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&label).strong().color(pal.text_main));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(vol_db_text).small().color(pal.text_sub));
                            if let Some(e) = input.shared.error() {
                                ui.label(RichText::new("Error").small().color(RED)).on_hover_text(e);
                            }
                        });
                    });
                    meter(ui, self.meter_db[i], self.meter_peak_db[i], *muted || waiting);
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 38.0).max(60.0);
                        let changed = volume_slider(ui, volume, *muted, width);
                        let tip = if *muted { tr!("Quitar silencio", "Unmute") } else { tr!("Silenciar", "Mute") };
                        let toggled = mute_button(ui, *muted).on_hover_text(tip).clicked();
                        if toggled {
                            *muted = !*muted;
                        }
                        if changed || toggled {
                            input.shared.set_gain(channel_gain(*volume, *muted || waiting));
                        }
                    });
                });
            ui.add_space(6.0);
        }
        let limiting = matches!(&self.rec, RecState::Active { mixer: Some(mixer), .. } if mixer.limiting());
        if limiting {
            ui.label(RichText::new(tr!("Mezcla al límite: baja algún volumen", "Mix at its limit: lower a volume")).small().color(RED)).on_hover_text(tr!(
                "Los canales juntos superan el máximo. Para que no se distorsione, la grabación baja el volumen en esos momentos.",
                "The channels add up to more than the maximum. To keep it from distorting, the recording lowers the volume at those moments."
            ));
        }
        if !any {
            ui.label(RichText::new(tr!("No hay dispositivos de audio activos.\nActívalos en Ajustes › Audio.", "No active audio devices.\nEnable them in Settings › Audio.")).color(TEXT_MUTED));
        }
    }

    fn controls_dock(&mut self, ui: &mut egui::Ui) {
        let pal = theme::palette(self.config.theme);
        let ctx = ui.ctx().clone();
        let full = ui.available_width();
        let height = 30.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            match &self.rec {
                // The main action, marked with the record dot; red while it records.
                RecState::Idle | RecState::Active { recording: None, .. } => {
                    let start = icon_text_button(ui, Icon::Record, RED, RichText::new(tr!("Iniciar Grabación", "Start Recording")), None, vec2(full, height));
                    if start.on_hover_text(hotkey_hint(&self.config.hotkeys.record, &self.config.hotkeys.second.record)).clicked() {
                        self.handle(&ctx, Action::ToggleRecording);
                    }
                }
                RecState::Active { .. } => {
                    let text = RichText::new(tr!("Detener Grabación", "Stop Recording")).color(Color32::WHITE);
                    let stop = icon_text_button(ui, Icon::Stop, Color32::WHITE, text, Some(RECORDING), vec2(full - height - 4.0, height));
                    if stop.on_hover_text(hotkey_hint(&self.config.hotkeys.record, &self.config.hotkeys.second.record)).clicked() {
                        self.handle(&ctx, Action::ToggleRecording);
                    }
                    let paused = self.is_paused();
                    let tip = if paused { tr!("Reanudar Grabación", "Resume Recording") } else { tr!("Pausar Grabación", "Pause Recording") };
                    if icon_button(ui, if paused { Icon::Play } else { Icon::Pause }, height, self.is_live(), paused)
                        .on_hover_text(format!("{tip} {}", hotkey_hint(&self.config.hotkeys.pause, &self.config.hotkeys.second.pause)))
                        .clicked()
                    {
                        self.handle(&ctx, Action::TogglePause);
                    }
                }
                RecState::Saving(_) => {
                    ui.add_enabled(false, Button::new(tr!("Guardando…", "Saving…")).min_size(vec2(full, height)));
                }
            }
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let hint = hotkey_hint(&self.config.hotkeys.replay, &self.config.hotkeys.second.replay);
            let saving = matches!(self.rec, RecState::Saving(_));
            let can_save = self.can_save_replay();
            let width = if can_save { full - height - 4.0 } else { full };
            if self.is_replaying() {
                let stop = Button::new(RichText::new(tr!("Detener búfer de repetición", "Stop Replay Buffer")).color(Color32::WHITE)).fill(pal.accent);
                if ui.add_sized([width, height], stop).on_hover_text(hint).clicked() {
                    self.handle(&ctx, Action::ToggleReplay);
                }
            } else {
                let start = Button::new(tr!("Iniciar búfer de repetición", "Start Replay Buffer"));
                let tip = tr!("Guarda en memoria los últimos {} s, para guardarlos cuando quieras. {}", "Keeps the last {} s in memory, to save whenever you want. {}", self.config.replay_seconds, hint);
                if ui.add_enabled_ui(!saving, |ui| ui.add_sized([width, height], start)).inner.on_hover_text(tip).clicked() {
                    self.handle(&ctx, Action::ToggleReplay);
                }
            }
            if can_save {
                let tip = format!("{} {}", tr!("Guardar repetición", "Save Replay"), hotkey_hint(&self.config.hotkeys.save_replay, &self.config.hotkeys.second.save_replay));
                if icon_button(ui, Icon::Save, height, true, false).on_hover_text(tip).clicked() {
                    self.handle(&ctx, Action::SaveReplay);
                }
            }
        });
        ui.add_space(2.0);
        if ui.add_sized([full, height], Button::new(tr!("Ajustes", "Settings"))).clicked() {
            self.open_settings();
        }
        ui.add_space(2.0);
        if ui.add_sized([full, height], Button::new(tr!("Salir", "Exit"))).clicked() {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let pal = theme::palette(self.config.theme);
        // Reserve the indicators first: a long message must not push them out of the window.
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                self.recording_indicator(ui, pal);
                ui.label(RichText::new(format!("CPU: {:.1}%", self.cpu.percent)).small().color(pal.text_sub));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let Some(status) = &self.status else { return };
                    let color = if status.error { RED } else { pal.text_sub };
                    let Some(file) = status.file.as_ref().filter(|_| !status.error) else {
                        ui.add(egui::Label::new(RichText::new(&status.text).small().color(color)).truncate());
                        return;
                    };
                    // A file was saved: a check mark, and a link to it that is always in sight.
                    let (check, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    paint_icon(ui.painter(), Icon::Check, check.center(), 5.0, GREEN);
                    let show = tr!("Mostrar en la carpeta", "Show in folder");
                    let link = RichText::new(show).small().color(pal.accent_light).underline();
                    let link_width = egui::WidgetText::from(link.clone()).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Small).size().x;
                    let room = ui.available_width() - link_width - ui.spacing().item_spacing.x;
                    let text = ui.scope(|ui| {
                        ui.set_max_width(room.max(0.0));
                        clickable_text(ui, egui::Label::new(RichText::new(&status.text).small().color(pal.text_main)).truncate())
                    });
                    let opened = clickable_text(ui, egui::Label::new(link));
                    if text.inner.on_hover_text(show).clicked() || opened.clicked() {
                        crate::platform::sys::show_in_folder(file);
                    }
                });
            });
        });
    }

    /// While recording, the window title starts with the recording's length, so the taskbar
    /// shows it too. Set only when it changes: once a second.
    fn show_time_in_title(&mut self, ctx: &egui::Context) {
        let title = match self.recorded() {
            Some((time, false)) => format!("● {} · Obs Lite", clock(time)),
            Some((time, true)) => format!("{} · {}", clock(time), tr!("Obs Lite · En pausa", "Obs Lite · Paused")),
            None => "Obs Lite".to_owned(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    /// How much has been recorded and whether it is paused, once the encoder has started.
    fn recorded(&self) -> Option<(Duration, bool)> {
        let (Some(session), RecState::Active { recording: Some(_), .. }) = (self.active_session(), &self.rec) else { return None };
        if !session.shared.encoder_ready.load(Ordering::Acquire) {
            return None;
        }
        let outputs = session.shared.outputs.lock().unwrap();
        Some((outputs.recorded(), outputs.file_paused()))
    }

    /// The recording's length while the timer is counting it: recording, started and not paused.
    fn timer(&self) -> Option<Duration> {
        let (Some(session), RecState::Active { recording: Some(_), .. }) = (self.active_session(), &self.rec) else { return None };
        if !session.shared.encoder_ready.load(Ordering::Acquire) {
            return None;
        }
        let outputs = session.shared.outputs.lock().unwrap();
        (!outputs.file_paused()).then(|| outputs.recorded())
    }

    fn recording_indicator(&self, ui: &mut egui::Ui, pal: ThemePalette) {
        if let Some(session) = self.active_session()
            && session.shared.encoder_ready.load(Ordering::Acquire)
            && let Some((is_hw, enc_name)) = session.shared.encoder.lock().unwrap().as_ref().map(|e| (e.is_hardware(), e.name().to_owned()))
        {
            if is_hw {
                ui.label(RichText::new("GPU").small().color(GREEN))
                    .on_hover_text(tr!("Codificación GPU por hardware activa: {}", "Hardware GPU encoding active: {}", enc_name));
            } else {
                ui.label(RichText::new(tr!("Codificador CPU", "CPU Encoder")).small().color(YELLOW))
                    .on_hover_text(tr!(
                        "La codificación por software en CPU está activa ({}): consume mucha CPU y puede bajar los FPS del juego.",
                        "Software CPU encoding active ({}): uses high CPU and can drop game FPS.",
                        enc_name
                    ));
            }
        }
        if self.is_replaying() {
            ui.label(RichText::new(tr!("Búfer de repetición activo", "Replay buffer active")).small().color(pal.accent_light));
        }
        let (Some(session), RecState::Active { recording: Some(_), .. }) = (self.active_session(), &self.rec) else {
            status_icon(ui, Icon::Record, pal.grey3, "00:00:00", pal);
            return;
        };
        let shared = &session.shared;
        if !shared.encoder_ready.load(Ordering::Acquire) {
            // Hardware encoder start-up takes 0.2–1 s (more when cold); nothing is recorded yet.
            ui.label(RichText::new(tr!("Preparando…", "Starting…")).small().color(pal.text_sub));
            ui.spinner();
            return;
        }
        let (recorded, paused, bytes) = {
            let outputs = shared.outputs.lock().unwrap();
            (outputs.recorded(), outputs.file_paused(), outputs.file_bytes())
        };
        let time = clock(recorded);
        if paused {
            status_icon(ui, Icon::Pause, YELLOW, &time, pal);
        } else {
            status_icon(ui, Icon::Record, RED, &time, pal);
        }
        // The file so far and, when the system tells, the space left for it.
        let low = self.disk.free.is_some_and(|free| free < LOW_DISK);
        let text = match self.disk.free {
            Some(free) => tr!("{} · {} libres", "{} · {} free", size_text(bytes), size_text(free)),
            None => size_text(bytes),
        };
        let size = ui.label(RichText::new(text).small().color(if low { YELLOW } else { pal.text_sub }));
        if low {
            size.on_hover_text(tr!("Queda poco espacio en el disco: la grabación se detendrá si se llena.", "Little space left on the disk: the recording stops if it fills up."));
        } else if self.disk.free.is_some() {
            size.on_hover_text(tr!("Tamaño de la grabación y espacio libre en el disco", "Size of the recording and free space on the disk"));
        }
        if let Some((encoded, lagged)) = shared.encoder.lock().unwrap().as_ref().map(|e| e.stats())
            && lagged > 0
        {
            let pct = lagged as f64 * 100.0 / (encoded + lagged).max(1) as f64;
            ui.label(RichText::new(tr!("Fotogramas perdidos {} ({:.1}%)", "Dropped frames {} ({:.1}%)", lagged, pct)).small().color(YELLOW))
                .on_hover_text(tr!("El equipo no da abasto: prueba a bajar la resolución o los FPS en Ajustes › Vídeo", "This computer can't keep up: try a lower resolution or FPS in Settings › Video"));
        }
    }

    // ------------------------------------------------------------------ settings dialog

    fn settings_dialog(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.settings.is_none() {
            return;
        }
        // A recording may have started or stopped since the dialog opened.
        self.sync_hotkeys();
        let Some(dialog) = &mut self.settings else { return };
        let recording = matches!(self.rec, RecState::Active { .. });
        // Read before the dialog runs: Escape there ends the wait for a hotkey, and must not then
        // also close the dialog.
        let capturing = dialog.capturing.is_some();
        let mut decision = None;
        let frosted = !self.hidden && self.bg.has_texture();
        let pal = theme::palette(dialog.draft.theme);
        let response = egui::Modal::new(egui::Id::unique("settings"))
            .frame(
                egui::Frame::new()
                    .fill(if frosted { pal.modal_tint } else { pal.modal_solid })
                    .stroke(Stroke::new(1.0, SPECULAR_RIM))
                    .corner_radius(MODAL_RADIUS)
                    .inner_margin(14),
            )
            .show(ctx, |ui| {
                ui.set_width(700.0);
                ui.label(title_text(ui, tr!("Ajustes", "Settings"), 17.5));
                ui.add_space(8.0);
                // Fixed body size: a modal has unbounded height, so nothing may grow to fill it.
                let body = (ctx.content_rect().height() - 130.0).clamp(240.0, 390.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(vec2(130.0, body), Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        for (page, name, tip) in [
                            (
                                SettingsPage::General,
                                tr!("General", "General"),
                                tr!(
                                    "Idioma, bandeja del sistema, notificaciones, inicio con Windows y fondo personalizado.",
                                    "Language, System Tray behavior, Start with Windows, and custom Background."
                                ),
                            ),
                            (
                                SettingsPage::Output,
                                tr!("Salida", "Output"),
                                tr!(
                                    "Carpeta de grabación principal, calidad MP4 y pistas de audio.",
                                    "Main Recording Path, Quality preset, MP4 format, and multi-track Audio."
                                ),
                            ),
                            (
                                SettingsPage::ReplayBuffer,
                                "Replay Buffer",
                                tr!(
                                    "Todo Replay Buffer y AVD: auto-inicio, duración, Max RAM, quick-save, pop-up blur/opaco y carpeta de clips.",
                                    "All Replay Buffer & AVD options: auto-start, duration, Max RAM, quick-save, disk guard, and popup blur/solid."
                                ),
                            ),
                            (
                                SettingsPage::Popup,
                                tr!("Pop-up", "Pop-up"),
                                tr!(
                                    "Personalización completa del pop-up Win32: plantillas, colores, blur, logo, fuente, animación y sonido.",
                                    "Full Win32 toast studio: presets, colors, blur, logo, fonts, animations, and custom sound."
                                ),
                            ),
                            (
                                SettingsPage::Audio,
                                tr!("Audio", "Audio"),
                                tr!(
                                    "Dispositivos de escritorio, Mic/Aux y supresión de ruido RNNoise.",
                                    "Desktop Audio, Mic/Aux inputs, and real-time RNNoise suppression."
                                ),
                            ),
                            (
                                SettingsPage::Video,
                                tr!("Vídeo", "Video"),
                                tr!(
                                    "Resolución base/salida, FPS, estirar 16:9 y FPS de vista previa.",
                                    "Capture resolution, output FPS, Stretch 16:9, and Preview FPS."
                                ),
                            ),
                            (
                                SettingsPage::Hotkeys,
                                tr!("Atajos", "Hotkeys"),
                                tr!(
                                    "Atajos globales para grabar, pausar, Replay Buffer, Save Replay y Push-to-Talk.",
                                    "Global hotkeys for Record, Pause, Replay Buffer, Save Replay, and Push-to-Talk."
                                ),
                            ),
                            (
                                SettingsPage::Advanced,
                                tr!("Avanzado", "Advanced"),
                                tr!(
                                    "Encoder hardware (NVENC/QSV/AMF), Video Bitrate, Rate Control, GOP y prioridad CPU.",
                                    "Hardware Encoder (NVENC/QSV/AMF), Video Bitrate, Rate Control, GOP, and Process Priority."
                                ),
                            ),
                        ] {
                            let selected = dialog.page == page;
                            let button = Button::new(RichText::new(name).color(if selected { Color32::WHITE } else { pal.text_main }))
                                .fill(if selected { pal.accent } else { Color32::TRANSPARENT })
                                .corner_radius(CONTROL_RADIUS)
                                .min_size(vec2(130.0, 26.5));
                            if ui.add(button).on_hover_text(tip).clicked() {
                                // A hotkey wait only makes sense on its own page.
                                (dialog.page, dialog.capturing) = (page, None);
                            }
                        }
                    });
                    let (line, _) = ui.allocate_exact_size(vec2(9.0, body), Sense::hover());
                    ui.painter().vline(line.center().x, line.y_range(), Stroke::new(1.0, CARD_BORDER));
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), body), Layout::top_down(Align::Min), |ui| {
                        ui.set_min_height(body);
                        if recording {
                            ui.label(RichText::new(tr!("Detén la grabación y el búfer de repetición para cambiar estos ajustes.", "Stop recording and the replay buffer to change these settings.")).color(YELLOW));
                            ui.add_space(6.0);
                        }
                        ui.add_enabled_ui(!recording, |ui| {
                            egui::ScrollArea::vertical().id_salt("settings_scroll").auto_shrink([false, false]).max_height(body).show(ui, |ui| {
                                settings_page(ui, dialog, &self.system_devices, &self.mic_devices, frame, self.bg.error());
                            });
                        });
                    });
                });
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(Button::new(tr!("Cancelar", "Cancel")).min_size(vec2(90.0, 26.0))).clicked() {
                        decision = Some(false);
                    }
                    let ok = Button::new(RichText::new(tr!("Aceptar", "OK")).color(Color32::WHITE)).fill(pal.accent);
                    if ui.add(ok.min_size(vec2(90.0, 26.0))).clicked() {
                        decision = Some(true);
                    }
                    // The version, the same in every language, in the row's free space on the left,
                    // and the link to report a bug with it.
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(RichText::new(concat!("Obs Lite ", env!("CARGO_PKG_VERSION"))).small().color(pal.text_sub));
                        // Drawn as the status bar's update link is.
                        let text = RichText::new(tr!("Reportar un error", "Report a bug")).small().color(pal.accent_light).underline();
                        let report = clickable_text(ui, egui::Label::new(text));
                        let hint = tr!(
                            "Abre un informe nuevo en GitHub con la versión y el sistema ya escritos.",
                            "Opens a new report on GitHub with the version and system already filled in."
                        );
                        if report.on_hover_text(hint).clicked() {
                            open_url(&crate::report::bug_report_url());
                        }
                    });
                });
            });
        if response.should_close() && decision.is_none() && !capturing {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                let draft = self.settings.take().expect("dialog is open").draft;
                self.apply_settings(draft);
                self.sync_hotkeys();
            }
            Some(false) => {
                self.settings = None;
                self.sync_hotkeys();
            }
            None => {}
        }
    }
}

/// Opens a web page in the default browser.
fn open_url(url: &str) {
    crate::platform::sys::open_url(url);
}

fn file_dialog(frame: &eframe::Frame) -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new();
    // Windows keeps an owned modal dialog above its owner and disables input to the owner.
    if cfg!(windows) { dialog.set_parent(frame) } else { dialog }
}

fn settings_page(ui: &mut egui::Ui, dialog: &mut SettingsDialog, system: &[Device], mic: &[Device], frame: &eframe::Frame, bg_error: Option<&str>) {
    let SettingsDialog { draft: c, page, capturing } = dialog;
    let pal = theme::palette(c.theme);
    let grid = |id: &str| egui::Grid::new(id).num_columns(2).spacing([16.0, 10.0]);
    let label_tip = |ui: &mut egui::Ui, text: &str, tip: &str| {
        ui.horizontal(|ui| {
            ui.label(text);
            info_badge(ui, tip);
        });
    };
    match page {
        SettingsPage::General => {
            group_title(ui, tr!("General", "General"));
            grid("general").show(ui, |ui| {
                ui.label(tr!("Idioma", "Language"));
                let options: Vec<_> = std::iter::once(None).chain(Language::ALL.map(Some)).collect();
                // Japanese and Chinese names are boxes unless a font for them is loaded.
                let body = egui::TextStyle::Body.resolve(ui.style());
                let names = Language::ALL.map(|l| {
                    if ui.ctx().fonts_mut(|f| f.has_glyphs(&body, l.name())) { l.name() } else { l.english_name() }
                });
                let name = |l: Option<Language>| match l {
                    None => tr!("Automático (idioma del sistema)", "Automatic (system language)").to_owned(),
                    Some(l) => names[Language::ALL.iter().position(|&a| a == l).unwrap_or_default()].to_owned(),
                };
                combo(ui, "language", &mut c.language, &options, name, 260.0);
                ui.end_row();
                // The taskbar button can be taken away only there.
                if cfg!(windows) {
                    label_tip(
                        ui,
                        tr!("Bandeja del sistema", "System Tray"),
                        tr!(
                            "Al minimizar (si está activo) o pulsar la X de la ventana, Obs Lite se oculta en la bandeja del sistema sin cerrar la grabación ni el Replay Buffer. Usa Exit en la bandeja para salir.",
                            "When minimizing (if enabled) or clicking X, Obs Lite hides to the System Tray instead of quitting so Replay Buffer and hotkeys keep running. Use Exit in tray to quit."
                        ),
                    );
                    ui.checkbox(&mut c.minimize_to_tray, tr!("Minimizar a la bandeja del sistema", "Minimize to the system tray"));
                    ui.end_row();
                }
                label_tip(
                    ui,
                    tr!("Notificaciones", "Notifications"),
                    tr!(
                        "Muestra avisos de sistema cuando se inicia o detiene la grabación o el Replay Buffer.",
                        "Shows Windows Toast notifications and hotkey notices when recording or Replay Buffer starts/stops."
                    ),
                );
                ui.checkbox(&mut c.notifications, tr!("Mostrar notificaciones", "Show notifications"));
                ui.end_row();
                // Neither applies on Linux: the Flatpak has no network access, and Wayland
                // cannot keep a window out of screen captures.
                if cfg!(windows) {
                    label_tip(
                        ui,
                        tr!("Inicio", "Startup"),
                        tr!(
                            "Registra Obs Lite con --minimized en el inicio de usuario (HKCU\\...\\Run, sin administrador).",
                            "Adds this exe with --minimized to HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run (no Admin required)."
                        ),
                    );
                    ui.checkbox(&mut c.start_with_windows, tr!("Iniciar con Windows (minimizado)", "Start with Windows (minimized)"));
                    ui.end_row();
                    label_tip(
                        ui,
                        tr!("Captura", "Capture"),
                        tr!(
                            "Evita que la propia ventana de Obs Lite aparezca en la grabación o en la vista previa (Windows 10 2004+ / Windows 11).",
                            "Excludes the Obs Lite window from screen captures and previews (requires Windows 10 2004+ / Windows 11)."
                        ),
                    );
                    ui.checkbox(&mut c.hide_from_capture, tr!("Ocultar Obs Lite de la captura de pantalla", "Hide Obs Lite from screen capture"));
                    ui.end_row();
                }
            });
            ui.add_space(10.0);
            group_title(ui, tr!("Apariencia / Fondo", "Appearance / Background"));
            grid("appearance").show(ui, |ui| {
                ui.label(tr!("Tema", "Theme"));
                ui.horizontal(|ui| {
                    let (swatch, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                    ui.painter().circle_filled(swatch.center(), 5.5, pal.accent);
                    ui.painter().circle_stroke(swatch.center(), 5.5, Stroke::new(1.0, SPECULAR_RIM));
                    combo(ui, "theme_preset", &mut c.theme, &ThemePreset::ALL, |t| t.label().into(), 200.0);
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Efecto cristal", "Glass Effect"),
                    tr!(
                        "Aplica desenfoque detrás de los paneles sobre tu imagen de fondo. Desactívalo en GPU integradas si prefieres máximo FPS.",
                        "Blurs your custom background behind glass panels. Uncheck on entry iGPUs for maximum FPS."
                    ),
                );
                ui.checkbox(&mut c.glass_blur, tr!("Desenfoque cristal", "Glass Blur"));
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Imagen de fondo", "Background Image"),
                    tr!(
                        "La imagen (.png, .jpg, .jpeg, .webp) se decodifica y redimensiona una sola vez y queda en caché; no consume CPU cuando está en la bandeja.",
                        "Local image (.png, .jpg, .jpeg, .webp) is decoded and downscaled once into a cached texture; zero per-frame decoding and zero rendering while in tray."
                    ),
                );
                ui.horizontal(|ui| {
                    let shown = c.background_image.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                    let mut text = shown;
                    let browse = tr!("Examinar", "Browse");
                    let clear = tr!("Limpiar", "Clear");
                    let extra = button_width(ui, browse) + if c.background_image.is_some() { button_width(ui, clear) + 6.0 } else { 0.0 };
                    let width = fit(ui, 260.0, extra);
                    ui.add(egui::TextEdit::singleline(&mut text).desired_width(width).hint_text(tr!("Ninguna (Yami)", "None (Yami)")).interactive(false));
                    if ui.button(browse).clicked()
                        && let Some(file) = file_dialog(frame)
                            .add_filter(tr!("Imágenes", "Images"), &["png", "jpg", "jpeg", "webp"])
                            .pick_file()
                    {
                        c.background_image = Some(file);
                    }
                    if c.background_image.is_some() && ui.button(clear).clicked() {
                        c.background_image = None;
                    }
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Oscurecimiento", "Overlay Dim"),
                    tr!(
                        "Capa oscura sobre el fondo para mantener legibles los textos, botones y el Audio Mixer.",
                        "Darkens the background image so labels, buttons, and Audio Mixer meters stay legible."
                    ),
                );
                ui.add(egui::Slider::new(&mut c.background_dim, 0.0..=1.0).custom_formatter(|v, _| format!("{:.0}%", v * 100.0)));
                ui.end_row();
                ui.label(tr!("Modo de ajuste", "Display Mode"));
                combo(ui, "bg_mode", &mut c.background_mode, &BackgroundMode::ALL, |m| m.label().into(), 200.0);
                ui.end_row();
            });
            if let Some(err) = bg_error {
                ui.label(RichText::new(err).small().color(RED));
            }
        }
        SettingsPage::Output => {
            group_title(ui, tr!("Grabación", "Recording"));
            grid("output").show(ui, |ui| {
                ui.label(tr!("Ruta de grabación", "Recording Path"));
                ui.horizontal(|ui| {
                    let shown = crate::platform::sys::display_path(&c.output_dir);
                    let mut path = shown.display().to_string();
                    // A folder granted through the folder picker (in the Linux sandbox) shows
                    // where it really is, which cannot be typed back in: only Browse changes it.
                    let editable = shown == c.output_dir;
                    let browse = tr!("Examinar", "Browse");
                    let width = fit(ui, 290.0, button_width(ui, browse));
                    let field = egui::TextEdit::singleline(&mut path).desired_width(width).interactive(editable);
                    if ui.add(field).changed() {
                        c.output_dir = PathBuf::from(path);
                    }
                    if ui.button(browse).clicked()
                        && let Some(dir) = file_dialog(frame).set_directory(&c.output_dir).pick_folder()
                    {
                        c.output_dir = dir;
                    }
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Calidad de grabación", "Recording Quality"),
                    tr!(
                        "Ajusta el bitrate automáticamente según resolución y FPS, salvo que fijes un Video Bitrate manual en Advanced.",
                        "Automatically scales Video Bitrate from resolution and FPS unless a manual Video Bitrate (> 0) is set in Advanced."
                    ),
                );
                ui.horizontal(|ui| {
                    combo(ui, "quality", &mut c.quality, &Quality::ALL, |q| q.label().into(), 260.0);
                    if c.video_bitrate_kbps > 0 {
                        ui.label(RichText::new(tr!("(Manual: {} Kbps)", "(Advanced: {} Kbps)", c.video_bitrate_kbps)).small().color(YELLOW));
                    }
                });
                ui.end_row();
                ui.label(tr!("Formato de grabación", "Recording Format"));
                ui.label("MP4");
                ui.end_row();
                ui.label(tr!("Codificador", "Encoder"));
                ui.label(c.encoder_preference.label());
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Pistas de audio", "Audio Tracks"),
                    tr!(
                        "Para editar después: Desktop Audio, Mic/Aux y aplicación cada una en su pista, y la mezcla al final.",
                        "For editing later: Desktop Audio, Mic/Aux and the application, those in use, each at its volume, and the mix as the last track, which is what players play."
                    ),
                );
                ui.checkbox(&mut c.separate_audio_tracks, tr!("Cada fuente en su pista, además de la mezcla", "Each source on its own track, plus the mix"));
                ui.end_row();
            });
        }
        SettingsPage::ReplayBuffer => {
            group_title(ui, tr!("Perfil de rendimiento", "Hardware Profile"));
            let active_profile = ReplayProfile::detect(c);
            ui.horizontal_wrapped(|ui| {
                for profile in ReplayProfile::PRESETS {
                    let selected = active_profile == profile;
                    let btn = Button::new(RichText::new(profile.label()).small().color(if selected { Color32::WHITE } else { pal.text_main }))
                        .fill(if selected { pal.accent } else { pal.btn_dark })
                        .min_size(vec2(0.0, 24.0));
                    if ui.add(btn).on_hover_text(profile.hint()).clicked() {
                        profile.apply_to(c);
                    }
                }
            });
            ui.add_space(3.0);
            ui.add(
                egui::Label::new(
                    RichText::new(tr!("Activo: {}", "Active: {}", active_profile.label()))
                        .small()
                        .color(if active_profile == ReplayProfile::Custom { YELLOW } else { GREEN }),
                )
                .wrap(),
            );
            ui.add(egui::Label::new(RichText::new(active_profile.hint()).small().color(TEXT_MUTED)).wrap());
            ui.add(
                egui::Label::new(
                    RichText::new(tr!(
                        "Elige un perfil según la potencia del PC (ajusta resolución, FPS, Bitrate, duración del Replay y Max RAM sin cambiar carpetas ni atajos).",
                        "Pick a ready-made preset by PC tier (adjusts Video resolution/FPS, Bitrate, Replay duration, and Max RAM without changing your folders or hotkeys)."
                    ))
                    .small()
                    .color(TEXT_MUTED),
                )
                .wrap(),
            );
            ui.add_space(8.0);
            group_title(ui, "Replay Buffer");
            grid("replay").show(ui, |ui| {
                label_tip(
                    ui,
                    tr!("Inicio automático", "Auto-Start"),
                    tr!(
                        "Inicia el Replay Buffer automáticamente al abrir la app (incluso oculta en la bandeja), reintentando hasta 3 veces si el dispositivo aún no está listo.",
                        "Automatically starts Replay Buffer on launch (including minimized to tray), retrying up to 3 times (2 s apart) if devices are not ready."
                    ),
                );
                ui.checkbox(&mut c.auto_start_replay, tr!("Iniciar Replay Buffer al abrir", "Start Replay Buffer on launch"));
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Duración del buffer", "Buffer Length"),
                    tr!(
                        "Segundos guardados continuamente en memoria RAM (de 10 s a 15 min) para guardar al instante con Save Replay.",
                        "Seconds kept continuously in RAM (10 s to 15 min) for instant saving via Save Replay."
                    ),
                );
                ui.horizontal(|ui| {
                    ui.add(egui::Slider::new(&mut c.replay_seconds, 10..=900).show_value(false));
                    ui.add(egui::DragValue::new(&mut c.replay_seconds).range(10..=900).suffix(" s"));
                    if c.replay_seconds >= 60 {
                        ui.label(RichText::new(format!("({}m {:02}s)", c.replay_seconds / 60, c.replay_seconds % 60)).small().color(TEXT_MUTED));
                    }
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Límite Max RAM", "Max RAM Limit"),
                    tr!(
                        "Tope máximo de RAM para Replay Buffer. Si se supera, descarta intervalos antiguos para proteger equipos con 8 GB de RAM.",
                        "Hard RAM cap for Replay Buffer. Drops oldest GOP intervals above this cap to prevent OOM on 8 GB systems."
                    ),
                );
                let (ew, eh) = c.resolution.apply((1920, 1080));
                let video_bps = if c.video_bitrate_kbps > 0 { c.video_bitrate_kbps * 1000 } else { c.quality.bitrate(ew, eh, c.fps) };
                let audio_bps = c.audio_bitrate_kbps * 1000;
                let est_mb = estimate_replay_ram_mb(video_bps, audio_bps, c.replay_seconds);
                let over = est_mb > f64::from(c.replay_max_ram_mb);
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut c.replay_max_ram_mb).range(64..=8192).speed(16.0).suffix(" MB"));
                    let color = if over { YELLOW } else { TEXT_MUTED };
                    ui.label(RichText::new(format!("≈ {est_mb:.1} MB")).small().color(color));
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Carpeta de clips", "Clips Folder"),
                    tr!(
                        "Carpeta propia para guardar Replay Clips (y mostrada en la pestaña Clips); vacía usa la carpeta de grabación.",
                        "Separate folder for saved Replay clips (also used by the Clips tab); leave empty for the main Recording Path."
                    ),
                );
                ui.horizontal(|ui| {
                    let mut path = c.replay_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                    let browse = tr!("Examinar", "Browse");
                    let clear = tr!("Limpiar", "Clear");
                    let extra = button_width(ui, browse) + if c.replay_dir.is_some() { button_width(ui, clear) + 6.0 } else { 0.0 };
                    let width = fit(ui, 240.0, extra);
                    let field = egui::TextEdit::singleline(&mut path).desired_width(width).hint_text(tr!("Igual que grabación", "Default recording folder"));
                    if ui.add(field).changed() {
                        c.replay_dir = if path.trim().is_empty() { None } else { Some(PathBuf::from(path.trim())) };
                    }
                    if ui.button(browse).clicked()
                        && let Some(dir) = file_dialog(frame).set_directory(c.replay_dir.as_deref().unwrap_or(&c.output_dir)).pick_folder()
                    {
                        c.replay_dir = Some(dir);
                    }
                    if c.replay_dir.is_some() && ui.button(clear).clicked() {
                        c.replay_dir = None;
                    }
                });
                ui.end_row();
                ui.label(tr!("Prefijo de archivo", "Filename Prefix"));
                ui.add(egui::TextEdit::singleline(&mut c.replay_prefix).desired_width(200.0).hint_text("Replay_"));
                ui.end_row();
            });
            ui.add_space(10.0);
            group_title(ui, "Replay Buffer (AVD)");
            grid("replay_avd").show(ui, |ui| {
                label_tip(
                    ui,
                    tr!("Quick-Save (segundos)", "Quick-Save Tail"),
                    tr!(
                        "0 = guarda todo el buffer; si pones 10..60 s, Save Replay recorta al instante solo los últimos N segundos desde el keyframe previo.",
                        "0 = save full buffer; set N seconds to quickly save only the trailing clip from its nearest preceding keyframe."
                    ),
                );
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut c.replay_quick_save_seconds).range(0..=c.replay_seconds).speed(1.0).suffix(" s"));
                    let hint = if c.replay_quick_save_seconds == 0 {
                        tr!("(Buffer completo)", "(0 = Full buffer)")
                    } else {
                        tr!("(Solo últimos N s)", "(Trailing seconds)")
                    };
                    ui.label(RichText::new(hint).small().color(TEXT_MUTED));
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Protección de disco", "Low-Disk Guard"),
                    tr!(
                        "Bloquea Save Replay si el disco tiene menos espacio libre que este mínimo (0 = desactivado).",
                        "Refuses Save Replay and notifies you if free disk space drops below this MB threshold (0 = off)."
                    ),
                );
                ui.add(egui::DragValue::new(&mut c.replay_low_disk_guard_mb).range(0..=50_000).speed(128.0).suffix(" MB"));
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Pop-up clip guardado", "Clip Saved Pop-up"),
                    tr!(
                        "Tarjeta flotante Win32 GDI sin robo de foco (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT) sobre juegos; borde rojo si hay error.",
                        "Single reusable Win32 GDI floating toast (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT) with rounded OBS badge; red rim on error."
                    ),
                );
                ui.checkbox(&mut c.toast.enabled, tr!("Mostrar pop-up Win32", "Show priority Win32 Pop-up"));
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Desenfoque (Blur)", "Pop-up Blur"),
                    tr!(
                        "Activa blur oscuro suave en el fondo del pop-up; desactívalo para un fondo sólido opaco más legible sobre escenas claras.",
                        "Enables subtle dark background blur on the toast card; uncheck for a solid opaque dark popup."
                    ),
                );
                ui.add_enabled(
                    c.toast.enabled,
                    egui::Checkbox::new(&mut c.toast.blur, tr!("Blur suave (desmarcar = sólido opaco)", "Light Blur (uncheck = opaque)")),
                );
                ui.end_row();
                ui.label(tr!("Posición", "Position"));
                ui.add_enabled_ui(c.toast.enabled, |ui| {
                    combo(ui, "toast_corner", &mut c.toast.position, &ToastPosition::ALL, |p| p.label().into(), 200.0);
                });
                ui.end_row();
                ui.label(tr!("Duración del aviso", "Auto-hide Duration"));
                ui.add_enabled_ui(c.toast.enabled, |ui| {
                    let mut secs = c.toast.duration_ms as f32 / 1000.0;
                    if ui.add(egui::Slider::new(&mut secs, 0.5..=10.0).suffix(" s").fixed_decimals(1)).changed() {
                        c.toast.duration_ms = (secs * 1000.0).round() as u32;
                    }
                });
                ui.end_row();
            });
        }
        SettingsPage::Popup => settings_popup_page(ui, c, frame, pal),
        SettingsPage::Audio => {
            group_title(ui, tr!("Dispositivos de audio globales", "Global Audio Devices"));
            grid("audio").show(ui, |ui| {
                ui.label(tr!("Audio del escritorio", "Desktop Audio"));
                device_combo(ui, "sysdev", &mut c.system_audio, &mut c.system_device, system);
                ui.end_row();
                ui.label(tr!("Dispositivo de audio Mic/auxiliar", "Mic/Auxiliary Audio"));
                device_combo(ui, "micdev", &mut c.mic, &mut c.mic_device, mic);
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Supresión de ruido", "Noise Suppression"),
                    tr!(
                        "Filtra ruido de fondo del micrófono (teclado, ventilador) en tiempo real usando RNNoise.",
                        "Filters background mic noise (keyboard, fan) in real time using RNNoise."
                    ),
                );
                ui.checkbox(&mut c.mic_denoise, tr!("Supresión de ruido del micrófono (RNNoise)", "Microphone noise suppression (RNNoise)"));
                ui.end_row();
            });
        }
        SettingsPage::Video => {
            group_title(ui, tr!("Vídeo", "Video"));
            grid("video").show(ui, |ui| {
                label_tip(
                    ui,
                    tr!("Resolución de salida (Escalada)", "Output (Scaled) Resolution"),
                    tr!(
                        "Escala en GPU la salida final de grabación y Replay Buffer; Native conserva la resolución original.",
                        "GPU-scales recording and Replay Buffer output; Native keeps the captured source size."
                    ),
                );
                combo(ui, "res", &mut c.resolution, &Resolution::ALL, |r| r.label().into(), 200.0);
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Valores comunes de FPS", "Common FPS Values"),
                    tr!(
                        "Elige 30/45/60/120 FPS o ajusta un valor exacto (15–240 FPS) para grabación y Replay Buffer.",
                        "Pick a common preset (30/45/60/120) or type any target rate between 15 and 240 FPS."
                    ),
                );
                ui.horizontal(|ui| {
                    combo(ui, "fps", &mut c.fps, &[30, 45, 60, 120], |f| f.to_string(), 110.0);
                    ui.add(egui::DragValue::new(&mut c.fps).range(15..=240).suffix(" fps"));
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("FPS de la vista previa", "Preview FPS"),
                    tr!(
                        "Frecuencia de refresco de la Preview en pantalla; no afecta al vídeo grabado.",
                        "Refresh rate of the UI Preview only; does not affect recorded video FPS."
                    ),
                );
                combo(ui, "preview_fps", &mut c.preview_fps, &[5, 10, 15, 30], |f| f.to_string(), 200.0);
                ui.end_row();
            });
        }
        SettingsPage::Hotkeys => {
            group_title(ui, tr!("Atajos globales", "Global Hotkeys"));
            let mut slots = c.hotkeys.slots_mut();
            // A second combination moves up when the first is cleared, or taken by another action.
            for (i, [first, second]) in slots.iter_mut().enumerate() {
                if SECONDS_MOVE_UP && first.is_none() && second.is_some() && !matches!(*capturing, Some(row) if row % HOTKEY_ACTIONS == i) {
                    **first = second.take();
                }
            }
            grid("hotkeys").show(ui, |ui| {
                let (mut firsts, mut seconds) = (Vec::new(), Vec::new());
                let mut set = None;
                // Rows 0 to 6 are the first combinations, 7 to 13 the second ones.
                for (i, ((name, action, _), [first, second])) in hotkey_actions().into_iter().zip(slots).enumerate() {
                    // Only push-to-talk can be a key alone: held, it types nothing; a toggle on
                    // Ctrl or Alt would fire with every combination that uses it.
                    let alone = matches!(action, Action::Talk(..));
                    let more = i + HOTKEY_ACTIONS;
                    let shown = second.is_some() || *capturing == Some(more);
                    ui.label(name);
                    let (now_set, add) = hotkey_field(ui, i, first, capturing, alone, first.is_some() && !shown);
                    if now_set {
                        set = Some(i);
                    }
                    if add {
                        wait_for_key(ui, capturing, more);
                    }
                    ui.end_row();
                    if shown || add {
                        ui.label("");
                        if hotkey_field(ui, more, second, capturing, alone, false).0 {
                            set = Some(more);
                        }
                        ui.end_row();
                    }
                    firsts.push(first);
                    seconds.push(second);
                }
                if let Some(row) = set {
                    let mut slots: Vec<&mut Option<String>> = firsts.into_iter().chain(seconds).collect();
                    take_from_others(&mut slots, row);
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new(tr!("Funcionan aunque Obs Lite esté minimizado o en segundo plano.", "They work even when Obs Lite is minimized or in the background.")).small().color(TEXT_MUTED));
            #[cfg(target_os = "linux")]
            ui.label(
                RichText::new(tr!(
                    "El escritorio guarda los atajos: Obs Lite le propone estos, y se pueden cambiar en la configuración del sistema.",
                    "The desktop keeps the shortcuts: Obs Lite proposes these, and they can be changed in the system settings."
                ))
                .small()
                .color(TEXT_MUTED),
            );
        }
        SettingsPage::Advanced => {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(tr!(
                        "⚠ Ajustes avanzados: valores inadecuados pueden afectar rendimiento o estabilidad.",
                        "⚠ Advanced settings: improper values may affect performance or stability."
                    ))
                    .small()
                    .color(YELLOW),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(tr!("Restablecer", "Reset to Defaults")).clicked() {
                        c.reset_advanced();
                    }
                });
            });
            ui.add_space(8.0);
            group_title(ui, tr!("Vídeo y codificador", "Video & Encoder"));
            grid("adv_video").show(ui, |ui| {
                label_tip(
                    ui,
                    tr!("Codificador", "Encoder"),
                    tr!(
                        "Elige el backend H.264 preferido (QuickSync, NVENC, AMF o Software CPU). Si no existe en el sistema, pasa automáticamente a Auto.",
                        "Prioritizes the chosen H.264 MFT backend (Intel QuickSync, NVIDIA NVENC, AMD AMF, or CPU Software); falls back automatically if unavailable."
                    ),
                );
                combo(ui, "adv_enc", &mut c.encoder_preference, &EncoderPreference::ALL, |e| e.label().into(), 220.0);
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Bitrate de vídeo", "Video Bitrate"),
                    tr!(
                        "Bitrate fijo en Kbps (0 = automático según Recording Quality en Output). No aplica en modo CQP.",
                        "Target Video Bitrate in Kbps (0 = Auto from Quality preset). Ignored when Rate Control is CQP."
                    ),
                );
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut c.video_bitrate_kbps).range(0..=100_000).speed(100.0).suffix(" Kbps"));
                    let hint = if c.video_bitrate_kbps == 0 { tr!("(Automático)", "(0 = Auto)") } else { tr!("(Manual)", "(Manual)") };
                    ui.label(RichText::new(hint).small().color(TEXT_MUTED));
                });
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Control de tasa", "Rate Control"),
                    tr!(
                        "VBR: bitrate variable equilibrado. CBR: bitrate constante. CQP: calidad constante (depende del soporte del driver).",
                        "VBR: variable bitrate. CBR: constant bitrate. CQP: constant quality (if supported by the GPU encoder driver)."
                    ),
                );
                combo(ui, "adv_rc", &mut c.rate_control, &RateControl::ALL, |r| r.label().into(), 220.0);
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Intervalo de keyframe", "Keyframe Interval"),
                    tr!(
                        "Segundos entre keyframes (GOP). 2 s es lo recomendado para cortes limpios en Replay Buffer y búsqueda rápida.",
                        "Seconds between keyframes (GOP). 2 s is recommended for clean Replay Buffer cuts and fast seeking."
                    ),
                );
                ui.add(egui::DragValue::new(&mut c.keyframe_interval_secs).range(1..=10).suffix(" s"));
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Preset", "Preset"),
                    tr!(
                        "Low Latency prioriza baja latencia (≤60 fps). Balanced y Quality suben calidad/compresión a costa de más carga en el encoder.",
                        "Low Latency minimizes encoding delay (≤60 fps). Balanced and Quality trade latency for higher compression quality."
                    ),
                );
                combo(ui, "adv_preset", &mut c.encoder_preset, &EncoderPreset::ALL, |p| p.label().into(), 220.0);
                ui.end_row();
            });
            ui.add_space(8.0);
            group_title(ui, tr!("Audio", "Audio"));
            grid("adv_audio").show(ui, |ui| {
                label_tip(
                    ui,
                    tr!("Bitrate de audio", "Audio Bitrate"),
                    tr!(
                        "Bitrate AAC para las pistas de audio. El codificador AAC de Windows suele admitir hasta 192 kbps (256/320 bajan a 192 si son rechazados).",
                        "AAC audio bitrate. Windows' built-in AAC encoder typically caps at 192 kbps (higher values fall back to 192 kbps if rejected)."
                    ),
                );
                combo(ui, "adv_aud_br", &mut c.audio_bitrate_kbps, &AUDIO_BITRATES_KBPS, |b| format!("{b} kbps"), 160.0);
                ui.end_row();
            });
            ui.add_space(8.0);
            group_title(ui, tr!("Sistema y rendimiento", "System & Performance"));
            grid("adv_sys").show(ui, |ui| {
                if cfg!(windows) {
                    label_tip(
                        ui,
                        tr!("Prioridad del proceso", "Process Priority"),
                        tr!(
                            "Aumentar la prioridad ayuda a evitar caídas de FPS en grabación cuando un juego usa el 100% de CPU; Above Normal es la opción más segura.",
                            "Raising Process Priority helps avoid encoder frame drops when a game saturates the CPU; Above Normal is safest."
                        ),
                    );
                    combo(ui, "adv_prio", &mut c.process_priority, &ProcessPriority::ALL, |p| p.label().into(), 220.0);
                    ui.end_row();
                }
                label_tip(
                    ui,
                    tr!("Vista previa en bandeja", "Tray Preview"),
                    tr!(
                        "Detiene el renderizado y reescalado de la Preview cuando la ventana está minimizada o en la bandeja del sistema para ahorrar GPU/CPU.",
                        "Pauses Preview capture readbacks and UI scaling while minimized or hidden in tray to save CPU/GPU."
                    ),
                );
                ui.checkbox(
                    &mut c.auto_disable_preview_in_tray,
                    tr!("Desactivar vista previa al minimizar / en bandeja", "Auto-disable Preview when minimized / in tray"),
                );
                ui.end_row();
                label_tip(
                    ui,
                    tr!("Diagnóstico", "Diagnostics"),
                    tr!(
                        "Registra el encoder seleccionado, los parámetros aceptados/rechazados por el driver y errores en encoder.log.",
                        "Logs selected encoder, driver-accepted/rejected settings, fallbacks, and errors to encoder.log next to settings.json."
                    ),
                );
                ui.checkbox(&mut c.encoder_log, tr!("Guardar log de errores del codificador (encoder.log)", "Log encoder diagnostics and errors (encoder.log)"));
                ui.end_row();
            });
        }
    }
}

/// The widest texture the window asks for. egui makes its font atlas as wide as the graphics card
/// allows (16384 on many): narrower, it wastes less of the rows it adds as it grows (about 1.5 MB
/// less memory). A preview wider than this is not asked for.
const MAX_TEXTURE_SIDE: usize = 4096;

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        raw_input.max_texture_side = Some(raw_input.max_texture_side.map_or(MAX_TEXTURE_SIDE, |side| side.min(MAX_TEXTURE_SIDE)));
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
        self.save_changed_settings();
        let hidden = self.hidden || preview_hidden(ctx.input(|i| i.viewport().visible()), self.last_drawn.elapsed());
        // A disabled preview makes no pictures either, except while a region is being picked on it.
        let on_clips = self.workspace == WorkspaceTab::Clips;
        let no_preview = (hidden && self.config.auto_disable_preview_in_tray) || (!self.config.preview && !self.picking_region) || on_clips;
        // Hidden whole by another window, the window is drawn but nothing of the preview shows:
        // the capture looks at each picture due, the camera and the refresh here at each pass (a
        // new screen picture, or within a second).
        // Skip expensive Win32 Z-order enumeration while minimized, hidden in tray, or on Clips.
        #[cfg(windows)]
        let covered = if hidden || !self.config.preview || on_clips {
            false
        } else {
            self.native_window.is_some_and(crate::platform::capture::covered)
        };
        #[cfg(not(windows))]
        let covered = false;
        if let Some(session) = self.active_session().or(self.preview.as_ref()) {
            session.shared.preview_hidden.store(no_preview, Ordering::Release);
            #[cfg(windows)]
            {
                session.shared.window.store(self.native_window.unwrap_or(0), Ordering::Relaxed);
                if !no_preview && !covered && (self.texture.is_some() || self.active_session().is_some()) {
                    session.refresh_preview_if_needed(preview_interval(self.config.preview_fps));
                }
            }
        }
        if let Some(camera) = &self.camera {
            camera.shared.hidden.store(no_preview || covered, Ordering::Relaxed);
            camera.shared.set_preview_interval(preview_interval(self.config.preview_fps));
            // The camera wakes the window when its next picture is due, once per pass.
            camera.shared.want_picture_at((self.camera_texture.is_some()).then_some(self.camera_due));
        }
        // When idle (no recording & no Replay Buffer) and preview is hidden/disabled/on Clips,
        // tear down idle preview & webcam capture threads so CPU/GPU drop to near zero.
        if !self.is_session_active() && no_preview {
            self.preview = None;
            self.texture = None;
            self.texture_seq = None;
            self.camera = None;
            self.camera_texture = None;
            self.camera_seq = None;
            self.camera_ended_shown = false;
        }
        // Shown again without a picture, as when the source was changed with the preview off: a
        // still source sends no new frame, so its capture starts again, which sends one.
        if self.preview_was_off && !no_preview {
            if self.preview.is_none() || self.texture.is_none() {
                self.restart_preview(ctx);
            }
            if self.camera.is_none() && self.config.camera.is_some() {
                self.restart_camera(ctx);
            }
        }
        self.preview_was_off = no_preview;
        // The meters fall only while drawn: hidden or covered, they would keep the window waking 15
        // times a second for nothing. They start again from silence when it shows (a covered
        // window is looked at again within a second).
        let meters_shown = !hidden && !covered && !on_clips;
        for input in [&self.system, &self.mic, &self.app_audio].into_iter().flatten() {
            input.shared.set_shown(meters_shown);
        }
        self.meters_shown = meters_shown;
        if !meters_shown {
            self.meters = [0.0; 3];
            self.meter_db = [[-60.0; 2]; 3];
            self.meter_peak_db = [[-60.0; 2]; 3];
            self.meter_peak_hold = [[0.0; 2]; 3];
        }
        self.show_time_in_title(ctx);
        let wait = if self.hidden { Duration::from_secs(5) } else { repaint_interval(self.timer(), &self.meters) };
        ctx.request_repaint_after(wait);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.last_drawn = Instant::now();
        let ctx = ui.ctx().clone();
        // Do not decode or render backdrop textures while hidden in tray; preview draft theme while Settings is open.
        let theme_preset = self.settings.as_ref().map_or(self.config.theme, |s| s.draft.theme);
        let glass_blur = self.settings.as_ref().map_or(self.config.glass_blur, |s| s.draft.glass_blur);
        let pal = theme::palette(theme_preset);
        if !self.hidden {
            self.bg.sync(&ctx, self.config.background_image.as_deref(), theme_preset);
        }
        let has_bg = !self.hidden && self.bg.has_texture();
        if has_bg {
            let full = ctx.content_rect();
            let bg_painter = ctx.layer_painter(egui::LayerId::background());
            self.bg.paint(&bg_painter, full, self.config.background_mode, self.config.background_dim, theme_preset);
        }
        let on_clips = self.workspace == WorkspaceTab::Clips;
        if !on_clips {
            let with_screen = self.update_texture(&ctx);
            self.update_camera_texture(&ctx, with_screen);
        }
        let clips_dir = self.config.replay_dir.as_ref().filter(|p| p.is_absolute()).unwrap_or(&self.config.output_dir).clone();
        if !self.hidden && !on_clips {
            self.clips.sync_badge_count(&ctx, &clips_dir, &self.saved_clips_session);
        }
        let clips_badge = self.clips.new_count();
        let bar_fill = if has_bg { pal.bar_tint } else { pal.void_bg };
        let area_fill = if has_bg { Color32::TRANSPARENT } else { pal.void_bg };
        let bar = egui::Frame::new()
            .fill(bar_fill)
            .stroke(Stroke::new(1.0, CARD_BORDER))
            .inner_margin(Margin::symmetric(8, 3));
        egui::Panel::top("menu").frame(bar).show_separator_line(false).show(ui, |ui| self.menu_bar(ui, frame));
        egui::Panel::bottom("status")
            .frame(bar.inner_margin(Margin::symmetric(10, 4)))
            .show_separator_line(false)
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("rail")
            .frame(egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(Margin::same(0)))
            .show_separator_line(false)
            .resizable(false)
            .exact_size(RAIL_PANEL_WIDTH)
            .show(ui, |ui| self.left_rail(ui, &ctx, clips_badge, has_bg, pal));
        if on_clips {
            let replay_active = self.is_replaying();
            let replay_stats = self
                .active_session()
                .filter(|_| replay_active)
                .map(|s| &s.shared.outputs)
                .or(self.kept_replay.as_ref().map(|k| &k.outputs))
                .and_then(|o| o.lock().ok().and_then(|guard| guard.replay_stats()));
            let save_hotkey = self.config.hotkeys.save_replay.as_deref().map(str::to_owned);
            let toast_cfg = self.config.toast.clone();
            let bg_mode = self.config.background_mode;
            let replay_seconds = self.config.replay_seconds;
            let replay_max_ram_mb = self.config.replay_max_ram_mb;
            let clips_action = egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(area_fill).inner_margin(Margin::same(0)))
                .show(ui, |ui| {
                    self.clips.ui(
                        ui,
                        &ctx,
                        &clips_dir,
                        save_hotkey.as_deref(),
                        &mut self.config.favorite_clips,
                        &self.saved_clips_session,
                        replay_stats,
                        replay_active,
                        replay_seconds,
                        replay_max_ram_mb,
                        &self.bg,
                        bg_mode,
                        has_bg,
                        theme_preset,
                        glass_blur,
                    )
                })
                .inner;
            match clips_action {
                ClipsAction::None => {}
                ClipsAction::OpenReplaySettings => {
                    self.refresh_devices();
                    self.settings = Some(SettingsDialog {
                        draft: self.config.clone(),
                        page: SettingsPage::ReplayBuffer,
                        capturing: None,
                    });
                    self.sync_hotkeys();
                }
                ClipsAction::FavoritesChanged => {
                    crate::platform::sys::sync_favorite_locks(&self.config.favorite_clips);
                    let _ = self.config.save();
                }
                ClipsAction::ClipSaved { path, replaced } => {
                    crate::platform::sys::sync_favorite_locks(&self.config.favorite_clips);
                    self.saved_clips_session.insert(path.clone());
                    let short = path.file_name().and_then(|n| n.to_str()).unwrap_or("clip.mp4");
                    let title = if replaced { tr!("Clip recortado", "Clip trimmed") } else { tr!("Copia guardada", "Trimmed copy saved") };
                    if toast_cfg.enabled && toast_cfg.on_replay {
                        let toast_path = path.clone();
                        std::thread::spawn(move || {
                            let short_bg = toast_path.file_name().and_then(|n| n.to_str()).unwrap_or("clip.mp4");
                            dispatch_toast(&toast_cfg, theme_preset, title, short_bg, false, Some(&toast_path), false);
                        });
                    }
                    self.set_status(format!("{title}: {short}"), Some(path), false);
                }
                ClipsAction::ClipFailed { error } => {
                    crate::platform::sys::sync_favorite_locks(&self.config.favorite_clips);
                    if toast_cfg.enabled && toast_cfg.on_error {
                        dispatch_toast(&toast_cfg, theme_preset, tr!("Error al recortar", "Trim failed"), &error, true, None, false);
                    }
                    self.set_status(error, None, true);
                }
            }
        } else {
            egui::Panel::bottom("docks")
                .frame(egui::Frame::new().fill(area_fill).inner_margin(Margin::symmetric(8, 6)))
                .show_separator_line(false)
                .resizable(false)
                .exact_size(DOCK_HEIGHT)
                .show(ui, |ui| self.docks(ui));
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(area_fill).inner_margin(Margin::symmetric(8, 4)))
                .show(ui, |ui| self.preview_area(ui));
        }
        self.settings_dialog(&ctx, frame);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        #[cfg(windows)]
        crate::platform::sys::stop_show_requests();
        if self.window_place.is_some() {
            self.config.window = self.window_place;
        }
        // Saved first, in case finishing the recording hangs.
        let _ = self.config.save();
        if let Some(path) = finish_on_exit(std::mem::replace(&mut self.rec, RecState::Idle)) {
            self.config.recording_finished(&path);
            let _ = self.config.save();
        }
        for job in self.jobs.drain(..) {
            let _ = job.join();
        }
        // The rest is repaired at the next start.
        if let Some(Ok((path, result))) = self.repairing.take().map(JoinHandle::join) {
            self.recording_repaired(path, result);
        }
    }
}

/// "01:02:03".
fn clock(time: Duration) -> String {
    let secs = time.as_secs();
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn saved(text: String, file: PathBuf) -> Status {
    Status { text, file: Some(file), error: false }
}

fn failed(text: String) -> Status {
    Status { text, file: None, error: true }
}

/// Never leaves the MP4 half-written when the app closes mid-recording or mid-save. Returns the
/// recording if it was finished whole.
fn finish_on_exit(rec: RecState) -> Option<PathBuf> {
    match rec {
        RecState::Active { session, mixer, .. } => {
            drop(mixer);
            let (encoder, _) = session.stop();
            encoder?.finish()?.finish().ok()
        }
        // The saving thread owns the MP4 until it sends its result. Exiting on a separate
        // UI deadline could cut it short while the encoder or writer is still finishing.
        RecState::Saving(rx) => rx.recv().ok()?.ok(),
        RecState::Idle => None,
    }
}

impl DiskMeter {
    /// `dir`: the recordings' folder while recording, None otherwise.
    fn update(&mut self, dir: Option<&Path>) {
        let Some(dir) = dir else { return *self = Self::default() };
        if let Some(answer) = &self.asked {
            match answer.try_recv() {
                Ok(free) => self.free = free,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
            self.asked = None;
        }
        if self.checked.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) {
            return;
        }
        self.checked = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        self.asked = Some(rx);
        let dir = dir.to_owned();
        thread::spawn(move || tx.send(crate::platform::sys::free_space(&dir)));
    }
}

/// A file or disk size as the system's file manager shows it: 1024-based, with a decimal only
/// below 10, so a recording of a still screen does not read 0 MB for its first seconds.
fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / (1u64 << 20) as f64;
    let gb = mb / 1024.0;
    if gb >= 1024.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

impl CpuMeter {
    fn update(&mut self) {
        let now = Instant::now();
        if self.last.is_some_and(|(at, _)| now.duration_since(at) < Duration::from_secs(1)) {
            return;
        }
        let Some(cpu) = crate::platform::sys::process_cpu_time() else { return };
        if let Some((at, before)) = self.last {
            let cores = thread::available_parallelism().map_or(1, |n| n.get()) as f64;
            let wall = now.duration_since(at).as_secs_f64() * 1e7; // 100 ns units
            self.percent = (cpu.saturating_sub(before)) as f64 / wall / cores * 100.0;
        }
        self.last = Some((now, cpu));
    }
}

/// Whether the window is not shown, so the capture need not make preview pictures. Windows says
/// when the window is minimized (`visible`); Wayland never does, but there the compositor stops
/// asking for frames, so the window is not drawn. A shown window draws at least once a second
/// (`repaint_interval`).
fn preview_hidden(visible: Option<bool>, since_drawn: Duration) -> bool {
    visible == Some(false) || since_drawn > Duration::from_secs(3)
}

/// How soon to draw again. Meters move at 15 fps while there is sound. The recording timer, at
/// `timer` and counting, shows whole seconds: the window wakes just after the next one begins (if
/// the recording is a little behind then, it wakes again just after, so no second is skipped).
/// Otherwise only the CPU figure changes, once a second (an input that starts to make sound wakes
/// it at once, hotkeys and the tray wake it, and the preview and camera wake it for new pictures).
fn repaint_interval(timer: Option<Duration>, meters: &[f32]) -> Duration {
    if meters.iter().any(|m| *m > METER_FLOOR) {
        METER_FRAME
    } else if let Some(timer) = timer {
        Duration::from_secs(1) - Duration::from_nanos(timer.subsec_nanos().into()) + TIMER_LATE
    } else {
        Duration::from_secs(1)
    }
}

/// How long after the timer's next second the window wakes, so that the recording has reached it.
const TIMER_LATE: Duration = Duration::from_millis(20);

/// A camera picture as egui draws it, made in one go.
fn camera_image(frame: &CameraFrame) -> egui::ColorImage {
    let pixels = frame.bgra.as_chunks::<4>().0.iter().map(|&[b, g, r, a]| Color32::from_rgba_unmultiplied(r, g, b, a)).collect();
    egui::ColorImage::new([frame.width as usize, frame.height as usize], pixels)
}

/// How early a camera picture may go on screen: the window is woken for it at about the time due.
const CAMERA_EARLY: Duration = Duration::from_millis(4);

/// When the camera's next picture is due if one goes on screen `now`, or `None` if it waits
/// until `due` (`None`: none is on screen yet). A camera picture goes with each new picture of the
/// screen, which come at most at the preview's rate: the two share one pass of the window instead
/// of one each. Its own clock then waits half an interval more than one, so that it only comes due
/// while the screen sends no pictures (a still screen sends none).
fn camera_picture_now(due: Option<Instant>, now: Instant, with_screen: bool, interval: Duration) -> Option<Instant> {
    let Some(due) = due else { return Some(now + interval) };
    if with_screen {
        return Some(now + interval + interval / 2);
    }
    (now + CAMERA_EARLY >= due).then(|| next_camera_due(due, now, interval))
}

/// When the camera's picture after one shown `now` is due, one `interval` after the one that was
/// `due`, so that a late one does not lower the rate; after more than an interval late it starts
/// again from `now` instead of catching up.
fn next_camera_due(due: Instant, now: Instant, interval: Duration) -> Instant {
    if now < due + interval { due + interval } else { now + interval }
}

/// The time between two preview pictures.
fn preview_interval(fps: u32) -> Duration {
    Duration::from_secs(1) / fps.max(1)
}

/// A file in `dir` named after the current time (after `prefix`): never one that exists or was
/// named before this run, since two saves can come in the same second and files are written
/// in the background.
fn new_output(dir: &Path, prefix: Option<&str>, ext: &str, named: &mut HashSet<PathBuf>) -> PathBuf {
    let time = time_stamp(crate::platform::sys::local_time());
    let stem = prefix.map_or_else(|| time.clone(), |p| format!("{p} {time}"));
    unused_name(dir, &stem, ext, named)
}

fn new_output_joined(dir: &Path, prefix: Option<&str>, ext: &str, named: &mut HashSet<PathBuf>) -> PathBuf {
    let time = time_stamp(crate::platform::sys::local_time());
    let stem = prefix.map_or_else(|| time.clone(), |p| {
        if p.ends_with('_') || p.ends_with('-') || p.ends_with(' ') {
            format!("{p}{time}")
        } else {
            format!("{p} {time}")
        }
    });
    unused_name(dir, &stem, ext, named)
}

/// A local time (year, month, day, hour, minute, second) as file names show it:
/// `2026-10-18 17-43-13`.
fn time_stamp([year, month, day, hour, minute, second]: [u32; 6]) -> String {
    format!("{year:04}-{month:02}-{day:02} {hour:02}-{minute:02}-{second:02}")
}

/// `dir/stem.ext`, or `dir/stem (2).ext` and so on if that is taken.
fn unused_name(dir: &Path, stem: &str, ext: &str, named: &mut HashSet<PathBuf>) -> PathBuf {
    let path = (1..)
        .map(|n| dir.join(if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") }))
        .find(|p| !named.contains(p) && !p.exists())
        .expect("an unused name");
    named.insert(path.clone());
    path
}

/// A typed recording path that is empty or relative would put recordings wherever Obs Lite was
/// started from: the previous folder is kept instead.
fn typed_output_dir(typed: PathBuf, previous: &Path) -> PathBuf {
    // Windows makes "D:\Videos " as "D:\Videos", and then finds nothing to save in under that name.
    let typed = match typed.to_str() {
        Some(text) if cfg!(windows) => PathBuf::from(text.trim()),
        _ => typed,
    };
    if typed.is_absolute() { typed } else { previous.to_owned() }
}

/// The volume sliders' handle, a little smaller than egui's (9.6 at this height).
const VOLUME_HANDLE_RADIUS: f32 = 7.0;

/// A mixer volume slider `width` wide: 100 % in the middle, up to +12 dB for a quiet source, with
/// a mark at 100 %. Drawn here rather than with egui's slider, which jumps to any click: this one
/// moves only when dragged by its handle, so a stray click changes nothing, and a double click
/// goes back to 100 %. Only the handle lights up, under the pointer or dragged; the cursor stays
/// the same. With focus (Tab) the arrow keys step it. Whether it changed.
fn volume_slider(ui: &mut egui::Ui, volume: &mut f32, muted: bool, width: f32) -> bool {
    const STEP: f32 = 0.05;
    let old = *volume;
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, ui.spacing().interact_size.y), egui::Sense::click_and_drag());
    let radius = VOLUME_HANDLE_RADIUS;
    let track = rect.left() + radius..=rect.right() - radius;
    let handle_x = |v: f32| egui::remap_clamp(v, 0.0..=MAX_VOLUME, track.clone());

    // Where the handle was taken, from its center, kept for the drag; none if taken beside it.
    let grab_id = response.id.with("grab");
    if response.drag_started() {
        let offset = ui.input(|i| i.pointer.press_origin()).map(|p| p.x - handle_x(old)).filter(|o| o.abs() <= radius + 2.0);
        ui.data_mut(|d| d.insert_temp(grab_id, offset));
    }
    let grab = ui.data(|d| d.get_temp::<Option<f32>>(grab_id)).flatten().filter(|_| response.dragged());
    if let (Some(offset), Some(p)) = (grab, response.interact_pointer_pos()) {
        *volume = egui::remap_clamp(p.x - offset, track.clone(), 0.0..=MAX_VOLUME);
    }
    if response.drag_stopped() {
        ui.data_mut(|d| d.remove::<Option<f32>>(grab_id));
    }
    if response.double_clicked() {
        *volume = 1.0;
    }
    if response.has_focus() {
        // The arrows step the volume instead of moving the focus.
        let filter = egui::EventFilter { horizontal_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(response.id, filter));
        let steps = ui.input(|i| i.num_presses(egui::Key::ArrowRight) as f32 - i.num_presses(egui::Key::ArrowLeft) as f32);
        if steps != 0.0 {
            // On whole steps, so that 100 % stays exactly 100 %.
            *volume = ((*volume / STEP).round() + steps).clamp(0.0, MAX_VOLUME / STEP) * STEP;
        }
    }
    if *volume != old {
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(*volume), ""));

    let x = handle_x(*volume);
    let on_handle = response.hover_pos().is_some_and(|p| (p.x - x).abs() <= radius + 2.0);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let corner = ui.visuals().widgets.inactive.corner_radius;
        let y = rect.center().y;
        // The mark first, so it shows above and below the rail and the handle covers it.
        painter.line_segment([pos2(rect.center().x, y - radius), pos2(rect.center().x, y + radius)], Stroke::new(1.5, TEXT_MUTED));
        let rail_radius = ui.spacing().slider_rail_height / 2.0;
        let rail = Rect::from_min_max(pos2(rect.left(), y - rail_radius), pos2(rect.right(), y + rail_radius));
        painter.rect_filled(rail, corner, GREY7);
        painter.rect_filled(Rect::from_min_max(rail.min, pos2(x, rail.max.y)), corner, if muted { GREY3 } else { ui.visuals().hyperlink_color });
        let lit = grab.is_some() || on_handle || response.has_focus();
        let (fill, stroke, grow) = if lit { (GREY6, Stroke::new(1.5, Color32::WHITE), 1.0) } else { (GREY7, Stroke::new(1.0, TEXT_LIGHT), 0.0) };
        painter.circle(pos2(x, y), radius + grow, fill, stroke);
    }
    *volume != old
}

/// Slider position (0..MAX_VOLUME) to linear gain; squared for a more natural loudness curve.
fn channel_gain(volume: f32, muted: bool) -> f32 {
    if muted { 0.0 } else { volume * volume }
}

/// The saved source: the one with the saved name, or else the only window of the same
/// application, as a window's title changes (Discord's shows the channel). With several, which
/// one was meant is not known. Store apps (ApplicationFrameHost.exe) and folders (explorer.exe)
/// share their executable with unrelated windows, so they need the same name.
fn saved_source<'a>(sources: &'a [Source], label: &str) -> Option<&'a Source> {
    let display = |s: &&Source| matches!(s.id, SourceId::Monitor(_)) && same_display(&s.label, label);
    sources.iter().find(|s| s.label == label).or_else(|| sources.iter().find(display)).or_else(|| {
        let app = window_app(label).filter(|app| !["ApplicationFrameHost.exe", "explorer.exe"].iter().any(|h| app.eq_ignore_ascii_case(h)))?;
        let mut same = sources
            .iter()
            .filter(|s| matches!(s.id, SourceId::Window(_)) && window_app(&s.label).is_some_and(|a| a.eq_ignore_ascii_case(app)));
        let only = same.next()?;
        same.next().is_none().then_some(only)
    })
}

/// Whether two names are of the same display.
fn same_display(a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (display_name(a), display_name(b)) else { return false };
    // On Linux the monitor's name is its connector's (HDMI-1), which no other has; the number
    // changes with the main monitor.
    a == b || (cfg!(target_os = "linux") && !a.1.is_empty() && a.1 == b.1)
}

/// A display's number and its monitor's name, from "Display 1 (1920×1080) DELL": without the word,
/// which is another in each language, and the size, which another resolution or a rotation changes.
fn display_name(label: &str) -> Option<(&str, &str)> {
    // Chinese has brackets of its own, without the space. A monitor's own name may have some too.
    let (number, rest) = label.split_once(['(', '（'])?;
    let number = number.trim_end();
    let digits = &number[number.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
    (!digits.is_empty()).then_some((digits, rest.split_once([')', '）'])?.1.trim_start()))
}

/// The executable at the end of a window's name ("title — app.exe"); the title may contain " — ".
fn window_app(label: &str) -> Option<&str> {
    label.rsplit_once(" — ").map(|(_, app)| app).filter(|app| !app.is_empty())
}

/// `id` if it is one of `devices`.
fn connected<'a>(id: &'a Option<String>, devices: &[Device]) -> Option<&'a str> {
    id.as_deref().filter(|id| devices.iter().any(|d| d.id == *id))
}

/// Desktop audio leaves out the application captured on its own (`app`), which it would
/// otherwise repeat. Leaving a process out is not tied to an output device, so with a chosen
/// one (`system_device`) desktop audio stays that device's whole output.
fn system_kind(app: Option<InputKind>, system_device: Option<&str>) -> InputKind {
    match (app, system_device) {
        (Some(InputKind::Application(pid)), None) => InputKind::SystemExcept(pid),
        _ => InputKind::System,
    }
}

/// Where `region` of a `source`-sized image falls on the preview `canvas`.
fn region_rect(region: Region, canvas: Rect, source: (u32, u32)) -> Rect {
    let scale = vec2(canvas.width() / source.0 as f32, canvas.height() / source.1 as f32);
    let min = canvas.min + vec2(region.x as f32, region.y as f32) * scale;
    Rect::from_min_size(min, vec2(region.width as f32, region.height as f32) * scale)
}

/// The region a drag over the preview picked; one too short for a region (a mis-click) leaves
/// `previous` as it was.
fn picked_region(previous: Option<Region>, selection: Rect, canvas: Rect, source: (u32, u32)) -> Option<Region> {
    region_from_rect(selection, canvas, source).or(previous)
}

/// The source region under `selection` on the preview `canvas`.
fn region_from_rect(selection: Rect, canvas: Rect, source: (u32, u32)) -> Option<Region> {
    let scale = vec2(source.0 as f32 / canvas.width(), source.1 as f32 / canvas.height());
    let min = (selection.min - canvas.min) * scale;
    let size = selection.size() * scale;
    let px = |v: f32| v.round().max(0.0) as u32;
    Region { x: px(min.x), y: px(min.y), width: px(size.x), height: px(size.y) }.fit(source)
}

/// Dims the preview outside `inner` and outlines it.
fn outline_region(painter: &egui::Painter, canvas: Rect, inner: Rect) {
    let shade = Color32::from_black_alpha(140);
    for part in [
        Rect::from_min_max(canvas.min, pos2(canvas.max.x, inner.min.y)),
        Rect::from_min_max(pos2(canvas.min.x, inner.max.y), canvas.max),
        Rect::from_min_max(pos2(canvas.min.x, inner.min.y), pos2(inner.min.x, inner.max.y)),
        Rect::from_min_max(pos2(inner.max.x, inner.min.y), pos2(canvas.max.x, inner.max.y)),
    ] {
        if part.is_positive() {
            painter.rect_filled(part, 0.0, shade);
        }
    }
    painter.rect_stroke(inner, 0.0, Stroke::new(1.5, PRIMARY_LIGHT), egui::StrokeKind::Inside);
}

/// Draws the webcam onto an RGBA screenshot where the recording would show it.
fn paste_camera(rgba: &mut [u8], width: u32, height: u32, frame: &CameraFrame, place: Place) {
    let (x, y, w, h) = camera::overlay_rect((width, height), (frame.width, frame.height), place);
    let scaled = camera::resize(&frame.bgra, (frame.width, frame.height), (w, h));
    // The overlay is at least 2×2: on a picture 1 pixel wide or high it is cut to the picture.
    let (cols, rows) = (w.min(width.saturating_sub(x)) as usize, h.min(height.saturating_sub(y)) as usize);
    if cols == 0 {
        return;
    }
    for (row, src) in scaled.chunks(w as usize * 4).enumerate().take(rows) {
        let start = ((y as usize + row) * width as usize + x as usize) * 4;
        for (dst, &[b, g, r, a]) in rgba[start..start + cols * 4].as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            *dst = [r, g, b, a];
        }
    }
}

/// A spatial smoked glass dock card with rounded top header band and crisp specular rim.
fn dock(
    ui: &mut egui::Ui,
    title: &str,
    size: Vec2,
    translucent: bool,
    blur: Option<(egui::TextureId, Rect)>,
    pal: ThemePalette,
    content: impl FnOnce(&mut egui::Ui),
) {
    let body_fill = if translucent { pal.card_tint } else { pal.card_solid };
    let head_fill = if translucent { pal.card_head_tint } else { pal.card_head_solid };
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
        let panel_rect = Rect::from_min_size(ui.next_widget_position(), size);
        theme::paint_glass_panel(ui.painter(), panel_rect, CornerRadius::same(CARD_RADIUS), body_fill, CARD_BORDER, blur, true);
        egui::Frame::new().corner_radius(CARD_RADIUS).show(ui, |ui| {
            ui.set_min_size(size);
            ui.set_max_width(size.x);
            egui::Frame::new()
                .fill(head_fill)
                .corner_radius(CornerRadius { nw: CARD_RADIUS, ne: CARD_RADIUS, sw: 0, se: 0 })
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(title_text(ui, title, 13.0));
                });
            let head_bottom = ui.cursor().top();
            ui.painter().line_segment(
                [pos2(panel_rect.left() + 1.0, head_bottom), pos2(panel_rect.right() - 1.0, head_bottom)],
                Stroke::new(1.0, WELL_BORDER),
            );
            egui::Frame::new().inner_margin(Margin::symmetric(9, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(ui.available_height());
                content(ui);
            });
        });
    });
}

/// A row of the Sources list: what it is, as an icon and text. `menu`: a click opens its options.
fn list_row(ui: &mut egui::Ui, icon: Icon, text: &str, menu: bool, pal: ThemePalette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 29.0), Sense::click());
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    let fill = if open {
        pal.accent
    } else if menu && response.hovered() {
        pal.row_hover
    } else {
        pal.row
    };
    let border = if open { pal.accent_light } else if menu && response.hovered() { CARD_BORDER_HOVER } else { CARD_BORDER };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), fill);
    painter.rect_stroke(rect, CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.0, border), egui::StrokeKind::Inside);
    let icon_at = pos2(rect.left() + 17.0, rect.center().y);
    paint_icon(painter, icon, icon_at, 6.0, pal.text_main);
    let left = rect.left() + 32.0;
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), FontId::proportional(13.5), Color32::WHITE);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.right() - 8.0 - left);
    let galley = painter.layout_job(job);
    let top = rect.center().y - galley.size().y / 2.0;
    painter.galley(pos2(left, top), galley, Color32::WHITE);
    if menu {
        response.on_hover_text(format!("{text}\n{}", tr!("Haz clic para ver sus opciones", "Click for its options")))
    } else {
        response.on_hover_text(text)
    }
}

/// The options of a row of the Sources list, opened by a click or a right-click where it was clicked.
fn row_menu(row: &egui::Response, content: impl FnOnce(&mut egui::Ui)) {
    let open = (row.clicked() || row.secondary_clicked()).then_some(egui::SetOpenCommand::Bool(true));
    egui::Popup::context_menu(row).open_memory(open).show(content);
}

/// A text that does something when clicked, such as a link: it shows the pointing hand, as links
/// do, not the I-beam of a text that can be selected.
fn clickable_text(ui: &mut egui::Ui, label: egui::Label) -> egui::Response {
    ui.add(label.selectable(false).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn group_title(ui: &mut egui::Ui, title: &str) {
    ui.label(title_text(ui, title, 14.0));
    ui.add_space(4.0);
}

/// A title, in the semibold title font once the fonts are loaded.
/// Circular `!` info badge showing a tooltip explaining a feature on hover.
fn info_badge(ui: &mut egui::Ui, tip: &str) {
    let (rect, response) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
    let hovered = response.hovered();
    let stroke_color = if hovered { PRIMARY_LIGHT } else { TEXT_MUTED };
    let text_color = if hovered { TEXT_LIGHT } else { TEXT_MUTED };
    let p = ui.painter();
    p.circle_stroke(rect.center(), 6.5, Stroke::new(1.1, stroke_color));
    p.text(rect.center(), Align2::CENTER_CENTER, "!", FontId::proportional(10.5), text_color);
    response.on_hover_text(tip);
}

fn title_text(ui: &egui::Ui, text: &str, size: f32) -> RichText {
    let family = egui::FontFamily::Name(TITLE_FONT.into());
    let loaded = ui.ctx().fonts(|f| f.definitions().families.contains_key(&family));
    RichText::new(text).family(if loaded { family } else { egui::FontFamily::Proportional }).size(size).color(Color32::WHITE)
}

/// OBS-style stereo volume meter: dual L/R bars with colour zones, peak hold, and dB scale.
fn meter(ui: &mut egui::Ui, db: [f32; 2], peak_db: [f32; 2], muted: bool) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
    let bars_top = rect.top();
    let bar_h = 4.0;
    let gap = 1.0;
    let bars_bottom = bars_top + bar_h * 2.0 + gap;
    let painter = ui.painter();
    let x_of = |db: f32| rect.left() + width * ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let zones = if muted {
        [
            (-60.0, -20.0, GREY4, GREY1),
            (-20.0, -9.0, GREY4, GREY1),
            (-9.0, 0.0, GREY4, GREY1),
        ]
    } else {
        [
            (-60.0, -20.0, GREEN_DIM, GREEN),
            (-20.0, -9.0, YELLOW_DIM, YELLOW),
            (-9.0, 0.0, RED_DIM, RED),
        ]
    };
    for ch in 0..2 {
        let y0 = bars_top + ch as f32 * (bar_h + gap);
        let bar = Rect::from_min_size(pos2(rect.left(), y0), vec2(width, bar_h));
        let level = x_of(db[ch]);
        for (from, to, dim, lit) in zones {
            let zone = Rect::from_x_y_ranges(x_of(from)..=x_of(to), bar.y_range());
            painter.rect_filled(zone, CornerRadius::same(2), dim);
            if level > zone.left() {
                painter.rect_filled(Rect::from_x_y_ranges(zone.left()..=level.min(zone.right()), bar.y_range()), CornerRadius::same(2), lit);
            }
        }
        if !muted && peak_db[ch] > -60.0 && bar.width() >= 2.0 {
            let px = x_of(peak_db[ch]).clamp(bar.left() + 1.0, bar.right() - 1.0);
            let peak_color = if peak_db[ch] >= -9.0 {
                RED
            } else if peak_db[ch] >= -20.0 {
                YELLOW
            } else {
                GREEN
            };
            painter.line_segment([pos2(px, bar.top()), pos2(px, bar.bottom())], Stroke::new(2.0, peak_color));
        }
    }
    for tick in [-60, -50, -40, -30, -20, -10, 0] {
        let x = x_of(tick as f32);
        painter.line_segment([pos2(x, bars_bottom + 1.0), pos2(x, bars_bottom + 3.0)], Stroke::new(1.0, GREY1));
        let align = match tick {
            -60 => Align2::LEFT_TOP,
            0 => Align2::RIGHT_TOP,
            _ => Align2::CENTER_TOP,
        };
        painter.text(pos2(x, bars_bottom + 3.0), align, tick.to_string(), FontId::proportional(9.0), TEXT_MUTED);
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Record,
    Stop,
    Pause,
    Play,
    Save,
    Check,
    Display,
    Window,
    Camera,
    Speaker,
}

/// Draws an icon centred on `c`; drawn with shapes because the bundled fonts lack these glyphs.
fn paint_icon(painter: &egui::Painter, icon: Icon, c: egui::Pos2, s: f32, color: Color32) {
    match icon {
        Icon::Record => {
            painter.circle_filled(c, s * 0.8, color);
        }
        Icon::Pause => {
            let bar = vec2(s * 0.55, s * 1.8);
            painter.rect_filled(Rect::from_center_size(c - vec2(s * 0.45, 0.0), bar), 1.0, color);
            painter.rect_filled(Rect::from_center_size(c + vec2(s * 0.45, 0.0), bar), 1.0, color);
        }
        Icon::Play => {
            let pts = vec![c + vec2(-s * 0.7, -s), c + vec2(-s * 0.7, s), c + vec2(s, 0.0)];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Stop => {
            painter.rect_filled(pixel_rect(painter, c, s, [-0.8, -0.8, 0.8, 0.8]), 1.0, color);
        }
        Icon::Check => {
            let pts = vec![c + vec2(-s * 0.8, 0.0), c + vec2(-s * 0.25, s * 0.6), c + vec2(s * 0.85, -s * 0.65)];
            painter.add(egui::Shape::line(pts, Stroke::new(1.8, color)));
        }
        // A screen on a stand. These icons are drawn on whole pixels, so their thin lines are sharp.
        Icon::Display => {
            let screen = pixel_rect(painter, c, s, [-1.0, -0.85, 1.0, 0.5]);
            painter.rect_stroke(screen, 1.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
            painter.rect_filled(pixel_rect(painter, c, s, [-0.17, 0.5, 0.17, 0.85]), 0.0, color);
            painter.rect_filled(pixel_rect(painter, c, s, [-0.5, 0.85, 0.5, 1.0]), 0.0, color);
        }
        // A window with its title bar.
        Icon::Window => {
            let window = pixel_rect(painter, c, s, [-1.0, -0.85, 1.0, 0.85]);
            painter.rect_stroke(window, 1.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
            let bar = pixel_rect(painter, c, s, [-1.0, -0.85, 1.0, -0.35]);
            painter.rect_filled(bar, CornerRadius { nw: 1, ne: 1, sw: 0, se: 0 }, color);
        }
        // A video camera: its body and lens.
        Icon::Camera => {
            let body = pixel_rect(painter, c, s, [-1.0, -0.67, 0.34, 0.67]);
            painter.rect_filled(body, 1.0, color);
            let lens = vec![c + vec2(s * 0.5, -s * 0.05), c + vec2(s, -s * 0.6), c + vec2(s, s * 0.6), c + vec2(s * 0.5, s * 0.05)];
            painter.add(egui::Shape::convex_polygon(lens, color, Stroke::NONE));
        }
        // A speaker and a sound wave.
        Icon::Speaker => {
            painter.rect_filled(Rect::from_min_max(c + vec2(-s, -s * 0.35), c + vec2(-s * 0.45, s * 0.35)), 0.5, color);
            let cone = vec![c + vec2(-s * 0.5, -s * 0.35), c + vec2(s * 0.15, -s * 0.9), c + vec2(s * 0.15, s * 0.9), c + vec2(-s * 0.5, s * 0.35)];
            painter.add(egui::Shape::convex_polygon(cone, color, Stroke::NONE));
            let arc: Vec<egui::Pos2> = (0..=8)
                .map(|i| {
                    let a = -0.8 + 1.6 * i as f32 / 8.0;
                    c + vec2(s * 0.15 + a.cos() * s * 0.75, a.sin() * s * 0.75)
                })
                .collect();
            painter.add(egui::Shape::line(arc, Stroke::new(1.2, color)));
        }
        Icon::Save => {
            // A downward arrow onto a tray.
            let stroke = Stroke::new(1.6, color);
            painter.line_segment([c + vec2(0.0, -s), c + vec2(0.0, s * 0.35)], stroke);
            let head = vec![c + vec2(-s * 0.55, -s * 0.05), c + vec2(s * 0.55, -s * 0.05), c + vec2(0.0, s * 0.55)];
            painter.add(egui::Shape::convex_polygon(head, color, Stroke::NONE));
            painter.line_segment([c + vec2(-s, s), c + vec2(s, s)], stroke);
        }
    }
}

/// The rectangle of `[left, top, right, bottom]`, in units of `s` around `c`, on whole pixels.
fn pixel_rect(painter: &egui::Painter, c: egui::Pos2, s: f32, [left, top, right, bottom]: [f32; 4]) -> Rect {
    let ppp = painter.pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let (x, y) = (snap(c.x), snap(c.y));
    Rect::from_min_max(pos2(x + snap(left * s), y + snap(top * s)), pos2(x + snap(right * s), y + snap(bottom * s)))
}

/// A button of `size` with a drawn icon before its text, the two centred together.
fn icon_text_button(ui: &mut egui::Ui, icon: Icon, color: Color32, text: RichText, fill: Option<Color32>, size: Vec2) -> egui::Response {
    let id = egui::IdSalt::new("icon");
    let mut button = Button::new((egui::Atom::custom(id, vec2(10.0, 10.0)), text)).min_size(size).gap(7.0);
    if let Some(fill) = fill {
        button = button.fill(fill);
    }
    let response = button.atom_ui(ui);
    if let Some(rect) = response.rect(id) {
        let color = if ui.is_enabled() { color } else { TEXT_MUTED };
        paint_icon(ui.painter(), icon, rect.center(), 5.0, color);
    }
    response.response
}

#[derive(Clone, Copy)]
enum RailIcon {
    Studio,
    Clips,
    Screenshot,
    Folder,
    Settings,
}

fn rail_icon_button(ui: &mut egui::Ui, icon: RailIcon, active: bool, badge: usize, pal: ThemePalette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::click());
    let bg = if active {
        pal.accent_soft
    } else if resp.hovered() {
        PILL_BTN_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let p = ui.painter();
    p.circle_filled(rect.center(), 18.0, bg);
    if active {
        p.circle_stroke(rect.center(), 18.0, Stroke::new(1.2, pal.accent));
    }
    let fg = if active || resp.hovered() { pal.text_main } else { pal.text_sub };
    paint_rail_icon(p, icon, rect.center(), 7.5, fg);
    if badge > 0 {
        let label = if badge > 99 { "99+".to_owned() } else { badge.to_string() };
        let pill_w = if badge > 9 { 18.0 } else { 14.0 };
        let pill = Rect::from_center_size(pos2(rect.right() - 6.0, rect.top() + 7.0), vec2(pill_w, 14.0));
        p.rect_filled(pill, CornerRadius::same(7), RED);
        p.text(pill.center(), Align2::CENTER_CENTER, label, FontId::proportional(9.5), Color32::WHITE);
    }
    resp
}

fn paint_rail_icon(p: &egui::Painter, icon: RailIcon, c: egui::Pos2, s: f32, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    match icon {
        RailIcon::Studio => {
            let screen = Rect::from_min_max(c + vec2(-s, -s * 0.78), c + vec2(s, s * 0.45));
            p.rect_stroke(screen, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            p.line_segment([c + vec2(0.0, s * 0.45), c + vec2(0.0, s * 0.85)], stroke);
            p.line_segment([c + vec2(-s * 0.5, s * 0.85), c + vec2(s * 0.5, s * 0.85)], stroke);
            p.circle_filled(c + vec2(0.0, -s * 0.16), s * 0.22, color);
        }
        RailIcon::Clips => {
            let frame = Rect::from_min_max(c + vec2(-s * 0.95, -s * 0.75), c + vec2(s * 0.95, s * 0.75));
            p.rect_stroke(frame, CornerRadius::same(3), stroke, egui::StrokeKind::Inside);
            let tri = vec![c + vec2(-s * 0.25, -s * 0.35), c + vec2(s * 0.38, 0.0), c + vec2(-s * 0.25, s * 0.35)];
            p.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
        RailIcon::Screenshot => {
            let body = Rect::from_min_max(c + vec2(-s * 0.95, -s * 0.52), c + vec2(s * 0.95, s * 0.72));
            p.rect_stroke(body, CornerRadius::same(3), stroke, egui::StrokeKind::Inside);
            let bump = Rect::from_min_max(c + vec2(-s * 0.42, -s * 0.82), c + vec2(s * 0.42, -s * 0.52));
            p.rect_filled(bump, CornerRadius::same(1), color);
            p.circle_stroke(c + vec2(0.0, s * 0.10), s * 0.33, stroke);
        }
        RailIcon::Folder => {
            let tab = Rect::from_min_max(c + vec2(-s * 0.9, -s * 0.72), c + vec2(-s * 0.1, -s * 0.42));
            p.rect_filled(tab, CornerRadius::same(2), color);
            let body = Rect::from_min_max(c + vec2(-s * 0.95, -s * 0.45), c + vec2(s * 0.95, s * 0.72));
            p.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
        }
        RailIcon::Settings => {
            p.circle_stroke(c, s * 0.52, stroke);
            p.circle_filled(c, s * 0.18, color);
            for k in 0..6 {
                let a = (k as f32) * (std::f32::consts::TAU / 6.0);
                let p0 = c + vec2(a.cos() * s * 0.56, a.sin() * s * 0.56);
                let p1 = c + vec2(a.cos() * s * 0.92, a.sin() * s * 0.92);
                p.line_segment([p0, p1], Stroke::new(1.8, color));
            }
        }
    }
}

fn capture_visibility_pill(
    ui: &mut egui::Ui,
    hidden: bool,
    label: &str,
    fill: Color32,
    stroke: Stroke,
    fg: Color32,
) -> egui::Response {
    let font = FontId::proportional(11.5);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
    let desired = vec2(24.0 + galley.size().x + 12.0, 20.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let bg = if resp.hovered() && hidden { PILL_BTN_HOVER } else { fill };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(10), bg);
    p.rect_stroke(rect, CornerRadius::same(10), stroke, egui::StrokeKind::Inside);
    let icon_c = pos2(rect.left() + 12.0, rect.center().y);
    let s = Stroke::new(1.3, fg);
    let rx = 5.5;
    let ry = 3.2;
    let mut top = Vec::with_capacity(9);
    let mut bot = Vec::with_capacity(9);
    for i in 0..=8 {
        let t = (i as f32 / 8.0) * 2.0 - 1.0;
        let x = icon_c.x + t * rx;
        let y_off = (1.0 - t * t) * ry;
        top.push(pos2(x, icon_c.y - y_off));
        bot.push(pos2(x, icon_c.y + y_off));
    }
    p.add(egui::Shape::line(top, s));
    p.add(egui::Shape::line(bot, s));
    p.circle_filled(icon_c, 1.5, fg);
    if hidden {
        p.line_segment([pos2(icon_c.x - 4.5, icon_c.y + 4.0), pos2(icon_c.x + 4.5, icon_c.y - 4.0)], Stroke::new(1.5, fg));
    }
    p.galley(pos2(rect.left() + 21.0, rect.center().y - galley.size().y * 0.5), galley, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Square button with a drawn icon (the pause button next to tr!("Detener Grabación", "Stop Recording")).
fn icon_button(ui: &mut egui::Ui, icon: Icon, size: f32, enabled: bool, checked: bool) -> egui::Response {
    let button = Button::new("").min_size(vec2(size, size)).corner_radius(CONTROL_RADIUS).fill(if checked { ui.visuals().selection.bg_fill } else { GREY4 });
    let response = ui.add_enabled(enabled, button);
    let color = if enabled { Color32::WHITE } else { TEXT_MUTED };
    paint_icon(ui.painter(), icon, response.rect.center(), 6.0, color);
    response
}

/// Speaker button that turns red with a cross when muted.
fn mute_button(ui: &mut egui::Ui, muted: bool) -> egui::Response {
    let response = ui.add(
        Button::new("")
            .min_size(vec2(28.0, 22.0))
            .corner_radius(CornerRadius::same(8))
            .fill(if muted { RED_DIM } else { PILL_BTN }),
    );
    let c = response.rect.center() - vec2(2.5, 0.0);
    let color = if muted { RED } else { TEXT_LIGHT };
    let painter = ui.painter();

    // Rounded speaker base + tapered cone.
    painter.rect_filled(Rect::from_min_max(c + vec2(-6.5, -2.8), c + vec2(-2.8, 2.8)), CornerRadius::same(1), color);
    let cone = vec![
        c + vec2(-3.2, -2.8),
        c + vec2(1.4, -6.2),
        c + vec2(2.0, -5.8),
        c + vec2(2.0, 5.8),
        c + vec2(1.4, 6.2),
        c + vec2(-3.2, 2.8),
    ];
    painter.add(egui::Shape::convex_polygon(cone, color, Stroke::NONE));

    if muted {
        let stroke = Stroke::new(1.8, color);
        painter.line_segment([c + vec2(5.0, -3.0), c + vec2(10.5, 3.0)], stroke);
        painter.line_segment([c + vec2(10.5, -3.0), c + vec2(5.0, 3.0)], stroke);
    } else {
        let stroke = Stroke::new(1.5, color);
        let arc_origin = c + vec2(2.2, 0.0);
        for (radius, max_angle) in [(3.6f32, 0.72f32), (6.6f32, 0.82f32)] {
            const STEPS: usize = 12;
            let pts: Vec<egui::Pos2> = (0..=STEPS)
                .map(|i| {
                    let t = i as f32 / STEPS as f32;
                    let a = -max_angle + 2.0 * max_angle * t;
                    arc_origin + vec2(a.cos() * radius, a.sin() * radius)
                })
                .collect();
            painter.add(egui::Shape::line(pts, stroke));
        }
    }
    response
}

fn status_icon(ui: &mut egui::Ui, icon: Icon, color: Color32, text: &str, pal: ThemePalette) {
    ui.label(RichText::new(text).size(12.5).color(if color == pal.grey3 { pal.text_sub } else { Color32::WHITE }));
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    paint_icon(ui.painter(), icon, rect.center(), 5.0, color);
}

fn combo<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> String,
    width: f32,
) {
    ComboBox::from_id_salt(id).width(fit(ui, width, 0.0)).selected_text(label(*value)).show_ui(ui, |ui| {
        for &option in options {
            ui.selectable_value(value, option, label(option));
        }
    });
}

/// `wanted` wide, or less when the row has no room for it and for `then` after it: a long label
/// in some languages must not widen the Settings dialog.
fn fit(ui: &egui::Ui, wanted: f32, then: f32) -> f32 {
    let room = ui.available_width() - if then > 0.0 { then + ui.spacing().item_spacing.x } else { 0.0 };
    wanted.min(room).max(0.0)
}

/// How wide a button with `text` is.
fn button_width(ui: &egui::Ui, text: &str) -> f32 {
    let galley = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button);
    galley.size().x + 2.0 * ui.spacing().button_padding.x
}

fn local_clock_hhmm() -> String {
    let [_, _, _, h, m, _] = crate::platform::sys::local_time();
    format!("{h:02}:{m:02}")
}

fn format_toast_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

fn format_toast_duration_ms(ms: u64) -> String {
    let total_tenths = ms / 100;
    let secs = total_tenths / 10;
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}.{}s", total_tenths % 10)
    }
}

fn dispatch_toast(
    cfg: &ToastConfig,
    theme: ThemePreset,
    title_default: &str,
    detail_default: &str,
    is_error: bool,
    path: Option<&Path>,
    use_replay_templates: bool,
) {
    let now = tr!("ahora", "now");
    let clock = local_clock_hhmm();
    let file = path.and_then(|p| p.file_name().and_then(|n| n.to_str())).unwrap_or(detail_default);
    let folder = path
        .and_then(|p| p.parent().and_then(|d| d.file_name()).and_then(|n| n.to_str()))
        .unwrap_or("");
    let size = path
        .and_then(|p| std::fs::metadata(p).ok())
        .map_or_else(String::new, |m| format_toast_size(m.len()));
    let duration = path
        .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("mp4")))
        .and_then(|p| crate::mp4::probe_mp4(p).ok())
        .filter(|info| info.duration_ms > 0)
        .map_or_else(String::new, |info| format_toast_duration_ms(info.duration_ms));

    let raw_title = if use_replay_templates && !is_error && !cfg.title_replay_template.trim().is_empty() {
        cfg.title_replay_template.as_str()
    } else {
        title_default
    };
    let raw_detail = if use_replay_templates && !is_error && !cfg.detail_replay_template.trim().is_empty() {
        cfg.detail_replay_template.as_str()
    } else {
        detail_default
    };

    let req = ToastRequest {
        title: expand_toast_template(raw_title, now, &clock, file, &duration, &size, folder),
        detail: expand_toast_template(raw_detail, now, &clock, file, &duration, &size, folder),
        time_label: expand_toast_template(&cfg.time_template, now, &clock, file, &duration, &size, folder),
        is_error,
        config: cfg.clone(),
        app_theme: theme,
    };
    crate::platform::sys::replay_toast(&req);
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum PopupSubTab {
    #[default]
    Layout,
    Backdrop,
    LogoText,
    Motion,
    Sound,
}

fn settings_popup_page(ui: &mut egui::Ui, c: &mut Config, frame: &eframe::Frame, pal: ThemePalette) {
    let tab_id = egui::Id::unique("popup_settings_subtab");
    let msg_id = egui::Id::unique("popup_settings_msg");
    let mut subtab = ui.ctx().data(|d| d.get_temp::<PopupSubTab>(tab_id)).unwrap_or_default();
    let mut status_msg = ui.ctx().data(|d| d.get_temp::<Option<(String, bool)>>(msg_id)).flatten();

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.checkbox(&mut c.toast.enabled, tr!("Activar pop-up", "Enable Pop-up"));
        if ui
            .add(Button::new(RichText::new(tr!("Probar éxito", "Test Success")).color(Color32::WHITE)).fill(pal.accent).corner_radius(CONTROL_RADIUS))
            .clicked()
        {
            dispatch_toast(&c.toast, c.theme, tr!("Clip guardado", "Clip saved"), "Replay_2026-12-24_02-15.mp4", false, None, true);
        }
        if ui
            .add(Button::new(RichText::new(tr!("Probar error", "Test Error")).color(Color32::WHITE)).fill(RED).corner_radius(CONTROL_RADIUS))
            .clicked()
        {
            dispatch_toast(&c.toast, c.theme, tr!("Error al guardar clip", "Clip save failed"), "Disk full (test preview)", true, None, false);
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if ui.add(Button::new(tr!("Exportar JSON", "Export JSON")).corner_radius(CONTROL_RADIUS)).clicked()
            && let Some(path) = file_dialog(frame).add_filter("JSON", &["json"]).set_file_name("obslite-popup.json").save_file()
        {
            match c.toast.to_pretty_json().and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string())) {
                Ok(()) => status_msg = Some((tr!("Preset exportado.", "Preset exported.").to_owned(), false)),
                Err(e) => status_msg = Some((e, true)),
            }
        }
        if ui.add(Button::new(tr!("Importar JSON", "Import JSON")).corner_radius(CONTROL_RADIUS)).clicked()
            && let Some(path) = file_dialog(frame).add_filter("JSON", &["json"]).pick_file()
        {
            match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|raw| ToastConfig::from_json(&raw)) {
                Ok(parsed) => {
                    c.toast = parsed;
                    status_msg = Some((tr!("Preset importado.", "Preset imported.").to_owned(), false));
                }
                Err(e) => status_msg = Some((e, true)),
            }
        }
        if ui.add(Button::new(tr!("Restablecer", "Reset Defaults")).corner_radius(CONTROL_RADIUS)).clicked() {
            c.toast = ToastConfig::default();
            status_msg = None;
        }
        if let Some((text, is_err)) = &status_msg {
            ui.label(RichText::new(text).small().color(if *is_err { RED } else { GREEN }));
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(msg_id, status_msg));

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (tab, label) in [
            (PopupSubTab::Layout, tr!("Diseño", "Layout")),
            (PopupSubTab::Backdrop, tr!("Fondo", "Backdrop")),
            (PopupSubTab::LogoText, tr!("Logo y texto", "Logo & Text")),
            (PopupSubTab::Motion, tr!("Animación", "Motion")),
            (PopupSubTab::Sound, tr!("Sonido", "Sound")),
        ] {
            let active = subtab == tab;
            let btn = Button::new(RichText::new(label).small().color(if active { Color32::WHITE } else { pal.text_main }))
                .fill(if active { pal.accent } else { PILL_BTN })
                .corner_radius(10);
            if ui.add(btn).clicked() {
                subtab = tab;
            }
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(tab_id, subtab));
    ui.add_space(8.0);

    let grid = |id: &str| egui::Grid::new(id).num_columns(2).spacing([14.0, 8.0]);
    ui.add_enabled_ui(c.toast.enabled, |ui| match subtab {
        PopupSubTab::Layout => {
            group_title(ui, tr!("Plantillas", "Presets"));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for preset in ToastPreset::ALL {
                    if ui.add(Button::new(preset.label()).corner_radius(CONTROL_RADIUS)).clicked() {
                        preset.apply(&mut c.toast);
                    }
                }
            });
            ui.add_space(8.0);
            grid("popup_layout").show(ui, |ui| {
                ui.label(tr!("Estilo visual", "Card Style"));
                combo(ui, "popup_layout_kind", &mut c.toast.layout, &ToastLayout::ALL, |v| v.label().into(), 220.0);
                ui.end_row();
                ui.label(tr!("Posición", "Position"));
                combo(ui, "popup_pos", &mut c.toast.position, &ToastPosition::ALL, |v| v.label().into(), 220.0);
                ui.end_row();
                ui.label(tr!("Monitor", "Monitor"));
                combo(ui, "popup_mon", &mut c.toast.monitor, &ToastMonitor::ALL, |v| v.label().into(), 220.0);
                ui.end_row();
                ui.label(tr!("Margen X / Y", "Margin X / Y"));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut c.toast.margin_x).range(0..=200).suffix(" px"));
                    ui.add(egui::DragValue::new(&mut c.toast.margin_y).range(0..=200).suffix(" px"));
                });
                ui.end_row();
                ui.label(tr!("Ancho mín. / máx.", "Width Min / Max"));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut c.toast.min_width).range(220..=520).suffix(" px"));
                    ui.add(egui::DragValue::new(&mut c.toast.max_width).range(260..=640).suffix(" px"));
                    if c.toast.max_width < c.toast.min_width {
                        c.toast.max_width = c.toast.min_width;
                    }
                });
                ui.end_row();
                ui.label(tr!("Escala", "Scale"));
                ui.add(egui::Slider::new(&mut c.toast.scale, 0.75..=1.50).fixed_decimals(2).suffix("x"));
                ui.end_row();
                ui.label(tr!("Radio de esquina", "Corner Radius"));
                ui.add(egui::Slider::new(&mut c.toast.corner_radius, 0..=28).suffix(" px"));
                ui.end_row();
                ui.label(tr!("Relleno X / Y", "Padding X / Y"));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut c.toast.padding_x).range(8..=28).suffix(" px"));
                    ui.add(egui::DragValue::new(&mut c.toast.padding_y).range(6..=22).suffix(" px"));
                });
                ui.end_row();
                ui.label(tr!("Eventos activos", "Trigger Events"));
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut c.toast.on_replay, tr!("Replay guardado", "Replay Saved"));
                    ui.checkbox(&mut c.toast.on_screenshot, tr!("Captura de pantalla", "Screenshot"));
                    ui.checkbox(&mut c.toast.on_recording, tr!("Grabación", "Recording"));
                    ui.checkbox(&mut c.toast.on_error, tr!("Errores", "Errors"));
                });
                ui.end_row();
                ui.label(tr!("Captura", "Capture"));
                ui.checkbox(&mut c.toast.exclude_from_capture, tr!("Ocultar de la grabación", "Exclude from capture"));
                ui.end_row();
            });
        }
        PopupSubTab::Backdrop => {
            grid("popup_backdrop").show(ui, |ui| {
                ui.label(tr!("Tipo de fondo", "Background Type"));
                combo(ui, "popup_bg_kind", &mut c.toast.bg_kind, &ToastBgKind::ALL, |v| v.label().into(), 220.0);
                ui.end_row();
                if matches!(c.toast.bg_kind, ToastBgKind::Solid | ToastBgKind::Gradient) {
                    ui.label(tr!("Color 1 / Color 2", "Color 1 / Color 2"));
                    ui.horizontal(|ui| {
                        egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.bg_color);
                        if c.toast.bg_kind == ToastBgKind::Gradient {
                            egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.bg_color_2);
                        }
                    });
                    ui.end_row();
                }
                if c.toast.bg_kind == ToastBgKind::Gradient {
                    ui.label(tr!("Ángulo del degradado", "Gradient Angle"));
                    ui.add(egui::Slider::new(&mut c.toast.gradient_angle, 0..=360).suffix("°"));
                    ui.end_row();
                }
                if c.toast.bg_kind == ToastBgKind::CustomImage {
                    ui.label(tr!("Imagen de fondo", "Background Image"));
                    ui.horizontal(|ui| {
                        let shown = c.toast.bg_image.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or(tr!("Ninguna", "None"));
                        let clear_w = button_width(ui, tr!("Quitar", "Clear"));
                        let pick_w = button_width(ui, tr!("Examinar…", "Browse…"));
                        ui.add_sized([fit(ui, 175.0, clear_w + pick_w), 22.0], egui::Label::new(shown).truncate());
                        if ui.button(tr!("Examinar…", "Browse…")).clicked()
                            && let Some(file) = file_dialog(frame).add_filter("Image", &["png", "jpg", "jpeg", "webp"]).pick_file()
                        {
                            c.toast.bg_image = Some(file);
                        }
                        if ui.add_enabled(c.toast.bg_image.is_some(), Button::new(tr!("Quitar", "Clear"))).clicked() {
                            c.toast.bg_image = None;
                        }
                    });
                    ui.end_row();
                    ui.label(tr!("Ajuste de imagen", "Image Fit"));
                    combo(ui, "popup_img_mode", &mut c.toast.bg_image_mode, &BackgroundMode::ALL, |v| v.label().into(), 200.0);
                    ui.end_row();
                    ui.label(tr!("Oscurecer imagen", "Overlay Opacity"));
                    let mut dim_pct = (c.toast.bg_image_dim * 100.0).round();
                    if ui.add(egui::Slider::new(&mut dim_pct, 0.0..=95.0).suffix("%").fixed_decimals(0)).changed() {
                        c.toast.bg_image_dim = (dim_pct / 100.0).clamp(0.0, 0.95);
                    }
                    ui.end_row();
                    ui.label(tr!("Desenfoque de imagen", "Image Blur"));
                    ui.add(egui::Slider::new(&mut c.toast.bg_image_blur, 0.0..=16.0).fixed_decimals(1).suffix(" px"));
                    ui.end_row();
                }
                ui.label(tr!("Opacidad del fondo", "Background Opacity"));
                let mut bg_pct = (c.toast.bg_opacity * 100.0).round();
                if ui.add(egui::Slider::new(&mut bg_pct, 15.0..=100.0).suffix("%").fixed_decimals(0)).changed() {
                    c.toast.bg_opacity = (bg_pct / 100.0).clamp(0.15, 1.0);
                }
                ui.end_row();
                ui.label(tr!("Blur de Windows", "Windows Blur"));
                ui.checkbox(&mut c.toast.blur, tr!("Blur suave (desmarcar = sólido opaco)", "Light Blur (uncheck = opaque)"));
                ui.end_row();
                ui.label(tr!("Grosor y color de borde", "Border Width & Color"));
                ui.horizontal(|ui| {
                    ui.add(egui::Slider::new(&mut c.toast.border_width, 0..=4).suffix(" px"));
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.border_color);
                });
                ui.end_row();
                ui.label(tr!("Opacidad del borde", "Border Opacity"));
                let mut bd_pct = (c.toast.border_opacity * 100.0).round();
                if ui.add(egui::Slider::new(&mut bd_pct, 0.0..=100.0).suffix("%").fixed_decimals(0)).changed() {
                    c.toast.border_opacity = (bd_pct / 100.0).clamp(0.0, 1.0);
                }
                ui.end_row();
                ui.label(tr!("Borde de error", "Error Border Color"));
                egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.error_border_color);
                ui.end_row();
                ui.label(tr!("Brillo superior", "Specular Top Edge"));
                ui.checkbox(&mut c.toast.specular_top, tr!("Brillo superior", "Specular Top Edge"));
                ui.end_row();
                ui.label(tr!("Barra de acento", "Accent Strip"));
                combo(ui, "popup_accent", &mut c.toast.accent_bar, &ToastAccentBar::ALL, |v| v.label().into(), 200.0);
                ui.end_row();
                ui.label(tr!("Color de acento / error", "Accent / Error Color"));
                ui.horizontal(|ui| {
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.accent_color);
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.error_accent_color);
                });
                ui.end_row();
            });
        }
        PopupSubTab::LogoText => {
            let fonts = crate::platform::sys::list_installed_fonts();
            grid("popup_logotext").show(ui, |ui| {
                ui.label(tr!("Origen del logo", "Logo Source"));
                combo(ui, "popup_logo_src", &mut c.toast.logo_source, &ToastLogoSource::ALL, |v| v.label().into(), 210.0);
                ui.end_row();
                if c.toast.logo_source == ToastLogoSource::CustomImage {
                    ui.label(tr!("Archivo de logo", "Logo Image"));
                    ui.horizontal(|ui| {
                        let shown = c.toast.logo_image.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or(tr!("Ninguna", "None"));
                        let clear_w = button_width(ui, tr!("Quitar", "Clear"));
                        let pick_w = button_width(ui, tr!("Examinar…", "Browse…"));
                        ui.add_sized([fit(ui, 175.0, clear_w + pick_w), 22.0], egui::Label::new(shown).truncate());
                        if ui.button(tr!("Examinar…", "Browse…")).clicked()
                            && let Some(file) = file_dialog(frame).add_filter("Image", &["png", "jpg", "jpeg", "webp"]).pick_file()
                        {
                            c.toast.logo_image = Some(file);
                        }
                        if ui.add_enabled(c.toast.logo_image.is_some(), Button::new(tr!("Quitar", "Clear"))).clicked() {
                            c.toast.logo_image = None;
                        }
                    });
                    ui.end_row();
                } else if c.toast.logo_source == ToastLogoSource::Monogram {
                    ui.label(tr!("Monograma", "Monogram"));
                    ui.add(egui::TextEdit::singleline(&mut c.toast.logo_monogram).char_limit(2).desired_width(60.0));
                    ui.end_row();
                }
                if c.toast.logo_source != ToastLogoSource::None {
                    ui.label(tr!("Forma y posición", "Shape & Side"));
                    ui.horizontal(|ui| {
                        combo(ui, "popup_logo_shape", &mut c.toast.logo_shape, &ToastLogoShape::ALL, |v| v.label().into(), 125.0);
                        combo(ui, "popup_logo_side", &mut c.toast.logo_side, &ToastLogoSide::ALL, |v| v.label().into(), 105.0);
                    });
                    ui.end_row();
                    ui.label(tr!("Tamaño del logo", "Logo Size"));
                    ui.add(egui::Slider::new(&mut c.toast.logo_size, 16..=48).suffix(" px"));
                    ui.end_row();
                }
                ui.label(tr!("Fuente del sistema", "System Font"));
                ComboBox::from_id_salt("popup_sys_font")
                    .width(fit(ui, 230.0, 0.0))
                    .truncate()
                    .selected_text(&c.toast.font_family)
                    .show_ui(ui, |ui| {
                        for name in &fonts {
                            if ui.selectable_label(c.toast.font_family == *name, name).clicked() {
                                c.toast.font_family = name.clone();
                            }
                        }
                    });
                ui.end_row();
                ui.label(tr!("Archivo .ttf / .otf", "Custom Font (.ttf/.otf)"));
                ui.horizontal(|ui| {
                    let shown = c.toast.font_file.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or(tr!("Ninguna", "None"));
                    let clear_w = button_width(ui, tr!("Quitar", "Clear"));
                    let pick_w = button_width(ui, tr!("Examinar…", "Browse…"));
                    ui.add_sized([fit(ui, 175.0, clear_w + pick_w), 22.0], egui::Label::new(shown).truncate());
                    if ui.button(tr!("Examinar…", "Browse…")).clicked()
                        && let Some(file) = file_dialog(frame).add_filter("Font", &["ttf", "otf"]).pick_file()
                    {
                        c.toast.font_file = Some(file);
                    }
                    if ui.add_enabled(c.toast.font_file.is_some(), Button::new(tr!("Quitar", "Clear"))).clicked() {
                        c.toast.font_file = None;
                    }
                });
                ui.end_row();
                ui.label(tr!("Tamaños (Marca/Título/Det.)", "Sizes (Brand/Title/Detail)"));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut c.toast.brand_size).range(9..=22).suffix(" px"));
                    ui.add(egui::DragValue::new(&mut c.toast.title_size).range(10..=26).suffix(" px"));
                    ui.add(egui::DragValue::new(&mut c.toast.detail_size).range(9..=22).suffix(" px"));
                });
                ui.end_row();
                ui.label(tr!("Grosor del título", "Title Weight"));
                ui.horizontal(|ui| {
                    combo(ui, "popup_title_w", &mut c.toast.title_weight, &ToastFontWeight::ALL, |v| v.label().into(), 125.0);
                    ui.checkbox(&mut c.toast.italic_detail, tr!("Detalle en cursiva", "Italic Detail"));
                });
                ui.end_row();
                ui.label(tr!("Colores de texto", "Text Colors"));
                ui.horizontal(|ui| {
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.brand_color);
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.title_color);
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.detail_color);
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.time_color);
                    egui::color_picker::color_edit_button_srgb(ui, &mut c.toast.error_title_color);
                });
                ui.end_row();
                ui.label(tr!("Mostrar marca", "Show Brand"));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut c.toast.show_brand, "");
                    ui.add_enabled(c.toast.show_brand, egui::TextEdit::singleline(&mut c.toast.brand_text).desired_width(180.0));
                });
                ui.end_row();
                ui.label(tr!("Mostrar hora", "Show Time"));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut c.toast.show_time, "");
                    ui.add_enabled(c.toast.show_time, egui::TextEdit::singleline(&mut c.toast.time_template).desired_width(140.0));
                });
                ui.end_row();
                ui.label(tr!("Mostrar detalle", "Show Detail"));
                ui.checkbox(&mut c.toast.show_detail, "");
                ui.end_row();
                ui.label(tr!("Título de Replay", "Replay Title"));
                ui.add(egui::TextEdit::singleline(&mut c.toast.title_replay_template).hint_text(tr!("Dejar vacío = texto predeterminado", "Leave empty = default text")).desired_width(240.0));
                ui.end_row();
                ui.label(tr!("Detalle de Replay", "Replay Detail"));
                ui.add(egui::TextEdit::singleline(&mut c.toast.detail_replay_template).desired_width(240.0));
                ui.end_row();
            });
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(tr!("Variables disponibles: {file}, {duration}, {size}, {clock}, {folder}", "Variables: {file}, {duration}, {size}, {clock}, {folder}")).small().color(pal.text_sub)).wrap());
        }
        PopupSubTab::Motion => {
            grid("popup_motion").show(ui, |ui| {
                ui.label(tr!("Efecto de entrada/salida", "Animation"));
                combo(ui, "popup_anim", &mut c.toast.animation, &ToastAnimation::ALL, |v| v.label().into(), 220.0);
                ui.end_row();
                ui.label(tr!("Duración entrada", "Enter Duration"));
                ui.add(egui::Slider::new(&mut c.toast.enter_ms, 80..=600).suffix(" ms"));
                ui.end_row();
                ui.label(tr!("Tiempo visible", "Display Duration"));
                let mut secs = c.toast.duration_ms as f32 / 1000.0;
                if ui.add(egui::Slider::new(&mut secs, 0.5..=10.0).fixed_decimals(1).suffix(" s")).changed() {
                    c.toast.duration_ms = (secs * 1000.0).round() as u32;
                }
                ui.end_row();
                ui.label(tr!("Duración salida", "Exit Duration"));
                ui.add(egui::Slider::new(&mut c.toast.exit_ms, 80..=600).suffix(" ms"));
                ui.end_row();
                ui.label(tr!("Barra de progreso", "Progress Bar"));
                ui.checkbox(&mut c.toast.show_progress_bar, tr!("Mostrar barra regresiva en el borde inferior", "Show countdown progress bar at bottom edge"));
                ui.end_row();
            });
        }
        PopupSubTab::Sound => {
            grid("popup_sound").show(ui, |ui| {
                ui.label(tr!("Sonido de éxito", "Success Sound"));
                ui.horizontal(|ui| {
                    combo(ui, "popup_snd_ok", &mut c.toast.sound_success, &ToastSoundKind::ALL, |v| v.label().into(), 190.0);
                    if ui.button(tr!("Probar", "Play")).clicked() {
                        crate::platform::sys::preview_toast_sound(c.toast.sound_success, c.toast.sound_success_file.as_deref(), c.toast.sound_volume, false);
                    }
                });
                ui.end_row();
                if c.toast.sound_success == ToastSoundKind::CustomFile {
                    ui.label("");
                    ui.horizontal(|ui| {
                        let shown = c.toast.sound_success_file.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or(tr!("Ninguna", "None"));
                        let clear_w = button_width(ui, tr!("Quitar", "Clear"));
                        let pick_w = button_width(ui, tr!("Examinar…", "Browse…"));
                        ui.add_sized([fit(ui, 165.0, clear_w + pick_w), 22.0], egui::Label::new(shown).truncate());
                        if ui.button(tr!("Examinar…", "Browse…")).clicked()
                            && let Some(file) = file_dialog(frame).add_filter("Audio", &["wav", "mp3", "m4a", "flac", "wma"]).pick_file()
                        {
                            c.toast.sound_success_file = Some(file);
                        }
                        if ui.add_enabled(c.toast.sound_success_file.is_some(), Button::new(tr!("Quitar", "Clear"))).clicked() {
                            c.toast.sound_success_file = None;
                        }
                    });
                    ui.end_row();
                }
                ui.label(tr!("Sonido de error", "Error Sound"));
                ui.horizontal(|ui| {
                    combo(ui, "popup_snd_err", &mut c.toast.sound_error, &ToastSoundKind::ALL, |v| v.label().into(), 190.0);
                    if ui.button(tr!("Probar", "Play")).clicked() {
                        crate::platform::sys::preview_toast_sound(c.toast.sound_error, c.toast.sound_error_file.as_deref(), c.toast.sound_volume, true);
                    }
                });
                ui.end_row();
                if c.toast.sound_error == ToastSoundKind::CustomFile {
                    ui.label("");
                    ui.horizontal(|ui| {
                        let shown = c.toast.sound_error_file.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or(tr!("Ninguna", "None"));
                        let clear_w = button_width(ui, tr!("Quitar", "Clear"));
                        let pick_w = button_width(ui, tr!("Examinar…", "Browse…"));
                        ui.add_sized([fit(ui, 165.0, clear_w + pick_w), 22.0], egui::Label::new(shown).truncate());
                        if ui.button(tr!("Examinar…", "Browse…")).clicked()
                            && let Some(file) = file_dialog(frame).add_filter("Audio", &["wav", "mp3", "m4a", "flac", "wma"]).pick_file()
                        {
                            c.toast.sound_error_file = Some(file);
                        }
                        if ui.add_enabled(c.toast.sound_error_file.is_some(), Button::new(tr!("Quitar", "Clear"))).clicked() {
                            c.toast.sound_error_file = None;
                        }
                    });
                    ui.end_row();
                }
                ui.label(tr!("Volumen", "Volume"));
                let mut vol_pct = (c.toast.sound_volume * 100.0).round();
                if ui.add(egui::Slider::new(&mut vol_pct, 0.0..=100.0).suffix("%").fixed_decimals(0)).changed() {
                    c.toast.sound_volume = (vol_pct / 100.0).clamp(0.0, 1.0);
                }
                ui.end_row();
            });
        }
    });
}

/// OBS-style device picker: "(Por defecto)", "Deshabilitado" or a specific device.
fn device_combo(ui: &mut egui::Ui, id: &str, enabled: &mut bool, device: &mut Option<String>, devices: &[Device]) {
    let default = tr!("(Por defecto)", "Default");
    let disabled = tr!("Deshabilitado", "Disabled");
    let current = if !*enabled {
        disabled.to_owned()
    } else {
        device
            .as_ref()
            .and_then(|id| devices.iter().find(|d| &d.id == id))
            .map_or(default.to_owned(), |d| d.name.clone())
    };
    ComboBox::from_id_salt(id).width(fit(ui, 330.0, 0.0)).truncate().selected_text(current).show_ui(ui, |ui| {
        if ui.selectable_label(*enabled && device.is_none(), default).clicked() {
            (*enabled, *device) = (true, None);
        }
        if ui.selectable_label(!*enabled, disabled).clicked() {
            *enabled = false;
        }
        for d in devices {
            let selected = *enabled && device.as_deref() == Some(d.id.as_str());
            if ui.selectable_label(selected, &d.name).clicked() {
                (*enabled, *device) = (true, Some(d.id.clone()));
            }
        }
    });
}

/// Sets the interface language and the fonts it needs. The bundled fonts have no Chinese or
/// Japanese characters, so those take the system's; without one the text would be empty boxes,
/// so Obs Lite shows in English and says why.
/// `ui_fonts`: the system's interface font, regular and semibold, drawn before the bundled one.
fn apply_language(
    ctx: &egui::Context,
    choice: Option<Language>,
    ui_fonts: Option<[(egui::epaint::text::Blob, u32); 2]>,
    cjk_font: impl FnOnce(Language) -> Option<(egui::epaint::text::Blob, u32)>,
) -> Option<String> {
    let language = choice.unwrap_or_else(Language::system);
    let mut fonts = egui::FontDefinitions::default();
    let mut titles = fonts.families[&egui::FontFamily::Proportional].clone();
    if let Some([(regular, regular_index), (semibold, semibold_index)]) = ui_fonts {
        fonts.font_data.insert("ui".into(), Arc::new(egui::FontData::from_blob(regular, regular_index)));
        fonts.font_data.insert("ui semibold".into(), Arc::new(egui::FontData::from_blob(semibold, semibold_index)));
        fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "ui".into());
        titles.insert(0, "ui semibold".into());
    }
    fonts.families.insert(egui::FontFamily::Name(TITLE_FONT.into()), titles);
    let font = if language.needs_cjk_font() { cjk_font(language) } else { None };
    let found = font.is_some() || !language.needs_cjk_font();
    if let Some((bytes, index)) = font {
        // fontconfig numbers the styles of a variable font in the upper half (Fedora's Noto is
        // one): taken as the face in the file, there was none, and Obs Lite closed at every start.
        let mut data = egui::FontData::from_blob(bytes, index & 0xFFFF);
        if index >> 16 != 0 {
            // Such a font starts at its thinnest.
            data.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", 400.0)]);
        }
        fonts.font_data.insert("cjk".into(), Arc::new(data));
        for family in fonts.families.values_mut() {
            family.push("cjk".into());
        }
    }
    ctx.set_fonts(fonts);
    i18n::set(if found { language } else { Language::English });
    (!found).then(|| format!("No font with {} characters was found, so Obs Lite shows in English.", language.english_name()))
}

#[cfg(test)]
fn apply_theme(ctx: &egui::Context) {
    apply_theme_preset(ctx, ThemePreset::default());
}

fn apply_theme_preset(ctx: &egui::Context, preset: ThemePreset) {
    crate::theme::apply_visuals(ctx, preset);
}

/// "(Ctrl+Alt+R)" or "(Ctrl+Alt+R, F9)" for tooltips, or nothing when unassigned.
fn hotkey_hint(first: &Option<String>, second: &Option<String>) -> String {
    let set: Vec<&str> = [first, second].into_iter().filter_map(|h| h.as_deref()).collect();
    if set.is_empty() { String::new() } else { format!("({})", set.join(", ")) }
}

/// OBS-style hotkey field: click it, then press the combination; Escape cancels, × clears, and
/// `add` shows a + that asks for a second combination. Whether a new combination was just set,
/// and whether + was clicked.
/// `alone`: a key that can be a hotkey by itself (Ctrl, Alt, Shift, Caps Lock), pressed and let go
/// alone, is taken too (push-to-talk).
fn hotkey_field(ui: &mut egui::Ui, row: usize, slot: &mut Option<String>, capturing: &mut Option<usize>, alone: bool, add: bool) -> (bool, bool) {
    let mut set = false;
    let mut added = false;
    ui.horizontal(|ui| {
        let waiting = *capturing == Some(row);
        let waited_on = egui::Id::unique(KEYS_WAITED_ON);
        if !waiting && ui.data(|d| d.get_temp::<KeyWait>(waited_on)).is_some_and(|wait| wait.row == row) {
            ui.data_mut(|d| d.remove::<KeyWait>(waited_on));
        }
        let text = if waiting {
            tr!("Pulsa una combinación…", "Press a combination…").to_owned()
        } else {
            slot.clone().unwrap_or_else(|| tr!("(ninguno)", "(none)").to_owned())
        };
        // Narrow buttons, so that × and + fit beside the longest names.
        ui.spacing_mut().button_padding.x = 5.0;
        // A rare very long combination still shows whole, the dialog growing for it. Room is
        // kept for + in every row, so the fields line up.
        let buttons = button_width(ui, "×") + ui.spacing().item_spacing.x + button_width(ui, "+");
        let width = fit(ui, 220.0, buttons);
        let button = Button::new(RichText::new(text).monospace()).min_size(vec2(width, 24.0));
        if ui.add(button.fill(if waiting { ui.visuals().selection.bg_fill } else { GREY4 })).clicked() {
            wait_for_key(ui, capturing, row);
        }
        if ui.add_enabled(slot.is_some(), Button::new("×")).on_hover_text(tr!("Quitar", "Clear")).clicked() {
            *slot = None;
            if waiting {
                *capturing = None;
                ui.data_mut(|d| d.remove::<KeyWait>(waited_on));
            }
        }
        if add && ui.button("+").on_hover_text(tr!("Añadir otra combinación", "Add another combination")).clicked() {
            added = true;
        }
        if waiting && *capturing == Some(row) {
            let mut wait = match ui.data(|d| d.get_temp::<KeyWait>(waited_on)) {
                Some(wait) if wait.row == row => wait,
                _ => KeyWait { row, ..Default::default() },
            };
            let pressed = ui.input(|i| {
                // The window left: the keys it let go meanwhile (Alt of Alt+Tab, say) go unseen, or
                // are made-up releases that come with leaving. It starts over.
                if i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))) {
                    wait = KeyWait { row, ..Default::default() };
                    return None;
                }
                wait.frame(&i.events, alone, i.key_down(egui::Key::SuperLeft) || i.key_down(egui::Key::SuperRight))
            });
            // Taken from egui: Ctrl+Q, its own shortcut, closed Obs Lite and lost what was changed in
            // Settings, and Ctrl+0, + and - changed the size of the window's contents.
            ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { pressed: true, .. })));
            if pressed.is_some() {
                ui.data_mut(|d| d.remove::<KeyWait>(waited_on));
            } else {
                ui.data_mut(|d| d.insert_temp(waited_on, wait));
            }
            if let Some(text) = pressed {
                if text.is_some() {
                    *slot = text;
                    set = true;
                }
                *capturing = None;
            }
        }
    });
    (set, added)
}

/// Where the waiting hotkey field keeps its `KeyWait`.
const KEYS_WAITED_ON: &str = "keys waited on";

/// Makes the hotkey field of `row` wait for a key, none pressed yet.
fn wait_for_key(ui: &egui::Ui, capturing: &mut Option<usize>, row: usize) {
    *capturing = Some(row);
    ui.data_mut(|d| d.remove::<KeyWait>(egui::Id::unique(KEYS_WAITED_ON)));
}

/// The keys a hotkey field has seen while it waits. Ctrl, Alt and Shift arrive as key presses of
/// their own before the actual key, so one let go is a key alone only if no other key was pressed
/// since all were last up: not after a combination that is refused (Shift+T) or that egui turns
/// into Copy, Cut or Paste. A key egui never tells of (Ctrl+V with nothing to paste, one another
/// application registered as a hotkey) counts when it is let go before the modifier or in the same
/// frame, and Windows is asked whether one is still down when the modifier goes first. One that a
/// keyboard hook swallows (AutoHotkey) cannot be seen at all. Keys are told apart by where
/// they are on the keyboard: one let go can be named after other modifiers than when pressed
/// (Shift+1 is "!" pressed and "1" let go if Shift goes first).
#[derive(Clone, Default)]
struct KeyWait {
    row: usize,
    /// Pressed during the wait and not let go yet.
    down: Vec<egui::Key>,
    /// Pressed since `down` was last empty; `Copy` for a press egui did not tell.
    pressed: Vec<egui::Key>,
    /// Already held when the wait began (seen as they repeat).
    before: Vec<egui::Key>,
}

impl KeyWait {
    /// What a frame's events end the wait with, if they do. A key alone is not taken when a key
    /// whose press went unseen is let go after it in the same frame: let go after the modifier,
    /// but before Windows could be asked whether it is down.
    fn frame(&mut self, events: &[egui::Event], alone: bool, super_down: bool) -> Option<Option<String>> {
        // egui's modifier flags omit Super on Windows/Linux. It may have been held before
        // the wait, or pressed and released in this pass: never save a key without it. Keep
        // reading the releases while refusing a combination, so the next one still works. On a
        // Mac, Super is Cmd, which the flags do have.
        let super_used = !cfg!(target_os = "macos") && (super_down || events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::SuperLeft | egui::Key::SuperRight, .. })));
        let place = |key: &egui::Key, physical_key: &Option<egui::Key>| physical_key.unwrap_or(*key);
        for (i, event) in events.iter().enumerate() {
            let Some(end) = self.event(event, alone) else { continue };
            if super_used && end.is_some() {
                continue;
            }
            let later = &events[i + 1..];
            let pressed_later: Vec<egui::Key> = later
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key { key, physical_key, pressed: true, .. } => Some(place(key, physical_key)),
                    _ => None,
                })
                .collect();
            let unseen_let_go = later.iter().any(|e| {
                matches!(e, egui::Event::Key { key, physical_key, pressed: false, .. }
                    if !pressed_later.contains(&place(key, physical_key)) && !self.before.contains(&place(key, physical_key)))
            });
            if !(matches!(event, egui::Event::Key { pressed: false, .. }) && unseen_let_go) {
                return Some(end);
            }
        }
        None
    }

    /// What one event ends the wait with, if it does: a combination, a key alone (`alone`), or
    /// none (Escape).
    fn event(&mut self, event: &egui::Event, alone: bool) -> Option<Option<String>> {
        match event {
            egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } => Some(None),
            egui::Event::Key { key, physical_key, pressed: true, repeat, modifiers } => {
                let place = physical_key.unwrap_or(*key);
                if self.down.contains(&place) || self.before.contains(&place) {
                    return None; // held down, repeating
                }
                if *repeat && self.down.is_empty() {
                    // Held since before the wait: egui saw it go down then.
                    self.before.push(place);
                    return None;
                }
                self.down.push(place);
                self.pressed.push(*key);
                #[cfg(target_os = "macos")]
                if crate::platform::hotkeys::named_after_another(*modifiers, *key, *physical_key) {
                    return None;
                }
                hotkeys::format(*modifiers, *key).map(Some)
            }
            egui::Event::Key { key, physical_key, pressed: false, .. } => {
                let place = physical_key.unwrap_or(*key);
                if let Some(i) = self.before.iter().position(|k| *k == place) {
                    self.before.remove(i);
                    return None;
                }
                let Some(i) = self.down.iter().position(|k| *k == place) else {
                    // Its press went elsewhere (Ctrl+V with nothing to paste, another
                    // application's hotkey): another key all the same.
                    if !self.down.is_empty() {
                        self.pressed.push(egui::Key::Copy);
                    }
                    return None;
                };
                self.down.remove(i);
                // A key egui never told of may still be down (see `other_key_down`); not in tests,
                // where the keys are made up.
                let others = || !cfg!(test) && crate::platform::hotkeys::other_key_down();
                let set = if alone { key_alone(&self.pressed, *key).filter(|_| !others()).and_then(hotkeys::format_alone) } else { None };
                if self.down.is_empty() {
                    self.pressed.clear();
                }
                set.map(Some)
            }
            egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) | egui::Event::PasteImage(_) => {
                if !self.down.is_empty() {
                    self.pressed.push(egui::Key::Copy);
                }
                None
            }
            _ => None,
        }
    }
}

/// The key alone that letting go of `key` gives, from the keys pressed since all were up: `key`,
/// if it was the only one. AltGr is Right Alt, also when Windows' made-up Left Ctrl that comes with it
/// gets through (a program with a keyboard hook can hold back the Right Alt it is told apart by),
/// as the hotkey then sees it.
fn key_alone(pressed: &[egui::Key], key: egui::Key) -> Option<egui::Key> {
    use egui::Key::{AltRight, ControlLeft};
    match pressed {
        [only] if *only == key => Some(key),
        [a, b] if cfg!(windows) && matches!((*a, *b), (ControlLeft, AltRight) | (AltRight, ControlLeft)) && [ControlLeft, AltRight].contains(&key) => Some(AltRight),
        _ => None,
    }
}

/// Where the preview picture goes in `rect`, with `ppp` pixels per point, and how many pixels
/// wide to ask for it. Its shape is the source's (`source`; before it is known, the `picture`'s,
/// else 16:9), never the picture's: that one's height is rounded down, so the width asked from its
/// shape changed the next picture's, which changed the width again, and the preview went back
/// and forth between two sizes, never drawn pixel for pixel. A picture as wide as asked is drawn
/// pixel for pixel, on whole pixels; another (the window was just resized, or the source is
/// smaller than the preview) is scaled to fit.
fn preview_canvas(rect: Rect, ppp: f32, source: Option<(u32, u32)>, picture: Option<[usize; 2]>) -> (Rect, usize) {
    let aspect = match (source, picture) {
        (Some((w, h)), _) if w > 0 && h > 0 => w as f32 / h as f32,
        (_, Some([w, h])) if w > 0 && h > 0 => w as f32 / h as f32,
        _ => 16.0 / 9.0,
    };
    let fitted = if rect.width() / rect.height() > aspect {
        vec2(rect.height() * aspect, rect.height())
    } else {
        vec2(rect.width(), rect.width() / aspect)
    };
    // Rounded down, so that it is never wider than drawn.
    let pixels = (fitted.x * ppp + 0.001).floor().max(1.0) as usize;
    match picture {
        Some([w, h]) if w == pixels && h as f32 <= fitted.y * ppp + 1.0 => {
            let size = vec2(w as f32, h as f32);
            let min = (rect.center() * ppp - size / 2.0).round() / ppp;
            (Rect::from_min_size(min, size / ppp), pixels)
        }
        _ => (Rect::from_center_size(rect.center(), fitted), pixels),
    }
}

/// A combination set for one action is taken from any other that had it: the system would
/// refuse the second registration, and blame another application.
fn take_from_others(slots: &mut [&mut Option<String>], row: usize) {
    let taken = slots[row].clone();
    for (i, slot) in slots.iter_mut().enumerate() {
        if i != row && **slot == taken {
            **slot = None;
        }
    }
}

/// Whether a failed start-up repair is not tried again: the file is gone from a folder that is
/// there, it is no recording the repair can read, or its index does not fit in it: it reached the
/// 4 GB a file can have on a FAT32 drive, which Windows calls a full disk.
fn repair_given_up(e: &std::io::Error, path: &Path) -> bool {
    use std::io::ErrorKind::{FileTooLarge, InvalidData, NotFound, StorageFull, UnexpectedEof};
    match e.kind() {
        NotFound => path.parent().is_some_and(Path::is_dir),
        FileTooLarge => true,
        // More than an index takes.
        StorageFull => path.parent().and_then(crate::platform::sys::free_space).is_some_and(|free| free > 256 << 20),
        kind => matches!(kind, InvalidData | UnexpectedEof),
    }
}

/// The window that takes the place of one that closed: with the same name, not there before
/// (`known`) and, when it is known, of the same process: another program's may have that name too.
#[cfg(not(target_os = "linux"))]
fn new_window(sources: &[Source], known: &[SourceId], label: Option<&str>, owner: Option<u32>, owner_of: impl Fn(isize) -> Option<u32>) -> Option<SourceId> {
    let same_owner = |window| owner.is_none() || owner_of(window) == owner;
    sources
        .iter()
        .find(|s| matches!(s.id, SourceId::Window(w) if !known.contains(&s.id) && Some(s.label.as_str()) == label && same_owner(w)))
        .map(|s| s.id)
}

/// What the status bar says while push-to-talk is off for want of a key (see `App::talk_keyless`).
fn talk_without_a_key() -> &'static str {
    tr!("Pulsar para hablar no tiene tecla en el escritorio: Mic/Aux se oye siempre", "Push-to-Talk has no key on the desktop: Mic/Aux is always heard")
}

fn source_gone() -> &'static str {
    tr!("La fuente ya no está disponible. Añade otra con el botón +.", "The source is no longer available. Add another one with the + button.")
}

/// Whether a preview that ended with an error is started again: a display, or a window still open,
/// is there after the screen was rotated or the graphics driver restarted, which break off its
/// capture. Only if that was not just tried: one that cannot be captured is told.
fn retry_display(selected: Option<SourceId>, last: Option<Instant>) -> bool {
    let there = match selected {
        Some(SourceId::Monitor(_)) => true,
        #[cfg(not(target_os = "linux"))]
        Some(SourceId::Window(w)) => capture::window_open(w),
        _ => false,
    };
    there && last.is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
}

/// An audio input that stopped with an error (its device was unplugged, say).
fn input_failed(input: &Option<Input>) -> bool {
    input.as_ref().is_some_and(|i| i.shared.error().is_some())
}

/// Whether an input runs on another device than `wanted` (`None`: the default one).
fn on_other_device(input: &Option<Input>, wanted: Option<&str>) -> bool {
    input.as_ref().is_some_and(|i| i.device.as_deref() != wanted)
}

/// Whether OK in Settings restarts an audio input: its device changed, or it failed (unplugged,
/// then plugged back in). Not while recording: the mixer reads the inputs it started with, so a
/// new one would move the meter while the recording stayed silent. Starting the next session
/// tries a failed input again.
fn restart_on_ok(changed: bool, failed: bool, session_active: bool) -> bool {
    !session_active && (changed || failed)
}

/// Whether the global hotkeys should be registered (see `App::sync_hotkeys`).
fn hotkeys_wanted(settings_open: bool, session_active: bool) -> bool {
    !settings_open || session_active
}

/// Whether the application's audio has to be captured again: the process captured is not the
/// one running now (the application started, restarted or exited since), or its capture failed.
fn app_audio_stale(captured: Option<u32>, running: Option<u32>, failed: bool) -> bool {
    captured != running || failed
}

/// How many audio tracks a recording of `inputs` sources has: none without sources, else the
/// mix, after each source on its own with `separate` (with one source the mix is it).
fn audio_tracks(inputs: usize, separate: bool) -> usize {
    match inputs {
        0 => 0,
        1 => 1,
        n if separate => n + 1,
        _ => 1,
    }
}

/// Why a recording session is stopped.
enum StopReason {
    /// The user stopped it.
    User,
    /// The capture ended by itself: the source went away, or it failed.
    Ended,
    /// The encoder failed.
    EncoderFailed(String),
}

/// What the status line says when a session stops, given the error the capture ended with
/// (if any) and whether a recording is being saved; `None` keeps the usual messages.
fn stop_message(why: &StopReason, capture_error: Option<&str>, recording: bool) -> Option<String> {
    match (why, capture_error) {
        // A recording being saved says what went wrong once it is saved.
        (StopReason::User, _) | (StopReason::EncoderFailed(_), _) if recording => None,
        (StopReason::User, _) => None,
        (StopReason::EncoderFailed(e), _) => Some(tr!("Búfer de repetición detenido: {}", "Replay buffer stopped: {}", e)),
        // E.g. the encoder could not be made for the first frame.
        (StopReason::Ended, Some(e)) if recording => Some(tr!("La captura se detuvo: {}; guardando…", "Capture stopped: {}; saving…", e)),
        (StopReason::Ended, Some(e)) => {
            Some(tr!("La captura se detuvo: {}; búfer de repetición detenido.", "Capture stopped: {}; replay buffer stopped.", e))
        }
        (StopReason::Ended, None) if recording => {
            Some(tr!("La fuente dejó de estar disponible; guardando…", "The source is no longer available; saving…").into())
        }
        (StopReason::Ended, None) => Some(
            tr!("La fuente dejó de estar disponible; búfer de repetición detenido.", "The source is no longer available; replay buffer stopped.")
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::config::Unfinished;

    /// The interface language is global; tests that depend on it take this lock.
    use crate::i18n::TEST_LOCK as LANGUAGE;

    fn test_app() -> App {
        App {
            config: Config::default(),
            sources: Vec::new(),
            selected: None,
            system_devices: Vec::new(),
            mic_devices: Vec::new(),
            preview: None,
            rec: RecState::Idle,
            system: None,
            mic: None,
            app_audio: None,
            audio_apps: Vec::new(),
            cameras: Vec::new(),
            camera: None,
            camera_texture: None,
            camera_seq: None,
            camera_due: Instant::now(),
            saved_settings: String::new(),
            settings_checked: Instant::now(),
            settings_error: None,
            camera_ended_shown: false,
            audio_ended_shown: [false; 3],
            kept_replay: None,
            capture_error: None,
            meters: [0.0; 3],
            meter_db: [[-60.0; 2]; 3],
            meter_peak_db: [[-60.0; 2]; 3],
            meter_peak_hold: [[0.0; 2]; 3],
            meter_last: Instant::now(),
            meters_shown: true,
            ctx: egui::Context::default(),
            last_drawn: Instant::now(),
            texture: None,
            texture_seq: None,
            window_gone: None,
            #[cfg(target_os = "macos")]
            display_back: None,
            preview_after_saving: false,
            source_lost_said: None,
            #[cfg(not(target_os = "linux"))]
            display_gone: None,
            #[cfg(not(target_os = "linux"))]
            display_id: None,
            #[cfg(not(target_os = "linux"))]
            window_owner: None,
            #[cfg(target_os = "macos")]
            listing: 0,
            #[cfg(target_os = "macos")]
            pick_pending: false,
            #[cfg(target_os = "macos")]
            list_again: (None, 3),
            display_retried: None,
            picking_region: false,
            preview_was_off: false,
            region_drag: None,
            camera_drag: None,
            status: None,
            title: "Obs Lite".to_owned(),
            settings: None,
            cpu: CpuMeter { last: None, percent: 0.0 },
            disk: DiskMeter::default(),
            actions: Arc::new(Mutex::new(Vec::new())),
            hotkeys: None,
            hotkeys_bound: false,
            bound_actions: Arc::default(),
            push_to_talk: false,
            talk_keyless: false,
            talking: [false; 2],
            talk_bindings: Vec::new(),
            native_window: None,
            window_place: None,
            tray: None,
            tray_commands: Arc::new(Mutex::new(Vec::new())),
            hidden: false,
            started_minimized: false,
            closed_at: None,
            quitting: false,
            auto_replay: None,
            bg: BackgroundCache::default(),
            workspace: WorkspaceTab::Studio,
            clips: ClipsState::default(),
            saved_clips_session: HashSet::new(),
            to_repair: VecDeque::new(),
            repairing: None,
            jobs: Vec::new(),
            folder_error: None,
            named: HashSet::new(),
            encoder_checked: false,
        }
    }

    #[test]
    fn a_selection_on_the_preview_maps_to_source_pixels() {
        // A 200×100 preview of a 1920×960 source.
        let canvas = Rect::from_min_size(pos2(100.0, 50.0), vec2(200.0, 100.0));
        let selection = Rect::from_min_max(pos2(150.0, 75.0), pos2(250.0, 125.0));
        let region = region_from_rect(selection, canvas, (1920, 960)).unwrap();
        assert_eq!(region, Region { x: 480, y: 240, width: 960, height: 480 });
        assert_eq!(region_rect(region, canvas, (1920, 960)), selection);
        // A click without a drag selects nothing.
        let click = Rect::from_min_max(pos2(150.0, 75.0), pos2(150.5, 75.5));
        assert_eq!(region_from_rect(click, canvas, (1920, 960)), None);
    }

    #[test]
    fn a_drag_too_short_for_a_region_keeps_the_one_there_was() {
        let canvas = Rect::from_min_size(pos2(100.0, 50.0), vec2(200.0, 100.0));
        let previous = Some(Region { x: 0, y: 0, width: 800, height: 600 });
        // A mis-click while choosing another region lost it, and nothing said so.
        let click = Rect::from_min_max(pos2(150.0, 75.0), pos2(150.5, 75.5));
        assert_eq!(picked_region(previous, click, canvas, (1920, 960)), previous);
        let drag = Rect::from_min_max(pos2(150.0, 75.0), pos2(250.0, 125.0));
        assert_eq!(picked_region(previous, drag, canvas, (1920, 960)), Some(Region { x: 480, y: 240, width: 960, height: 480 }));
    }

    #[test]
    fn a_region_starts_where_the_mouse_was_pressed() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.picking_region = true;
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let mut frame = |events| {
            let input = egui::RawInput { screen_rect: Some(canvas), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                let response = ui.allocate_rect(canvas, Sense::click_and_drag());
                let painter = ui.painter().clone();
                app.pick_region(ui, &response, &painter, canvas, (1920, 1080));
            });
            output.textures_delta.clear();
        };
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let start = pos2(100.0, 100.0);
        frame(vec![]);
        frame(vec![egui::Event::PointerMoved(start), button(start, true)]);
        for n in 1..=100 {
            frame(vec![egui::Event::PointerMoved(start + vec2(3.0, 2.0) * n as f32)]);
        }
        frame(vec![button(start + vec2(300.0, 200.0), false)]);
        // It began 6 points further, where egui tells a drag from a click.
        assert_eq!(app.config.region, Some(Region { x: 200, y: 200, width: 600, height: 400 }));
    }

    #[test]
    fn exit_waits_for_the_screenshot_being_written() {
        let dir = std::env::temp_dir().join(format!("obs-lite-shot-{}", std::process::id()));
        let mut app = test_app();
        app.config.output_dir = dir.clone();
        app.save_screenshot(&egui::Context::default(), 2, 2, vec![255; 2 * 2 * 4]);
        // Exiting right after taking a screenshot left a PNG cut short: the thread writing it
        // was not one exit waits for.
        assert_eq!(app.jobs.len(), 1, "not a job exit waits for");
        let status = app.jobs.pop().unwrap().join().unwrap();
        let png = std::fs::read_dir(&dir).unwrap().next().expect("a screenshot").unwrap().path();
        let decoded = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&png).unwrap())).read_info();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!status.error, "{}", status.text);
        assert_eq!(status.file.as_deref(), Some(png.as_path()));
        assert_eq!(decoded.unwrap().info().width, 2);
    }

    #[test]
    fn exit_waits_for_the_recording_being_saved() {
        let (tx, rx) = mpsc::channel();
        let saved = Arc::new(AtomicBool::new(false));
        let saver = thread::spawn({
            let saved = saved.clone();
            move || {
                thread::sleep(Duration::from_millis(100));
                saved.store(true, Ordering::SeqCst);
                let _ = tx.send(Ok(PathBuf::from("rec.mp4")));
            }
        });
        assert_eq!(finish_on_exit(RecState::Saving(rx)), Some(PathBuf::from("rec.mp4")));
        assert!(saved.load(Ordering::SeqCst), "exited before the recording was finalized");
        saver.join().unwrap();
    }

    #[test]
    fn exit_waits_for_a_slow_recording_save() {
        let (tx, rx) = mpsc::channel();
        let saver = thread::spawn(move || {
            // The MP4 writer on Linux allows up to a minute to finish; the UI used to give up
            // after ten seconds and let the process exit while it was still writing.
            thread::sleep(Duration::from_secs(11));
            tx.send(Ok(PathBuf::from("slow.mp4")))
        });
        let finished = finish_on_exit(RecState::Saving(rx));
        let delivered = saver.join().unwrap();
        assert_eq!(finished, Some(PathBuf::from("slow.mp4")), "exited before the recording was finalized");
        assert!(delivered.is_ok(), "exit dropped the saving thread's receiver");
    }

    #[test]
    fn exit_handles_a_failed_or_disconnected_recording_save() {
        let (tx, rx) = mpsc::channel();
        tx.send(Err("could not finalize the MP4".into())).unwrap();
        assert_eq!(finish_on_exit(RecState::Saving(rx)), None);
        let (tx, rx) = mpsc::channel();
        drop(tx);
        assert_eq!(finish_on_exit(RecState::Saving(rx)), None);
    }

    #[test]
    fn a_volume_or_mute_change_is_saved_without_waiting_for_exit() {
        let _settings = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        app.saved_settings = serde_json::to_string(&app.config).unwrap();
        // Signing out or shutting down Windows ends Obs Lite without its exit, which saved them.
        app.config.mic_muted = true;
        app.config.system_volume = 0.25;
        app.settings_checked -= Duration::from_secs(2);
        app.save_changed_settings();
        let saved = Config::load();
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("obs-lite-test-{}", std::process::id())));
        assert!(saved.mic_muted && saved.system_volume == 0.25, "not saved");
    }

    #[test]
    fn a_failed_background_save_is_retried_without_another_edit() {
        let _settings = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("obs-lite-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut app = test_app();
        app.config.save().unwrap();
        app.saved_settings = serde_json::to_string(&app.config).unwrap();
        app.config.system_volume = 0.25;
        // The settings disk is temporarily unwritable. Its old contents must remain.
        let blocked = path.with_extension(format!("{}.new", std::process::id()));
        std::fs::create_dir(&blocked).unwrap();
        app.settings_checked -= Duration::from_secs(2);
        app.save_changed_settings();
        let during_failure = Config::load().system_volume;
        std::fs::remove_dir(&blocked).unwrap();
        // No further slider movement: the once-a-second save must still try again.
        app.settings_checked -= Duration::from_secs(2);
        app.save_changed_settings();
        let after_retry = Config::load().system_volume;
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(during_failure, 1.0);
        assert_eq!(after_retry, 0.25, "the failed write was marked saved and never retried");
    }

    #[test]
    fn applying_settings_reports_a_failed_write_and_the_new_choice_can_be_saved_later() {
        let _settings = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("obs-lite-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut app = test_app();
        app.config.save().unwrap();
        let before = app.config.replay_seconds;
        app.saved_settings = serde_json::to_string(&app.config).unwrap();
        let blocked = path.with_extension(format!("{}.new", std::process::id()));
        std::fs::create_dir(&blocked).unwrap();

        let mut draft = app.config.clone();
        draft.replay_seconds = before + 5;
        app.apply_settings(draft);
        let reported = app.status.as_ref().is_some_and(|status| status.error);
        let during_failure = Config::load().replay_seconds;
        std::fs::remove_dir(&blocked).unwrap();

        app.settings_checked -= Duration::from_secs(2);
        app.save_changed_settings();
        let saved_later = Config::load().replay_seconds;
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(during_failure, before, "the previous file should still be readable");
        assert_eq!(saved_later, before + 5, "the draft should still be retried after a failure");
        assert!(reported, "applying settings did not report the write failure");
        assert!(app.status.is_none(), "the error stayed after the retry saved the settings");
    }

    #[test]
    fn ok_in_settings_keeps_a_microphone_mute_changed_since_it_opened() {
        let _settings = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        // The dialog holds a copy while recording hotkeys remain active.
        let mut draft = app.config.clone();
        draft.notifications = true;
        app.handle(&egui::Context::default(), Action::ToggleMicMute);
        assert!(app.config.mic_muted);
        app.apply_settings(draft);
        assert!(app.config.mic_muted, "OK restored the old mute state");
        assert!(app.config.notifications, "the edited setting was not applied");
    }

    #[test]
    fn ok_in_settings_applies_the_preview_rate() {
        let _settings = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        assert_eq!(app.config.preview_fps, 5, "the default");
        // Restarting the preview forgets the picture shown.
        app.texture_seq = Some(1);
        app.apply_settings(app.config.clone());
        assert_eq!(app.texture_seq, Some(1), "restarted with the rate unchanged");
        let mut draft = app.config.clone();
        draft.preview_fps = 30;
        app.apply_settings(draft);
        assert_eq!((app.config.preview_fps, app.texture_seq), (30, None));
    }

    #[test]
    fn ok_in_settings_does_not_swap_an_input_the_recording_reads() {
        // The mixer reads the inputs it was started with: a new one would move the meter while
        // the recording stays silent. The device is tried again when the next session starts.
        assert!(!restart_on_ok(false, true, true));
        assert!(restart_on_ok(false, true, false), "an input that failed is tried again");
        assert!(restart_on_ok(true, false, false));
        assert!(!restart_on_ok(false, false, false));
    }

    #[test]
    fn dragging_the_webcam_moves_or_resizes_it() {
        let area = (1920, 1080);
        let from = camera::overlay_rect(area, (640, 480), Place::default());
        // Moved 600 pixels left and 300 up, the size kept.
        let drag = CameraDrag { from, resize: false, moved: egui::Vec2::ZERO };
        let moved = camera::overlay_rect(area, (640, 480), drag.place(area, egui::vec2(-600.0, -300.0)));
        assert_eq!((moved.0, moved.1, moved.2, moved.3), (from.0 - 600, from.1 - 300, from.2, from.3));
        // By its corner, 192 pixels wider: the top left stays, the aspect too.
        let drag = CameraDrag { from: (100, 100, 576, 432), resize: true, moved: egui::Vec2::ZERO };
        let resized = camera::overlay_rect(area, (640, 480), drag.place(area, egui::vec2(192.0, 144.0)));
        assert_eq!(resized, (100, 100, 768, 576));
        // Past the size that fits, it stays that size at the same place: it slid right, then jumped left.
        let fits = camera::overlay_rect(area, (640, 480), drag.place(area, egui::vec2(900.0, 675.0)));
        for more in [1000.0, 1500.0, 4000.0] {
            let resized = camera::overlay_rect(area, (640, 480), drag.place(area, egui::vec2(more, more * 0.75)));
            assert_eq!(resized, fits, "dragged {more} pixels");
        }
        assert!(fits.0.abs_diff(100) <= 2 && fits.3 >= 1030, "{fits:?}");
    }

    #[test]
    fn a_hotkey_that_starts_or_stops_something_says_so() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set(Language::English);
        // (recording, replay buffer) before and after the hotkey.
        assert_eq!(hotkey_notice((false, false), (true, false)), Some(("Recording started", true)));
        assert_eq!(hotkey_notice((true, true), (false, true)), Some(("Recording stopped", false)));
        assert_eq!(hotkey_notice((true, false), (true, true)), Some(("Replay buffer started", true)));
        assert_eq!(hotkey_notice((false, true), (false, false)), Some(("Replay buffer stopped", false)));
        // Nothing changed (a pause, a screenshot, a start that failed): nothing to say.
        assert_eq!(hotkey_notice((true, false), (true, false)), None);
        assert_eq!(hotkey_notice((false, false), (false, false)), None);
        i18n::set(Language::Spanish);
    }

    #[test]
    fn push_to_talk_acts_on_press_and_release_the_others_on_press() {
        assert!(matches!(hotkey_action(Action::Talk(0, false), true), Some(Action::Talk(0, true))));
        assert!(matches!(hotkey_action(Action::Talk(1, true), false), Some(Action::Talk(1, false))));
        assert!(matches!(hotkey_action(Action::ToggleRecording, true), Some(Action::ToggleRecording)));
        // Letting go of Start / Stop must not stop the recording it just started.
        assert!(hotkey_action(Action::ToggleRecording, false).is_none());
        assert!(hotkey_action(Action::ToggleMicMute, false).is_none());
    }

    #[test]
    fn push_to_talk_lets_the_mic_through_only_while_held() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.config.mic_volume = 0.5;
        app.mic = Some(Input::idle(InputKind::Microphone));
        // What the mixer takes from the running input, and what a restarted input starts with.
        let mic_gain = |app: &App| {
            let live = app.mic.as_ref().unwrap().shared.gain();
            assert_eq!(live, app.channel(InputKind::Microphone).2);
            live
        };
        app.apply_mic_gain();
        assert_eq!(mic_gain(&app), 0.25, "without push-to-talk the mic is heard");
        app.set_push_to_talk(true);
        assert_eq!(mic_gain(&app), 0.0, "push-to-talk set and not held");
        app.handle(&ctx, Action::Talk(0, true));
        assert_eq!(mic_gain(&app), 0.25, "held");
        app.handle(&ctx, Action::Talk(0, false));
        assert_eq!(mic_gain(&app), 0.0, "let go");
        // Both combinations held: let go of one, the other still lets the mic through.
        app.handle(&ctx, Action::Talk(0, true));
        app.handle(&ctx, Action::Talk(1, true));
        app.handle(&ctx, Action::Talk(0, false));
        assert_eq!(mic_gain(&app), 0.25, "the second still held");
        app.handle(&ctx, Action::Talk(1, false));
        assert_eq!(mic_gain(&app), 0.0, "both let go");
        // Muted stays muted while held.
        app.config.mic_muted = true;
        app.handle(&ctx, Action::Talk(0, true));
        assert_eq!(mic_gain(&app), 0.0, "muted and held");
        app.config.mic_muted = false;
        // Hotkeys let go (Settings open) while held: the release never comes, so it is not
        // waited for, and push-to-talk starts again with the hotkey up.
        app.unbind_hotkeys();
        assert_eq!(mic_gain(&app), 0.25, "push-to-talk off while its hotkey is not registered");
        app.set_push_to_talk(true);
        assert_eq!(mic_gain(&app), 0.0, "on again, not held");
        // Off because the desktop said it has no key, which its first press proves wrong.
        app.set_push_to_talk(false);
        app.talk_keyless = true;
        app.set_status(talk_without_a_key(), None, true);
        app.handle_hotkey(&ctx, Action::Talk(0, true));
        assert_eq!(mic_gain(&app), 0.25, "held");
        assert!(app.status.is_none(), "still said to have no key");
        app.handle(&ctx, Action::Talk(0, false));
        assert_eq!(mic_gain(&app), 0.0, "let go");
    }

    #[test]
    fn push_to_talk_that_cannot_be_registered_does_not_silence_the_mic() {
        let registered = |first: Option<&str>, second: Option<&str>, failed: &[&str]| {
            let second = crate::config::SecondHotkeys { push_to_talk: second.map(Into::into), ..Default::default() };
            let hotkeys = Hotkeys { push_to_talk: first.map(Into::into), second, ..Default::default() };
            let (bindings, actions) = hotkey_bindings(&hotkeys);
            let failed: Vec<String> = failed.iter().map(|&f| f.into()).collect();
            !registered_talks(&bindings, &actions, &failed).is_empty()
        };
        assert!(registered(Some("F9"), None, &[]));
        assert!(registered(Some("F9"), None, &["Ctrl+Alt+R"]));
        // Taken by another application: nothing could ever let the mic through.
        assert!(!registered(Some("F9"), None, &["F9"]));
        assert!(!registered(None, None, &[]));
        // One of two taken: the other still works.
        assert!(registered(Some("F9"), Some("F10"), &["F9"]));
        assert!(!registered(Some("F9"), Some("F10"), &["F9", "F10"]));
        // The same as another action's: registered once, for that action.
        assert!(!registered(Some("Ctrl+Alt+R"), None, &[]));
        // Only the registered one counts, so a desktop that gives it no key turns push-to-talk off.
        let second = crate::config::SecondHotkeys { push_to_talk: Some("F10".into()), ..Default::default() };
        let hotkeys = Hotkeys { push_to_talk: Some("F9".into()), second, ..Default::default() };
        let (bindings, actions) = hotkey_bindings(&hotkeys);
        assert_eq!(registered_talks(&bindings, &actions, &["F9".into()]), [3], "Start / Stop, Pause, F9, F10");
        // Global hotkeys unavailable on this desktop.
        let mut app = test_app();
        app.config.hotkeys.push_to_talk = Some("F9".into());
        assert!(app.hotkeys.is_none());
        app.bind_hotkeys();
        assert_eq!(app.channel(InputKind::Microphone).2, 1.0);
    }

    #[test]
    fn hotkeys_stay_registered_while_settings_are_locked() {
        // Settings open while recording: everything there is locked, and Stop and Pause must
        // still work from a game.
        assert!(hotkeys_wanted(true, true));
        // Settings open otherwise: let go, so a combination can be typed there.
        assert!(!hotkeys_wanted(true, false));
        assert!(hotkeys_wanted(false, false));
        let mut app = test_app();
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::General, capturing: None });
        app.sync_hotkeys();
        assert!(!app.hotkeys_bound);
        app.settings = None;
        app.sync_hotkeys();
        assert!(app.hotkeys_bound);
    }

    #[test]
    fn the_camera_picture_is_put_on_screen_at_the_preview_rate() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        assert_eq!(app.config.preview_fps, 5);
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
        let shared = camera.shared.clone();
        app.camera = Some(camera);
        let picture = || CameraFrame { width: 2, height: 2, bgra: [10, 20, 30, 255].repeat(4) };
        shared.deliver(picture(), None);
        app.update_camera_texture(&ctx, false);
        assert_eq!(app.camera_seq, Some(1), "the first picture is not shown at once");
        assert!(app.camera_texture.is_some(), "no camera picture");
        let image = camera_image(&picture());
        assert_eq!((image.resolution(), image.pixels()[3]), ([2, 2], Color32::from_rgb(30, 20, 10)), "BGRA read as another order");
        // The window drawn again before the next is due (the mouse, the meters): it waits.
        let due = app.camera_due;
        assert!(due > Instant::now() + Duration::from_millis(150), "the next picture is not due a preview interval later");
        app.camera_due = Instant::now() + Duration::from_secs(60);
        shared.deliver(picture(), None);
        app.update_camera_texture(&ctx, false);
        assert_eq!(app.camera_seq, Some(1), "camera pictures put on screen faster than the preview's");
        // Once due it goes.
        app.camera_due = Instant::now();
        app.update_camera_texture(&ctx, false);
        assert_eq!(app.camera_seq, Some(2), "the newer picture never shows");
        // A camera that stopped loses its picture at once.
        shared.deliver(picture(), None);
        *shared.latest.lock().unwrap() = None;
        app.update_camera_texture(&ctx, false);
        assert!(app.camera_texture.is_none(), "the stopped camera's last picture stays on screen");
    }

    #[test]
    fn the_camera_picture_goes_with_the_screen_picture() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let interval = ms(200);
        // The first goes at once.
        assert_eq!(camera_picture_now(None, t, false, interval), Some(t + interval));
        // With a new screen picture, though not due: its own clock then waits 1.5 intervals.
        assert_eq!(camera_picture_now(Some(t + ms(200)), t + ms(20), true, interval), Some(t + ms(320)));
        // Without one, on its own clock.
        assert_eq!(camera_picture_now(Some(t + ms(200)), t + ms(120), false, interval), None);
        assert_eq!(camera_picture_now(Some(t + ms(200)), t + ms(197), false, interval), Some(t + ms(400)));
        // Its own clock came due just before a screen picture: from then on it goes with the
        // screen's every time, and its own clock never comes due between them.
        let mut due = camera_picture_now(Some(t), t, false, interval).unwrap();
        let mut now = t + ms(10);
        for _ in 0..10 {
            due = camera_picture_now(Some(due), now, true, interval).expect("left for a pass of its own");
            assert!(due > now + interval, "its own clock comes due before the next screen picture");
            now += interval;
        }
    }

    #[test]
    fn the_camera_picture_keeps_the_preview_rate_on_its_own_clock() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        // Shown on time, or a little late: the next is one interval after the one due.
        assert_eq!(next_camera_due(t, t, ms(200)), t + ms(200));
        assert_eq!(next_camera_due(t, t + ms(60), ms(200)), t + ms(200));
        // Shown a little early (woken just before): still one interval after the one due.
        assert_eq!(next_camera_due(t + ms(3), t, ms(200)), t + ms(203));
        // After a long while without pictures, from now, without catching up.
        assert_eq!(next_camera_due(t, t + ms(900), ms(200)), t + ms(1100));
    }

    #[cfg(windows)]
    #[test]
    fn an_audio_input_that_fails_during_a_session_is_told() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.system = Some(Input::broken(InputKind::System, "no output"));
        app.mic = Some(Input::broken(InputKind::Microphone, "unplugged"));
        let start = Instant::now();
        while !(input_failed(&app.system) && input_failed(&app.mic)) && start.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(5));
        }
        app.audio_ended();
        assert!(app.status.is_none(), "nothing is recorded");
        // No such window: a session with nothing to capture.
        let opts = SessionOptions { source: SourceId::Window(0), fps: 30, cursor: false, preview_fps: 5, record: None };
        app.rec = RecState::Active { session: Session::start(opts, None).unwrap(), mixer: None, recording: None, replay: true };
        let told = |app: &mut App| {
            app.audio_ended();
            app.status.take().map(|s| s.text)
        };
        // There is no output on this computer to miss (`system_devices` is empty).
        assert_eq!(told(&mut app).as_deref(), Some("Sin sonido de Mic/Aux: unplugged"));
        assert_eq!(told(&mut app), None, "once");
        // A recording started while the replay buffer runs has no microphone either.
        assert!(app.start_session(&ctx));
        assert_eq!(told(&mut app).as_deref(), Some("Sin sonido de Mic/Aux: unplugged"));
        // Plugged in again.
        app.mic = Some(Input::idle(InputKind::Microphone));
        assert_eq!(told(&mut app).as_deref(), Some("Vuelve el sonido de Mic/Aux."));
        assert_eq!(told(&mut app), None, "once");
        // The only output is unplugged, and then Settings is opened, which lists the devices again.
        app.system_devices = vec![audio::Device { id: "usb".into(), name: "USB".into() }];
        assert_eq!(told(&mut app).as_deref(), Some("Sin sonido de Audio del escritorio: no output"));
        app.system_devices.clear();
        assert_eq!(told(&mut app), None, "it is not back");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_replay_buffer_that_stopped_by_itself_can_still_be_saved() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.config.output_dir = std::env::temp_dir().join(format!("obs-lite-kept-replay-{}", std::process::id()));
        // A session with nothing to capture (no such window), with half a second in its replay buffer.
        let session = |app: &mut App| {
            let opts = SessionOptions { source: SourceId::Window(0), fps: 30, cursor: false, preview_fps: 5, record: None };
            let session = Session::start(opts, None).unwrap();
            let mut outputs = session.shared.outputs.lock().unwrap();
            outputs.set_replay(Some(10));
            for i in 0..15 {
                let packet = crate::media::Packet { data: vec![0; 8].into(), time: i * 333_333, duration: 333_333, key: i == 0, track: 0 };
                outputs.video(packet, || Ok(crate::fmp4::Format::Video { width: 64, height: 64, avcc: vec![1; 16] }));
            }
            drop(outputs);
            app.rec = RecState::Active { session, mixer: None, recording: None, replay: true };
        };
        // Stopped by the user: it is not wanted.
        session(&mut app);
        app.stop_replay(&ctx);
        assert!(!app.can_save_replay());
        // The game crashed.
        session(&mut app);
        app.stop_session(&ctx, StopReason::Ended);
        assert!(!app.is_replaying() && app.can_save_replay());
        let status = app.status.take().expect("told").text;
        assert!(status.ends_with("Aún puedes guardar la repetición."), "{status}");
        // It cannot be saved there: it is not lost.
        let dir = std::mem::replace(&mut app.config.output_dir, std::env::current_exe().unwrap());
        let save = |app: &mut App| {
            app.save_replay(&ctx);
            let start = Instant::now();
            while app.status.is_none() && start.elapsed() < Duration::from_secs(5) {
                app.poll(&ctx);
                thread::sleep(Duration::from_millis(5));
            }
            app.status.take().expect("a status")
        };
        assert!(save(&mut app).error && app.can_save_replay());
        app.config.output_dir = dir;
        let status = save(&mut app);
        assert!(!status.error && status.file.is_some_and(|file| file.is_file()), "{}", status.text);
        assert!(!app.can_save_replay(), "its memory is not given back");
        std::fs::remove_dir_all(&app.config.output_dir).unwrap();
    }

    #[test]
    fn a_recording_the_capture_cut_short_says_why_once_saved() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        for (error, expected) in [(Some("the screen was rotated"), "La captura se detuvo: the screen was rotated. Grabación guardada en"), (None, "Grabación guardada en")] {
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(PathBuf::from("rec.mp4"))).unwrap();
            (app.rec, app.capture_error) = (RecState::Saving(rx), error.map(str::to_owned));
            app.poll(&egui::Context::default());
            let status = app.status.take().expect("a status");
            assert!(status.text.starts_with(expected) && status.file.is_some(), "{}", status.text);
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_application_without_a_window_keeps_its_audio() {
        // This process has no window to list, as an application closed to the notification area.
        let ctx = egui::Context::default();
        let mut app = test_app();
        let exe = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(!capture::list_audio_apps().iter().any(|a| a.exe == exe));
        app.config.app_audio = Some(exe);
        app.config.system_audio = false;
        let pid = std::process::id();
        app.app_audio = Some(Input::idle(InputKind::Application(pid)));
        // No such window: the session ends at once, but the inputs are looked at before.
        app.selected = Some(SourceId::Window(0));
        app.start_session(&ctx);
        assert_eq!(app.app_audio.as_ref().map(|a| a.kind), Some(InputKind::Application(pid)), "its channel was dropped");
        // Nor when its capture is started again, as after an error.
        app.restart_app_audio();
        assert_eq!(app.captured_app(), Some(pid), "dropped when started again");
        // Another program in that process id now: the application did exit.
        app.config.app_audio = Some("exited.exe".into());
        (app.rec, app.selected) = (RecState::Idle, Some(SourceId::Window(0)));
        app.start_session(&ctx);
        assert!(app.app_audio.is_none());
    }

    #[test]
    fn a_camera_that_stopped_is_left_out_and_the_user_told() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.config.camera = Some(CameraConfig { device: "cam".into(), name: "Cam".into(), place: Place { x: 1.0, y: 1.0, width: 0.2 } });
        app.camera = Some(Camera::start_with(|_, _| Err("unplugged".into()), true, None));
        let start = Instant::now();
        while !app.camera.as_ref().unwrap().shared.ended() && start.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(5));
        }
        app.poll(&ctx);
        assert!(app.overlay().is_none(), "screenshots and new recordings would still get the camera");
        let status = app.status.as_ref().expect("a status");
        assert!(status.text.contains("unplugged"), "status: {}", status.text);
        // Plugged in again: it sends pictures.
        app.camera.as_ref().unwrap().shared.deliver(CameraFrame { width: 2, height: 2, bgra: vec![0; 16] }, None);
        app.poll(&ctx);
        assert!(app.overlay().is_some());
        let status = app.status.as_ref().expect("a status");
        assert!(!status.error && status.text == "La cámara vuelve a funcionar.", "status: {}", status.text);
    }

    #[test]
    fn application_audio_follows_the_application_to_its_new_process() {
        // (process captured, process of that application running now, capture failed)
        assert!(app_audio_stale(None, Some(2), false), "started after obs-lite");
        assert!(app_audio_stale(Some(1), Some(2), false), "restarted: a new process");
        assert!(app_audio_stale(Some(1), None, false), "exited: desktop audio must take it back");
        assert!(app_audio_stale(Some(1), Some(1), true), "its capture failed");
        assert!(!app_audio_stale(Some(1), Some(1), false));
        assert!(!app_audio_stale(None, None, false));
    }

    #[test]
    fn opening_the_add_menu_does_not_pick_a_source() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        app.config.region = Some(Region { x: 100, y: 100, width: 800, height: 600 });
        app.source_lost("gone".into());
        // The + menu lists the sources again: the region drawn on the window that went away
        // must not end up recording another source the user never chose.
        app.refresh_source_list();
        assert!(app.selected.is_none(), "{:?} chosen without the user", app.selected);
        // Choosing one does away with what was said of the last (this one says something of its own).
        app.select_source(&egui::Context::default(), SourceId::Window(1));
        assert_ne!(app.status.map(|s| s.text).as_deref(), Some("gone"));
    }

    #[test]
    fn separate_tracks_add_one_per_source_to_the_mix() {
        assert_eq!(audio_tracks(0, true), 0, "no sound, no track");
        assert_eq!(audio_tracks(1, true), 1, "one source is the mix");
        assert_eq!(audio_tracks(3, false), 1);
        assert_eq!(audio_tracks(3, true), 4);
    }

    #[test]
    fn a_recording_saved_whole_is_not_repaired_at_the_next_start() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        for (result, kept) in [(Ok(PathBuf::from("rec.mp4")), false), (Err("disk full".to_owned()), true)] {
            let mut app = test_app();
            app.config.recording_started(PathBuf::from("rec.mp4"));
            let (tx, rx) = mpsc::channel();
            tx.send(result).unwrap();
            app.rec = RecState::Saving(rx);
            app.poll(&ctx);
            assert_eq!(!app.config.unfinished.is_empty(), kept);
        }
    }

    #[test]
    fn a_session_that_ended_says_why() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let encoder = "could not start the H.264 encoder";
        for recording in [false, true] {
            // Without an error the source went away; with one, that error is what is shown.
            let gone = stop_message(&StopReason::Ended, None, recording).unwrap();
            let message = stop_message(&StopReason::Ended, Some(encoder), recording).unwrap();
            assert!(message.contains(encoder) && !message.contains(&gone[..gone.find(';').unwrap()]), "{message}");
        }
        let message = stop_message(&StopReason::EncoderFailed(encoder.into()), None, false).unwrap();
        assert!(message.contains(encoder), "{message}");
        assert!(stop_message(&StopReason::User, None, false).is_none());
    }

    #[test]
    fn a_saved_window_is_found_again_when_its_title_changed() {
        let window = |id, label: &str| Source { id: SourceId::Window(id), label: label.into() };
        let sources = vec![
            Source { id: SourceId::Monitor(1), label: "Display 1 (1920×1080)".into() },
            window(2, "#general | Server - Discord — Discord.exe"),
            window(3, "Page — Mozilla Firefox — firefox.exe"),
            window(4, "Mail — Mozilla Firefox — firefox.exe"),
            window(5, "Settings — ApplicationFrameHost.exe"),
            window(6, "Downloads — explorer.exe"),
            window(7, "Untitled — "),
        ];
        let found = |label| saved_source(&sources, label).map(|s| s.id);
        // The same name first, also with other windows of the application.
        assert_eq!(found("Mail — Mozilla Firefox — firefox.exe"), Some(SourceId::Window(4)));
        assert_eq!(found("Display 1 (1920×1080)"), Some(SourceId::Monitor(1)));
        // The same display, rotated since.
        assert_eq!(found("Display 1 (1080×1920)"), Some(SourceId::Monitor(1)));
        assert_eq!(found("Display 1 (1920×1080) DELL"), None);
        // Its title changed: the only window of the application.
        assert_eq!(found("#old | Server - Discord — discord.exe"), Some(SourceId::Window(2)));
        // Not which of several, nor a Store app or a folder (other applications): none.
        assert_eq!(found("Other — Mozilla Firefox — firefox.exe"), None);
        assert_eq!(found("Calculator — ApplicationFrameHost.exe"), None);
        assert_eq!(found("Pictures — explorer.exe"), None);
        // Not open, an application whose name could not be read, a display that is gone: none.
        assert_eq!(found("Chat — Slack.exe"), None);
        assert_eq!(found("Other — "), None);
        assert_eq!(found("Display 2 (1920×1080)"), None);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_closed_window_is_followed_only_to_a_new_one_of_its_process() {
        let sources: Vec<_> = [(1, "Game — game.exe"), (2, "Game — game.exe"), (3, "Game — game.exe"), (4, "Other — game.exe")]
            .map(|(id, label)| Source { id: SourceId::Window(id), label: label.into() })
            .into();
        let owner_of = |window| Some(if window == 2 { 20 } else { 10 });
        let found = |known: &[isize], owner| {
            let known: Vec<_> = known.iter().map(|&id| SourceId::Window(id)).collect();
            new_window(&sources, &known, Some("Game — game.exe"), owner, owner_of)
        };
        assert_eq!(found(&[1], Some(10)), Some(SourceId::Window(3)), "not the other process's");
        assert_eq!(found(&[1, 3], Some(10)), None);
        assert_eq!(found(&[1], None), Some(SourceId::Window(2)), "its process could not be read");
    }

    #[cfg(windows)]
    #[test]
    fn the_region_of_a_saved_source_that_is_not_there_waits_for_it() {
        let mut app = test_app();
        let region = Some(Region { x: 10, y: 10, width: 640, height: 360 });
        app.config.source_label = Some("Closed — closed.exe".into());
        app.config.region = region;
        app.pick_saved_source();
        assert_eq!((app.config.region, app.config.absent_region), (None, region), "recorded from another source");
        assert!(!app.on_saved_source(), "its name would be replaced by that of the one in its place");
        app.pick_saved_source();
        assert_eq!(app.config.absent_region, region, "forgotten at the second start without it");
        // It is there again: any source listed will do.
        let Some(label) = app.sources.first().map(|s| s.label.clone()) else { return };
        app.config.source_label = Some(label);
        app.pick_saved_source();
        assert_eq!((app.config.region, app.config.absent_region), (region, None));
        assert!(app.on_saved_source());
        // Another one chosen: it is no longer wanted.
        app.config.absent_region = region;
        app.select_source(&egui::Context::default(), SourceId::Window(0));
        assert_eq!((app.config.region, app.config.absent_region), (None, None));
    }

    #[test]
    fn saved_message_survives_a_source_that_is_gone() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut app = test_app();
        // The recorded window was closed: its handle no longer exists.
        app.selected = Some(SourceId::Window(0));
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(PathBuf::from("rec.mp4"))).unwrap();
        app.rec = RecState::Saving(rx);
        app.poll(&ctx);
        let status = app.status.as_ref().expect("status");
        assert!(status.text.starts_with("Grabación guardada"), "status: {}", status.text);
        assert_eq!(status.file.as_deref(), Some(std::path::Path::new("rec.mp4")));
        // A new window of the same name is looked for a moment (a game switching to full screen
        // opens one), then the closed window is no longer the source.
        #[cfg(not(target_os = "linux"))]
        {
            assert!(app.window_gone.is_some(), "a new window is not looked for");
            let now = Instant::now();
            app.window_gone = Some(WindowGone { until: now, next: now, known: Vec::new(), error: None });
            app.restart_preview(&ctx);
        }
        assert!(app.selected.is_none(), "the closed window is still shown as the source");
        let status = app.status.as_ref().expect("status");
        assert!(status.text.starts_with("Grabación guardada"), "status: {}", status.text);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_display_whose_capture_broke_off_is_tried_again_once() {
        let display = Some(SourceId::Monitor(1));
        assert!(retry_display(display, None));
        assert!(!retry_display(display, Some(Instant::now())), "over and over");
        assert!(retry_display(display, Instant::now().checked_sub(Duration::from_secs(6))), "the screen turned back later");
        assert!(!retry_display(Some(SourceId::Window(1)), None) && !retry_display(None, None), "a closed window");
        #[cfg(windows)]
        {
            let open = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
            assert!(retry_display(Some(SourceId::Window(open.0 as isize)), None), "the driver restarted");
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_display_back_with_another_handle_is_the_source_again() {
        use crate::platform::capture::{display_id, list_displays};
        // On macOS a real one can be number 1.
        const NO_DISPLAY: isize = 0x7fff_fff0;
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        let Some(screen) = list_displays().into_iter().next() else { return eprintln!("skipped, no screen") };
        let SourceId::Monitor(handle) = screen.id else { unreachable!() };
        let Some(id) = display_id(handle) else { return eprintln!("skipped, a screen with no monitor") };
        let region = Some(Region { x: 10, y: 10, width: 100, height: 100 });
        // By a handle from before it was disconnected; another one of the same name is connected.
        let old = Source { id: SourceId::Monitor(NO_DISPLAY), label: screen.label.clone() };
        app.sources = vec![old.clone()];
        (app.selected, app.config.region, app.config.source_label) = (Some(old.id), region, Some(old.label.clone()));
        app.display_id = Some("another of the same name".into());
        app.source_lost("gone".into());
        assert!(!app.find_display() && app.selected.is_none(), "another display was taken for it");
        assert!(app.display_gone.is_some(), "it is no longer looked for");
        app.display_gone.as_mut().unwrap().id = id.clone();
        assert!(app.find_display());
        assert_eq!((app.selected, app.config.region), (Some(screen.id), region));
        assert!(app.display_gone.is_none() && app.status.is_none(), "still said to be gone");
        // One that is there but cannot be captured is not looked for.
        app.source_lost("refused".into());
        assert!(app.display_gone.is_none());
        // One that stood in for the saved source, or was never chosen, comes back as that.
        for saved in [Some("Game — game.exe".to_owned()), None] {
            app.sources = vec![old.clone()];
            (app.selected, app.display_id, app.config.source_label) = (Some(old.id), Some(id.clone()), saved.clone());
            app.source_lost("gone".into());
            assert!(app.find_display());
            assert_eq!((app.selected, &app.config.source_label), (Some(screen.id), &saved));
        }
        // The saved display is there when the one that stood in for it goes.
        app.sources = vec![Source { id: SourceId::Monitor(NO_DISPLAY), label: "stand-in".into() }];
        (app.selected, app.display_id) = (Some(SourceId::Monitor(NO_DISPLAY)), Some("another".into()));
        (app.config.source_label, app.config.region, app.config.absent_region) = (Some(screen.label.clone()), None, region);
        app.source_lost("gone".into());
        assert!(app.find_display());
        assert_eq!((app.selected, app.config.region, app.config.absent_region), (Some(screen.id), region, None));
    }

    #[test]
    fn a_saved_display_is_found_by_its_name_in_every_language() {
        let source = |id, label: &str| Source { id: SourceId::Monitor(id), label: label.into() };
        for labels in [["Display 1 (1920×1080) DELL", "Display 2 (2560×1440) LG", "Display 2 (1440×2560) LG"], ["显示器 1（1920×1080）DELL", "显示器 2（2560×1440）LG (HDMI)", "显示器 2（1440×2560）LG (HDMI)"]] {
            let sources = [source(1, labels[0]), source(2, labels[1])];
            let found = |label: &str| saved_source(&sources, label).map(|s| s.id);
            assert_eq!(found(labels[2]), Some(SourceId::Monitor(2)), "turned: {}", labels[2]);
            assert_eq!(found("Game — game.exe"), None, "a display was taken for a window in {}", labels[0]);
            assert_eq!(found("Game 2 (LG) — game.exe"), None, "a display was taken for a window in {}", labels[0]);
        }
        // Saved in one language and listed in another, at another size: Settings could not save its
        // new name when the language changed, as another display stood in for it.
        let sources = [source(1, "Display 1 (1920×1080) DELL"), source(2, "Display 2 (2560×1440) LG")];
        let found = |label: &str| saved_source(&sources, label).map(|s| s.id);
        assert_eq!(found("Pantalla 2 (1920×1080) LG"), Some(SourceId::Monitor(2)));
        assert_eq!(found("显示器 2（1920×1080）LG"), Some(SourceId::Monitor(2)));
        assert_eq!(found("Pantalla 3 (1920×1080) OTHER"), None);
        // Another main monitor changes the numbers; on Linux the name says which one it is.
        assert_eq!(found("Display 1 (2560×1440) LG"), cfg!(target_os = "linux").then_some(SourceId::Monitor(2)));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_recording_does_not_start_on_a_window_that_is_gone() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.config.system_audio = false;
        app.selected = Some(SourceId::Window(0));
        app.picking_region = true;
        // The recording was said to start, with nothing in it.
        let (text, on) = app.handle_hotkey(&ctx, Action::ToggleRecording).expect("nothing said");
        assert!(!on && text.starts_with("La fuente ya no"), "{text}");
        assert!(matches!(app.rec, RecState::Idle));
        assert!(app.window_gone.is_some(), "its new window is still looked for");
        assert!(!app.picking_region, "a region drawn from now on would not be recorded");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_failed_save_is_still_said_once_its_window_is_gone() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        for failed_after in [true, false] {
            let mut app = test_app();
            app.selected = Some(SourceId::Window(0));
            app.set_status("old error", None, true);
            app.restart_preview(&ctx);
            if failed_after {
                app.set_status("disk full", None, true);
            }
            let gone = app.window_gone.as_mut().expect("a new window is looked for");
            (gone.until, gone.next) = (Instant::now(), Instant::now());
            app.restart_preview(&ctx);
            let text = &app.status.as_ref().unwrap().text;
            // An error from before the window closed gives way to what happened to the source.
            assert!(if failed_after { text == "disk full" } else { text.starts_with("La fuente ya no") }, "status: {text}");
        }
    }

    #[test]
    fn a_hotkey_that_cannot_start_says_why() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut app = test_app();
        // The recording just stopped is still being written: neither can start yet.
        let (_saving, rx) = mpsc::channel();
        app.rec = RecState::Saving(rx);
        for action in [Action::ToggleRecording, Action::ToggleReplay] {
            app.set_status("Guardando grabación…", None, false);
            let (text, on) = app.handle_hotkey(&ctx, action).expect("nothing said");
            assert!(text.starts_with("Espera a que se guarde") && !on, "{text}");
            assert_eq!(app.status.as_ref().unwrap().text, text, "the status bar says it too");
        }
        // No source, and no replay buffer to save; asked twice, said twice.
        app.rec = RecState::Idle;
        for action in [Action::ToggleRecording, Action::SaveReplay, Action::SaveReplay] {
            assert!(app.handle_hotkey(&ctx, action).is_some());
        }
        // One with nothing to say leaves the message there was, even an error.
        app.set_status("disk full", None, true);
        assert!(app.handle_hotkey(&ctx, Action::ToggleMicMute).is_none());
        assert_eq!(app.status.as_ref().unwrap().text, "disk full");
    }

    #[test]
    fn a_file_saved_at_the_same_moment_does_not_hide_a_failed_save() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.spawn_job(&ctx, || failed("disk full".into()));
        app.spawn_job(&ctx, || saved("replay saved".into(), PathBuf::from("replay.mp4")));
        while !app.jobs.iter().all(JoinHandle::is_finished) {
            thread::sleep(Duration::from_millis(1));
        }
        app.poll(&ctx);
        assert_eq!(app.status.as_ref().unwrap().text, "disk full");
    }

    #[test]
    fn the_window_place_is_kept_while_shown_normally_and_not_while_minimized() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        // A 1.5 screen scale: egui's points are the desktop's pixels / 1.5.
        // `outer` is None where the desktop does not tell where the window is (Wayland).
        let pass = |app: &mut App, minimized: bool, maximized: bool, outer: Option<Rect>, inner: Rect| {
            let info = egui::ViewportInfo {
                native_pixels_per_point: Some(1.5),
                outer_rect: outer,
                inner_rect: outer.map(|_| inner),
                minimized: Some(minimized),
                maximized: Some(maximized),
                fullscreen: Some(false),
                ..Default::default()
            };
            let mut input = egui::RawInput { screen_rect: Some(inner), ..Default::default() };
            input.viewports.insert(egui::ViewportId::ROOT, info);
            let mut output = ctx.run_ui(input, |ui| app.track_window_place(ui.ctx()));
            output.textures_delta.clear(); // no renderer
        };
        let normal = Rect::from_min_size(egui::pos2(200.0, 100.0), vec2(1000.0, 700.0));
        pass(&mut app, false, false, Some(normal), normal.shrink(5.0));
        let kept = WindowPlace { position: cfg!(windows).then_some([300, 150]), size: [990.0, 690.0], maximized: false };
        assert_eq!(app.window_place, Some(kept));
        // Maximized: the size and place to restore to stay.
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        pass(&mut app, false, true, Some(screen), screen);
        assert_eq!(app.window_place, Some(WindowPlace { maximized: true, ..kept }));
        // Minimized (to the tray, say) it is not where it should open again.
        pass(&mut app, true, false, None, Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::ZERO));
        assert_eq!(app.window_place, Some(WindowPlace { maximized: true, ..kept }));
        // Where the window's position is not known, its size still is.
        pass(&mut app, false, false, None, Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 750.0)));
        assert_eq!(app.window_place.map(|w| (w.size, w.maximized)), Some(([1100.0, 750.0], false)));
    }

    #[test]
    fn settings_page_names_and_the_general_heading_are_translated() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set(Language::Russian);
        let mut app = test_app();
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::General, capturing: None });
        let ctx = egui::Context::default();
        let frame = eframe::Frame::_new_kittest();
        let mut shapes = Vec::new();
        for _ in 0..4 {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| app.settings_dialog(ui.ctx(), &frame));
            output.textures_delta.clear(); // no renderer
            shapes = output.shapes;
        }
        let mut texts = Vec::new();
        let mut pending: Vec<egui::Shape> = shapes.into_iter().map(|s| s.shape).collect();
        while let Some(shape) = pending.pop() {
            match shape {
                egui::Shape::Vec(inner) => pending.extend(inner),
                egui::Shape::Text(t) => texts.push(t.galley.text().to_owned()),
                _ => {}
            }
        }
        i18n::set(Language::Spanish);
        assert_eq!(texts.iter().filter(|s| *s == "Общие").count(), 2, "the page button and heading: {texts:?}");
        assert!(texts.iter().any(|s| s == "Аудио"), "the Audio page button: {texts:?}");
        assert!(!texts.iter().any(|s| s == "General" || s == "Audio"));
    }

    #[test]
    fn the_settings_dialog_keeps_its_width_on_every_page_in_every_language() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let pages = [
            SettingsPage::General,
            SettingsPage::Output,
            SettingsPage::ReplayBuffer,
            SettingsPage::Popup,
            SettingsPage::Audio,
            SettingsPage::Video,
            SettingsPage::Hotkeys,
            SettingsPage::Advanced,
        ];
        // The Hotkeys page also while its first and last rows wait for a key, and while a second
        // combination is being added (row 13: push-to-talk's).
        let cases = pages.map(|page| (page, None)).into_iter().chain([(SettingsPage::Hotkeys, Some(0)), (SettingsPage::Hotkeys, Some(6)), (SettingsPage::Hotkeys, Some(13))]);
        let cases: Vec<_> = cases.collect();
        for language in Language::ALL {
            i18n::set(language);
            let mut widths = Vec::new();
            for &(page, capturing) in &cases {
                let mut app = test_app();
                app.settings = Some(SettingsDialog { draft: Config::default(), page, capturing });
                let ctx = egui::Context::default();
                apply_theme(&ctx); // the spacing users see
                // And the fonts: Segoe UI on Windows.
                apply_language(&ctx, Some(language), crate::platform::sys::ui_fonts(), crate::platform::sys::cjk_font);
                let frame = eframe::Frame::_new_kittest();
                let mut shapes = Vec::new();
                // The first passes size the dialog.
                for _ in 0..4 {
                    let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))), ..Default::default() };
                    let mut output = ctx.run_ui(input, |ui| app.settings_dialog(ui.ctx(), &frame));
                    output.textures_delta.clear(); // no renderer
                    shapes = output.shapes;
                }
                let rect = ctx.memory(|m| m.area_rect(egui::Id::unique("settings"))).expect("the dialog was shown");
                widths.push(rect.width());
                let mut pending: Vec<egui::Shape> = shapes.into_iter().map(|c| c.shape).collect();
                while let Some(shape) = pending.pop() {
                    match shape {
                        egui::Shape::Vec(inner) => pending.extend(inner),
                        egui::Shape::Text(t) => assert!(!t.galley.elided, "{language:?} {page:?}: {:?} is cut", t.galley.text()),
                        _ => {}
                    }
                }
            }
            assert!(widths.iter().all(|&w| w == widths[0]), "{language:?}: {widths:?}");
        }
        i18n::set(Language::Spanish);
    }

    #[test]
    fn a_long_status_keeps_the_timer_and_cpu_inside_the_window() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        for language in Language::ALL {
            i18n::set(language);
            // The bundled font (Linux, macOS) and, on Windows, the system's.
            let fonts = if cfg!(windows) { vec![None, crate::platform::sys::ui_fonts()] } else { vec![None] };
            for (width, fonts) in [900.0, 1180.0].into_iter().flat_map(|w| fonts.iter().map(move |f| (w, f.clone()))) {
                for saved_file in [false, true] {
                    let mut app = test_app();
                    let text = "A long save error or recording path ".repeat(30);
                    app.status = Some(if saved_file { saved(text, PathBuf::from("rec.mp4")) } else { failed(text) });
                    app.cpu.percent = 12.3;
                    let ctx = egui::Context::default();
                    apply_language(&ctx, Some(language), fonts.clone(), crate::platform::sys::cjk_font);
                    let mut output = None;
                    // The fonts change at the second pass.
                    for _ in 0..2 {
                        let input = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 620.0))),
                            ..Default::default()
                        };
                        let mut pass = ctx.run_ui(input, |ui| {
                            egui::Panel::bottom("status")
                                .frame(egui::Frame::new().inner_margin(Margin::symmetric(10, 4)))
                                .show(ui, |ui| app.status_bar(ui));
                        });
                        pass.textures_delta.clear(); // No renderer in this test.
                        output = Some(pass);
                    }
                    let mut pending: Vec<_> = output.unwrap().shapes.into_iter().map(|s| s.shape).collect();
                    let mut timer = None;
                    let mut cpu = None;
                    let mut link = None;
                    while let Some(shape) = pending.pop() {
                        match shape {
                            egui::Shape::Vec(inner) => pending.extend(inner),
                            egui::Shape::Text(t) => {
                                // egui lays labels out in whole points, so a text can overhang its place by a
                                // fraction of a point.
                                let rect = t.galley.rect.translate(t.pos.to_vec2()).shrink(0.5);
                                assert!(rect.left() >= 10.0 && rect.right() <= width - 10.0 && rect.top() >= 580.0 && rect.bottom() <= 616.0,
                                    "{language:?}, width {width}: {} at {rect:?}", t.galley.text());
                                match t.galley.text() {
                                    "00:00:00" => timer = Some(rect),
                                    "CPU: 12.3%" => cpu = Some(rect),
                                    text if text == tr!("Mostrar en la carpeta", "Show in folder") => link = Some(rect),
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                    let (timer, cpu) = (timer.expect("timer drawn"), cpu.expect("CPU drawn"));
                    assert!(!timer.intersects(cpu));
                    // A saved file's link stays whole and in sight, left of the CPU.
                    assert_eq!(link.is_some(), saved_file, "{language:?}");
                    if let Some(link) = link {
                        assert!(link.right() < cpu.left(), "{language:?}, width {width}: {link:?} reaches the CPU at {cpu:?}");
                    }
                }
            }
        }
        i18n::set(Language::Spanish);
    }

    /// The cursor with the pointer over `text`, drawn by `draw`.
    fn cursor_over(text: &str, mut draw: impl FnMut(&mut egui::Ui)) -> egui::CursorIcon {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let screen = Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1180.0, 800.0)));
        let mut place = None;
        // The first passes lay it out and say where the text is.
        for _ in 0..3 {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: screen, ..Default::default() }, &mut draw);
            output.textures_delta.clear(); // No renderer in this test.
            let mut pending: Vec<_> = output.shapes.into_iter().map(|s| s.shape).collect();
            while let Some(shape) = pending.pop() {
                match shape {
                    egui::Shape::Vec(inner) => pending.extend(inner),
                    egui::Shape::Text(t) if t.galley.text() == text => place = Some(t.galley.rect.translate(t.pos.to_vec2()).center()),
                    _ => {}
                }
            }
        }
        let at = place.unwrap_or_else(|| panic!("{text:?} is not drawn"));
        let input = egui::RawInput { screen_rect: screen, events: vec![egui::Event::PointerMoved(at)], ..Default::default() };
        let mut output = ctx.run_ui(input, &mut draw);
        output.textures_delta.clear();
        output.platform_output.cursor_icon
    }

    #[test]
    fn clickable_texts_show_the_pointing_hand() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set(Language::English);
        let mut app = test_app();
        app.status = Some(saved("Recording saved to 'rec.mp4'".into(), PathBuf::from("rec.mp4")));
        app.cpu.percent = 12.3;
        let mut status_bar = |ui: &mut egui::Ui| {
            egui::Panel::bottom("status").show(ui, |ui| app.status_bar(ui));
        };
        for link in ["Show in folder", "Recording saved to 'rec.mp4'"] {
            assert_eq!(cursor_over(link, &mut status_bar), egui::CursorIcon::PointingHand, "{link}");
        }
        // A text that does nothing does not look like a link (it can still be selected).
        assert_eq!(cursor_over("CPU: 12.3%", &mut status_bar), egui::CursorIcon::Text);

        let mut app = test_app();
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::General, capturing: None });
        let frame = eframe::Frame::_new_kittest();
        let cursor = cursor_over("Report a bug", |ui: &mut egui::Ui| app.settings_dialog(ui.ctx(), &frame));
        assert_eq!(cursor, egui::CursorIcon::PointingHand);
        i18n::set(Language::Spanish);
    }

    #[test]
    fn chinese_or_japanese_without_a_font_shows_in_english() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let warning = apply_language(&ctx, Some(Language::Japanese), None, |_| None);
        assert_eq!(i18n::current(), Language::English);
        assert!(warning.is_some_and(|w| w.contains("Japanese")));
        let warning = apply_language(&ctx, Some(Language::German), None, |_| panic!("German needs no extra font"));
        assert_eq!((warning, i18n::current()), (None, Language::German));
        i18n::set(Language::Spanish);
    }

    #[test]
    fn sizes_read_as_the_file_manager_shows_them() {
        assert_eq!(size_text(0), "0.0 MB");
        assert_eq!(size_text(400 << 10), "0.4 MB");
        assert_eq!(size_text(5_557_452), "5.3 MB");
        assert_eq!(size_text(300 << 20), "300 MB");
        assert_eq!(size_text((1 << 30) - (1 << 20)), "1023 MB");
        assert_eq!(size_text(1 << 30), "1.0 GB");
        assert_eq!(size_text(1_288_490_189), "1.2 GB");
        assert_eq!(size_text(85 << 30), "85 GB");
        assert_eq!(size_text(2 << 40), "2.0 TB");
    }

    #[test]
    fn titles_have_a_font_with_or_without_the_systems() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        // Windows always has Segoe UI; Linux and macOS keep the bundled font.
        assert_eq!(crate::platform::sys::ui_fonts().is_some(), cfg!(windows));
        for fonts in [None, crate::platform::sys::ui_fonts()] {
            let system = fonts.is_some();
            let ctx = egui::Context::default();
            apply_language(&ctx, Some(Language::Russian), fonts, |_| None);
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
            let definitions = ctx.fonts(|f| f.definitions().clone());
            let first = |family: egui::FontFamily| definitions.families[&family][0].clone();
            assert_eq!(first(egui::FontFamily::Proportional) == "ui", system);
            assert_eq!(first(egui::FontFamily::Name(TITLE_FONT.into())) == "ui semibold", system);
            // Every language's own letters are in it (Russian here; Chinese and Japanese add their own font).
            let title = FontId::new(14.0, egui::FontFamily::Name(TITLE_FONT.into()));
            assert!(ctx.fonts_mut(|f| f.has_glyphs(&title, tr!("Ajustes", "Settings"))));
        }
        i18n::set(Language::Spanish);
    }

    #[test]
    fn the_system_font_draws_chinese_and_japanese() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        for language in [Language::Japanese, Language::ChineseSimplified, Language::ChineseTraditional] {
            // Not every machine has one; then the test above covers what happens.
            let Some((font, face)) = crate::platform::sys::cjk_font(language) else { continue };
            // Also with the number of a style, as fontconfig gives with a variable font.
            for index in [face, face | 4 << 16] {
                let ctx = egui::Context::default();
                assert_eq!(apply_language(&ctx, Some(language), None, |_| Some((font.clone(), index))), None);
                // Fonts change at the next pass.
                ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
                let font_id = FontId::proportional(14.0);
                assert!(ctx.fonts_mut(|f| f.has_glyphs(&font_id, language.name())), "{language:?}");
                assert!(ctx.fonts_mut(|f| f.has_glyphs(&font_id, tr!("Ajustes", "Settings"))), "{language:?}");
            }
        }
        i18n::set(Language::Spanish);
    }

    #[test]
    fn a_recording_cut_short_is_repaired_at_start_up() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("obs-lite-recover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cut.mp4");
        // Writing stopped inside the last fragment's data.
        let (mut file, _, _) = crate::mp4::tests::fragmented();
        file.truncate(file.len() - 42);
        std::fs::write(&path, file).unwrap();

        // Repairs it, as the first passes after a start.
        let start = |unfinished: &[PathBuf], tried: bool| {
            let mut app = test_app();
            app.config.unfinished = unfinished.iter().map(|path| Unfinished { path: path.clone(), tried }).collect();
            app.config.save().unwrap();
            app.to_repair = unfinished.iter().cloned().collect();
            app.repair_recordings();
            let on_disk = Config::load().unfinished;
            while app.repairing.is_some() {
                app.repair_recordings();
                thread::sleep(Duration::from_millis(1));
            }
            (app, on_disk)
        };
        let gone = dir.join("gone.mp4");
        let elsewhere = dir.join("unplugged").join("cut.mp4");
        let (app, on_disk) = start(&[path.clone(), gone.clone(), elsewhere.clone()], false);
        // Marked on disk before the repair: a file that crashed it would crash every start.
        assert_eq!(on_disk.iter().map(|u| u.tried).collect::<Vec<_>>(), [true, false, false]);
        let status = app.status.as_ref().expect("a status");
        assert!(status.text.starts_with("Se recuperó la grabación interrumpida"), "status: {}", status.text);
        assert_eq!(status.file.as_deref(), Some(path.as_path()));
        assert!(!crate::mp4::repair(&path).unwrap(), "now a regular MP4");
        // The one on a drive that is not plugged in now is tried again at the next start.
        assert_eq!(app.config.unfinished, [Unfinished { path: elsewhere.clone(), tried: false }]);
        assert_eq!(Config::load().unfinished, app.config.unfinished, "forgotten if Windows shuts down before the exit");

        // The repair did not end last time: once more, and no more if it does not end now either.
        let (app, on_disk) = start(std::slice::from_ref(&elsewhere), true);
        assert_eq!((on_disk, app.config.unfinished.len()), (Vec::new(), 1));
        // A recording that finished (so is regular), or that is gone: nothing to say.
        let (app, _) = start(&[path.clone(), gone], false);
        assert!(app.status.is_none() && app.config.unfinished.iter().all(|u| u.path == elsewhere));
        std::fs::remove_dir_all(&dir).unwrap();
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("obs-lite-test-{}", std::process::id())));
    }

    #[test]
    fn a_repair_with_no_room_for_the_index_is_not_tried_again() {
        use std::io::{Error, ErrorKind};
        let path = std::env::temp_dir().join("rec.mp4");
        assert!(repair_given_up(&ErrorKind::FileTooLarge.into(), &path));
        // Windows says so of a file at FAT32's limit, with the drive far from full.
        if crate::platform::sys::free_space(&std::env::temp_dir()).is_some_and(|free| free > 1 << 30) {
            assert!(repair_given_up(&Error::from(ErrorKind::StorageFull), &path));
        }
        assert!(!repair_given_up(&Error::from(ErrorKind::StorageFull), Path::new("/no such drive/rec.mp4")));
    }

    /// One pass of the settings dialog with `events` as input.
    fn settings_pass(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) {
        let frame = eframe::Frame::_new_kittest();
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| app.settings_dialog(ui.ctx(), &frame));
        output.textures_delta.clear();
    }

    /// One pass of the Sources dock with `events` as input; the texts drawn, and where.
    fn sources_pass(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
        let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| app.sources_dock(ui));
        output.textures_delta.clear();
        let mut texts = Vec::new();
        let mut pending: Vec<egui::Shape> = output.shapes.into_iter().map(|c| c.shape).collect();
        while let Some(shape) = pending.pop() {
            match shape {
                egui::Shape::Vec(inner) => pending.extend(inner),
                egui::Shape::Text(t) => texts.push((t.galley.text().to_owned(), t.visual_bounding_rect().center())),
                _ => {}
            }
        }
        texts
    }

    /// A click of `button` at `at`: pressed in one pass, released in the next.
    fn click(ctx: &egui::Context, app: &mut App, at: egui::Pos2, button: egui::PointerButton) -> Vec<(String, egui::Pos2)> {
        let event = |pressed| egui::Event::PointerButton { pos: at, button, pressed, modifiers: egui::Modifiers::NONE };
        sources_pass(ctx, app, vec![egui::Event::PointerMoved(at), event(true)]);
        sources_pass(ctx, app, vec![event(false)]);
        sources_pass(ctx, app, Vec::new())
    }

    #[test]
    fn a_source_is_changed_by_right_clicking_it() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        app.sources = vec![Source { id: SourceId::Monitor(1), label: "Display 1".into() }];
        app.selected = Some(SourceId::Monitor(1));
        app.config.camera = Some(CameraConfig { device: "cam".into(), name: "Cam".into(), place: Place::default() });
        let ctx = egui::Context::default();
        sources_pass(&ctx, &mut app, Vec::new());
        let texts = sources_pass(&ctx, &mut app, Vec::new());
        let find = |texts: &[(String, egui::Pos2)], start: &str| texts.iter().find(|(t, _)| t.starts_with(start)).map(|(_, at)| *at);
        let remove = tr!("Quitar cámara", "Remove Camera");
        assert!(find(&texts, remove).is_none(), "no options before the right click");
        // Right-click the camera's row, then its option.
        let row = find(&texts, tr!("Dispositivo de captura de vídeo", "Video Capture Device")).expect("camera row drawn");
        let texts = click(&ctx, &mut app, row, egui::PointerButton::Secondary);
        let option = find(&texts, remove).expect("the camera's options open on a right click");
        assert!(find(&texts, tr!("Seleccionar región…", "Select Region…")).is_none(), "only the camera's options");
        click(&ctx, &mut app, option, egui::PointerButton::Primary);
        assert!(app.config.camera.is_none(), "the camera was not removed");
        // The screen's row has its own.
        let texts = sources_pass(&ctx, &mut app, Vec::new());
        let row = find(&texts, tr!("Captura de pantalla", "Display Capture")).expect("source row drawn");
        let texts = click(&ctx, &mut app, row, egui::PointerButton::Secondary);
        assert!(find(&texts, tr!("Seleccionar región…", "Select Region…")).is_some());
    }

    #[test]
    fn escape_while_waiting_for_a_hotkey_keeps_the_dialog_open() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: Some(0) });
        let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let ctx = egui::Context::default();
        settings_pass(&ctx, &mut app, Vec::new());
        settings_pass(&ctx, &mut app, vec![escape.clone()]);
        let dialog = app.settings.as_ref().expect("still open");
        assert!(dialog.capturing.is_none(), "the wait for a hotkey ended");
        // Another Escape, with no wait, closes it.
        settings_pass(&ctx, &mut app, vec![escape]);
        assert!(app.settings.is_none());
    }

    #[test]
    fn a_key_alone_is_taken_only_for_push_to_talk() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        // Rows: Start / Stop Recording is the first, push-to-talk the last (6).
        // Each row's hotkey before, and the one wanted after.
        for (lone, row, before, wanted) in [
            (egui::Key::AltRight, 0, Some("Ctrl+Alt+R"), None),
            (egui::Key::ControlLeft, 0, Some("Ctrl+Alt+R"), None),
            (egui::Key::AltRight, 6, None, cfg!(windows).then_some("AltRight")),
            (egui::Key::ControlLeft, 6, None, cfg!(windows).then_some("ControlLeft")),
            (egui::Key::CapsLock, 6, None, cfg!(windows).then_some("CapsLock")),
        ] {
            let key = |pressed| egui::Event::Key { key: lone, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
            let mut app = test_app();
            app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: Some(row) });
            settings_pass(&ctx, &mut app, Vec::new());
            settings_pass(&ctx, &mut app, vec![key(true)]);
            settings_pass(&ctx, &mut app, vec![key(false)]);
            let dialog = app.settings.as_ref().unwrap();
            let hotkeys = &dialog.draft.hotkeys;
            let set = if row == 0 { hotkeys.record.as_deref() } else { hotkeys.push_to_talk.as_deref() };
            if wanted.is_some() {
                assert_eq!(set, wanted);
                assert!(dialog.capturing.is_none(), "the wait ended");
            } else {
                assert_eq!(set, before, "a key alone was taken");
                assert_eq!(dialog.capturing, Some(row), "still waiting for a combination");
            }
        }
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn a_hotkey_with_super_is_not_saved_without_that_modifier() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        for super_key in [egui::Key::SuperLeft, egui::Key::SuperRight] {
            for held_before in [false, true] {
                for key in [egui::Key::F9, egui::Key::R] {
                    let ctx = egui::Context::default();
                    let mut app = test_app();
                    app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: None });
                    let event = |key, pressed, modifiers| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
                    if held_before {
                        settings_pass(&ctx, &mut app, vec![event(super_key, true, egui::Modifiers::NONE)]);
                    }
                    app.settings.as_mut().unwrap().capturing = Some(0);
                    settings_pass(&ctx, &mut app, Vec::new());
                    if !held_before {
                        settings_pass(&ctx, &mut app, vec![event(super_key, true, egui::Modifiers::NONE)]);
                    }
                    // egui's modifier flags on Windows/Linux do not include Super.
                    settings_pass(&ctx, &mut app, vec![event(key, true, egui::Modifiers::CTRL)]);
                    let dialog = app.settings.as_ref().unwrap();
                    assert_eq!(dialog.draft.hotkeys.record.as_deref(), Some("Ctrl+Alt+R"), "{super_key:?}, held before: {held_before}, {key:?}");
                    assert_eq!(dialog.capturing, Some(0));
                    settings_pass(&ctx, &mut app, vec![event(key, false, egui::Modifiers::CTRL), event(super_key, false, egui::Modifiers::CTRL)]);
                    settings_pass(&ctx, &mut app, vec![event(key, true, egui::Modifiers::CTRL)]);
                    let expected = format!("Ctrl+{}", key.name());
                    assert_eq!(app.settings.as_ref().unwrap().draft.hotkeys.record.as_deref(), Some(expected.as_str()));
                    assert!(app.settings.as_ref().unwrap().capturing.is_none());
                }
            }
        }
        // Super and the actual key can be pressed and let go within one window pass.
        let mut wait = KeyWait::default();
        let event = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        assert_eq!(wait.frame(&[event(egui::Key::SuperLeft, true), event(egui::Key::F9, true), event(egui::Key::F9, false), event(egui::Key::SuperLeft, false)], false, false), None);
        assert_eq!(wait.frame(&[event(egui::Key::F9, true)], false, false), Some(Some("F9".into())));
    }

    #[test]
    fn choosing_a_hotkey_does_not_do_what_the_window_does_with_it() {
        use egui::Key::{Equals, Minus, Num0, Q};
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        for (key, alt, shift) in [(Q, false, false), (Q, true, false), (Q, false, true), (Minus, false, false), (Equals, false, false), (Num0, true, false)] {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(1.2);
            let mut app = test_app();
            app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: Some(0) });
            settings_pass(&ctx, &mut app, Vec::new());
            // Cmd, on macOS, is the one these go with.
            let mac = cfg!(target_os = "macos");
            let modifiers = egui::Modifiers { ctrl: !mac, command: true, alt, shift, mac_cmd: mac };
            let events = vec![egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }];
            let frame = eframe::Frame::_new_kittest();
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| app.settings_dialog(ui.ctx(), &frame));
            output.textures_delta.clear();
            let closes = output.viewport_output.values().any(|v| v.commands.contains(&egui::ViewportCommand::Close));
            settings_pass(&ctx, &mut app, Vec::new());
            assert!(!closes && ctx.zoom_factor() == 1.2, "{key:?}, Alt {alt}, Shift {shift}: closes {closes}, zoom {}", ctx.zoom_factor());
            let dialog = app.settings.as_ref().unwrap();
            // Linux takes no hotkey with a sign: the field goes on waiting.
            let taken = hotkeys::format(modifiers, key).is_some();
            assert_eq!((dialog.capturing.is_none(), dialog.draft.hotkeys.record != Config::default().hotkeys.record), (taken, taken), "{key:?}");
        }
    }

    #[test]
    fn a_key_alone_is_one_let_go_with_no_other_pressed_since_the_wait_began() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        use egui::Key::{AltLeft, AltRight, C, ControlLeft, Exclamationmark, Num1, ShiftLeft, T, V};
        let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        // The key on the 1 key, named after the modifiers held.
        let one = |key, pressed| egui::Event::Key { key, physical_key: Some(Num1), pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let shift_one = || vec![vec![key(ShiftLeft, true)], vec![one(Exclamationmark, true)], vec![key(ShiftLeft, false)], vec![one(Num1, false)]];
        let ctrl_alone = [vec![key(ControlLeft, true)], vec![key(ControlLeft, false)]];
        // Push-to-talk's hotkey (row 6) waits; each frame's keys, and what is set.
        for (frames, wanted) in [
            // Shift+T is refused: letting go of Shift afterwards does not make Shift alone.
            (vec![vec![key(ShiftLeft, true)], vec![key(T, true), key(T, false)], vec![key(ShiftLeft, false)]], None),
            // AltGr, with Windows' made-up Left Ctrl let go before Right Alt.
            (vec![vec![key(ControlLeft, true), key(AltRight, true)], vec![key(ControlLeft, false)], vec![key(AltRight, false)]], cfg!(windows).then_some("AltRight")),
            // A key held before the wait began, let go during it, then pressed and let go alone.
            (vec![vec![key(ShiftLeft, false)], vec![key(ShiftLeft, true)], vec![key(ShiftLeft, false)]], cfg!(windows).then_some("ShiftLeft")),
            // A refused key let go first, then a key alone.
            (vec![vec![key(T, true)], vec![key(T, false)], vec![key(ControlLeft, true)], vec![key(ControlLeft, false)]], cfg!(windows).then_some("ControlLeft")),
            // The window left with Alt down (Alt+Tab): the made-up release that comes with leaving
            // is not Alt alone; a key alone once back is.
            (vec![vec![key(AltLeft, true)], vec![key(AltLeft, false), egui::Event::WindowFocused(false)], vec![egui::Event::WindowFocused(true), key(ControlLeft, true)], vec![key(ControlLeft, false)]], cfg!(windows).then_some("ControlLeft")),
            // Ctrl+C, which egui turns into Copy, with Ctrl let go first.
            (vec![vec![key(ControlLeft, true)], vec![egui::Event::Copy], vec![key(ControlLeft, false)], vec![key(C, false)]], None),
            // Ctrl+V with nothing to paste: egui tells only the V let go.
            (vec![vec![key(ControlLeft, true)], vec![key(V, false)], vec![key(ControlLeft, false)]], None),
            // The same with Ctrl let go just before V, in one frame; then Shift alone is taken.
            (vec![vec![key(ControlLeft, true)], vec![key(ControlLeft, false), key(V, false)], vec![key(ShiftLeft, true)], vec![key(ShiftLeft, false)]], cfg!(windows).then_some("ShiftLeft")),
            // Ctrl alone, then T pressed and let go, all in one frame: Ctrl alone.
            (vec![vec![key(ControlLeft, true)], vec![key(ControlLeft, false), key(T, true), key(T, false)]], cfg!(windows).then_some("ControlLeft")),
            // Shift+1 with Shift let go first, so the key goes down as "!" and up as "1", twice
            // (egui then still thinks "!" is held), and then a key alone.
            (
                [shift_one(), shift_one(), ctrl_alone.to_vec()].concat(),
                cfg!(windows).then_some("ControlLeft"),
            ),
        ] {
            let ctx = egui::Context::default();
            let mut app = test_app();
            app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: Some(6) });
            settings_pass(&ctx, &mut app, Vec::new());
            for events in frames {
                settings_pass(&ctx, &mut app, events);
            }
            let dialog = app.settings.as_ref().unwrap();
            assert_eq!(dialog.draft.hotkeys.push_to_talk.as_deref(), wanted);
            assert_eq!(dialog.capturing, if wanted.is_some() { None } else { Some(6) });
        }
        // Shift pressed before the wait began, held until it repeats, then let go: not taken.
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: None });
        settings_pass(&ctx, &mut app, vec![key(ShiftLeft, true)]);
        app.settings.as_mut().unwrap().capturing = Some(6);
        settings_pass(&ctx, &mut app, vec![key(ShiftLeft, true)]);
        settings_pass(&ctx, &mut app, vec![key(ShiftLeft, false)]);
        let dialog = app.settings.as_ref().unwrap();
        assert_eq!((dialog.draft.hotkeys.push_to_talk.as_deref(), dialog.capturing), (None, Some(6)));
        // Pressed again during the wait and let go alone: taken.
        settings_pass(&ctx, &mut app, vec![key(ShiftLeft, true)]);
        settings_pass(&ctx, &mut app, vec![key(ShiftLeft, false)]);
        assert_eq!(app.settings.as_ref().unwrap().draft.hotkeys.push_to_talk.as_deref(), cfg!(windows).then_some("ShiftLeft"));
    }

    #[test]
    fn clearing_a_waiting_hotkey_cancels_key_capture() {
        // The names column, and so where the × is, follows the language other tests change.
        let _settings = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: Some(0) });
        let frame = eframe::Frame::_new_kittest();
        let mut clear_pos = None;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.settings_dialog(ui.ctx(), &frame));
            output.textures_delta.clear();
            let mut shapes: Vec<egui::Shape> = output.shapes.into_iter().map(|c: egui::epaint::ClippedShape| c.shape).collect();
            while let Some(shape) = shapes.pop() {
                match shape {
                    egui::Shape::Vec(inner) => shapes.extend(inner),
                    egui::Shape::Text(t) if t.galley.text() == "×" => {
                        let pos = t.pos + t.galley.rect.center().to_vec2();
                        if clear_pos.is_none_or(|current: egui::Pos2| pos.y < current.y) {
                            clear_pos = Some(pos);
                        }
                    }
                    _ => {}
                }
            }
        }
        let pos = clear_pos.expect("clear button visible");
        settings_pass(
            &ctx,
            &mut app,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ],
        );
        let dialog = app.settings.as_ref().unwrap();
        assert_eq!(dialog.draft.hotkeys.record, None);
        assert_eq!(dialog.capturing, None);
        assert!(ctx.data(|d| d.get_temp::<KeyWait>(egui::Id::unique(KEYS_WAITED_ON))).is_none());
    }

    #[test]
    fn the_preview_keeps_one_size_and_is_drawn_pixel_for_pixel() {
        // The capture's picture for a width asked (`preview_pixels`, `preview_due`).
        let picture = |(w, h): (u32, u32), asked: usize| {
            let (w, h) = (w as usize, h as usize);
            let pw = asked.clamp(64.min(w), w);
            [pw, (h * pw / w).max(1)]
        };
        for source in [(1920, 1080), (2560, 1440), (1366, 768), (1280, 1024)] {
            for ppp in [1.0, 1.25, 1.5] {
                for height in (300..700).step_by(7) {
                    // 490 points high in a 1168 point wide area went back and forth before.
                    for width in [1168.0, height as f32 * 1.2] {
                        let rect = Rect::from_min_size(pos2(4.0, 60.0), vec2(width, height as f32));
                        let (_, first) = preview_canvas(rect, ppp, Some(source), None);
                        let shown = picture(source, first);
                        let (canvas, again) = preview_canvas(rect, ppp, Some(source), Some(shown));
                        assert_eq!(again, first, "{source:?} at {ppp} in {width}x{height}");
                        assert!(rect.expand(0.01).contains_rect(canvas), "{source:?} at {ppp} in {width}x{height}: {canvas:?}");
                        if shown[0] == first {
                            // Pixel for pixel, on whole pixels.
                            let px = canvas.size() * ppp;
                            assert!((px.x - shown[0] as f32).abs() < 0.01 && (px.y - shown[1] as f32).abs() < 0.01, "{px:?} for {shown:?}");
                            let min = canvas.min * ppp;
                            assert!((min.x - min.x.round()).abs() < 0.01 && (min.y - min.y.round()).abs() < 0.01, "{min:?}");
                        }
                    }
                }
            }
        }
        // A source smaller than the preview: scaled up to fill it.
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(1168.0, 490.0));
        let (canvas, asked) = preview_canvas(rect, 1.0, Some((640, 360)), Some([640, 360]));
        assert_eq!((asked, canvas.height()), (871, 490.0));
    }

    #[test]
    fn both_combinations_of_an_action_are_registered_once_each() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set(Language::English);
        let mut hotkeys = Hotkeys::default();
        hotkeys.second.record = Some("F9".into());
        hotkeys.push_to_talk = Some("F10".into());
        hotkeys.second.push_to_talk = Some("ControlLeft".into());
        // Given twice by hand: registered for the first action only.
        hotkeys.second.pause = Some("Ctrl+Alt+R".into());
        let (bindings, actions) = hotkey_bindings(&hotkeys);
        let seen: Vec<(&str, &str, &str)> = bindings.iter().map(|b| (b.id, b.description.as_str(), b.text.as_str())).collect();
        assert_eq!(
            seen,
            [
                ("record", "Start / Stop Recording", "Ctrl+Alt+R"),
                ("record-2", "Start / Stop Recording (2)", "F9"),
                ("pause", "Pause / Resume Recording", "Ctrl+Alt+P"),
                ("push-to-talk", "Push-to-Talk Mic/Aux", "F10"),
                ("push-to-talk-2", "Push-to-Talk Mic/Aux (2)", "ControlLeft"),
            ]
        );
        assert!(matches!(actions[..], [Action::ToggleRecording, Action::ToggleRecording, Action::TogglePause, Action::Talk(0, _), Action::Talk(1, _)]));
        i18n::set(Language::Spanish);
    }

    #[test]
    fn a_second_combination_is_added_and_moves_up_when_the_first_is_cleared() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let ctx = egui::Context::default();
        let mut app = test_app();
        // + was clicked on the first row: its second combination waits for a key (row 7).
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Hotkeys, capturing: Some(7) });
        settings_pass(&ctx, &mut app, Vec::new());
        settings_pass(&ctx, &mut app, vec![key(egui::Key::F9, true)]);
        let dialog = app.settings.as_ref().unwrap();
        assert_eq!((dialog.draft.hotkeys.record.as_deref(), dialog.draft.hotkeys.second.record.as_deref()), (Some("Ctrl+Alt+R"), Some("F9")));
        assert_eq!(dialog.capturing, None);
        // Pause's first combination given to Start / Stop's second: taken from Pause.
        app.settings.as_mut().unwrap().capturing = Some(7);
        settings_pass(&ctx, &mut app, Vec::new());
        let ctrl_alt = egui::Modifiers { alt: true, ctrl: true, ..Default::default() };
        settings_pass(&ctx, &mut app, vec![egui::Event::Key { key: egui::Key::P, physical_key: None, pressed: true, repeat: false, modifiers: ctrl_alt }]);
        let hotkeys = &app.settings.as_ref().unwrap().draft.hotkeys;
        assert_eq!((hotkeys.second.record.as_deref(), hotkeys.pause.as_deref()), (Some("Ctrl+Alt+P"), None));
        // The first cleared: the second moves up (not on Linux, see `SECONDS_MOVE_UP`).
        app.settings.as_mut().unwrap().draft.hotkeys.record = None;
        settings_pass(&ctx, &mut app, Vec::new());
        let hotkeys = &app.settings.as_ref().unwrap().draft.hotkeys;
        let wanted = if SECONDS_MOVE_UP { (Some("Ctrl+Alt+P"), None) } else { (None, Some("Ctrl+Alt+P")) };
        assert_eq!((hotkeys.record.as_deref(), hotkeys.second.record.as_deref()), wanted);
        // Adding one, then Escape: nothing changes.
        app.settings.as_mut().unwrap().capturing = Some(13);
        settings_pass(&ctx, &mut app, Vec::new());
        settings_pass(&ctx, &mut app, vec![key(egui::Key::Escape, true)]);
        let dialog = app.settings.as_ref().unwrap();
        assert_eq!((dialog.capturing, dialog.draft.hotkeys.second.push_to_talk.as_deref()), (None, None));
    }

    #[test]
    fn a_hotkey_set_for_one_action_is_taken_from_another() {
        // F9 was just set for the first action, and the second had it.
        let (mut a, mut b, mut c) = (Some("F9".to_owned()), Some("F9".to_owned()), None);
        take_from_others(&mut [&mut a, &mut b, &mut c], 0);
        assert_eq!((a.as_deref(), b, c), (Some("F9"), None, None));
    }

    #[test]
    fn the_tray_does_not_start_a_session_while_settings_is_open() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = test_app();
        app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::General, capturing: None });
        app.tray_commands.lock().unwrap().push(TrayCommand::ToggleRecording);
        app.poll(&egui::Context::default());
        let status = app.status.as_ref().expect("a status");
        assert!(status.text.contains("ajustes"), "status: {}", status.text);
        assert!(matches!(app.rec, RecState::Idle));
    }

    #[test]
    fn a_missing_tray_keeps_the_minimized_window_on_the_taskbar() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.config.minimize_to_tray = true;
        let mut input = egui::RawInput::default();
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().minimized = Some(true);
        let mut output = ctx.run_ui(input, |ui| app.poll(ui.ctx()));
        output.textures_delta.clear(); // No renderer in this test.
        assert!(!app.hidden, "without a tray icon, minimizing must keep the taskbar button");
    }

    #[test]
    fn turning_off_minimize_to_tray_restores_a_hidden_taskbar_button() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.config.minimize_to_tray = false;
        app.hidden = true;
        let mut input = egui::RawInput::default();
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().minimized = Some(true);
        let mut output = ctx.run_ui(input, |ui| app.poll(ui.ctx()));
        output.textures_delta.clear(); // No renderer in this test.
        assert!(!app.hidden, "the taskbar button stays hidden after the option is turned off");
    }

    #[test]
    fn outputs_named_in_the_same_second_get_different_names() {
        let dir = std::env::temp_dir().join(format!("obs-lite-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = |n: &str| dir.join(n);
        let mut named = HashSet::new();
        assert_eq!(unused_name(&dir, "Replay 1", "mp4", &mut named), name("Replay 1.mp4"));
        // The first is still being written in the background: its name is taken anyway.
        assert_eq!(unused_name(&dir, "Replay 1", "mp4", &mut named), name("Replay 1 (2).mp4"));
        // Files from another run.
        std::fs::write(name("Replay 1.mp4"), b"").unwrap();
        std::fs::write(name("Replay 1 (2).mp4"), b"").unwrap();
        assert_eq!(unused_name(&dir, "Replay 1", "mp4", &mut HashSet::new()), name("Replay 1 (3).mp4"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_typed_recording_path_must_be_absolute() {
        let previous = Config::default().output_dir;
        assert_eq!(typed_output_dir(PathBuf::new(), &previous), previous);
        assert_eq!(typed_output_dir(PathBuf::from("Videos"), &previous), previous);
        let typed = std::env::temp_dir().join("recordings");
        assert_eq!(typed_output_dir(typed.clone(), &previous), typed);
        let spaced = PathBuf::from(format!("{} ", typed.display()));
        assert_eq!(typed_output_dir(spaced.clone(), &previous), if cfg!(windows) { typed } else { spaced });
    }

    #[test]
    fn the_free_space_is_asked_for_without_waiting() {
        let mut disk = DiskMeter::default();
        let dir = std::env::temp_dir();
        let started = Instant::now();
        disk.update(Some(&dir));
        while disk.free.is_none() && started.elapsed() < Duration::from_secs(10) {
            assert!(disk.asked.is_some(), "one question at a time");
            thread::sleep(Duration::from_millis(5));
            disk.update(Some(&dir));
        }
        assert!(disk.free.is_some());
        // Not asked again for five seconds, and forgotten once nothing is recorded.
        disk.update(Some(&dir));
        assert!(disk.asked.is_none());
        disk.update(None);
        assert!(disk.free.is_none() && disk.checked.is_none());
        // A drive that does not answer: the window goes on, with the last figure.
        let (_never, answer) = mpsc::channel();
        let mut disk = DiskMeter { checked: None, free: Some(7), asked: Some(answer) };
        disk.update(Some(&dir));
        assert_eq!((disk.free, disk.checked), (Some(7), None));
    }

    #[test]
    fn a_recordings_folder_that_cannot_be_opened_is_said() {
        let file = std::env::temp_dir().join(format!("obs-lite-not-a-folder-{}", std::process::id()));
        std::fs::write(&file, "").unwrap();
        let (mut app, ctx) = (test_app(), egui::Context::default());
        app.config.output_dir = file.join("Videos");
        app.show_recordings(&ctx);
        assert!(app.status.is_none(), "the window does not wait for the answer");
        let started = Instant::now();
        while app.status.is_none() && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(5));
            app.poll(&ctx);
        }
        std::fs::remove_file(&file).unwrap();
        assert!(app.status.is_some_and(|s| s.error));
    }

    #[test]
    fn mute_silences_regardless_of_volume() {
        assert_eq!(channel_gain(1.0, true), 0.0);
        assert_eq!(channel_gain(0.5, true), 0.0);
    }

    #[test]
    fn no_preview_pictures_for_a_window_that_is_not_shown() {
        let just = Duration::from_millis(200);
        assert!(!preview_hidden(Some(true), just));
        assert!(!preview_hidden(None, just), "Wayland: drawn recently, so shown");
        assert!(preview_hidden(Some(false), just), "minimized");
        assert!(preview_hidden(None, Duration::from_secs(4)), "Wayland: no frames asked for");
        assert!(!preview_hidden(None, Duration::from_millis(1500)), "an idle window draws once a second");
    }

    #[test]
    fn a_silent_idle_window_repaints_rarely() {
        let fast = Duration::from_millis(66);
        let ms = Duration::from_millis;
        assert_eq!(repaint_interval(None, &[0.0, 0.0, 0.0]), Duration::from_secs(1));
        assert_eq!(repaint_interval(None, &[0.0, 0.2, 0.0]), fast, "a meter is moving");
        assert_eq!(repaint_interval(None, &[0.002, 0.0, 0.0]), fast, "a meter is still falling");
        // The recording timer: just after its next whole second.
        assert_eq!(repaint_interval(Some(ms(5_250)), &[0.0; 3]), ms(770));
        assert_eq!(repaint_interval(Some(ms(5_000)), &[0.0; 3]), ms(1_020));
        assert_eq!(repaint_interval(Some(ms(4_995)), &[0.0; 3]), ms(25), "the recording a little behind");
        assert_eq!(repaint_interval(Some(ms(5_250)), &[0.2, 0.0, 0.0]), fast, "a meter moves while recording");
    }

    #[test]
    fn the_window_asks_for_textures_at_most_4096_wide() {
        use eframe::App as _;
        let ctx = egui::Context::default();
        let mut app = test_app();
        for (card, asked) in [(Some(16384), 4096), (Some(2048), 2048), (None, 4096)] {
            let mut input = egui::RawInput { max_texture_side: card, ..Default::default() };
            app.raw_input_hook(&ctx, &mut input);
            assert_eq!(input.max_texture_side, Some(asked), "{card:?}");
        }
    }

    #[test]
    fn meters_out_of_sight_stay_at_silence() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.mic = Some(Input::idle(InputKind::Microphone));
        app.mic.as_ref().unwrap().shared.deliver(vec![0.5; 960]);
        let pass = |app: &mut App| {
            ctx.run_ui(egui::RawInput::default(), |ui| app.mixer_channels(ui)).textures_delta.clear();
            app.meters[1]
        };
        app.meters_shown = false;
        assert_eq!(pass(&mut app), 0.0, "hidden or covered: no sound shown, so no 15 fps drawing");
        app.meters_shown = true;
        assert!(pass(&mut app) > METER_FLOOR, "in sight: the sound shows");
    }

    #[test]
    fn desktop_audio_leaves_out_the_application_captured_on_its_own() {
        assert_eq!(system_kind(Some(InputKind::Application(42)), None), InputKind::SystemExcept(42));
        assert_eq!(system_kind(None, None), InputKind::System, "no application captured");
        assert_eq!(system_kind(Some(InputKind::Application(42)), Some("speakers")), InputKind::System, "a chosen output device");
    }

    #[test]
    fn the_volume_slider_moves_only_when_dragged_by_its_handle() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut volume = 1.0;
        // One frame with these events; returns where the slider is.
        let mut frame = |events: Vec<egui::Event>, volume: &mut f32| {
            time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 100.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut rect = Rect::NOTHING;
            let mut output = ctx.run_ui(input, |ui| {
                volume_slider(ui, volume, false, 200.0);
                rect = ui.min_rect();
            });
            output.textures_delta.clear(); // no renderer
            // Where the handle is drawn.
            let handle = output.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Circle(circle) => Some(circle.center.x),
                _ => None,
            });
            (rect, handle.unwrap_or(f32::NAN))
        };
        fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
        }
        fn click(frame: &mut impl FnMut(Vec<egui::Event>, &mut f32) -> (Rect, f32), pos: egui::Pos2, volume: &mut f32) {
            frame(vec![egui::Event::PointerMoved(pos)], volume);
            frame(vec![button(pos, true)], volume);
            frame(vec![button(pos, false)], volume);
        }

        let (rect, at_100) = frame(vec![], &mut volume);
        assert!((at_100 - rect.center().x).abs() < 0.5, "100 % is drawn in the middle");
        // A click on the rail beside the handle changes nothing, not even for a frame while held.
        let beside = pos2(rect.left() + rect.width() * 0.85, rect.center().y);
        frame(vec![egui::Event::PointerMoved(beside)], &mut volume);
        for (events, when) in [(vec![button(beside, true)], "pressed"), (vec![], "held"), (vec![button(beside, false)], "released")] {
            let (_, drawn) = frame(events, &mut volume);
            assert_eq!(volume, 1.0, "{when} beside the handle");
            assert_eq!(drawn, at_100, "{when} beside the handle, the handle is drawn where it was");
        }

        // Taken a little right of its center and dragged 50 points: it moves 50 points, no jump.
        let handle = rect.center() + vec2(3.0, 0.0);
        frame(vec![egui::Event::PointerMoved(handle)], &mut volume);
        frame(vec![button(handle, true)], &mut volume);
        frame(vec![egui::Event::PointerMoved(handle + vec2(20.0, 0.0))], &mut volume);
        frame(vec![egui::Event::PointerMoved(handle + vec2(50.0, 0.0))], &mut volume);
        frame(vec![button(handle + vec2(50.0, 0.0), false)], &mut volume);
        let track = rect.width() - 2.0 * VOLUME_HANDLE_RADIUS;
        let dragged = 1.0 + 50.0 / track * MAX_VOLUME;
        assert!((volume - dragged).abs() < 0.01, "dragged to {volume}, expected {dragged}");

        // Pressed beside the handle and dragged: nothing either.
        let start = pos2(rect.left() + rect.width() * 0.1, rect.center().y);
        frame(vec![egui::Event::PointerMoved(start)], &mut volume);
        frame(vec![button(start, true)], &mut volume);
        frame(vec![egui::Event::PointerMoved(start + vec2(40.0, 0.0))], &mut volume);
        frame(vec![button(start + vec2(40.0, 0.0), false)], &mut volume);
        assert!((volume - dragged).abs() < 0.01, "a drag from beside the handle moved it to {volume}");

        // A double click anywhere on it goes back to 100 %.
        click(&mut frame, start, &mut volume);
        click(&mut frame, start, &mut volume);
        assert_eq!(volume, 1.0, "a double click goes back to 100 %");

        // Reached with Tab, the right arrow steps it up.
        let key = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let right = key(egui::Key::ArrowRight);
        frame(vec![key(egui::Key::Tab)], &mut volume);
        frame(vec![right.clone()], &mut volume);
        frame(vec![right], &mut volume);
        assert!((volume - 1.1).abs() < 1e-4, "two steps up: {volume}");
        let left = key(egui::Key::ArrowLeft);
        frame(vec![left.clone()], &mut volume);
        frame(vec![left], &mut volume);
        assert_eq!(volume, 1.0, "two steps down again: exactly 100 %");
    }

    #[test]
    fn volume_uses_a_squared_curve() {
        assert_eq!(channel_gain(1.0, false), 1.0);
        assert_eq!(channel_gain(0.5, false), 0.25);
        assert_eq!(channel_gain(0.0, false), 0.0);
        // The slider's end boosts a quiet source by 12 dB.
        assert!((20.0 * channel_gain(MAX_VOLUME, false).log10() - 12.04).abs() < 0.01);
    }

    #[test]
    fn files_are_named_after_the_local_time() {
        assert_eq!(time_stamp([2026, 1, 2, 3, 4, 5]), "2026-01-02 03-04-05");
        assert_eq!(time_stamp([2026, 12, 31, 23, 59, 59]), "2026-12-31 23-59-59");
        let [year, month, day, hour, minute, second] = crate::platform::sys::local_time();
        assert!(year >= 2026, "{year}");
        assert!((1..=12).contains(&month) && (1..=31).contains(&day), "{month}-{day}");
        assert!(hour < 24 && minute < 60 && second <= 60, "{hour}:{minute}:{second}");
    }

    #[test]
    fn a_chosen_device_that_is_not_connected_stays_chosen() {
        let mut app = test_app();
        app.config.mic_device = Some("usb-mic".into());
        app.refresh_devices();
        assert_eq!(app.config.mic_device.as_deref(), Some("usb-mic"), "the choice was forgotten");
        assert_eq!(app.channel(InputKind::Microphone).1, None, "the default microphone is used meanwhile");
        // Plugged in again.
        app.mic_devices.push(Device { id: "usb-mic".into(), name: "USB".into() });
        assert_eq!(app.channel(InputKind::Microphone).1.as_deref(), Some("usb-mic"));
    }

    #[test]
    fn the_webcam_is_pasted_on_a_screenshot_of_any_size() {
        let frame = CameraFrame { width: 4, height: 3, bgra: [10, 20, 30, 255].repeat(12) };
        // A window 1 pixel wide or high crashed Obs Lite on the screenshot.
        for (width, height) in [(1, 1), (1, 500), (500, 1), (2, 2), (640, 360)] {
            let mut rgba = vec![0; width as usize * height as usize * 4];
            paste_camera(&mut rgba, width, height, &frame, Place::default());
            assert!(rgba.chunks(4).any(|p| p == [30, 20, 10, 255]), "{width}x{height}: no webcam");
        }
    }

    #[test]
    fn studio_and_clips_render_cleanly_at_min_size() {
        use eframe::App as _;
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let min_screen = vec2(900.0, 620.0);
        for language in [Language::English, Language::Vietnamese] {
            i18n::set(language);
            for tab in [WorkspaceTab::Studio, WorkspaceTab::Clips] {
                let mut app = test_app();
                app.workspace = tab;
                let ctx = egui::Context::default();
                apply_theme(&ctx);
                apply_language(&ctx, Some(language), crate::platform::sys::ui_fonts(), crate::platform::sys::cjk_font);
                let mut frame = eframe::Frame::_new_kittest();
                let mut shapes = Vec::new();
                for _ in 0..3 {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, min_screen)),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut frame));
                    out.textures_delta.clear();
                    shapes = out.shapes;
                }
                let mut texts = Vec::new();
                let mut pending: Vec<_> = shapes.into_iter().map(|s| s.shape).collect();
                while let Some(shape) = pending.pop() {
                    match shape {
                        egui::Shape::Vec(inner) => pending.extend(inner),
                        egui::Shape::Text(t) => {
                            let rect = t.galley.rect.translate(t.pos.to_vec2()).shrink(1.0);
                            assert!(
                                rect.left() >= -0.5
                                    && rect.right() <= min_screen.x + 0.5
                                    && rect.top() >= -0.5
                                    && rect.bottom() <= min_screen.y + 0.5,
                                "{language:?} {tab:?}: '{}' overflowed {rect:?}",
                                t.galley.text()
                            );
                            assert!(!t.galley.elided, "{language:?} {tab:?}: '{}' is elided at 900x620", t.galley.text());
                            texts.push(t.galley.text().to_owned());
                        }
                        _ => {}
                    }
                }
                match tab {
                    WorkspaceTab::Studio => {
                        for expected in [
                            tr!("Iniciar Grabación", "Start Recording"),
                            tr!("Iniciar búfer de repetición", "Start Replay Buffer"),
                            tr!("Ajustes", "Settings"),
                            tr!("Salir", "Exit"),
                        ] {
                            assert!(texts.iter().any(|t| t == expected), "{language:?} missing '{expected}': {texts:?}");
                        }
                    }
                    WorkspaceTab::Clips => {
                        for expected in [
                            tr!("Todos los clips", "All Clips"),
                            tr!("Ajustes de Replay", "Replay Settings"),
                            tr!("Abrir carpeta", "Open Folder"),
                        ] {
                            assert!(texts.iter().any(|t| t == expected), "{language:?} missing '{expected}': {texts:?}");
                        }
                    }
                }
            }
        }
        i18n::set(Language::Spanish);
    }

    #[test]
    fn toggle_capture_visibility_flips_config_and_syncs_open_dialog() {
        let mut app = test_app();
        app.open_settings();
        let initial = app.config.hide_from_capture;
        app.toggle_capture_visibility();
        assert_eq!(app.config.hide_from_capture, !initial);
        assert_eq!(app.settings.as_ref().unwrap().draft.hide_from_capture, !initial);
        app.toggle_capture_visibility();
        assert_eq!(app.config.hide_from_capture, initial);
        assert_eq!(app.settings.as_ref().unwrap().draft.hide_from_capture, initial);
    }

    #[test]
    fn narrow_meter_and_popup_subtabs_never_panic_or_elide() {
        let _language = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.allocate_ui(vec2(1.0, 24.0), |ui| {
                meter(ui, [-12.0, -12.0], [-6.0, -6.0], false);
            });
        });
        out.textures_delta.clear();
        let subtabs = [
            PopupSubTab::Layout,
            PopupSubTab::Backdrop,
            PopupSubTab::LogoText,
            PopupSubTab::Motion,
            PopupSubTab::Sound,
        ];
        for language in [Language::English, Language::Vietnamese, Language::German, Language::Russian] {
            i18n::set(language);
            for subtab in subtabs {
                let mut app = test_app();
                app.settings = Some(SettingsDialog { draft: Config::default(), page: SettingsPage::Popup, capturing: None });
                let c = egui::Context::default();
                apply_theme(&c);
                apply_language(&c, Some(language), crate::platform::sys::ui_fonts(), crate::platform::sys::cjk_font);
                c.data_mut(|d| d.insert_temp(egui::Id::unique("popup_settings_subtab"), subtab));
                let frame = eframe::Frame::_new_kittest();
                let mut shapes = Vec::new();
                for _ in 0..3 {
                    let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))), ..Default::default() };
                    let mut output = c.run_ui(input, |ui| app.settings_dialog(ui.ctx(), &frame));
                    output.textures_delta.clear();
                    shapes = output.shapes;
                }
                let mut pending: Vec<egui::Shape> = shapes.into_iter().map(|s| s.shape).collect();
                while let Some(shape) = pending.pop() {
                    match shape {
                        egui::Shape::Vec(inner) => pending.extend(inner),
                        egui::Shape::Text(t) => assert!(!t.galley.elided, "{language:?} popup {:?}: {:?} elided", subtab as u8, t.galley.text()),
                        _ => {}
                    }
                }
            }
        }
        i18n::set(Language::Spanish);
    }
}
