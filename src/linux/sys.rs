//! Small system calls the rest of the app needs, on Linux.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::thread;

use ashpd::desktop::open_uri::{OpenDirectoryRequest, OpenFileRequest};
use ashpd::documents::{DocumentID, Documents};

use crate::i18n::Language;

/// No native handle is needed on Linux yet.
pub fn window_handle(_cc: &eframe::CreationContext<'_>) -> Option<isize> {
    None
}

pub fn set_taskbar_button(_window: isize, _visible: bool) {}

pub fn exclude_from_capture(_window: isize, _exclude: bool) {}

/// CPU time used by this process so far, in 100 ns units.
pub fn process_cpu_time() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    let usage = unsafe { usage.assume_init() };
    let micros = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    Some((micros(usage.ru_utime) + micros(usage.ru_stime)) * 10)
}

/// The space free for Obs Lite on the disk of `dir`, a folder that exists, in bytes. None where
/// the system does not tell, as a portal's folder may not.
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(c_path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    // The field types differ between systems.
    #[allow(clippy::unnecessary_cast)]
    (info.f_blocks > 0).then(|| info.f_bavail as u64 * info.f_frsize as u64)
}

/// The local date and time: year, month, day, hour, minute, second.
pub fn local_time() -> [u32; 6] {
    use gstreamer::glib::DateTime;
    // GLib finds the time zone as other applications do (TZ, then /etc/localtime); UTC if it
    // cannot, rather than no name for the file.
    let Ok(t) = DateTime::now_local().or_else(|_| DateTime::now_utc()) else { return [1970, 1, 1, 0, 0, 0] };
    [t.year(), t.month(), t.day_of_month(), t.hour(), t.minute(), t.second()].map(|v| v as u32)
}

/// The language of the user's messages, as other applications choose it.
pub fn system_language() -> Language {
    let var = |name| std::env::var(name).ok();
    Language::from_locale(&messages_locale(var("LC_ALL"), var("LC_MESSAGES"), var("LANG"), var("LANGUAGE")))
}

/// The interface keeps its bundled font.
pub fn ui_fonts() -> Option<[(eframe::egui::epaint::text::Blob, u32); 2]> {
    None
}

/// A system font with the characters of Chinese or Japanese, as the file and the face in it.
pub fn cjk_font(language: Language) -> Option<(eframe::egui::epaint::text::Blob, u32)> {
    let lang = match language {
        Language::Japanese => "ja",
        Language::ChineseSimplified => "zh-cn",
        Language::ChineseTraditional => "zh-tw",
        _ => return None,
    };
    let out = std::process::Command::new("fc-match")
        .arg("--format=%{file}\n%{index}\n%{lang}")
        .arg(format!(":lang={lang}"))
        .output()
        .ok()?;
    let out = String::from_utf8(out.stdout).ok()?;
    let mut lines = out.lines();
    let (file, index, langs) = (lines.next()?, lines.next()?.parse().ok()?, lines.next()?);
    // fontconfig always answers with some font; only one that covers the language helps.
    if !langs.split('|').any(|l| l == lang) {
        return None;
    }
    Some((std::sync::Arc::new(std::fs::read(file).ok()?) as _, index))
}

/// As gettext does: the first of LC_ALL, LC_MESSAGES and LANG that is set, unless LANGUAGE (a
/// list of preferences, which desktops set) names an available language; it is ignored for
/// the plain C locale.
fn messages_locale(lc_all: Option<String>, lc_messages: Option<String>, lang: Option<String>, language: Option<String>) -> String {
    let locale = [lc_all, lc_messages, lang].into_iter().flatten().find(|s| !s.is_empty()).unwrap_or_default();
    let plain = locale.is_empty() || locale == "C" || locale.starts_with("C.") || locale == "POSIX";
    let preferences = language.as_deref().unwrap_or_default();
    let available = preferences.split(':').find(|s| Language::from_supported_locale(s).is_some());
    // An entirely unsupported list still falls back to English, rather than the base locale.
    let chosen = available.or_else(|| preferences.split(':').find(|s| !s.is_empty()));
    match chosen {
        Some(first) if !plain => first.to_owned(),
        _ => locale,
    }
}

/// Whether files written under `path` would be lost: inside the Flatpak sandbox, a folder that
/// was not shared with it lives in the sandbox's own memory, gone when obs-lite closes.
pub fn volatile(path: &Path) -> bool {
    Path::new("/.flatpak-info").exists() && on_tmpfs(path)
}

/// Whether `path`, or the nearest folder above it that exists, is in memory (tmpfs).
fn on_tmpfs(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(existing) = path.ancestors().find(|p| p.exists()) else { return false };
    let Ok(c_path) = std::ffi::CString::new(existing.as_os_str().as_bytes()) else { return false };
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(c_path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return false;
    }
    let info = unsafe { info.assume_init() };
    info.f_type == libc::TMPFS_MAGIC
}

