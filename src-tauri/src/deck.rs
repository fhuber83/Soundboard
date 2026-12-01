//! Elgato Stream Deck support via the open-source `elgato-streamdeck` crate
//! (hidapi). A manager thread hot-plugs every connected deck and gives each
//! one its own worker thread, which forwards key presses and draws key images.
//! Decks are identified by their serial number.
//!
//! Key images are rendered by the web UI (canvas → PNG) so labels use the
//! same fonts/colors as the app; this module only scales them to the
//! device's native format.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError, select};
use elgato_streamdeck::{
    StreamDeck, StreamDeckInput, info::Kind, list_devices, new_hidapi, refresh_device_list,
};
use image::DynamicImage;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

/// How often the manager looks for newly plugged-in decks.
const SCAN_INTERVAL: Duration = Duration::from_secs(2);

pub enum DeckCmd {
    SetImages {
        serial: String,
        images: Vec<(u8, Option<DynamicImage>)>,
    },
    SetBrightness(u8),
    /// Resets every deck to its power-on state (Elgato logo), then acks.
    Shutdown(Sender<()>),
}

/// How long app exit waits for the decks to reset.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1500);

/// Commands from the manager to one device's worker thread.
enum WorkerCmd {
    SetImages(Vec<(u8, Option<DynamicImage>)>),
    SetBrightness(u8),
    Shutdown(Sender<()>),
}

