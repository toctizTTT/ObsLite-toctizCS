//! Screen and window capture: Windows Graphics Capture, and Desktop Duplication for screens and
//! for a window that fills its screen while Windows Graphics Capture sends nothing.

use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings,
};
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, HWND, LPARAM, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumChildWindows, GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetMessageW, GetWindow, GetWindowLongPtrW,
    EDD_GET_DEVICE_INTERFACE_NAME, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, KillTimer, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, PostThreadMessageW,
    GetWindowThreadProcessId, SetTimer, TranslateMessage, WM_QUIT, WM_TIMER, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT,
};
use windows_capture::d3d11::create_d3d_device;
use windows_future::AsyncActionCompletedHandler;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetWindowRgnBox, DISPLAY_DEVICEW, EnumDisplayDevicesW, MONITORINFOEXW,  HMONITOR, RGN_ERROR, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::core::{BOOL, Interface, PCWSTR};
use windows_capture::window::Window;

use super::duplication::{Duplication, OnFrame, Screen, device_for};
use super::encoder::{Com, Encoder, EncoderSettings, Outputs};
use super::preview::Shrinker;
use crate::media::Clock;
use crate::capture::{
    AudioApp, PREVIEW_DEFAULT_WIDTH, PreviewFrame, RecordConfig, SessionOptions, Source, SourceId, bgra_to_rgba,
    downscale,
};
use crate::i18n::tr;

type BoxError = Box<dyn Error + Send + Sync>;
type Size = (u32, u32);

/// Lists capturable monitors and top-level windows (excluding our own).
pub fn list_sources() -> Vec<Source> {
    let mut out = list_displays();
    let own_pid = std::process::id();
    for w in Window::enumerate().unwrap_or_default() {
        let Ok(title) = w.title() else { continue };
        if title.trim().is_empty() || w.process_id().ok() == Some(own_pid) || cloaked(&w) {
            continue;
        }
        // app.rs finds a saved window again by the executable after the last " — ".
        let process = w.process_id().ok().and_then(process_exe).unwrap_or_default();
        out.push(Source { id: SourceId::Window(w.as_raw_hwnd() as isize), label: format!("{title} — {process}") });
    }
    out
}

/// Lists capturable monitors.
pub fn list_displays() -> Vec<Source> {
    let mut out = Vec::new();
    for (i, m) in Monitor::enumerate().unwrap_or_default().into_iter().enumerate() {
        let (w, h) = (m.width().unwrap_or(0), m.height().unwrap_or(0));
        let name = m.device_string().unwrap_or_default();
        out.push(Source {
            id: SourceId::Monitor(m.as_raw_hmonitor() as isize),
            label: tr!("Pantalla {} ({}×{}) {}", "Display {} ({}×{}) {}", i + 1, w, h, name).trim_end().to_string(),
        });
    }
    // The main screen first: it is the one picked when no source was saved. Its number stays,
    // so that a saved choice still finds its screen.
    let primary = Monitor::primary().ok().map(|m| SourceId::Monitor(m.as_raw_hmonitor() as isize));
    if let Some(i) = out.iter().position(|s| Some(s.id) == primary) {
        out[..=i].rotate_right(1);
    }
    out
}

/// What tells the monitor from any other while it is connected and when it is back, when Windows
/// gives it another handle and maybe another number: two of the same model have the same name.
pub fn display_id(monitor: isize) -> Option<String> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut device = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    unsafe {
        GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info.monitorInfo).ok().ok()?;
        EnumDisplayDevicesW(PCWSTR(info.szDevice.as_ptr()), 0, &mut device, EDD_GET_DEVICE_INTERFACE_NAME).ok().ok()?;
    }
    let id = device.DeviceID;
    let len = id.iter().position(|&c| c == 0).unwrap_or(id.len());
    (len > 0).then(|| String::from_utf16_lossy(&id[..len]))
}

/// Whether the monitor is still connected.
pub fn display_connected(monitor: isize) -> bool {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info) }.as_bool()
}

/// Whether the window is still open.
pub fn window_open(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool()
}

/// The process a window belongs to.
pub fn window_owner(hwnd: isize) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Applications with a visible window (one entry per executable), excluding obs-lite.
pub fn list_audio_apps() -> Vec<AudioApp> {
    let own_pid = std::process::id();
    let mut apps: Vec<AudioApp> = Vec::new();
    for w in Window::enumerate().unwrap_or_default() {
        let (Ok(title), Ok(pid)) = (w.title(), w.process_id()) else { continue };
        let Some(exe) = process_exe(pid) else { continue };
        if title.trim().is_empty() || pid == own_pid || cloaked(&w) {
            continue;
        }
        let Some((pid, exe)) = app_process(pid, exe, &children(&w)) else { continue };
        if apps.iter().any(|a| a.exe.eq_ignore_ascii_case(&exe)) {
            continue;
        }
        apps.push(AudioApp { pid, exe, title });
    }
    apps.sort_by_key(|a| a.exe.to_lowercase());
    apps
}

/// Whether process `pid` still runs `exe`. An application closed to the notification area plays on
/// with no window to list.
pub fn app_running(pid: u32, exe: &str) -> bool {
    process_exe(pid).is_some_and(|running| running.eq_ignore_ascii_case(exe))
}

/// The executable's file name of process `pid`, as `game.exe`. Asks only for what any process may
/// be asked: reading its modules is refused for a game behind an anti-cheat and for one run as
/// administrator, which left them out of the audio list.
fn process_exe(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    let read = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(path.as_mut_ptr()), &mut len) };
    let _ = unsafe { CloseHandle(process) };
    read.ok()?;
    let path = std::path::PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
    Some(path.file_name()?.to_string_lossy().into_owned())
}

/// A window the desktop hides while it is still "visible": a suspended Store app, one on another
/// virtual desktop. Capturing it gives no picture.
fn cloaked(window: &Window) -> bool {
    let mut cloaked = 0u32;
    let hwnd = HWND(window.as_raw_hwnd());
    let read = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32) };
    read.is_ok() && cloaked != 0
}

/// The newest frame on the GPU. Windows Graphics Capture only delivers frames when something
/// changes, so a screenshot reads this instead of waiting for the next one. A copy of its frames,
/// as it reuses its texture for the next one; a duplication's own picture, which lasts.
#[derive(Clone)]
pub struct LastFrame {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    size: Size,
    /// Our own copy, which the next frame is copied into; otherwise the duplication's picture.
    copy: bool,
}

/// State shared between the capture thread, the audio mixer and the UI.
pub struct Shared {
    pub preview: Mutex<Option<PreviewFrame>>,
    /// Width in screen pixels the preview is drawn at; frames are scaled down to it, not further.
    pub preview_width: AtomicUsize,
    /// Set while the window is not shown (minimized, or covered where the system says so):
    /// nothing would draw the preview, so no preview pictures are made.
    pub preview_hidden: AtomicBool,
    /// The window's handle (0: none), to tell when another window hides it whole (`covered`).
    pub window: AtomicIsize,
    /// A frame was saved while the preview was hidden.
    preview_stale: AtomicBool,
    /// When the last frame came that was left out of the preview, as its next picture was not due
    /// yet, in milliseconds since `created` (0: none since the last picture).
    preview_behind: AtomicU64,
    created: Instant,
    pub frames: AtomicU64,
    /// Drives video and audio timestamps. A pause leaves it running: only the file leaves it out.
    pub clock: Arc<Clock>,
    /// Set once the encoder is pulling samples and the clock has started.
    pub encoder_ready: Arc<AtomicBool>,
    pub encoder: Mutex<Option<Encoder>>,
    /// The recording file and replay buffer; they can be turned on before the encoder exists.
    pub outputs: Arc<Mutex<Outputs>>,
    /// Capture size and encoded size, known once the encoder exists.
    pub sizes: Mutex<Option<(Size, Size)>>,
    /// The size the recording was set up for, known once the encoder exists.
    pub recorded_area: Mutex<Option<(u32, u32)>>,
    /// Packed `(width << 32) | height` updated cheaply without GPU texture copies.
    source_size: AtomicU64,
    snapshot_wanted: AtomicBool,
    snapshot_seq: AtomicU64,
    snapshot_lock: Mutex<()>,
    snapshot_notify: Condvar,
    last_frame: Mutex<Option<Com<LastFrame>>>,
    repaint: Option<eframe::egui::Context>,
}

