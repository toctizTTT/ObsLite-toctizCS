//! Small Windows system calls the rest of the app needs.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use std::os::windows::io::AsRawHandle;
use std::sync::Arc;

use eframe::egui::epaint::text::Blob;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile};

use crate::i18n::Language;

/// The main window's handle, for the calls below.
pub fn window_handle(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Moves the hidden window's top-left corner to `position` (desktop pixels), unless its title bar
/// would then not be on any screen (one unplugged since): it then stays where the system put it.
/// A maximized window stays maximized, and goes there when restored.
pub fn move_window(window: isize, position: [i32; 2], maximized: bool) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, SW_HIDE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT,
    };
    let [x, y] = position;
    // A point of the title bar, past the frame's invisible border, to take hold of it by.
    let grip = POINT { x: x.saturating_add(80), y: y.saturating_add(16) };
    let screen = unsafe { MonitorFromPoint(grip, MONITOR_DEFAULTTONULL) };
    if screen.is_invalid() {
        return;
    }
    let hwnd = HWND(window as *mut _);
    if !maximized {
        let _ = unsafe { SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
        return;
    }
    let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_err() {
        return;
    }
    // The restored place is counted from its screen's work area (right of a taskbar on the left,
    // say), not from the desktop's corner.
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(screen, &mut info) }.as_bool() {
        return;
    }
    let normal = &mut placement.rcNormalPosition;
    let (dx, dy) = (x - (info.rcWork.left - info.rcMonitor.left) - normal.left, y - (info.rcWork.top - info.rcMonitor.top) - normal.top);
    (normal.left, normal.right, normal.top, normal.bottom) = (normal.left + dx, normal.right + dx, normal.top + dy, normal.bottom + dy);
    // Still hidden: eframe shows it, maximized, after its first picture.
    placement.showCmd = SW_HIDE.0 as u32;
    placement.flags = Default::default();
    let _ = unsafe { SetWindowPlacement(hwnd, &placement) };
}

/// Shows or removes the window's taskbar button (minimize to tray).
pub fn set_taskbar_button(window: isize, visible: bool) {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
    unsafe {
        // Already initialized as STA by winit on this thread; this only makes sure.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(list) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) else { return };
        if list.HrInit().is_ok() {
            let hwnd = HWND(window as *mut _);
            let _ = if visible { list.AddTab(hwnd) } else { list.DeleteTab(hwnd) };
        }
    }
}

/// Keeps the window out of screen captures (ours and other programs').
pub fn exclude_from_capture(window: isize, exclude: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
    let affinity = if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
    // Fails before Windows 10 2004; the window then simply stays capturable.
    let _ = unsafe { SetWindowDisplayAffinity(HWND(window as *mut _), affinity) };
}

/// CPU time used by this process so far, in 100 ns units.
pub fn process_cpu_time() -> Option<u64> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Some(ticks(kernel) + ticks(user))
}

/// The space free for Obs Lite on the disk of `dir`, a folder that exists, in bytes.
pub fn free_space(dir: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&windows::core::HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// The local date and time: year, month, day, hour, minute, second.
pub fn local_time() -> [u32; 6] {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond].map(u32::from)
}

/// The Windows display language.
pub fn system_language() -> Language {
    Language::from_lang_id(unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() })
}

/// A system font with the characters of Chinese or Japanese, as the file and the face in it.
pub fn cjk_font(language: Language) -> Option<(Blob, u32)> {
    // Each language's own UI font first: the same characters are drawn differently in each.
    let files: &[&str] = match language {
        Language::Japanese => &["YuGothR.ttc", "meiryo.ttc", "msgothic.ttc"],
        Language::ChineseSimplified => &["msyh.ttc", "simsun.ttc"],
        Language::ChineseTraditional => &["msjh.ttc", "mingliu.ttc"],
        _ => return None,
    };
    let fonts = PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
    files.iter().find_map(|file| Mapped::open(&fonts.join(file))).map(|font| (Arc::new(font) as Blob, 0))
}

/// Windows' own interface font, Segoe UI, regular and semibold, so the interface reads like the
/// rest of the system.
pub fn ui_fonts() -> Option<[(Blob, u32); 2]> {
    let fonts = PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
    let open = |file: &str| Mapped::open(&fonts.join(file)).map(|font| (Arc::new(font) as Blob, 0));
    Some([open("segoeui.ttf")?, open("seguisb.ttf")?])
}

/// A file mapped into memory, read only: its pages are read from the file as they are used and
/// are not memory of the process's own. A Chinese or Japanese font is 13 to 21 MB, of which the
/// interface draws a small part.
struct Mapped {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

// Nothing writes to the view, and it lives until dropped.
unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}

impl Mapped {
    fn open(path: &Path) -> Option<Self> {
        let file = std::fs::File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok().filter(|&len| len > 0)?;
        unsafe {
            let mapping = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY, 0, 0, None).ok()?;
            // The view keeps the mapping, and the mapping the file, open.
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let _ = CloseHandle(mapping);
            (!view.Value.is_null()).then_some(Self { view, len })
        }
    }
}

impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.view.Value as *const u8, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        let _ = unsafe { UnmapViewOfFile(self.view) };
    }
}

/// Release builds use the GUI subsystem; reattach to the parent console for selftest output.
pub fn attach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    unsafe {
        AttachConsole(u32::MAX);
    }
}

/// The event another start of Obs Lite sets to bring back this one's window; 0 when none.
static SHOW_EVENT: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The thread waiting on that event, joined before the event is closed.
static SHOW_WAITER: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> = std::sync::Mutex::new(None);

/// Whether this is the only Obs Lite running with the settings at `settings`. Started again while
/// one runs (hidden in the tray, say), it asks that one to show its window and returns `false`.
/// A portable copy, with its own settings, runs on its own. When the event cannot be made, both
/// run, as before.
pub fn single_instance(settings: Option<&Path>) -> bool {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};
    let key = settings.map_or(String::new(), |p| p.to_string_lossy().to_lowercase());
    // FNV-1a: the same name in every version, unlike the standard library's hasher.
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let name = windows::core::HSTRING::from(format!("Local\\obs-lite-{hash:016x}"));
    let Ok(event) = (unsafe { CreateEventW(None, false, false, &name) }) else { return true };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
        return false;
    }
    SHOW_EVENT.store(event.0 as isize, Ordering::Release);
    true
}

/// Calls `show` each time another start of Obs Lite asks for the window. The thread waits on the
/// event and costs nothing until then.
pub fn on_show_request(show: impl Fn() + Send + 'static) {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let event = SHOW_EVENT.load(Ordering::Acquire);
    if event == 0 {
        return;
    }
    let waiter = std::thread::Builder::new().name("show-request".into()).stack_size(64 * 1024).spawn(move || {
        let event = HANDLE(event as *mut _);
        while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 && !EXITING.load(Ordering::Acquire) {
            show();
        }
    });
    *SHOW_WAITER.lock().unwrap_or_else(|e| e.into_inner()) = waiter.ok();
}

