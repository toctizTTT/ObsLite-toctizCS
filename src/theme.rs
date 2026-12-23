//! Single Source of Truth for the Spatial Smoked Glass (visionOS-inspired) design system
//! with 6 switchable zero-allocation `ThemePreset` palettes.

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, FontId, Painter, Rect, Stroke, TextureId, pos2, vec2,
};

use crate::config::ThemePreset;

// ---------------------------------------------------------------------------
// Fixed Semantic & Radii Constants (consistent across all 6 themes)
// ---------------------------------------------------------------------------

pub const MODAL_RADIUS: u8 = 18;
pub const RAIL_RADIUS: u8 = 24;
pub const CARD_RADIUS: u8 = 16;
pub const CLIP_CARD_RADIUS: u8 = 14;
pub const CONTROL_RADIUS: u8 = 10;

pub const SPECULAR_RIM: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);
pub const SPECULAR_TOP_EDGE: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 48);
pub const CARD_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 24);
pub const CARD_BORDER_HOVER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 54);
pub const WELL_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 20);

pub const PILL_BTN: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 24);
pub const PILL_BTN_HOVER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);

pub const RED: Color32 = Color32::from_rgb(0xE3, 0x3B, 0x57);
pub const RECORDING: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x45);
pub const GREEN: Color32 = Color32::from_rgb(0x37, 0xD2, 0x47);
pub const YELLOW: Color32 = Color32::from_rgb(0xE5, 0xAF, 0x24);
pub const GOLD: Color32 = Color32::from_rgb(0xF0, 0xB2, 0x32);

pub const RED_DIM: Color32 = Color32::from_rgb(0x7D, 0x12, 0x24);
pub const YELLOW_DIM: Color32 = Color32::from_rgb(0x6E, 0x52, 0x0D);
pub const GREEN_DIM: Color32 = Color32::from_rgb(0x17, 0x64, 0x1E);

pub const AMBIENT_SIZE: [usize; 2] = [256, 144];

/// Complete palette resolved in `const fn` with zero heap allocation per frame.
#[derive(Clone, Copy)]
pub struct ThemePalette {
    pub ambient_top: Color32,
    pub ambient_bottom: Color32,
    pub void_bg: Color32,
    pub rail_tint: Color32,
    pub rail_solid: Color32,
    pub modal_tint: Color32,
    pub modal_solid: Color32,
    pub bar_tint: Color32,
    pub card_tint: Color32,
    pub card_solid: Color32,
    pub card_head_tint: Color32,
    pub card_head_solid: Color32,
    pub clip_card_fill: Color32,
    pub well_fill: Color32,
    pub well_solid: Color32,
    pub widget_inactive: Color32,
    pub widget_hovered: Color32,
    pub widget_active: Color32,
    pub widget_open: Color32,
    pub btn_dark: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_light: Color32,
    pub accent_soft: Color32,
    pub row: Color32,
    pub row_hover: Color32,
    pub text_main: Color32,
    pub text_sub: Color32,
    pub grey1: Color32,
    pub grey3: Color32,
}

#[inline]
const fn mix_u8(a: u8, b: u8, num: u16, den: u16) -> u8 {
    ((a as u16 * (den - num) + b as u16 * num) / den) as u8
}

#[inline]
const fn lighten(c: Color32, amount: u16) -> Color32 {
    Color32::from_rgb(mix_u8(c.r(), 255, amount, 100), mix_u8(c.g(), 255, amount, 100), mix_u8(c.b(), 255, amount, 100))
}

#[inline]
const fn darken(c: Color32, amount: u16) -> Color32 {
    Color32::from_rgb(mix_u8(c.r(), 0, amount, 100), mix_u8(c.g(), 0, amount, 100), mix_u8(c.b(), 0, amount, 100))
}