impl Shared {
    fn new(repaint: Option<eframe::egui::Context>) -> Self {
        Self {
            preview: Mutex::new(None),
            preview_width: AtomicUsize::new(PREVIEW_DEFAULT_WIDTH),
            preview_hidden: AtomicBool::new(false),
            window: AtomicIsize::new(0),
            preview_stale: AtomicBool::new(false),
            preview_behind: AtomicU64::new(0),
            created: Instant::now(),
            frames: AtomicU64::new(0),
            clock: Arc::new(Clock::new()),
            encoder_ready: Arc::new(AtomicBool::new(false)),
            encoder: Mutex::new(None),
            outputs: Arc::default(),
            sizes: Mutex::new(None),
            recorded_area: Mutex::new(None),
            source_size: AtomicU64::new(0),
            snapshot_wanted: AtomicBool::new(false),
            snapshot_seq: AtomicU64::new(0),
            snapshot_lock: Mutex::new(()),
            snapshot_notify: Condvar::new(),
            last_frame: Mutex::new(None),
            repaint,
        }
    }

    /// Time since the session was made, in milliseconds.
    fn millis(&self) -> u64 {
        self.created.elapsed().as_millis() as u64
    }
}

struct Flags {
    shared: Arc<Shared>,
    record: Option<RecordConfig>,
    fps: u32,
    preview_interval: Option<Duration>,
}

/// What is done with each captured picture, whichever way it was captured.
struct Sink {
    flags: Flags,
    next_preview: Option<Instant>,
    /// Last time `keep_last_frame` copied a WGC texture while recording in the background.
    last_copy_at: Option<Instant>,
    /// Cached Win32 Z-order occlusion check so preview frames do not walk windows at 60 Hz.
    covered_cache: Option<(Instant, bool)>,
    /// Top-left corner of the recorded region, if there is one; fixed when the encoder is created.
    region: Option<(u32, u32)>,
    /// Makes the preview pictures on the graphics card, kept while the preview shows.
    shrinker: Option<Com<Shrinker>>,
    /// The graphics card could not make them: the CPU does (`staging`).
    no_shrinker: bool,
    /// CPU-readable copy for the preview, kept while the size stays the same.
    staging: Option<Com<ID3D11Texture2D>>,
}

/// Windows Graphics Capture's side of a capture.
struct Handler(Sink);

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = BoxError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self(Sink::new(ctx.flags)))
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _control: InternalCaptureControl) -> Result<(), Self::Error> {
        self.0.frame(frame.device(), frame.device_context(), frame.as_raw_texture(), false)
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.0.ended();
        Ok(())
    }
}

/// Window Capture, on a thread and a graphics device of its own: Windows Graphics Capture of the
/// window, and of the screen the window fills while it fills it. Windows Graphics Capture shows a
/// game in exclusive full screen (an OpenGL game such as Minecraft Java) as one frozen picture,
/// and while it runs, a duplication of that screen keeps being taken away; so it is stopped
/// meanwhile. Both use the same device, so a recording goes on through the same encoder.
struct WindowCapture {
    stop: Arc<AtomicBool>,
    /// The thread's id, to wake its message loop.
    thread_id: u32,
    thread: Option<JoinHandle<Result<(), String>>>,
}

/// What a window capture needs besides the window.
struct WindowOptions {
    fps: u32,
    cursor: bool,
}

impl WindowCapture {
    fn start(window: isize, options: WindowOptions, flags: Flags) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (started, is_started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("window-capture".into())
            .spawn({
                let stop = stop.clone();
                move || capture_window(HWND(window as *mut _), &options, Sink::new(flags), &stop, started)
            })
            .map_err(|e| e.to_string())?;
        match is_started.recv() {
            Ok(thread_id) => Ok(Self { stop, thread_id, thread: Some(thread) }),
            Err(_) => match thread.join() {
                Ok(Err(e)) => Err(e),
                // The window closed first: the capture has ended, as when it closes later.
                Ok(Ok(())) => Ok(Self { stop, thread_id: 0, thread: None }),
                Err(_) => Err("window capture crashed".into()),
            },
        }
    }

    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread and returns the error it ended with, if any.
    fn stop(mut self) -> Result<(), String> {
        self.end()
    }

    fn end(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else { return Ok(()) };
        // Only while the thread is there: once it ends, its id can be given to another thread.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM::default(), LPARAM::default()) };
        thread.join().unwrap_or_else(|_| Err("window capture crashed".into()))
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// A screen that could not be duplicated on the window capture's device, and until when it is
/// not tried again (never, if this graphics card cannot duplicate it).
type NoDuplication = Option<(isize, Option<Instant>)>;

/// The window capture's thread. Sends its id on `started` once capturing.
fn capture_window(window: HWND, options: &WindowOptions, sink: Sink, stop: &AtomicBool, started: mpsc::Sender<u32>) -> Result<(), String> {
    super::sys::init_com();
    // Windows Graphics Capture hands its pictures over through this thread's dispatcher queue.
    let queue = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    let controller = unsafe { CreateDispatcherQueueController(queue) }.map_err(|e| e.to_string())?;
    // On the graphics card of the window's screen, which can duplicate it (a laptop with two).
    let (device, context) = match device_for(monitor_of(window)) {
        Ok(d) => d,
        Err(_) => create_d3d_device().map_err(|e| e.to_string())?,
    };
    // The encoder, the screenshot and the window use the device from other threads.
    let _ = unsafe { context.cast::<ID3D11Multithread>().map_err(|e| e.to_string())?.SetMultithreadProtected(true) };
    let thread_id = unsafe { GetCurrentThreadId() };
    let handler = Arc::new(parking_lot::Mutex::new(Handler(sink)));
    // A picture that could not be recorded ends the capture; a duplication that fails does not.
    let unusable = Arc::new(Mutex::new(None));
    let mut on_frame: OnFrame = Box::new({
        let (handler, unusable) = (handler.clone(), unusable.clone());
        move |device: &_, context: &_, texture: &_| {
            let used = handler.lock().0.frame(device, context, texture, true);
            if let Err(e) = &used {
                *unusable.lock().unwrap() = Some(e.to_string());
            }
            used
        }
    });
    // Looks four times a second whether the window fills its screen.
    let timer = unsafe { SetTimer(None, 0, 250, None) };
    let mut started = Some(started);
    let mut no_duplication: NoDuplication = None;
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        if let Some(monitor) = fills_screen(window).filter(|&m| may_duplicate(no_duplication, m)) {
            match Screen::open_on(monitor, &device) {
                Ok(screen) => {
                    if let Some(s) = started.take() {
                        let _ = s.send(thread_id);
                    }
                    // Until the window no longer fills it (Alt+Tab, a window again) or it closes.
                    let ran = screen.run(options.fps, options.cursor, stop, &mut || fills_screen(window) == Some(monitor), &mut on_frame);
                    if let Some(e) = unusable.lock().unwrap().take() {
                        break Err(e);
                    }
                    // The screen could not be duplicated after all: the window's capture goes on.
                    if ran.is_err() {
                        no_duplication = Some((monitor, None));
                    }
                    continue;
                }
                // Another graphics card's screen: not again. Anything else (the screen changing
                // mode, a rotated screen) is tried again later.
                Err(e) => {
                    let wait = if e.code() == DXGI_ERROR_UNSUPPORTED { 10 } else { 2 };
                    let again = (e.code() != E_INVALIDARG).then(|| Instant::now() + Duration::from_secs(wait));
                    no_duplication = Some((monitor, again));
                }
            }
        }
        if !window_open(window.0 as isize) {
            handler.lock().0.ended();
            break Ok(());
        }
        let failed = Arc::new(parking_lot::Mutex::new(None));
        let monitor = monitor_of(window);
        let interval = update_interval(options.fps, monitor);
        let capture = match capture_with_border(window, options, interval, &device, &context, &handler, &failed) {
            Ok(c) => c,
            // Closing: it ends as when it closes during the capture.
            Err(_) if !window_open(window.0 as isize) || unsafe { !IsWindowVisible(window).as_bool() } => {
                handler.lock().0.ended();
                break Ok(());
            }
            Err(e) => break Err(e),
        };
        if let Some(s) = started.take() {
            let _ = s.send(thread_id);
        }
        // The graphics driver restarted: Windows sends no more frames, and says nothing.
        let lost = || unsafe { device.GetDeviceRemovedReason() }.err();
        let again = || {
            fills_screen(window).is_some_and(|m| may_duplicate(no_duplication, m))
                // Moved to a screen with another refresh rate: started again with its interval.
                || (monitor_of(window) != monitor && update_interval(options.fps, monitor_of(window)) != interval)
        };
        let fills = pump(again, || lost().is_some());
        // Set when Windows stopped the capture (the window closed) or a picture could not be used.
        let ended = capture.halt_handle().load(Ordering::Relaxed);
        capture.stop_capture();
        if let Some(e) = failed.lock().take() {
            break Err(e.to_string());
        }
        if let Some(e) = lost() {
            handler.lock().0.ended();
            break Err(e.to_string());
        }
        // Stopped by Windows while the window is still open and fills its screen: duplicated.
        if ended && !fills && fills_screen(window).is_none_or(|m| !may_duplicate(no_duplication, m)) {
            break Ok(());
        }
    };
    unsafe {
        let _ = KillTimer(None, timer);
    }
    shut_down(&controller);
    result
}

/// The monitor a window is on, or the nearest.
fn monitor_of(window: HWND) -> isize {
    unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) }.0 as isize
}