/// Obs Lite is closing (finishing a recording can take a while): a start from now on opens a new
/// window instead of asking this one, which would never show it.
pub fn stop_show_requests() {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::SetEvent;
    let event = SHOW_EVENT.swap(0, Ordering::AcqRel);
    if event == 0 {
        return;
    }
    let event = HANDLE(event as *mut _);
    EXITING.store(true, Ordering::Release);
    let _ = unsafe { SetEvent(event) };
    // The handle is closed once nothing waits on it any more.
    if let Some(waiter) = SHOW_WAITER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = waiter.join();
    }
    let _ = unsafe { CloseHandle(event) };
}

/// Opens `dir` in Explorer.
pub fn open_folder(dir: &Path) {
    let _ = explorer().raw_arg(quoted(dir)).spawn();
}

/// Opens the folder that holds `file` in Explorer, with the file selected.
pub fn show_in_folder(file: &Path) {
    let mut arg = OsString::from("/select,");
    arg.push(quoted(file));
    let _ = explorer().raw_arg(arg).spawn();
}

/// Opens a local file with its default Windows application on a background thread.
pub fn open_file(path: &Path) {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    let target = HSTRING::from(path.as_os_str());
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        ShellExecuteW(None, w!("open"), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    });
}

static FAVORITE_LOCKS: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, std::fs::File>>> = std::sync::Mutex::new(None);

fn set_readonly_flag(path: &Path, readonly: bool) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() != readonly {
            perms.set_readonly(readonly);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Keeps Favorited clips protected from deletion on disk (`FILE_SHARE_READ | FILE_SHARE_WRITE`,
/// omitting `FILE_SHARE_DELETE`, plus the Read-Only attribute) while still allowing players to read them.
pub fn sync_favorite_locks(favorites: &[PathBuf]) {
    if cfg!(test) {
        return;
    }
    use std::collections::{HashMap, HashSet};
    use std::os::windows::fs::OpenOptionsExt;

    let wanted: HashSet<PathBuf> = favorites.iter().cloned().collect();
    let mut guard = FAVORITE_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let removed: Vec<PathBuf> = map.keys().filter(|p| !wanted.contains(*p)).cloned().collect();
    for path in removed {
        map.remove(&path);
        set_readonly_flag(&path, false);
    }
    for path in wanted {
        if !map.contains_key(&path) && path.is_file() {
            set_readonly_flag(&path, true);
            if let Ok(file) = std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(&path) {
                map.insert(path, file);
            }
        }
    }
}

/// Temporarily releases the folder delete lock and read-only flag for a clip before an in-place edit.
pub fn unlock_favorite_path(path: &Path) {
    if let Some(map) = FAVORITE_LOCKS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.remove(path);
    }
    set_readonly_flag(path, false);
}

/// Opens a web page in the default browser. Not through Explorer: it splits its arguments at
/// characters such as `=`, so a link with a query (`?file=msi`) opened the Documents folder.
/// On a thread of its own, as the browser may take a moment to answer.
pub fn open_url(url: &str) {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    let url = HSTRING::from(url);
    std::thread::spawn(move || unsafe {
        // What the shell asks of a thread that calls ShellExecute.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        ShellExecuteW(None, w!("open"), &url, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    });
}

/// Explorer from the Windows folder. Found by name, it would be looked for first in obs-lite's
/// own folder, which for the portable build may be a downloads folder.
fn explorer() -> Command {
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    let mut dir = [0u16; 260];
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut dir)) } as usize;
    match dir.get(..len).filter(|d| !d.is_empty()) {
        Some(dir) => Command::new(PathBuf::from(OsString::from_wide(dir)).join("explorer.exe")),
        None => Command::new("explorer"),
    }
}

/// `path` in quotes: Explorer splits its arguments at commas, which a path can hold, and a path
/// cannot hold a quote.
fn quoted(path: &Path) -> OsString {
    // Explorer opens another folder for a path with "/", which one typed in Settings may have.
    let path: Vec<u16> = path.as_os_str().encode_wide().map(|c| if c == u16::from(b'/') { u16::from(b'\\') } else { c }).collect();
    let mut arg = OsString::from("\"");
    arg.push(OsString::from_wide(&path));
    arg.push("\"");
    arg
}

/// The Windows version and the graphics cards, for a bug report, such as
/// "Windows 11 24H2 (build 26100), Intel(R) UHD Graphics + NVIDIA GeForce RTX 4060 Laptop GPU".
pub fn system_name() -> String {
    let build: u32 = windows_version_value("CurrentBuildNumber").and_then(|b| b.parse().ok()).unwrap_or(0);
    // Windows 11 still calls itself Windows 10 in ProductName; its builds start at 22000.
    let mut name = String::from(if build >= 22000 { "Windows 11" } else { "Windows 10" });
    if let Some(release) = windows_version_value("DisplayVersion") {
        name += &format!(" {release}");
    }
    if build > 0 {
        name += &format!(" (build {build})");
    }
    let cards = graphics_cards();
    if !cards.is_empty() {
        name += &format!(", {}", cards.join(" + "));
    }
    name
}

/// A text value of HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion.
fn windows_version_value(value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};
    let mut text = [0u16; 64];
    let mut bytes = std::mem::size_of_val(&text) as u32;
    let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let read = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, &HSTRING::from(value), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr().cast()), Some(&mut bytes)) };
    if read.is_err() {
        return None;
    }
    // The size counts the closing nul.
    let len = (bytes as usize / 2).saturating_sub(1).min(text.len());
    Some(String::from_utf16_lossy(&text[..len])).filter(|t| !t.is_empty())
}

/// The names of the graphics cards, without Windows' software renderer.
fn graphics_cards() -> Vec<String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return Vec::new() };
    let mut names: Vec<String> = Vec::new();
    // Listing stops at the first index with no card.
    for index in 0.. {
        let Ok(desc) = (unsafe { factory.EnumAdapters1(index).and_then(|a| a.GetDesc1()) }) else { break };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]).trim().to_owned();
        // A card is listed once per screen output group; the same name twice says nothing more.
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The path as the user should see it; on Windows, the path itself.
pub fn display_path(path: &Path) -> PathBuf {
    path.to_owned()
}

/// Files are never kept only in memory here (that is the Linux sandbox's case).
pub fn volatile(_path: &Path) -> bool {
    false
}

