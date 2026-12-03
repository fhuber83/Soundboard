//! The soundboard UI drawn with egui: state, top bar, banner, toasts,
//! keyboard and file drops. The library, deck view, editor and settings are
//! in their own modules (as more `impl SoundboardUi` blocks).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Pos2, Rect, RichText};
use winit::keyboard::{KeyCode, ModifiersState};

use crate::config::Config;
use crate::core::{Core, Event};
use crate::deck::DeckInfo;
use crate::hotkeys::HotkeyStatus;

use super::editor::Editor;
use super::model::{self, DragItem, KeyRef};
use super::settings::SettingsDialog;
use super::textures::Textures;
use super::{keys, theme};

const TOAST_TIME: Duration = Duration::from_secs(6);
pub(super) const FLASH_TIME: Duration = Duration::from_millis(300);
/// Slider drags are saved once they settle.
const SAVE_DELAY: Duration = Duration::from_millis(150);

/// What a file dialog is for.
#[derive(Clone, Copy, Debug)]
pub enum Pick {
    /// New buttons (several files).
    Add,
    /// The editor's media file.
    Media,
    /// The editor's icon image.
    Icon,
}

/// Things the UI asks the app to do (they need the event loop).
pub enum Request {
    PickFiles(Pick),
}

/// Which hotkey field is waiting for a key combination.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Capture {
    Button,
    StopAll,
}

/// The item under the pointer, whose related items get outlined.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Link {
    Button(String),
    Key(KeyRef),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Error,
    Info,
}

pub struct SoundboardUi {
    pub(super) core: Arc<Core>,
    pub(super) config: Config,
    pub(super) decks: Vec<DeckInfo>,
    pub(super) deck_error: Option<String>,
    pub(super) hotkeys: HotkeyStatus,
    pub(super) wayland: bool,
    pub(super) config_path: String,
    pub(super) playing: BTreeSet<String>,
    pub(super) flashes: HashMap<String, Instant>,
    toasts: Vec<(String, ToastKind, Instant)>,
    save_at: Option<Instant>,
    pub(super) textures: Textures,
    pub(super) editor: Option<Editor>,
    pub(super) settings: Option<SettingsDialog>,
    pub(super) capture: Option<Capture>,
    /// Hovered item of the last frame, and of this one.
    pub(super) link: Option<Link>,
    pub(super) link_next: Option<Link>,
    /// Deck key rects of this frame, for file drops.
    pub(super) key_rects: Vec<(KeyRef, Rect)>,
    /// Wakes the event loop (from worker threads).
    pub(super) wake: Arc<dyn Fn() + Send + Sync>,
    styled: bool,
    pub requests: Vec<Request>,
}

