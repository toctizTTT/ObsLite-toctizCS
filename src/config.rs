//! Persistent user settings stored as JSON in %APPDATA%\obs-lite\settings.json, or in a
//! settings.json next to the executable when there is one (a portable copy).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::camera::CameraConfig;
use crate::i18n::{Language, tr};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Quality {
    Low,
    /// Added after the first three: an older Obs Lite reads it as the default, Medium.
    LowMedium,
    Medium,
    MediumHigh,
    High,
}

impl Quality {
    pub const ALL: [Self; 5] = [Self::Low, Self::LowMedium, Self::Medium, Self::MediumHigh, Self::High];

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => tr!("Calidad estándar, tamaño de archivo pequeño", "Standard Quality, Small File Size"),
            Self::LowMedium => tr!("Buena calidad, tamaño de archivo pequeño-medio", "Good Quality, Small-Medium File Size"),
            Self::Medium => tr!("Alta calidad, tamaño de archivo medio", "High Quality, Medium File Size"),
            Self::MediumHigh => tr!("Calidad muy alta, tamaño de archivo medio-grande", "Very High Quality, Medium-Large File Size"),
            Self::High => tr!("Calidad indistinguible, tamaño de archivo grande", "Indistinguishable Quality, Large File Size"),
        }
    }

    /// Bitrate scaled from a 1080p60 reference by pixel rate.
    pub fn bitrate(self, width: u32, height: u32, fps: u32) -> u32 {
        let reference = match self {
            Self::Low => 6_000_000.0,
            Self::LowMedium => 9_000_000.0,
            Self::Medium => 12_000_000.0,
            Self::MediumHigh => 18_000_000.0,
            Self::High => 24_000_000.0,
        };
        let pixel_rate = width as f64 * height as f64 * fps as f64 / (1920.0 * 1080.0 * 60.0);
        (reference * pixel_rate).clamp(1_500_000.0, 80_000_000.0) as u32
    }
}

/// The widest a stretched frame goes, in pixels: a wider frame fails to start recording.
/// 3840x2160 at 60 fps is 1,944,000 macroblocks a second, within the 2,073,600 of H.264
/// level 5.2.
const MAX_FRAME_WIDTH: u32 = 3840;

/// The most macroblocks H.264 level 5.1/5.2 allows in a frame.
const MAX_MACROBLOCKS: u32 = 36864;

/// The most macroblocks a second H.264 level 5.2 allows.
const MAX_MACROBLOCKS_PER_SECOND: u64 = 2_073_600;

/// The frame rate an `output`-sized recording gets: the one asked for, or 60 when more than
/// 60 would go over what H.264 level 5.2 takes (4K at 120). Hardware encoders can refuse a
/// larger level, and the software one is then used. Up to 60 nothing changes.
pub fn fitting_fps(fps: u32, (width, height): (u32, u32)) -> u32 {
    let per_frame = u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16));
    if fps <= 60 || per_frame * u64::from(fps) <= MAX_MACROBLOCKS_PER_SECOND { fps } else { 60 }
}

/// The tallest a 16:9 frame goes while staying within that: 3840x2160 is 32400
/// macroblocks, and the Microsoft software encoder and some AMD encoders stop at
/// 4096x2304, so 3840x2160 stays under both.
const MAX_16_BY_9_HEIGHT: u32 = 2160;

// The frame is within the macroblock budget, and 16:9 at its height is exactly its
// width, which is what canvas_size relies on.
const _: () = assert!((MAX_FRAME_WIDTH / 16) * (MAX_16_BY_9_HEIGHT / 16) <= MAX_MACROBLOCKS);
const _: () = assert!(MAX_16_BY_9_HEIGHT * 16 / 9 == MAX_FRAME_WIDTH);

/// The width of the 16:9 frame at `height`, even.
fn sixteen_nine_width_uncapped(height: u32) -> u32 {
    ((height as u64 * 16 / 9 + 1) as u32) & !1
}

/// The width of the 16:9 frame at `height`, even, and no wider than H.264 takes.
fn sixteen_nine_width(height: u32) -> u32 {
    sixteen_nine_width_uncapped(height).min(MAX_FRAME_WIDTH)
}

/// The frame a source is recorded on: its own size, or, with Stretch to 16:9 on, the 16:9
/// frame at the source height, so any source narrower than 16:9 fills the frame, whatever
/// its resolution. A source already 16:9 or wider is recorded as it is. Even sides, as
/// H.264 needs. A tall source would make the 16:9 frame exceed the macroblock budget, so
/// it is scaled down proportionally to the tallest 16:9 frame that fits, 3840x2160.
pub fn canvas_size(stretch: bool, source: (u32, u32)) -> (u32, u32) {
    let height = (source.1 & !1).max(2);
    if !stretch {
        return ((source.0 & !1).max(2), height);
    }
    let source_w = (source.0 & !1).max(2);
    // The 16:9 width at the source height, before the 3840 cap: a source wider than
    // 3840 but narrower than 16:9 (a 4096x2560 display) is still stretched.
    if sixteen_nine_width_uncapped(height) <= source_w {
        // Already 16:9 or wider: the frame is the source itself.
        return (source_w, height);
    }
    // The frame is the 16:9 widening. A tall source would make it exceed the macroblock
    // budget, so scale it down proportionally: the height to the tallest that fits, the
    // width following at 16:9.
    let height = height.min(MAX_16_BY_9_HEIGHT);
    (sixteen_nine_width(height), height)
}

/// Output height; the capture is only ever scaled down.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Resolution {
    Native,
    P1440,
    P1080,
    P720,
    P540,
}

impl Resolution {
    pub const ALL: [Self; 5] = [Self::Native, Self::P1440, Self::P1080, Self::P720, Self::P540];

    pub fn label(self) -> &'static str {
        match self {
            Self::Native => tr!("Nativa", "Native"),
            Self::P1440 => "1440p",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
            Self::P540 => "540p",
        }
    }

    /// Output size for a capture of `(w, h)`, keeping the aspect ratio and even dimensions.
    pub fn apply(self, (w, h): (u32, u32)) -> (u32, u32) {
        let target = match self {
            Self::Native => return (w & !1, h & !1),
            Self::P1440 => 1440,
            Self::P1080 => 1080,
            Self::P720 => 720,
            Self::P540 => 540,
        };
        if h <= target {
            return (w & !1, h & !1);
        }
        let scaled_w = (w as u64 * target as u64 / h as u64) as u32 & !1;
        // A narrow region would be left too narrow to encode: it keeps its size.
        if scaled_w < MIN_SIDE { (w & !1, h & !1) } else { (scaled_w, target) }
    }
}

/// A recording obs-lite may have stopped writing partway.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Unfinished {
    pub path: PathBuf,
    /// Its repair was started and did not end: obs-lite was killed meanwhile, or the file crashes it.
    #[serde(default)]
    pub tried: bool,
}

const MAX_UNFINISHED: usize = 20;

/// The narrowest and lowest picture recorded: Windows' own H.264 encoder takes none with a side of
/// 32 pixels or less, and Quick Sync none of 16. A region a little smaller is made this wide or high.
const MIN_SIDE: u32 = 34;

/// Part of the source to record, in source pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Region {
    /// Smaller regions are almost certainly a mis-click.
    const MIN: u32 = 16;

    /// The region clipped to a source of `(w, h)`, with the even dimensions H.264 needs;
    /// `None` if little or nothing of it is left.
    pub fn fit(self, (w, h): (u32, u32)) -> Option<Self> {
        let side = |at: u32, length: u32, whole: u32| {
            let length = length.min(whole.checked_sub(at)?) & !1;
            match length {
                0..Self::MIN => None,
                Self::MIN..MIN_SIDE if whole < MIN_SIDE => None,
                Self::MIN..MIN_SIDE => Some((at.min(whole - MIN_SIDE), MIN_SIDE)),
                _ => Some((at, length)),
            }
        };
        let ((x, width), (y, height)) = (side(self.x, self.width, w)?, side(self.y, self.height, h)?);
        Some(Self { x, y, width, height })
    }
}

/// Global hotkeys as text ("Ctrl+Alt+R"); `None` means unassigned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub record: Option<String>,
    pub pause: Option<String>,
    pub screenshot: Option<String>,
    pub mute_mic: Option<String>,
    /// Held down, Mic/Aux is heard; while one is set, Mic/Aux is silent otherwise.
    pub push_to_talk: Option<String>,
    pub replay: Option<String>,
    pub save_replay: Option<String>,
    /// A second combination for any action ("+" in Settings). Left out of the file while there
    /// is none; versions before it ignore it. One that cannot be read (a hand edit, another
    /// version's shape) loses only the second combinations, not the first ones with it.
    #[serde(skip_serializing_if = "SecondHotkeys::is_empty", deserialize_with = "second_or_none")]
    pub second: SecondHotkeys,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            record: Some("Ctrl+Alt+R".into()),
            pause: Some("Ctrl+Alt+P".into()),
            screenshot: None,
            mute_mic: None,
            push_to_talk: None,
            replay: None,
            save_replay: None,
            second: SecondHotkeys::default(),
        }
    }
}

/// Each action's second combination; none by default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecondHotkeys {
    pub record: Option<String>,
    pub pause: Option<String>,
    pub screenshot: Option<String>,
    pub mute_mic: Option<String>,
    pub push_to_talk: Option<String>,
    pub replay: Option<String>,
    pub save_replay: Option<String>,
}

impl SecondHotkeys {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// How many actions have hotkeys.
pub const HOTKEY_ACTIONS: usize = 7;

/// Whether a second combination takes the place of a first one that was cleared. Not on Linux:
/// the desktop keeps each shortcut's key under its id, the second one's under its own, so moved
/// up it would be offered under the first one's id, which still has the key that was cleared.
pub const SECONDS_MOVE_UP: bool = !cfg!(target_os = "linux");

/// `second` as read, or none if it cannot be read.
fn second_or_none<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<SecondHotkeys, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

impl Hotkeys {
    /// Each action's first and second combination, in the order Settings lists them: Start / Stop
    /// Recording, Pause / Resume, the replay buffer, Save Replay, Screenshot, Mute and
    /// push-to-talk.
    pub fn slots(&self) -> [[&Option<String>; 2]; HOTKEY_ACTIONS] {
        let s = &self.second;
        [
            [&self.record, &s.record],
            [&self.pause, &s.pause],
            [&self.replay, &s.replay],
            [&self.save_replay, &s.save_replay],
            [&self.screenshot, &s.screenshot],
            [&self.mute_mic, &s.mute_mic],
            [&self.push_to_talk, &s.push_to_talk],
        ]
    }

    /// Moves each second combination whose first is unset into its place, so that an action
    /// never has only a second one: Settings does so as the first is cleared, but not while the
    /// second waits for a key, and a hand edit can do it too. Not on Linux (`SECONDS_MOVE_UP`).
    pub fn move_seconds_up(&mut self) {
        if !SECONDS_MOVE_UP {
            return;
        }
        for [first, second] in self.slots_mut() {
            if first.is_none() {
                *first = second.take();
            }
        }
    }

    pub fn slots_mut(&mut self) -> [[&mut Option<String>; 2]; HOTKEY_ACTIONS] {
        let s = &mut self.second;
        [
            [&mut self.record, &mut s.record],
            [&mut self.pause, &mut s.pause],
            [&mut self.replay, &mut s.replay],
            [&mut self.save_replay, &mut s.save_replay],
            [&mut self.screenshot, &mut s.screenshot],
            [&mut self.mute_mic, &mut s.mute_mic],
            [&mut self.push_to_talk, &mut s.push_to_talk],
        ]
    }
}

/// The volume sliders' top: 1 is 100 % (0 dB) and the gain is the square, so 2 is +12 dB.
pub const MAX_VOLUME: f32 = 2.0;

/// Where the main window was and how big when Obs Lite last closed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowPlace {
    /// Top-left corner of the window's frame on the desktop, in pixels. Only Windows places a
    /// window itself; on Linux the desktop does.
    pub position: Option<[i32; 2]>,
    /// The size inside the frame, in points, when neither maximized nor minimized.
    pub size: [f32; 2],
    pub maximized: bool,
}

/// The settings, saved as `settings.json`. Files written by older versions must keep loading,
/// so a key or an enum value is never renamed or removed (`#[serde(alias)]` if one must change),
/// and a field added to a saved struct without a default of its own (`Region`, `WindowPlace`,
/// `camera::Place`, `camera::SavedCamera`) is an `Option` or `#[serde(default)]`: otherwise
/// an older file loses the whole value.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastCorner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