/// Starts COM on this thread (multithreaded) unless it already runs here, as it must before
/// calling Windows Runtime APIs, and keeps the multithreaded apartment up for good. windows-rs
/// caches the objects those APIs are reached through, for the whole process; once every thread
/// that had started COM ended, Windows unloaded the code behind them, and the next call crashed.
/// On the UI thread, which winit started as single-threaded, the first part changes nothing.
pub fn init_com() {
    use std::sync::Once;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx};
    static KEEP_MTA: Once = Once::new();
    // The cookie would only give the usage back, which is never wanted.
    KEEP_MTA.call_once(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// An HTTP client for GitHub, for a thread of its own.
fn http_client() -> windows::core::Result<windows::Web::Http::HttpClient> {
    use windows::core::HSTRING;
    init_com();
    let client = windows::Web::Http::HttpClient::new()?;
    // GitHub's API rejects requests without a User-Agent.
    let agent = concat!("obs-lite/", env!("CARGO_PKG_VERSION"));
    client.DefaultRequestHeaders()?.TryAppendWithoutValidation(&HSTRING::from("User-Agent"), &HSTRING::from(agent))?;
    Ok(client)
}

fn uri(url: &str) -> windows::core::Result<windows::Foundation::Uri> {
    windows::Foundation::Uri::CreateUri(&windows::core::HSTRING::from(url))
}

/// For an error the user can do something about, a plain sentence from `known` followed by the
/// error's code (for bug reports); any other error as Windows words it.
pub fn explain(e: &windows::core::Error, known: &[(windows::core::HRESULT, &str)]) -> String {
    match known.iter().find(|(code, _)| *code == e.code()) {
        Some((code, text)) => format!("{text} ({code})"),
        None => e.to_string(),
    }
}

/// GET `url` and return the body as text.
pub fn http_get(url: &str) -> Result<String, String> {
    let get = || -> windows::core::Result<String> { Ok(http_client()?.GetStringAsync(&uri(url)?)?.join()?.to_string()) };
    get().map_err(|e| e.to_string())
}

/// GET `url`, following redirects, and return the body.
pub fn http_get_bytes(url: &str) -> Result<Vec<u8>, String> {
    let get = || -> windows::core::Result<Vec<u8>> {
        let buffer = http_client()?.GetBufferAsync(&uri(url)?)?.join()?;
        let mut bytes = vec![0; buffer.Length()? as usize];
        windows::Storage::Streams::DataReader::FromBuffer(&buffer)?.ReadBytes(&mut bytes)?;
        Ok(bytes)
    };
    get().map_err(|e| e.to_string())
}

/// SHA-256 of `data`, from Windows' own cryptography.
pub fn sha256(data: &[u8]) -> Result<[u8; 32], String> {
    use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut hash = [0; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash) }.ok().map_err(|e| e.to_string())?;
    Ok(hash)
}

/// Starts the installer `msi` with no questions, only a progress bar, then `exe` again. Called as
/// the very last thing before exiting: Windows Installer takes seconds to get to replacing files,
/// so by then this process has ended. Each program is waited for with `start /wait`.
pub fn install_and_restart(msi: &Path, exe: &Path) -> Result<(), String> {
    // Inside the quotes cmd takes everything literally but % (environment variables).
    if [msi, exe].iter().any(|p| p.as_os_str().to_string_lossy().contains(['"', '%'])) {
        return Err("unexpected character in a path".into());
    }
    let system = system_dir().ok_or("no system folder")?;
    let mut line = OsString::from("/d /c start \"\" /wait ");
    line.push(quoted(&system.join("msiexec.exe")));
    line.push(" /i ");
    line.push(quoted(msi));
    line.push(" /passive & start \"\" ");
    line.push(quoted(exe));
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new(system.join("cmd.exe")).raw_arg(line).creation_flags(CREATE_NO_WINDOW).spawn().map(drop).map_err(|e| e.to_string())
}

/// Shows `text` for two seconds in a small box at the top of the screen with the mouse, kept out
/// of every capture as the window can be: a toast would end up in a recording of the screen. A
/// red dot heads it when `on`, a grey one otherwise. A newer one replaces it. Nothing is shown
/// where Windows cannot keep it out of captures (before Windows 10 2004).
pub fn flash(text: &str, on: bool) {
    if cfg!(test) {
        return;
    }
    let text: Vec<u16> = text.encode_utf16().collect();
    // Numbered here, in the order asked for: each box is made on its own thread, and an older one
    // can be ready after a newer one.
    let number = FLASHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        let _ = show_flash(text, on, number);
    });
}

/// How many `flash` boxes were asked for.
static FLASHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of the newest `flash` box shown, and its window while it is open (0 otherwise), to
/// close when a newer one comes.
static FLASH: std::sync::Mutex<(u64, isize)> = std::sync::Mutex::new((0, 0));

/// What a `flash` box draws.
struct Flash {
    text: Vec<u16>,
    font: windows::Win32::Graphics::Gdi::HFONT,
    on: bool,
    /// Pixels per point on its screen, times 96.
    dpi: i32,
}

fn show_flash(text: Vec<u16>, on: bool, number: u64) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{LPARAM, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DeleteObject, FW_SEMIBOLD, GetDC, GetMonitorInfoW,
        GetTextExtentPoint32W, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, MSG, PostMessageW, RegisterClassW,
        SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow, LWA_ALPHA,
        WDA_EXCLUDEFROMCAPTURE, WM_CLOSE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    let instance = unsafe { GetModuleHandleW(None) }?;
    let class = w!("ObsLiteFlash");
    let window_class = WNDCLASSW { lpfnWndProc: Some(flash_procedure), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
    // Fails once the class is registered, which is fine.
    unsafe { RegisterClassW(&window_class) };

    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor) }?;
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.ok()?;
    let (mut dpi, mut dpi_y) = (96, 96);
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) };
    let dpi = dpi as i32;
    let px = |points: i32| points * dpi / 96;

    let font = unsafe {
        CreateFontW(
            -px(15),
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    };
    let mut size = SIZE::default();
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        let _ = GetTextExtentPoint32W(dc, &text, &mut size);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
    }
    let (width, height) = (px(16 + 10 + 10 + 18) + size.cx, px(20) + size.cy);
    let work = info.rcWork;
    // An error can be longer than the screen is wide: it is cut with an ellipsis.
    let width = width.min(work.right - work.left - px(48));
    let (x, y) = (work.left + (work.right - work.left - width) / 2, work.top + px(24));

    // Never activated, never in the way of the mouse, on top of everything but exclusive full screen.
    let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
    let window = unsafe { CreateWindowExW(style, class, PCWSTR::null(), WS_POPUP, x, y, width, height, None, None, Some(instance.into()), None) };
    let window = match window {
        Ok(window) => window,
        Err(e) => {
            let _ = unsafe { DeleteObject(font.into()) };
            return Err(e);
        }
    };
    let mut flash = Flash { text, font, on, dpi };
    // Out of captures before it is ever shown; where Windows cannot do that, it is not shown.
    let shown = unsafe { SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) }.is_ok()
        && unsafe { SetLayeredWindowAttributes(window, Default::default(), 240, LWA_ALPHA) }.is_ok();
    // Shown only if no newer box was shown meanwhile; an older one still open is closed.
    let newest = shown && {
        let mut newest = FLASH.lock().unwrap_or_else(|e| e.into_inner());
        if number > newest.0 {
            if newest.1 != 0 {
                let _ = unsafe { PostMessageW(Some(HWND(newest.1 as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            *newest = (number, window.0 as isize);
            true
        } else {
            false
        }
    };
    if newest {
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, &mut flash as *mut Flash as isize);
            // Rounded like other Windows 11 pop-ups; Windows 10 ignores it.
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, size_of_val(&round) as u32);
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            SetTimer(Some(window), 1, 2000, None);
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                DispatchMessageW(&message);
            }
        }
        let mut newest = FLASH.lock().unwrap_or_else(|e| e.into_inner());
        if newest.1 == window.0 as isize {
            newest.1 = 0;
        }
    } else {
        let _ = unsafe { DestroyWindow(window) };
    }
    let _ = unsafe { DeleteObject(flash.font.into()) };
    Ok(())
}

