//! Pure Win32 layered popup renderer, custom font loader, 60 FPS animator & audio synthesizer.

use std::collections::HashMap;
use std::f32::consts::TAU;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Instant;

use image::imageops::FilterType;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, AddFontResourceExW, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateRoundRectRgn,
    CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumFontFamiliesExW, FR_PRIVATE,
    FW_BOLD, FW_NORMAL, FW_SEMIBOLD, FillRect, GdiFlush, GetDC, GetMonitorInfoW, GetTextExtentExPointW,
    GetTextExtentPoint32W, HBITMAP, HDC, HFONT, HGDIOBJ, LOGFONTW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, OUT_DEFAULT_PRECIS, ReleaseDC, RemoveFontResourceExW, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, TEXTMETRICW, TRANSPARENT, TextOutW,
};
use windows::Win32::Media::MediaFoundation::{
    IMFSourceReader, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM,
    MFAudioFormat_PCM, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, HWND_TOPMOST,
    KillTimer, MSG, PostMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR, s, w};

use crate::config::{
    BackgroundMode, ThemePreset, ToastAccentBar, ToastAnimation, ToastBgKind, ToastConfig, ToastFontWeight,
    ToastLayout, ToastLogoShape, ToastLogoSide, ToastLogoSource, ToastMonitor, ToastPosition, ToastRequest,
    ToastSoundKind,
};
use crate::theme;

const WM_APP_REPLAY_TOAST: u32 = 0x8000 + 42;
const WM_APP_PREVIEW_SOUND: u32 = 0x8000 + 43;
const TOAST_TIMER_ID: usize = 1;
const FRAME_MS: u32 = 16;
const PROGRESS_MS: u32 = 33;

const SND_ASYNC: u32 = 0x0001;
const SND_NODEFAULT: u32 = 0x0002;
const SND_MEMORY: u32 = 0x0004;
const SND_ALIAS: u32 = 0x0001_0000;

struct SoundPreviewReq {
    kind: ToastSoundKind,
    file: Option<PathBuf>,
    volume: f32,
    is_error: bool,
}

#[derive(Default)]
struct PendingChannels {
    toast: Mutex<Option<ToastRequest>>,
    sound: Mutex<Option<SoundPreviewReq>>,
}

struct ToastHandle {
    hwnd: isize,
    pending: Arc<PendingChannels>,
}

static TOAST_HANDLE: OnceLock<Option<ToastHandle>> = OnceLock::new();
static BOOT_PENDING: Mutex<Option<Arc<PendingChannels>>> = Mutex::new(None);
static INSTALLED_FONTS: OnceLock<Vec<String>> = OnceLock::new();

pub fn show(req: &ToastRequest) {
    if cfg!(test) {
        return;
    }
    let Some(handle) = TOAST_HANDLE.get_or_init(spawn_toast_thread).as_ref() else { return };
    *handle.pending.toast.lock().unwrap_or_else(|e| e.into_inner()) = Some(req.clone());
    let _ = unsafe { PostMessageW(Some(HWND(handle.hwnd as *mut _)), WM_APP_REPLAY_TOAST, WPARAM(0), LPARAM(0)) };
}

pub fn preview_sound(kind: ToastSoundKind, file: Option<&Path>, volume: f32, is_error: bool) {
    if cfg!(test) {
        return;
    }
    let Some(handle) = TOAST_HANDLE.get_or_init(spawn_toast_thread).as_ref() else { return };
    *handle.pending.sound.lock().unwrap_or_else(|e| e.into_inner()) = Some(SoundPreviewReq {
        kind,
        file: file.map(Path::to_path_buf),
        volume,
        is_error,
    });
    let _ = unsafe { PostMessageW(Some(HWND(handle.hwnd as *mut _)), WM_APP_PREVIEW_SOUND, WPARAM(0), LPARAM(0)) };
}

pub fn list_installed_fonts() -> Vec<String> {
    INSTALLED_FONTS
        .get_or_init(|| {
            let mut list: Vec<String> = Vec::new();
            unsafe extern "system" fn enum_proc(
                lf: *const LOGFONTW,
                _tm: *const TEXTMETRICW,
                _font_type: u32,
                lparam: LPARAM,
            ) -> i32 {
                if !lf.is_null() && lparam.0 != 0 {
                    let face = unsafe { &(*lf).lfFaceName };
                    let len = face.iter().position(|&c| c == 0).unwrap_or(face.len());
                    if let Ok(name) = String::from_utf16(&face[..len]) {
                        let trimmed = name.trim();
                        if !trimmed.is_empty() && !trimmed.starts_with('@') {
                            let vec = unsafe { &mut *(lparam.0 as *mut Vec<String>) };
                            vec.push(trimmed.to_owned());
                        }
                    }
                }
                1
            }

            unsafe {
                let dc = GetDC(None);
                let lf = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
                let _ = EnumFontFamiliesExW(dc, &lf, Some(enum_proc), LPARAM(&mut list as *mut Vec<String> as isize), 0);
                ReleaseDC(None, dc);
            }
            list.sort_by_cached_key(|s| s.to_ascii_lowercase());
            list.dedup();
            if list.is_empty() {
                list.extend(["Segoe UI".into(), "Arial".into(), "Consolas".into()]);
            }
            list
        })
        .clone()
}

fn spawn_toast_thread() -> Option<ToastHandle> {
    let pending = Arc::new(PendingChannels::default());
    *BOOT_PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&pending));
    let (tx, rx) = mpsc::channel::<Option<isize>>();
    std::thread::Builder::new()
        .name("replay-toast".into())
        .stack_size(1024 * 1024)
        .spawn(move || toast_thread_main(tx))
        .ok()?;
    let hwnd = rx.recv().ok()??;
    Some(ToastHandle { hwnd, pending })
}

// ------------------------------------------------------------------ OpenType / TrueType `name` parser

/// Extracts the Typographic (ID 16) or Font Family (ID 1) name from a TTF/OTF file without extra crates.
pub(crate) fn extract_ttf_family_name(data: &[u8]) -> Option<String> {
    let u16_be = |off: usize| -> Option<u16> {
        let b = data.get(off..off + 2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    };
    let u32_be = |off: usize| -> Option<u32> {
        let b = data.get(off..off + 4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };

    if data.len() < 12 {
        return None;
    }
    let num_tables = usize::from(u16_be(4)?);
    let mut name_off = None;
    let mut name_len = 0usize;
    for i in 0..num_tables.min(64) {
        let rec = 12 + i * 16;
        if data.get(rec..rec + 4)? == b"name" {
            let off = usize::try_from(u32_be(rec + 8)?).ok()?;
            let len = usize::try_from(u32_be(rec + 12)?).ok()?;
            if off.checked_add(len)? <= data.len() {
                name_off = Some(off);
                name_len = len;
            }
            break;
        }
    }
    let base = name_off?;
    if name_len < 6 {
        return None;
    }
    let count = usize::from(u16_be(base + 2)?);
    let str_storage = base + usize::from(u16_be(base + 4)?);
    if str_storage > base + name_len {
        return None;
    }

    let mut fallback: Option<String> = None;
    for i in 0..count.min(256) {
        let rec = base + 6 + i * 12;
        if rec + 12 > base + name_len {
            break;
        }
        let platform = u16_be(rec)?;
        let name_id = u16_be(rec + 6)?;
        if name_id != 16 && name_id != 1 {
            continue;
        }
        let len = usize::from(u16_be(rec + 8)?);
        let off = str_storage.checked_add(usize::from(u16_be(rec + 10)?))?;
        let raw = data.get(off..off.checked_add(len)?)?;
        let parsed = match platform {
            0 | 3 if raw.len() >= 2 && raw.len() % 2 == 0 => {
                let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c)).collect();
                String::from_utf16(&units).ok()
            }
            1 => Some(raw.iter().map(|&b| b as char).collect()),
            _ => None,
        };
        if let Some(s) = parsed {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if name_id == 16 {
                    return Some(trimmed.to_owned());
                }
                if fallback.is_none() || platform == 3 {
                    fallback = Some(trimmed.to_owned());
                }
            }
        }
    }
    fallback
}

// ------------------------------------------------------------------ Audio Synthesizer & Decoder

type PlaySoundWFn = unsafe extern "system" fn(PCWSTR, windows::Win32::Foundation::HMODULE, u32) -> i32;

