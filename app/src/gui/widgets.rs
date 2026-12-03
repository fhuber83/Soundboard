//! Form widgets shared by the editor and the settings.

use std::collections::BTreeMap;

use egui::{Color32, RichText, Stroke, Vec2};

use crate::deck::DeckInfo;

use super::model;
use super::theme;
use super::ui::Capture;

/// A hotkey field: click it, then press a key combination (the app routes
/// the key press here while `capture` is `Some(me)`).
pub fn hotkey_field(
    ui: &mut egui::Ui,
    value: &mut Option<String>,
    me: Capture,
    capture: &mut Option<Capture>,
) {
    ui.horizontal(|ui| {
        let active = *capture == Some(me);
        let text = if active {
            RichText::new("Press keys… (Esc to cancel)").color(theme::PRIMARY)
        } else {
            match value {
                Some(v) => RichText::new(model::pretty_hotkey(v)),
                None => RichText::new("Click, then press a key combination")
                    .color(theme::muted(ui.visuals())),
            }
        };
        let mut button = egui::Button::new(text).min_size(Vec2::new(260.0, 0.0));
        if active {
            button = button.stroke(Stroke::new(2.0, theme::PRIMARY));
        }
        if ui.add(button).clicked() {
            *capture = if active { None } else { Some(me) };
        }
        if ui.button("Clear").clicked() {
            *value = None;
            if active {
                *capture = None;
            }
        }
    });
}

/// One clickable key grid per connected deck. `selected` maps serial → key;
/// `owner` names whatever else sits on a key. Returns true when changed.
pub fn deck_pickers(
    ui: &mut egui::Ui,
    id: &str,
    decks: &[DeckInfo],
    selected: &mut BTreeMap<String, u8>,
    owner: impl Fn(&str, u8) -> Option<(String, Color32)>,
) -> bool {
    let mut changed = false;
    for deck in decks {
        if decks.len() > 1 {
            ui.label(
                RichText::new(format!("{} · {}", model::deck_name(deck), deck.serial))
                    .color(theme::muted(ui.visuals())),
            );
        }
        let sel = selected.get(&deck.serial).copied();
        let cols = deck.columns.max(1);
        let size = Vec2::new(46.0, 34.0);
        egui::Grid::new((id, &deck.serial))
            .spacing(Vec2::splat(4.0))
            .show(ui, |ui| {
                for k in 0..deck.key_count {
                    let o = owner(&deck.serial, k);
                    let (text, fill, tip) = match &o {
                        Some((label, color)) => {
                            let short: String = label.chars().take(6).collect();
                            (short, Some(*color), format!("Key {}: {label}", k + 1))
                        }
                        None => ((k + 1).to_string(), None, format!("Key {}", k + 1)),
                    };
                    let mut b = egui::Button::new(RichText::new(text).size(11.0).color(
                        if fill.is_some() {
                            Color32::WHITE
                        } else {
                            ui.visuals().text_color()
                        },
                    ))
                    .min_size(size)
                    .truncate();
                    if let Some(f) = fill {
                        b = b.fill(f);
                    }
                    if sel == Some(k) {
                        b = b.stroke(Stroke::new(2.5, ui.visuals().strong_text_color()));
                    }
                    if ui.add_sized(size, b).on_hover_text(tip).clicked() {
                        if sel == Some(k) {
                            selected.remove(&deck.serial);
                        } else {
                            selected.insert(deck.serial.clone(), k);
                        }
                        changed = true;
                    }
                    if (k + 1) % cols == 0 {
                        ui.end_row();
                    }
                }
            });
        let none = egui::Button::new("None").selected(sel.is_none());
        if ui
            .add_sized(Vec2::new(cols as f32 * (size.x + 4.0) - 4.0, 24.0), none)
            .clicked()
            && sel.is_some()
        {
            selected.remove(&deck.serial);
            changed = true;
        }
        ui.add_space(6.0);
    }
    changed
}
