//! Colors and small drawing helpers, matching the old web UI's look.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{
    Color32, CornerRadius, Frame, Painter, Pos2, Rect, Response, Stroke, TextureHandle, Visuals,
};

use crate::deck_render::parse_color;

pub const PRIMARY: Color32 = Color32::from_rgb(0x3b, 0x82, 0xf6);
pub const DANGER: Color32 = Color32::from_rgb(0xef, 0x44, 0x44);
pub const OK: Color32 = Color32::from_rgb(0x10, 0xb9, 0x81);
pub const WARN: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
/// The "Stop all" key's red, as on the deck (`deck_render::STOP_COLOR`).
pub const STOP: Color32 = Color32::from_rgb(0xb9, 0x1c, 0x1c);

const DARK_BG: Color32 = Color32::from_rgb(0x0f, 0x12, 0x18);
const DARK_PANEL: Color32 = Color32::from_rgb(0x17, 0x1b, 0x23);
const DARK_PANEL2: Color32 = Color32::from_rgb(0x1f, 0x24, 0x30);
const DARK_BORDER: Color32 = Color32::from_rgb(0x2a, 0x30, 0x40);
const LIGHT_BG: Color32 = Color32::from_rgb(0xf3, 0xf5, 0xf9);
const LIGHT_PANEL2: Color32 = Color32::from_rgb(0xee, 0xf1, 0xf6);
const LIGHT_BORDER: Color32 = Color32::from_rgb(0xd6, 0xdb, 0xe5);

pub fn apply(ctx: &egui::Context) {
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        let v = &mut s.visuals;
        v.panel_fill = DARK_BG;
        v.window_fill = DARK_PANEL;
        v.extreme_bg_color = DARK_PANEL2;
        v.faint_bg_color = DARK_PANEL2;
        v.window_stroke = Stroke::new(1.0, DARK_BORDER);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, DARK_BORDER);
        v.widgets.inactive.weak_bg_fill = DARK_PANEL2;
        v.widgets.inactive.bg_fill = DARK_PANEL2;
        style_common(s);
    });
    ctx.style_mut_of(egui::Theme::Light, |s| {
        let v = &mut s.visuals;
        v.panel_fill = LIGHT_BG;
        v.window_fill = Color32::WHITE;
        v.extreme_bg_color = LIGHT_PANEL2;
        v.window_stroke = Stroke::new(1.0, LIGHT_BORDER);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LIGHT_BORDER);
        style_common(s);
    });
}

fn style_common(s: &mut egui::Style) {
    s.visuals.selection.bg_fill = PRIMARY;
    s.visuals.hyperlink_color = PRIMARY;
    s.visuals.window_corner_radius = CornerRadius::same(12);
    for w in [
        &mut s.visuals.widgets.inactive,
        &mut s.visuals.widgets.hovered,
        &mut s.visuals.widgets.active,
        &mut s.visuals.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(7);
    }
    s.spacing.button_padding = egui::vec2(10.0, 5.0);
    s.spacing.item_spacing = egui::vec2(8.0, 8.0);
    s.spacing.slider_width = 110.0;
    s.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::proportional(14.0),
    );
    s.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::proportional(14.0),
    );
}

fn panel(v: &Visuals) -> Color32 {
    if v.dark_mode { DARK_PANEL } else { Color32::WHITE }
}

fn border(v: &Visuals) -> Color32 {
    if v.dark_mode { DARK_BORDER } else { LIGHT_BORDER }
}

pub fn muted(v: &Visuals) -> Color32 {
    if v.dark_mode {
        Color32::from_rgb(0x8b, 0x93, 0xa7)
    } else {
        Color32::from_rgb(0x5d, 0x65, 0x78)
    }
}

pub fn bar_frame(v: &Visuals) -> Frame {
    Frame::new()
        .fill(panel(v))
        .inner_margin(egui::Margin::symmetric(16, 10))
        .stroke(Stroke::new(1.0, border(v)))
}

