//! The Stream Deck pane (right side of the split view): a live picture of
//! each connected deck, with drag and drop to assign keys.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};

use crate::deck_render::deck_keys;

use super::model::{self, DragItem, KeyRef, Occupant};
use super::theme;
use super::ui::{Link, SoundboardUi};

const KEY_MAX: f32 = 72.0;
const PAD: f32 = 14.0;

impl SoundboardUi {
    pub(super) fn deck_pane(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Stream Deck");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let chip = egui::Frame::new()
                    .fill(theme::STOP)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| ui.label(RichText::new("■ Stop all").color(Color32::WHITE)))
                    .response;
                let chip = ui.interact(chip.rect, egui::Id::unique("stop-chip"), Sense::drag());
                chip.dnd_set_drag_payload(DragItem::Stop);
                if chip.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                }
                chip.on_hover_text("Drag onto a key to make it the \"Stop all\" key");
            });
        });
        ui.add_space(4.0);

        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for i in 0..self.decks.len() {
                self.deck(ui, i);
                ui.add_space(12.0);
            }
            ui.label(
                RichText::new(
                    "Drag sounds from the library onto a key. Drag keys to move or swap them, \
                     hold Ctrl to copy one to another deck, or drop a key on the library to \
                     clear it. Files from your file manager can be dropped straight onto a key.",
                )
                .small()
                .color(theme::muted(ui.visuals())),
            );
        });
    }

    fn deck(&mut self, ui: &mut egui::Ui, index: usize) {
        let deck = self.decks[index].clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new(model::deck_name(&deck)).strong());
            ui.label(RichText::new(format!("· {}", deck.serial)).color(theme::muted(ui.visuals())));
        });

        let cols = deck.columns.max(1) as f32;
        let rows = deck.rows.max(1) as f32;
        let width = ui.available_width().min(cols * KEY_MAX + (cols - 1.0) * 9.0 + 2.0 * PAD);
        let gap = (width * 0.012).clamp(4.0, 9.0);
        let key = ((width - 2.0 * PAD - gap * (cols - 1.0)) / cols).min(KEY_MAX);
        let body_w = cols * key + (cols - 1.0) * gap + 2.0 * PAD;
        let body_h = rows * key + (rows - 1.0) * gap + 2.0 * PAD;
        let (row, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), body_h), Sense::hover());
        let body = Rect::from_center_size(row.center(), Vec2::new(body_w, body_h));
        let p = ui.painter();
        p.add(
            egui::epaint::Shadow {
                offset: [0, 4],
                blur: 14,
                spread: 0,
                color: Color32::from_black_alpha(90),
            }
            .as_shape(body, CornerRadius::same(18)),
        );
        p.rect_filled(body, 18, Color32::from_rgb(0x15, 0x17, 0x1d));

        let specs = deck_keys(&self.config, &self.playing, &deck.serial, deck.key_count);
        let ctrl = ui.input(|i| i.modifiers.ctrl);
        let dragged = egui::DragAndDrop::payload::<DragItem>(ui.ctx());
        let mut action = None;
        for k in 0..deck.key_count {
            let (r, c) = ((k / deck.columns.max(1)) as f32, (k % deck.columns.max(1)) as f32);
            let rect = Rect::from_min_size(
                body.min + Vec2::new(PAD + c * (key + gap), PAD + r * (key + gap)),
                Vec2::splat(key),
            );
            let at = KeyRef {
                serial: deck.serial.clone(),
                key: k,
            };
            self.key_rects.push((at.clone(), rect));
            let id = egui::Id::unique(("deck-key", &deck.serial, k));
            let resp = ui.interact(rect, id, Sense::click_and_drag());
            let occ = model::occupant(&self.config, &deck.serial, k);
            if let Some(o) = &occ {
                resp.dnd_set_drag_payload(DragItem::Key {
                    at: at.clone(),
                    occ: o.clone(),
                });
            }
            let is_src = dragged
                .as_deref()
                .is_some_and(|p| matches!(p, DragItem::Key { at: a, .. } if *a == at));
            let drop_ok = resp.dnd_hover_payload::<DragItem>().is_some() && !is_src;
            if let Some(p) = resp.dnd_release_payload::<DragItem>() {
                action = Some(KeyAction::Drop((*p).clone(), at.clone(), ctrl));
            } else if resp.clicked() {
                action = occ.clone().map(KeyAction::Press);
            } else if resp.secondary_clicked() {
                action = occ.clone().map(KeyAction::Edit);
            }
            if resp.hovered() && dragged.is_none() {
                self.link_next = Some(Link::Key(at.clone()));
            }

            // The key: what the device shows, or its number when empty.
            let painter = ui.painter();
            let radius = CornerRadius::same(10);
            painter.rect_filled(rect, radius, Color32::BLACK);
            match &specs[k as usize] {
                Some(spec) => {
                    let tex =
                        self.textures
                            .key(ui.ctx(), &deck.serial, k, spec, deck.image_size);
                    painter.add(
                        egui::epaint::RectShape::filled(rect, radius, Color32::WHITE).with_texture(
                            tex.id(),
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        ),
                    );
                    if is_src {
                        painter.rect_filled(rect, radius, Color32::from_black_alpha(160));
                    }
                }
                None => {
                    self.textures.clear_key(&deck.serial, k);
                    painter.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        (k + 1).to_string(),
                        FontId::proportional(13.0),
                        Color32::from_gray(90),
                    );
                }
            }
            let linked = matches!((&self.link, &occ), (Some(Link::Button(id)), Some(Occupant::Button(o))) if id == o);
            let stroke = if drop_ok {
                Stroke::new(3.0, theme::OK)
            } else if linked || resp.hovered() {
                Stroke::new(2.0, Color32::from_gray(200))
            } else {
                Stroke::new(2.0, Color32::from_rgb(0x23, 0x26, 0x2e))
            };
            painter.rect_stroke(rect, radius, stroke, StrokeKind::Outside);

            let describe = match &occ {
                Some(Occupant::Stop) => format!("Key {}: Stop all", k + 1),
                Some(Occupant::Button(id)) => match self.config.button(id) {
                    Some(b) => format!(
                        "Key {}: {} (click to play, right-click to edit)",
                        k + 1,
                        model::button_label(b)
                    ),
                    None => format!("Key {}", k + 1),
                },
                None => format!("Key {}: empty", k + 1),
            };
            if dragged.is_none() {
                resp.on_hover_text(describe);
            }
        }

        match action {
            Some(KeyAction::Drop(item, to, ctrl)) => {
                if model::drop_on_key(&mut self.config, &item, &to, ctrl) {
                    self.save();
                }
            }
            Some(KeyAction::Press(Occupant::Stop)) => self.core.stop_all(),
            Some(KeyAction::Press(Occupant::Button(id))) => self.core.trigger(&id),
            Some(KeyAction::Edit(Occupant::Stop)) => self.open_settings(),
            Some(KeyAction::Edit(Occupant::Button(id))) => self.open_editor(&id),
            None => {}
        }
    }
}

enum KeyAction {
    Drop(DragItem, KeyRef, bool),
    Press(Occupant),
    Edit(Occupant),
}