/// Whether a duplication of `monitor` may be tried.
fn may_duplicate(no_duplication: NoDuplication, monitor: isize) -> bool {
    match no_duplication {
        Some((m, until)) if m == monitor => until.is_some_and(|t| Instant::now() >= t),
        _ => true,
    }
}

/// Starts Windows Graphics Capture of `window` on `device`, without the yellow border where that
/// can be asked for (Windows 11).
fn capture_with_border(
    window: HWND,
    options: &WindowOptions,
    interval: MinimumUpdateIntervalSettings,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    handler: &Arc<parking_lot::Mutex<Handler>>,
    failed: &Arc<parking_lot::Mutex<Option<BoxError>>>,
) -> Result<GraphicsCaptureApi, String> {
    let cursor = if options.cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
    let start = |border| -> Result<GraphicsCaptureApi, String> {
        let item = Window::from_raw_hwnd(window.0).try_into().map_err(|e: windows::core::Error| e.to_string())?;
        let mut capture = GraphicsCaptureApi::new(
            device.clone(),
            context.clone(),
            item,
            handler.clone(),
            cursor,
            border,
            SecondaryWindowSettings::Default,
            interval,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            unsafe { GetCurrentThreadId() },
            failed.clone(),
        )
        .map_err(|e| e.to_string())?;
        capture.start_capture().map_err(|e| e.to_string())?;
        Ok(capture)
    };
    start(DrawBorderSettings::WithoutBorder).or_else(|_| start(DrawBorderSettings::Default))
}

