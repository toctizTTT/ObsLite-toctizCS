//! Background image and cached frosted-glass backdrop manager.
//!
//! Decodes and downscales a local image file (`.png`, `.jpg`, `.jpeg`, `.webp`) ONCE when
//! selected or at startup, generates a low-res blurred copy ONCE via `image::imageops::fast_blur`,
//! and falls back to a tiny cached ambient backdrop (`256x144`) matched to the active `ThemePreset`.
//! Zero per-frame decoding, zero per-frame blur, and skips panel blur overdraw when no custom
//! wallpaper is active or when `glass_blur` is turned off.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Color32, ColorImage, Painter, Rect, TextureHandle, TextureId, TextureOptions, pos2,
};
use image::imageops::FilterType;

use crate::config::{BackgroundMode, ThemePreset};
use crate::theme;

/// Cap cached crisp wallpaper dimensions to keep RAM/VRAM light on 8 GB machines.
const MAX_BG_DIM: u32 = 1920;
/// Cap pre-blurred frosted backdrop texture dimensions for ultra-cheap glass panels.
const MAX_BLUR_DIM: u32 = 288;
const BLUR_SIGMA: f32 = 10.0;

#[derive(Default)]
pub struct BackgroundCache {
    loaded_path: Option<PathBuf>,
    loaded_theme: Option<ThemePreset>,
    texture: Option<TextureHandle>,
    blurred: Option<TextureHandle>,
    ambient: Option<TextureHandle>,
    error: Option<String>,
}

impl BackgroundCache {
    /// Ensures cached crisp, blurred, and ambient textures match `path` and `preset`.
    /// Does nothing on frames where neither path nor theme changed.
    pub fn sync(&mut self, ctx: &egui::Context, path: Option<&Path>, preset: ThemePreset) {
        if self.ambient.is_none() || self.loaded_theme != Some(preset) {
            let ambient = theme::build_ambient_image(preset);
            match &mut self.ambient {
                Some(tex) => tex.set(ambient, TextureOptions::LINEAR),
                None => self.ambient = Some(ctx.load_texture("spatial_ambient_bg", ambient, TextureOptions::LINEAR)),
            }
            self.loaded_theme = Some(preset);
        }
        if self.loaded_path.as_deref() == path {
            return;
        }
        self.loaded_path = path.map(Path::to_path_buf);
        self.texture = None;
        self.blurred = None;
        self.error = None;
        let Some(path) = path else { return };
        match decode_and_blur(path) {
            Ok((crisp, blurred)) => {
                self.texture = Some(ctx.load_texture("custom_bg", crisp, TextureOptions::LINEAR));
                self.blurred = Some(ctx.load_texture("custom_bg_blur", blurred, TextureOptions::LINEAR));
            }
            Err(e) => {
                self.error = Some(e);
            }
        }
    }