/// Tells the desktop portals who we are. Outside a sandbox they cannot tell, and some (global
/// shortcuts, for one) need to know. Inside Flatpak this fails harmlessly.
pub fn register_app() {
    if let Ok(id) = ashpd::AppID::try_from(super::APP_ID) {
        // A desktop portal slow to start, or that hangs, must not keep the window from opening.
        super::within(super::PORTAL_WAIT, || pollster::block_on(ashpd::register_host_app(id)));
    }
}

/// On Windows, a notice kept out of captures. Nothing here: the desktop records whatever is on
/// the screen, so a notification would end up in the recording.
pub fn flash(_text: &str, _on: bool) {}

pub fn set_start_with_windows(_enable: bool) -> Result<(), String> {
    Ok(())
}

pub fn set_process_priority(_priority: crate::config::ProcessPriority) -> Result<(), String> {
    Ok(())
}

pub fn replay_toast(_req: &crate::config::ToastRequest) {}

pub fn list_installed_fonts() -> Vec<String> {
    vec!["Sans".into(), "Serif".into(), "Monospace".into()]
}

pub fn preview_toast_sound(_kind: crate::config::ToastSoundKind, _file: Option<&Path>, _volume: f32, _is_error: bool) {}

pub fn open_file(path: &Path) {
    open_folder(path);
}

pub fn sync_favorite_locks(_favorites: &[PathBuf]) {}

pub fn unlock_favorite_path(_path: &Path) {}

/// Shows `text` in a desktop notification through the Notification portal (which also works in
/// the sandbox), on its own thread; one that cannot be shown is left out.
pub fn notify(text: &str) {
    if cfg!(test) {
        return;
    }
    let text = text.to_owned();
    thread::spawn(move || {
        let _ = pollster::block_on(async move {
            let proxy = ashpd::desktop::notification::NotificationProxy::new().await?;
            let notification = ashpd::desktop::notification::Notification::new("Obs Lite").body(text.as_str());
            proxy.add_notification("obs-lite-status", notification).await
        });
    });
}

/// Opens `dir` in the file manager, through the OpenURI portal (which also works in the sandbox).
pub fn open_folder(dir: &Path) {
    open_with_portal(dir.to_owned(), false);
}

/// Opens the folder that holds `file` in the file manager, with the file selected.
pub fn show_in_folder(file: &Path) {
    open_with_portal(file.to_owned(), true);
}

fn open_with_portal(path: PathBuf, select: bool) {
    // The desktop may take a moment or ask which application to use; not on the UI thread.
    thread::spawn(move || {
        let Ok(file) = File::open(&path) else { return };
        let _ = pollster::block_on(async {
            if select {
                OpenDirectoryRequest::default().send(&file).await
            } else {
                OpenFileRequest::default().send_file(&file).await
            }
        });
    });
}

/// The path as the user knows it. A folder chosen in the folder picker reaches the sandbox as
/// /run/user/UID/doc/ID/NAME, which means nothing to them; the document portal knows where it
/// really is. Answers are kept, as this is called while drawing.
pub fn display_path(path: &Path) -> PathBuf {
    static HOSTS: LazyLock<Mutex<HashMap<String, Option<PathBuf>>>> = LazyLock::new(Mutex::default);
    let Some((id, rest)) = document_parts(path) else { return path.to_owned() };
    let known = HOSTS.lock().unwrap().get(&id).cloned();
    let host = known.unwrap_or_else(|| {
        // Asked without holding the answers, and for a moment at most: the window waits for it.
        let host = super::within(std::time::Duration::from_secs(2), {
            let id = id.clone();
            move || host_path(&id)
        })
        .flatten();
        HOSTS.lock().unwrap().insert(id, host.clone());
        host
    });
    host.map_or_else(|| path.to_owned(), |host| inside(host, &rest))
}

fn host_path(id: &str) -> Option<PathBuf> {
    pollster::block_on(async {
        let id = DocumentID::from(id);
        let mut paths = Documents::new().await.ok()?.host_paths(std::slice::from_ref(&id)).await.ok()?;
        paths.remove(&id).map(|p| p.as_ref().to_owned())
    })
}

/// `rest` under `host`; nothing under it is `host` itself, without the trailing slash `join`
/// would add.
fn inside(host: PathBuf, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { host } else { host.join(rest) }
}

/// For a path in the document portal (/run/user/UID/doc/ID/NAME/...), the document id and what
/// follows the exported file or folder (NAME).
fn document_parts(path: &Path) -> Option<(String, PathBuf)> {
    let mut parts = path.strip_prefix("/run/user").ok()?.components();
    parts.next()?; // the user id
    if parts.next()?.as_os_str() != "doc" {
        return None;
    }
    let id = parts.next()?.as_os_str().to_str()?.to_owned();
    parts.next()?;
    Some((id, parts.as_path().to_owned()))
}

/// Opens a web page in the default browser, through the desktop's portal (from the sandbox too).
pub fn open_url(url: &str) {
    let Ok(uri) = ashpd::Uri::parse(url) else { return };
    // The desktop may take a moment or ask which application to use; not on the UI thread.
    thread::spawn(move || {
        let _ = pollster::block_on(OpenFileRequest::default().send_uri(&uri));
    });
}