/// Handles the thread's messages until it is told to quit (false: the window closed, a picture
/// could not be used, or the capture is stopped) or, looking on the timer, `lost` says yes (false)
/// or `fills` does twice in a row (true): not while a window grows from the taskbar to full screen,
/// or is being moved.
fn pump(fills: impl Fn() -> bool, lost: impl Fn() -> bool) -> bool {
    let mut message = MSG::default();
    let mut looks = 0;
    loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            -1 | 0 => return false,
            _ if message.message == WM_TIMER && message.hwnd.is_invalid() => {
                if lost() {
                    return false;
                }
                looks = if fills() { looks + 1 } else { 0 };
                if looks == 2 {
                    return true;
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}

/// Ends the dispatcher queue: it runs what it still has, on this thread, then quits.
fn shut_down(controller: &DispatcherQueueController) {
    let mut message = MSG::default();
    // A quit already asked for would end the wait below at once.
    while unsafe { PeekMessageW(&mut message, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool() {}
    let Ok(done) = controller.ShutdownQueueAsync() else { return };
    let quit = AsyncActionCompletedHandler::new(|_, _| {
        unsafe { PostQuitMessage(0) };
        Ok(())
    });
    if done.SetCompleted(&quit).is_ok() {
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

/// The screen `window` fills, if it covers exactly all of it and nothing else shows there, as a
/// game in full screen: a picture of that screen is then a picture of the window. A maximized
/// window reaches past the screen's edges, so it is not one.
fn fills_screen(window: HWND) -> Option<isize> {
    unsafe {
        if !shown(window) {
            return None;
        }
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if monitor.is_invalid() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        if rect != info.rcMonitor {
            return None;
        }
        // Every window above it that shows on that screen would be in the picture, except the
        // window's own (its dialogs) and click-through overlays drawn over games (Steam's,
        // Discord's, the graphics card's), which show on the screen too.
        let mut above = GetWindow(window, GW_HWNDPREV);
        while let Ok(other) = above {
            if shown(other) && !owned_by(other, window) && !click_through(other) {
                let mut r = RECT::default();
                if GetWindowRect(other, &mut r).is_ok() && r.left < rect.right && r.right > rect.left && r.top < rect.bottom && r.bottom > rect.top {
                    return None;
                }
            }
            above = GetWindow(other, GW_HWNDPREV);
        }
        Some(monitor.0 as isize)
    }
}

/// Whether a window is drawn on the desktop: visible, not minimized, not hidden by the desktop.
fn shown(window: HWND) -> bool {
    unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() && !cloaked(&Window::from_raw_hwnd(window.0)) }
}

/// Whether `other` belongs to `window` (its owner, or its owner's owner...).
fn owned_by(other: HWND, window: HWND) -> bool {
    let mut owner = unsafe { GetWindow(other, GW_OWNER) };
    for _ in 0..8 {
        match owner {
            Ok(o) if o == window => return true,
            Ok(o) => owner = unsafe { GetWindow(o, GW_OWNER) },
            Err(_) => return false,
        }
    }
    false
}

/// Whether another program's window hides all of `window` (0: none), as a game or a maximized
/// browser over it. Strict, so that a preview in sight is never taken for hidden: only one
/// window covering it whole counts, and never one that may show what is behind it (layered,
/// drawn by composition, cut to a shape) or a tool window.
pub fn covered(window: isize) -> bool {
    covered_but_for(window, unsafe { GetCurrentProcessId() })
}

/// `covered`, leaving out the windows of `process` (ours: its own menus and dialogs).
fn covered_but_for(window: isize, process: u32) -> bool {
    let window = HWND(window as *mut _);
    if window.is_invalid() || !shown(window) {
        return false;
    }
    let Some(ours) = frame_bounds(window) else { return false };
    let mut above = unsafe { GetWindow(window, GW_HWNDPREV) };
    while let Ok(other) = above {
        if solid(other, process)
            && frame_bounds(other).is_some_and(|r| r.left <= ours.left && r.top <= ours.top && r.right >= ours.right && r.bottom >= ours.bottom)
        {
            return true;
        }
        above = unsafe { GetWindow(other, GW_HWNDPREV) };
    }
    false
}

/// Where a window shows, without the invisible borders it is resized by.
fn frame_bounds(window: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut rect).cast(), size_of::<RECT>() as u32) }.ok()?;
    Some(rect)
}

/// A shown window of another process than `process` that nothing can be seen through.
fn solid(window: HWND, process: u32) -> bool {
    if !shown(window) {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
    let see_through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOOLWINDOW.0;
    if style & see_through != 0 {
        return false;
    }
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
    let mut shape = RECT::default();
    owner != process && unsafe { GetWindowRgnBox(window, &mut shape) } == RGN_ERROR
}

/// A window that clicks go through, as overlays drawn over games are.
fn click_through(window: HWND) -> bool {
    let style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
    style & WS_EX_TRANSPARENT.0 != 0 && style & WS_EX_LAYERED.0 != 0
}

impl Sink {
    fn new(flags: Flags) -> Self {
        Self {
            flags,
            next_preview: None,
            last_copy_at: None,
            covered_cache: None,
            region: None,
            shrinker: None,
            no_shrinker: false,
            staging: None,
        }
    }

    /// Records, keeps for a screenshot and previews a captured picture; `lasting` when the
    /// picture stays as it is until the next one (a duplication's), so it is kept without a copy.
    fn frame(&mut self, device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D, lasting: bool) -> Result<(), BoxError> {
        let shared = self.flags.shared.clone();
        shared.frames.fetch_add(1, Ordering::Relaxed);
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let full = (desc.Width, desc.Height);
        shared.source_size.store((u64::from(full.0) << 32) | u64::from(full.1), Ordering::Relaxed);
        // Read once: shown again between two reads, a frame would be neither previewed nor marked stale.
        let hidden = shared.preview_hidden.load(Ordering::Relaxed);
        // During active background capture (`record.is_some()` + `hidden`), throttle redundant
        // WGC full-frame GPU copies to <=1 Hz unless a Screenshot explicitly asks for one.
        let need_last_frame = lasting
            || self.flags.record.is_none()
            || !hidden
            || shared.snapshot_wanted.swap(false, Ordering::AcqRel)
            || self.last_copy_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        // The screenshot copy and the preview are extras: failing them must not end a recording.
        let kept = if need_last_frame {
            let ok = keep_last_frame(&shared, device, context, texture, lasting).is_ok();
            if ok && !lasting {
                self.last_copy_at = Some(Instant::now());
            }
            if ok {
                shared.snapshot_seq.fetch_add(1, Ordering::Release);
                shared.snapshot_notify.notify_all();
            }
            ok
        } else {
            false
        };

        if let Some(rec) = &self.flags.record {
            // Made outside the lock: the window, the mixer and the webcam take it every frame,
            // and starting the hardware encoder can take a moment.
            if shared.encoder.lock().unwrap().is_none() {
                let (area, is_region) = match crate::capture::recorded_area(rec.region, full)? {
                    Some(r) => {
                        self.region = Some((r.x, r.y));
                        ((r.width, r.height), true)
                    }
                    None => ((full.0 & !1, full.1 & !1), false),
                };
                // A region is pixel-exact, so the recording is the region itself; the
                // Stretch to 16:9 only applies to the whole source.
                let input = if is_region { area } else { crate::config::canvas_size(rec.stretch_16_9, area) };
                let output = rec.resolution.apply(input);
                let fps = crate::config::fitting_fps(self.flags.fps, output);
                let bitrate = if rec.encoder.video_bitrate_kbps > 0 {
                    rec.encoder.video_bitrate_kbps.clamp(500, 100_000) * 1000
                } else {
                    rec.quality.bitrate(output.0, output.1, fps)
                };
                let created = Encoder::new(
                    device,
                    EncoderSettings {
                        area,
                        input,
                        output,
                        fps,
                        bitrate,
                        audio_tracks: rec.audio_tracks,
                        overlay: rec.overlay,
                        stretch_16_9: rec.stretch_16_9,
                        options: rec.encoder,
                    },
                    shared.clock.clone(),
                    shared.encoder_ready.clone(),
                    shared.outputs.clone(),
                )?;
                if let Some(camera) = &rec.camera {
                    crate::camera::first_overlay(camera, &created);
                }
                *shared.encoder.lock().unwrap() = Some(created);
                *shared.sizes.lock().unwrap() = Some((input, output));
                *shared.recorded_area.lock().unwrap() = Some(area);
            }
            if let Some(enc) = shared.encoder.lock().unwrap().as_ref() {
                enc.push_frame(texture, full, self.region);
            }
        }

        if let Some(interval) = self.flags.preview_interval
            && !hidden
            && let Some(next) = crate::capture::next_preview_deadline(Instant::now(), self.next_preview, interval, self.flags.fps)
        {
            self.next_preview = Some(next);
            // Throttle Z-order window walking to ~4 Hz instead of running on every preview frame.
            let now = Instant::now();
            let is_covered = match self.covered_cache {
                Some((at, val)) if now.duration_since(at) < Duration::from_millis(250) => val,
                _ => {
                    let val = covered(shared.window.load(Ordering::Relaxed));
                    self.covered_cache = Some((now, val));
                    val
                }
            };
            // Not made while another window hides the whole window: looked at whenever one is
            // due, so pictures come again with the first due once it shows.
            if is_covered {
                shared.preview_stale.store(true, Ordering::Release);
            } else {
                let _ = self.update_preview(device, context, texture, desc);
            }
        } else if hidden {
            // Nothing draws the preview meanwhile: its copies are not kept.
            self.staging = None;
            self.shrinker = None;
            self.covered_cache = None;
            if (kept || (!lasting && self.last_copy_at.is_some())) && self.flags.preview_interval.is_some() {
                shared.preview_stale.store(true, Ordering::Release);
            }
        } else if kept && self.flags.preview_interval.is_some() {
            shared.preview_behind.store(shared.millis().max(1), Ordering::Release);
        }
        Ok(())
    }

    /// The capture ended: the window notices on its next look.
    fn ended(&self) {
        if let Some(ctx) = &self.flags.shared.repaint {
            ctx.request_repaint();
        }
    }

    /// Scales the picture down to the size the preview is drawn at.
    fn update_preview(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        desc: D3D11_TEXTURE2D_DESC,
    ) -> Result<(), BoxError> {
        let width = self.flags.shared.preview_width.load(Ordering::Relaxed);
        let pixels = match self.shrunk(device, context, texture, &desc, width) {
            Some(pixels) => Some(pixels),
            None => preview_pixels(device, context, texture, desc, width, &mut self.staging)?,
        };
        let shared = &self.flags.shared;
        if let Some((rgba, size)) = pixels {
            let mut preview = shared.preview.lock().unwrap();
            let changed = crate::capture::set_preview(&mut preview, rgba, size);
            shared.preview_stale.store(false, Ordering::Release);
            shared.preview_behind.store(0, Ordering::Release);
            drop(preview);
            if changed && let Some(ctx) = &shared.repaint {
                crate::capture::repaint_for_picture(ctx);
            }
        }
        Ok(())
    }

    /// The preview picture made on the graphics card, if it can.
    fn shrunk(&mut self, device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D, desc: &D3D11_TEXTURE2D_DESC, width: usize) -> Option<PreviewPixels> {
        let (pw, ph) = preview_size((desc.Width as usize, desc.Height as usize), width)?;
        if self.no_shrinker {
            return None;
        }
        // A duplication made again can come with another device.
        if !self.shrinker.as_ref().is_some_and(|s| s.0.is_for(device)) {
            self.shrinker = Shrinker::new(device).map(Com);
        }
        let shrunk = self.shrinker.as_mut().map(|s| s.0.shrink(context, texture, desc, (pw as u32, ph as u32)));
        match shrunk {
            Some(Ok(rgba)) => Some((rgba, [pw, ph])),
            _ => {
                self.shrinker = None;
                self.no_shrinker = true;
                None
            }
        }
    }
}

type PreviewPixels = (Vec<u8>, [usize; 2]);

/// The size a `w` x `h` picture is previewed at, `preview_width` wide but not wider than itself.
fn preview_size((w, h): (usize, usize), preview_width: usize) -> Option<(usize, usize)> {
    if w == 0 || h == 0 {
        return None;
    }
    let pw = preview_width.clamp(64.min(w), w);
    Some((pw, (h * pw / w).max(1)))
}

fn preview_pixels(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    mut desc: D3D11_TEXTURE2D_DESC,
    preview_width: usize,
    staging: &mut Option<Com<ID3D11Texture2D>>,
) -> Result<Option<PreviewPixels>, BoxError> {
    let (w, h) = (desc.Width as usize, desc.Height as usize);
    let Some((pw, ph)) = preview_size((w, h), preview_width) else { return Ok(None) };
    let same = staging.as_ref().is_some_and(|s| {
        let mut have = D3D11_TEXTURE2D_DESC::default();
        unsafe { s.0.GetDesc(&mut have) };
        (have.Width, have.Height, have.Format) == (desc.Width, desc.Height, desc.Format)
    });
    if !same {
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        (desc.BindFlags, desc.MiscFlags, desc.MipLevels, desc.ArraySize) = (0, 0, 1, 1);
        let mut copy = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut copy))? };
        *staging = Some(Com(copy.expect("CreateTexture2D returned no texture")));
    }
    let staging = &staging.as_ref().expect("set above").0;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    let rgba = unsafe {
        context.CopyResource(staging, texture);
        context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let pitch = mapped.RowPitch as usize;
        let bgra = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);
        let rgba = downscale(bgra, (w, h), pitch, (pw, ph));
        context.Unmap(staging, 0);
        rgba
    };
    Ok(Some((rgba, [pw, ph])))
}