/// A `size` pixels wide circle of `colour` on `background` (RGB), its edge smoothed from 4×4
/// samples per pixel, as 32-bit BGR pixels, top row first.
fn round_dot(size: i32, background: [u8; 3], colour: [u8; 3]) -> Vec<u32> {
    const SAMPLES: i32 = 4;
    let radius = size as f32 / 2.0;
    let mut pixels = Vec::with_capacity((size * size).max(0) as usize);
    for y in 0..size {
        for x in 0..size {
            let mut inside = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let dx = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32 - radius;
                    let dy = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32 - radius;
                    inside += i32::from(dx * dx + dy * dy <= radius * radius);
                }
            }
            let cover = inside as f32 / (SAMPLES * SAMPLES) as f32;
            let mix = |i: usize| (f32::from(background[i]) + (f32::from(colour[i]) - f32::from(background[i])) * cover).round() as u32;
            pixels.push(mix(0) << 16 | mix(1) << 8 | mix(2));
        }
    }
    pixels
}

unsafe extern "system" fn flash_procedure(window: HWND, message: u32, wparam: windows::Win32::Foundation::WPARAM, lparam: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{COLORREF, LRESULT, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateSolidBrush, DIB_RGB_COLORS, DeleteObject,
        EndPaint, FillRect, PAINTSTRUCT, SelectObject, SetBkMode, SetDIBitsToDevice, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, PostQuitMessage, WM_CLOSE, WM_DESTROY, WM_PAINT, WM_TIMER};
    let rgb = |r: u8, g: u8, b: u8| COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
    let mut area = RECT::default();
    let _ = unsafe { GetClientRect(window, &mut area) };
    match message {
        WM_TIMER | WM_CLOSE => {
            let _ = unsafe { DestroyWindow(window) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_PAINT => {
            let flash = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut Flash;
            let mut paint = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(window, &mut paint) };
            if let Some(flash) = unsafe { flash.as_mut() } {
                let px = |points: i32| points * flash.dpi / 96;
                unsafe {
                    // The app's colours: grey 6 behind, red or grey 1 for the dot, light text.
                    let background = CreateSolidBrush(rgb(0x27, 0x2A, 0x33));
                    FillRect(dc, &area, background);
                    let _ = DeleteObject(background.into());
                    // GDI draws a small circle with jagged edges: this one is smoothed.
                    let size = px(10);
                    let colour = if flash.on { [0xE3, 0x3B, 0x57] } else { [0x5B, 0x62, 0x73] };
                    let dot = round_dot(size, [0x27, 0x2A, 0x33], colour);
                    let header = BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: size,
                        biHeight: -size, // top row first
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    };
                    let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
                    let top = (area.top + area.bottom - size) / 2;
                    let rows = size as u32;
                    SetDIBitsToDevice(dc, px(16), top, rows, rows, 0, 0, 0, rows, dot.as_ptr().cast(), &info, DIB_RGB_COLORS);
                    let old_font = SelectObject(dc, flash.font.into());
                    SetTextColor(dc, rgb(0xE8, 0xEA, 0xF0));
                    SetBkMode(dc, TRANSPARENT);
                    let left = px(36);
                    let right = (area.right - px(18)).max(left);
                    draw_line(dc, &flash.text, left, area.top, area.bottom, right - left);
                    SelectObject(dc, old_font);
                }
            }
            let _ = unsafe { EndPaint(window, &paint) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Shows `text` in a Windows toast notification, on its own thread; one that cannot be shown is
/// left out. Windows heads it with the app's name, registered per user in HKCU (the installer
/// removes it on uninstall), so the portable version shows it too.
pub fn notify(text: &str) {
    if cfg!(test) {
        return;
    }
    let text = text.to_owned();
    std::thread::spawn(move || {
        // WinRT needs COM on the calling thread.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let _ = show_toast(&text);
    });
}

fn show_toast(text: &str) -> windows::core::Result<()> {
    use std::sync::Once;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;

    const AUMID: &str = "io.github.25Dark25.ObsLite";
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(|| register_aumid(AUMID, "Obs Lite"));

    let xml = format!("<toast><visual><binding template=\"ToastGeneric\"><text>{}</text></binding></visual></toast>", escape_xml(text));
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?;
    notifier.Show(&toast)
}

fn register_aumid(aumid: &str, display_name: &str) {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::core::{PCWSTR, w};

    let sub_key: Vec<u16> = format!("SOFTWARE\\Classes\\AppUserModelId\\{aumid}\0").encode_utf16().collect();
    let name: Vec<u16> = format!("{display_name}\0").encode_utf16().collect();
    let mut hkey = HKEY::default();
    unsafe {
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_key.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .is_ok()
        {
            let bytes = std::slice::from_raw_parts(name.as_ptr() as *const u8, name.len() * 2);
            let _ = RegSetValueExW(hkey, w!("DisplayName"), Some(0), REG_SZ, Some(bytes));
            let _ = RegCloseKey(hkey);
        }
    }
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// System32, so that cmd and msiexec are never looked for in obs-lite's own folder first.
fn system_dir() -> Option<PathBuf> {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut dir = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut dir)) } as usize;
    dir.get(..len).filter(|d| !d.is_empty()).map(|d| PathBuf::from(OsString::from_wide(d)))
}

/// Adds or removes Obs Lite from `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` with `--minimized`.
pub fn set_start_with_windows(enable: bool) -> Result<(), String> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::w;

    let mut hkey = HKEY::default();
    let opened = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"), Some(0), KEY_SET_VALUE, &mut hkey) };
    if let Err(e) = opened.ok() {
        return Err(e.to_string());
    }
    let result = if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let command = format!("\"{}\" --minimized", exe.display());
        let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
        unsafe { RegSetValueExW(hkey, w!("ObsLite"), Some(0), REG_SZ, Some(bytes)) }.ok().map_err(|e| e.to_string())
    } else {
        let status = unsafe { RegDeleteValueW(hkey, w!("ObsLite")) };
        if status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            status.ok().map_err(|e| e.to_string())
        }
    };
    let _ = unsafe { RegCloseKey(hkey) };
    result
}