#[allow(dead_code)]
impl ToastCorner {
    pub const ALL: [Self; 4] = [Self::TopLeft, Self::TopRight, Self::BottomLeft, Self::BottomRight];

    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => tr!("Arriba izquierda", "Top Left"),
            Self::TopRight => tr!("Arriba derecha", "Top Right"),
            Self::BottomLeft => tr!("Abajo izquierda", "Bottom Left"),
            Self::BottomRight => tr!("Abajo derecha", "Bottom Right"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastPreset {
    #[default]
    SpatialGlass,
    SteamPill,
    MinimalBar,
    ImageCard,
    CyberDark,
}

impl ToastPreset {
    pub const ALL: [Self; 5] = [Self::SpatialGlass, Self::SteamPill, Self::MinimalBar, Self::ImageCard, Self::CyberDark];

    pub fn label(self) -> &'static str {
        match self {
            Self::SpatialGlass => "Spatial Glass",
            Self::SteamPill => "Steam Pill",
            Self::MinimalBar => tr!("Barra mínima", "Minimal Bar"),
            Self::ImageCard => tr!("Tarjeta con imagen", "Image Card"),
            Self::CyberDark => "Cyber Dark",
        }
    }

    pub fn apply(&self, cfg: &mut ToastConfig) {
        let base = ToastConfig {
            enabled: cfg.enabled,
            on_replay: cfg.on_replay,
            on_screenshot: cfg.on_screenshot,
            on_recording: cfg.on_recording,
            on_error: cfg.on_error,
            exclude_from_capture: cfg.exclude_from_capture,
            position: cfg.position,
            monitor: cfg.monitor,
            margin_x: cfg.margin_x,
            margin_y: cfg.margin_y,
            bg_image: cfg.bg_image.clone(),
            logo_image: cfg.logo_image.clone(),
            font_family: cfg.font_family.clone(),
            font_file: cfg.font_file.clone(),
            sound_success_file: cfg.sound_success_file.clone(),
            sound_error_file: cfg.sound_error_file.clone(),
            sound_volume: cfg.sound_volume,
            ..ToastConfig::default()
        };
        *cfg = match self {
            Self::SpatialGlass => ToastConfig {
                layout: ToastLayout::CompactCard,
                corner_radius: 14,
                bg_kind: ToastBgKind::MatchAppTheme,
                bg_opacity: 0.90,
                blur: true,
                border_width: 1,
                border_opacity: 0.18,
                specular_top: true,
                accent_bar: ToastAccentBar::None,
                logo_source: ToastLogoSource::AppIcon,
                logo_shape: ToastLogoShape::Circle,
                logo_side: ToastLogoSide::Left,
                logo_size: 20,
                animation: ToastAnimation::Slide,
                show_progress_bar: false,
                sound_success: ToastSoundKind::GlassDing,
                ..base
            },
            Self::SteamPill => ToastConfig {
                layout: ToastLayout::BannerLeft,
                min_width: 310,
                max_width: 440,
                corner_radius: 8,
                padding_x: 14,
                padding_y: 12,
                bg_kind: ToastBgKind::Gradient,
                bg_color: [23, 27, 34],
                bg_color_2: [32, 39, 51],
                gradient_angle: 160,
                bg_opacity: 0.96,
                blur: false,
                border_width: 1,
                border_color: [102, 192, 244],
                border_opacity: 0.35,
                specular_top: true,
                accent_bar: ToastAccentBar::Left,
                accent_color: [102, 192, 244],
                logo_source: ToastLogoSource::AppIcon,
                logo_shape: ToastLogoShape::Rounded,
                logo_side: ToastLogoSide::Left,
                logo_size: 36,
                show_brand: true,
                brand_text: "ACHIEVEMENT UNLOCKED".to_owned(),
                animation: ToastAnimation::Slide,
                show_progress_bar: false,
                sound_success: ToastSoundKind::Chime,
                ..base
            },
            Self::MinimalBar => ToastConfig {
                layout: ToastLayout::MinimalSingleLine,
                min_width: 240,
                max_width: 420,
                corner_radius: 10,
                padding_x: 14,
                padding_y: 8,
                bg_kind: ToastBgKind::Solid,
                bg_color: [16, 17, 22],
                bg_opacity: 0.94,
                blur: false,
                border_width: 1,
                border_opacity: 0.14,
                specular_top: false,
                accent_bar: ToastAccentBar::BottomProgress,
                accent_color: [79, 139, 255],
                logo_source: ToastLogoSource::Monogram,
                logo_shape: ToastLogoShape::Circle,
                logo_side: ToastLogoSide::Left,
                logo_size: 18,
                show_brand: false,
                show_detail: true,
                animation: ToastAnimation::Fade,
                enter_ms: 150,
                exit_ms: 160,
                show_progress_bar: true,
                sound_success: ToastSoundKind::CrispClick,
                ..base
            },
            Self::ImageCard => ToastConfig {
                layout: ToastLayout::CompactCard,
                min_width: 320,
                max_width: 460,
                corner_radius: 16,
                padding_x: 18,
                padding_y: 13,
                bg_kind: if base.bg_image.is_some() { ToastBgKind::CustomImage } else { ToastBgKind::Gradient },
                bg_color: [28, 22, 46],
                bg_color_2: [18, 34, 58],
                gradient_angle: 135,
                bg_opacity: 0.94,
                bg_image_dim: 0.52,
                bg_image_blur: 2.0,
                blur: false,
                border_width: 1,
                border_opacity: 0.24,
                specular_top: true,
                accent_bar: ToastAccentBar::BottomProgress,
                accent_color: [145, 110, 255],
                logo_source: ToastLogoSource::AppIcon,
                logo_shape: ToastLogoShape::Circle,
                logo_side: ToastLogoSide::Left,
                logo_size: 24,
                animation: ToastAnimation::Pop,
                show_progress_bar: true,
                sound_success: ToastSoundKind::SoftPop,
                ..base
            },
            Self::CyberDark => ToastConfig {
                layout: ToastLayout::CompactCard,
                min_width: 300,
                max_width: 450,
                corner_radius: 4,
                padding_x: 16,
                padding_y: 11,
                bg_kind: ToastBgKind::Gradient,
                bg_color: [10, 14, 22],
                bg_color_2: [18, 25, 38],
                gradient_angle: 120,
                bg_opacity: 0.97,
                blur: false,
                border_width: 2,
                border_color: [40, 215, 229],
                border_opacity: 0.72,
                specular_top: false,
                accent_bar: ToastAccentBar::Top,
                accent_color: [40, 215, 229],
                brand_color: [40, 215, 229],
                logo_source: ToastLogoSource::AppIcon,
                logo_shape: ToastLogoShape::Square,
                logo_side: ToastLogoSide::Left,
                logo_size: 22,
                animation: ToastAnimation::Bounce,
                enter_ms: 260,
                show_progress_bar: true,
                sound_success: ToastSoundKind::SciFiPing,
                ..base
            },
        }
        .clamped();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastLayout {
    #[default]
    CompactCard,
    BannerLeft,
    MinimalSingleLine,
}

impl ToastLayout {
    pub const ALL: [Self; 3] = [Self::CompactCard, Self::BannerLeft, Self::MinimalSingleLine];

    pub fn label(self) -> &'static str {
        match self {
            Self::CompactCard => tr!("Tarjeta compacta", "Compact Card"),
            Self::BannerLeft => tr!("Banner lateral", "Banner Left"),
            Self::MinimalSingleLine => tr!("Una línea", "Single Line"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastPosition {
    TopLeft,
    TopCenter,
    #[default]
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl ToastPosition {
    pub const ALL: [Self; 6] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => tr!("Arriba izquierda", "Top Left"),
            Self::TopCenter => tr!("Arriba centro", "Top Center"),
            Self::TopRight => tr!("Arriba derecha", "Top Right"),
            Self::BottomLeft => tr!("Abajo izquierda", "Bottom Left"),
            Self::BottomCenter => tr!("Abajo centro", "Bottom Center"),
            Self::BottomRight => tr!("Abajo derecha", "Bottom Right"),
        }
    }

    pub fn from_corner(corner: ToastCorner) -> Self {
        match corner {
            ToastCorner::TopLeft => Self::TopLeft,
            ToastCorner::TopRight => Self::TopRight,
            ToastCorner::BottomLeft => Self::BottomLeft,
            ToastCorner::BottomRight => Self::BottomRight,
        }
    }

    pub fn nearest_corner(self) -> ToastCorner {
        match self {
            Self::TopLeft => ToastCorner::TopLeft,
            Self::TopCenter | Self::TopRight => ToastCorner::TopRight,
            Self::BottomLeft => ToastCorner::BottomLeft,
            Self::BottomCenter | Self::BottomRight => ToastCorner::BottomRight,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastMonitor {
    #[default]
    FollowCursor,
    Primary,
}

impl ToastMonitor {
    pub const ALL: [Self; 2] = [Self::FollowCursor, Self::Primary];

    pub fn label(self) -> &'static str {
        match self {
            Self::FollowCursor => tr!("Seguir al cursor", "Follow Cursor"),
            Self::Primary => tr!("Monitor principal", "Primary Monitor"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastBgKind {
    #[default]
    Solid,
    Gradient,
    CustomImage,
    MatchAppTheme,
}

impl ToastBgKind {
    pub const ALL: [Self; 4] = [Self::Solid, Self::Gradient, Self::CustomImage, Self::MatchAppTheme];

    pub fn label(self) -> &'static str {
        match self {
            Self::Solid => tr!("Color sólido", "Solid Color"),
            Self::Gradient => tr!("Degradado", "Gradient"),
            Self::CustomImage => tr!("Imagen personalizada", "Custom Image"),
            Self::MatchAppTheme => tr!("Seguir tema de la app", "Match App Theme"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastAccentBar {
    #[default]
    None,
    Left,
    Top,
    BottomProgress,
}

impl ToastAccentBar {
    pub const ALL: [Self; 4] = [Self::None, Self::Left, Self::Top, Self::BottomProgress];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => tr!("Ninguna", "None"),
            Self::Left => tr!("Barra izquierda", "Left Strip"),
            Self::Top => tr!("Barra superior", "Top Strip"),
            Self::BottomProgress => tr!("Barra inferior", "Bottom Progress"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastLogoSource {
    #[default]
    AppIcon,
    CustomImage,
    Monogram,
    None,
}

impl ToastLogoSource {
    pub const ALL: [Self; 4] = [Self::AppIcon, Self::CustomImage, Self::Monogram, Self::None];

    pub fn label(self) -> &'static str {
        match self {
            Self::AppIcon => tr!("Icono de la app", "App Icon"),
            Self::CustomImage => tr!("Imagen personalizada", "Custom Image"),
            Self::Monogram => tr!("Monograma (1-2 letras)", "Monogram (1-2 chars)"),
            Self::None => tr!("Sin logo", "No Logo"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastLogoShape {
    #[default]
    Circle,
    Rounded,
    Square,
    Original,
}

impl ToastLogoShape {
    pub const ALL: [Self; 4] = [Self::Circle, Self::Rounded, Self::Square, Self::Original];

    pub fn label(self) -> &'static str {
        match self {
            Self::Circle => tr!("Círculo", "Circle"),
            Self::Rounded => tr!("Redondeado", "Rounded"),
            Self::Square => tr!("Cuadrado", "Square"),
            Self::Original => tr!("Original", "Original"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastLogoSide {
    #[default]
    Left,
    Right,
}

impl ToastLogoSide {
    pub const ALL: [Self; 2] = [Self::Left, Self::Right];

    pub fn label(self) -> &'static str {
        match self {
            Self::Left => tr!("Izquierda", "Left"),
            Self::Right => tr!("Derecha", "Right"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastAnimation {
    None,
    Fade,
    #[default]
    Slide,
    Pop,
    Bounce,
}

impl ToastAnimation {
    pub const ALL: [Self; 5] = [Self::None, Self::Fade, Self::Slide, Self::Pop, Self::Bounce];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => tr!("Ninguna", "None"),
            Self::Fade => tr!("Desvanecer", "Fade"),
            Self::Slide => tr!("Deslizar", "Slide"),
            Self::Pop => "Pop",
            Self::Bounce => tr!("Rebote", "Bounce"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastSoundKind {
    #[default]
    Off,
    GlassDing,
    SoftPop,
    Chime,
    SciFiPing,
    CrispClick,
    WindowsSystem,
    CustomFile,
}

impl ToastSoundKind {
    pub const ALL: [Self; 8] = [
        Self::Off,
        Self::GlassDing,
        Self::SoftPop,
        Self::Chime,
        Self::SciFiPing,
        Self::CrispClick,
        Self::WindowsSystem,
        Self::CustomFile,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => tr!("Silencio", "Off"),
            Self::GlassDing => "Glass Ding",
            Self::SoftPop => "Soft Pop",
            Self::Chime => "Chime",
            Self::SciFiPing => "Sci-Fi Ping",
            Self::CrispClick => "Crisp Click",
            Self::WindowsSystem => tr!("Sonido de Windows", "Windows System"),
            Self::CustomFile => tr!("Archivo de audio…", "Custom Audio File…"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ToastFontWeight {
    Regular,
    #[default]
    SemiBold,
    Bold,
}

impl ToastFontWeight {
    pub const ALL: [Self; 3] = [Self::Regular, Self::SemiBold, Self::Bold];

    pub fn label(self) -> &'static str {
        match self {
            Self::Regular => tr!("Normal", "Regular"),
            Self::SemiBold => "SemiBold",
            Self::Bold => tr!("Negrita", "Bold"),
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ToastConfig {
    pub enabled: bool,
    pub on_replay: bool,
    pub on_screenshot: bool,
    pub on_recording: bool,
    pub on_error: bool,
    pub exclude_from_capture: bool,

    pub layout: ToastLayout,
    pub position: ToastPosition,
    pub monitor: ToastMonitor,
    pub margin_x: i32,
    pub margin_y: i32,
    pub min_width: u32,
    pub max_width: u32,
    pub scale: f32,
    pub corner_radius: u8,
    pub padding_x: u8,
    pub padding_y: u8,

    pub bg_kind: ToastBgKind,
    pub bg_color: [u8; 3],
    pub bg_color_2: [u8; 3],
    pub gradient_angle: u16,
    pub bg_opacity: f32,
    pub blur: bool,
    pub bg_image: Option<PathBuf>,
    pub bg_image_mode: BackgroundMode,
    pub bg_image_dim: f32,
    pub bg_image_blur: f32,
    pub border_width: u8,
    pub border_color: [u8; 3],
    pub border_opacity: f32,
    pub error_border_color: [u8; 3],
    pub specular_top: bool,
    pub accent_bar: ToastAccentBar,
    pub accent_color: [u8; 3],
    pub error_accent_color: [u8; 3],

    pub logo_source: ToastLogoSource,
    pub logo_image: Option<PathBuf>,
    pub logo_monogram: String,
    pub logo_shape: ToastLogoShape,
    pub logo_side: ToastLogoSide,
    pub logo_size: u8,

    pub font_family: String,
    pub font_file: Option<PathBuf>,
    pub brand_size: u8,
    pub title_size: u8,
    pub detail_size: u8,
    pub title_weight: ToastFontWeight,
    pub italic_detail: bool,
    pub brand_color: [u8; 3],
    pub title_color: [u8; 3],
    pub detail_color: [u8; 3],
    pub time_color: [u8; 3],
    pub error_title_color: [u8; 3],

    pub show_brand: bool,
    pub brand_text: String,
    pub show_time: bool,
    pub time_template: String,
    pub show_detail: bool,
    pub title_replay_template: String,
    pub detail_replay_template: String,

    pub animation: ToastAnimation,
    pub enter_ms: u32,
    pub duration_ms: u32,
    pub exit_ms: u32,
    pub show_progress_bar: bool,

    pub sound_success: ToastSoundKind,
    pub sound_success_file: Option<PathBuf>,
    pub sound_error: ToastSoundKind,
    pub sound_error_file: Option<PathBuf>,
    pub sound_volume: f32,
}

impl Default for ToastConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            on_replay: true,
            on_screenshot: true,
            on_recording: true,
            on_error: true,
            exclude_from_capture: true,

            layout: ToastLayout::CompactCard,
            position: ToastPosition::TopRight,
            monitor: ToastMonitor::FollowCursor,
            margin_x: 20,
            margin_y: 20,
            min_width: 290,
            max_width: 440,
            scale: 1.0,
            corner_radius: 12,
            padding_x: 16,
            padding_y: 11,

            bg_kind: ToastBgKind::Solid,
            bg_color: [18, 17, 29],
            bg_color_2: [30, 26, 48],
            gradient_angle: 135,
            bg_opacity: 0.90,
            blur: true,
            bg_image: None,
            bg_image_mode: BackgroundMode::Fill,
            bg_image_dim: 0.45,
            bg_image_blur: 0.0,
            border_width: 1,
            border_color: [255, 255, 255],
            border_opacity: 0.16,
            error_border_color: [227, 59, 87],
            specular_top: true,
            accent_bar: ToastAccentBar::None,
            accent_color: [79, 139, 255],
            error_accent_color: [227, 59, 87],

            logo_source: ToastLogoSource::AppIcon,
            logo_image: None,
            logo_monogram: "OL".to_owned(),
            logo_shape: ToastLogoShape::Circle,
            logo_side: ToastLogoSide::Left,
            logo_size: 20,

            font_family: "Segoe UI".to_owned(),
            font_file: None,
            brand_size: 12,
            title_size: 13,
            detail_size: 12,
            title_weight: ToastFontWeight::SemiBold,
            italic_detail: false,
            brand_color: [170, 166, 190],
            title_color: [248, 250, 254],
            detail_color: [176, 180, 196],
            time_color: [154, 158, 174],
            error_title_color: [255, 146, 162],

            show_brand: true,
            brand_text: "OBS LITE".to_owned(),
            show_time: true,
            time_template: "{now}".to_owned(),
            show_detail: true,
            title_replay_template: String::new(),
            detail_replay_template: "{file}".to_owned(),

            animation: ToastAnimation::Slide,
            enter_ms: 200,
            duration_ms: 2500,
            exit_ms: 220,
            show_progress_bar: false,

            sound_success: ToastSoundKind::Off,
            sound_success_file: None,
            sound_error: ToastSoundKind::Off,
            sound_error_file: None,
            sound_volume: 0.65,
        }
    }
}

impl ToastConfig {
    pub fn clamped(mut self) -> Self {
        let clamp_f = |v: f32, lo: f32, hi: f32, fallback: f32| {
            if v.is_finite() { v.clamp(lo, hi) } else { fallback }
        };
        self.margin_x = self.margin_x.clamp(0, 200);
        self.margin_y = self.margin_y.clamp(0, 200);
        self.min_width = self.min_width.clamp(220, 520);
        self.max_width = self.max_width.clamp(self.min_width.max(260), 640);
        self.scale = clamp_f(self.scale, 0.75, 1.50, 1.0);
        self.corner_radius = self.corner_radius.min(28);
        self.padding_x = self.padding_x.clamp(8, 28);
        self.padding_y = self.padding_y.clamp(6, 22);

        self.gradient_angle = self.gradient_angle.min(360);
        self.bg_opacity = clamp_f(self.bg_opacity, 0.15, 1.0, 0.90);
        self.bg_image_dim = clamp_f(self.bg_image_dim, 0.0, 0.95, 0.45);
        self.bg_image_blur = clamp_f(self.bg_image_blur, 0.0, 16.0, 0.0);
        self.border_width = self.border_width.min(4);
        self.border_opacity = clamp_f(self.border_opacity, 0.0, 1.0, 0.16);

        self.logo_monogram = self.logo_monogram.trim().chars().take(2).collect();
        if self.logo_monogram.is_empty() {
            self.logo_monogram = "OL".to_owned();
        }
        self.logo_size = self.logo_size.clamp(16, 48);

        if self.font_family.trim().is_empty() {
            self.font_family = "Segoe UI".to_owned();
        }
        self.brand_size = self.brand_size.clamp(9, 22);
        self.title_size = self.title_size.clamp(10, 26);
        self.detail_size = self.detail_size.clamp(9, 22);

        self.enter_ms = self.enter_ms.clamp(80, 600);
        self.duration_ms = self.duration_ms.clamp(500, 10_000);
        self.exit_ms = self.exit_ms.clamp(80, 600);
        self.sound_volume = clamp_f(self.sound_volume, 0.0, 1.0, 0.65);

        for opt in [&mut self.bg_image, &mut self.logo_image, &mut self.font_file, &mut self.sound_success_file, &mut self.sound_error_file] {
            if opt.as_ref().is_some_and(|p| p.as_os_str().is_empty() || !p.is_absolute()) {
                *opt = None;
            }
        }
        self
    }

    pub fn to_pretty_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let parsed: Self = serde_json::from_str(json.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
        Ok(parsed.clamped())
    }
}

pub fn expand_toast_template(
    template: &str,
    now_label: &str,
    clock_hhmm: &str,
    file: &str,
    duration: &str,
    size: &str,
    folder: &str,
) -> String {
    template
        .replace("{now}", now_label)
        .replace("{clock}", clock_hhmm)
        .replace("{file}", file)
        .replace("{duration}", duration)
        .replace("{size}", size)
        .replace("{folder}", folder)
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct ToastRequest {
    pub title: String,
    pub detail: String,
    pub time_label: String,
    pub is_error: bool,
    pub config: ToastConfig,
    pub app_theme: ThemePreset,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum BackgroundMode {
    #[default]
    Fill,
    Fit,
    Stretch,
}

impl BackgroundMode {
    pub const ALL: [Self; 3] = [Self::Fill, Self::Fit, Self::Stretch];

    pub fn label(self) -> &'static str {
        match self {
            Self::Fill => tr!("Rellenar (Cover)", "Fill (Cover)"),
            Self::Fit => tr!("Ajustar (Fit)", "Fit"),
            Self::Stretch => tr!("Estirar (Stretch)", "Stretch"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum EncoderPreference {
    #[default]
    Auto,
    IntelQsv,
    Nvenc,
    AmdAmf,
    Software,
}

impl EncoderPreference {
    pub const ALL: [Self; 5] = [Self::Auto, Self::IntelQsv, Self::Nvenc, Self::AmdAmf, Self::Software];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => tr!("Automático", "Auto"),
            Self::IntelQsv => "Intel QuickSync",
            Self::Nvenc => "NVIDIA NVENC",
            Self::AmdAmf => "AMD AMF",
            Self::Software => tr!("Software (CPU)", "Software (CPU)"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum RateControl {
    #[default]
    Vbr,
    Cbr,
    Cqp,
}

impl RateControl {
    pub const ALL: [Self; 3] = [Self::Vbr, Self::Cbr, Self::Cqp];

    pub fn label(self) -> &'static str {
        match self {
            Self::Vbr => "VBR",
            Self::Cbr => "CBR",
            Self::Cqp => "CQP (Quality)",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ThemePreset {
    #[default]
    ObsidianFrost,
    TwilightGlass,
    NordicSlate,
    MatchaCarbon,
    EspressoAmber,
    ClassicYamiGlass,
}

impl ThemePreset {
    pub const ALL: [Self; 6] = [
        Self::ObsidianFrost,
        Self::TwilightGlass,
        Self::NordicSlate,
        Self::MatchaCarbon,
        Self::EspressoAmber,
        Self::ClassicYamiGlass,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::ObsidianFrost => "Obsidian Frost",
            Self::TwilightGlass => "Twilight Glass",
            Self::NordicSlate => "Nordic Slate",
            Self::MatchaCarbon => "Matcha Carbon",
            Self::EspressoAmber => "Espresso Amber",
            Self::ClassicYamiGlass => "Classic Yami Glass",
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum EncoderPreset {
    #[default]
    LowLatency,
    Balanced,
    Quality,
}

impl EncoderPreset {
    pub const ALL: [Self; 3] = [Self::LowLatency, Self::Balanced, Self::Quality];

    pub fn label(self) -> &'static str {
        match self {
            Self::LowLatency => tr!("Baja latencia", "Low Latency"),
            Self::Balanced => tr!("Equilibrado", "Balanced"),
            Self::Quality => tr!("Calidad", "Quality"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ProcessPriority {
    #[default]
    Normal,
    AboveNormal,
    High,
}

impl ProcessPriority {
    pub const ALL: [Self; 3] = [Self::Normal, Self::AboveNormal, Self::High];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => tr!("Normal", "Normal"),
            Self::AboveNormal => tr!("Por encima de lo normal", "Above Normal"),
            Self::High => tr!("Alta", "High"),
        }
    }
}

pub const AUDIO_BITRATES_KBPS: [u32; 5] = [128, 160, 192, 256, 320];

/// Ready-to-use hardware-tiered presets for Replay Buffer, Video, and Performance tuning.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ReplayProfile {
    Weak,
    LowerMid,
    Balanced,
    High,
    Ultra,
    #[default]
    Custom,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReplayProfileSpec {
    resolution: Resolution,
    fps: u32,
    video_bitrate_kbps: u32,
    rate_control: RateControl,
    keyframe_interval_secs: u32,
    encoder_preset: EncoderPreset,
    audio_bitrate_kbps: u32,
    replay_seconds: u32,
    replay_max_ram_mb: u32,
    preview_fps: u32,
    auto_disable_preview_in_tray: bool,
    process_priority: ProcessPriority,
}

impl ReplayProfileSpec {
    fn matches(self, c: &Config) -> bool {
        c.resolution == self.resolution
            && c.fps == self.fps
            && c.video_bitrate_kbps == self.video_bitrate_kbps
            && c.rate_control == self.rate_control
            && c.keyframe_interval_secs == self.keyframe_interval_secs
            && c.encoder_preset == self.encoder_preset
            && c.audio_bitrate_kbps == self.audio_bitrate_kbps
            && c.replay_seconds == self.replay_seconds
            && c.replay_max_ram_mb == self.replay_max_ram_mb
            && c.preview_fps == self.preview_fps
            && c.auto_disable_preview_in_tray == self.auto_disable_preview_in_tray
            && c.process_priority == self.process_priority
    }
}

impl ReplayProfile {
    pub const PRESETS: [Self; 5] = [Self::Weak, Self::LowerMid, Self::Balanced, Self::High, Self::Ultra];

    pub fn label(self) -> &'static str {
        match self {
            Self::Weak => tr!("Equipo básico (540p30)", "Low-end (540p30)"),
            Self::LowerMid => tr!("Medio-bajo (720p45)", "Lower-Mid (720p45)"),
            Self::Balanced => tr!("Medio (1080p60)", "Mid-Range (1080p60)"),
            Self::High => tr!("Medio-alto (1080p60 HQ)", "Near High (1080p60 HQ)"),
            Self::Ultra => tr!("Potente (1440p60)", "High-End (1440p60)"),
            Self::Custom => tr!("Personalizado", "Custom"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Weak => tr!(
                "Celeron / Pentium / i3 antiguo, iGPU básica, 4–8 GB RAM (540p · 30 fps · 2,200 Kbps · 20s)",
                "Celeron / Pentium / older i3, entry iGPU, 4-8 GB RAM (540p · 30 fps · 2,200 Kbps · 20s)"
            ),
            Self::LowerMid => tr!(
                "Base Core i5-7200U + Intel HD 620, 8 GB RAM (720p · 45 fps · 4,000 Kbps · 30s)",
                "Core i5-7200U + Intel HD 620 baseline, 8 GB RAM (720p · 45 fps · 4,000 Kbps · 30s)"
            ),
            Self::Balanced => tr!(
                "i5-10300H / Ryzen 5 + GTX 1650 / RX 570, 16 GB RAM (1080p · 60 fps · 10,000 Kbps · 45s)",
                "i5-10300H / Ryzen 5 + GTX 1650 / RX 570, 16 GB RAM (1080p · 60 fps · 10,000 Kbps · 45s)"
            ),
            Self::High => tr!(
                "i5-12400F / Ryzen 5 5600 + RTX 3060 / RX 6600 XT, 16-32 GB RAM (1080p · 60 fps · 16,000 Kbps · 60s)",
                "i5-12400F / Ryzen 5 5600 + RTX 3060 / RX 6600 XT, 16-32 GB RAM (1080p · 60 fps · 16,000 Kbps · 60s)"
            ),
            Self::Ultra => tr!(
                "i7-13700K / Ryzen 7 + RTX 4070+, 32 GB+ RAM (1440p · 60 fps · 24,000 Kbps · 120s)",
                "i7-13700K / Ryzen 7 + RTX 4070+, 32 GB+ RAM (1440p · 60 fps · 24,000 Kbps · 120s)"
            ),
            Self::Custom => tr!(
                "Ajustes modificados manualmente.",
                "Settings customized manually."
            ),
        }
    }

    fn spec(self) -> Option<ReplayProfileSpec> {
        match self {
            Self::Weak => Some(ReplayProfileSpec {
                resolution: Resolution::P540,
                fps: 30,
                video_bitrate_kbps: 2_200,
                rate_control: RateControl::Vbr,
                keyframe_interval_secs: 2,
                encoder_preset: EncoderPreset::LowLatency,
                audio_bitrate_kbps: 128,
                replay_seconds: 20,
                replay_max_ram_mb: 128,
                preview_fps: 2,
                auto_disable_preview_in_tray: true,
                process_priority: ProcessPriority::Normal,
            }),
            Self::LowerMid => Some(ReplayProfileSpec {
                resolution: Resolution::P720,
                fps: 45,
                video_bitrate_kbps: 4_000,
                rate_control: RateControl::Vbr,
                keyframe_interval_secs: 2,
                encoder_preset: EncoderPreset::LowLatency,
                audio_bitrate_kbps: 160,
                replay_seconds: 30,
                replay_max_ram_mb: 192,
                preview_fps: 5,
                auto_disable_preview_in_tray: true,
                process_priority: ProcessPriority::Normal,
            }),
            Self::Balanced => Some(ReplayProfileSpec {
                resolution: Resolution::P1080,
                fps: 60,
                video_bitrate_kbps: 10_000,
                rate_control: RateControl::Vbr,
                keyframe_interval_secs: 2,
                encoder_preset: EncoderPreset::LowLatency,
                audio_bitrate_kbps: 192,
                replay_seconds: 45,
                replay_max_ram_mb: 384,
                preview_fps: 15,
                auto_disable_preview_in_tray: true,
                process_priority: ProcessPriority::Normal,
            }),
            Self::High => Some(ReplayProfileSpec {
                resolution: Resolution::P1080,
                fps: 60,
                video_bitrate_kbps: 16_000,
                rate_control: RateControl::Vbr,
                keyframe_interval_secs: 2,
                encoder_preset: EncoderPreset::Balanced,
                audio_bitrate_kbps: 192,
                replay_seconds: 60,
                replay_max_ram_mb: 640,
                preview_fps: 30,
                auto_disable_preview_in_tray: true,
                process_priority: ProcessPriority::AboveNormal,
            }),
            Self::Ultra => Some(ReplayProfileSpec {
                resolution: Resolution::P1440,
                fps: 60,
                video_bitrate_kbps: 24_000,
                rate_control: RateControl::Vbr,
                keyframe_interval_secs: 2,
                encoder_preset: EncoderPreset::Balanced,
                audio_bitrate_kbps: 192,
                replay_seconds: 120,
                replay_max_ram_mb: 1_024,
                preview_fps: 30,
                auto_disable_preview_in_tray: true,
                process_priority: ProcessPriority::AboveNormal,
            }),
            Self::Custom => None,
        }
    }

    pub fn apply_to(self, c: &mut Config) {
        let Some(spec) = self.spec() else { return };
        c.resolution = spec.resolution;
        c.fps = spec.fps;
        c.video_bitrate_kbps = spec.video_bitrate_kbps;
        c.rate_control = spec.rate_control;
        c.keyframe_interval_secs = spec.keyframe_interval_secs;
        c.encoder_preset = spec.encoder_preset;
        c.audio_bitrate_kbps = spec.audio_bitrate_kbps;
        c.replay_seconds = spec.replay_seconds;
        c.replay_max_ram_mb = spec.replay_max_ram_mb;
        c.preview_fps = spec.preview_fps;
        c.auto_disable_preview_in_tray = spec.auto_disable_preview_in_tray;
        c.process_priority = spec.process_priority;
    }

    pub fn detect(c: &Config) -> Self {
        Self::PRESETS.into_iter().find(|p| p.spec().is_some_and(|s| s.matches(c))).unwrap_or(Self::Custom)
    }
}

pub fn sanitize_replay_prefix(prefix: &str) -> String {
    let cleaned: String = prefix
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "Replay_".to_owned();
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        format!("{trimmed}_")
    } else {
        trimmed.to_owned()
    }
}

pub fn estimate_replay_ram_mb(video_bps: u32, audio_bps: u32, seconds: u32) -> f64 {
    (u64::from(video_bps) + u64::from(audio_bps)) as f64 / 8.0 * f64::from(seconds) / (1024.0 * 1024.0)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `None` follows the Windows display language.
    pub language: Option<Language>,
    /// Keep the obs-lite window out of every capture, including its own preview.
    pub hide_from_capture: bool,
    /// Minimizing hides the window; the tray icon brings it back.
    pub minimize_to_tray: bool,
    /// A desktop notification when a recording, a replay or a screenshot has been saved, or failed.
    pub notifications: bool,
    /// Show the capture in the preview; off, no preview pictures are made, as when minimized.
    pub preview: bool,
    /// Preview pictures a second: more is smoother and uses more CPU. Recordings are not affected.
    pub preview_fps: u32,
    /// Ask GitHub for a newer release at start-up.
    pub check_updates: bool,
    /// Release whose start-up dialog the user asked not to see again.
    pub skipped_version: Option<String>,
    pub output_dir: PathBuf,
    pub fps: u32,
    pub resolution: Resolution,
    /// Stretch a source narrower than 16:9 to the 16:9 frame at its height, so it fills the
    /// frame instead of leaving black bars at its sides. One global value: it stays on when
    /// the source changes.
    pub stretch_16_9: bool,
    pub quality: Quality,
    pub cursor: bool,
    pub system_audio: bool,
    pub system_volume: f32,
    pub system_muted: bool,
    pub mic: bool,
    pub mic_volume: f32,
    pub mic_muted: bool,
    /// RNNoise noise suppression on the microphone.
    pub mic_denoise: bool,
    /// Executable whose audio is captured on its own (Application Audio Capture).
    pub app_audio: Option<String>,
    pub app_volume: f32,
    pub app_muted: bool,
    /// Besides the mix, each audio source on its own track, for editing.
    pub separate_audio_tracks: bool,
    /// WASAPI endpoint IDs; `None` follows the Windows default device.
    pub system_device: Option<String>,
    pub mic_device: Option<String>,
    pub source_label: Option<String>,
    /// Record only this part of the source.
    pub region: Option<Region>,
    /// The region of `source_label` while that source is not there: another one is selected, which
    /// it does not belong to, but it is wanted again with its own.
    pub absent_region: Option<Region>,
    /// Webcam overlaid on the recording.
    pub camera: Option<CameraConfig>,
    pub hotkeys: Hotkeys,
    /// Seconds the replay buffer keeps.
    pub replay_seconds: u32,
    /// Maximum RAM budget for the replay buffer in megabytes.
    pub replay_max_ram_mb: u32,
    /// Separate output folder for saved replays; `None` uses `output_dir`.
    pub replay_dir: Option<PathBuf>,
    /// Filename prefix for saved replays (e.g. `Replay_`).
    pub replay_prefix: String,
    /// Show the lightweight Win32 GDI toast when a replay is saved or fails.
    pub replay_toast_enabled: bool,
    /// Enable light blur behind the replay toast (turn off for a solid dark popup).
    pub replay_toast_blur: bool,
    /// Screen corner where the replay toast appears.
    pub replay_toast_corner: ToastCorner,
    /// Auto-hide time for the replay toast, in milliseconds.
    pub replay_toast_duration_ms: u32,
    /// Full custom Win32 Pop-up styling, layout, font, animation, and audio settings.
    #[serde(default)]
    pub toast: ToastConfig,
    /// Optional quick-save duration in seconds (`0` saves the full buffer).
    pub replay_quick_save_seconds: u32,
    /// Minimum free disk space (MB) required before saving a replay (`0` disables check).
    pub replay_low_disk_guard_mb: u32,
    /// Clip files starred as favorites in the Clips library.
    pub favorite_clips: Vec<PathBuf>,
    /// Launch Obs Lite minimized to the tray when Windows starts.
    pub start_with_windows: bool,
    /// Automatically start the replay buffer after launch.
    pub auto_start_replay: bool,
    /// Visual spatial glass theme preset.
    #[serde(default)]
    pub theme: ThemePreset,
    /// Enable frosted background blur behind glass panels when a custom background is active.
    #[serde(default = "default_true")]
    pub glass_blur: bool,
    /// Optional custom background image path for the main UI.
    pub background_image: Option<PathBuf>,
    /// Dark overlay opacity over the custom background image (0.0 ..= 1.0).
    pub background_dim: f32,
    /// Scaling mode for the custom background image.
    pub background_mode: BackgroundMode,
    /// Preferred H.264 encoder backend (Windows Media Foundation).
    pub encoder_preference: EncoderPreference,
    /// Custom video bitrate in Kbps; 0 uses the automatic Quality preset bitrate.
    pub video_bitrate_kbps: u32,
    /// Rate control mode for the H.264 encoder.
    pub rate_control: RateControl,
    /// Keyframe (GOP) interval in seconds.
    pub keyframe_interval_secs: u32,
    /// Encoder latency / speed vs quality preset.
    pub encoder_preset: EncoderPreset,
    /// Audio encoder bitrate in kbps (128 / 160 / 192 / 256 / 320).
    pub audio_bitrate_kbps: u32,
    /// OS process scheduling priority.
    pub process_priority: ProcessPriority,
    /// Disable preview readbacks while minimized or hidden in tray.
    pub auto_disable_preview_in_tray: bool,
    /// Write encoder diagnostics and errors to `encoder.log`.
    pub encoder_log: bool,
    /// Saved when Obs Lite closes, so the window opens again where it was.
    pub window: Option<WindowPlace>,
    /// The recordings started and not known to be finished, the newest last: repaired at start-up in
    /// case obs-lite stopped while writing them.
    pub unfinished: Vec<Unfinished>,
    /// The one that Obs Lite up to 0.9.13 kept.
    #[serde(skip_serializing)]
    last_recording: Option<PathBuf>,
    /// `unfinished` as this obs-lite last read or wrote it (see `save_to`).
    #[serde(skip)]
    unfinished_on_disk: Vec<Unfinished>,
    /// Why the settings file could not be read or kept aside at start (locked by another
    /// program, access denied): these are the defaults, and saving them would replace it.
    #[serde(skip)]
    unreadable: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: None,
            hide_from_capture: true,
            minimize_to_tray: false,
            notifications: false,
            preview: true,
            preview_fps: 5,
            check_updates: false,
            skipped_version: None,
            output_dir: dirs::video_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")),
            fps: 60,
            resolution: Resolution::Native,
            stretch_16_9: false,
            quality: Quality::Medium,
            cursor: true,
            system_audio: true,
            system_volume: 1.0,
            system_muted: false,
            mic: false,
            mic_volume: 1.0,
            mic_muted: false,
            mic_denoise: false,
            app_audio: None,
            app_volume: 1.0,
            app_muted: false,
            separate_audio_tracks: false,
            system_device: None,
            mic_device: None,
            source_label: None,
            region: None,
            absent_region: None,
            camera: None,
            hotkeys: Hotkeys::default(),
            replay_seconds: 20,
            replay_max_ram_mb: 512,
            replay_dir: None,
            replay_prefix: "Replay_".to_owned(),
            replay_toast_enabled: true,
            replay_toast_blur: true,
            replay_toast_corner: ToastCorner::TopRight,
            replay_toast_duration_ms: 2500,
            toast: ToastConfig::default(),
            replay_quick_save_seconds: 0,
            replay_low_disk_guard_mb: 1024,
            favorite_clips: Vec::new(),
            start_with_windows: false,
            auto_start_replay: false,
            theme: ThemePreset::ObsidianFrost,
            glass_blur: true,
            background_image: None,
            background_dim: 0.72,
            background_mode: BackgroundMode::Fill,
            encoder_preference: EncoderPreference::Auto,
            video_bitrate_kbps: 0,
            rate_control: RateControl::Vbr,
            keyframe_interval_secs: 2,
            encoder_preset: EncoderPreset::LowLatency,
            audio_bitrate_kbps: 192,
            process_priority: ProcessPriority::Normal,
            auto_disable_preview_in_tray: true,
            encoder_log: false,
            window: None,
            unfinished: Vec::new(),
            last_recording: None,
            unfinished_on_disk: Vec::new(),
            unreadable: None,
        }
    }
}

/// Where the settings are, decided once at start: a `settings.json` next to obs-lite makes it
/// portable, its settings kept with it; otherwise the user's config folder.
pub fn path() -> Option<&'static Path> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        // Tests never touch the user's settings.
        if cfg!(test) {
            return Some(std::env::temp_dir().join(format!("obs-lite-test-{}", std::process::id())).join("settings.json"));
        }
        std::env::current_exe().ok().and_then(|exe| portable(&exe)).or_else(usual_path)
    })
    .as_deref()
}

/// The settings file in the user's config folder.
fn usual_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("obs-lite").join("settings.json"))
}

/// The `settings.json` next to the executable `exe`, if there is one.
fn portable(exe: &Path) -> Option<PathBuf> {
    let path = exe.with_file_name("settings.json");
    path.is_file().then_some(path)
}

/// Where *Export Settings* first opens: the folder of a portable copy, where a `settings.json`
/// makes it keep its settings there. `None` for an installed copy and on Linux (the Flatpak's
/// folder is read-only), which leave it to the system.
pub fn export_folder() -> Option<PathBuf> {
    if cfg!(windows) && !crate::update::installed() {
        std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

impl Config {
    pub fn load() -> Self {
        let Some(path) = path() else { return Self::default() };
        let mut config = Self::load_from(path);
        // A sync tool or an antivirus may hold the file for a moment, at logon for example.
        for _ in 0..2 {
            if config.unreadable.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            config = Self::load_from(path);
        }
        config
    }

    /// Why the settings file could not be read or kept aside at start: the defaults are in
    /// use and are not saved over it.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    /// Writes the settings in use to `target`, for a backup or another copy of Obs Lite (as the
    /// `settings.json` next to a portable `obs-lite.exe`). A recording to repair stays with this
    /// copy, unless `target` is its own settings file.
    pub fn export_to(&mut self, target: &Path) -> std::io::Result<()> {
        self.export_with_settings(target, path())
    }

    fn export_with_settings(&mut self, target: &Path, settings: Option<&Path>) -> std::io::Result<()> {
        // A path alias (or a different spelling on Windows) may still reach the settings
        // in use. Exporting a recovery-free copy over that file would lose the repair path.
        if let Some(settings) = settings
            && (settings == target || matches!((fs::canonicalize(settings), fs::canonicalize(target)), (Ok(a), Ok(b)) if a == b))
        {
            return self.save_to(settings);
        }
        let json = serde_json::to_string_pretty(&Self { unfinished: Vec::new(), ..self.clone() }).map_err(std::io::Error::other)?;
        write_replacing(target, json.as_bytes())
    }

    fn load_from(path: &Path) -> Self {
        let read = fs::read(path).map(|bytes| String::from_utf8(bytes).ok().and_then(|s| Self::parse(&s)));
        let mut config = match read {
            Ok(Some(config)) => config.within_range(),
            // Not a settings file any more (a hand edit gone wrong, another encoding): kept aside
            // rather than replaced by the defaults at the next save.
            Ok(None) => match fs::rename(path, path.with_extension("json.bad")) {
                Ok(()) => Self::default(),
                // Without the backup, saving defaults would destroy the only copy.
                Err(e) => Self { unreadable: Some(e.to_string()), ..Self::default() },
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => Self { unreadable: Some(e.to_string()), ..Self::default() },
        };
        config.unfinished_on_disk = config.unfinished.clone();
        config
    }

    /// Settings edited by hand brought within limits: a replay buffer of a day would fill
    /// the memory, and a relative folder would put recordings wherever obs-lite was started from.
    fn within_range(mut self) -> Self {
        self.hotkeys.move_seconds_up();
        self.replay_seconds = self.replay_seconds.clamp(10, 900);
        self.replay_max_ram_mb = self.replay_max_ram_mb.clamp(64, 8192);
        self.replay_prefix = sanitize_replay_prefix(&self.replay_prefix);
        self.toast = self.toast.clone().clamped();
        self.replay_toast_enabled = self.toast.enabled;
        self.replay_toast_blur = self.toast.blur;
        self.replay_toast_corner = self.toast.position.nearest_corner();
        self.replay_toast_duration_ms = self.toast.duration_ms;
        if self.replay_quick_save_seconds != 0 {
            self.replay_quick_save_seconds = self.replay_quick_save_seconds.clamp(5, self.replay_seconds);
        }
        self.replay_low_disk_guard_mb = self.replay_low_disk_guard_mb.min(50_000);
        self.favorite_clips.retain(|p| p.is_absolute());
        if self.replay_dir.as_ref().is_some_and(|p| !p.is_absolute()) {
            self.replay_dir = None;
        }
        self.background_dim = if self.background_dim.is_finite() { self.background_dim.clamp(0.0, 1.0) } else { 0.72 };
        if self.background_image.as_ref().is_some_and(|p| !p.is_absolute()) {
            self.background_image = None;
        }
        if self.video_bitrate_kbps != 0 {
            self.video_bitrate_kbps = self.video_bitrate_kbps.clamp(500, 100_000);
        }
        self.keyframe_interval_secs = self.keyframe_interval_secs.clamp(1, 10);
        if !AUDIO_BITRATES_KBPS.contains(&self.audio_bitrate_kbps) {
            self.audio_bitrate_kbps = 192;
        }
        self.fps = self.fps.clamp(1, 240);
        self.preview_fps = self.preview_fps.clamp(1, 30);
        for volume in [&mut self.system_volume, &mut self.mic_volume, &mut self.app_volume] {
            *volume = volume.clamp(0.0, MAX_VOLUME);
        }
        if !self.output_dir.is_absolute() {
            self.output_dir = Self::default().output_dir;
        }
        self
    }

    pub fn reset_advanced(&mut self) {
        let d = Self::default();
        self.encoder_preference = d.encoder_preference;
        self.video_bitrate_kbps = d.video_bitrate_kbps;
        self.rate_control = d.rate_control;
        self.keyframe_interval_secs = d.keyframe_interval_secs;
        self.encoder_preset = d.encoder_preset;
        self.audio_bitrate_kbps = d.audio_bitrate_kbps;
        self.process_priority = d.process_priority;
        self.auto_disable_preview_in_tray = d.auto_disable_preview_in_tray;
        self.encoder_log = d.encoder_log;
    }

    /// Editors such as Windows PowerShell save UTF-8 with a BOM, which serde_json rejects; and a
    /// setting that cannot be read (a value from a newer version, a hand edit of the wrong type)
    /// only loses itself. Otherwise the app would start with defaults and overwrite the file on
    /// exit, the recording to repair included.
    fn parse(json: &str) -> Option<Self> {
        let serde_json::Value::Object(fields) = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()? else { return None };
        let has_toast = fields.contains_key("toast");
        let reads = |key: &String, value: &serde_json::Value| {
            let alone = serde_json::Map::from_iter([(key.clone(), value.clone())]);
            serde_json::from_value::<Self>(serde_json::Value::Object(alone)).is_ok()
        };
        let readable = fields.into_iter().filter(|(key, value)| reads(key, value));
        let mut config: Self = serde_json::from_value(serde_json::Value::Object(readable.collect())).ok()?;
        if !has_toast {
            config.toast.enabled = config.replay_toast_enabled;
            config.toast.blur = config.replay_toast_blur;
            config.toast.position = ToastPosition::from_corner(config.replay_toast_corner);
            config.toast.duration_ms = config.replay_toast_duration_ms;
        }
        if let Some(path) = config.last_recording.take() {
            config.recording_started(path);
        }
        Some(config)
    }

    /// `path` is being recorded: repaired at the next start unless it is finished.
    pub fn recording_started(&mut self, path: PathBuf) {
        self.recording_finished(&path);
        self.unfinished.push(Unfinished { path, tried: false });
        // On drives that never come back, say.
        let excess = self.unfinished.len().saturating_sub(MAX_UNFINISHED);
        self.unfinished.drain(..excess);
    }

    /// `path` is a whole recording, or none to repair.
    pub fn recording_finished(&mut self, path: &Path) {
        self.unfinished.retain(|u| u.path != path);
    }

    /// Writes the settings; on failure the old file stays whole and a background save can retry.
    pub fn save(&mut self) -> std::io::Result<()> {
        let path = path().ok_or_else(|| std::io::Error::other("settings path unavailable"))?;
        self.save_to(path)
    }

    /// Another obs-lite may run with the same settings and have started or finished recordings
    /// since this one read them: only what this one changed in `unfinished` is changed there.
    fn save_to(&mut self, path: &Path) -> std::io::Result<()> {
        if let Some(e) = &self.unreadable {
            return Err(std::io::Error::other(e.clone()));
        }
        // Not readable or kept aside now: saving would lose its unknown recording to repair.
        let on_disk = Self::load_from(path);
        if let Some(e) = on_disk.unreadable {
            return Err(std::io::Error::other(e));
        }
        let find = |list: &[Unfinished], path: &Path| list.iter().find(|u| u.path == path).cloned();
        let mut unfinished = on_disk.unfinished;
        // Finished here.
        unfinished.retain(|u| find(&self.unfinished, &u.path).is_some() || find(&self.unfinished_on_disk, &u.path).is_none());
        // Started or tried here.
        for ours in self.unfinished.iter().filter(|u| find(&self.unfinished_on_disk, &u.path).as_ref() != Some(*u)) {
            match unfinished.iter_mut().find(|u| u.path == ours.path) {
                Some(theirs) => *theirs = ours.clone(),
                None => unfinished.push(ours.clone()),
            }
        }
        let ours = std::mem::replace(&mut self.unfinished, unfinished);
        let written = serde_json::to_string_pretty(self).map_err(std::io::Error::other).and_then(|json| write_replacing(path, json.as_bytes()));
        match written {
            Ok(()) => self.unfinished_on_disk = self.unfinished.clone(),
            // As it was, for the retry.
            Err(_) => self.unfinished = ours,
        }
        written
    }
}

/// Writes `path` through a new file next to it, so a crash or a full disk midway leaves the old
/// contents rather than a cut-short file (which would load as the defaults).
fn write_replacing(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let new = new_file(path);
    let written = File::create(&new).and_then(|mut f| f.write_all(data).and_then(|()| crate::mp4::Storage::sync(&mut f)));
    match written.and_then(|()| fs::rename(&new, path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&new);
            Err(e)
        }
    }
}

/// The new file `write_replacing` writes first: one per process, as another obs-lite saving at the
/// same moment would otherwise write into the same one and leave a mix of both.
fn new_file(path: &Path) -> PathBuf {
    path.with_extension(format!("{}.new", std::process::id()))
}

/// Whether no other obs-lite runs with these settings: the first holds a lock on a file next to
/// them until it exits. Only that one repairs a recording cut short, which another may still be
/// writing.
pub fn first_instance() -> bool {
    static LOCK: OnceLock<Option<File>> = OnceLock::new();
    let lock = LOCK.get_or_init(|| path().and_then(|p| try_lock(&p.with_file_name("instance.lock"))));
    lock.is_some()
}

/// The file at `path`, locked for as long as it is open; `None` if another process holds it.
fn try_lock(path: &Path) -> Option<File> {
    fs::create_dir_all(path.parent()?).ok()?;
    let file = File::options().create(true).truncate(false).write(true).open(path).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(path: &str) -> Vec<Unfinished> {
        vec![Unfinished { path: path.into(), tried: false }]
    }

    #[test]
    fn another_instance_does_not_lose_the_recording_to_repair() {
        let dir = std::env::temp_dir().join(format!("obs-lite-two-{}", std::process::id()));
        let file = dir.join("settings.json");
        Config::default().save_to(&file).unwrap();
        let (mut first, mut second) = (Config::load_from(&file), Config::load_from(&file));
        // The second instance records; the first one is then closed, saving its settings.
        second.unfinished = cut("rec.mp4");
        second.save_to(&file).unwrap();
        first.mic_volume = 0.5;
        first.save_to(&file).unwrap();
        let saved = Config::load_from(&file);
        std::fs::remove_dir_all(&dir).unwrap();
        // If the second one now stops partway, its recording must still be repaired.
        assert_eq!(saved.unfinished, cut("rec.mp4"));
        assert_eq!(saved.mic_volume, 0.5);
    }

    #[test]
    fn the_recordings_to_repair_of_two_instances_and_a_repair_are_saved() {
        let dir = std::env::temp_dir().join(format!("obs-lite-repair-{}", std::process::id()));
        let file = dir.join("settings.json");
        let mut config = Config { unfinished: cut("cut.mp4"), ..Config::default() };
        config.save_to(&file).unwrap();
        // The first obs-lite repairs the recording cut short; another one records meanwhile.
        let (mut first, mut second) = (Config::load_from(&file), Config::load_from(&file));
        first.unfinished = Vec::new();
        second.unfinished = cut("new.mp4");
        second.save_to(&file).unwrap();
        first.save_to(&file).unwrap();
        assert_eq!(Config::load_from(&file).unfinished, cut("new.mp4"), "the repair cleared the new one");
        // With nobody else, the repair is saved.
        let mut alone = Config::load_from(&file);
        alone.unfinished = Vec::new();
        alone.save_to(&file).unwrap();
        assert_eq!(Config::load_from(&file).unfinished, []);
        first.recording_started("mine.mp4".into());
        first.save_to(&file).unwrap();
        // Two recording at once, and then a crash: both are repaired.
        second.recording_started("other.mp4".into());
        second.save_to(&file).unwrap();
        assert_eq!(Config::load_from(&file).unfinished, [cut("mine.mp4"), cut("other.mp4")].concat());
        second.recording_finished(Path::new("other.mp4"));
        second.save_to(&file).unwrap();
        let saved = Config::load_from(&file).unfinished;
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(saved, cut("mine.mp4"));
    }

    #[test]
    fn only_one_process_holds_the_instance_lock() {
        let path = std::env::temp_dir().join(format!("obs-lite-lock-{}", std::process::id()));
        let held = try_lock(&path).expect("free at first");
        // A second open file is what a second process would have.
        assert!(try_lock(&path).is_none());
        drop(held);
        assert!(try_lock(&path).is_some(), "released when the holder exits");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn settings_are_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("obs-lite-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_replacing(&path, b"old").unwrap();
        write_replacing(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
        // The new contents cannot be written (a folder is in the way): the old ones stay.
        fs::create_dir(new_file(&path)).unwrap();
        assert!(write_replacing(&path, b"lost").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_save_does_not_forget_the_recording_before_a_retry() {
        let dir = std::env::temp_dir().join(format!("obs-lite-retry-save-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut config = Config::default();
        config.save_to(&path).unwrap();
        config.unfinished = cut("rec.mp4");
        // A directory in the way makes creating the temporary settings file fail.
        fs::create_dir(new_file(&path)).unwrap();
        assert!(config.save_to(&path).is_err());
        assert_eq!(Config::load_from(&path).unfinished, []);
        fs::remove_dir(new_file(&path)).unwrap();
        config.save_to(&path).unwrap();
        let saved = Config::load_from(&path).unfinished;
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(saved, cut("rec.mp4"));
    }

    #[test]
    fn a_failed_save_does_not_replace_a_newer_recording_from_another_instance() {
        let dir = std::env::temp_dir().join(format!("obs-lite-retry-other-{}", std::process::id()));
        let path = dir.join("settings.json");
        let (mut first, mut second) = (Config::default(), Config::default());
        second.unfinished = cut("one.mp4");
        second.save_to(&path).unwrap();
        fs::create_dir(new_file(&path)).unwrap();
        assert!(first.save_to(&path).is_err());
        fs::remove_dir(new_file(&path)).unwrap();
        second.unfinished = cut("two.mp4");
        second.save_to(&path).unwrap();
        first.save_to(&path).unwrap();
        let saved = Config::load_from(&path).unfinished;
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(saved, cut("two.mp4"));
    }

    #[test]
    fn a_failed_save_retries_clearing_a_repaired_recording() {
        let dir = std::env::temp_dir().join(format!("obs-lite-retry-clear-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut config = Config { unfinished: cut("repaired.mp4"), ..Config::default() };
        config.save_to(&path).unwrap();
        config.unfinished = Vec::new();
        fs::create_dir(new_file(&path)).unwrap();
        assert!(config.save_to(&path).is_err());
        assert_eq!(Config::load_from(&path).unfinished, cut("repaired.mp4"));
        fs::remove_dir(new_file(&path)).unwrap();
        config.save_to(&path).unwrap();
        let saved = Config::load_from(&path).unfinished;
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(saved, [], "the repaired recording was restored instead of cleared on retry");
    }

    #[test]
    fn bitrate_scales_with_pixel_rate() {
        assert_eq!(Quality::Medium.bitrate(1920, 1080, 60), 12_000_000);
        assert_eq!(Quality::Medium.bitrate(1920, 1080, 30), 6_000_000);
        assert_eq!(Quality::High.bitrate(3840, 2160, 60), 80_000_000); // clamped
        assert_eq!(Quality::Low.bitrate(640, 360, 30), 1_500_000); // clamped
        let rates: Vec<u32> = Quality::ALL.iter().map(|q| q.bitrate(1920, 1080, 60)).collect();
        assert_eq!(rates, [6_000_000, 9_000_000, 12_000_000, 18_000_000, 24_000_000], "the presets are not in order of size");
        assert_eq!(Quality::Medium.bitrate(1920, 1080, 120), 24_000_000);
    }

    #[test]
    fn fps_over_60_drops_to_60_where_h264_cannot_take_it() {
        assert_eq!(fitting_fps(120, (1920, 1080)), 120);
        assert_eq!(fitting_fps(120, (2560, 1440)), 120);
        assert_eq!(fitting_fps(120, (3440, 1440)), 60, "19,350 macroblocks a frame");
        assert_eq!(fitting_fps(120, (3840, 2160)), 60);
        // Up to 60 nothing changes, even where 60 is already over (a 3840x2400 display).
        assert_eq!(fitting_fps(60, (3840, 2400)), 60);
        assert_eq!(fitting_fps(30, (5120, 2880)), 30);
    }

    #[test]
    fn a_quality_this_version_does_not_know_falls_back_to_medium() {
        // What an older Obs Lite does with LowMedium or MediumHigh, seen from here.
        let c = Config::parse(r#"{"fps": 30, "quality": "Lowest"}"#).expect("one unknown value drops the settings");
        assert_eq!((c.fps, c.quality), (30, Quality::Medium));
        let c = Config::parse(r#"{"quality": "MediumHigh"}"#).unwrap();
        assert_eq!(c.quality, Quality::MediumHigh);
    }

    #[test]
    fn resolution_scales_down_only_and_keeps_aspect() {
        assert_eq!(Resolution::P1080.apply((3840, 2160)), (1920, 1080));
        assert_eq!(Resolution::P720.apply((2560, 1440)), (1280, 720));
        assert_eq!(Resolution::P540.apply((1920, 1080)), (960, 540));
        assert_eq!(Resolution::P1080.apply((1280, 720)), (1280, 720));
        assert_eq!(Resolution::P720.apply((3440, 1440)), (1720, 720));
        assert_eq!(Resolution::Native.apply((1001, 777)), (1000, 776));
        // A narrow region is not made narrower than H.264 encoders take.
        assert_eq!(Resolution::P720.apply((68, 1440)), (34, 720));
        assert_eq!(Resolution::P720.apply((40, 1440)), (40, 1440));
    }

    #[test]
    fn stretch_to_16_by_9_widens_only_narrower_sources() {
        let stretch = |s| canvas_size(true, s);
        // Any source narrower than 16:9 fills the 16:9 frame at its height.
        assert_eq!(stretch((1350, 1080)), (1920, 1080));
        assert_eq!(stretch((1024, 768)), (1366, 768));
        assert_eq!(stretch((1600, 1200)), (2134, 1200), "a 4:3 source");
        assert_eq!(stretch((800, 600)), (1066, 600));
        assert_eq!(stretch((1001, 777)), (1380, 776), "odd sides are made even");
        // Already 16:9, or wider: the frame is the source itself.
        assert_eq!(stretch((1920, 1080)), (1920, 1080));
        assert_eq!(stretch((3440, 1440)), (3440, 1440), "an ultrawide source already fills the frame");
        // A portrait monitor: the 16:9 frame at its height would be wider than H.264 takes,
        // so the width stops at 3840, and taller than the cap allows, so the
        // frame is scaled down to 3840x2160, the tallest 16:9 frame that fits.
        assert_eq!(stretch((1440, 2560)), (3840, 2160));
        // Taller than the cap (a 2306-high source) scales down to the same frame.
        assert_eq!(stretch((1440, 2306)), (3840, 2160), "taller than the cap scales down");
        assert_eq!(stretch((1440, 2160)), (3840, 2160), "exactly at the cap stays");
        // A source already 16:9 or wider keeps its own size, even if tall.
        assert_eq!(stretch((5000, 2560)), (5000, 2560));
        assert_eq!(stretch((5120, 2880)), (5120, 2880), "a 16:9 5K display is not squashed");
        assert_eq!(stretch((3840, 2160)), (3840, 2160));
        // Wider than the cap but narrower than 16:9: still stretched, to the cap.
        assert_eq!(stretch((4096, 2560)), (3840, 2160));
        // Off, the frame is the source, never widened or stretched.
        assert_eq!(canvas_size(false, (1350, 1080)), (1350, 1080));
        assert_eq!(canvas_size(false, (1001, 777)), (1000, 776));
    }

    #[test]
    fn region_is_clipped_to_the_source_with_even_sides() {
        let r = Region { x: 100, y: 50, width: 301, height: 2000 };
        assert_eq!(r.fit((1920, 1080)), Some(Region { x: 100, y: 50, width: 300, height: 1030 }));
        assert_eq!(r.fit((300, 1080)), Some(Region { x: 100, y: 50, width: 200, height: 1030 }));
        assert_eq!(r.fit((100, 1080)), None); // starts outside a source that shrank
        assert_eq!(Region { x: 0, y: 0, width: 10, height: 500 }.fit((1920, 1080)), None);
        // Lower than H.264 encoders take: made high enough, inside the source.
        let low = |y, height| Region { x: 0, y, width: 300, height };
        assert_eq!(low(500, 20).fit((1920, 1080)), Some(low(500, 34)));
        assert_eq!(low(1060, 20).fit((1920, 1080)), Some(low(1046, 34)));
        assert_eq!(low(500, 34).fit((1920, 1080)), Some(low(500, 34)));
        assert_eq!(low(0, 20).fit((1920, 30)), None, "no room for it");
        assert_eq!(low(0, 15).fit((1920, 1080)), None);
    }

    #[test]
    fn an_unreadable_settings_file_is_kept_aside() {
        let dir = std::env::temp_dir().join(format!("obs-lite-bad-{}", std::process::id()));
        let path = dir.join("settings.json");
        // A hand edit that left a missing quote.
        write_replacing(&path, br#"{"fps": 30, "output_dir": "D:\Videos}"#).unwrap();
        let loaded = Config::load_from(&path);
        let kept = fs::read(dir.join("settings.json.bad"));
        let replaced = path.exists();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(loaded.fps, Config::default().fps);
        assert_eq!(kept.unwrap(), br#"{"fps": 30, "output_dir": "D:\Videos}"#, "the user's file would be overwritten with the defaults");
        assert!(!replaced);
    }

    #[test]
    fn a_failed_backup_does_not_replace_damaged_settings_with_defaults() {
        let dir = std::env::temp_dir().join(format!("obs-lite-backup-blocked-{}", std::process::id()));
        let path = dir.join("settings.json");
        let backup = path.with_extension("json.bad");
        let damaged = br#"{"fps": 30, "output_dir": "unfinished"#;
        write_replacing(&path, damaged).unwrap();
        // A directory at the backup path makes the rename fail on both platforms.
        fs::create_dir(&backup).unwrap();
        let mut loaded = Config::load_from(&path);
        let warned = loaded.unreadable().is_some();
        let blocked = loaded.save_to(&path);
        let before = fs::read(&path).unwrap();
        fs::remove_dir(&backup).unwrap();
        // Even after the obstruction goes away, this run has defaults, not the user's settings.
        let after_unblock = loaded.save_to(&path);
        let after = fs::read(&path).unwrap();
        let mut restarted = Config::load_from(&path);
        let kept = fs::read(&backup);
        let saved = restarted.save_to(&path);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(before, damaged, "saving lost the damaged file without keeping a backup");
        assert!(warned, "the failure to preserve the settings was hidden");
        assert!(blocked.is_err() && after_unblock.is_err());
        assert_eq!(after, damaged, "defaults overwrote the only copy of the damaged settings");
        assert_eq!(kept.unwrap(), damaged);
        assert!(restarted.unreadable().is_none() && saved.is_ok(), "the next start can keep the backup and save");
    }

    #[test]
    fn a_save_waits_until_damaged_settings_can_be_kept_aside() {
        let dir = std::env::temp_dir().join(format!("obs-lite-backup-retry-{}", std::process::id()));
        let path = dir.join("settings.json");
        let backup = path.with_extension("json.bad");
        write_replacing(&path, br#"{"fps": 30}"#).unwrap();
        let mut loaded = Config::load_from(&path);
        // A hand edit breaks the file after start-up, and its backup cannot be made.
        let damaged = br#"{"fps": 30,"#;
        fs::write(&path, damaged).unwrap();
        fs::create_dir(&backup).unwrap();
        let blocked = loaded.save_to(&path);
        let before = fs::read(&path).unwrap();
        fs::remove_dir(&backup).unwrap();
        let retried = loaded.save_to(&path);
        let kept = fs::read(&backup);
        let saved = Config::load_from(&path);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(before, damaged, "saving lost the damaged file without keeping a backup");
        assert!(blocked.is_err());
        assert!(retried.is_ok());
        assert_eq!(kept.unwrap(), damaged);
        assert_eq!(saved.fps, 30, "the retry saves the settings in use");
    }

    /// While it lives, its file cannot be read: another program holds it, letting others only
    /// replace it (Windows), or it has no read permission (Unix). root reads it anyway.
    struct Unreadable {
        #[cfg(windows)]
        _held: File,
        #[cfg(unix)]
        path: PathBuf,
    }

    impl Unreadable {
        fn new(path: &Path) -> Self {
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_SHARE_DELETE: u32 = 4;
                Self { _held: File::options().read(true).share_mode(FILE_SHARE_DELETE).open(path).unwrap() }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
                Self { path: path.to_path_buf() }
            }
        }
    }

    impl Drop for Unreadable {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o644));
            }
        }
    }

    #[test]
    fn a_settings_file_that_cannot_be_opened_is_not_replaced_by_the_defaults() {
        let dir = std::env::temp_dir().join(format!("obs-lite-locked-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_replacing(&path, br#"{"fps": 30}"#).unwrap();
        let held = Unreadable::new(&path);
        let mut loaded = Config::load_from(&path);
        // Once the other program lets go, the save at exit must not write the defaults over it.
        drop(held);
        let saved = loaded.save_to(&path);
        let on_disk = fs::read(&path);
        fs::remove_dir_all(&dir).unwrap();
        if loaded.unreadable.is_none() && loaded.fps == 30 {
            return; // root
        }
        assert_eq!(loaded.fps, Config::default().fps);
        assert!(saved.is_err());
        assert_eq!(on_disk.unwrap(), br#"{"fps": 30}"#, "the user's settings were replaced by the defaults");
    }

    #[test]
    fn a_save_while_the_file_cannot_be_read_keeps_the_recording_to_repair() {
        let dir = std::env::temp_dir().join(format!("obs-lite-held-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut config = Config { unfinished: cut("cut.mp4"), ..Config::default() };
        config.save_to(&path).unwrap();
        // A volume changed while another program holds the file: its recording is unknown.
        config.fps = 30;
        let held = Unreadable::new(&path);
        let readable = fs::read(&path).is_ok();
        let saved = config.save_to(&path);
        drop(held);
        let on_disk = Config::load_from(&path);
        let retried = config.save_to(&path);
        let after_retry = Config::load_from(&path);
        fs::remove_dir_all(&dir).unwrap();
        if readable {
            return; // root
        }
        assert!(saved.is_err());
        assert_eq!(on_disk.unfinished, cut("cut.mp4"), "the recording to repair was saved away");
        assert!(retried.is_ok());
        assert_eq!((after_retry.fps, after_retry.unfinished), (30, cut("cut.mp4")));
    }

    #[test]
    fn exported_settings_next_to_the_executable_make_it_portable() {
        let dir = std::env::temp_dir().join(format!("obs-lite-portable-{}", std::process::id()));
        let exe = dir.join("obs-lite.exe");
        fs::create_dir_all(&dir).unwrap();
        let without = portable(&exe);
        // Exported there: the same settings, without the recording this copy has to repair.
        let mut config = Config { fps: 30, unfinished: cut("cut.mp4"), ..Config::default() };
        let exported = config.export_to(&dir.join("settings.json"));
        let found = portable(&exe);
        let loaded = found.as_deref().map(Config::load_from);
        fs::remove_dir_all(&dir).unwrap();
        assert!(exported.is_ok());
        assert_eq!(without, None);
        assert_eq!(found, Some(dir.join("settings.json")));
        let loaded = loaded.unwrap();
        assert_eq!((loaded.fps, loaded.unfinished), (30, Vec::new()));
        assert_eq!(config.unfinished, cut("cut.mp4"), "taken from the copy in use");
    }

    #[test]
    fn exporting_to_a_folder_that_cannot_be_written_says_so() {
        let dir = std::env::temp_dir().join(format!("obs-lite-export-{}", std::process::id()));
        // A folder where the file should go: it cannot be replaced by a file.
        fs::create_dir_all(dir.join("settings.json")).unwrap();
        let exported = Config::default().export_to(&dir.join("settings.json"));
        fs::remove_dir_all(&dir).unwrap();
        assert!(exported.is_err());
    }

    #[test]
    fn exporting_over_the_settings_in_use_reports_failure_and_keeps_recovery_state() {
        let dir = std::env::temp_dir().join(format!("obs-lite-export-own-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut config = Config { fps: 30, unfinished: cut("cut.mp4"), ..Config::default() };
        config.save_to(&path).unwrap();
        let before = fs::read(&path).unwrap();
        config.fps = 60;
        fs::create_dir(new_file(&path)).unwrap();
        let failed = config.export_with_settings(&path, Some(&path));
        let unchanged = fs::read(&path).unwrap();
        fs::remove_dir(new_file(&path)).unwrap();
        let retried = config.export_with_settings(&path, Some(&path));
        let saved = Config::load_from(&path);
        fs::remove_dir_all(&dir).unwrap();
        assert!(failed.is_err(), "the status bar would report a successful export");
        assert_eq!(unchanged, before, "failed export replaced the settings");
        retried.unwrap();
        assert_eq!(saved.fps, 60);
        assert_eq!(saved.unfinished, cut("cut.mp4"));
    }

    #[test]
    fn exporting_through_a_path_alias_preserves_the_recording_to_repair() {
        let dir = std::env::temp_dir().join(format!("obs-lite-export-alias-{}", std::process::id()));
        fs::create_dir_all(dir.join("nested")).unwrap();
        let path = dir.join("settings.json");
        let mut aliases = vec![dir.join("nested").join("..").join("settings.json")];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, dir.join("alias")).unwrap();
            aliases.push(dir.join("alias").join("settings.json"));
            std::os::unix::fs::symlink(&path, dir.join("file-alias.json")).unwrap();
            aliases.push(dir.join("file-alias.json"));
        }
        #[cfg(windows)]
        aliases.push(dir.join("SETTINGS.JSON"));
        for target in aliases {
            let mut config = Config { fps: 30, unfinished: cut("cut.mp4"), ..Config::default() };
            config.save_to(&path).unwrap();
            let mut other = Config::load_from(&path);
            other.unfinished = cut("newer.mp4");
            other.save_to(&path).unwrap();
            config.fps = 60;
            config.export_with_settings(&target, Some(&path)).unwrap();
            let saved = Config::load_from(&path);
            assert_eq!(saved.fps, 60, "the alias reaches the settings in use");
            assert_eq!(saved.unfinished, cut("newer.mp4"), "recovery was lost through {}", target.display());
            assert_eq!(config.unfinished, saved.unfinished, "adopt the current recovery state as a normal save does");
            let backup = dir.join("backup.json");
            config.export_with_settings(&backup, Some(&path)).unwrap();
            assert!(Config::load_from(&backup).unfinished.is_empty(), "a separate export still leaves recovery with this copy");
        }
        #[cfg(unix)]
        assert!(fs::symlink_metadata(dir.join("file-alias.json")).unwrap().file_type().is_symlink(), "a file alias is kept intact");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_edited_by_hand_stay_within_limits() {
        let dir = std::env::temp_dir().join(format!("obs-lite-range-{}", std::process::id()));
        let path = dir.join("settings.json");
        let absolute = std::env::temp_dir().join("recordings");
        let load = |json: String| {
            write_replacing(&path, json.as_bytes()).unwrap();
            Config::load_from(&path)
        };
        let wild = load(r#"{"replay_seconds": 86400, "fps": 0, "preview_fps": 0, "mic_volume": 5.0, "output_dir": ""}"#.to_owned());
        let huge = load(r#"{"replay_seconds": 1, "fps": 3000000000, "preview_fps": 240, "system_volume": -1.0, "output_dir": "videos"}"#.to_owned());
        let fine = load(serde_json::json!({"replay_seconds": 90, "fps": 30, "mic_volume": 0.5, "output_dir": absolute}).to_string());
        fs::remove_dir_all(&dir).unwrap();
        // A day of video in memory, and recordings wherever obs-lite was started from.
        assert_eq!((wild.replay_seconds, wild.fps, wild.preview_fps, wild.mic_volume), (900, 1, 1, MAX_VOLUME));
        assert_eq!(wild.output_dir, Config::default().output_dir);
        assert_eq!((huge.replay_seconds, huge.fps, huge.preview_fps, huge.system_volume), (10, 240, 30, 0.0));
        assert_eq!(huge.output_dir, Config::default().output_dir);
        assert_eq!((fine.replay_seconds, fine.fps, fine.mic_volume, fine.output_dir), (90, 30, 0.5, absolute));
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let c: Config = serde_json::from_str(r#"{"fps": 30}"#).unwrap();
        assert_eq!(c.fps, 30);
        assert_eq!(c.quality, Quality::Medium);
    }

    #[test]
    fn settings_saved_with_a_utf8_bom_still_load() {
        let c = Config::parse("\u{feff}{\"fps\": 30}").expect("settings with a BOM are rejected");
        assert_eq!(c.fps, 30);
    }

    #[test]
    fn a_setting_that_cannot_be_read_only_loses_itself() {
        // A value from a newer version, after going back to this one, and a hand edit of the
        // wrong type: every other setting stays.
        let json = r#"{"fps": 30, "resolution": "P2160", "cursor": "yes", "last_recording": "cut.mp4"}"#;
        let c = Config::parse(json).expect("every setting was lost");
        assert_eq!((c.fps, c.resolution, c.cursor), (30, Resolution::Native, true));
        assert_eq!(c.unfinished, cut("cut.mp4"), "the recording to repair");
    }

    #[test]
    fn sanitize_replay_prefix_removes_invalid_chars_and_falls_back() {
        assert_eq!(sanitize_replay_prefix("Clip_"), "Clip_");
        assert_eq!(sanitize_replay_prefix(r#"a\b/c:d*e?f"g<h>i|j"#), "abcdefghij");
        assert_eq!(sanitize_replay_prefix("   /:*?   "), "Replay_");
    }

    #[test]
    fn reset_advanced_restores_encoder_and_system_defaults_without_touching_video_tab() {
        let mut c = Config {
            fps: 120,
            resolution: Resolution::P720,
            encoder_preference: EncoderPreference::Nvenc,
            video_bitrate_kbps: 18_000,
            rate_control: RateControl::Cbr,
            keyframe_interval_secs: 5,
            encoder_preset: EncoderPreset::Quality,
            audio_bitrate_kbps: 320,
            process_priority: ProcessPriority::High,
            auto_disable_preview_in_tray: false,
            encoder_log: true,
            ..Default::default()
        };
        c.reset_advanced();
        assert_eq!((c.fps, c.resolution), (120, Resolution::P720));
        assert_eq!(c.encoder_preference, EncoderPreference::Auto);
        assert_eq!(c.video_bitrate_kbps, 0);
        assert_eq!(c.rate_control, RateControl::Vbr);
        assert_eq!(c.keyframe_interval_secs, 2);
        assert_eq!(c.encoder_preset, EncoderPreset::LowLatency);
        assert_eq!(c.audio_bitrate_kbps, 192);
        assert_eq!(c.process_priority, ProcessPriority::Normal);
        assert!(c.auto_disable_preview_in_tray);
        assert!(!c.encoder_log);
    }

    #[test]
    fn replay_avd_fields_clamp_and_default_safely() {
        let c = Config::parse(r#"{"replay_seconds": 30, "replay_quick_save_seconds": 999, "replay_low_disk_guard_mb": 999999, "replay_toast_blur": false}"#)
            .unwrap()
            .within_range();
        assert_eq!(c.replay_quick_save_seconds, 30);
        assert_eq!(c.replay_low_disk_guard_mb, 50_000);
        assert!(!c.replay_toast_blur);
        let d = Config::default();
        assert!(d.replay_toast_blur);
        assert_eq!(d.replay_quick_save_seconds, 0);
        assert_eq!(d.replay_low_disk_guard_mb, 1024);
    }

    #[test]
    fn second_hotkeys_are_kept_and_left_out_while_there_are_none() {
        let json = serde_json::to_string(&Config::default()).unwrap();
        assert!(!json.contains("\"second\""), "nothing for older versions to stumble on");
        // A file from before second hotkeys, with only some of the first ones.
        let c = Config::parse(r#"{"hotkeys": {"pause": null, "screenshot": "F9"}}"#).unwrap();
        assert_eq!((c.hotkeys.record.as_deref(), c.hotkeys.pause.as_deref(), c.hotkeys.screenshot.as_deref()), (Some("Ctrl+Alt+R"), None, Some("F9")));
        assert_eq!(c.hotkeys.second, SecondHotkeys::default());
        let mut c = Config::default();
        c.hotkeys.second.push_to_talk = Some("ControlLeft".into());
        let json = serde_json::to_string(&c).unwrap();
        let back = Config::parse(&json).unwrap();
        assert_eq!(back.hotkeys, c.hotkeys);
        assert_eq!(back.hotkeys.slots()[6], [&None, &Some("ControlLeft".to_owned())], "push-to-talk is the last action");
        // Only a second one (written by hand): it becomes the first when the file is read,
        // except on Linux, where the desktop keeps it under the second one's id.
        let c = Config::parse(r#"{"hotkeys": {"record": null, "second": {"record": "F9"}}}"#).unwrap().within_range();
        let wanted = if SECONDS_MOVE_UP { (Some("F9"), None) } else { (None, Some("F9")) };
        assert_eq!((c.hotkeys.record.as_deref(), c.hotkeys.second.record.as_deref()), wanted);
        // Second combinations that cannot be read lose only themselves.
        for second in ["null", r#"{"record": 5}"#, r#""F9""#] {
            let c = Config::parse(&format!(r#"{{"hotkeys": {{"record": "F9", "push_to_talk": "F10", "second": {second}}}}}"#)).unwrap();
            assert_eq!((c.hotkeys.record.as_deref(), c.hotkeys.push_to_talk.as_deref()), (Some("F9"), Some("F10")), "{second}");
            assert_eq!(c.hotkeys.second, SecondHotkeys::default());
        }
    }

    #[test]
    fn replay_profiles_apply_detect_and_stay_within_ram_cap() {
        for profile in ReplayProfile::PRESETS {
            let mut c = Config { replay_prefix: "MyGame_".into(), ..Default::default() };
            profile.apply_to(&mut c);
            assert_eq!(ReplayProfile::detect(&c), profile, "round-trip {profile:?}");
            assert_eq!(c.replay_prefix, "MyGame_", "personal prefix preserved");
            let (ew, eh) = c.resolution.apply((1920, 1080));
            let est_mb = estimate_replay_ram_mb(c.video_bitrate_kbps * 1000, c.audio_bitrate_kbps * 1000, c.replay_seconds);
            assert!(
                est_mb < f64::from(c.replay_max_ram_mb) * 0.5,
                "{profile:?} ({ew}x{eh}@{}): {est_mb:.1} MB too close to {} MB cap",
                c.fps,
                c.replay_max_ram_mb
            );
            c.video_bitrate_kbps += 500;
            assert_eq!(ReplayProfile::detect(&c), ReplayProfile::Custom);
        }
        let c = Config::default();
        assert_eq!(ReplayProfile::detect(&c), ReplayProfile::Custom);
    }

    #[test]
    fn theme_presets_and_glass_blur_parse_with_legacy_json_compat() {
        let d = Config::default();
        assert_eq!(d.theme, ThemePreset::ObsidianFrost);
        assert!(d.glass_blur);

        // Legacy settings JSON missing `theme` and `glass_blur` falls back cleanly.
        let legacy = Config::parse(r#"{"fps": 45, "replay_seconds": 30}"#).unwrap().within_range();
        assert_eq!(legacy.fps, 45);
        assert_eq!(legacy.replay_seconds, 30);
        assert_eq!(legacy.theme, ThemePreset::ObsidianFrost);
        assert!(legacy.glass_blur);
    }

    #[test]
    fn sanitize_replay_prefix_blocks_control_chars_dots_and_reserved_names() {
        assert_eq!(sanitize_replay_prefix("CON"), "CON_");
        assert_eq!(sanitize_replay_prefix("nul.txt"), "nul.txt_");
        assert_eq!(sanitize_replay_prefix("clip..\x07 "), "clip");
        assert_eq!(sanitize_replay_prefix("...\x00"), "Replay_");
        assert_eq!(sanitize_replay_prefix("MyGame_"), "MyGame_");

        // Invalid `theme` string in hand-edited JSON only resets `theme`, keeping valid siblings.
        let partial = Config::parse(r#"{"theme": "UnknownTheme", "glass_blur": false, "fps": 60}"#).unwrap().within_range();
        assert_eq!(partial.theme, ThemePreset::ObsidianFrost);
        assert!(!partial.glass_blur);
        assert_eq!(partial.fps, 60);

        for preset in ThemePreset::ALL {
            let c = Config { theme: preset, glass_blur: false, ..Config::default() };
            let json = serde_json::to_string(&c).unwrap();
            let back = Config::parse(&json).unwrap().within_range();
            assert_eq!(back.theme, preset);
            assert!(!back.glass_blur);
        }
    }

    #[test]
    fn toast_config_clamping_legacy_compat_presets_and_templates() {
        // Legacy JSON missing `toast` inherits old `replay_toast_*` flags cleanly.
        let legacy = Config::parse(
            r#"{"replay_toast_enabled": false, "replay_toast_blur": false, "replay_toast_corner": "BottomLeft", "replay_toast_duration_ms": 4200}"#,
        )
        .unwrap()
        .within_range();
        assert!(!legacy.toast.enabled);
        assert!(!legacy.toast.blur);
        assert_eq!(legacy.toast.position, ToastPosition::BottomLeft);
        assert_eq!(legacy.toast.duration_ms, 4200);

        // Out-of-bounds values clamp safely without panic.
        let bad = Config::parse(
            r#"{"toast":{"margin_x":9999,"margin_y":-5,"min_width":10,"max_width":9000,"scale":9.0,"corner_radius":99,"bg_opacity":0.01,"duration_ms":10,"sound_volume":5.0,"logo_monogram":"WXYZ"}}"#,
        )
        .unwrap()
        .within_range();
        assert_eq!(bad.toast.margin_x, 200);
        assert_eq!(bad.toast.margin_y, 0);
        assert_eq!(bad.toast.min_width, 220);
        assert_eq!(bad.toast.max_width, 640);
        assert!((bad.toast.scale - 1.50).abs() < 1e-4);
        assert_eq!(bad.toast.corner_radius, 28);
        assert!((bad.toast.bg_opacity - 0.15).abs() < 1e-4);
        assert_eq!(bad.toast.duration_ms, 500);
        assert!((bad.toast.sound_volume - 1.0).abs() < 1e-4);
        assert_eq!(bad.toast.logo_monogram, "WX");

        // All 5 presets round-trip through JSON export/import cleanly.
        for preset in ToastPreset::ALL {
            let mut tc = ToastConfig::default();
            preset.apply(&mut tc);
            let json = tc.to_pretty_json().unwrap();
            let restored = ToastConfig::from_json(&json).unwrap();
            assert_eq!(restored, tc);
        }

        // Template variable expansion covers all tokens.
        let expanded = expand_toast_template(
            "{file} | {duration} | {size} | {clock} | {now} | {folder}",
            "now",
            "02:15",
            "Replay_01.mp4",
            "12.5s",
            "8.4 MB",
            "Clips",
        );
        assert_eq!(expanded, "Replay_01.mp4 | 12.5s | 8.4 MB | 02:15 | now | Clips");
    }
}
