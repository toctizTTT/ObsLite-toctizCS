//! Custom background image loader and cache.
//!
//! Decodes and downscales a local image file (`.png`, `.jpg`, `.jpeg`, `.webp`) ONCE when
//! selected or at startup, then uploads it as a single egui GPU texture so idle rendering stays
//! lightweight and never re-decodes per frame.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, ColorImage, Painter, Rect, TextureHandle, TextureOptions, pos2};
use image::imageops::FilterType;

use crate::config::BackgroundMode;

/// Cap cached background texture dimensions to keep RAM/VRAM light on 8 GB machines.
const MAX_BG_DIM: u32 = 1920;

#[derive(Default)]
pub struct BackgroundCache {
    loaded_path: Option<PathBuf>,
    texture: Option<TextureHandle>,
    error: Option<String>,
}

impl BackgroundCache {
    /// Ensures the cached texture matches `path`. Does nothing if unchanged.
    pub fn sync(&mut self, ctx: &egui::Context, path: Option<&Path>) {
        if self.loaded_path.as_deref() == path {
            return;
        }
        self.loaded_path = path.map(Path::to_path_buf);
        self.texture = None;
        self.error = None;
        let Some(path) = path else { return };
        match decode_resized(path) {
            Ok(image) => {
                self.texture = Some(ctx.load_texture("custom_bg", image, TextureOptions::LINEAR));
            }
            Err(e) => {
                self.error = Some(e);
            }
        }
    }

    pub fn has_texture(&self) -> bool {
        self.texture.is_some()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Paints the cached background image and dark overlay into `rect`.
    pub fn paint(&self, painter: &Painter, rect: Rect, mode: BackgroundMode, dim: f32) {
        let Some(texture) = &self.texture else { return };
        let img_size = texture.resolution_vec2();
        if img_size.x <= 0.0 || img_size.y <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        painter.rect_filled(rect, 0.0, Color32::from_rgb(0x13, 0x14, 0x1A));
        let (target, uv) = fit_rect_and_uv(rect, img_size, mode);
        painter.image(texture.id(), target, uv, Color32::WHITE);
        let alpha = (dim.clamp(0.0, 1.0) * 255.0).round() as u8;
        if alpha > 0 {
            painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(0x13, 0x14, 0x1A, alpha));
        }
    }
}

fn decode_resized(path: &Path) -> Result<ColorImage, String> {
    let reader = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    let mut img = reader.decode().map_err(|e| e.to_string())?;
    if img.width() > MAX_BG_DIM || img.height() > MAX_BG_DIM {
        img = img.resize(MAX_BG_DIM, MAX_BG_DIM, FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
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