fn play_sound_fn() -> Option<PlaySoundWFn> {
    static FN: OnceLock<Option<PlaySoundWFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let module = LoadLibraryExW(w!("winmm.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let proc = GetProcAddress(module, s!("PlaySoundW"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, PlaySoundWFn>(proc))
    })
}

fn play_sound_stop() {
    if let Some(f) = play_sound_fn() {
        unsafe {
            let _ = f(PCWSTR::null(), windows::Win32::Foundation::HMODULE::default(), 0);
        }
    }
}

pub(crate) fn build_wav_pcm16(samples: &[f32], sample_rate: u32, channels: u16) -> Vec<u8> {
    let ch = u32::from(channels.max(1));
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * ch * 2;
    let block_align = channels.max(1) * 2;

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.max(1).to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

pub(crate) fn synthesize_toast_sound(kind: ToastSoundKind, is_error: bool, volume: f32) -> Option<Vec<u8>> {
    const RATE: u32 = 44_100;
    let vol = volume.clamp(0.0, 1.0);
    if vol <= 0.001 {
        return None;
    }
    let dur_ms = match kind {
        ToastSoundKind::GlassDing => 320,
        ToastSoundKind::SoftPop => 130,
        ToastSoundKind::Chime => 380,
        ToastSoundKind::SciFiPing => 250,
        ToastSoundKind::CrispClick => 55,
        ToastSoundKind::Off | ToastSoundKind::WindowsSystem | ToastSoundKind::CustomFile => return None,
    };
    let n = (RATE as usize * dur_ms) / 1000;
    let mut samples = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let attack = (t / 0.006).min(1.0);
        let fade_out = ((n - i) as f32 / (RATE as f32 * 0.015)).min(1.0);
        let raw = match kind {
            ToastSoundKind::GlassDing => {
                let (f1, f2) = if is_error { (392.0, 311.1) } else { (1046.5, 1568.0) };
                let env = (-t * 10.5).exp();
                ((TAU * f1 * t).sin() * 0.65 + (TAU * f2 * t).sin() * 0.25 + (TAU * (f1 * 2.0) * t).sin() * 0.12) * env
            }
            ToastSoundKind::SoftPop => {
                let f = if is_error { 260.0 - 110.0 * (t / 0.13) } else { 480.0 - 220.0 * (t / 0.13) };
                let env = (-t * 24.0).exp();
                (TAU * f * t).sin() * env * 0.9
            }
            ToastSoundKind::Chime => {
                let (f1, f2) = if is_error { (440.0, 349.2) } else { (587.33, 880.0) };
                let note1 = (TAU * f1 * t).sin() * (-t * 11.0).exp() * 0.55;
                let t2 = (t - 0.10).max(0.0);
                let note2 = if t >= 0.10 {
                    (TAU * f2 * t2).sin() * (-t2 * 9.0).exp() * 0.65
                } else {
                    0.0
                };
                note1 + note2
            }
            ToastSoundKind::SciFiPing => {
                let (f0, f1) = if is_error { (520.0, 290.0) } else { (840.0, 1320.0) };
                let freq = f0 + (f1 - f0) * (t / 0.25).min(1.0);
                let env = (-t * 13.0).exp();
                ((TAU * freq * t).sin() * 0.7 + (TAU * freq * 1.5 * t).sin() * 0.25) * env
            }
            ToastSoundKind::CrispClick => {
                let f = if is_error { 320.0 } else { 1450.0 };
                (TAU * f * t).sin() * (-t * 75.0).exp() * 0.85
            }
            _ => 0.0,
        };
        samples.push(raw * attack * fade_out * vol * 0.55);
    }
    Some(build_wav_pcm16(&samples, RATE, 1))
}

fn decode_audio_file_wav(path: &Path, volume: f32) -> Option<Vec<u8>> {
    const TARGET_RATE: u32 = 44_100;
    const TARGET_CH: u16 = 2;
    const MAX_FRAMES: usize = TARGET_RATE as usize * 5 * TARGET_CH as usize;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let _mf = super::mf::Media::start().ok()?;
    let reader: IMFSourceReader = unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None) }.ok()?;
    let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let pcm = unsafe {
        let mt = MFCreateMediaType().ok()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok()?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).ok()?;
        mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, TARGET_RATE).ok()?;
        mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(TARGET_CH)).ok()?;
        mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok()?;
        reader.SetCurrentMediaType(stream, None, &mt).ok()?;
        reader.GetCurrentMediaType(stream).ok()?
    };
    let rate = unsafe { pcm.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }.unwrap_or(TARGET_RATE).max(8000);
    let ch = unsafe { pcm.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }.unwrap_or(u32::from(TARGET_CH)).clamp(1, 2) as u16;

    let vol = volume.clamp(0.0, 1.0);
    let mut out_samples = Vec::new();
    let cap = (rate as usize * 5 * usize::from(ch)).min(MAX_FRAMES);
    unsafe {
        while out_samples.len() < cap {
            let (mut flags, mut sample) = (0u32, None);
            if reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample)).is_err() {
                break;
            }
            if let Some(sample) = sample
                && let Ok(buf) = sample.ConvertToContiguousBuffer()
            {
                let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
                if buf.Lock(&mut ptr, None, Some(&mut len)).is_ok() {
                    if !ptr.is_null() {
                        let bytes = std::slice::from_raw_parts(ptr, len as usize);
                        for &chunk in bytes.as_chunks::<2>().0 {
                            if out_samples.len() >= cap {
                                break;
                            }
                            let s = f32::from(i16::from_le_bytes(chunk)) / 32768.0;
                            out_samples.push(s * vol);
                        }
                    }
                    let _ = buf.Unlock();
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
    }
    if out_samples.is_empty() {
        return None;
    }
    Some(build_wav_pcm16(&out_samples, rate, ch))
}

// ------------------------------------------------------------------ Cached Bitmaps, Window State & Animation

struct CachedBg {
    key: (PathBuf, BackgroundMode, u16, u16, i32, i32),
    pixels: Arc<[[u8; 4]]>,
}

struct CachedLogo {
    key: (PathBuf, i32),
    pixels: Vec<[u8; 4]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Hidden,
    Entering,
    Visible,
    Exiting,
}

struct ActiveCard {
    base_pixels: Vec<u32>,
    work_pixels: Vec<u32>,
    width: i32,
    height: i32,
    start_x: i32,
    start_y: i32,
    target_x: i32,
    target_y: i32,
    exit_x: i32,
    exit_y: i32,
    animation: ToastAnimation,
    enter_ms: u32,
    duration_ms: u32,
    exit_ms: u32,
    show_progress_bar: bool,
    progress_color: [u8; 3],
    phase: Phase,
    phase_start: Instant,
}

struct ToastWindow {
    hwnd: HWND,
    dpi: i32,
    blur_applied: Option<bool>,
    excluded_applied: Option<bool>,
    loaded_font_path: Option<PathBuf>,
    loaded_font_family: Option<String>,
    bg_cache: Option<CachedBg>,
    logo_cache: Option<CachedLogo>,
    sound_cache: HashMap<(PathBuf, u16), Vec<u8>>,
    // Keeps `SND_MEMORY` WAV bytes alive until `play_sound_stop()` completes before drop/replace.
    active_wav: Vec<u8>,
    dib_dc: Option<HDC>,
    dib_bmp: Option<HBITMAP>,
    dib_old: Option<HGDIOBJ>,
    dib_bits: *mut u32,
    dib_size: (i32, i32),
    active: Option<ActiveCard>,
}

impl ToastWindow {
    fn free_dib(&mut self) {
        unsafe {
            if let (Some(dc), Some(old)) = (self.dib_dc.take(), self.dib_old.take()) {
                let _ = SelectObject(dc, old);
                let _ = DeleteDC(dc);
            }
            if let Some(bmp) = self.dib_bmp.take() {
                let _ = DeleteObject(bmp.into());
            }
        }
        self.dib_bits = std::ptr::null_mut();
        self.dib_size = (0, 0);
    }

