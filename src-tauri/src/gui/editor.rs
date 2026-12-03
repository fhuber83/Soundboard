//! The button editor (modal).

use std::path::PathBuf;

use egui::{Color32, RichText, Stroke, Vec2};

use crate::config::{Button, MediaKind, PlayMode};
use crate::deck_render::parse_color;

use super::model;
use super::theme;
use super::ui::{Capture, Pick, Request, SoundboardUi};
use super::widgets;

pub struct Editor {
    pub b: Button,
}

impl Editor {
    pub fn picked(&mut self, pick: Pick, path: PathBuf) {
        let p = path.display().to_string();
        match pick {
            Pick::Media => {
                if let Some(kind) = model::media_kind(&path) {
                    self.b.kind = kind;
                }
                if self.b.label.trim().is_empty() {
                    self.b.label = model::basename(&p);
                }
                self.b.path = p;
            }
            Pick::Icon => self.b.icon = Some(p),
            Pick::Add => {}
        }
    }

    /// The button as it would be saved.
    fn draft(&self) -> Button {
        let mut b = self.b.clone();
        b.path = b.path.trim().to_string();
        b.label = match b.label.trim() {
            "" => model::basename(&b.path),
            l => l.to_string(),
        };
        b.cached &= b.kind == MediaKind::Audio;
        b.icon = b
            .icon
            .map(|i| i.trim().to_string())
            .filter(|i| !i.is_empty());
        b
    }
}

enum Outcome {
    Save,
    Cancel,
    Delete,
    Test,
}

impl SoundboardUi {
    pub(super) fn open_editor(&mut self, id: &str) {
        if let Some(b) = self.config.button(id) {
            self.editor = Some(Editor { b: b.clone() });
            self.settings = None;
            self.capture = None;
        }
    }

    pub(super) fn show_editor(&mut self, ctx: &egui::Context) {
        let Some(ed) = &mut self.editor else { return };
        let config = &self.config;
        let decks = &self.decks;
        let capture = &mut self.capture;
        let requests = &mut self.requests;
        let textures = &mut self.textures;
        let max_h = ctx.content_rect().height() - 150.0;

        let modal = egui::Modal::new(egui::Id::unique("editor")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading("Edit button");
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(max_h).show(ui, |ui| {
                let b = &mut ed.b;
                ui.label("Label");
                ui.add(egui::TextEdit::singleline(&mut b.label).desired_width(f32::INFINITY));

                ui.label("File");
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut b.path)
                            .hint_text("/path/to/sound.mp3")
                            .desired_width(ui.available_width() - 90.0),
                    );
                    if r.changed()
                        && let Some(kind) = model::media_kind(std::path::Path::new(b.path.trim()))
                    {
                        b.kind = kind;
                    }
                    if ui.button("Browse…").clicked() {
                        requests.push(Request::PickFiles(Pick::Media));
                    }
                });

                ui.columns(2, |cols| {
                    cols[0].label("Type");
                    egui::ComboBox::from_id_salt("kind")
                        .selected_text(match b.kind {
                            MediaKind::Audio => "Audio",
                            MediaKind::Video => "Video",
                        })
                        .width(cols[0].available_width())
                        .show_ui(&mut cols[0], |ui| {
                            ui.selectable_value(&mut b.kind, MediaKind::Audio, "Audio");
                            ui.selectable_value(&mut b.kind, MediaKind::Video, "Video");
                        });
                    cols[1].label("When pressed while playing");
                    let modes = [
                        (PlayMode::Restart, "Restart"),
                        (PlayMode::Overlap, "Play again (overlap)"),
                        (PlayMode::Toggle, "Stop (toggle)"),
                    ];
                    let current = modes.iter().find(|m| m.0 == b.mode).map_or("", |m| m.1);
                    egui::ComboBox::from_id_salt("mode")
                        .selected_text(current)
                        .width(cols[1].available_width())
                        .show_ui(&mut cols[1], |ui| {
                            for (m, label) in modes {
                                ui.selectable_value(&mut b.mode, m, label);
                            }
                        });
                });

                ui.columns(2, |cols| {
                    let mut v = (b.volume * 100.0).round();
                    cols[0].label("Volume");
                    if cols[0]
                        .add(egui::Slider::new(&mut v, 0.0..=150.0).suffix("%"))
                        .changed()
                    {
                        b.volume = v / 100.0;
                    }
                    cols[1].checkbox(&mut b.looped, "Loop");
                    if b.kind == MediaKind::Audio {
                        cols[1].checkbox(&mut b.cached, "Keep in memory").on_hover_text(
                            "Keeps the decoded audio in memory so playback starts instantly. \
                             Uses about 10 MB per minute of audio.",
                        );
                    }
                });