/// One readback at a time, including when switching capture sessions.
static REFRESHING_PREVIEW: AtomicBool = AtomicBool::new(false);

/// Uses the saved frame when the source became still while its preview was off.
fn refresh_preview(shared: &Shared) {
    let previous_seq = shared.preview.lock().unwrap().as_ref().map(|p| p.seq);
    let width = shared.preview_width.load(Ordering::Relaxed);
    // Keep the texture alive without holding the lock while mapping it back to the CPU.
    let Some(last) = shared.last_frame.lock().unwrap().as_ref().map(|frame| frame.0.clone()) else { return };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { last.texture.GetDesc(&mut desc) };
    let pixels = preview_pixels(&last.device, &last.context, &last.texture, desc, width, &mut None);
    if let Ok(Some((rgba, size))) = pixels {
        let mut preview = shared.preview.lock().unwrap();
        if shared.preview_hidden.load(Ordering::Acquire) {
            shared.preview_stale.store(true, Ordering::Release);
        } else if preview.as_ref().map(|p| p.seq) == previous_seq {
            crate::capture::set_preview(&mut preview, rgba, size);
        }
    }
}

/// The thread a session captures on.
enum Control {
    /// Windows Graphics Capture: windows, and screens that cannot be duplicated.
    Wgc(CaptureControl<Handler, BoxError>),
    /// Desktop Duplication: screens, also with a game in exclusive full screen.
    Duplication(Duplication),
    /// Window Capture.
    Window(WindowCapture),
}

impl Control {
    fn is_finished(&self) -> bool {
        match self {
            Self::Wgc(c) => c.is_finished(),
            Self::Duplication(d) => d.is_finished(),
            Self::Window(w) => w.is_finished(),
        }
    }

    /// Stops the thread (if it still runs) and returns the error it ended with, if any.
    fn stop(self) -> Result<(), String> {
        match self {
            Self::Wgc(c) if c.is_finished() => c.wait().map_err(|e| e.to_string()),
            Self::Wgc(c) => c.stop().map_err(|e| e.to_string()),
            Self::Duplication(d) => d.stop(),
            Self::Window(w) => w.stop(),
        }
    }
}

pub struct Session {
    control: Option<Control>,
    pub shared: Arc<Shared>,
}

impl Session {
    pub fn start(opts: SessionOptions, repaint: Option<eframe::egui::Context>) -> Result<Self, String> {
        let shared = Arc::new(Shared::new(repaint));
        // A screen is duplicated, as OBS Studio does: Windows Graphics Capture shows a game in
        // exclusive full screen as one frozen picture. It is used where duplication cannot start.
        if let SourceId::Monitor(monitor) = opts.source {
            let mut sink = Sink::new(flags(&opts, &shared));
            let on_frame = Box::new(move |device: &_, context: &_, texture: &_| sink.frame(device, context, texture, true));
            let repaint = shared.repaint.clone();
            let on_end = Box::new(move || {
                if let Some(ctx) = repaint {
                    ctx.request_repaint();
                }
            });
            if let Ok(d) = Duplication::start(monitor, opts.fps, opts.cursor, on_frame, on_end) {
                return Ok(Self { control: Some(Control::Duplication(d)), shared });
            }
        }
        if let SourceId::Window(window) = opts.source {
            let options = WindowOptions { fps: opts.fps, cursor: opts.cursor };
            let capture = WindowCapture::start(window, options, flags(&opts, &shared))?;
            return Ok(Self { control: Some(Control::Window(capture)), shared });
        }
        let control = match start_with_border(&opts, &shared, DrawBorderSettings::WithoutBorder) {
            Ok(c) => c,
            // Borderless capture needs Windows 11; fall back to the default border.
            Err(_) => start_with_border(&opts, &shared, DrawBorderSettings::Default)?,
        };
        Ok(Self { control: Some(Control::Wgc(control)), shared })
    }

    /// The capture thread exited (source closed or handler error), or no more pictures can come.
    pub fn is_finished(&self) -> bool {
        self.control.as_ref().is_none_or(Control::is_finished) || self.lost().is_some()
    }

    /// Why Windows Graphics Capture of a screen sends no more pictures: the graphics driver
    /// restarted, of which it says nothing. The other captures end by themselves.
    fn lost(&self) -> Option<String> {
        let Some(Control::Wgc(_)) = &self.control else { return None };
        let last = self.shared.last_frame.lock().unwrap();
        unsafe { last.as_ref()?.0.device.GetDeviceRemovedReason() }.err().map(|e| e.to_string())
    }

    /// Size of the source, once a frame has arrived.
    pub fn source_size(&self) -> Option<(u32, u32)> {
        let packed = self.shared.source_size.load(Ordering::Relaxed);
        if packed != 0 {
            return Some(((packed >> 32) as u32, packed as u32));
        }
        self.shared.last_frame.lock().unwrap().as_ref().map(|l| l.0.size)
    }

    /// The size the recording was set up for, once its encoder exists.
    pub fn recorded_area(&self) -> Option<(u32, u32)> {
        *self.shared.recorded_area.lock().unwrap()
    }

    /// The newest captured frame as RGBA pixels: (width, height, pixels).
    pub fn snapshot(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let should_wait = self.shared.last_frame.lock().unwrap().as_ref().is_some_and(|l| l.0.copy);
        if should_wait {
            let before = self.shared.snapshot_seq.load(Ordering::Acquire);
            self.shared.snapshot_wanted.store(true, Ordering::Release);
            let guard = self.shared.snapshot_lock.lock().unwrap();
            let _ = self.shared.snapshot_notify.wait_timeout_while(guard, Duration::from_millis(35), |_| {
                self.shared.snapshot_seq.load(Ordering::Acquire) == before
            });
        }
        let last = self.shared.last_frame.lock().unwrap();
        let Some(Com(last)) = last.as_ref() else {
            return Err(tr!("todavía no hay imagen de la fuente", "there is no image from the source yet").into());
        };
        read_back(last).map_err(|e| e.to_string())
    }

