//! The application core: configuration, triggering and the commands the UI
//! calls. Independent of the UI toolkit: the worker threads and the UI talk
//! to it through plain methods, and it reports back through [`Events`].

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use crossbeam_channel::Sender;
use serde::Serialize;

use crate::audio::{self, AudioCmd};
use crate::config::{Button, Config, MediaKind, PlayMode, Settings};
use crate::deck::{self, DeckCmd, DeckInfo, DeckState};
use crate::hotkeys::{self, Action, HotkeyStatus, Hotkeys};
use crate::video::{self, VideoCmd, VideoPlayer};

/// Something the UI should know about.
#[derive(Debug, Clone)]
pub enum Event {
    /// A button was triggered (by any means).
    Triggered(String),
    /// Ids of the buttons whose audio is playing now.
    AudioPlaying(Vec<String>),
    /// An error to show to the user.
    Error(String),
    /// The connected Stream Decks, largest first.
    DecksChanged(Vec<DeckInfo>),
    DeckError(Option<String>),
    /// The backend changed the config (e.g. migrated deck keys).
    ConfigChanged(Config),
    HotkeyStatus(HotkeyStatus),
}

/// Where events go: the UI's event queue. Cheap to clone, callable from any
/// thread.
#[derive(Clone)]
pub struct Events(Arc<dyn Fn(Event) + Send + Sync>);

impl Events {
    pub fn new(f: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Events(Arc::new(f))
    }

    pub fn send(&self, event: Event) {
        (self.0)(event);
    }

    /// Logs an error and shows it to the user.
    pub fn error(&self, msg: impl Into<String>) {
        let msg = msg.into();
        log::error!("{msg}");
        self.send(Event::Error(msg));
    }
}

type Binding = (String, Action, String);

pub struct Core {
    pub events: Events,
    config: RwLock<Config>,
    config_path: PathBuf,
    audio: Sender<AudioCmd>,
    deck_tx: Sender<DeckCmd>,
    pub deck: DeckState,
    pub hotkeys: Hotkeys,
    bindings: Mutex<Option<Vec<Binding>>>,
    video: Option<VideoPlayer>,
    /// Position of the monitor showing the main window: videos go
    /// fullscreen there. Kept up to date by the UI.
    pub main_monitor: Mutex<Option<(i32, i32)>>,
}

/// Everything the UI needs to start.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitialState {
    pub config: Config,
    pub decks: Vec<DeckInfo>,
    pub deck_error: Option<String>,
    pub hotkeys: HotkeyStatus,
    pub platform: &'static str,
    pub wayland: bool,
    pub config_path: String,
}

/// The config file: `$SOUNDBOARD_CONFIG`, or `config.json` in the
/// per-user config directory (the same one Tauri used).
pub fn config_path() -> anyhow::Result<PathBuf> {
    if let Some(p) = std::env::var_os("SOUNDBOARD_CONFIG") {
        return Ok(PathBuf::from(p));
    }
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    let base = base.ok_or_else(|| anyhow::anyhow!("no config directory (HOME/APPDATA unset)"))?;
    Ok(base.join(crate::APP_ID).join("config.json"))
}

impl Core {
    /// Loads the config and starts the worker threads.
    pub fn start(events: Events, config_path: PathBuf) -> Arc<Core> {
        let config = Config::load(&config_path);
        log::info!("config: {}", config_path.display());
        let (deck_tx, deck_rx) = crossbeam_channel::unbounded();
        // Playing buttons get a frame on their deck keys.
        let audio_events = {
            let (events, deck_tx) = (events.clone(), deck_tx.clone());
            Events::new(move |e| {
                if let Event::AudioPlaying(ids) = &e {
                    let _ = deck_tx.send(DeckCmd::Playing(ids.iter().cloned().collect()));
                }
                events.send(e);
            })
        };
        let audio = audio::spawn(audio_events);
        let video = VideoPlayer::spawn(events.clone(), audio.clone())
            .inspect_err(|e| log::error!("video player failed to start: {e:#}"))
            .ok();
        let brightness = config.settings.deck_brightness;
        let core = Arc::new(Core {
            events,
            config: RwLock::new(config),
            config_path,
            audio,
            deck_tx,
            deck: DeckState::default(),
            hotkeys: Hotkeys::default(),
            bindings: Mutex::new(None),
            video,
            main_monitor: Mutex::new(None),
        });
        deck::start(core.clone(), deck_rx, brightness);
        core.apply_config();
        core
    }

