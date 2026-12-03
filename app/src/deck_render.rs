//! Draws Stream Deck key images: the button color, its icon, its label and
//! a frame while it plays. Used for the decks and for the UI's deck view.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ab_glyph::{Font, FontRef, GlyphId, PxScale, ScaleFont};
use image::{Rgba, RgbaImage, imageops};

use crate::config::Config;

const DEFAULT_COLOR: &str = "#3b82f6";
const STOP_COLOR: &str = "#b91c1c";

/// What one key shows. Equal specs give equal images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySpec {
    pub color: [u8; 3],
    pub label: String,
    pub icon: Option<PathBuf>,
    pub playing: bool,
    /// The "Stop all" key.
    pub stop: bool,
}

/// The specs for every key of one deck (`None` = empty key).
pub fn deck_keys(
    config: &Config,
    playing: &BTreeSet<String>,
    serial: &str,
    key_count: u8,
) -> Vec<Option<KeySpec>> {
    let stop_key = config.settings.deck_stop_all_keys.get(serial).copied();
    (0..key_count)
        .map(|key| {
            if stop_key == Some(key) {
                return Some(KeySpec {
                    color: parse_color(STOP_COLOR),
                    label: "Stop all".into(),
                    icon: None,
                    playing: false,
                    stop: true,
                });
            }
            let b = config
                .buttons
                .iter()
                .find(|b| b.deck_keys.get(serial) == Some(&key))?;
            let label = if b.label.is_empty() {
                Path::new(&b.path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                b.label.clone()
            };
            Some(KeySpec {
                color: parse_color(if b.color.is_empty() {
                    DEFAULT_COLOR
                } else {
                    &b.color
                }),
                label,
                icon: b.icon.as_ref().filter(|i| !i.is_empty()).map(PathBuf::from),
                playing: playing.contains(&b.id),
                stop: false,
            })
        })
        .collect()
}

/// `#rrggbb` (or `#rgb`); anything else gives the default blue.
pub fn parse_color(s: &str) -> [u8; 3] {
    let hex = s.trim().trim_start_matches('#');
    let digits: Vec<u8> = hex
        .chars()
        .filter_map(|c| c.to_digit(16).map(|d| d as u8))
        .collect();
    match (hex.len(), digits.len()) {
        (6, 6) => [
            digits[0] * 16 + digits[1],
            digits[2] * 16 + digits[3],
            digits[4] * 16 + digits[5],
        ],
        (3, 3) => [digits[0] * 17, digits[1] * 17, digits[2] * 17],
        _ => [0x3b, 0x82, 0xf6],
    }
}

/// Decoded icon files, reloaded when the file changes.
#[derive(Default)]
pub struct IconCache {
    icons: HashMap<PathBuf, (Option<SystemTime>, Option<RgbaImage>)>,
}

impl IconCache {
    fn get(&mut self, path: &Path) -> Option<&RgbaImage> {
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let fresh = self.icons.get(path).is_some_and(|(t, _)| *t == mtime);
        if !fresh {
            let img = match image::open(path) {
                Ok(img) => Some(img.to_rgba8()),
                Err(e) => {
                    log::warn!("icon {}: {e}", path.display());
                    None
                }
            };
            self.icons.insert(path.to_path_buf(), (mtime, img));
        }
        self.icons.get(path).and_then(|(_, img)| img.as_ref())
    }
}

/// Renders one key at `w`×`h` pixels.
pub fn render_key(spec: &KeySpec, w: u32, h: u32, icons: &mut IconCache) -> RgbaImage {
    let [r, g, b] = spec.color;
    let mut img = RgbaImage::from_pixel(w, h, Rgba([r, g, b, 255]));
    let (wf, hf) = (w as f32, h as f32);

    let icon = spec.icon.as_deref().and_then(|p| icons.get(p));
    if let Some(icon) = icon {
        // Cover the key, centered, like CSS `object-fit: cover`.
        let s = (wf / icon.width() as f32).max(hf / icon.height() as f32);
        let (iw, ih) = (
            (icon.width() as f32 * s).round().max(1.0) as u32,
            (icon.height() as f32 * s).round().max(1.0) as u32,
        );
        let scaled = imageops::resize(icon, iw, ih, imageops::FilterType::Triangle);
        let x = (w as i64 - iw as i64) / 2;
        let y = (h as i64 - ih as i64) / 2;
        imageops::overlay(&mut img, &scaled, x, y);
        // Darken the bottom so the label stays readable.
        let top = hf * 0.35;
        for y in 0..h {
            let yf = y as f32 + 0.5;
            if yf <= top {
                continue;
            }
            let a = 0.8 * (yf - top) / (hf - top);
            for x in 0..w {
                blend(img.get_pixel_mut(x, y), [0, 0, 0], a);
            }
        }
    }

    if spec.stop {
        let s = (wf * 0.3).round() as u32;
        let x0 = (w - s) / 2;
        let y0 = (hf * 0.22).round() as u32;
        for y in y0..(y0 + s).min(h) {
            for x in x0..(x0 + s).min(w) {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
    }

    draw_label(&mut img, &spec.label, icon.is_some() || spec.stop);

    if spec.playing {
        // A canvas stroke of this width, half of which lies inside the key.
        let t = ((wf * 0.05).max(3.0) / 2.0).ceil() as u32;
        for y in 0..h {
            for x in 0..w {
                if x < t || y < t || x >= w - t || y >= h - t {
                    img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
                }
            }
        }
    }
    img
}

fn blend(px: &mut Rgba<u8>, color: [u8; 3], a: f32) {
    for i in 0..3 {
        px[i] = (px[i] as f32 * (1.0 - a) + color[i] as f32 * a).round() as u8;
    }
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// The UI's fonts: Ubuntu, with emoji fallbacks.
fn fonts() -> &'static [FontRef<'static>] {
    static FONTS: std::sync::OnceLock<Vec<FontRef<'static>>> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| {
        [
            epaint_default_fonts::UBUNTU_LIGHT,
            epaint_default_fonts::NOTO_EMOJI_REGULAR,
            epaint_default_fonts::EMOJI_ICON,
        ]
        .iter()
        .filter_map(|data| FontRef::try_from_slice(data).ok())
        .collect()
    })
}

/// The first font that has a glyph for `c`.
fn glyph_for(c: char) -> (usize, GlyphId) {
    let fonts = fonts();
    for (i, f) in fonts.iter().enumerate() {
        let id = f.glyph_id(c);
        if id.0 != 0 {
            return (i, id);
        }
    }
    (0, fonts[0].glyph_id(c))
}

/// ab_glyph scales by ascent-to-descent height; CSS sizes by the em square.
fn scale_for(font: &FontRef, px: f32) -> PxScale {
    let units_per_em = font.units_per_em().unwrap_or(1000.0);
    PxScale::from(px * font.height_unscaled() / units_per_em)
}

fn text_width(text: &str, px: f32) -> f32 {
    let fonts = fonts();
    let mut width = 0.0;
    let mut prev: Option<(usize, GlyphId)> = None;
    for c in text.chars() {
        let (fi, id) = glyph_for(c);
        let font = fonts[fi].as_scaled(scale_for(&fonts[fi], px));
        if let Some((pfi, pid)) = prev
            && pfi == fi
        {
            width += font.kern(pid, id);
        }
        width += font.h_advance(id);
        prev = Some((fi, id));
    }
    width
}

/// Breaks `text` into at most `max_lines` lines of `max_width`, like the old
/// canvas code: words wrap, an overlong word gets a line of its own, and a
/// cut-off last line ends in "…".
fn wrap(text: &str, px: f32, max_width: f32, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let test = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if line.is_empty() || text_width(&test, px) <= max_width {
            line = test;
        } else {
            lines.push(std::mem::replace(&mut line, word.to_string()));
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let last = &mut lines[max_lines - 1];
        let keep = last.chars().count().saturating_sub(2);
        *last = last.chars().take(keep).collect::<String>() + "…";
    }
    lines
}

/// Rasterizes `text` with its baseline at `y`, centered on `cx`, into an
/// alpha mask.
fn draw_line(mask: &mut [f32], w: u32, h: u32, text: &str, px: f32, cx: f32, y: f32) {
    let fonts = fonts();
    let mut x = cx - text_width(text, px) / 2.0;
    let mut prev: Option<(usize, GlyphId)> = None;
    for c in text.chars() {
        let (fi, id) = glyph_for(c);
        let font = fonts[fi].as_scaled(scale_for(&fonts[fi], px));
        if let Some((pfi, pid)) = prev
            && pfi == fi
        {
            x += font.kern(pid, id);
        }
        let glyph = id.with_scale_and_position(font.scale(), ab_glyph::point(x, y));
        if let Some(outline) = fonts[fi].outline_glyph(glyph) {
            let bounds = outline.px_bounds();
            outline.draw(|gx, gy, cov| {
                let px_x = bounds.min.x as i32 + gx as i32;
                let px_y = bounds.min.y as i32 + gy as i32;
                if px_x >= 0 && px_y >= 0 && (px_x as u32) < w && (px_y as u32) < h {
                    let i = px_y as usize * w as usize + px_x as usize;
                    mask[i] = (mask[i] + cov).min(1.0);
                }
            });
        }
        x += font.h_advance(id);
        prev = Some((fi, id));
    }
}

fn draw_label(img: &mut RgbaImage, label: &str, at_bottom: bool) {
    let (w, h) = img.dimensions();
    let (wf, hf) = (w as f32, h as f32);
    let px = (wf * 0.17).round();
    let lines = wrap(label, px, wf * 0.9, 3);
    if lines.is_empty() {
        return;
    }
    let lh = px * 1.1;
    let n = lines.len() as f32;
    let start_y = if at_bottom {
        hf - 6.0 - (n - 1.0) * lh
    } else {
        (hf - n * lh) / 2.0 + px * 0.85
    };
    let mut mask = vec![0.0f32; (w * h) as usize];
    for (i, line) in lines.iter().enumerate() {
        draw_line(&mut mask, w, h, line, px, wf / 2.0, start_y + i as f32 * lh);
    }
    // The font is a light weight; thicken it to the old semi-bold look.
    let mut bold = mask.clone();
    for y in 0..h as usize {
        for x in 1..w as usize {
            let i = y * w as usize + x;
            bold[i] = bold[i].max(mask[i - 1]);
        }
    }
    let shadow = blur(&bold, w as usize, h as usize, 2);
    for (i, px) in img.pixels_mut().enumerate() {
        blend(px, [0, 0, 0], shadow[i] * 0.7);
        blend(px, [255, 255, 255], bold[i]);
    }
}

/// Two box-blur passes of `r` pixels: close to the canvas' 3 px shadow blur.
fn blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let pass = |src: &[f32], horizontal: bool| -> Vec<f32> {
        let mut out = vec![0.0; src.len()];
        for y in 0..h {
            for x in 0..w {
                let (mut sum, mut n) = (0.0, 0.0);
                for d in -(r as i64)..=(r as i64) {
                    let (sx, sy) = if horizontal {
                        (x as i64 + d, y as i64)
                    } else {
                        (x as i64, y as i64 + d)
                    };
                    if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                        sum += src[sy as usize * w + sx as usize];
                    }
                    n += 1.0;
                }
                out[y * w + x] = sum / n;
            }
        }
        out
    };
    let mut out = src.to_vec();
    for _ in 0..2 {
        out = pass(&out, true);
        out = pass(&out, false);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(parse_color("#b91c1c"), [0xb9, 0x1c, 0x1c]);
        assert_eq!(parse_color("#fff"), [255, 255, 255]);
        assert_eq!(parse_color("nonsense"), [0x3b, 0x82, 0xf6]);
    }

    #[test]
    fn wrapping() {
        let px = 14.0;
        assert_eq!(wrap("Hi", px, 60.0, 3), vec!["Hi"]);
        let lines = wrap("one two three four five six seven eight", px, 60.0, 3);
        assert_eq!(lines.len(), 3);
        assert!(lines[2].ends_with('…'));
        // An overlong word stays whole on its own line.
        assert_eq!(wrap("Supercalifragilistic", px, 30.0, 3).len(), 1);
    }

    #[test]
    fn renders_at_size() {
        let spec = KeySpec {
            color: [10, 20, 30],
            label: "Applause 👏".into(),
            icon: None,
            playing: true,
            stop: false,
        };
        let img = render_key(&spec, 72, 72, &mut IconCache::default());
        assert_eq!(img.dimensions(), (72, 72));
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 255, 255]); // playing frame
        assert_eq!(img.get_pixel(36, 5).0, [10, 20, 30, 255]); // background
    }
}
