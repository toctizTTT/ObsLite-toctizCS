//! Single Source of Truth for the Spatial Smoked Glass (visionOS-inspired) design system.
//!
//! All backdrop, shell, bento card, pill control, and semantic colors live here so
//! `app.rs`, `clips.rs`, and `bg.rs` share identical materials, radii, and contrast ratios.

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, FontId, Painter, Rect, Stroke, TextureId, pos2, vec2,
};

// ---------------------------------------------------------------------------
// Tier 0: Ambient Backdrop
// ---------------------------------------------------------------------------

pub const AMBIENT_TOP: Color32 = Color32::from_rgb(0x14, 0x12, 0x22);
pub const AMBIENT_BOTTOM: Color32 = Color32::from_rgb(0x1E, 0x18, 0x33);
pub const VOID_BG: Color32 = Color32::from_rgb(0x11, 0x10, 0x1C);

// ---------------------------------------------------------------------------
// Tier 1: Outer Frosted Shell, Floating Rail, Modals, Specular Rim
// ---------------------------------------------------------------------------

pub const MODAL_RADIUS: u8 = 18;
pub const RAIL_RADIUS: u8 = 24;

pub const RAIL_TINT: Color32 = Color32::from_rgba_unmultiplied_const(24, 21, 40, 184);
pub const RAIL_SOLID: Color32 = Color32::from_rgba_unmultiplied_const(26, 24, 42, 238);
pub const MODAL_TINT: Color32 = Color32::from_rgba_unmultiplied_const(19, 17, 33, 226);
pub const MODAL_SOLID: Color32 = Color32::from_rgb(22, 20, 36);
pub const BAR_TINT: Color32 = Color32::from_rgba_unmultiplied_const(15, 13, 27, 172);

pub const SPECULAR_RIM: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);
pub const SPECULAR_TOP_EDGE: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 48);

// ---------------------------------------------------------------------------
// Tier 2: Inner Smoked Bento Cards (Docks, Preview Card, Clips Cards)
// ---------------------------------------------------------------------------

pub const CARD_RADIUS: u8 = 16;
pub const CLIP_CARD_RADIUS: u8 = 14;

pub const CARD_TINT: Color32 = Color32::from_rgba_unmultiplied_const(15, 13, 27, 178);
pub const CARD_SOLID: Color32 = Color32::from_rgba_unmultiplied_const(22, 20, 36, 238);
pub const CARD_HEAD_TINT: Color32 = Color32::from_rgba_unmultiplied_const(26, 23, 44, 190);
pub const CARD_HEAD_SOLID: Color32 = Color32::from_rgba_unmultiplied_const(29, 26, 48, 244);
pub const CARD_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 24);
pub const CARD_BORDER_HOVER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 52);

// ---------------------------------------------------------------------------
// Tier 3: Controls, Recessed Wells, Pills, Text & Semantics
// ---------------------------------------------------------------------------

pub const CONTROL_RADIUS: u8 = 10;

pub const WELL_FILL: Color32 = Color32::from_rgba_unmultiplied_const(8, 7, 16, 150);
pub const WELL_SOLID: Color32 = Color32::from_rgb(12, 11, 22);
pub const WELL_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 20);

pub const PILL_BTN: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 24);
pub const PILL_BTN_HOVER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);

pub const ACCENT: Color32 = Color32::from_rgb(0x7C, 0x5C, 0xFF);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x92, 0x77, 0xFF);
pub const ACCENT_LIGHT: Color32 = Color32::from_rgb(0xA9, 0x94, 0xFF);
pub const ACCENT_SOFT: Color32 = Color32::from_rgba_unmultiplied_const(0x7C, 0x5C, 0xFF, 58);

pub const TEXT_MAIN: Color32 = Color32::from_rgb(0xF3, 0xF4, 0xF8);
pub const TEXT_SUB: Color32 = Color32::from_rgb(0xA6, 0xA2, 0xBC);

pub const RED: Color32 = Color32::from_rgb(0xE3, 0x3B, 0x57);
pub const RECORDING: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x45);
pub const GREEN: Color32 = Color32::from_rgb(0x37, 0xD2, 0x47);
pub const YELLOW: Color32 = Color32::from_rgb(0xE5, 0xAF, 0x24);
pub const GOLD: Color32 = Color32::from_rgb(0xF0, 0xB2, 0x32);

pub const RED_DIM: Color32 = Color32::from_rgb(0x7D, 0x12, 0x24);
pub const YELLOW_DIM: Color32 = Color32::from_rgb(0x6E, 0x52, 0x0D);
pub const GREEN_DIM: Color32 = Color32::from_rgb(0x17, 0x64, 0x1E);

pub const ROW: Color32 = Color32::from_rgba_unmultiplied_const(0x7C, 0x5C, 0xFF, 38);
pub const ROW_HOVER: Color32 = Color32::from_rgba_unmultiplied_const(0x7C, 0x5C, 0xFF, 68);

pub const GREY1: Color32 = Color32::from_rgb(0x74, 0x70, 0x8E);
pub const GREY3: Color32 = Color32::from_rgb(0x4E, 0x4A, 0x66);

pub const AMBIENT_SIZE: [usize; 2] = [256, 144];