    fn ensure_dib(&mut self, width: i32, height: i32) -> bool {
        if self.dib_size == (width, height) && !self.dib_bits.is_null() {
            return true;
        }
        self.free_dib();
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
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return false;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return false;
            }
            let old = SelectObject(dc, bmp.into());
            self.dib_dc = Some(dc);
            self.dib_bmp = Some(bmp);
            self.dib_old = Some(old);
            self.dib_bits = bits.cast::<u32>();
            self.dib_size = (width, height);
            true
        }
    }

    fn unload_custom_font(&mut self) {
        if let Some(old_path) = self.loaded_font_path.take() {
            unsafe {
                let _ = RemoveFontResourceExW(&HSTRING::from(old_path.as_os_str()), FR_PRIVATE.0, None);
            }
        }
        self.loaded_font_family = None;
    }

    fn play_sound(&mut self, kind: ToastSoundKind, file: Option<&Path>, volume: f32, is_error: bool) {
        play_sound_stop();
        self.active_wav.clear();
        let Some(play_fn) = play_sound_fn() else { return };

        match kind {
            ToastSoundKind::Off => {}
            ToastSoundKind::WindowsSystem => {
                let alias: Vec<u16> = if is_error { "SystemHand\0" } else { "SystemAsterisk\0" }
                    .encode_utf16()
                    .collect();
                unsafe {
                    let _ = play_fn(
                        PCWSTR(alias.as_ptr()),
                        windows::Win32::Foundation::HMODULE::default(),
                        SND_ALIAS | SND_ASYNC | SND_NODEFAULT,
                    );
                }
            }
            ToastSoundKind::CustomFile => {
                let Some(path) = file else { return };
                let vol_pct = (volume.clamp(0.0, 1.0) * 100.0).round() as u16;
                let key = (path.to_path_buf(), vol_pct);
                let wav = if let Some(cached) = self.sound_cache.get(&key) {
                    cached.clone()
                } else {
                    let Some(decoded) = decode_audio_file_wav(path, volume) else { return };
                    if self.sound_cache.len() >= 8 {
                        self.sound_cache.clear();
                    }
                    self.sound_cache.insert(key, decoded.clone());
                    decoded
                };
                self.active_wav = wav;
                unsafe {
                    let _ = play_fn(
                        PCWSTR(self.active_wav.as_ptr().cast()),
                        windows::Win32::Foundation::HMODULE::default(),
                        SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
                    );
                }
            }
            _ => {
                let Some(wav) = synthesize_toast_sound(kind, is_error, volume) else { return };
                self.active_wav = wav;
                unsafe {
                    let _ = play_fn(
                        PCWSTR(self.active_wav.as_ptr().cast()),
                        windows::Win32::Foundation::HMODULE::default(),
                        SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
                    );
                }
            }
        }
    }
}

impl Drop for ToastWindow {
    fn drop(&mut self) {
        play_sound_stop();
        self.active_wav.clear();
        self.unload_custom_font();
        self.free_dib();
    }
}

fn make_font(height_px: i32, weight: i32, italic: bool, family: &str) -> HFONT {
    let mut wide: Vec<u16> = family.encode_utf16().take(31).collect();
    wide.push(0);
    unsafe {
        CreateFontW(
            -height_px.max(8),
            0,
            0,
            0,
            weight,
            u32::from(italic),
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            PCWSTR(wide.as_ptr()),
        )
    }
}

fn gdi_weight(w: ToastFontWeight) -> i32 {
    match w {
        ToastFontWeight::Regular => FW_NORMAL.0 as i32,
        ToastFontWeight::SemiBold => FW_SEMIBOLD.0 as i32,
        ToastFontWeight::Bold => FW_BOLD.0 as i32,
    }
}

fn set_window_blur(hwnd: HWND, enable: bool) {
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
    type SetWcaFn = unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;
    let Ok(user32) = (unsafe { GetModuleHandleW(w!("user32.dll")) }) else { return };
    let Some(proc) = (unsafe { GetProcAddress(user32, s!("SetWindowCompositionAttribute")) }) else {
        return;
    };
    let set_wca: SetWcaFn = unsafe { std::mem::transmute(proc) };
    let mut policy = AccentPolicy {
        accent_state: if enable { 3 } else { 0 },
        accent_flags: 2,
        gradient_color: 0,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: 19,
        pv_data: (&mut policy as *mut AccentPolicy).cast(),
        cb_data: size_of::<AccentPolicy>(),
    };
    unsafe {
        let _ = set_wca(hwnd, &mut data);
    }
}

// ------------------------------------------------------------------ Pixel Helpers & SDF Drawing