pub fn pane_frame(v: &Visuals) -> Frame {
    Frame::new().fill(panel(v)).inner_margin(16)
}

pub fn banner_frame(v: &Visuals) -> Frame {
    Frame::new()
        .fill(panel(v).lerp_to_gamma(WARN, 0.15))
        .inner_margin(egui::Margin::symmetric(16, 8))
        .stroke(Stroke::new(1.0, WARN.gamma_multiply(0.4)))
}

/// A status chip: `Some(true)` green, `Some(false)` amber, `None` neutral.
pub fn chip(ui: &mut egui::Ui, text: &str, ok: Option<bool>) -> Response {
    let v = ui.visuals();
    let (fg, stroke) = match ok {
        Some(true) => (OK, OK.gamma_multiply(0.5)),
        Some(false) => (WARN, WARN.gamma_multiply(0.5)),
        None => (muted(v), border(v)),
    };
    Frame::new()
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(egui::Margin::symmetric(10, 3))
        .show(ui, |ui| ui.label(egui::RichText::new(text).size(12.5).color(fg)))
        .response
}

/// A button's color; the default blue if it can't be parsed.
pub fn button_color(hex: &str) -> Color32 {
    let [r, g, b] = parse_color(if hex.is_empty() { "#3b82f6" } else { hex });
    Color32::from_rgb(r, g, b)
}

/// "#rrggbb" for a color.
pub fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Paints `tex` covering `rect` (cropped to its aspect ratio).
pub fn paint_cover(painter: &Painter, rect: Rect, radius: CornerRadius, tex: &TextureHandle) {
    let [tw, th] = tex.resolution().map(|s| s as f32);
    let (ra, ta) = (rect.width() / rect.height(), tw / th);
    let uv = if ta > ra {
        let w = ra / ta;
        Rect::from_min_max(Pos2::new((1.0 - w) / 2.0, 0.0), Pos2::new((1.0 + w) / 2.0, 1.0))
    } else {
        let h = ta / ra;
        Rect::from_min_max(Pos2::new(0.0, (1.0 - h) / 2.0), Pos2::new(1.0, (1.0 + h) / 2.0))
    };
    painter.add(
        egui::epaint::RectShape::filled(rect, radius, Color32::WHITE).with_texture(tex.id(), uv),
    );
}

/// The dark gradient at the bottom of a tile with an icon, so the label
/// stays readable.
pub fn bottom_shade(painter: &Painter, rect: Rect, radius: CornerRadius) {
    let r = radius.sw as f32;
    let dark = Color32::from_black_alpha(190);
    let top = rect.top() + rect.height() * 0.4;
    let bottom = rect.bottom() - r;
    let mut mesh = Mesh::default();
    let v = |x: f32, y: f32, c: Color32| Vertex {
        pos: Pos2::new(x, y),
        uv: WHITE_UV,
        color: c,
    };
    mesh.vertices.extend([
        v(rect.left(), top, Color32::TRANSPARENT),
        v(rect.right(), top, Color32::TRANSPARENT),
        v(rect.right(), bottom, dark),
        v(rect.left(), bottom, dark),
    ]);
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    painter.add(mesh);
    let foot = Rect::from_min_max(Pos2::new(rect.left(), bottom), rect.max);
    painter.rect_filled(
        foot,
        CornerRadius {
            nw: 0,
            ne: 0,
            sw: radius.sw,
            se: radius.se,
        },
        dark,
    );
}

/// The app's mark: four rounded squares.
pub fn logo(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
    let p = ui.painter();
    let s = 8.5;
    for (i, c) in [PRIMARY, Color32::from_rgb(0x8b, 0x5c, 0xf6), OK, WARN].into_iter().enumerate() {
        let min = rect.min + egui::vec2((i % 2) as f32 * (s + 2.5), (i / 2) as f32 * (s + 2.5));
        p.rect_filled(Rect::from_min_size(min, egui::vec2(s, s)), 2, c);
    }
}