/// Renders the subtle `#141222` -> `#1E1833` dark twilight ambient backdrop once into a
/// small `256x144` RGBA image (zero per-frame overhead, no neon glare).
pub fn build_ambient_image() -> ColorImage {
    let [w, h] = AMBIENT_SIZE;
    let mut pixels = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let v = y as f32 / (h.saturating_sub(1).max(1)) as f32;
        for x in 0..w {
            let u = x as f32 / (w.saturating_sub(1).max(1)) as f32;
            // Base vertical/diagonal gradient from AMBIENT_TOP (#141222) to AMBIENT_BOTTOM (#1E1833).
            let diag = (v * 0.72 + u * 0.28).clamp(0.0, 1.0);
            let mut r = f32::from(AMBIENT_TOP.r()) + (f32::from(AMBIENT_BOTTOM.r()) - f32::from(AMBIENT_TOP.r())) * diag;
            let mut g = f32::from(AMBIENT_TOP.g()) + (f32::from(AMBIENT_BOTTOM.g()) - f32::from(AMBIENT_TOP.g())) * diag;
            let mut b = f32::from(AMBIENT_TOP.b()) + (f32::from(AMBIENT_BOTTOM.b()) - f32::from(AMBIENT_TOP.b())) * diag;

            // Very soft diffused light source top-left (muted indigo).
            let dx1 = (u - 0.18) * 1.45;
            let dy1 = u_dist(v - 0.14);
            let glow1 = (-(dx1 * dx1 + dy1 * dy1) * 3.8).exp() * 0.16;
            r += 78.0 * glow1;
            g += 62.0 * glow1;
            b += 148.0 * glow1;

            // Gentle counter-balance ambient fill bottom-right (muted plum-slate).
            let dx2 = (u - 0.84) * 1.35;
            let dy2 = v - 0.82;
            let glow2 = (-(dx2 * dx2 + dy2 * dy2) * 3.2).exp() * 0.12;
            r += 64.0 * glow2;
            g += 46.0 * glow2;
            b += 110.0 * glow2;

            pixels.push(r.clamp(0.0, 255.0) as u8);
            pixels.push(g.clamp(0.0, 255.0) as u8);
            pixels.push(b.clamp(0.0, 255.0) as u8);
            pixels.push(255);
        }
    }
    ColorImage::from_rgba_unmultiplied(AMBIENT_SIZE, &pixels)
}

#[inline]
fn u_dist(d: f32) -> f32 {
    d
}

/// Applies the Spatial Smoked Glass `Visuals` and spacing tokens to an `egui::Context`.
pub fn apply_visuals(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = VOID_BG;
    v.window_fill = MODAL_SOLID;
    v.window_stroke = Stroke::new(1.0, SPECULAR_RIM);
    v.window_corner_radius = CornerRadius::same(MODAL_RADIUS);
    v.menu_corner_radius = CornerRadius::same(CONTROL_RADIUS);
    v.extreme_bg_color = WELL_SOLID;
    v.faint_bg_color = Color32::from_rgb(0x1C, 0x1A, 0x2E);
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = Stroke::new(1.0, TEXT_MAIN);
    v.hyperlink_color = ACCENT_LIGHT;
    v.widgets.noninteractive.bg_fill = MODAL_SOLID;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, CARD_BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_MAIN);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    for (w, fill) in [
        (&mut v.widgets.inactive, Color32::from_rgb(0x2A, 0x27, 0x40)),
        (&mut v.widgets.hovered, Color32::from_rgb(0x38, 0x34, 0x54)),
        (&mut v.widgets.active, Color32::from_rgb(0x22, 0x1F, 0x36)),
        (&mut v.widgets.open, Color32::from_rgb(0x35, 0x31, 0x50)),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.corner_radius = CornerRadius::same(CONTROL_RADIUS);
        w.fg_stroke = Stroke::new(1.0, TEXT_MAIN);
    }
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, WELL_BORDER);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, CARD_BORDER_HOVER);
    v.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    v.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT_LIGHT);

    ctx.set_visuals(v);
    ctx.global_style_mut(|style| {
        // egui's small text is 9 px, hard to read in the status bar and notes; keep compact metrics.
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(11.0));
        style.spacing.item_spacing = vec2(6.0, 4.0);
        style.spacing.button_padding = vec2(10.0, 4.0);
        style.spacing.interact_size.y = 24.0;
    });
    ctx.set_theme(egui::ThemePreference::Dark);
}

/// Paints a frosted dark glass panel using an already pre-blurred backdrop texture
/// (0ms per-frame blur), tinted smoked glass fill, specular rim stroke, and optional top highlight.
#[allow(clippy::too_many_arguments)]
pub fn paint_glass_panel(
    painter: &Painter,
    panel_rect: Rect,
    rounding: impl Into<CornerRadius>,
    tint: Color32,
    border: Color32,
    blurred: Option<(TextureId, Rect)>,
    specular_top: bool,
) {
    if panel_rect.width() <= 0.5 || panel_rect.height() <= 0.5 {
        return;
    }
    let cr: CornerRadius = rounding.into();
    if let Some((tex_id, panel_uv)) = blurred {
        let shape = egui::epaint::RectShape::filled(panel_rect, cr, Color32::from_rgb(205, 205, 215))
            .with_texture(tex_id, panel_uv);
        painter.add(shape);
    }
    painter.rect_filled(panel_rect, cr, tint);
    painter.rect_stroke(panel_rect, cr, Stroke::new(1.0, border), egui::StrokeKind::Inside);
    if specular_top {
        let inset = f32::from(cr.nw.max(cr.ne)).clamp(6.0, panel_rect.width() * 0.45);
        let left = panel_rect.left() + inset;
        let right = panel_rect.right() - inset;
        if right > left + 4.0 {
            let y = panel_rect.top() + 1.0;
            painter.line_segment([pos2(left, y), pos2(right, y)], Stroke::new(1.0, SPECULAR_TOP_EDGE));
        }
    }
}
