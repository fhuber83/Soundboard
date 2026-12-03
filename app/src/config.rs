//! Persistent configuration (buttons + settings), stored as JSON in the
//! platform config directory (e.g. `~/.config/dev.soundboard.Soundboard/config.json`
//! or `%APPDATA%\dev.soundboard.Soundboard\config.json`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    #[default]
    Audio,
    Video,
}

/// What happens when a button is triggered while its sound is still playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PlayMode {
    /// Start another instance on top of the running one.
    Overlap,
    /// Stop the running instance and start from the beginning.
    #[default]
    Restart,
    /// Stop if playing, otherwise start.
    Toggle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Button {
    pub id: String,
    pub label: String,
    pub path: String,
    pub kind: MediaKind,
    /// CSS color used for the tile and the Stream Deck key background.
    pub color: String,
    /// Optional image shown on the tile / Stream Deck key.
    pub icon: Option<String>,
    /// 0.0 ..= 1.0
    pub volume: f32,
    pub mode: PlayMode,
    pub looped: bool,
    /// Keep the decoded audio in memory so playback starts without file I/O
    /// or decoding.
    pub cached: bool,
    /// Accelerator, e.g. `Ctrl+Shift+KeyA` (modifiers + DOM `KeyboardEvent.code`).
    pub hotkey: Option<String>,
    /// Zero-based Stream Deck key index per device serial number.
    pub deck_keys: BTreeMap<String, u8>,
    /// Pre-multi-deck key index (no serial). Moved into `deck_keys` by
    /// [`Config::migrate_legacy_deck_keys`] once a deck is connected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deck_key: Option<u8>,
}

impl Default for Button {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            path: String::new(),
            kind: MediaKind::Audio,
            color: "#3b82f6".into(),
            icon: None,
            volume: 1.0,
            mode: PlayMode::Restart,
            looped: false,
            cached: false,
            hotkey: None,
            deck_keys: BTreeMap::new(),
            deck_key: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub master_volume: f32,
    /// cpal device id (`host:device`), `None` = system default.
    pub output_device: Option<String>,
    /// Optional second output so you can hear what you send to e.g. a virtual mic.
    pub monitor_device: Option<String>,
    pub monitor_volume: f32,
    pub stop_all_hotkey: Option<String>,
    /// "Stop all" key per Stream Deck serial number.
    pub deck_stop_all_keys: BTreeMap<String, u8>,
    /// Pre-multi-deck "Stop all" key; see [`Button::deck_key`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deck_stop_all_key: Option<u8>,
    pub deck_brightness: u8,
    pub video_fullscreen: bool,
    pub video_always_on_top: bool,
    pub video_close_on_end: bool,
    /// Keep button videos opened with their decoder ready: instant start,
    /// but each holds a decoder (GPU memory with hardware decoding).
    pub video_preload: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            master_volume: 0.8,
            output_device: None,
            monitor_device: None,
            monitor_volume: 0.8,
            stop_all_hotkey: Some("Ctrl+Shift+Period".into()),
            deck_stop_all_keys: BTreeMap::new(),
            deck_stop_all_key: None,
            deck_brightness: 70,
            video_fullscreen: false,
            video_always_on_top: true,
            video_close_on_end: true,
            video_preload: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub buttons: Vec<Button>,
    pub settings: Settings,
}

impl Config {
    pub fn button(&self, id: &str) -> Option<&Button> {
        self.buttons.iter().find(|b| b.id == id)
    }

    /// Highest key index still stored in the old, serial-less format.
    pub fn max_legacy_deck_key(&self) -> Option<u8> {
        self.buttons
            .iter()
            .filter_map(|b| b.deck_key)
            .chain(self.settings.deck_stop_all_key)
            .max()
    }

    /// Moves serial-less key assignments (from configs written before
    /// multi-deck support) onto the deck with `serial`. Existing assignments
    /// on that deck win. Returns whether anything changed.
    pub fn migrate_legacy_deck_keys(&mut self, serial: &str) -> bool {
        let mut changed = false;
        for b in &mut self.buttons {
            if let Some(key) = b.deck_key.take() {
                b.deck_keys.entry(serial.to_owned()).or_insert(key);
                changed = true;
            }
        }
        if let Some(key) = self.settings.deck_stop_all_key.take() {
            self.settings
                .deck_stop_all_keys
                .entry(serial.to_owned())
                .or_insert(key);
            changed = true;
        }
        if changed {
            // A key belongs to one owner only; the stop key wins.
            let stop = self.settings.deck_stop_all_keys.get(serial).copied();
            let mut used = std::collections::HashSet::new();
            used.extend(stop);
            for b in &mut self.buttons {
                if let Some(&k) = b.deck_keys.get(serial)
                    && !used.insert(k)
                {
                    b.deck_keys.remove(serial);
                }
            }
        }
        changed
    }

    pub fn load(path: &Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::error!(
                    "config at {} is invalid ({e}); starting with defaults",
                    path.display()
                );
                // Keep the broken file around instead of silently overwriting it.
                let _ = std::fs::copy(path, path.with_extension("json.broken"));
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Write atomically so a crash never leaves a half-written config.
        let tmp: PathBuf = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path).context("replacing config file")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_deck_keys_load_and_migrate() {
        let json = r#"{
            "buttons": [
                {"id": "a", "deckKey": 0},
                {"id": "b", "deckKey": 2},
                {"id": "c"}
            ],
            "settings": {"deckStopAllKey": 5}
        }"#;
        let mut cfg: Config = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.max_legacy_deck_key(), Some(5));
        assert!(cfg.migrate_legacy_deck_keys("MINI"));
        assert_eq!(cfg.buttons[0].deck_keys.get("MINI"), Some(&0));
        assert_eq!(cfg.buttons[1].deck_keys.get("MINI"), Some(&2));
        assert!(cfg.buttons[2].deck_keys.is_empty());
        assert_eq!(cfg.settings.deck_stop_all_keys.get("MINI"), Some(&5));
        assert_eq!(cfg.max_legacy_deck_key(), None);
        assert!(!cfg.migrate_legacy_deck_keys("XL"));

        // Legacy fields are not written back.
        let out = serde_json::to_string(&cfg).unwrap();
        assert!(!out.contains("\"deckKey\""));
        assert!(!out.contains("\"deckStopAllKey\""));
    }

    #[test]
    fn migration_keeps_existing_assignments() {
        let json = r#"{
            "buttons": [
                {"id": "a", "deckKey": 1, "deckKeys": {"MINI": 3}},
                {"id": "b", "deckKey": 3}
            ]
        }"#;
        let mut cfg: Config = serde_json::from_str(json).unwrap();
        cfg.migrate_legacy_deck_keys("MINI");
        assert_eq!(cfg.buttons[0].deck_keys.get("MINI"), Some(&3));
        // Key 3 was already taken by "a".
        assert!(cfg.buttons[1].deck_keys.is_empty());
    }
}
