//! UI-side rules for editing the config, independent of how it is drawn.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::{Button, Config, MediaKind};
use crate::deck::DeckInfo;

pub const VIDEO_EXT: &[&str] = &["mp4", "webm", "mkv", "mov", "m4v", "ogv", "avi"];
pub const AUDIO_EXT: &[&str] = &["mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac"];
/// Icon formats the `image` crate decodes for us.
pub const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];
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

/// The file name without extension.
pub fn basename(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// What a button is called in the UI.
pub fn button_label(b: &Button) -> String {
    if !b.label.is_empty() {
        b.label.clone()
    } else if !b.path.is_empty() {
        basename(&b.path)
    } else {
        "Untitled".into()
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

/// The product name for an `elgato-streamdeck` model id.
pub fn deck_model(model: &str) -> &str {
    match model {
        "Original" | "OriginalV2" => "Original",
        "Mini" | "MiniMk2" | "MiniDiscord" => "Mini",
        "MiniMk2Module" => "Mini Module",
        "Xl" | "XlV2" => "XL",
        "XlV2Module" => "XL Module",
        "Mk2" | "Mk2Scissor" => "MK.2",
        "Mk2Module" | "Mk2ModuleScissor" => "MK.2 Module",
        "Neo" => "Neo",
        "Plus" => "+",
        "PlusXl" => "+ XL",
        other => other,
    }
}

pub fn deck_name(deck: &DeckInfo) -> String {
    format!("Stream Deck {}", deck_model(&deck.model))
}

/// `Ctrl+Alt+KeyA` → `Ctrl + Alt + A`.
pub fn pretty_hotkey(accel: &str) -> String {
    accel
        .split('+')
        .map(|t| {
            if let Some(c) = t.strip_prefix("Key").filter(|c| c.chars().count() == 1) {
                c.to_string()
            } else if let Some(c) = t.strip_prefix("Digit").filter(|c| c.chars().count() == 1) {
                c.to_string()
            } else if let Some(rest) = t.strip_prefix("Numpad") {
                format!("Num {rest}")
            } else if let Some(rest) = t.strip_prefix("Arrow") {
                rest.to_string()
            } else {
                t.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

// ---------------------------------------------------------------------------
// Stream Deck key assignments
// ---------------------------------------------------------------------------

/// What sits on a deck key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Occupant {
    Stop,
    Button(String),
}

/// A key on a deck.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRef {
    pub serial: String,
    pub key: u8,
}

/// Something being dragged inside the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragItem {
    /// A library tile.
    Button(String),
    /// The "Stop all" chip.
    Stop,
    /// A deck key and what's on it.
    Key { at: KeyRef, occ: Occupant },
}

pub fn occupant(cfg: &Config, serial: &str, key: u8) -> Option<Occupant> {
    if cfg.settings.deck_stop_all_keys.get(serial) == Some(&key) {
        return Some(Occupant::Stop);
    }
    cfg.buttons
        .iter()
        .find(|b| b.deck_keys.get(serial) == Some(&key))
        .map(|b| Occupant::Button(b.id.clone()))
}

/// The key `occ` has on deck `serial`.
fn key_of(cfg: &Config, serial: &str, occ: &Occupant) -> Option<u8> {
    match occ {
        Occupant::Stop => cfg.settings.deck_stop_all_keys.get(serial).copied(),
        Occupant::Button(id) => cfg.button(id)?.deck_keys.get(serial).copied(),
    }
}

pub fn clear_key(cfg: &mut Config, serial: &str, key: u8) {
    let stops = &mut cfg.settings.deck_stop_all_keys;
    if stops.get(serial) == Some(&key) {
        stops.remove(serial);
    }
    for b in &mut cfg.buttons {
        if b.deck_keys.get(serial) == Some(&key) {
            b.deck_keys.remove(serial);
        }
    }
}

/// Puts `occ` on a key. A button or the stop key has one key per deck, so
/// this moves it there.
pub fn place_on(cfg: &mut Config, at: &KeyRef, occ: &Occupant) {
    clear_key(cfg, &at.serial, at.key);
    match occ {
        Occupant::Stop => {
            cfg.settings
                .deck_stop_all_keys
                .insert(at.serial.clone(), at.key);
        }
        Occupant::Button(id) => {
            if let Some(b) = cfg.buttons.iter_mut().find(|b| &b.id == id) {
                b.deck_keys.insert(at.serial.clone(), at.key);
            }
        }
    }
}

/// Moves `occ` from `from` (where it sits now, if anywhere) to `to`. On one
/// deck, whatever was on `to` swaps into `from`; otherwise it's replaced.
/// With `copy`, `occ` stays on `from` (another deck). False if nothing changed.
pub fn assign_key(
    cfg: &mut Config,
    occ: &Occupant,
    from: Option<&KeyRef>,
    to: &KeyRef,
    copy: bool,
) -> bool {
    let displaced = occupant(cfg, &to.serial, to.key);
    if displaced.as_ref() == Some(occ) {
        return false;
    }
    if let Some(f) = from
        && !copy
        && f.serial != to.serial
    {
        clear_key(cfg, &f.serial, f.key);
    }
    place_on(cfg, to, occ);
    if let (Some(d), Some(f)) = (displaced, from)
        && f.serial == to.serial
    {
        place_on(cfg, f, &d);
    }
    true
}

/// Drops a dragged item onto a key. `ctrl` copies a key to another deck.
pub fn drop_on_key(cfg: &mut Config, item: &DragItem, to: &KeyRef, ctrl: bool) -> bool {
    match item {
        DragItem::Key { at, occ } => {
            assign_key(cfg, occ, Some(at), to, ctrl && at.serial != to.serial)
        }
        DragItem::Button(id) => {
            let occ = Occupant::Button(id.clone());
            from_same_deck(cfg, occ, to)
        }
        DragItem::Stop => from_same_deck(cfg, Occupant::Stop, to),
    }
}

/// From the library or the stop chip: if `occ` already has a key on that
/// deck, it moves (and swaps) from there.
fn from_same_deck(cfg: &mut Config, occ: Occupant, to: &KeyRef) -> bool {
    let from = key_of(cfg, &to.serial, &occ).map(|key| KeyRef {
        serial: to.serial.clone(),
        key,
    });
    assign_key(cfg, &occ, from.as_ref(), to, false)
}

/// Moves button `id` to where `target` is in the library.
pub fn reorder(cfg: &mut Config, id: &str, target: &str) -> bool {
    let list = &mut cfg.buttons;
    let Some(from) = list.iter().position(|b| b.id == id) else {
        return false;
    };
    if id == target {
        return false;
    }
    let moved = list.remove(from);
    let Some(to) = list.iter().position(|b| b.id == target) else {
        list.insert(from, moved);
        return false;
    };
    list.insert(if from <= to { to + 1 } else { to }, moved);
    true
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

/// Adds a button per playable file; with `target`, the first one goes onto
/// that key, the rest onto free keys. Returns how many files were skipped.
pub fn add_files(
    config: &mut Config,
    decks: &[DeckInfo],
    paths: &[impl AsRef<Path>],
    mut target: Option<KeyRef>,
) -> usize {
    let mut skipped = 0;
    for path in paths {
        let path = path.as_ref();
        let Some(kind) = media_kind(path) else {
            skipped += 1;
            continue;
        };
        let n = config.buttons.len();
        let id = new_id();
        let deck_keys = if target.is_some() {
            BTreeMap::new()
        } else {
            next_free_deck_key(config, decks)
        };
        let path_str = path.display().to_string();
        config.buttons.push(Button {
            id: id.clone(),
            label: basename(&path_str),
            path: path_str,
            kind,
            color: COLORS[n % COLORS.len()].into(),
            deck_keys,
            ..Default::default()
        });
        if let Some(t) = target.take() {
            place_on(config, &t, &Occupant::Button(id));
        }
    }
    skipped
}

/// Stores an edited button. A deck key or hotkey belongs to one button only,
/// so other buttons lose them. Returns messages for the user.
pub fn save_button(cfg: &mut Config, b: Button) -> Vec<String> {
    let mut messages = Vec::new();
    for other in cfg.buttons.iter_mut().filter(|o| o.id != b.id) {
        for (serial, key) in &b.deck_keys {
            if other.deck_keys.get(serial) == Some(key) {
                other.deck_keys.remove(serial);
            }
        }
        if b.hotkey.is_some() && other.hotkey == b.hotkey {
            other.hotkey = None;
            messages.push(format!("Hotkey moved from \"{}\".", button_label(other)));
        }
    }
    for (serial, key) in &b.deck_keys {
        if cfg.settings.deck_stop_all_keys.get(serial) == Some(key) {
            cfg.settings.deck_stop_all_keys.remove(serial);
        }
    }
    match cfg.buttons.iter_mut().find(|o| o.id == b.id) {
        Some(slot) => *slot = b,
        None => cfg.buttons.push(b),
    }
    messages
}

/// Sets the "Stop all" keys; buttons on those keys lose them.
pub fn set_stop_keys(cfg: &mut Config, stop_keys: BTreeMap<String, u8>) {
    for (serial, key) in &stop_keys {
        for b in &mut cfg.buttons {
            if b.deck_keys.get(serial) == Some(key) {
                b.deck_keys.remove(serial);
            }
        }
    }
    cfg.settings.deck_stop_all_keys = stop_keys;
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

    fn at(serial: &str, key: u8) -> KeyRef {
        KeyRef {
            serial: serial.into(),
            key,
        }
    }

    /// Buttons "a", "b", "c"; a on A:0, b on A:1, c on B:0; stop on A:5.
    fn setup() -> Config {
        let mut cfg = Config::default();
        for (id, keys) in [("a", vec![("A", 0)]), ("b", vec![("A", 1)]), ("c", vec![("B", 0)])] {
            cfg.buttons.push(Button {
                id: id.into(),
                label: id.into(),
                deck_keys: keys.into_iter().map(|(s, k)| (s.into(), k)).collect(),
                ..Default::default()
            });
        }
        cfg.settings.deck_stop_all_keys.insert("A".into(), 5);
        cfg
    }

    fn keys(cfg: &Config, id: &str) -> Vec<(String, u8)> {
        cfg.button(id)
            .unwrap()
            .deck_keys
            .iter()
            .map(|(s, k)| (s.clone(), *k))
            .collect()
    }

    #[test]
    fn adds_buttons_on_free_keys() {
        let mut cfg = Config::default();
        cfg.settings.deck_stop_all_keys.insert("A".into(), 0);
        let decks = [deck("A", 2), deck("B", 6)];
        let files = ["/x/one.MP3", "/x/clip.mkv", "/x/notes.txt", "/x/two.wav"];
        let skipped = add_files(&mut cfg, &decks, &files, None);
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

    #[test]
    fn file_dropped_on_a_key_takes_it() {
        let mut cfg = setup();
        let decks = [deck("A", 6)];
        add_files(&mut cfg, &decks, &["/x/new.mp3", "/x/more.mp3"], Some(at("A", 1)));
        assert_eq!(keys(&cfg, "b"), vec![]);
        assert_eq!(cfg.buttons[3].deck_keys, BTreeMap::from([("A".into(), 1)]));
        // The second file gets the first free key.
        assert_eq!(cfg.buttons[4].deck_keys, BTreeMap::from([("A".into(), 2)]));
    }

    #[test]
    fn dragging_keys_swaps_on_one_deck_and_moves_or_copies_across() {
        let mut cfg = setup();
        let item = |cfg: &Config, s: &str, k| DragItem::Key {
            at: at(s, k),
            occ: occupant(cfg, s, k).unwrap(),
        };
        // a (A:0) onto b (A:1): swap.
        let it = item(&cfg, "A", 0);
        assert!(drop_on_key(&mut cfg, &it, &at("A", 1), false));
        assert_eq!(keys(&cfg, "a"), vec![("A".into(), 1)]);
        assert_eq!(keys(&cfg, "b"), vec![("A".into(), 0)]);
        // Onto itself: nothing.
        let it = item(&cfg, "A", 1);
        assert!(!drop_on_key(&mut cfg, &it, &at("A", 1), false));
        // a onto B:0 (c): move, c is replaced.
        let it = item(&cfg, "A", 1);
        assert!(drop_on_key(&mut cfg, &it, &at("B", 0), false));
        assert_eq!(keys(&cfg, "a"), vec![("B".into(), 0)]);
        assert_eq!(keys(&cfg, "c"), vec![]);
        // Ctrl: copy b to B:3, it stays on A:0.
        let it = item(&cfg, "A", 0);
        assert!(drop_on_key(&mut cfg, &it, &at("B", 3), true));
        assert_eq!(keys(&cfg, "b"), vec![("A".into(), 0), ("B".into(), 3)]);
        // The stop key moves like a button.
        let it = item(&cfg, "A", 5);
        assert!(drop_on_key(&mut cfg, &it, &at("A", 0), false));
        assert_eq!(cfg.settings.deck_stop_all_keys.get("A"), Some(&0));
        assert_eq!(keys(&cfg, "b"), vec![("A".into(), 5), ("B".into(), 3)]);
    }

    #[test]
    fn library_tile_onto_a_key() {
        let mut cfg = setup();
        // c has no key on A: it takes A:1, b loses it.
        assert!(drop_on_key(&mut cfg, &DragItem::Button("c".into()), &at("A", 1), false));
        assert_eq!(keys(&cfg, "c"), vec![("A".into(), 1), ("B".into(), 0)]);
        assert_eq!(keys(&cfg, "b"), vec![]);
        // a already sits on A:0: dropping it on A:1 swaps with c.
        assert!(drop_on_key(&mut cfg, &DragItem::Button("a".into()), &at("A", 1), false));
        assert_eq!(keys(&cfg, "a"), vec![("A".into(), 1)]);
        assert_eq!(keys(&cfg, "c"), vec![("A".into(), 0), ("B".into(), 0)]);
        // The stop chip onto B:0.
        assert!(drop_on_key(&mut cfg, &DragItem::Stop, &at("B", 0), false));
        assert_eq!(cfg.settings.deck_stop_all_keys.get("B"), Some(&0));
        assert_eq!(keys(&cfg, "c"), vec![("A".into(), 0)]);
    }

    #[test]
    fn reorders_like_the_web_ui() {
        let mut cfg = setup();
        let order = |cfg: &Config| cfg.buttons.iter().map(|b| b.id.as_str()).collect::<String>();
        assert!(reorder(&mut cfg, "a", "c"));
        assert_eq!(order(&cfg), "bca");
        assert!(reorder(&mut cfg, "a", "b"));
        assert_eq!(order(&cfg), "abc");
        assert!(!reorder(&mut cfg, "a", "a"));
    }

    #[test]
    fn saving_a_button_takes_its_keys_and_hotkey() {
        let mut cfg = setup();
        cfg.buttons[1].hotkey = Some("Ctrl+KeyB".into());
        let mut a = cfg.button("a").unwrap().clone();
        a.deck_keys = BTreeMap::from([("A".into(), 1), ("B".into(), 0)]);
        a.hotkey = Some("Ctrl+KeyB".into());
        let msgs = save_button(&mut cfg, a);
        assert_eq!(msgs, vec!["Hotkey moved from \"b\".".to_string()]);
        assert_eq!(keys(&cfg, "b"), vec![]);
        assert_eq!(keys(&cfg, "c"), vec![]);
        assert_eq!(cfg.buttons[1].hotkey, None);

        set_stop_keys(&mut cfg, BTreeMap::from([("B".into(), 0)]));
        assert_eq!(keys(&cfg, "a"), vec![("A".into(), 1)]);
    }

    #[test]
    fn hotkeys_read_nicely() {
        assert_eq!(pretty_hotkey("Ctrl+Alt+KeyA"), "Ctrl + Alt + A");
        assert_eq!(pretty_hotkey("Shift+Digit1"), "Shift + 1");
        assert_eq!(pretty_hotkey("Numpad7"), "Num 7");
        assert_eq!(pretty_hotkey("ArrowUp"), "Up");
        assert_eq!(pretty_hotkey("KeyboardX"), "KeyboardX");
    }
}