/// Resets all connected decks to their power-on screen. Blocks until done
/// (or `SHUTDOWN_TIMEOUT`); call this right before the process exits.
pub fn shutdown(tx: &Sender<DeckCmd>) {
    let (ack_tx, ack_rx) = crossbeam_channel::bounded(1);
    if tx.send(DeckCmd::Shutdown(ack_tx)).is_ok() {
        let _ = ack_rx.recv_timeout(SHUTDOWN_TIMEOUT);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeckInfo {
    pub model: String,
    pub serial: String,
    pub key_count: u8,
    pub rows: u8,
    pub columns: u8,
    pub image_size: (usize, usize),
}

#[derive(Default)]
pub struct DeckState {
    /// Connected decks, largest first.
    pub info: Mutex<Vec<DeckInfo>>,
    pub last_error: Mutex<Option<String>>,
}

/// Starts the device manager thread. `AppState` must already be managed.
pub fn start(app: AppHandle, rx: Receiver<DeckCmd>, brightness: u8) {
    std::thread::Builder::new()
        .name("streamdeck".into())
        .spawn(move || run(app, rx, brightness))
        .expect("spawning stream deck thread");
}

fn set_error(app: &AppHandle, err: Option<String>) {
    let state = app.state::<crate::AppState>();
    let mut last = state.deck.last_error.lock().unwrap();
    if *last != err {
        if let Some(e) = &err {
            log::warn!("stream deck: {e}");
        }
        *last = err.clone();
        let _ = app.emit("deck-error", err);
    }
}

fn set_info(app: &AppHandle, infos: &BTreeMap<String, DeckInfo>) {
    let mut list: Vec<DeckInfo> = infos.values().cloned().collect();
    list.sort_by(|a, b| b.key_count.cmp(&a.key_count).then(a.serial.cmp(&b.serial)));
    *app.state::<crate::AppState>().deck.info.lock().unwrap() = list.clone();
    let _ = app.emit("deck-changed", list);
    crate::migrate_legacy_deck_keys(app);
}

fn run(app: AppHandle, rx: Receiver<DeckCmd>, mut brightness: u8) {
    let mut hid = loop {
        match new_hidapi() {
            Ok(h) => break h,
            Err(e) => {
                set_error(&app, Some(format!("HID API unavailable: {e}")));
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    };

    let (gone_tx, gone_rx) = crossbeam_channel::unbounded::<String>();
    let mut workers: HashMap<String, Sender<WorkerCmd>> = HashMap::new();
    let mut infos: BTreeMap<String, DeckInfo> = BTreeMap::new();
    // Decks that were found but could not be opened, by serial.
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    let mut next_scan = Instant::now();

    loop {
        if Instant::now() >= next_scan {
            let _ = refresh_device_list(&mut hid);
            let mut present = HashSet::new();
            let mut changed = false;
            for (kind, serial) in list_devices(&hid) {
                if !kind.is_visual() {
                    continue;
                }
                present.insert(serial.clone());
                if workers.contains_key(&serial) {
                    continue;
                }
                match StreamDeck::connect(&hid, kind, &serial) {
                    Ok(deck) => {
                        errors.remove(&serial);
                        let (tx, wrx) = crossbeam_channel::unbounded();
                        let (app2, gone, serial2) = (app.clone(), gone_tx.clone(), serial.clone());
                        let spawned = std::thread::Builder::new()
                            .name(format!("streamdeck-{serial}"))
                            .spawn(move || {
                                worker(app2, deck, kind, serial2, wrx, gone, brightness)
                            });
                        match spawned {
                            Ok(_) => {
                                workers.insert(serial.clone(), tx);
                                infos.insert(serial.clone(), info_for(kind, serial));
                                changed = true;
                            }
                            Err(e) => log::error!("spawning stream deck worker: {e}"),
                        }
                    }
                    Err(e) => {
                        let hint = if cfg!(target_os = "linux") {
                            " — install the udev rule (see README: linux/70-streamdeck.rules) and replug the device"
                        } else {
                            " — close the Elgato Stream Deck software, it locks the device"
                        };
                        errors.insert(
                            serial,
                            format!("Found {kind:?} but could not open it: {e}{hint}"),
                        );
                    }
                }
            }
            // Forget errors of decks that were unplugged.
            errors.retain(|serial, _| present.contains(serial));
            let err = (!errors.is_empty())
                .then(|| errors.values().cloned().collect::<Vec<_>>().join("\n"));
            set_error(&app, err);
            if changed {
                set_info(&app, &infos);
            }
            next_scan = Instant::now() + SCAN_INTERVAL;
        }

        select! {
            recv(rx) -> msg => match msg {
                Ok(DeckCmd::SetBrightness(b)) => {
                    brightness = b;
                    for w in workers.values() {
                        let _ = w.send(WorkerCmd::SetBrightness(b));
                    }
                }
                Ok(DeckCmd::SetImages { serial, images }) => {
                    if let Some(w) = workers.get(&serial) {
                        let _ = w.send(WorkerCmd::SetImages(images));
                    }
                }
                Ok(DeckCmd::Shutdown(ack)) => {
                    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
                    let acks: Vec<_> = workers
                        .values()
                        .filter_map(|w| {
                            let (tx, rx) = crossbeam_channel::bounded(1);
                            w.send(WorkerCmd::Shutdown(tx)).ok().map(|_| rx)
                        })
                        .collect();
                    for rx in acks {
                        let _ = rx.recv_deadline(deadline);
                    }
                    let _ = ack.send(());
                    return;
                }
                // App is shutting down; dropping the senders stops the workers.
                Err(_) => return,
            },
            recv(gone_rx) -> msg => {
                if let Ok(serial) = msg {
                    workers.remove(&serial);
                    infos.remove(&serial);
                    set_info(&app, &infos);
                }
            },
            default(next_scan.saturating_duration_since(Instant::now())) => {}
        }
    }
}

/// Runs one connected deck until it is unplugged (reports its serial on
/// `gone`) or the manager goes away.
fn worker(
    app: AppHandle,
    deck: StreamDeck,
    kind: Kind,
    serial: String,
    rx: Receiver<WorkerCmd>,
    gone: Sender<String>,
    brightness: u8,
) {
    let _ = deck.reset();
    let _ = deck.set_brightness(brightness);
    log::info!("stream deck connected: {kind:?} ({serial})");

    let mut pressed = vec![false; kind.key_count() as usize];
    let result: Result<(), String> = 'device: loop {
        loop {
            match rx.try_recv() {
                Ok(WorkerCmd::SetBrightness(b)) => {
                    if let Err(e) = deck.set_brightness(b) {
                        break 'device Err(e.to_string());
                    }
                }
                Ok(WorkerCmd::SetImages(images)) => {
                    for (key, img) in images {
                        if key >= kind.key_count() {
                            continue;
                        }
                        let r = match img {
                            Some(img) => deck.set_button_image(key, img),
                            None => deck.clear_button_image(key),
                        };
                        if let Err(e) = r {
                            log::warn!("stream deck {serial} image for key {key}: {e}");
                        }
                    }
                    if let Err(e) = deck.flush() {
                        break 'device Err(e.to_string());
                    }
                }
                Ok(WorkerCmd::Shutdown(ack)) => {
                    let _ = deck.reset();
                    log::info!("stream deck {serial} reset");
                    let _ = ack.send(());
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break 'device Ok(()),
            }
        }

        match deck.read_input(Some(Duration::from_millis(40))) {
            Ok(StreamDeckInput::ButtonStateChange(states)) => {
                for (key, (&now, was)) in states.iter().zip(pressed.iter_mut()).enumerate() {
                    if now && !*was {
                        crate::deck_key_pressed(&app, &serial, key as u8);
                    }
                    *was = now;
                }
            }
            Ok(_) => {}
            Err(e) => break 'device Err(e.to_string()),
        }
    };

    match result {
        Ok(()) => {
            let _ = deck.reset();
        }
        Err(e) => {
            log::info!("stream deck {serial} disconnected: {e}");
            let _ = gone.send(serial);
        }
    }
}

fn info_for(kind: Kind, serial: String) -> DeckInfo {
    DeckInfo {
        model: format!("{kind:?}"),
        serial,
        key_count: kind.key_count(),
        rows: kind.row_count(),
        columns: kind.column_count(),
        image_size: kind.key_image_format().size,
    }
}
