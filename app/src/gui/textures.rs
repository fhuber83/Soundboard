//! GPU textures for the UI: button icons (tiles, ghosts) and the deck key
//! previews, which are rendered exactly like the device's keys.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use egui::{ColorImage, TextureHandle, TextureOptions};

use crate::deck_render::{IconCache, KeySpec, render_key};

/// Longest side of an icon texture.
const ICON_SIZE: u32 = 256;

#[derive(Default)]
pub struct Textures {
    icons: HashMap<PathBuf, (Option<SystemTime>, Option<TextureHandle>)>,
    keys: HashMap<(String, u8), (KeySpec, TextureHandle)>,
    key_icons: IconCache,
}

fn to_color_image(img: &image::RgbaImage) -> ColorImage {
    ColorImage::from_rgba_unmultiplied(
        [img.width() as usize, img.height() as usize],
        img.as_raw(),
    )
}

impl Textures {
    /// An icon file as a texture (reloaded when the file changes); `None`
    /// if it can't be read.
    pub fn icon(&mut self, ctx: &egui::Context, path: &str) -> Option<TextureHandle> {
        if path.is_empty() {
            return None;
        }
        let path = Path::new(path);
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some((t, tex)) = self.icons.get(path)
            && *t == mtime
        {
            return tex.clone();
        }
        let tex = match image::open(path) {
            Ok(img) => {
                let img = img.thumbnail(ICON_SIZE, ICON_SIZE).to_rgba8();
                Some(ctx.load_texture(
                    path.display().to_string(),
                    to_color_image(&img),
                    TextureOptions::LINEAR,
                ))
            }
            Err(e) => {
                log::warn!("icon {}: {e}", path.display());
                None
            }
        };
        self.icons.insert(path.to_path_buf(), (mtime, tex.clone()));
        tex
    }

    /// The preview of a deck key, re-rendered when what it shows changes.
    pub fn key(
        &mut self,
        ctx: &egui::Context,
        serial: &str,
        key: u8,
        spec: &KeySpec,
        size: (usize, usize),
    ) -> TextureHandle {
        let slot = (serial.to_string(), key);
        if let Some((s, tex)) = self.keys.get(&slot)
            && s == spec
        {
            return tex.clone();
        }
        let img = render_key(spec, size.0 as u32, size.1 as u32, &mut self.key_icons);
        let tex = ctx.load_texture(
            format!("deck-{serial}-{key}"),
            to_color_image(&img),
            TextureOptions::LINEAR,
        );
        self.keys.insert(slot, (spec.clone(), tex.clone()));
        tex
    }

    /// Forgets the preview of an empty key.
    pub fn clear_key(&mut self, serial: &str, key: u8) {
        self.keys.remove(&(serial.to_string(), key));
    }
}