    /// A still source may never send another frame to replace a preview it updated while hidden, or
    /// before the next picture was due (one every `interval`): the end of a change was left out.
    pub fn refresh_preview_if_needed(&self, interval: Duration) {
        let shared = &self.shared;
        // While frames keep coming, the next picture due shows them.
        let behind = shared.preview_behind.load(Ordering::Acquire);
        if behind != 0
            && Duration::from_millis(shared.millis().saturating_sub(behind)) > interval
            && shared.preview_behind.compare_exchange(behind, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        {
            shared.preview_stale.store(true, Ordering::Release);
        }
        if !shared.preview_stale.load(Ordering::Acquire) || REFRESHING_PREVIEW.swap(true, Ordering::AcqRel) {
            return;
        }
        if !shared.preview_stale.swap(false, Ordering::AcqRel) {
            REFRESHING_PREVIEW.store(false, Ordering::Release);
            return;
        }
        let worker = shared.clone();
        let started = thread::Builder::new().name("preview-refresh".into()).spawn(move || {
            refresh_preview(&worker);
            REFRESHING_PREVIEW.store(false, Ordering::Release);
            if let Some(ctx) = &worker.repaint {
                crate::capture::repaint_for_picture(ctx);
            }
        });
        if started.is_err() {
            REFRESHING_PREVIEW.store(false, Ordering::Release);
        }
    }

    /// Stops capturing and hands back the encoder (if recording) so it can be finalized.
    /// The error is whatever made the capture thread exit, if anything.
    pub fn stop(mut self) -> (Option<Encoder>, Option<String>) {
        let mut error = self.lost();
        if let Some(control) = self.control.take()
            && let Err(e) = control.stop()
        {
            error = Some(e);
        }
        (self.shared.encoder.lock().unwrap().take(), error)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
    }
}

fn keep_last_frame(
    shared: &Shared,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    source: &ID3D11Texture2D,
    lasting: bool,
) -> windows::core::Result<()> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { source.GetDesc(&mut desc) };
    let mut last = shared.last_frame.lock().unwrap();
    if lasting {
        // A whole frame less on the graphics card (8 MB at 1080p, 33 MB at 4K), and no copy of
        // every frame. Read through the same context, whose lock keeps it whole.
        if last.as_ref().is_none_or(|l| l.0.texture != *source) {
            let _ = unsafe { context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true) };
            let (device, context, texture) = (device.clone(), context.clone(), source.clone());
            *last = Some(Com(LastFrame { device, context, texture, size: (desc.Width, desc.Height), copy: false }));
        }
        return Ok(());
    }
    if last.as_ref().is_none_or(|l| !l.0.copy || l.0.size != (desc.Width, desc.Height) || l.0.device != *device) {
        let size = (desc.Width, desc.Height);
        desc.Usage = D3D11_USAGE_DEFAULT;
        (desc.BindFlags, desc.CPUAccessFlags, desc.MiscFlags) = (0, 0, 0);
        let mut texture = None;
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            // The UI thread reads the copy back through the same immediate context.
            let _ = context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        }
        let texture = texture.expect("CreateTexture2D returned no texture");
        let (device, context) = (device.clone(), context.clone());
        *last = Some(Com(LastFrame { device, context, texture, size, copy: true }));
    }
    let last = &last.as_ref().expect("set above").0;
    unsafe { last.context.CopyResource(&last.texture, source) };
    Ok(())
}

fn read_back(last: &LastFrame) -> windows::core::Result<(u32, u32, Vec<u8>)> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { last.texture.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    (desc.BindFlags, desc.MiscFlags) = (0, 0);
    let mut staging = None;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        last.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.expect("CreateTexture2D returned no texture");
        last.context.CopyResource(&staging, &last.texture);
        last.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let (w, h, pitch) = (desc.Width as usize, desc.Height as usize, mapped.RowPitch as usize);
        let bgra = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);
        let rgba = bgra_to_rgba(bgra, w, h, pitch);
        last.context.Unmap(&staging, 0);
        Ok((desc.Width, desc.Height, rgba))
    }
}

fn flags(opts: &SessionOptions, shared: &Arc<Shared>) -> Flags {
    Flags {
        shared: shared.clone(),
        record: opts.record.clone(),
        fps: opts.fps,
        preview_interval: (opts.preview_fps > 0).then(|| Duration::from_secs_f64(1.0 / opts.preview_fps as f64)),
    }
}

/// Windows Graphics Capture of a screen that cannot be duplicated.
fn start_with_border(
    opts: &SessionOptions,
    shared: &Arc<Shared>,
    border: DrawBorderSettings,
) -> Result<CaptureControl<Handler, BoxError>, String> {
    let SourceId::Monitor(monitor) = opts.source else { unreachable!("windows are captured by WindowCapture") };
    let cursor = if opts.cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
    Handler::start_free_threaded(Settings::new(
        Monitor::from_raw_hmonitor(monitor as *mut _),
        cursor,
        border,
        SecondaryWindowSettings::Default,
        update_interval(opts.fps, monitor),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        flags(opts, shared),
    ))
    .map_err(|e| e.to_string())
}

/// Asking for fewer frames than `monitor` shows saves work, but only Windows 11 24H2 and later can:
/// elsewhere the capture would not start at all.
fn update_interval(fps: u32, monitor: isize) -> MinimumUpdateIntervalSettings {
    if min_interval_supported() {
        MinimumUpdateIntervalSettings::Custom(frame_interval(fps, Monitor::from_raw_hmonitor(monitor as *mut _).refresh_rate().ok()))
    } else {
        MinimumUpdateIntervalSettings::Default
    }
}

/// The least time between two frames, for at least `fps` a second. They only come as the screen
/// refreshes, `refresh` times a second (some rates are told rounded down: 119 for 119.88): asked
/// for exactly 1/fps, a 144 Hz screen gave every third one, 48 a second instead of 60. So it is
/// half a refresh short of the last one that is enough.
fn frame_interval(fps: u32, refresh: Option<u32>) -> Duration {
    let fps = fps.max(1);
    // Windows says 0 or 1 for a rate it does not know.
    let refresh = refresh.filter(|&r| r > 1).unwrap_or(fps);
    let every = ((refresh + 1) / fps).max(1);
    Duration::from_secs_f64((f64::from(every) - 0.5) / f64::from(refresh))
}

/// A child window, as (class, process id, executable).
type Child = (String, u32, String);

/// The process that plays a window's application, as (process id, executable). A Store app's
/// top-level window is a frame of ApplicationFrameHost.exe, whose process plays nothing: the app
/// is the process of the frame's CoreWindow child, which is there while the app is shown.
fn app_process(pid: u32, exe: String, children: &[Child]) -> Option<(u32, String)> {
    if !exe.eq_ignore_ascii_case("ApplicationFrameHost.exe") {
        return Some((pid, exe));
    }
    children.iter().find(|(class, ..)| class == "Windows.UI.Core.CoreWindow").map(|(_, pid, exe)| (*pid, exe.clone()))
}

/// The child windows of `window`.
fn children(window: &Window) -> Vec<Child> {
    unsafe extern "system" fn add(hwnd: HWND, children: LPARAM) -> BOOL {
        let children = unsafe { &mut *(children.0 as *mut Vec<Child>) };
        let mut class = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut class) };
        let child = Window::from_raw_hwnd(hwnd.0);
        if let Ok(pid) = child.process_id()
            && let Some(exe) = process_exe(pid)
        {
            children.push((String::from_utf16_lossy(&class[..len.max(0) as usize]), pid, exe));
        }
        TRUE
    }
    let mut out: Vec<Child> = Vec::new();
    let _ = unsafe { EnumChildWindows(Some(HWND(window.as_raw_hwnd())), Some(add), LPARAM(&raw mut out as isize)) };
    out
}