    /// Puts the Stream Decks back to their power-on screen; call right
    /// before exiting.
    pub fn shutdown(&self) {
        deck::shutdown(&self.deck_tx);
    }

    pub fn config(&self) -> Config {
        self.config.read().unwrap().clone()
    }

    pub fn initial_state(&self) -> InitialState {
        InitialState {
            config: self.config(),
            decks: self.deck.info.lock().unwrap().clone(),
            deck_error: self.deck.last_error.lock().unwrap().clone(),
            hotkeys: self.hotkeys.status(),
            platform: std::env::consts::OS,
            wayland: hotkeys::use_portal(),
            config_path: self.config_path.display().to_string(),
        }
    }

    // -----------------------------------------------------------------------
    // Triggering
    // -----------------------------------------------------------------------

    pub fn dispatch(&self, action: &Action) {
        match action {
            Action::Button(id) => self.trigger(id),
            Action::StopAll => self.stop_all(),
        }
    }

    pub fn deck_key_pressed(&self, serial: &str, key: u8) {
        let action = {
            let cfg = self.config.read().unwrap();
            if cfg.settings.deck_stop_all_keys.get(serial) == Some(&key) {
                Some(Action::StopAll)
            } else {
                cfg.buttons
                    .iter()
                    .find(|b| b.deck_keys.get(serial) == Some(&key))
                    .map(|b| Action::Button(b.id.clone()))
            }
        };
        if let Some(action) = action {
            self.dispatch(&action);
        }
    }

    pub fn trigger(&self, id: &str) {
        let (button, settings) = {
            let cfg = self.config.read().unwrap();
            let Some(b) = cfg.button(id) else { return };
            (b.clone(), cfg.settings.clone())
        };
        self.play_button(&button, &settings);
    }

    /// Plays an unsaved button (the editor's "Test" button).
    pub fn preview(&self, button: &Button) {
        let settings = self.config.read().unwrap().settings.clone();
        self.play_button(button, &settings);
    }

    fn play_button(&self, button: &Button, settings: &Settings) {
        if button.path.is_empty() {
            self.events.send(Event::Error(format!(
                "\"{}\" has no file assigned",
                button.label
            )));
            return;
        }
        self.events.send(Event::Triggered(button.id.clone()));
        match button.kind {
            MediaKind::Audio => {
                let _ = self.audio.send(AudioCmd::Play {
                    id: button.id.clone(),
                    path: PathBuf::from(&button.path),
                    volume: button.volume,
                    mode: button.mode,
                    looped: button.looped,
                });
            }
            MediaKind::Video => self.play_video(button, settings),
        }
    }

    pub fn stop_all(&self) {
        let _ = self.audio.send(AudioCmd::StopAll);
        let close = self.config.read().unwrap().settings.video_close_on_end;
        if let Some(v) = &self.video {
            v.send(VideoCmd::Stop { close });
        }
    }

    fn play_video(&self, button: &Button, settings: &Settings) {
        let Some(video) = &self.video else {
            self.events
                .send(Event::Error("Video playback is unavailable".into()));
            return;
        };
        video.send(VideoCmd::Play(video::PlayRequest {
            id: button.id.clone(),
            path: PathBuf::from(&button.path),
            volume: button.volume,
            looped: button.looped,
            toggle: button.mode == PlayMode::Toggle,
            fullscreen: settings.video_fullscreen,
            on_top: settings.video_always_on_top,
            close_on_end: settings.video_close_on_end,
            monitor: *self.main_monitor.lock().unwrap(),
        }));
    }

    // -----------------------------------------------------------------------
    // Configuration
    // -----------------------------------------------------------------------

    /// Saves a config edited by the UI and applies it.
    pub fn save_config(self: &Arc<Self>, config: Config) -> anyhow::Result<()> {
        config.save(&self.config_path)?;
        *self.config.write().unwrap() = config;
        self.apply_config();
        // A UI that loaded before the migration may send the old format back.
        self.migrate_legacy_deck_keys();
        Ok(())
    }