/// Applies the requested Win32 process priority class.
pub fn set_process_priority(priority: crate::config::ProcessPriority) -> Result<(), String> {
    use windows::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, SetPriorityClass,
    };
    let class = match priority {
        crate::config::ProcessPriority::Normal => NORMAL_PRIORITY_CLASS,
        crate::config::ProcessPriority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
        crate::config::ProcessPriority::High => HIGH_PRIORITY_CLASS,
    };
    unsafe { SetPriorityClass(GetCurrentProcess(), class) }.map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ Reusable Win32 GDI Replay Toast

const WM_APP_REPLAY_TOAST: u32 = 0x8000 + 42;
const TOAST_TIMER_ID: usize = 1;

struct ToastPayload {
    title: Vec<u16>,
    detail: Vec<u16>,
    now_label: Vec<u16>,
    is_error: bool,
    blur: bool,
    corner: crate::config::ToastCorner,
    duration_ms: u32,
}

struct ToastWindow {
    brand_font: windows::Win32::Graphics::Gdi::HFONT,
    title_font: windows::Win32::Graphics::Gdi::HFONT,
    detail_font: windows::Win32::Graphics::Gdi::HFONT,
    dpi: i32,
    blur_applied: Option<bool>,
}

struct ToastHandle {
    hwnd: isize,
    pending: std::sync::Arc<std::sync::Mutex<Option<ToastPayload>>>,
}

static REPLAY_TOAST: std::sync::OnceLock<Option<ToastHandle>> = std::sync::OnceLock::new();
static TOAST_STATE: std::sync::Mutex<Option<std::sync::Arc<std::sync::Mutex<Option<ToastPayload>>>>> = std::sync::Mutex::new(None);

/// Shows or updates the single persistent pure Win32 GDI replay toast without stealing focus.
pub fn replay_toast(
    title: &str,
    detail: &str,
    now_label: &str,
    is_error: bool,
    corner: crate::config::ToastCorner,
    duration_ms: u32,
    blur: bool,
) {
    if cfg!(test) {
        return;
    }
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

    let Some(handle) = REPLAY_TOAST.get_or_init(spawn_toast_thread).as_ref() else { return };
    let payload = ToastPayload {
        title: title.encode_utf16().collect(),
        detail: detail.encode_utf16().collect(),
        now_label: now_label.encode_utf16().collect(),
        is_error,
        blur,
        corner,
        duration_ms: duration_ms.clamp(500, 10_000),
    };
    *handle.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(payload);
    let _ = unsafe { PostMessageW(Some(HWND(handle.hwnd as *mut _)), WM_APP_REPLAY_TOAST, WPARAM(0), LPARAM(0)) };
}

fn spawn_toast_thread() -> Option<ToastHandle> {
    use std::sync::{Arc, Mutex, mpsc};
    let pending: Arc<Mutex<Option<ToastPayload>>> = Arc::new(Mutex::new(None));
    *TOAST_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(pending.clone());
    let (tx, rx) = mpsc::channel::<Option<isize>>();
    std::thread::Builder::new()
        .name("replay-toast".into())
        .stack_size(1024 * 1024)
        .spawn(move || {
            toast_thread_main(tx);
        })
        .ok()?;
    let hwnd = rx.recv().ok()??;
    Some(ToastHandle { hwnd, pending })
}

fn make_toast_font(height_px: i32, weight: i32) -> windows::Win32::Graphics::Gdi::HFONT {
    use windows::Win32::Graphics::Gdi::{ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS};
    use windows::core::w;
    unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

fn set_window_blur(hwnd: HWND, enable: bool) {
    use std::ffi::c_void;
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::core::{PCSTR, w};

    #[repr(C)]
    struct AccentPolicy {
        accent_state: u32,
        accent_flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }
    #[repr(C)]
    struct WindowCompositionAttribData {
        attrib: u32,
        pv_data: *mut c_void,
        cb_data: usize,
    }

    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_DISABLED: u32 = 0;
    const ACCENT_ENABLE_BLURBEHIND: u32 = 3;

    type SetWcaFn = unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;
    let Ok(user32) = (unsafe { GetModuleHandleW(w!("user32.dll")) }) else { return };
    let Some(proc) = (unsafe { GetProcAddress(user32, PCSTR(b"SetWindowCompositionAttribute\0".as_ptr())) }) else {
        return;
    };
    let set_wca: SetWcaFn = unsafe { std::mem::transmute(proc) };
    let mut policy = AccentPolicy {
        accent_state: if enable { ACCENT_ENABLE_BLURBEHIND } else { ACCENT_DISABLED },
        accent_flags: 2,
        gradient_color: 0,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: WCA_ACCENT_POLICY,
        pv_data: (&mut policy as *mut AccentPolicy).cast(),
        cb_data: size_of::<AccentPolicy>(),
    };
    unsafe {
        let _ = set_wca(hwnd, &mut data);
    }
}

fn toast_thread_main(ready: std::sync::mpsc::Sender<Option<isize>>) {
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{DeleteObject, FW_BOLD, FW_NORMAL, FW_SEMIBOLD};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GWLP_USERDATA, GetMessageW, MSG, RegisterClassW, SetWindowDisplayAffinity,
        SetWindowLongPtrW, WDA_EXCLUDEFROMCAPTURE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
        let _ = ready.send(None);
        return;
    };
    let class = w!("ObsLiteReplayToast");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(toast_procedure),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let ex_style = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT;
    let Ok(hwnd) = (unsafe { CreateWindowExW(ex_style, class, PCWSTR::null(), WS_POPUP, 0, 0, 1, 1, None, None, Some(instance.into()), None) }) else {
        let _ = ready.send(None);
        return;
    };
    let mut state = ToastWindow {
        brand_font: make_toast_font(12, FW_BOLD.0 as i32),
        title_font: make_toast_font(13, FW_SEMIBOLD.0 as i32),
        detail_font: make_toast_font(12, FW_NORMAL.0 as i32),
        dpi: 96,
        blur_applied: None,
    };
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let square = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &square as *const _ as _, size_of_val(&square) as u32);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut state as *mut ToastWindow as isize);
    }
    if ready.send(Some(hwnd.0 as isize)).is_err() {
        unsafe {
            let _ = DeleteObject(state.brand_font.into());
            let _ = DeleteObject(state.title_font.into());
            let _ = DeleteObject(state.detail_font.into());
        }
        return;
    }
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        let _ = DeleteObject(state.brand_font.into());
        let _ = DeleteObject(state.title_font.into());
        let _ = DeleteObject(state.detail_font.into());
    }
}