/// Whether the capture can be asked for fewer frames (Windows 11 24H2 and later).
fn min_interval_supported() -> bool {
    super::sys::init_com();
    GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    use super::*;

    /// Held by the tests that put windows on top of the screen: run together, each would see the
    /// other's windows over its own.
    static ON_TOP: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn the_process_of_a_window_is_read() {
        assert_eq!(window_owner(0), None);
        let desktop = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
        assert!(window_owner(desktop.0 as isize).is_some());
    }

    #[test]
    fn the_executable_of_a_process_is_named() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(process_exe(std::process::id()).as_deref(), exe.file_name().and_then(|n| n.to_str()));
        assert_eq!(process_exe(u32::MAX), None, "no such process");
    }

    #[test]
    fn a_preview_shows_the_frame_captured_while_hidden_even_if_no_more_frames_arrive() {
        use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

        let Ok((device, context)) = create_d3d_device() else {
            return eprintln!("skipped, no D3D11 device");
        };
        let make_texture = |pixel: [u8; 4]| {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 1, Height: 1, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixel.as_ptr().cast(), SysMemPitch: 4, SysMemSlicePitch: 0 };
            let mut texture = None;
            unsafe { device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }.unwrap();
            texture.unwrap()
        };
        let shared = Arc::new(Shared::new(None));
        let session = Session { control: None, shared: shared.clone() };
        let mut sink = Sink::new(Flags { shared: shared.clone(), record: None, fps: 15, preview_interval: Some(Duration::from_millis(67)) });
        let color = || shared.preview.lock().unwrap().as_ref().map(|p| p.rgba.clone());

        sink.frame(&device, &context, &make_texture([255, 0, 0, 255]), false).unwrap();
        assert_eq!(color().as_deref(), Some([0, 0, 255, 255].as_slice()));
        shared.preview_hidden.store(true, Ordering::Release);
        sink.frame(&device, &context, &make_texture([0, 255, 0, 255]), false).unwrap();
        assert_eq!(color().as_deref(), Some([0, 0, 255, 255].as_slice()));
        shared.preview_hidden.store(false, Ordering::Release);
        let refresh = |interval| {
            session.refresh_preview_if_needed(interval);
            let deadline = Instant::now() + Duration::from_secs(2);
            while REFRESHING_PREVIEW.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
        };
        refresh(Duration::from_millis(67));
        assert_eq!(color().as_deref(), Some([0, 255, 0, 255].as_slice()));

        // A frame before the next picture is due, and then none: the preview kept the one before.
        sink.next_preview = Some(Instant::now() + Duration::from_secs(60));
        sink.frame(&device, &context, &make_texture([0, 0, 255, 255]), false).unwrap();
        refresh(Duration::from_secs(60));
        assert_eq!(color().as_deref(), Some([0, 255, 0, 255].as_slice()), "read back while more may come");
        thread::sleep(Duration::from_millis(5));
        refresh(Duration::ZERO);
        assert_eq!(color().as_deref(), Some([255, 0, 0, 255].as_slice()));
    }

    #[test]
    fn a_lasting_picture_is_kept_without_a_copy_and_never_copied_into() {
        use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

        let Ok((device, context)) = create_d3d_device() else {
            return eprintln!("skipped, no D3D11 device");
        };
        let make_texture = |bgra: [u8; 4]| {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 1, Height: 1, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: bgra.as_ptr().cast(), SysMemPitch: 4, SysMemSlicePitch: 0 };
            let mut texture = None;
            unsafe { device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }.unwrap();
            texture.unwrap()
        };
        let shared = Arc::new(Shared::new(None));
        let session = Session { control: None, shared: shared.clone() };
        let mut sink = Sink::new(Flags { shared: shared.clone(), record: None, fps: 15, preview_interval: None });
        let kept = || shared.last_frame.lock().unwrap().as_ref().map(|l| l.0.texture.clone());

        // A duplication's picture: kept as it is.
        let picture = make_texture([255, 0, 0, 255]);
        sink.frame(&device, &context, &picture, true).unwrap();
        assert!(kept() == Some(picture.clone()), "kept without a copy");
        assert_eq!(session.snapshot().unwrap(), (1, 1, vec![0, 0, 255, 255]));
        // Then a Windows Graphics Capture frame (a window that stopped filling its screen): copied
        // into a texture of its own, not into the duplication's picture.
        sink.frame(&device, &context, &make_texture([0, 255, 0, 255]), false).unwrap();
        assert!(kept().is_some_and(|k| k != picture));
        assert_eq!(session.snapshot().unwrap(), (1, 1, vec![0, 255, 0, 255]));
        let duplicated = LastFrame { device: device.clone(), context: context.clone(), texture: picture, size: (1, 1), copy: false };
        assert_eq!(read_back(&duplicated).unwrap(), (1, 1, vec![0, 0, 255, 255]), "the duplication's picture is unchanged");
    }

    #[test]
    fn a_window_gives_at_least_the_frames_asked_for() {
        // How many a second come when they are let through on a refresh at least `interval` after the last.
        let given = |fps: u32, refresh: f64, interval: Duration| {
            let every = (interval.as_secs_f64() * refresh).ceil().max(1.0);
            let given = refresh / every;
            assert!(given >= f64::from(fps).min(refresh) - 0.1, "{given} at {fps} fps on {refresh} Hz");
            given
        };
        for refresh in [59.94, 60.0, 75.0, 100.0, 119.88, 120.0, 143.98, 144.0, 165.0, 240.0, 360.0] {
            for fps in [5, 30, 60, 120] {
                let given = given(fps, refresh, frame_interval(fps, Some(refresh as u32)));
                assert!(given < 2.0 * f64::from(fps), "far more than asked for: {given} at {fps} fps on {refresh} Hz");
            }
        }
        // A rate Windows does not know.
        given(60, 75.0, frame_interval(60, None));
        given(60, 75.0, frame_interval(60, Some(1)));
    }

    #[test]
    fn the_main_screen_comes_first() {
        let Ok(primary) = Monitor::primary() else {
            return eprintln!("skipped, no screen");
        };
        assert_eq!(list_sources().first().map(|s| s.id), Some(SourceId::Monitor(primary.as_raw_hmonitor() as isize)));
    }

    #[test]
    fn a_store_app_is_the_process_inside_its_frame() {
        // Store apps are drawn inside a frame of ApplicationFrameHost.exe: capturing that process
        // records silence, and every Store app had that one entry.
        let children = [("ApplicationFrameTitleBarWindow".into(), 10, "ApplicationFrameHost.exe".into()), ("Windows.UI.Core.CoreWindow".into(), 20, "CalculatorApp.exe".into())];
        assert_eq!(app_process(10, "ApplicationFrameHost.exe".into(), &children), Some((20, "CalculatorApp.exe".into())));
        // A frame whose app is not shown (suspended) has nothing to capture.
        assert_eq!(app_process(10, "ApplicationFrameHost.exe".into(), &children[..1]), None);
        assert_eq!(app_process(30, "spotify.exe".into(), &[]), Some((30, "spotify.exe".into())));
    }

    #[test]
    fn a_window_is_covered_only_by_one_solid_window_over_all_of_it() {
        // Skipped where no window can show on top (a session with no desktop). Small windows
        // flash in a corner of the screen for a moment.
        let _on_top = ON_TOP.lock().unwrap_or_else(|e| e.into_inner());
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow,
            WINDOW_EX_STYLE, WS_EX_TOPMOST, WS_POPUP, HWND_TOPMOST,
        };
        use windows::core::w;
        unsafe {
            let popup = |ex: WINDOW_EX_STYLE, x, y, w, h| {
                let window = CreateWindowExW(WS_EX_TOPMOST | ex, w!("STATIC"), w!("covered test"), WS_POPUP, x, y, w, h, None, None, None, None).ok()?;
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                Some(window)
            };
            let Some(ours) = popup(WINDOW_EX_STYLE(0), 100, 100, 200, 150) else {
                return eprintln!("skipped, no window can be made here");
            };
            let ours_id = ours.0 as isize;
            // The test's windows are all of this process: as another program's.
            let covered = || covered_but_for(ours_id, 0);
            if covered() {
                let _ = DestroyWindow(ours);
                return eprintln!("skipped, another window stays on top here");
            }
            let check = |ex: WINDOW_EX_STYLE, x, y, w, h| {
                let other = popup(ex, x, y, w, h).unwrap();
                let result = covered();
                let _ = DestroyWindow(other);
                result
            };
            let whole = check(WINDOW_EX_STYLE(0), 80, 80, 300, 250);
            let exactly = check(WINDOW_EX_STYLE(0), 100, 100, 200, 150);
            let part = check(WINDOW_EX_STYLE(0), 80, 80, 300, 100);
            let layered = check(WS_EX_LAYERED, 80, 80, 300, 250);
            let tool = check(WS_EX_TOOLWINDOW, 80, 80, 300, 250);
            let own = {
                let other = popup(WINDOW_EX_STYLE(0), 80, 80, 300, 250).unwrap();
                let result = covered_but_for(ours_id, GetCurrentProcessId());
                let _ = DestroyWindow(other);
                result
            };
            // Two windows covering half each: strict, so not covered.
            let halves = {
                let left = popup(WINDOW_EX_STYLE(0), 80, 80, 130, 250).unwrap();
                let right = popup(WINDOW_EX_STYLE(0), 200, 80, 130, 250).unwrap();
                let result = covered();
                let _ = (DestroyWindow(left), DestroyWindow(right));
                result
            };
            // A window under it covers nothing.
            let below = {
                let other = popup(WINDOW_EX_STYLE(0), 80, 80, 300, 250).unwrap();
                let _ = SetWindowPos(ours, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                let result = covered();
                let _ = DestroyWindow(other);
                result
            };
            let _ = DestroyWindow(ours);
            let closed = covered();
            assert!(whole, "a window over all of it");
            assert!(exactly, "a window over exactly it");
            assert!(!part, "a window over part of it");
            assert!(!layered, "a layered window, which may be seen through");
            assert!(!tool, "a tool window");
            assert!(!own, "a window of the same program");
            assert!(!halves, "two windows over half of it each");
            assert!(!below, "a window under it");
            assert!(!closed, "a closed window");
            assert!(!covered_but_for(0, 0), "no window");
        }
    }

    #[test]
    fn a_window_fills_its_screen_only_alone_on_it() {
        // Its screen is duplicated instead of the window only then: another window on that screen
        // would be in the recording. Skipped where no window can show on top (a session with no
        // desktop). A full-screen window flashes for a moment.
        let _on_top = ON_TOP.lock().unwrap_or_else(|e| e.into_inner());
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_HIDE, SW_MINIMIZE, SW_RESTORE, ShowWindow, WINDOW_EX_STYLE, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        };
        use windows::Win32::Foundation::POINT;
        use windows::core::w;
        unsafe {
            let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            assert!(GetMonitorInfoW(monitor, &mut info).as_bool());
            let m = info.rcMonitor;
            let (w, h) = (m.right - m.left, m.bottom - m.top);
            let popup = |ex: WINDOW_EX_STYLE, owner: Option<HWND>, x, y, w, h| {
                CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | ex, w!("STATIC"), w!("fills_screen test"), WS_POPUP | WS_VISIBLE, x, y, w, h, owner, None, None, None)
            };
            let Ok(full) = popup(WINDOW_EX_STYLE(0), None, m.left, m.top, w, h) else {
                return eprintln!("skipped, no window can be made here");
            };
            let filled = fills_screen(full);
            if filled.is_none() {
                let _ = DestroyWindow(full);
                return eprintln!("skipped, another window stays on top here");
            }
            // Its own dialog on top is part of it; so is a click-through overlay over it.
            let own = popup(WINDOW_EX_STYLE(0), Some(full), m.left + 10, m.top + 10, 200, 100).unwrap();
            let with_own = fills_screen(full);
            let _ = DestroyWindow(own);
            let overlay = popup(WS_EX_LAYERED | WS_EX_TRANSPARENT, None, m.left + 10, m.top + 10, 200, 100).unwrap();
            let with_overlay = fills_screen(full);
            let _ = DestroyWindow(overlay);
            // Another window on top, even small and in a corner, would be in the picture.
            let other = popup(WINDOW_EX_STYLE(0), None, m.right - 50, m.bottom - 50, 40, 40).unwrap();
            let with_other = fills_screen(full);
            let other_fills = fills_screen(other);
            let _ = DestroyWindow(other);
            // Reaching past the screen: into another one, or a maximized window's borders.
            let wide = popup(WINDOW_EX_STYLE(0), None, m.left - 200, m.top, w + 400, h).unwrap();
            let wide_fills = fills_screen(wide);
            let _ = DestroyWindow(wide);
            let maximized = popup(WINDOW_EX_STYLE(0), None, m.left - 8, m.top - 8, w + 16, h + 16).unwrap();
            let maximized_fills = fills_screen(maximized);
            let _ = DestroyWindow(maximized);
            let _ = ShowWindow(full, SW_MINIMIZE);
            let minimized = fills_screen(full);
            let _ = ShowWindow(full, SW_RESTORE);
            let _ = ShowWindow(full, SW_HIDE);
            let hidden = fills_screen(full);
            let _ = DestroyWindow(full);
            let closed = fills_screen(full);
            let screen = Some(monitor.0 as isize);
            assert_eq!(filled, screen);
            assert_eq!(with_own, screen);
            assert_eq!(with_overlay, screen);
            assert_eq!(with_other, None);
            assert_eq!(other_fills, None);
            assert_eq!(wide_fills, None);
            assert_eq!(maximized_fills, None);
            assert_eq!(minimized, None);
            assert_eq!(hidden, None);
            assert_eq!(closed, None);
        }
    }

    #[test]
    fn a_lost_graphics_device_ends_the_wait_for_messages() {
        thread::spawn(|| {
            let timer = unsafe { SetTimer(None, 0, 10, None) };
            let looks = std::cell::Cell::new(0);
            let lost = || {
                looks.set(looks.get() + 1);
                looks.get() == 3
            };
            assert!(!pump(|| false, lost), "taken for a window that fills its screen");
            assert_eq!(looks.get(), 3);
            assert!(pump(|| true, || false));
            let _ = unsafe { KillTimer(None, timer) };
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_closed_window_ends_its_capture() {
        // The window then looks for a new window of the same name (a game switching to full
        // screen opens one), or says the source is gone. Skipped where windows cannot be captured.
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE};
        use windows::core::w;
        let window = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("window capture test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 40, 40, 320, 200, None, None, None, None)
        };
        let Ok(window) = window else { return eprintln!("skipped, no window can be made here") };
        let options = SessionOptions { source: SourceId::Window(window.0 as isize), fps: 30, cursor: false, preview_fps: 0, record: None };
        let session = match Session::start(options, None) {
            Ok(s) => s,
            Err(e) => {
                let _ = unsafe { DestroyWindow(window) };
                return eprintln!("skipped, the window cannot be captured here: {e}");
            }
        };
        thread::sleep(Duration::from_millis(300));
        assert!(!session.is_finished(), "the capture ended while its window was open");
        let _ = unsafe { DestroyWindow(window) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while !session.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(session.is_finished(), "the capture went on after its window closed");
        assert_eq!(session.stop().1, None);
    }

    #[test]
    fn asking_windows_survives_another_thread_leaving_com() {
        // Another thread keeps COM running for a while (Media Foundation, audio). Asked from a
        // thread that had not started COM itself, the answer came through that thread's COM;
        // once it ended, Windows unloaded the code behind the cached answer, and asking again
        // ran into unloaded code and crashed the process.
        let (up, is_up) = mpsc::channel();
        let (down, is_down) = mpsc::channel::<()>();
        let keeper = thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            up.send(()).unwrap();
            is_down.recv().unwrap();
            CoUninitialize();
        });
        is_up.recv().unwrap();
        let asked = thread::spawn(move || {
            let first = min_interval_supported();
            down.send(()).unwrap();
            keeper.join().unwrap();
            assert_eq!(min_interval_supported(), first);
        });
        asked.join().unwrap();
    }
}