const fn make_palette(
    ambient_top: [u8; 3],
    ambient_bottom: [u8; 3],
    card_rgba: [u8; 4],
    accent_rgb: [u8; 3],
    text_main_rgb: [u8; 3],
    text_sub_rgb: [u8; 3],
) -> ThemePalette {
    let top = Color32::from_rgb(ambient_top[0], ambient_top[1], ambient_top[2]);
    let bottom = Color32::from_rgb(ambient_bottom[0], ambient_bottom[1], ambient_bottom[2]);
    let accent = Color32::from_rgb(accent_rgb[0], accent_rgb[1], accent_rgb[2]);
    let text_main = Color32::from_rgb(text_main_rgb[0], text_main_rgb[1], text_main_rgb[2]);
    let text_sub = Color32::from_rgb(text_sub_rgb[0], text_sub_rgb[1], text_sub_rgb[2]);

    let void_bg = darken(top, 18);
    let [cr, cg, cb, ca] = card_rgba;
    let solid = lighten(Color32::from_rgb(cr, cg, cb), 4);
    let head_base = lighten(solid, 6);
    let modal_solid = lighten(Color32::from_rgb(cr, cg, cb), 3);
    let well_base = darken(top, 35);
    let inactive = lighten(solid, 8);

    ThemePalette {
        ambient_top: top,
        ambient_bottom: bottom,
        void_bg,
        rail_tint: Color32::from_rgba_unmultiplied_const(head_base.r(), head_base.g(), head_base.b(), ca),
        rail_solid: Color32::from_rgba_unmultiplied_const(head_base.r(), head_base.g(), head_base.b(), 238),
        modal_tint: Color32::from_rgba_unmultiplied_const(modal_solid.r(), modal_solid.g(), modal_solid.b(), 228),
        modal_solid,
        bar_tint: Color32::from_rgba_unmultiplied_const(cr, cg, cb, ca.saturating_sub(10)),
        card_tint: Color32::from_rgba_unmultiplied_const(cr, cg, cb, ca),
        card_solid: Color32::from_rgba_unmultiplied_const(solid.r(), solid.g(), solid.b(), 238),
        card_head_tint: Color32::from_rgba_unmultiplied_const(head_base.r(), head_base.g(), head_base.b(), ca.saturating_add(10)),
        card_head_solid: Color32::from_rgba_unmultiplied_const(head_base.r(), head_base.g(), head_base.b(), 244),
        clip_card_fill: Color32::from_rgba_unmultiplied_const(well_base.r(), well_base.g(), well_base.b(), 202),
        well_fill: Color32::from_rgba_unmultiplied_const(well_base.r(), well_base.g(), well_base.b(), 154),
        well_solid: darken(well_base, 12),
        widget_inactive: inactive,
        widget_hovered: lighten(inactive, 9),
        widget_active: darken(inactive, 16),
        widget_open: lighten(inactive, 7),
        btn_dark: lighten(inactive, 2),
        accent,
        accent_hover: lighten(accent, 18),
        accent_light: lighten(accent, 34),
        accent_soft: Color32::from_rgba_unmultiplied_const(accent_rgb[0], accent_rgb[1], accent_rgb[2], 58),
        row: Color32::from_rgba_unmultiplied_const(accent_rgb[0], accent_rgb[1], accent_rgb[2], 42),
        row_hover: Color32::from_rgba_unmultiplied_const(accent_rgb[0], accent_rgb[1], accent_rgb[2], 74),
        text_main,
        text_sub,
        grey1: darken(text_sub, 25),
        grey3: lighten(solid, 18),
    }
}

/// Zero-allocation lookup for any of the 6 Spatial Glass theme presets.
pub const fn palette(preset: ThemePreset) -> ThemePalette {
    match preset {
        ThemePreset::ObsidianFrost => make_palette(
            [0x11, 0x13, 0x19],
            [0x1B, 0x1F, 0x2A],
            [17, 19, 25, 184],
            [0x4F, 0x8B, 0xFF],
            [0xF2, 0xF4, 0xF8],
            [0x99, 0xA1, 0xB3],
        ),
        ThemePreset::TwilightGlass => make_palette(
            [0x13, 0x11, 0x1F],
            [0x24, 0x1C, 0x38],
            [15, 13, 27, 184],
            [0x7C, 0x5C, 0xFF],
            [0xF3, 0xF2, 0xFA],
            [0xA7, 0xA2, 0xBD],
        ),
        ThemePreset::NordicSlate => make_palette(
            [0x12, 0x17, 0x1E],
            [0x1B, 0x26, 0x33],
            [19, 25, 34, 189],
            [0x4C, 0xA8, 0xD6],
            [0xED, 0xF3, 0xF8],
            [0x93, 0xA4, 0xB8],
        ),
        ThemePreset::MatchaCarbon => make_palette(
            [0x10, 0x15, 0x14],
            [0x18, 0x24, 0x21],
            [16, 22, 20, 191],
            [0x2F, 0xB8, 0x86],
            [0xEE, 0xF5, 0xF2],
            [0x92, 0xA8, 0xA0],
        ),
        ThemePreset::EspressoAmber => make_palette(
            [0x16, 0x13, 0x11],
            [0x24, 0x1D, 0x18],
            [22, 18, 16, 194],
            [0xD9, 0x8E, 0x32],
            [0xF6, 0xF1, 0xEB],
            [0xB0, 0xA3, 0x96],
        ),
        ThemePreset::ClassicYamiGlass => make_palette(
            [0x13, 0x14, 0x1A],
            [0x1E, 0x22, 0x2E],
            [29, 31, 38, 199],
            [0x3B, 0x63, 0xD6],
            [0xEC, 0xEE, 0xF4],
            [0x93, 0x99, 0xA8],
        ),
    }
}

