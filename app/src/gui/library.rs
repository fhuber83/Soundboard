//! The library: a grid of button tiles.

use std::time::Instant;

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};

use crate::config::{Button, MediaKind};

use super::model::{self, DragItem, KeyRef, Occupant};
use super::theme;
use super::ui::{FLASH_TIME, Link, SoundboardUi};

const MIN_TILE_W: f32 = 150.0;
const GAP: f32 = 12.0;
const RADIUS: u8 = 12;

impl SoundboardUi {
    pub(super) fn library(&mut self, ui: &mut egui::Ui) {
        // Dropping a deck key anywhere on the library clears it.
        let zone = ui.interact(ui.max_rect(), egui::Id::unique("library-drop"), Sense::hover());
        let key_over = zone
            .dnd_hover_payload::<DragItem>()
            .is_some_and(|p| matches!(*p, DragItem::Key { .. }));
        if let Some(p) = zone.dnd_release_payload::<DragItem>()
            && let DragItem::Key { at, .. } = &*p
        {
            model::clear_key(&mut self.config, &at.serial, at.key);
            self.save();
        }

        if self.config.buttons.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.heading("No sounds yet");
                ui.label("Drop audio or video files onto this window, or click + Add.");
                ui.label(
                    RichText::new("Audio: mp3, wav, ogg, flac, m4a/aac · Video: mp4, webm, mkv, mov")
                        .color(theme::muted(ui.visuals())),
                );
            });
        } else {
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| self.grid(ui));
        }

        if key_over {
            let r = ui.max_rect();
            let p = ui.painter();
            p.rect_filled(r, 12, theme::OK.gamma_multiply(0.12));
            p.rect_stroke(r, 12, Stroke::new(2.0, theme::OK), StrokeKind::Inside);
            p.text(
                r.center(),
                Align2::CENTER_CENTER,
                "Drop here to clear the key",
                FontId::proportional(18.0),
                ui.visuals().strong_text_color(),
            );
        }
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let cols = (((width + GAP) / (MIN_TILE_W + GAP)).floor() as usize).max(1);
        let tile_w = (width - GAP * (cols - 1) as f32) / cols as f32;
        let tile = Vec2::new(tile_w, tile_w * 0.8);
        let rows = self.config.buttons.len().div_ceil(cols);
        let (area, _) = ui.allocate_exact_size(
            Vec2::new(width, rows as f32 * (tile.y + GAP) - GAP),
            Sense::hover(),
        );

        let mut reorder = None;
        let mut trigger = None;
        let mut edit = None;
        for i in 0..self.config.buttons.len() {
            let (row, col) = (i / cols, i % cols);
            let rect = Rect::from_min_size(
                area.min + Vec2::new(col as f32 * (tile.x + GAP), row as f32 * (tile.y + GAP)),
                tile,
            );
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let b = self.config.buttons[i].clone();
            let id = egui::Id::unique(("tile", &b.id));
            let resp = ui.interact(rect, id, Sense::click_and_drag());
            resp.dnd_set_drag_payload(DragItem::Button(b.id.clone()));
            let dragged = egui::DragAndDrop::payload::<DragItem>(ui.ctx());
            let drop_ok = resp
                .dnd_hover_payload::<DragItem>()
                .is_some_and(|p| matches!(&*p, DragItem::Button(o) if *o != b.id));
            if let Some(p) = resp.dnd_release_payload::<DragItem>()
                && let DragItem::Button(o) = &*p
                && *o != b.id
            {
                reorder = Some((o.clone(), b.id.clone()));
            }
            if resp.hovered() && dragged.is_none() {
                self.link_next = Some(Link::Button(b.id.clone()));
            }

            // The edit button (on top of the tile, so it gets the click).
            let edit_rect =
                Rect::from_min_size(Pos2::new(rect.right() - 34.0, rect.top() + 6.0), Vec2::splat(28.0));
            let edit_resp = ui.interact(edit_rect, id.with("edit"), Sense::click());
            if edit_resp.clicked() || resp.secondary_clicked() {
                edit = Some(b.id.clone());
            } else if resp.clicked() {
                trigger = Some(b.id.clone());
            }

            let is_src = dragged
                .as_deref()
                .is_some_and(|p| *p == DragItem::Button(b.id.clone()));
            self.paint_tile(ui, rect, &b, drop_ok, is_src);
            if (resp.hovered() || edit_resp.hovered()) && dragged.is_none() {
                let p = ui.painter();
                let fill = if edit_resp.hovered() {
                    Color32::from_black_alpha(150)
                } else {
                    Color32::from_black_alpha(90)
                };
                p.rect_filled(edit_rect, 8, fill);
                p.text(edit_rect.center(), Align2::CENTER_CENTER, "✏", FontId::proportional(15.0), Color32::WHITE);
                edit_resp.on_hover_text("Edit");
            }
            resp.on_hover_text_at_pointer(b.path.clone());
        }

        if let Some((from, to)) = reorder
            && model::reorder(&mut self.config, &from, &to)
        {
            self.save();
        }
        if let Some(id) = trigger {
            self.core.trigger(&id);
        }
        if let Some(id) = edit {
            self.open_editor(&id);
        }
    }

    fn paint_tile(&mut self, ui: &egui::Ui, rect: Rect, b: &Button, drop_ok: bool, is_src: bool) {
        let painter = ui.painter_at(rect.expand(16.0));
        let radius = CornerRadius::same(RADIUS);
        let base = theme::button_color(&b.color);
        let playing = self.playing.contains(&b.id);
        let mut fill = base;
        if b.path.is_empty() {
            // No file: grayed out.
            let gray = (fill.r() as u16 + fill.g() as u16 + fill.b() as u16) / 3;
            fill = fill
                .lerp_to_gamma(Color32::from_gray(gray as u8), 0.8)
                .gamma_multiply(0.7);
        }
        if let Some(t) = self.flashes.get(&b.id) {
            let k = 1.0 - (Instant::now() - *t).as_secs_f32() / FLASH_TIME.as_secs_f32();
            fill = fill.lerp_to_gamma(Color32::WHITE, 0.45 * k.clamp(0.0, 1.0));
            ui.ctx().request_repaint();
        }
        if is_src {
            fill = fill.gamma_multiply(0.4);
        }

        if playing {
            painter.add(
                egui::epaint::Shadow {
                    offset: [0, 0],
                    blur: 24,
                    spread: 3,
                    color: base.gamma_multiply(0.7),
                }
                .as_shape(rect, radius),
            );
        }
        painter.rect_filled(rect, radius, fill);

        let icon = b
            .icon
            .as_deref()
            .and_then(|p| self.textures.icon(ui.ctx(), p));
        if let Some(tex) = &icon {
            theme::paint_cover(&painter, rect, radius, tex);
            if is_src {
                painter.rect_filled(rect, radius, Color32::from_black_alpha(150));
            }
            theme::bottom_shade(&painter, rect, radius);
        }

        // Badges (top left).
        let mut badges: Vec<(String, String)> = Vec::new();
        if b.kind == MediaKind::Video {
            badges.push(("▶ video".into(), String::new()));
        }
        if let Some(h) = &b.hotkey {
            badges.push((model::pretty_hotkey(h), "Hotkey".into()));
        }
        for (serial, key) in &b.deck_keys {
            let deck = self.decks.iter().find(|d| &d.serial == serial);
            let multi = self.decks.len() > 1 || deck.is_none();
            let name = deck.map_or("?", |d| model::deck_model(&d.model));
            badges.push((
                if multi {
                    format!("SD {name} {}", key + 1)
                } else {
                    format!("SD {}", key + 1)
                },
                String::new(),
            ));
        }
        if b.looped {
            badges.push(("⟳".into(), String::new()));
        }
        if b.cached && b.kind == MediaKind::Audio {
            badges.push(("⚡".into(), String::new()));
        }
        let mut at = Pos2::new(rect.left() + 8.0, rect.top() + 8.0);
        let max_x = rect.right() - 38.0;
        for (text, _) in badges {
            let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), Color32::WHITE);
            let size = galley.size() + Vec2::new(12.0, 2.0);
            if at.x + size.x > max_x && at.x > rect.left() + 8.0 {
                at = Pos2::new(rect.left() + 8.0, at.y + size.y + 4.0);
            }
            let r = Rect::from_min_size(at, size);
            painter.rect_filled(r, 6, Color32::from_black_alpha(90));
            painter.galley(at + Vec2::new(6.0, 1.0), galley, Color32::WHITE);
            at.x += size.x + 4.0;
        }

        // Label (bottom left).
        let mut label = model::button_label(b);
        if playing {
            label.push_str(" ♪");
        }
        let mut job = egui::text::LayoutJob::simple(
            label,
            FontId::proportional(15.0),
            Color32::WHITE,
            rect.width() - 20.0,
        );
        job.wrap.max_rows = 3;
        let galley = painter.layout_job(job);
        let pos = Pos2::new(rect.left() + 10.0, rect.bottom() - 10.0 - galley.size().y);
        painter.galley(pos + Vec2::new(0.0, 1.0), galley.clone(), Color32::from_black_alpha(140));
        painter.galley(pos, galley, Color32::WHITE);

        // Outline: drop target > linked > playing.
        let linked = matches!(&self.link, Some(Link::Key(KeyRef { serial, key }))
            if model::occupant(&self.config, serial, *key) == Some(Occupant::Button(b.id.clone())));
        let stroke = if drop_ok {
            Some(Stroke::new(3.0, theme::OK))
        } else if linked {
            Some(Stroke::new(2.0, ui.visuals().strong_text_color()))
        } else if playing {
            Some(Stroke::new(2.0, Color32::WHITE))
        } else {
            None
        };
        if let Some(s) = stroke {
            painter.rect_stroke(rect, radius, s, StrokeKind::Inside);
        }
    }
}
