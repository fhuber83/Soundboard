//! The soundboard UI drawn with egui.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, RichText};

use crate::config::Config;
use crate::core::{Core, Event};
use crate::deck::DeckInfo;
use crate::deck_render::parse_color;
use crate::hotkeys::HotkeyStatus;

use super::model;

const TOAST_TIME: Duration = Duration::from_secs(6);
const FLASH_TIME: Duration = Duration::from_millis(350);
/// Slider drags are saved once they settle.
const SAVE_DELAY: Duration = Duration::from_millis(400);

/// Things the UI asks the app to do (they need the event loop).
pub enum Request {
    PickFiles,
}

pub struct SoundboardUi {
    core: Arc<Core>,
    config: Config,
    decks: Vec<DeckInfo>,
    deck_error: Option<String>,
    hotkeys: HotkeyStatus,
    playing: BTreeSet<String>,
    flashes: HashMap<String, Instant>,
    toasts: Vec<(String, Instant)>,
    save_at: Option<Instant>,
    pub requests: Vec<Request>,
}

impl SoundboardUi {
    pub fn new(core: Arc<Core>) -> Self {
        let st = core.initial_state();
        SoundboardUi {
            core,
            config: st.config,
            decks: st.decks,
            deck_error: st.deck_error,
            hotkeys: st.hotkeys,
            playing: BTreeSet::new(),
            flashes: HashMap::new(),
            toasts: Vec::new(),
            save_at: None,
            requests: Vec::new(),
        }
    }

    pub fn event(&mut self, event: Event) {
        match event {
            Event::Triggered(id) => {
                self.flashes.insert(id, Instant::now());
            }
            Event::AudioPlaying(ids) => self.playing = ids.into_iter().collect(),
            Event::Error(msg) => self.toast(msg),
            Event::DecksChanged(decks) => self.decks = decks,
            Event::DeckError(err) => self.deck_error = err,
            Event::ConfigChanged(cfg) => self.config = cfg,
            Event::HotkeyStatus(status) => self.hotkeys = status,
        }
    }

    pub fn toast(&mut self, msg: String) {
        self.toasts.push((msg, Instant::now()));
    }

    /// Adds buttons for dropped or picked files and saves.
    pub fn add_files(&mut self, paths: &[PathBuf]) {
        let skipped = model::add_files(&mut self.config, &self.decks, paths);
        if skipped > 0 {
            self.toast(format!("Skipped {skipped} unsupported file(s)."));
        }
        if skipped < paths.len() {
            self.save_now();
        }
    }

    fn save_now(&mut self) {
        self.save_at = None;
        if let Err(e) = self.core.save_config(self.config.clone()) {
            self.toast(format!("Could not save: {e:#}"));
        }
    }

    /// When the UI needs to run again without input (fades, pending save).
    pub fn next_wakeup(&self) -> Option<Instant> {
        let flash = self.flashes.values().map(|t| *t + FLASH_TIME);
        let toast = self.toasts.iter().map(|(_, t)| *t + TOAST_TIME);
        flash.chain(toast).chain(self.save_at).min()
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let now = Instant::now();
        self.flashes.retain(|_, t| now - *t < FLASH_TIME);
        self.toasts.retain(|(_, t)| now - *t < TOAST_TIME);
        if self.save_at.is_some_and(|t| now >= t) {
            self.save_now();
        }

        egui::Panel::top("topbar").show(ui, |ui| self.top_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| self.grid(ui));
        self.show_toasts(ui);
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Soundboard");
            ui.separator();
            let deck = match (&self.deck_error, self.decks.len()) {
                (Some(_), _) => "Stream Deck: error".to_string(),
                (None, 0) => "Stream Deck: –".to_string(),
                (None, n) => format!("Stream Deck: {n} connected"),
            };
            ui.label(deck).on_hover_text(self.deck_error.clone().unwrap_or_default());
            let hk = if self.hotkeys.active {
                format!("Hotkeys: {}", self.hotkeys.backend)
            } else {
                "Hotkeys: window only".to_string()
            };
            ui.label(hk)
                .on_hover_text(self.hotkeys.messages.join("\n"));

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("+ Add").clicked() {
                    self.requests.push(Request::PickFiles);
                }
                if ui
                    .button(RichText::new("■ Stop all").color(Color32::from_rgb(239, 68, 68)))
                    .clicked()
                {
                    self.core.stop_all();
                }
                let mut v = (self.config.settings.master_volume * 100.0).round();
                if ui
                    .add(egui::Slider::new(&mut v, 0.0..=100.0).suffix("%"))
                    .on_hover_text("Master volume")
                    .changed()
                {
                    self.config.settings.master_volume = v / 100.0;
                    self.save_at = Some(Instant::now() + SAVE_DELAY);
                }
            });
        });
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        if self.config.buttons.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label("No sounds yet. Drop audio or video files onto this window, or click + Add.");
            });
            return;
        }
        let tile = egui::vec2(140.0, 90.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
                for b in &self.config.buttons {
                    let [r, g, bl] = parse_color(&b.color);
                    let mut fill = Color32::from_rgb(r, g, bl);
                    if self.flashes.contains_key(&b.id) {
                        fill = fill.lerp_to_gamma(Color32::WHITE, 0.4);
                    }
                    let label = if b.label.is_empty() { &b.path } else { &b.label };
                    let mut button = egui::Button::new(
                        RichText::new(label).color(Color32::WHITE).strong(),
                    )
                    .fill(fill)
                    .min_size(tile)
                    .wrap();
                    if self.playing.contains(&b.id) {
                        button = button.stroke(egui::Stroke::new(3.0, Color32::WHITE));
                    }
                    let resp = ui.add_sized(tile, button);
                    if resp.clicked() {
                        self.core.trigger(&b.id);
                    }
                    resp.on_hover_text(&b.path);
                }
            });
        });
    }

    fn show_toasts(&self, ui: &mut egui::Ui) {
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-12.0, -12.0))
            .show(ui.ctx(), |ui| {
                for (msg, _) in &self.toasts {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(360.0);
                        ui.label(msg);
                    });
                }
            });
    }
}
