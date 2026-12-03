//! The settings dialog (modal).

use std::collections::BTreeMap;

use crossbeam_channel::Receiver;
use egui::{Color32, RichText};

use crate::audio::{self, AudioDevice};
use crate::config::Settings;
use crate::hotkeys;

use super::model;
use super::theme;
use super::ui::{Capture, SoundboardUi};
use super::widgets;

pub struct SettingsDialog {
    pub s: Settings,
    stop_keys: BTreeMap<String, u8>,
    devices: Option<Vec<AudioDevice>>,
    devices_rx: Option<Receiver<Vec<AudioDevice>>>,
}

enum Outcome {
    Save,
    Cancel,
}

/// A device dropdown; `None` = `none_label` (system default / off).
fn device_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut Option<String>,
    devices: Option<&[AudioDevice]>,
    none_label: &str,
) {
    let name = |v: &Option<String>| match v {
        None => none_label.to_string(),
        Some(id) => match devices {
            Some(ds) => ds
                .iter()
                .find(|d| &d.id == id)
                .map_or_else(|| format!("{id} (unavailable)"), |d| d.name.clone()),
            None => id.clone(),
        },
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(name(value))
        .width(ui.available_width())
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, none_label);
            match devices {
                None => {
                    ui.label("Loading devices…");
                }
                Some(ds) => {
                    for d in ds {
                        ui.selectable_value(value, Some(d.id.clone()), &d.name);
                    }
                    if let Some(v) = value.clone()
                        && !ds.iter().any(|d| d.id == v)
                    {
                        ui.selectable_value(value, Some(v.clone()), format!("{v} (unavailable)"));
                    }
                }
            }
        });
}

fn percent_slider(ui: &mut egui::Ui, value: &mut f32, max: f32) {
    let mut v = (*value * 100.0).round();
    if ui.add(egui::Slider::new(&mut v, 0.0..=max).suffix("%")).changed() {
        *value = v / 100.0;
    }
}

impl SoundboardUi {
    pub(super) fn open_settings(&mut self) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let wake = self.wake.clone();
        let spawned = std::thread::Builder::new()
            .name("audio-devices".into())
            .spawn(move || {
                let _ = tx.send(audio::list_devices());
                wake();
            });
        if let Err(e) = spawned {
            self.toast(format!("Could not list audio devices: {e}"));
        }
        self.settings = Some(SettingsDialog {
            s: self.config.settings.clone(),
            stop_keys: self.config.settings.deck_stop_all_keys.clone(),
            devices: None,
            devices_rx: Some(rx),
        });
        self.editor = None;
        self.capture = None;
    }

    pub(super) fn show_settings(&mut self, ctx: &egui::Context) {
        let Some(dlg) = &mut self.settings else { return };
        if let Some(rx) = &dlg.devices_rx
            && let Ok(d) = rx.try_recv()
        {
            dlg.devices = Some(d);
            dlg.devices_rx = None;
        }
        let config = &self.config;
        let decks = &self.decks;
        let capture = &mut self.capture;
        let hotkeys_active = self.hotkeys.active;
        let wayland = self.wayland;
        let deck_error = self.deck_error.clone();
        let config_path = self.config_path.clone();
        let core = self.core.clone();
        let max_h = ctx.content_rect().height() - 150.0;
        let mut configure_error = None;

        let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(540.0);
            ui.heading("Settings");
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(max_h).show(ui, |ui| {
                let s = &mut dlg.s;
                let muted = theme::muted(ui.visuals());
                section(ui, "Audio", |ui| {
                    ui.label("Output device");
                    device_combo(ui, "output", &mut s.output_device, dlg.devices.as_deref(), "System default");
                    ui.horizontal(|ui| {
                        ui.label("Monitor device");
                        ui.label(
                            RichText::new("(also hear what you send to a virtual mic)").color(muted),
                        );
                    });
                    device_combo(ui, "monitor", &mut s.monitor_device, dlg.devices.as_deref(), "Off");
                    ui.label("Monitor volume");
                    percent_slider(ui, &mut s.monitor_volume, 100.0);
                });

                section(ui, "Hotkeys", |ui| {
                    ui.label("Stop all");
                    widgets::hotkey_field(ui, &mut s.stop_all_hotkey, Capture::StopAll, capture);
                    ui.label(
                        RichText::new(if wayland {
                            "Wayland: hotkeys go through your desktop's Global Shortcuts portal. \
                             The first time, your desktop asks you to confirm them. You can also \
                             change them later in its shortcut settings."
                        } else {
                            "Hotkeys work system-wide, even when another app has focus."
                        })
                        .color(muted),
                    );
                    if wayland
                        && hotkeys_active
                        && ui.button("Configure in desktop…").clicked()
                        && let Err(e) = hotkeys::configure(&core)
                    {
                        configure_error = Some(e);
                    }
                });

                section(ui, "Stream Deck", |ui| {
                    ui.label("Brightness");
                    let mut v = s.deck_brightness as f32;
                    if ui.add(egui::Slider::new(&mut v, 0.0..=100.0).suffix("%")).changed() {
                        s.deck_brightness = v as u8;
                    }
                    ui.label("\"Stop all\" key");
                    let current = dlg.stop_keys.clone();
                    widgets::deck_pickers(ui, "stop-keys", decks, &mut dlg.stop_keys, |serial, key| {
                        if current.get(serial) == Some(&key) {
                            return Some(("Stop".into(), theme::STOP));
                        }
                        config
                            .buttons
                            .iter()
                            .find(|b| b.deck_keys.get(serial) == Some(&key))
                            .map(|b| (model::button_label(b), theme::button_color(&b.color)))
                    });
                    let mut help: Vec<String> = decks
                        .iter()
                        .map(|d| format!("{}, serial {}.", model::deck_name(d), d.serial))
                        .collect();
                    help.extend(deck_error.clone());
                    if help.is_empty() {
                        help.push("No Stream Deck connected.".into());
                    }
                    ui.label(RichText::new(help.join(" ")).color(muted));
                });

                section(ui, "Video window", |ui| {
                    ui.checkbox(&mut s.video_fullscreen, "Open fullscreen");
                    ui.checkbox(&mut s.video_always_on_top, "Always on top");
                    ui.checkbox(
                        &mut s.video_close_on_end,
                        "Close when the video ends (otherwise stays black, handy for OBS capture)",
                    );
                    ui.checkbox(
                        &mut s.video_preload,
                        "Preload videos for an instant start (uses more memory, about 60 MB of \
                         video memory per video)",
                    );
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Config file:").small().color(muted));
                    ui.label(RichText::new(&config_path).small().monospace());
                });
            });

            ui.add_space(8.0);
            ui.separator();
            let mut outcome = None;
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
            });
            outcome
        });

        if let Some(e) = configure_error {
            self.toast(e);
        }
        let close = modal.should_close();
        let mut outcome = modal.inner;
        if outcome.is_none() && self.capture.is_none() && close {
            outcome = Some(Outcome::Cancel);
        }
        match outcome {
            None => {}
            Some(Outcome::Cancel) => {
                self.settings = None;
                self.capture = None;
            }
            Some(Outcome::Save) => {
                self.capture = None;
                let Some(dlg) = self.settings.take() else { return };
                // The master volume isn't edited here and may have changed meanwhile.
                let master = self.config.settings.master_volume;
                self.config.settings = Settings {
                    master_volume: master,
                    ..dlg.s
                };
                model::set_stop_keys(&mut self.config, dlg.stop_keys);
                self.save();
            }
        }
    }
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .inner_margin(12)
        .corner_radius(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong());
            add(ui);
        });
    ui.add_space(6.0);
}