/// Draws `text` on one line at `x`, centred vertically between `top` and `bottom`, cut with an
/// ellipsis to fit `max_width`. Done with `GetTextExtentExPointW` + `TextOutW` on purpose: the
/// toast used to call `DrawTextW(.. DT_END_ELLIPSIS)`, which crashed inside USER32 with an access
/// violation when a replay was saved from the hotkey.
unsafe fn draw_line(dc: windows::Win32::Graphics::Gdi::HDC, text: &[u16], x: i32, top: i32, bottom: i32, max_width: i32) {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{GetTextExtentExPointW, GetTextExtentPoint32W, TextOutW};
    if text.is_empty() || max_width <= 0 {
        return;
    }
    let (mut fit, mut size) = (0i32, SIZE::default());
    let text_ptr = windows::core::PCWSTR(text.as_ptr());
    let len = i32::try_from(text.len()).unwrap_or(i32::MAX);
    if !unsafe { GetTextExtentExPointW(dc, text_ptr, len, max_width, Some(&mut fit), None, &mut size) }.as_bool() {
        return;
    }
    let fit = usize::try_from(fit).unwrap_or(0).min(text.len());
    let mut shown: Vec<u16> = text[..fit].to_vec();
    if fit < text.len() {
        shown.truncate(fit.saturating_sub(1));
        shown.push(0x2026);
    }
    let mut height = SIZE::default();
    if !unsafe { GetTextExtentPoint32W(dc, &shown, &mut height) }.as_bool() {
        return;
    }
    let y = top + ((bottom - top) - height.cy) / 2;
    let _ = unsafe { TextOutW(dc, x, y, &shown) };
}

fn premul_pixel(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let alpha = u32::from(a);
    let pr = (u32::from(r) * alpha + 127) / 255;
    let pg = (u32::from(g) * alpha + 127) / 255;
    let pb = (u32::from(b) * alpha + 127) / 255;
    (alpha << 24) | (pr << 16) | (pg << 8) | pb
}

fn composite_over(dst: u32, sr: u8, sg: u8, sb: u8, sa: u8) -> u32 {
    if sa == 0 {
        return dst;
    }
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let a = u32::from(sa);
    let inv = 255 - a;
    let sr_p = (u32::from(sr) * a + 127) / 255;
    let sg_p = (u32::from(sg) * a + 127) / 255;
    let sb_p = (u32::from(sb) * a + 127) / 255;

    let out_a = (a + (da * inv + 127) / 255).min(255);
    let out_r = (sr_p + (dr * inv + 127) / 255).min(out_a);
    let out_g = (sg_p + (dg * inv + 127) / 255).min(out_a);
    let out_b = (sb_p + (db * inv + 127) / 255).min(out_a);
    (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b
}

fn draw_sharp_card(width: i32, height: i32, blur: bool, is_error: bool) -> Vec<u32> {
    let mut pixels = vec![0u32; (width * height) as usize];
    let (bg_r, bg_g, bg_b, bg_a) = if blur { (20u8, 22u8, 28u8, 184u8) } else { (24u8, 26u8, 33u8, 250u8) };
    let (bd_r, bd_g, bd_b, bd_a) = if is_error {
        (230u8, 62u8, 90u8, 238u8)
    } else if blur {
        (165u8, 172u8, 190u8, 145u8)
    } else {
        (132u8, 138u8, 156u8, 175u8)
    };
    let interior = premul_pixel(bg_r, bg_g, bg_b, bg_a);
    let border = composite_over(interior, bd_r, bd_g, bd_b, bd_a);

    for y in 0..height {
        for x in 0..width {
            let on_edge = x == 0 || x == width - 1 || y == 0 || y == height - 1;
            pixels[(y * width + x) as usize] = if on_edge { border } else { interior };
        }
    }
    pixels
}

fn draw_circular_logo(pixels: &mut [u32], width: i32, height: i32, cx: f32, cy: f32, radius: f32) {
    let icon = crate::ICON_RGBA;
    if icon.len() < 64 * 64 * 4 || radius <= 1.0 {
        return;
    }
    let min_x = ((cx - radius - 1.5).floor() as i32).max(0);
    let max_x = ((cx + radius + 1.5).ceil() as i32).min(width - 1);
    let min_y = ((cy - radius - 1.5).floor() as i32).max(0);
    let max_y = ((cy + radius + 1.5).ceil() as i32).min(height - 1);
    let inv_d = 1.0 / (2.0 * radius);

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let d = (dx * dx + dy * dy).sqrt();
            let circle_cov = (radius - d + 0.5).clamp(0.0, 1.0);
            if circle_cov <= 0.0 {
                continue;
            }
            let u = ((dx + radius) * inv_d * 63.0).clamp(0.0, 63.0);
            let v = ((dy + radius) * inv_d * 63.0).clamp(0.0, 63.0);
            let sx = (u.round() as usize).min(63);
            let sy = (v.round() as usize).min(63);
            let p = (sy * 64 + sx) * 4;
            let a = (f32::from(icon[p + 3]) * circle_cov).round() as u8;
            let idx = (y * width + x) as usize;
            // Subtle dark circle plate behind translucent edge pixels of the OBS icon.
            let backed = composite_over(pixels[idx], 16, 18, 24, (230.0 * circle_cov).round() as u8);
            pixels[idx] = composite_over(backed, icon[p], icon[p + 1], icon[p + 2], a);
        }
    }
}

unsafe fn draw_text_to_card(
    pixels: &mut [u32],
    card_w: i32,
    card_h: i32,
    font: windows::Win32::Graphics::Gdi::HFONT,
    text: &[u16],
    dst_x: i32,
    top: i32,
    bottom: i32,
    max_width: i32,
    color: (u8, u8, u8),
) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, FillRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    };
    let box_h = (bottom - top).max(1);
    let box_w = max_width.min(card_w - dst_x).max(0);
    if text.is_empty() || box_w <= 0 {
        return;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: box_w,
            biHeight: -box_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return;
        };
        let old_bmp = SelectObject(dc, dib.into());
        let old_font = SelectObject(dc, font.into());
        let black = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0));
        let rect = RECT { left: 0, top: 0, right: box_w, bottom: box_h };
        FillRect(dc, &rect, black);
        let _ = DeleteObject(black.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x00FF_FFFF));
        draw_line(dc, text, 0, 0, box_h, box_w);
        let _ = windows::Win32::Graphics::Gdi::GdiFlush();

        if !bits.is_null() {
            let src = std::slice::from_raw_parts(bits.cast::<u32>(), (box_w * box_h) as usize);
            for y in 0..box_h {
                let cy = top + y;
                if cy < 0 || cy >= card_h {
                    continue;
                }
                for x in 0..box_w {
                    let cx = dst_x + x;
                    if cx < 0 || cx >= card_w {
                        continue;
                    }
                    let px = src[(y * box_w + x) as usize];
                    let r = ((px >> 16) & 0xFF) as u8;
                    let g = ((px >> 8) & 0xFF) as u8;
                    let b = (px & 0xFF) as u8;
                    let cov = r.max(g).max(b);
                    if cov > 0 {
                        let idx = (cy * card_w + cx) as usize;
                        pixels[idx] = composite_over(pixels[idx], color.0, color.1, color.2, cov);
                    }
                }
            }
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_bmp);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(dc);
    }
}