    fn apply_config(self: &Arc<Self>) {
        let cfg = self.config();
        let s = &cfg.settings;
        let _ = self.audio.send(AudioCmd::Configure {
            output: s.output_device.clone(),
            monitor: s.monitor_device.clone(),
            master: s.master_volume,
            monitor_volume: s.monitor_volume,
        });
        let _ = self.audio.send(AudioCmd::SetCached(
            cfg.buttons
                .iter()
                .filter(|b| b.cached && b.kind == MediaKind::Audio && !b.path.is_empty())
                .map(|b| PathBuf::from(&b.path))
                .collect(),
        ));
        let _ = self.deck_tx.send(DeckCmd::SetBrightness(s.deck_brightness));
        let _ = self.deck_tx.send(DeckCmd::Layout(Box::new(cfg.clone())));

        // Only re-register hotkeys when they actually changed: on Wayland every
        // re-bind may pop up a desktop confirmation dialog.
        let bindings = bindings_for(&cfg);
        let mut last = self.bindings.lock().unwrap();
        if last.as_ref() != Some(&bindings) {
            *last = Some(bindings.clone());
            drop(last);
            hotkeys::apply(self, bindings);
        }

        // Keep the first few button videos opened for an instant start.
        if let Some(v) = &self.video {
            v.send(VideoCmd::SetPreloads(
                cfg.buttons
                    .iter()
                    .filter(|b| s.video_preload && b.kind == MediaKind::Video && !b.path.is_empty())
                    .map(|b| PathBuf::from(&b.path))
                    .collect(),
            ));
        }
    }

    /// Configs from before multi-deck support store key indices without a
    /// deck serial. Once a deck is connected, assign them to the smallest
    /// connected deck they fit on (single-deck setups keep their layout),
    /// save, and tell the UI.
    pub fn migrate_legacy_deck_keys(&self) {
        let decks = self.deck.info.lock().unwrap().clone();
        let migrated = {
            let mut cfg = self.config.write().unwrap();
            let Some(max_key) = cfg.max_legacy_deck_key() else {
                return;
            };
            let Some(target) = decks
                .iter()
                .filter(|d| d.key_count > max_key)
                .min_by_key(|d| d.key_count)
            else {
                return;
            };
            cfg.migrate_legacy_deck_keys(&target.serial);
            log::info!(
                "assigned Stream Deck keys from the old config format to {} ({})",
                target.model,
                target.serial
            );
            if let Err(e) = cfg.save(&self.config_path) {
                log::error!("saving migrated config: {e:#}");
            }
            cfg.clone()
        };
        let _ = self
            .deck_tx
            .send(DeckCmd::Layout(Box::new(migrated.clone())));
        self.events.send(Event::ConfigChanged(migrated));
    }

    // -----------------------------------------------------------------------
    // Command line (also forwarded from later launches)
    // -----------------------------------------------------------------------

    /// Runs `--trigger` / `--stop-all` from `args` (including the program
    /// name). Returns true if the args contained an action.
    pub fn handle_cli(&self, args: &[String]) -> bool {
        let mut acted = false;
        let mut it = args.iter().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--trigger" | "-t" => {
                    acted = true;
                    let Some(name) = it.next() else { continue };
                    let id = {
                        let cfg = self.config.read().unwrap();
                        cfg.button(name)
                            .or_else(|| {
                                cfg.buttons
                                    .iter()
                                    .find(|b| b.label.eq_ignore_ascii_case(name))
                            })
                            .map(|b| b.id.clone())
                    };
                    match id {
                        Some(id) => self.trigger(&id),
                        None => log::warn!("--trigger: no button named {name:?}"),
                    }
                }
                "--stop-all" => {
                    acted = true;
                    self.stop_all();
                }
                "--show" => {}
                other => log::warn!("unknown argument {other:?}"),
            }
        }
        acted
    }
}

fn bindings_for(cfg: &Config) -> Vec<Binding> {
    let mut out: Vec<Binding> = cfg
        .buttons
        .iter()
        .filter_map(|b| {
            let hk = b.hotkey.as_ref().filter(|h| !h.is_empty())?;
            let label = if b.label.is_empty() {
                "Sound"
            } else {
                &b.label
            };
            Some((
                hk.clone(),
                Action::Button(b.id.clone()),
                format!("Soundboard: {label}"),
            ))
        })
        .collect();
    if let Some(hk) = cfg
        .settings
        .stop_all_hotkey
        .as_ref()
        .filter(|h| !h.is_empty())
    {
        out.push((hk.clone(), Action::StopAll, "Soundboard: Stop all".into()));
    }
    out
}