#[inline]
fn premul_pixel(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let alpha = u32::from(a);
    let pr = (u32::from(r) * alpha + 127) / 255;
    let pg = (u32::from(g) * alpha + 127) / 255;
    let pb = (u32::from(b) * alpha + 127) / 255;
    (alpha << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline]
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

#[inline]
fn rounded_rect_sdf(px: f32, py: f32, w: f32, h: f32, radius: f32) -> f32 {
    let hw = w * 0.5;
    let hh = h * 0.5;
    let r = radius.min(hw).min(hh).max(0.0);
    let qx = (px - hw).abs() - (hw - r);
    let qy = (py - hh).abs() - (hh - r);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let ins = qx.max(qy).min(0.0);
    out + ins - r
}

fn load_cached_bg(state: &mut ToastWindow, cfg: &ToastConfig, width: i32, height: i32) -> Option<Arc<[[u8; 4]]>> {
    if cfg.bg_kind != ToastBgKind::CustomImage {
        return None;
    }
    let path = cfg.bg_image.as_ref()?;
    let dim_k = (cfg.bg_image_dim * 100.0).round() as u16;
    let blur_k = (cfg.bg_image_blur * 10.0).round() as u16;
    let key = (path.clone(), cfg.bg_image_mode, dim_k, blur_k, width, height);
    if let Some(c) = &state.bg_cache
        && c.key == key
    {
        return Some(Arc::clone(&c.pixels));
    }
    let img = image::open(path).ok()?;
    let w = width.max(1) as u32;
    let h = height.max(1) as u32;
    let mut fitted = match cfg.bg_image_mode {
        BackgroundMode::Fill => img.resize_to_fill(w, h, FilterType::Triangle),
        BackgroundMode::Fit => {
            let scaled = img.resize(w, h, FilterType::Triangle);
            let mut canvas = image::RgbaImage::from_pixel(w, h, image::Rgba([cfg.bg_color[0], cfg.bg_color[1], cfg.bg_color[2], 255]));
            let ox = ((w as i64 - i64::from(scaled.width())) / 2).max(0);
            let oy = ((h as i64 - i64::from(scaled.height())) / 2).max(0);
            image::imageops::overlay(&mut canvas, &scaled, ox, oy);
            image::DynamicImage::ImageRgba8(canvas)
        }
        BackgroundMode::Stretch => img.resize_exact(w, h, FilterType::Triangle),
    };
    if cfg.bg_image_blur > 0.25 {
        fitted = fitted.blur(cfg.bg_image_blur.min(16.0));
    }
    let rgba = fitted.to_rgba8();
    let dim = 1.0 - cfg.bg_image_dim.clamp(0.0, 0.95);
    let pixels: Arc<[[u8; 4]]> = rgba
        .pixels()
        .map(|p| {
            [
                (f32::from(p[0]) * dim).round() as u8,
                (f32::from(p[1]) * dim).round() as u8,
                (f32::from(p[2]) * dim).round() as u8,
                p[3],
            ]
        })
        .collect::<Vec<_>>()
        .into();
    state.bg_cache = Some(CachedBg { key, pixels: Arc::clone(&pixels) });
    Some(pixels)
}

fn load_cached_logo(state: &mut ToastWindow, cfg: &ToastConfig, logo_px: i32) -> Option<Vec<[u8; 4]>> {
    if cfg.logo_source != ToastLogoSource::CustomImage {
        return None;
    }
    let path = cfg.logo_image.as_ref()?;
    let key = (path.clone(), logo_px);
    if let Some(c) = &state.logo_cache
        && c.key == key
    {
        return Some(c.pixels.clone());
    }
    let img = image::open(path).ok()?;
    let s = logo_px.max(4) as u32;
    let resized = img.resize_to_fill(s, s, FilterType::Triangle).to_rgba8();
    let pixels: Vec<[u8; 4]> = resized.pixels().map(|p| [p[0], p[1], p[2], p[3]]).collect();
    state.logo_cache = Some(CachedLogo { key, pixels: pixels.clone() });
    Some(pixels)
}

fn render_card_backdrop(
    width: i32,
    height: i32,
    radius: f32,
    cfg: &ToastConfig,
    app_theme: ThemePreset,
    is_error: bool,
    bg_image_pixels: Option<&[[u8; 4]]>,
) -> Vec<u32> {
    let mut pixels = vec![0u32; (width * height) as usize];
    let wf = width as f32;
    let hf = height as f32;
    let bw = f32::from(cfg.border_width);

    let (c1, c2) = match cfg.bg_kind {
        ToastBgKind::Solid | ToastBgKind::CustomImage => (cfg.bg_color, cfg.bg_color),
        ToastBgKind::Gradient => (cfg.bg_color, cfg.bg_color_2),
        ToastBgKind::MatchAppTheme => {
            let pal = theme::palette(app_theme);
            let a = [pal.ambient_top.r(), pal.ambient_top.g(), pal.ambient_top.b()];
            let b = [pal.card_solid.r(), pal.card_solid.g(), pal.card_solid.b()];
            (a, b)
        }
    };
    let ang = f32::from(cfg.gradient_angle).to_radians();
    let (dx, dy) = (ang.cos(), ang.sin());
    let bg_alpha = (cfg.bg_opacity.clamp(0.15, 1.0) * 255.0).round() as u8;
    let (bd_col, bd_alpha) = if is_error {
        (cfg.error_border_color, 238u8)
    } else {
        (cfg.border_color, (cfg.border_opacity.clamp(0.0, 1.0) * 255.0).round() as u8)
    };
    let accent_col = if is_error { cfg.error_accent_color } else { cfg.accent_color };

    for y in 0..height {
        let ny = (y as f32 + 0.5) / hf - 0.5;
        for x in 0..width {
            let nx = (x as f32 + 0.5) / wf - 0.5;
            let sdf = rounded_rect_sdf(x as f32 + 0.5, y as f32 + 0.5, wf, hf, radius);
            let cov = (0.5 - sdf).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let (r, g, b) = if let Some(img) = bg_image_pixels {
                let p = img[(y * width + x) as usize];
                (p[0], p[1], p[2])
            } else {
                let t = ((nx * dx + ny * dy) + 0.5).clamp(0.0, 1.0);
                (
                    (f32::from(c1[0]) + (f32::from(c2[0]) - f32::from(c1[0])) * t).round() as u8,
                    (f32::from(c1[1]) + (f32::from(c2[1]) - f32::from(c1[1])) * t).round() as u8,
                    (f32::from(c1[2]) + (f32::from(c2[2]) - f32::from(c1[2])) * t).round() as u8,
                )
            };
            let a = (f32::from(bg_alpha) * cov).round() as u8;
            let mut px = premul_pixel(r, g, b, a);

            // Optional Accent Left / Top Strip inside card
            match cfg.accent_bar {
                ToastAccentBar::Left if x < 4 => {
                    px = composite_over(px, accent_col[0], accent_col[1], accent_col[2], (240.0 * cov).round() as u8);
                }
                ToastAccentBar::Top if y < 3 => {
                    px = composite_over(px, accent_col[0], accent_col[1], accent_col[2], (240.0 * cov).round() as u8);
                }
                _ => {}
            }

            // Border band
            if bw > 0.0 && bd_alpha > 0 {
                let in_sdf = sdf + bw;
                let border_cov = if in_sdf > -0.5 { ((in_sdf + 0.5).clamp(0.0, 1.0)) * cov } else { 0.0 };
                if border_cov > 0.0 {
                    px = composite_over(px, bd_col[0], bd_col[1], bd_col[2], (f32::from(bd_alpha) * border_cov).round() as u8);
                }
            }
            pixels[(y * width + x) as usize] = px;
        }
    }

    if cfg.specular_top && width > 20 {
        let inset = (radius.ceil() as i32).max(6).min(width / 3);
        let y = 1;
        if y < height {
            for x in inset..(width - inset) {
                let idx = (y * width + x) as usize;
                pixels[idx] = composite_over(pixels[idx], 255, 255, 255, 48);
            }
        }
    }
    pixels
}

#[allow(clippy::too_many_arguments)]
fn draw_logo(
    pixels: &mut [u32],
    card_w: i32,
    card_h: i32,
    cx: f32,
    cy: f32,
    size_px: i32,
    cfg: &ToastConfig,
    is_error: bool,
    custom_logo: Option<&[[u8; 4]]>,
) {
    let radius = size_px as f32 * 0.5;
    if radius <= 1.0 || cfg.logo_source == ToastLogoSource::None {
        return;
    }
    let min_x = ((cx - radius - 1.5).floor() as i32).max(0);
    let max_x = ((cx + radius + 1.5).ceil() as i32).min(card_w - 1);
    let min_y = ((cy - radius - 1.5).floor() as i32).max(0);
    let max_y = ((cy + radius + 1.5).ceil() as i32).min(card_h - 1);

    let accent = if is_error { cfg.error_accent_color } else { cfg.accent_color };
    if cfg.logo_source == ToastLogoSource::Monogram {
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let lx = (x as f32 + 0.5) - (cx - radius);
                let ly = (y as f32 + 0.5) - (cy - radius);
                let cov = shape_coverage(lx, ly, radius * 2.0, cfg.logo_shape);
                if cov > 0.0 {
                    let idx = (y * card_w + x) as usize;
                    pixels[idx] = composite_over(pixels[idx], accent[0], accent[1], accent[2], (235.0 * cov).round() as u8);
                }
            }
        }
        let mono: Vec<u16> = cfg.logo_monogram.encode_utf16().collect();
        let font = make_font((size_px as f32 * 0.55).round() as i32, FW_BOLD.0 as i32, false, &cfg.font_family);
        let box_left = (cx - radius).round() as i32;
        let box_top = (cy - radius).round() as i32;
        unsafe {
            draw_text_to_card_centered(pixels, card_w, card_h, font, &mono, box_left, box_top, size_px, size_px, (255, 255, 255));
            let _ = DeleteObject(font.into());
        }
        return;
    }

    let (src_w, src_h, src_rgba): (usize, usize, &[u8]) = if let Some(custom) = custom_logo {
        let s = size_px.max(4) as usize;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let lx = (x as f32 + 0.5) - (cx - radius);
                let ly = (y as f32 + 0.5) - (cy - radius);
                let shape_cov = shape_coverage(lx, ly, radius * 2.0, cfg.logo_shape);
                if shape_cov <= 0.0 {
                    continue;
                }
                let sx = ((lx / (radius * 2.0)) * (s as f32 - 1.0)).round().clamp(0.0, (s - 1) as f32) as usize;
                let sy = ((ly / (radius * 2.0)) * (s as f32 - 1.0)).round().clamp(0.0, (s - 1) as f32) as usize;
                let p = custom[sy * s + sx];
                let a = (f32::from(p[3]) * shape_cov).round() as u8;
                let idx = (y * card_w + x) as usize;
                pixels[idx] = composite_over(pixels[idx], p[0], p[1], p[2], a);
            }
        }
        return;
    } else {
        let icon = crate::ICON_RGBA;
        if icon.len() < 64 * 64 * 4 {
            return;
        }
        (64, 64, icon)
    };

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let lx = (x as f32 + 0.5) - (cx - radius);
            let ly = (y as f32 + 0.5) - (cy - radius);
            let shape_cov = shape_coverage(lx, ly, radius * 2.0, cfg.logo_shape);
            if shape_cov <= 0.0 {
                continue;
            }
            let sx = ((lx / (radius * 2.0)) * (src_w as f32 - 1.0)).round().clamp(0.0, (src_w - 1) as f32) as usize;
            let sy = ((ly / (radius * 2.0)) * (src_h as f32 - 1.0)).round().clamp(0.0, (src_h - 1) as f32) as usize;
            let p = (sy * src_w + sx) * 4;
            let a = (f32::from(src_rgba[p + 3]) * shape_cov).round() as u8;
            let idx = (y * card_w + x) as usize;
            let backed = if cfg.logo_shape == ToastLogoShape::Original {
                pixels[idx]
            } else {
                composite_over(pixels[idx], 16, 18, 24, (225.0 * shape_cov).round() as u8)
            };
            pixels[idx] = composite_over(backed, src_rgba[p], src_rgba[p + 1], src_rgba[p + 2], a);
        }
    }
}

