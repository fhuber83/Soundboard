//! UI-side rules for editing the config, independent of how it is drawn.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::{Button, Config, MediaKind};
use crate::deck::DeckInfo;

pub const VIDEO_EXT: &[&str] = &["mp4", "webm", "mkv", "mov", "m4v", "ogv", "avi"];
pub const AUDIO_EXT: &[&str] = &["mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac"];
/// Colors given to new buttons, in turn.
pub const COLORS: &[&str] = &[
    "#3b82f6", "#8b5cf6", "#ec4899", "#ef4444", "#f97316", "#f59e0b", "#84cc16", "#10b981",
    "#14b8a6", "#06b6d4", "#64748b", "#334155",
];

fn ext(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Audio or video by file extension; `None` for files we don't play.
pub fn media_kind(path: &Path) -> Option<MediaKind> {
    let e = ext(path);
    if VIDEO_EXT.contains(&e.as_str()) {
        Some(MediaKind::Video)
    } else if AUDIO_EXT.contains(&e.as_str()) {
        Some(MediaKind::Audio)
    } else {
        None
    }
}

/// A new unique button id.
pub fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{nanos:x}{:x}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The first free key on the first deck that has one (decks largest first).
pub fn next_free_deck_key(config: &Config, decks: &[DeckInfo]) -> BTreeMap<String, u8> {
    for deck in decks {
        let mut used: Vec<u8> = config
            .buttons
            .iter()
            .filter_map(|b| b.deck_keys.get(&deck.serial).copied())
            .collect();
        used.extend(config.settings.deck_stop_all_keys.get(&deck.serial));
        if let Some(k) = (0..deck.key_count).find(|k| !used.contains(k)) {
            return BTreeMap::from([(deck.serial.clone(), k)]);
        }
    }
    BTreeMap::new()
}

/// Adds a button per playable file. Returns how many files were skipped.
pub fn add_files(config: &mut Config, decks: &[DeckInfo], paths: &[impl AsRef<Path>]) -> usize {
    let mut skipped = 0;
    for path in paths {
        let path = path.as_ref();
        let Some(kind) = media_kind(path) else {
            skipped += 1;
            continue;
        };
        let n = config.buttons.len();
        let deck_keys = next_free_deck_key(config, decks);
        config.buttons.push(Button {
            id: new_id(),
            label: path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: path.display().to_string(),
            kind,
            color: COLORS[n % COLORS.len()].into(),
            deck_keys,
            ..Default::default()
        });
    }
    skipped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck(serial: &str, keys: u8) -> DeckInfo {
        DeckInfo {
            model: "Mini".into(),
            serial: serial.into(),
            key_count: keys,
            rows: 2,
            columns: 3,
            image_size: (80, 80),
        }
    }

    #[test]
    fn adds_buttons_on_free_keys() {
        let mut cfg = Config::default();
        cfg.settings.deck_stop_all_keys.insert("A".into(), 0);
        let decks = [deck("A", 2), deck("B", 6)];
        let skipped = add_files(&mut cfg, &decks, &["/x/one.MP3", "/x/clip.mkv", "/x/notes.txt", "/x/two.wav"]);
        assert_eq!(skipped, 1);
        let b = &cfg.buttons;
        assert_eq!(b.len(), 3);
        assert_eq!((b[0].label.as_str(), b[0].kind), ("one", MediaKind::Audio));
        assert_eq!(b[1].kind, MediaKind::Video);
        // Deck A: key 0 is "Stop all", key 1 goes to the first file; then B.
        assert_eq!(b[0].deck_keys, BTreeMap::from([("A".into(), 1)]));
        assert_eq!(b[1].deck_keys, BTreeMap::from([("B".into(), 0)]));
        assert_eq!(b[2].deck_keys, BTreeMap::from([("B".into(), 1)]));
        assert_ne!(b[0].id, b[1].id);
        assert_eq!(b[1].color, COLORS[1]);
    }
}