                ui.label("Color");
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    for c in model::COLORS {
                        let col = theme::button_color(c);
                        let selected = b.color.eq_ignore_ascii_case(c);
                        let mut sw = egui::Button::new("").fill(col).min_size(Vec2::splat(24.0));
                        if selected {
                            sw = sw.stroke(Stroke::new(2.5, ui.visuals().strong_text_color()));
                        }
                        if ui.add(sw).on_hover_text(*c).clicked() {
                            b.color = (*c).to_string();
                        }
                    }
                    let mut rgb = parse_color(&b.color);
                    if egui::color_picker::color_edit_button_srgb(ui, &mut rgb).changed() {
                        b.color = theme::hex(rgb);
                    }
                });

                ui.label("Icon image (optional)");
                ui.horizontal(|ui| {
                    let icon = b.icon.get_or_insert_with(String::new);
                    if let Some(tex) = textures.icon(ui.ctx(), icon.trim()) {
                        ui.add(egui::Image::new(&tex).fit_to_exact_size(Vec2::splat(24.0)).corner_radius(4));
                    }
                    ui.add(
                        egui::TextEdit::singleline(icon)
                            .hint_text("none")
                            .desired_width(ui.available_width() - 150.0),
                    );
                    if ui.button("Browse…").clicked() {
                        requests.push(Request::PickFiles(Pick::Icon));
                    }
                    if ui.button("Clear").clicked() {
                        icon.clear();
                    }
                });

                ui.label("Hotkey");
                widgets::hotkey_field(ui, &mut b.hotkey, Capture::Button, capture);

                ui.horizontal(|ui| {
                    ui.label("Stream Deck key");
                    ui.label(
                        RichText::new(if decks.is_empty() {
                            "(no device connected)"
                        } else {
                            "(picking a used key moves it here)"
                        })
                        .color(theme::muted(ui.visuals())),
                    );
                });
                let own_label = if b.label.trim().is_empty() {
                    "This".to_string()
                } else {
                    b.label.trim().to_string()
                };
                let own_color = theme::button_color(&b.color);
                let own = b.deck_keys.clone();
                let id = b.id.clone();
                widgets::deck_pickers(ui, "editor-keys", decks, &mut b.deck_keys, |serial, key| {
                    if own.get(serial) == Some(&key) {
                        return Some((own_label.clone(), own_color));
                    }
                    if config.settings.deck_stop_all_keys.get(serial) == Some(&key) {
                        return Some(("Stop".into(), theme::STOP));
                    }
                    config
                        .buttons
                        .iter()
                        .find(|o| o.id != id && o.deck_keys.get(serial) == Some(&key))
                        .map(|o| (model::button_label(o), theme::button_color(&o.color)))
                });
                // Keys on decks that aren't plugged in are kept, but can be removed here.
                let offline: Vec<(String, u8)> = b
                    .deck_keys
                    .iter()
                    .filter(|(s, _)| !decks.iter().any(|d| &d.serial == *s))
                    .map(|(s, k)| (s.clone(), *k))
                    .collect();
                for (serial, key) in offline {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Key {} on a Stream Deck that isn't connected (serial {serial})",
                                key + 1
                            ))
                            .color(theme::muted(ui.visuals())),
                        );
                        if ui.button("Remove").clicked() {
                            b.deck_keys.remove(&serial);
                        }
                    });
                }
            });

            ui.add_space(8.0);
            ui.separator();
            let mut outcome = None;
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new(RichText::new("Delete").color(theme::DANGER)).frame(false))
                    .clicked()
                {
                    outcome = Some(Outcome::Delete);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new(RichText::new("Save").color(Color32::WHITE)).fill(theme::PRIMARY))
                        .clicked()
                    {
                        outcome = Some(Outcome::Save);
                    }
                    if ui.button("Cancel").clicked() {
                        outcome = Some(Outcome::Cancel);
                    }
                    if ui.button("▶ Test").clicked() {
                        outcome = Some(Outcome::Test);
                    }
                });
            });
            outcome
        });

        let close = modal.should_close();
        let mut outcome = modal.inner;
        if outcome.is_none() && self.capture.is_none() && close {
            outcome = Some(Outcome::Cancel);
        }
        let Some(outcome) = outcome else { return };
        let draft = self.editor.as_ref().map(Editor::draft);
        let Some(b) = draft else { return };
        match outcome {
            Outcome::Test => {
                if b.path.is_empty() {
                    self.toast("Choose a file first.".into());
                } else {
                    self.core.preview(&b);
                }
            }
            Outcome::Cancel => {
                self.editor = None;
                self.capture = None;
            }
            Outcome::Delete => {
                self.editor = None;
                self.capture = None;
                self.config.buttons.retain(|o| o.id != b.id);
                self.save();
            }
            Outcome::Save => {
                self.editor = None;
                self.capture = None;
                if b.path.is_empty() {
                    self.info("No file selected — the button was saved but won't play anything.");
                }
                for msg in model::save_button(&mut self.config, b) {
                    self.info(msg);
                }
                self.save();
            }
        }
    }
}