unsafe fn present_layered_card(hwnd: HWND, pixels: &[u32], x: i32, y: i32, width: i32, height: i32) {
    use windows::Win32::Foundation::{COLORREF, POINT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_TOPMOST, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow, ULW_ALPHA,
        UpdateLayeredWindow,
    };

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return;
        };
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u32>(), pixels.len());
        }
        let old = SelectObject(dc, dib.into());
        let pt_dst = POINT { x, y };
        let pt_src = POINT { x: 0, y: 0 };
        let size = SIZE { cx: width, cy: height };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(hwnd, None, Some(&pt_dst), Some(&size), Some(dc), Some(&pt_src), COLORREF(0), Some(&blend), ULW_ALPHA);
        SelectObject(dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(dc);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

unsafe extern "system" fn toast_procedure(
    window: HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{LRESULT, POINT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        DeleteObject, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, GetDC, GetMonitorInfoW, GetTextExtentPoint32W,
        MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, ReleaseDC, SelectObject, SetWindowRgn,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, KillTimer, SW_HIDE, SetTimer, ShowWindow, WM_TIMER,
    };

    match message {
        WM_APP_REPLAY_TOAST => {
            let payload = TOAST_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|p| p.lock().unwrap_or_else(|e| e.into_inner()).take());
            let ptr = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut ToastWindow;
            if let (Some(payload), Some(state)) = (payload, unsafe { ptr.as_mut() }) {
                let mut cursor = POINT::default();
                let _ = unsafe { GetCursorPos(&mut cursor) };
                let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY) };
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
                let (mut dpi, mut dpi_y) = (96u32, 96u32);
                let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) };
                let dpi = (dpi as i32).max(96);
                if dpi != state.dpi {
                    state.dpi = dpi;
                    unsafe {
                        let _ = DeleteObject(state.brand_font.into());
                        let _ = DeleteObject(state.title_font.into());
                        let _ = DeleteObject(state.detail_font.into());
                    }
                    state.brand_font = make_toast_font(12 * dpi / 96, FW_BOLD.0 as i32);
                    state.title_font = make_toast_font(13 * dpi / 96, FW_SEMIBOLD.0 as i32);
                    state.detail_font = make_toast_font(12 * dpi / 96, FW_NORMAL.0 as i32);
                }
                let px = |pts: i32| pts * state.dpi / 96;
                let brand: Vec<u16> = "OBS LITE".encode_utf16().collect();

                let (mut bs, mut ns, mut ts, mut ds) = (SIZE::default(), SIZE::default(), SIZE::default(), SIZE::default());
                unsafe {
                    let dc = GetDC(None);
                    let old = SelectObject(dc, state.brand_font.into());
                    let _ = GetTextExtentPoint32W(dc, &brand, &mut bs);
                    SelectObject(dc, state.detail_font.into());
                    let _ = GetTextExtentPoint32W(dc, &payload.now_label, &mut ns);
                    let _ = GetTextExtentPoint32W(dc, &payload.detail, &mut ds);
                    SelectObject(dc, state.title_font.into());
                    let _ = GetTextExtentPoint32W(dc, &payload.title, &mut ts);
                    SelectObject(dc, old);
                    ReleaseDC(None, dc);
                }
                let work = info.rcWork;
                let max_w = (work.right - work.left - px(48)).max(px(240));
                let logo_size = px(18);
                let pad_x = px(16);
                let pad_y = px(11);
                let header_w = logo_size + px(8) + bs.cx + px(24) + ns.cx;
                let body_w = ts.cx.max(ds.cx);
                let width = (pad_x * 2 + header_w.max(body_w)).clamp(px(290), max_w.min(px(440)));
                let has_detail = !payload.detail.is_empty();
                let header_h = logo_size.max(bs.cy).max(ns.cy);
                let height = if has_detail {
                    pad_y * 2 + header_h + px(6) + ts.cy + px(2) + ds.cy
                } else {
                    pad_y * 2 + header_h + px(6) + ts.cy
                };
                let margin = px(20);
                let (x, y) = match payload.corner {
                    crate::config::ToastCorner::TopLeft => (work.left + margin, work.top + margin),
                    crate::config::ToastCorner::TopRight => (work.right - width - margin, work.top + margin),
                    crate::config::ToastCorner::BottomLeft => (work.left + margin, work.bottom - height - margin),
                    crate::config::ToastCorner::BottomRight => (work.right - width - margin, work.bottom - height - margin),
                };

                if state.blur_applied != Some(payload.blur) {
                    set_window_blur(window, payload.blur);
                    state.blur_applied = Some(payload.blur);
                }
                unsafe {
                    let _ = SetWindowRgn(window, None, false);
                }

                let mut pixels = draw_sharp_card(width, height, payload.blur, payload.is_error);
                let logo_cx = pad_x as f32 + logo_size as f32 * 0.5;
                let logo_cy = pad_y as f32 + header_h as f32 * 0.5;
                draw_circular_logo(&mut pixels, width, height, logo_cx, logo_cy, logo_size as f32 * 0.5);

                let text_w = (width - pad_x * 2).max(40);
                let brand_x = pad_x + logo_size + px(8);
                let now_x = (width - pad_x - ns.cx).max(brand_x + px(4));
                let header_bot = pad_y + header_h;
                let title_top = header_bot + px(4);
                let title_bot = title_top + ts.cy + px(2);
                let title_color = if payload.is_error { (255, 146, 162) } else { (248, 250, 254) };
                unsafe {
                    draw_text_to_card(
                        &mut pixels,
                        width,
                        height,
                        state.brand_font,
                        &brand,
                        brand_x,
                        pad_y,
                        header_bot,
                        (now_x - brand_x - px(6)).max(20),
                        (245, 247, 252),
                    );
                    draw_text_to_card(
                        &mut pixels,
                        width,
                        height,
                        state.detail_font,
                        &payload.now_label,
                        now_x,
                        pad_y,
                        header_bot,
                        width - pad_x - now_x,
                        (212, 217, 228),
                    );
                    draw_text_to_card(
                        &mut pixels,
                        width,
                        height,
                        state.title_font,
                        &payload.title,
                        pad_x,
                        title_top,
                        title_bot,
                        text_w,
                        title_color,
                    );
                    if has_detail {
                        let detail_top = title_bot;
                        let detail_bot = (detail_top + ds.cy + px(2)).min(height - pad_y + px(2));
                        draw_text_to_card(
                            &mut pixels,
                            width,
                            height,
                            state.detail_font,
                            &payload.detail,
                            pad_x,
                            detail_top,
                            detail_bot,
                            text_w,
                            (196, 202, 216),
                        );
                    }
                }
                unsafe {
                    present_layered_card(window, &pixels, x, y, width, height);
                    SetTimer(Some(window), TOAST_TIMER_ID, payload.duration_ms, None);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            unsafe {
                let _ = KillTimer(Some(window), TOAST_TIMER_ID);
                let _ = ShowWindow(window, SW_HIDE);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_error_is_said_plainly_with_its_code() {
        use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
        let known = [(E_ACCESSDENIED, "no access")];
        assert_eq!(explain(&E_ACCESSDENIED.into(), &known), "no access (0x80070005)");
        // Any other keeps Windows' own words.
        let other = windows::core::Error::from(E_FAIL);
        assert_eq!(explain(&other, &known), other.to_string());
    }

    #[test]
    fn a_mapped_file_reads_as_its_bytes() {
        let path = std::env::temp_dir().join(format!("obs-lite-mapped-{}.bin", std::process::id()));
        let bytes: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let mapped = Mapped::open(&path).unwrap();
        assert_eq!(mapped.as_ref(), bytes.as_slice());
        drop(mapped);
        // Unmapped: the file can go.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, []).unwrap();
        assert!(Mapped::open(&path).is_none(), "an empty file cannot be mapped");
        std::fs::remove_file(&path).unwrap();
        assert!(Mapped::open(&path).is_none());
    }

    #[test]
    fn a_second_start_shows_the_first_window_until_it_closes() {
        let dir = std::env::temp_dir().join(format!("obs-lite-instance-{}", std::process::id()));
        let (settings, portable) = (dir.join("settings.json"), dir.join("portable").join("settings.json"));
        assert!(single_instance(Some(&settings)));
        let (tx, rx) = std::sync::mpsc::channel();
        on_show_request(move || tx.send(()).unwrap());
        // Started again with the same settings (any case of the path): the first is asked to show.
        assert!(!single_instance(Some(&PathBuf::from(settings.to_string_lossy().to_ascii_uppercase()))));
        rx.recv_timeout(std::time::Duration::from_secs(2)).expect("the first one was not asked to show");
        // Closing: a start from then on runs, rather than asking a window about to go.
        stop_show_requests();
        assert!(single_instance(Some(&settings)), "a start while the first one closes did not run");
        assert!(rx.try_recv().is_err(), "the closing one was asked to show");
        // A portable copy has its own settings: it runs beside it.
        assert!(single_instance(Some(&portable)));
    }

    #[test]
    fn the_notice_dot_is_round_with_a_smoothed_edge() {
        let (back, red) = ([0x27, 0x2A, 0x33], [0xE3, 0x3B, 0x57]);
        let bgr = |[r, g, b]: [u8; 3]| u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b);
        // At 100 %, 150 % and 200 %.
        for size in [10, 15, 20] {
            let dot = round_dot(size, back, red);
            let at = |x: i32, y: i32| dot[(y * size + x) as usize];
            let red_part = |x, y| f32::from((at(x, y) >> 16) as u8 - back[0]) / f32::from(red[0] - back[0]);
            let last = size - 1;
            // Mirrored both ways and across the diagonal: no side sticks out.
            for y in 0..size {
                for x in 0..size {
                    for (mx, my) in [(last - x, y), (x, last - y), (y, x)] {
                        assert_eq!(at(x, y), at(mx, my), "{size}: ({x}, {y}) and ({mx}, {my})");
                    }
                }
            }
            // Solid in the middle, background in the corners, in between only along the edge.
            assert_eq!(at(size / 2, size / 2), bgr(red));
            assert_eq!(at(0, 0), bgr(back));
            let radius = size as f32 / 2.0;
            let mut smoothed = 0;
            for y in 0..size {
                for x in 0..size {
                    let part = red_part(x, y);
                    if part > 0.0 && part < 1.0 {
                        smoothed += 1;
                        let from_middle = ((x as f32 + 0.5 - radius).powi(2) + (y as f32 + 0.5 - radius).powi(2)).sqrt();
                        assert!((from_middle - radius).abs() < 1.0, "{size}: ({x}, {y}) is {part} red");
                    }
                }
            }
            assert!(smoothed >= size, "{size}: only {smoothed} pixels smoothed");
            // The middle of an edge is no more covered than a circle's: the old dot's 1-pixel spike was solid.
            let area: f32 = (0..size).flat_map(|y| (0..size).map(move |x| (x, y))).map(|(x, y)| red_part(x, y)).sum();
            let circle = std::f32::consts::PI * (size as f32 / 2.0).powi(2);
            assert!((area - circle).abs() < circle * 0.03, "{size}: {area} for {circle}");
        }
    }

    #[test]
    fn explorer_is_started_from_the_windows_folder_with_the_path_in_quotes() {
        let program = PathBuf::from(explorer().get_program());
        assert!(program.is_absolute() && program.ends_with("explorer.exe") && program.exists(), "{program:?}");
        // Unquoted, Explorer took the part before the comma for the folder.
        assert_eq!(quoted(Path::new(r"D:\Videos, games\a.mp4")), OsString::from(r#""D:\Videos, games\a.mp4""#));
        assert_eq!(quoted(Path::new(r"D:/Videos/games\a.mp4")), OsString::from(r#""D:\Videos\games\a.mp4""#));
    }

    #[test]
    fn sha256_matches_the_standard_test_vector() {
        let hex: String = sha256(b"abc").unwrap().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn the_installer_is_not_run_from_a_path_cmd_would_change() {
        let exe = Path::new(r"C:\Users\Ana\AppData\Local\Programs\obs-lite\obs-lite.exe");
        assert!(install_and_restart(Path::new(r"C:\Temp\100%TEMP%\obs-lite-update.msi"), exe).is_err());
        assert!(install_and_restart(Path::new(r#"C:\Temp\a"b.msi"#), exe).is_err());
        let system = system_dir().unwrap();
        assert!(system.join("msiexec.exe").exists() && system.join("cmd.exe").exists(), "{system:?}");
    }
}