    /// True if either a custom background or the default ambient backdrop is ready.
    pub fn has_texture(&self) -> bool {
        self.texture.is_some() || self.ambient.is_some()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Paints the active backdrop (custom image + dim overlay, or calm dark ambient gradient).
    pub fn paint(&self, painter: &Painter, rect: Rect, mode: BackgroundMode, dim: f32, preset: ThemePreset) {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let pal = theme::palette(preset);
        if let Some(texture) = &self.texture {
            let img_size = texture.resolution_vec2();
            if img_size.x <= 0.0 || img_size.y <= 0.0 {
                return;
            }
            painter.rect_filled(rect, 0.0, pal.void_bg);
            let (target, uv) = fit_rect_and_uv(rect, img_size, mode);
            painter.image(texture.id(), target, uv, Color32::WHITE);
            let alpha = (dim.clamp(0.0, 1.0) * 255.0).round() as u8;
            if alpha > 0 {
                painter.rect_filled(
                    rect,
                    0.0,
                    Color32::from_rgba_unmultiplied(pal.void_bg.r(), pal.void_bg.g(), pal.void_bg.b(), alpha),
                );
            }
            return;
        }
        if let Some(ambient) = &self.ambient {
            let img_size = ambient.resolution_vec2();
            if img_size.x > 0.0 && img_size.y > 0.0 {
                let (target, uv) = fit_rect_and_uv(rect, img_size, BackgroundMode::Fill);
                painter.image(ambient.id(), target, uv, Color32::WHITE);
                return;
            }
        }
        painter.rect_filled(rect, 0.0, pal.ambient_top);
    }

    /// Returns `(texture_id, sub_uv)` sampling the pre-blurred backdrop behind `panel_rect`.
    /// Only draws the blurred texture layer when a custom background image is active AND
    /// `glass_blur` is enabled, avoiding redundant GPU overdraw over the already smooth ambient.
    pub fn panel_blur_sample(
        &self,
        screen_rect: Rect,
        panel_rect: Rect,
        mode: BackgroundMode,
        glass_blur: bool,
    ) -> Option<(TextureId, Rect)> {
        if !glass_blur
            || self.texture.is_none()
            || screen_rect.width() <= 0.0
            || screen_rect.height() <= 0.0
            || panel_rect.width() <= 0.0
            || panel_rect.height() <= 0.0
        {
            return None;
        }
        let tex = self.blurred.as_ref()?;
        let img_size = tex.resolution_vec2();
        if img_size.x <= 0.0 || img_size.y <= 0.0 {
            return None;
        }
        let (target, base_uv) = fit_rect_and_uv(screen_rect, img_size, mode);
        if !target.intersects(panel_rect) || target.width() <= 0.0 || target.height() <= 0.0 {
            return None;
        }
        let u0 = lerp(base_uv.left(), base_uv.right(), ((panel_rect.left() - target.left()) / target.width()).clamp(0.0, 1.0));
        let u1 = lerp(base_uv.left(), base_uv.right(), ((panel_rect.right() - target.left()) / target.width()).clamp(0.0, 1.0));
        let v0 = lerp(base_uv.top(), base_uv.bottom(), ((panel_rect.top() - target.top()) / target.height()).clamp(0.0, 1.0));
        let v1 = lerp(base_uv.top(), base_uv.bottom(), ((panel_rect.bottom() - target.top()) / target.height()).clamp(0.0, 1.0));
        Some((tex.id(), Rect::from_min_max(pos2(u0, v0), pos2(u1, v1))))
    }
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Decodes a wallpaper once, producing `(crisp_max_1920, blurred_max_288)` without touching disk again.
fn decode_and_blur(path: &Path) -> Result<(ColorImage, ColorImage), String> {
    let reader = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut img = reader.decode().map_err(|e| e.to_string())?;
    if img.width() > MAX_BG_DIM || img.height() > MAX_BG_DIM {
        img = img.resize(MAX_BG_DIM, MAX_BG_DIM, FilterType::Triangle);
    }
    let crisp_rgba = img.to_rgba8();
    let crisp_size = [crisp_rgba.width() as usize, crisp_rgba.height() as usize];
    let crisp = ColorImage::from_rgba_unmultiplied(crisp_size, crisp_rgba.as_raw());

    let small = if img.width() > MAX_BLUR_DIM || img.height() > MAX_BLUR_DIM {
        img.resize(MAX_BLUR_DIM, MAX_BLUR_DIM, FilterType::Triangle)
    } else {
        img
    };
    let small_rgba = small.to_rgba8();
    let blurred_rgba = image::imageops::fast_blur(&small_rgba, BLUR_SIGMA);
    let blur_size = [blurred_rgba.width() as usize, blurred_rgba.height() as usize];
    let blurred = ColorImage::from_rgba_unmultiplied(blur_size, blurred_rgba.as_raw());
    Ok((crisp, blurred))
}

fn fit_rect_and_uv(rect: Rect, img_size: egui::Vec2, mode: BackgroundMode) -> (Rect, Rect) {
    let full_uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    match mode {
        BackgroundMode::Stretch => (rect, full_uv),
        BackgroundMode::Fit => {
            let scale = (rect.width() / img_size.x).min(rect.height() / img_size.y);
            let size = img_size * scale;
            (Rect::from_center_size(rect.center(), size), full_uv)
        }
        BackgroundMode::Fill => {
            let rect_aspect = rect.width() / rect.height();
            let img_aspect = img_size.x / img_size.y;
            let uv = if img_aspect > rect_aspect {
                let frac = (rect_aspect / img_aspect).clamp(0.0, 1.0);
                let pad = (1.0 - frac) * 0.5;
                Rect::from_min_max(pos2(pad, 0.0), pos2(1.0 - pad, 1.0))
            } else {
                let frac = (img_aspect / rect_aspect).clamp(0.0, 1.0);
                let pad = (1.0 - frac) * 0.5;
                Rect::from_min_max(pos2(0.0, pad), pos2(1.0, 1.0 - pad))
            };
            (rect, uv)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_and_invalid_background_cache_work_without_panic() {
        for preset in ThemePreset::ALL {
            let ambient = theme::build_ambient_image(preset);
            assert_eq!(ambient.resolution(), theme::AMBIENT_SIZE);
            assert_eq!(ambient.as_raw().len(), theme::AMBIENT_SIZE[0] * theme::AMBIENT_SIZE[1] * 4);
        }

        let ctx = egui::Context::default();
        let mut cache = BackgroundCache::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(900.0, 620.0));
        let panel = Rect::from_min_size(pos2(68.0, 36.0), egui::vec2(300.0, 220.0));

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            cache.sync(ui.ctx(), None, ThemePreset::ObsidianFrost);
            assert!(cache.has_texture(), "ambient backdrop should be active");
            assert!(cache.error().is_none());
            cache.paint(ui.painter(), screen, BackgroundMode::Fill, 0.35, ThemePreset::ObsidianFrost);
            // When no custom background is selected, panel blur is skipped (0% extra overdraw).
            let blur = cache.panel_blur_sample(screen, panel, BackgroundMode::Fill, true);
            assert!(blur.is_none());
            let pal = theme::palette(ThemePreset::ObsidianFrost);
            theme::paint_glass_panel(ui.painter(), panel, 16, pal.card_tint, theme::CARD_BORDER, blur, true);
        });
        out.textures_delta.clear();

        let missing = Path::new("Z:/definitely/missing/obsidian_glass_test_bg.png");
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            cache.sync(ui.ctx(), Some(missing), ThemePreset::TwilightGlass);
            assert!(cache.error().is_some(), "missing file should record an error");
            assert!(cache.has_texture(), "ambient fallback remains available after error");
            cache.paint(ui.painter(), Rect::ZERO, BackgroundMode::Fit, 0.5, ThemePreset::TwilightGlass);
        });
        out.textures_delta.clear();
    }
}