impl SoundboardUi {
    pub fn new(core: Arc<Core>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let st = core.initial_state();
        #[cfg_attr(not(debug_assertions), allow(unused_mut))]
        let mut ui = SoundboardUi {
            core,
            config: st.config,
            decks: st.decks,
            deck_error: st.deck_error,
            hotkeys: st.hotkeys,
            wayland: st.wayland,
            config_path: st.config_path,
            playing: BTreeSet::new(),
            flashes: HashMap::new(),
            toasts: Vec::new(),
            save_at: None,
            textures: Textures::default(),
            editor: None,
            settings: None,
            capture: None,
            link: None,
            link_next: None,
            key_rects: Vec::new(),
            wake,
            styled: false,
            requests: Vec::new(),
        };
        // Debug builds: `SOUNDBOARD_DEBUG_OPEN=settings` or `=editor:<button id>`
        // opens a dialog at startup (for screenshots).
        #[cfg(debug_assertions)]
        match std::env::var("SOUNDBOARD_DEBUG_OPEN").as_deref() {
            Ok("settings") => ui.open_settings(),
            Ok(v) if v.starts_with("editor:") => ui.open_editor(&v["editor:".len()..]),
            _ => {}
        }
        ui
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

    /// An error message (also logged).
    pub fn toast(&mut self, msg: String) {
        log::warn!("{msg}");
        self.toasts.push((msg, ToastKind::Error, Instant::now()));
    }

    pub(super) fn info(&mut self, msg: impl Into<String>) {
        self.toasts.push((msg.into(), ToastKind::Info, Instant::now()));
    }

    /// Files from a file dialog.
    pub fn picked(&mut self, pick: Pick, paths: Vec<PathBuf>) {
        match pick {
            Pick::Add => self.add_files(&paths, None),
            Pick::Media | Pick::Icon => {
                if let (Some(ed), Some(p)) = (&mut self.editor, paths.into_iter().next()) {
                    ed.picked(pick, p);
                }
            }
        }
    }

    /// Adds buttons for files, the first one onto `target` if given.
    pub(super) fn add_files(&mut self, paths: &[PathBuf], target: Option<KeyRef>) {
        let skipped = model::add_files(&mut self.config, &self.decks, paths, target);
        if skipped > 0 {
            self.info(format!("Skipped {skipped} unsupported file(s)."));
        }
        if skipped < paths.len() {
            self.save();
        }
    }

    /// Saves the whole config now (applies it in the backend).
    pub(super) fn save(&mut self) {
        self.save_at = None;
        if let Err(e) = self.core.save_config(self.config.clone()) {
            self.toast(format!("Saving failed: {e:#}"));
        }
    }

    /// A key press in the main window, before egui sees it. Returns true if
    /// the UI used it (hotkey capture), so egui shouldn't get it.
    pub fn key_pressed(
        &mut self,
        code: KeyCode,
        mods: ModifiersState,
        repeat: bool,
        typing: bool,
    ) -> bool {
        if let Some(target) = self.capture {
            if code == KeyCode::Escape && mods.is_empty() {
                self.capture = None;
            } else if let Some(name) = keys::code_name(code) {
                let accel = keys::accelerator(mods, &name);
                match target {
                    Capture::Button => {
                        if let Some(ed) = &mut self.editor {
                            ed.b.hotkey = Some(accel);
                        }
                    }
                    Capture::StopAll => {
                        if let Some(s) = &mut self.settings {
                            s.s.stop_all_hotkey = Some(accel);
                        }
                    }
                }
                self.capture = None;
            }
            return true;
        }
        // In-window hotkeys, only when system-wide ones are unavailable
        // (otherwise both would fire and play the sound twice).
        if self.hotkeys.active
            || repeat
            || typing
            || self.editor.is_some()
            || self.settings.is_some()
        {
            return false;
        }
        let Some(name) = keys::code_name(code) else {
            return false;
        };
        let accel = keys::accelerator(mods, &name);
        if self.config.settings.stop_all_hotkey.as_deref() == Some(accel.as_str()) {
            self.core.stop_all();
            return true;
        }
        if let Some(b) = self
            .config
            .buttons
            .iter()
            .find(|b| b.hotkey.as_deref() == Some(accel.as_str()))
        {
            self.core.trigger(&b.id);
            return true;
        }
        false
    }

    /// When the UI needs to run again without input (fades, pending save).
    pub fn next_wakeup(&self) -> Option<Instant> {
        let flash = self.flashes.values().map(|t| *t + FLASH_TIME);
        let toast = self.toasts.iter().map(|(_, _, t)| *t + TOAST_TIME);
        flash.chain(toast).chain(self.save_at).min()
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if !self.styled {
            theme::apply(&ctx);
            self.styled = true;
        }
        let now = Instant::now();
        self.flashes.retain(|_, t| now - *t < FLASH_TIME);
        self.toasts.retain(|(_, _, t)| now - *t < TOAST_TIME);
        if self.save_at.is_some_and(|t| now >= t) {
            self.save();
        }
        self.link = self.link_next.take();
        self.key_rects.clear();

        egui::Panel::top("topbar")
            .frame(theme::bar_frame(ui.visuals()))
            .show(ui, |ui| self.top_bar(ui));
        self.banner(ui);
        if !self.decks.is_empty() {
            egui::Panel::right("deck-pane")
                .resizable(true)
                .default_size(480.0)
                .size_range(260.0..=(ui.available_width() * 0.75).max(261.0))
                .frame(theme::pane_frame(ui.visuals()))
                .show(ui, |ui| self.deck_pane(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(16))
            .show(ui, |ui| self.library(ui));

        self.show_editor(&ctx);
        self.show_settings(&ctx);
        self.file_drops(&ctx);
        self.drag_ghost(&ctx);
        self.show_toasts(&ctx);
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            theme::logo(ui);
            ui.label(RichText::new("Soundboard").size(17.0).strong());
            ui.add_space(6.0);
            let (text, tip, ok) = self.deck_chip();
            theme::chip(ui, &text, ok).on_hover_text(tip);
            let (text, tip, ok) = self.hotkey_chip();
            theme::chip(ui, &text, ok).on_hover_text(tip);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("⚙").on_hover_text("Settings").clicked() {
                    self.open_settings();
                }
                if ui
                    .add(egui::Button::new(RichText::new("+ Add").color(Color32::WHITE)).fill(theme::PRIMARY))
                    .clicked()
                {
                    self.requests.push(Request::PickFiles(Pick::Add));
                }
                if ui
                    .add(egui::Button::new(RichText::new("■ Stop all").color(Color32::WHITE)).fill(theme::DANGER))
                    .on_hover_text("Stop all sounds and videos")
                    .clicked()
                {
                    self.core.stop_all();
                }
                let mut v = (self.config.settings.master_volume * 100.0).round();
                ui.add_sized(
                    egui::vec2(28.0, 20.0),
                    egui::Label::new(RichText::new(format!("{v}")).color(theme::muted(ui.visuals()))),
                );
                if ui
                    .add(egui::Slider::new(&mut v, 0.0..=100.0).show_value(false))
                    .on_hover_text("Master volume")
                    .changed()
                {
                    self.config.settings.master_volume = v / 100.0;
                    self.save_at = Some(Instant::now() + SAVE_DELAY);
                }
                ui.label("🔈");
            });
        });
    }

    /// Text, tooltip and "all good" of the Stream Deck chip.
    fn deck_chip(&self) -> (String, String, Option<bool>) {
        let decks = &self.decks;
        if !decks.is_empty() {
            let text = if decks.len() == 1 {
                format!(
                    "Stream Deck: {} ({} keys)",
                    model::deck_model(&decks[0].model),
                    decks[0].key_count
                )
            } else {
                let names: Vec<_> = decks.iter().map(|d| model::deck_model(&d.model)).collect();
                format!("Stream Decks: {}", names.join(", "))
            };
            let tip = decks
                .iter()
                .map(|d| format!("{}: {} keys, serial {}", model::deck_name(d), d.key_count, d.serial))
                .collect::<Vec<_>>()
                .join("\n");
            (text, tip, Some(self.deck_error.is_none()))
        } else if let Some(e) = &self.deck_error {
            ("Stream Deck: error".into(), e.clone(), Some(false))
        } else {
            (
                "Stream Deck: not connected".into(),
                "Plug in a Stream Deck; it is detected automatically.".into(),
                None,
            )
        }
    }

    fn hotkey_chip(&self) -> (String, String, Option<bool>) {
        let hk = &self.hotkeys;
        let text = if !hk.active {
            "Hotkeys: window only"
        } else if hk.backend == "portal" {
            "Hotkeys: global (portal)"
        } else {
            "Hotkeys: global"
        };
        let tip = if hk.messages.is_empty() {
            if hk.active { "Hotkeys work system-wide." } else { "" }.to_string()
        } else {
            hk.messages.join("\n")
        };
        (text.into(), tip, Some(hk.active && hk.messages.is_empty()))
    }

    /// Warnings from the deck and hotkey backends.
    fn banner(&self, ui: &mut egui::Ui) {
        let msgs: Vec<&String> = self.deck_error.iter().chain(&self.hotkeys.messages).collect();
        if msgs.is_empty() {
            return;
        }
        egui::Panel::top("banner")
            .frame(theme::banner_frame(ui.visuals()))
            .show(ui, |ui| {
                for m in msgs {
                    ui.label(format!("⚠ {m}"));
                }
            });
    }

    /// Files dropped from the file manager: onto a deck key, or as new
    /// buttons anywhere else.
    fn file_drops(&mut self, ctx: &egui::Context) {
        let (hovering, dropped, pos) = ctx.input(|i| {
            (
                !i.raw.hovered_files.is_empty(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>(),
                i.pointer.latest_pos(),
            )
        });
        let key = pos.and_then(|p| {
            self.key_rects
                .iter()
                .find(|(_, r)| r.contains(p))
                .map(|(k, r)| (k.clone(), *r))
        });
        if hovering {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("file-drop"),
            ));
            match &key {
                Some((_, r)) => {
                    painter.rect_stroke(*r, 10, (3.0, theme::OK), egui::StrokeKind::Outside);
                }
                None => {
                    let screen = ctx.content_rect();
                    painter.rect_filled(screen, 0, Color32::from_black_alpha(150));
                    painter.rect_stroke(
                        screen.shrink(12.0),
                        16,
                        egui::Stroke::new(2.0, theme::PRIMARY),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        screen.center(),
                        egui::Align2::CENTER_CENTER,
                        "Drop files to add buttons",
                        egui::FontId::proportional(22.0),
                        Color32::WHITE,
                    );
                }
            }
        }
        if !dropped.is_empty() {
            self.add_files(&dropped, key.map(|(k, _)| k));
        }
    }

    /// What is being dragged, under the pointer.
    fn drag_ghost(&mut self, ctx: &egui::Context) {
        let Some(item) = egui::DragAndDrop::payload::<DragItem>(ctx) else {
            return;
        };
        let Some(pos) = ctx.pointer_latest_pos() else {
            return;
        };
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        let rect = Rect::from_center_size(pos + egui::vec2(0.0, 10.0), egui::vec2(96.0, 76.0));
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::unique("drag-ghost"),
        ));
        let (color, label, icon) = match &*item {
            DragItem::Stop => (theme::STOP, "■ Stop all".to_string(), None),
            DragItem::Key { occ: model::Occupant::Stop, .. } => {
                (theme::STOP, "■ Stop all".to_string(), None)
            }
            DragItem::Button(id) | DragItem::Key { occ: model::Occupant::Button(id), .. } => {
                match self.config.button(id) {
                    Some(b) => (
                        theme::button_color(&b.color),
                        model::button_label(b),
                        b.icon.clone(),
                    ),
                    None => return,
                }
            }
        };
        let radius = CornerRadius::same(10);
        painter.add(egui::epaint::Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(110),
        }
        .as_shape(rect, radius));
        painter.rect_filled(rect, radius, color.gamma_multiply(0.92));
        if let Some(tex) = icon.and_then(|p| self.textures.icon(ctx, &p)) {
            theme::paint_cover(&painter, rect, radius, &tex);
            theme::bottom_shade(&painter, rect, radius);
        }
        let galley = painter.layout(
            label,
            egui::FontId::proportional(13.0),
            Color32::WHITE,
            rect.width() - 12.0,
        );
        let at = Pos2::new(rect.left() + 6.0, rect.bottom() - 6.0 - galley.size().y);
        painter.galley(at, galley, Color32::WHITE);
    }

    fn show_toasts(&self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .show(ctx, |ui| {
                for (msg, kind, _) in &self.toasts {
                    let accent = match kind {
                        ToastKind::Error => theme::DANGER,
                        ToastKind::Info => theme::PRIMARY,
                    };
                    egui::Frame::popup(ui.style())
                        .stroke(egui::Stroke::new(1.0, accent))
                        .show(ui, |ui| {
                            ui.set_max_width(380.0);
                            ui.label(msg);
                        });
                    ui.add_space(6.0);
                }
            });
    }
}