/// The distribution, desktop and session, for a bug report, such as "Linux Mint 22.3,
/// X-Cinnamon, x11".
pub fn system_name() -> String {
    // In the Flatpak, /etc/os-release is the runtime's; the host's is in /run/host.
    let release = std::fs::read_to_string("/run/host/os-release").or_else(|_| std::fs::read_to_string("/etc/os-release"));
    let mut parts = vec![release.ok().and_then(|r| pretty_name(&r)).unwrap_or_else(|| "Linux".to_owned())];
    for var in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE"] {
        parts.extend(std::env::var(var).ok().filter(|v| !v.is_empty()));
    }
    parts.join(", ")
}

/// The `PRETTY_NAME` of an os-release file.
fn pretty_name(os_release: &str) -> Option<String> {
    let value = os_release.lines().find_map(|line| line.strip_prefix("PRETTY_NAME="))?;
    Some(value.trim().trim_matches(['"', '\'']).to_owned()).filter(|name| !name.is_empty())
}

/// Linux programs keep their terminal; nothing to do.
pub fn attach_console() {}

pub fn http_get(_url: &str) -> Result<String, String> {
    Err(super::not_yet())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_distributions_name_is_read_from_os_release() {
        let mint = "NAME=\"Linux Mint\"\nVERSION=\"22.3 (Zena)\"\nPRETTY_NAME=\"Linux Mint 22.3\"\nID=linuxmint\n";
        assert_eq!(pretty_name(mint).as_deref(), Some("Linux Mint 22.3"));
        assert_eq!(pretty_name("PRETTY_NAME='Arch Linux'\n").as_deref(), Some("Arch Linux"));
        assert_eq!(pretty_name("PRETTY_NAME=Debian\n").as_deref(), Some("Debian"));
        assert_eq!(pretty_name("NAME=Fedora\nPRETTY_NAME=\"\"\n"), None);
        assert_eq!(pretty_name(""), None);
    }

    #[test]
    fn the_language_list_comes_before_the_locale() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(messages_locale(None, None, s("en_US.UTF-8"), s("es_ES:es")), "es_ES");
        assert_eq!(messages_locale(None, None, s("es_ES.UTF-8"), None), "es_ES.UTF-8");
        assert_eq!(messages_locale(s("de_DE.UTF-8"), None, s("es_ES.UTF-8"), s("")), "de_DE.UTF-8");
        // The plain C locale means English messages whatever LANGUAGE says.
        assert_eq!(messages_locale(None, None, s("C.UTF-8"), s("es")), "C.UTF-8");
        assert_eq!(messages_locale(None, None, None, s("es")), "");
    }

    #[test]
    fn the_first_available_language_in_the_preference_list_is_used() {
        for (preferences, expected) in [
            ("sv:de", Language::German),
            ("nl::fr_CA:de", Language::French),
            ("sv:en_US.UTF-8:de", Language::English),
            ("sv:C:de", Language::English),
            ("sv:nl", Language::English),
            ("::", Language::Italian),
            ("zh_HK:de", Language::ChineseTraditional),
        ] {
            let locale = messages_locale(None, None, Some("it_IT.UTF-8".into()), Some(preferences.into()));
            assert_eq!(Language::from_locale(&locale), expected, "LANGUAGE={preferences}");
        }
    }

    #[test]
    fn a_folder_in_memory_is_told_apart() {
        assert!(on_tmpfs(Path::new("/dev/shm/obs-lite/not/made/yet")), "/dev/shm is tmpfs");
        assert!(!on_tmpfs(Path::new(env!("CARGO_MANIFEST_DIR"))));
    }

    #[test]
    fn document_portal_paths_are_recognised() {
        let parts = document_parts(Path::new("/run/user/1000/doc/c674746b/Descargas/clip.mp4"));
        assert_eq!(parts, Some(("c674746b".to_owned(), PathBuf::from("clip.mp4"))));
        let parts = document_parts(Path::new("/run/user/1000/doc/c674746b/Descargas"));
        assert_eq!(parts, Some(("c674746b".to_owned(), PathBuf::new())));
        assert_eq!(document_parts(Path::new("/home/dark/Vídeos/clip.mp4")), None);
        assert_eq!(document_parts(Path::new("/run/user/1000/bus")), None);
        assert_eq!(display_path(Path::new("/home/dark/Vídeos")), PathBuf::from("/home/dark/Vídeos"));
    }

    #[test]
    fn a_granted_folder_shows_without_a_trailing_slash() {
        // PathBuf comparison ignores a trailing slash; the text shown does not.
        let shown = |rest: &str| inside(PathBuf::from("/home/dark/Descargas"), Path::new(rest)).display().to_string();
        assert_eq!(shown(""), "/home/dark/Descargas");
        assert_eq!(shown("clip.mp4"), "/home/dark/Descargas/clip.mp4");
    }
}