/// Renders a calm, diffused ambient gradient matching `preset` into a tiny `256x144` RGBA
/// image (created once on startup or theme switch; 0 per-frame work).
pub fn build_ambient_image(preset: ThemePreset) -> ColorImage {
    let pal = palette(preset);
    let [w, h] = AMBIENT_SIZE;
    let mut pixels = Vec::with_capacity(w * h * 4);
    let ar = f32::from(pal.accent.r()) - f32::from(pal.ambient_bottom.r());
    let ag = f32::from(pal.accent.g()) - f32::from(pal.ambient_bottom.g());
    let ab = f32::from(pal.accent.b()) - f32::from(pal.ambient_bottom.b());

    for y in 0..h {
        let v = y as f32 / (h.saturating_sub(1).max(1)) as f32;
        for x in 0..w {
            let u = x as f32 / (w.saturating_sub(1).max(1)) as f32;
            let diag = (v * 0.72 + u * 0.28).clamp(0.0, 1.0);
            let mut r = f32::from(pal.ambient_top.r()) + (f32::from(pal.ambient_bottom.r()) - f32::from(pal.ambient_top.r())) * diag;
            let mut g = f32::from(pal.ambient_top.g()) + (f32::from(pal.ambient_bottom.g()) - f32::from(pal.ambient_top.g())) * diag;
            let mut b = f32::from(pal.ambient_top.b()) + (f32::from(pal.ambient_bottom.b()) - f32::from(pal.ambient_top.b())) * diag;

            // Gentle diffused corner light tinted by the theme accent (zero neon glare).
            let dx1 = (u - 0.16) * 1.45;
            let dy1 = v - 0.14;
            let glow1 = (-(dx1 * dx1 + dy1 * dy1) * 3.8).exp() * 0.11;
            let dx2 = (u - 0.86) * 1.35;
            let dy2 = v - 0.84;
            let glow2 = (-(dx2 * dx2 + dy2 * dy2) * 3.4).exp() * 0.08;
            let glow = glow1 + glow2;

            r += ar * glow;
            g += ag * glow;
            b += ab * glow;

            pixels.push(r.clamp(0.0, 255.0) as u8);
            pixels.push(g.clamp(0.0, 255.0) as u8);
            pixels.push(b.clamp(0.0, 255.0) as u8);
            pixels.push(255);
        }
    }
    ColorImage::from_rgba_unmultiplied(AMBIENT_SIZE, &pixels)
}

/// Applies Spatial Smoked Glass `Visuals` for `preset` (called only at startup and theme change).
pub fn apply_visuals(ctx: &egui::Context, preset: ThemePreset) {
    let pal = palette(preset);
    let mut v = egui::Visuals::dark();
    v.panel_fill = pal.void_bg;
    v.window_fill = pal.modal_solid;
    v.window_stroke = Stroke::new(1.0, SPECULAR_RIM);
    v.window_corner_radius = CornerRadius::same(MODAL_RADIUS);
    v.menu_corner_radius = CornerRadius::same(CONTROL_RADIUS);
    v.extreme_bg_color = pal.well_solid;
    v.faint_bg_color = pal.widget_inactive;
    v.selection.bg_fill = pal.accent;
    v.selection.stroke = Stroke::new(1.0, pal.text_main);
    v.hyperlink_color = pal.accent_light;
    v.widgets.noninteractive.bg_fill = pal.modal_solid;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, CARD_BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text_main);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    for (w, fill) in [
        (&mut v.widgets.inactive, pal.widget_inactive),
        (&mut v.widgets.hovered, pal.widget_hovered),
        (&mut v.widgets.active, pal.widget_active),
        (&mut v.widgets.open, pal.widget_open),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.corner_radius = CornerRadius::same(CONTROL_RADIUS);
        w.fg_stroke = Stroke::new(1.0, pal.text_main);
    }
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, WELL_BORDER);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, CARD_BORDER_HOVER);
    v.widgets.active.bg_stroke = Stroke::new(1.0, pal.accent);
    v.widgets.open.bg_stroke = Stroke::new(1.0, pal.accent_light);

    ctx.set_visuals(v);
    ctx.global_style_mut(|style| {
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(11.0));
        style.spacing.item_spacing = vec2(6.0, 4.0);
        style.spacing.button_padding = vec2(10.0, 4.0);
        style.spacing.interact_size.y = 24.0;
    });
    ctx.set_theme(egui::ThemePreference::Dark);
}

/// Paints a frosted dark glass panel. When `blurred` is `None` (default ambient backdrop or
/// `glass_blur == false`), skips drawing the extra backdrop texture pass to halve iGPU overdraw.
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
    if specular_top && panel_rect.width() > 16.0 {
        let inset = f32::from(cr.nw.max(cr.ne)).clamp(6.0, panel_rect.width() * 0.45);
        let left = panel_rect.left() + inset;
        let right = panel_rect.right() - inset;
        if right > left + 4.0 {
            let y = panel_rect.top() + 1.0;
            painter.line_segment([pos2(left, y), pos2(right, y)], Stroke::new(1.0, SPECULAR_TOP_EDGE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

    #[test]
    fn paint_glass_panel_narrow_width_never_panics() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_glass_panel(
                ui.painter(),
                egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(10.0, 20.0)),
                CornerRadius::same(16),
                Color32::from_rgba_unmultiplied(20, 20, 30, 180),
                SPECULAR_RIM,
                None,
                true,
            );
            paint_glass_panel(
                ui.painter(),
                egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(0.0, 0.0)),
                CornerRadius::same(16),
                Color32::BLACK,
                SPECULAR_RIM,
                None,
                true,
            );
        });
        output.textures_delta.clear();
    }
}