#[inline]
fn shape_coverage(lx: f32, ly: f32, size: f32, shape: ToastLogoShape) -> f32 {
    match shape {
        ToastLogoShape::Circle => (0.5 - rounded_rect_sdf(lx, ly, size, size, size * 0.5)).clamp(0.0, 1.0),
        ToastLogoShape::Rounded => (0.5 - rounded_rect_sdf(lx, ly, size, size, size * 0.24)).clamp(0.0, 1.0),
        ToastLogoShape::Square => (0.5 - rounded_rect_sdf(lx, ly, size, size, 1.0)).clamp(0.0, 1.0),
        ToastLogoShape::Original => {
            if lx >= 0.0 && lx <= size && ly >= 0.0 && ly <= size { 1.0 } else { 0.0 }
        }
    }
}

// ------------------------------------------------------------------ GDI Text Rasterization

pub(crate) unsafe fn draw_line(dc: HDC, text: &[u16], x: i32, top: i32, bottom: i32, max_width: i32) {
    if text.is_empty() || max_width <= 0 {
        return;
    }
    let (mut fit, mut size) = (0i32, SIZE::default());
    let text_ptr = PCWSTR(text.as_ptr());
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

#[allow(clippy::too_many_arguments)]
unsafe fn draw_text_to_card(
    pixels: &mut [u32],
    card_w: i32,
    card_h: i32,
    font: HFONT,
    text: &[u16],
    dst_x: i32,
    top: i32,
    bottom: i32,
    max_width: i32,
    color: [u8; 3],
) {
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
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return;
        };
        let old_bmp = SelectObject(dc, dib.into());
        let old_font = SelectObject(dc, font.into());
        let black = CreateSolidBrush(COLORREF(0));
        FillRect(dc, &RECT { left: 0, top: 0, right: box_w, bottom: box_h }, black);
        let _ = DeleteObject(black.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        draw_line(dc, text, 0, 0, box_h, box_w);
        let _ = GdiFlush();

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
                    let cov = (((px >> 16) & 0xFF).max((px >> 8) & 0xFF).max(px & 0xFF)) as u8;
                    if cov > 0 {
                        let idx = (cy * card_w + cx) as usize;
                        pixels[idx] = composite_over(pixels[idx], color[0], color[1], color[2], cov);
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

#[allow(clippy::too_many_arguments)]
unsafe fn draw_text_to_card_centered(
    pixels: &mut [u32],
    card_w: i32,
    card_h: i32,
    font: HFONT,
    text: &[u16],
    box_left: i32,
    box_top: i32,
    box_w: i32,
    box_h: i32,
    color: (u8, u8, u8),
) {
    if text.is_empty() || box_w <= 0 || box_h <= 0 {
        return;
    }
    let mut ts = SIZE::default();
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        let _ = GetTextExtentPoint32W(dc, text, &mut ts);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
    }
    let tx = box_left + ((box_w - ts.cx) / 2).max(0);
    unsafe {
        draw_text_to_card(
            pixels,
            card_w,
            card_h,
            font,
            text,
            tx,
            box_top,
            box_top + box_h,
            box_w,
            [color.0, color.1, color.2],
        );
    }
}

// ------------------------------------------------------------------ Layout, Presentation & Animation Loop

fn position_coords(work: RECT, width: i32, height: i32, pos: ToastPosition, mx: i32, my: i32) -> (i32, i32) {
    let center_x = work.left + ((work.right - work.left) - width) / 2;
    let x = match pos {
        ToastPosition::TopLeft | ToastPosition::BottomLeft => (work.left + mx).min(work.right - width),
        ToastPosition::TopCenter | ToastPosition::BottomCenter => center_x,
        ToastPosition::TopRight | ToastPosition::BottomRight => (work.right - width - mx).max(work.left),
    };
    let y = match pos {
        ToastPosition::TopLeft | ToastPosition::TopCenter | ToastPosition::TopRight => (work.top + my).min(work.bottom - height),
        ToastPosition::BottomLeft | ToastPosition::BottomCenter | ToastPosition::BottomRight => {
            (work.bottom - height - my).max(work.top)
        }
    };
    (x.max(work.left), y.max(work.top))
}

fn slide_offset(pos: ToastPosition, width: i32, height: i32, px_36: i32) -> (i32, i32) {
    match pos {
        ToastPosition::TopLeft | ToastPosition::BottomLeft => (-px_36.min(width / 2 + 24), 0),
        ToastPosition::TopRight | ToastPosition::BottomRight => (px_36.min(width / 2 + 24), 0),
        ToastPosition::TopCenter => (0, -px_36.min(height / 2 + 20)),
        ToastPosition::BottomCenter => (0, px_36.min(height / 2 + 20)),
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

#[inline]
fn ease_in_quad(t: f32) -> f32 {
    t * t
}

#[inline]
fn ease_out_back(t: f32) -> f32 {
    let c1 = 1.70158;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

fn scale_card_pixels(src: &[u32], w: i32, h: i32, scale: f32, dst: &mut Vec<u32>) {
    dst.resize((w * h) as usize, 0);
    if (scale - 1.0).abs() < 0.002 {
        dst.copy_from_slice(src);
        return;
    }
    dst.fill(0);
    let inv = 1.0 / scale.max(0.25);
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    for y in 0..h {
        let sy = ((y as f32 + 0.5 - cy) * inv + cy - 0.5).round() as i32;
        if sy < 0 || sy >= h {
            continue;
        }
        let srow = (sy * w) as usize;
        let drow = (y * w) as usize;
        for x in 0..w {
            let sx = ((x as f32 + 0.5 - cx) * inv + cx - 0.5).round() as i32;
            if sx >= 0 && sx < w {
                dst[drow + x as usize] = src[srow + sx as usize];
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn present_dib(state: &mut ToastWindow, pixels: &[u32], x: i32, y: i32, width: i32, height: i32, alpha: u8, first_show: bool) {
    if !state.ensure_dib(width, height) {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), state.dib_bits, pixels.len());
        let Some(dc) = state.dib_dc else { return };
        let pt_dst = POINT { x, y };
        let pt_src = POINT { x: 0, y: 0 };
        let size = SIZE { cx: width, cy: height };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(state.hwnd, None, Some(&pt_dst), Some(&size), Some(dc), Some(&pt_src), COLORREF(0), Some(&blend), ULW_ALPHA);
        if first_show {
            let _ = SetWindowPos(state.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
            let _ = ShowWindow(state.hwnd, SW_SHOWNOACTIVATE);
        }
    }
}

fn render_active_frame(state: &mut ToastWindow, first_show: bool) {
    let Some(mut card) = state.active.take() else { return };
    let now = Instant::now();
    let elapsed_ms = now.duration_since(card.phase_start).as_millis() as u32;

    match card.phase {
        Phase::Hidden => {}
        Phase::Entering => {
            let p = (elapsed_ms as f32 / card.enter_ms.max(1) as f32).clamp(0.0, 1.0);
            let (eased, alpha_f, scale_f) = match card.animation {
                ToastAnimation::None => (1.0, 1.0, 1.0),
                ToastAnimation::Fade => (1.0, ease_out_cubic(p), 1.0),
                ToastAnimation::Slide => (ease_out_cubic(p), ease_out_cubic(p), 1.0),
                ToastAnimation::Pop => {
                    let e = ease_out_cubic(p);
                    (1.0, e, 0.88 + 0.12 * e)
                }
                ToastAnimation::Bounce => {
                    let e = ease_out_back(p);
                    (1.0, p.min(1.0), (0.82 + 0.18 * e).clamp(0.5, 1.06))
                }
            };
            let x = (card.start_x as f32 + (card.target_x - card.start_x) as f32 * eased).round() as i32;
            let y = (card.start_y as f32 + (card.target_y - card.start_y) as f32 * eased).round() as i32;
            let alpha = (alpha_f * 255.0).round().clamp(0.0, 255.0) as u8;
            if (scale_f - 1.0).abs() > 0.002 {
                scale_card_pixels(&card.base_pixels, card.width, card.height, scale_f, &mut card.work_pixels);
                present_dib(state, &card.work_pixels, x, y, card.width, card.height, alpha, first_show);
            } else {
                present_dib(state, &card.base_pixels, x, y, card.width, card.height, alpha, first_show);
            }
            if p >= 1.0 {
                card.phase = Phase::Visible;
                card.phase_start = now;
                card.work_pixels.clear();
                let timer_ms = if card.show_progress_bar { PROGRESS_MS } else { card.duration_ms };
                unsafe {
                    let _ = SetTimer(Some(state.hwnd), TOAST_TIMER_ID, timer_ms, None);
                }
            }
        }
        Phase::Visible => {
            let frac = (1.0 - elapsed_ms as f32 / card.duration_ms.max(1) as f32).clamp(0.0, 1.0);
            if card.show_progress_bar && card.height > 4 {
                let bar_y0 = (card.height - 3).max(0);
                let start = (bar_y0 * card.width) as usize;
                if card.work_pixels.len() != card.base_pixels.len() {
                    card.work_pixels = card.base_pixels.clone();
                } else {
                    card.work_pixels[start..].copy_from_slice(&card.base_pixels[start..]);
                }
                let fill_w = (card.width as f32 * frac).round() as i32;
                let col = card.progress_color;
                for y in bar_y0..card.height {
                    for x in 0..fill_w {
                        let idx = (y * card.width + x) as usize;
                        card.work_pixels[idx] = composite_over(card.work_pixels[idx], col[0], col[1], col[2], 235);
                    }
                }
                present_dib(state, &card.work_pixels, card.target_x, card.target_y, card.width, card.height, 255, false);
            } else if first_show {
                present_dib(state, &card.base_pixels, card.target_x, card.target_y, card.width, card.height, 255, true);
            }
            if elapsed_ms >= card.duration_ms {
                if card.animation == ToastAnimation::None {
                    card.phase = Phase::Hidden;
                    unsafe {
                        let _ = KillTimer(Some(state.hwnd), TOAST_TIMER_ID);
                        let _ = ShowWindow(state.hwnd, SW_HIDE);
                    }
                } else {
                    card.phase = Phase::Exiting;
                    card.phase_start = now;
                    unsafe {
                        let _ = SetTimer(Some(state.hwnd), TOAST_TIMER_ID, FRAME_MS, None);
                    }
                }
            }
        }
        Phase::Exiting => {
            let p = (elapsed_ms as f32 / card.exit_ms.max(1) as f32).clamp(0.0, 1.0);
            let e = ease_in_quad(p);
            let alpha = ((1.0 - e) * 255.0).round().clamp(0.0, 255.0) as u8;
            let (x, y) = if card.animation == ToastAnimation::Slide {
                (
                    (card.target_x as f32 + (card.exit_x - card.target_x) as f32 * e).round() as i32,
                    (card.target_y as f32 + (card.exit_y - card.target_y) as f32 * e).round() as i32,
                )
            } else {
                (card.target_x, card.target_y)
            };
            present_dib(state, &card.base_pixels, x, y, card.width, card.height, alpha, false);
            if p >= 1.0 {
                card.phase = Phase::Hidden;
                unsafe {
                    let _ = KillTimer(Some(state.hwnd), TOAST_TIMER_ID);
                    let _ = ShowWindow(state.hwnd, SW_HIDE);
                }
            }
        }
    }
    state.active = Some(card);
}

fn handle_show_toast(window: HWND, state: &mut ToastWindow, req: ToastRequest) {
    let cfg = req.config.clamped();
    let monitor_pt = match cfg.monitor {
        ToastMonitor::FollowCursor => {
            let mut cursor = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cursor) };
            cursor
        }
        ToastMonitor::Primary => POINT { x: 0, y: 0 },
    };
    let monitor = unsafe { MonitorFromPoint(monitor_pt, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let ok_info = unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool();
    let (mut dpi, mut dpi_y) = (96u32, 96u32);
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) };
    state.dpi = (dpi as i32).max(96);

    let scale_total = (state.dpi as f32 / 96.0) * cfg.scale;
    let px = |pts: i32| ((pts as f32) * scale_total).round().max(1.0) as i32;

    if cfg.font_file != state.loaded_font_path {
        state.unload_custom_font();
        if let Some(font_path) = &cfg.font_file
            && unsafe { AddFontResourceExW(&HSTRING::from(font_path.as_os_str()), FR_PRIVATE, None) } > 0
        {
            let parsed_name = fs::read(font_path).ok().and_then(|b| extract_ttf_family_name(&b));
            state.loaded_font_path = Some(font_path.clone());
            state.loaded_font_family = parsed_name;
        }
    }
    let face = state.loaded_font_family.as_deref().unwrap_or(&cfg.font_family);
    let brand_font = make_font(px(i32::from(cfg.brand_size)), FW_BOLD.0 as i32, false, face);
    let title_font = make_font(px(i32::from(cfg.title_size)), gdi_weight(cfg.title_weight), false, face);
    let detail_font = make_font(px(i32::from(cfg.detail_size)), FW_NORMAL.0 as i32, cfg.italic_detail, face);
    let time_font = make_font(px(i32::from(cfg.detail_size)), FW_NORMAL.0 as i32, false, face);

    let brand_u16: Vec<u16> = if cfg.show_brand && !cfg.brand_text.trim().is_empty() {
        cfg.brand_text.encode_utf16().collect()
    } else {
        Vec::new()
    };
    let time_u16: Vec<u16> = if cfg.show_time && !req.time_label.trim().is_empty() {
        req.time_label.encode_utf16().collect()
    } else {
        Vec::new()
    };
    let title_u16: Vec<u16> = req.title.encode_utf16().collect();
    let detail_u16: Vec<u16> = if cfg.show_detail && !req.detail.is_empty() {
        req.detail.encode_utf16().collect()
    } else {
        Vec::new()
    };

    let (mut bs, mut ns, mut ts, mut ds) = (SIZE::default(), SIZE::default(), SIZE::default(), SIZE::default());
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, brand_font.into());
        if !brand_u16.is_empty() {
            let _ = GetTextExtentPoint32W(dc, &brand_u16, &mut bs);
        }
        SelectObject(dc, time_font.into());
        if !time_u16.is_empty() {
            let _ = GetTextExtentPoint32W(dc, &time_u16, &mut ns);
        }
        SelectObject(dc, detail_font.into());
        if !detail_u16.is_empty() {
            let _ = GetTextExtentPoint32W(dc, &detail_u16, &mut ds);
        }
        SelectObject(dc, title_font.into());
        if !title_u16.is_empty() {
            let _ = GetTextExtentPoint32W(dc, &title_u16, &mut ts);
        }
        SelectObject(dc, old);
        ReleaseDC(None, dc);
    }

    let work = if ok_info && info.rcWork.right > info.rcWork.left && info.rcWork.bottom > info.rcWork.top {
        info.rcWork
    } else {
        RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
    };
    let work_w = (work.right - work.left).max(px(200));
    let work_h = (work.bottom - work.top).max(px(100));
    let avail_w = (work_w - px(24)).max(px(180));
    let lo_w = px(cfg.min_width as i32).min(avail_w);
    let hi_w = px(cfg.max_width as i32).min(avail_w).max(lo_w);

    let pad_x = px(i32::from(cfg.padding_x));
    let pad_y = px(i32::from(cfg.padding_y));
    let has_logo = cfg.logo_source != ToastLogoSource::None;
    let logo_sz = if !has_logo {
        0
    } else if cfg.layout == ToastLayout::BannerLeft {
        px(i32::from(cfg.logo_size.max(28)))
    } else {
        px(i32::from(cfg.logo_size))
    };
    let left_strip = if cfg.accent_bar == ToastAccentBar::Left { 4 } else { 0 };
    let top_strip = if cfg.accent_bar == ToastAccentBar::Top { 3 } else { 0 };
    let bot_strip = if cfg.show_progress_bar || cfg.accent_bar == ToastAccentBar::BottomProgress { 3 } else { 0 };
    let has_brand_row = !brand_u16.is_empty() || !time_u16.is_empty();
    let has_detail = !detail_u16.is_empty();

    let (desired_w, desired_h) = match cfg.layout {
        ToastLayout::MinimalSingleLine => {
            let logo_gap = if has_logo { logo_sz + px(8) } else { 0 };
            let sep = if has_detail { px(16) } else { 0 };
            let time_gap = if !time_u16.is_empty() { ns.cx + px(14) } else { 0 };
            let w = pad_x * 2 + left_strip + logo_gap + ts.cx + sep + ds.cx + time_gap;
            let row_h = logo_sz.max(ts.cy).max(ds.cy).max(ns.cy);
            (w, pad_y * 2 + top_strip + bot_strip + row_h)
        }
        ToastLayout::BannerLeft => {
            let logo_gap = if has_logo { logo_sz + px(12) } else { 0 };
            let hdr_w = if has_brand_row { bs.cx + px(16) + ns.cx } else { 0 };
            let body_w = ts.cx.max(ds.cx).max(hdr_w);
            let hdr_h = if has_brand_row { bs.cy.max(ns.cy) + px(4) } else { 0 };
            let col_h = hdr_h + ts.cy + if has_detail { px(2) + ds.cy } else { 0 };
            (pad_x * 2 + left_strip + logo_gap + body_w, pad_y * 2 + top_strip + bot_strip + logo_sz.max(col_h))
        }
        ToastLayout::CompactCard => {
            let logo_gap = if has_logo { logo_sz + px(8) } else { 0 };
            let header_w = logo_gap + bs.cx + if !time_u16.is_empty() { px(18) + ns.cx } else { 0 };
            let body_w = ts.cx.max(ds.cx);
            let header_h = if has_logo || has_brand_row {
                logo_sz.max(bs.cy).max(ns.cy) + px(6)
            } else {
                0
            };
            let h = pad_y * 2 + top_strip + bot_strip + header_h + ts.cy + if has_detail { px(2) + ds.cy } else { 0 };
            (pad_x * 2 + left_strip + header_w.max(body_w), h)
        }
    };

    let width = desired_w.clamp(lo_w, hi_w);
    let height = desired_h.clamp(px(36), (work_h - px(16)).max(px(36)));
    let (target_x, target_y) = position_coords(work, width, height, cfg.position, px(cfg.margin_x), px(cfg.margin_y));

    if state.excluded_applied != Some(cfg.exclude_from_capture) {
        let aff = if cfg.exclude_from_capture { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        let _ = unsafe { SetWindowDisplayAffinity(window, aff) };
        state.excluded_applied = Some(cfg.exclude_from_capture);
    }
    if state.blur_applied != Some(cfg.blur) {
        set_window_blur(window, cfg.blur);
        state.blur_applied = Some(cfg.blur);
    }

    let r_f = (f32::from(cfg.corner_radius) * scale_total).min(width as f32 * 0.45).min(height as f32 * 0.45);
    let r_px = r_f.round() as i32;
    unsafe {
        if cfg.blur && r_px > 0 {
            let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, r_px * 2, r_px * 2);
            if !rgn.is_invalid() && SetWindowRgn(window, Some(rgn), false) == 0 {
                let _ = DeleteObject(rgn.into());
            }
        } else {
            let _ = SetWindowRgn(window, None, false);
        }
    }

    let bg_img = load_cached_bg(state, &cfg, width, height);
    let logo_img = load_cached_logo(state, &cfg, logo_sz);
    let mut pixels = render_card_backdrop(width, height, r_f, &cfg, req.app_theme, req.is_error, bg_img.as_deref());

    let title_col = if req.is_error { cfg.error_title_color } else { cfg.title_color };
    let content_left = pad_x + left_strip;
    let content_right = (width - pad_x).max(content_left + 40);

    match cfg.layout {
        ToastLayout::MinimalSingleLine => {
            let cy = (height - bot_strip + top_strip) as f32 * 0.5;
            let mut text_left = content_left;
            let mut text_right = content_right;
            if has_logo {
                let cx = if cfg.logo_side == ToastLogoSide::Left {
                    text_left += logo_sz + px(8);
                    content_left as f32 + logo_sz as f32 * 0.5
                } else {
                    text_right -= logo_sz + px(8);
                    content_right as f32 - logo_sz as f32 * 0.5
                };
                draw_logo(&mut pixels, width, height, cx, cy, logo_sz, &cfg, req.is_error, logo_img.as_deref());
            }
            if !time_u16.is_empty() {
                let tw = ns.cx.min((text_right - text_left) / 3);
                let tx = (text_right - tw).max(text_left);
                unsafe {
                    draw_text_to_card(&mut pixels, width, height, time_font, &time_u16, tx, pad_y + top_strip, height - pad_y - bot_strip, tw, cfg.time_color);
                }
                text_right = (tx - px(8)).max(text_left);
            }
            let top = pad_y + top_strip;
            let bot = height - pad_y - bot_strip;
            let title_w = if has_detail { ts.cx.min((text_right - text_left) * 2 / 3) } else { text_right - text_left };
            unsafe {
                draw_text_to_card(&mut pixels, width, height, title_font, &title_u16, text_left, top, bot, title_w, title_col);
                if has_detail {
                    let dx = text_left + title_w + px(8);
                    let dw = (text_right - dx).max(0);
                    if dw > 16 {
                        draw_text_to_card(&mut pixels, width, height, detail_font, &detail_u16, dx, top, bot, dw, cfg.detail_color);
                    }
                }
            }
        }
        ToastLayout::BannerLeft => {
            let mut text_left = content_left;
            let mut text_right = content_right;
            if has_logo {
                let cy = (height - bot_strip + top_strip) as f32 * 0.5;
                let cx = if cfg.logo_side == ToastLogoSide::Left {
                    text_left += logo_sz + px(12);
                    content_left as f32 + logo_sz as f32 * 0.5
                } else {
                    text_right -= logo_sz + px(12);
                    content_right as f32 - logo_sz as f32 * 0.5
                };
                draw_logo(&mut pixels, width, height, cx, cy, logo_sz, &cfg, req.is_error, logo_img.as_deref());
            }
            let text_w = (text_right - text_left).max(20);
            let mut cur_y = pad_y + top_strip;
            if has_brand_row {
                let row_h = bs.cy.max(ns.cy);
                let time_x = (text_right - ns.cx).max(text_left + px(4));
                unsafe {
                    if !brand_u16.is_empty() {
                        draw_text_to_card(&mut pixels, width, height, brand_font, &brand_u16, text_left, cur_y, cur_y + row_h, (time_x - text_left - px(6)).max(12), cfg.brand_color);
                    }
                    if !time_u16.is_empty() {
                        draw_text_to_card(&mut pixels, width, height, time_font, &time_u16, time_x, cur_y, cur_y + row_h, (text_right - time_x).max(0), cfg.time_color);
                    }
                }
                cur_y += row_h + px(3);
            }
            let title_bot = cur_y + ts.cy + px(2);
            unsafe {
                draw_text_to_card(&mut pixels, width, height, title_font, &title_u16, text_left, cur_y, title_bot, text_w, title_col);
                if has_detail {
                    draw_text_to_card(&mut pixels, width, height, detail_font, &detail_u16, text_left, title_bot, (title_bot + ds.cy + px(2)).min(height - pad_y), text_w, cfg.detail_color);
                }
            }
        }
        ToastLayout::CompactCard => {
            let mut cur_y = pad_y + top_strip;
            if has_logo || has_brand_row {
                let row_h = logo_sz.max(bs.cy).max(ns.cy);
                let mut brand_x = content_left;
                let mut row_right = content_right;
                if has_logo {
                    let cy = cur_y as f32 + row_h as f32 * 0.5;
                    let cx = if cfg.logo_side == ToastLogoSide::Left {
                        brand_x += logo_sz + px(8);
                        content_left as f32 + logo_sz as f32 * 0.5
                    } else {
                        row_right -= logo_sz + px(8);
                        content_right as f32 - logo_sz as f32 * 0.5
                    };
                    draw_logo(&mut pixels, width, height, cx, cy, logo_sz, &cfg, req.is_error, logo_img.as_deref());
                }
                let time_x = if !time_u16.is_empty() {
                    (row_right - ns.cx).max(brand_x + px(4))
                } else {
                    row_right
                };
                unsafe {
                    if !brand_u16.is_empty() {
                        draw_text_to_card(&mut pixels, width, height, brand_font, &brand_u16, brand_x, cur_y, cur_y + row_h, (time_x - brand_x - px(6)).max(12), cfg.brand_color);
                    }
                    if !time_u16.is_empty() {
                        draw_text_to_card(&mut pixels, width, height, time_font, &time_u16, time_x, cur_y, cur_y + row_h, (row_right - time_x).max(0), cfg.time_color);
                    }
                }
                cur_y += row_h + px(4);
            }
            let text_w = (content_right - content_left).max(20);
            let title_bot = cur_y + ts.cy + px(2);
            unsafe {
                draw_text_to_card(&mut pixels, width, height, title_font, &title_u16, content_left, cur_y, title_bot, text_w, title_col);
                if has_detail {
                    draw_text_to_card(&mut pixels, width, height, detail_font, &detail_u16, content_left, title_bot, (title_bot + ds.cy + px(2)).min(height - pad_y), text_w, cfg.detail_color);
                }
            }
        }
    }

    unsafe {
        let _ = DeleteObject(brand_font.into());
        let _ = DeleteObject(title_font.into());
        let _ = DeleteObject(detail_font.into());
        let _ = DeleteObject(time_font.into());
    }

    let (off_x, off_y) = if cfg.animation == ToastAnimation::Slide {
        slide_offset(cfg.position, width, height, px(36))
    } else {
        (0, 0)
    };
    let initial_phase = if cfg.animation == ToastAnimation::None { Phase::Visible } else { Phase::Entering };

    state.active = Some(ActiveCard {
        base_pixels: pixels,
        work_pixels: Vec::new(),
        width,
        height,
        start_x: target_x + off_x,
        start_y: target_y + off_y,
        target_x,
        target_y,
        exit_x: target_x + off_x,
        exit_y: target_y + off_y,
        animation: cfg.animation,
        enter_ms: cfg.enter_ms,
        duration_ms: cfg.duration_ms,
        exit_ms: cfg.exit_ms,
        show_progress_bar: cfg.show_progress_bar || cfg.accent_bar == ToastAccentBar::BottomProgress,
        progress_color: if req.is_error { cfg.error_accent_color } else { cfg.accent_color },
        phase: initial_phase,
        phase_start: Instant::now(),
    });

    if req.is_error {
        state.play_sound(cfg.sound_error, cfg.sound_error_file.as_deref(), cfg.sound_volume, true);
    } else {
        state.play_sound(cfg.sound_success, cfg.sound_success_file.as_deref(), cfg.sound_volume, false);
    }

    render_active_frame(state, true);
    let timer_ms = match initial_phase {
        Phase::Entering => FRAME_MS,
        Phase::Visible if cfg.show_progress_bar || cfg.accent_bar == ToastAccentBar::BottomProgress => PROGRESS_MS,
        Phase::Visible => cfg.duration_ms,
        _ => cfg.duration_ms,
    };
    unsafe {
        let _ = SetTimer(Some(window), TOAST_TIMER_ID, timer_ms, None);
    }
}

fn toast_thread_main(ready: mpsc::Sender<Option<isize>>) {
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
    let mut state = Box::new(ToastWindow {
        hwnd,
        dpi: 96,
        blur_applied: None,
        excluded_applied: Some(true),
        loaded_font_path: None,
        loaded_font_family: None,
        bg_cache: None,
        logo_cache: None,
        sound_cache: HashMap::new(),
        active_wav: Vec::new(),
        dib_dc: None,
        dib_bmp: None,
        dib_old: None,
        dib_bits: std::ptr::null_mut(),
        dib_size: (0, 0),
        active: None,
    });
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let square = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &square as *const _ as _, size_of_val(&square) as u32);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *state as *mut ToastWindow) as isize);
    }
    if ready.send(Some(hwnd.0 as isize)).is_err() {
        return;
    }
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn toast_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut ToastWindow;
    match message {
        WM_APP_REPLAY_TOAST => {
            let req = BOOT_PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|p| p.toast.lock().unwrap_or_else(|e| e.into_inner()).take());
            if let (Some(req), Some(state)) = (req, unsafe { ptr.as_mut() }) {
                handle_show_toast(window, state, req);
            }
            LRESULT(0)
        }
        WM_APP_PREVIEW_SOUND => {
            let req = BOOT_PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|p| p.sound.lock().unwrap_or_else(|e| e.into_inner()).take());
            if let (Some(req), Some(state)) = (req, unsafe { ptr.as_mut() }) {
                state.play_sound(req.kind, req.file.as_deref(), req.volume, req.is_error);
            }
            LRESULT(0)
        }
        x if x == windows::Win32::UI::WindowsAndMessaging::WM_TIMER => {
            if let Some(state) = unsafe { ptr.as_mut() } {
                render_active_frame(state, false);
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
    fn ttf_family_name_parser_handles_valid_and_corrupt_data() {
        // Malformed / short slices must never panic.
        assert_eq!(extract_ttf_family_name(&[]), None);
        assert_eq!(extract_ttf_family_name(&[0; 20]), None);
        let mut corrupt = vec![0u8; 64];
        corrupt[4..6].copy_from_slice(&1u16.to_be_bytes());
        corrupt[12..16].copy_from_slice(b"name");
        corrupt[20..24].copy_from_slice(&9999u32.to_be_bytes());
        corrupt[24..28].copy_from_slice(&9999u32.to_be_bytes());
        assert_eq!(extract_ttf_family_name(&corrupt), None);

        // Minimal synthetic SFNT containing `name` table with Windows Unicode ID 16.
        let family_utf16: Vec<u8> = "ObsToastFont".encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        let name_header_size = 6 + 12;
        let name_len = name_header_size + family_utf16.len();
        let name_off = 12 + 16;
        let mut ttf = vec![0u8; name_off + name_len];
        ttf[4..6].copy_from_slice(&1u16.to_be_bytes()); // numTables = 1
        ttf[12..16].copy_from_slice(b"name");
        ttf[20..24].copy_from_slice(&(name_off as u32).to_be_bytes());
        ttf[24..28].copy_from_slice(&(name_len as u32).to_be_bytes());
        ttf[name_off + 2..name_off + 4].copy_from_slice(&1u16.to_be_bytes()); // count = 1
        ttf[name_off + 4..name_off + 6].copy_from_slice(&(name_header_size as u16).to_be_bytes()); // stringOffset
        let rec = name_off + 6;
        ttf[rec..rec + 2].copy_from_slice(&3u16.to_be_bytes()); // platformID = Windows
        ttf[rec + 6..rec + 8].copy_from_slice(&16u16.to_be_bytes()); // nameID = 16 (Preferred Family)
        ttf[rec + 8..rec + 10].copy_from_slice(&(family_utf16.len() as u16).to_be_bytes());
        ttf[rec + 10..rec + 12].copy_from_slice(&0u16.to_be_bytes());
        ttf[name_off + name_header_size..].copy_from_slice(&family_utf16);
        assert_eq!(extract_ttf_family_name(&ttf).as_deref(), Some("ObsToastFont"));
    }

    #[test]
    fn wav_synthesizer_builds_valid_riff_and_scales_volume() {
        assert!(synthesize_toast_sound(ToastSoundKind::GlassDing, false, 0.0).is_none());
        assert!(synthesize_toast_sound(ToastSoundKind::Off, false, 1.0).is_none());
        for kind in [
            ToastSoundKind::GlassDing,
            ToastSoundKind::SoftPop,
            ToastSoundKind::Chime,
            ToastSoundKind::SciFiPing,
            ToastSoundKind::CrispClick,
        ] {
            let wav = synthesize_toast_sound(kind, false, 0.8).expect("synth wav");
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..16], b"WAVEfmt ");
            assert_eq!(&wav[36..40], b"data");
            let data_bytes = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
            assert_eq!(44 + data_bytes, wav.len());
            assert!(data_bytes > 100);
        }
        let loud = synthesize_toast_sound(ToastSoundKind::GlassDing, false, 1.0).unwrap();
        let quiet = synthesize_toast_sound(ToastSoundKind::GlassDing, false, 0.2).unwrap();
        let max_amp = |w: &[u8]| w[44..].as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c).abs()).max().unwrap_or(0);
        assert!(max_amp(&loud) > max_amp(&quiet) * 3);
    }

    #[test]
    fn narrow_monitor_toast_layout_and_position_never_panic() {
        let narrow = RECT { left: 0, top: 0, right: 160, bottom: 90 };
        for pos in ToastPosition::ALL {
            let (x, y) = position_coords(narrow, 200, 120, pos, 20, 20);
            assert!(x >= narrow.left && y >= narrow.top);
            let avail_w = ((narrow.right - narrow.left) - 48).max(180);
            let lo_w = 290.min(avail_w);
            let hi_w = avail_w.min(440).max(lo_w);
            let clamped = 260.clamp(lo_w, hi_w);
            assert!(clamped >= lo_w && clamped <= hi_w);
        }
    }
}
