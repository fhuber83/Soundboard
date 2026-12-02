// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod deck;
mod hotkeys;
mod video;

use std::path::PathBuf;
use std::sync::{Mutex, RwLock};

use base64::Engine as _;
use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};

use audio::AudioCmd;
use config::{Button, Config, MediaKind, PlayMode};
use deck::{DeckCmd, DeckInfo, DeckState};
use hotkeys::{Action, HotkeyStatus, Hotkeys};
use video::VideoCmd;

pub const APP_ID: &str = "dev.soundboard.Soundboard";

type Binding = (String, Action, String);

pub struct AppState {
    config: RwLock<Config>,
    config_path: PathBuf,
    audio: Sender<AudioCmd>,
    deck_tx: Sender<DeckCmd>,
    pub deck: DeckState,
    pub hotkeys: Hotkeys,
    bindings: Mutex<Option<Vec<Binding>>>,
    video: Option<video::VideoPlayer>,
}

// ---------------------------------------------------------------------------
// Triggering
// ---------------------------------------------------------------------------

pub fn dispatch(app: &AppHandle, action: &Action) {
    match action {
        Action::Button(id) => trigger_button(app, id),
        Action::StopAll => stop_all(app),
    }
}

pub fn deck_key_pressed(app: &AppHandle, serial: &str, key: u8) {
    let state = app.state::<AppState>();
    let action = {
        let cfg = state.config.read().unwrap();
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
        dispatch(app, &action);
    }
}

fn trigger_button(app: &AppHandle, id: &str) {
    let state = app.state::<AppState>();
    let (button, settings) = {
        let cfg = state.config.read().unwrap();
        let Some(b) = cfg.button(id) else { return };
        (b.clone(), cfg.settings.clone())
    };
    play_button(app, &button, &settings);
}

fn play_button(app: &AppHandle, button: &Button, settings: &config::Settings) {
    let state = app.state::<AppState>();
    if button.path.is_empty() {
        let _ = app.emit(
            "app-error",
            format!("\"{}\" has no file assigned", button.label),
        );
        return;
    }
    let _ = app.emit("triggered", &button.id);
    match button.kind {
        MediaKind::Audio => {
            let _ = state.audio.send(AudioCmd::Play {
                id: button.id.clone(),
                path: PathBuf::from(&button.path),
                volume: button.volume,
                mode: button.mode,
                looped: button.looped,
            });
        }
        MediaKind::Video => play_video(app, button, settings),
    }
}

fn stop_all(app: &AppHandle) {
    let state = app.state::<AppState>();
    let _ = state.audio.send(AudioCmd::StopAll);
    let close = state.config.read().unwrap().settings.video_close_on_end;
    if let Some(v) = &state.video {
        v.send(VideoCmd::Stop { close });
    }
}

fn play_video(app: &AppHandle, button: &Button, settings: &config::Settings) {
    let state = app.state::<AppState>();
    let Some(video) = &state.video else {
        let _ = app.emit("app-error", "Video playback is unavailable");
        return;
    };
    // Go fullscreen on the monitor showing the main window.
    let monitor = app
        .get_webview_window("main")
        .and_then(|w| w.current_monitor().ok().flatten())
        .map(|m| (m.position().x, m.position().y));
    video.send(VideoCmd::Play(video::PlayRequest {
        id: button.id.clone(),
        path: PathBuf::from(&button.path),
        volume: button.volume,
        looped: button.looped,
        toggle: button.mode == PlayMode::Toggle,
        fullscreen: settings.video_fullscreen,
        on_top: settings.video_always_on_top,
        close_on_end: settings.video_close_on_end,
        monitor,
    }));
}

// ---------------------------------------------------------------------------
// Applying configuration
// ---------------------------------------------------------------------------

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

fn apply_config(app: &AppHandle) {
    let state = app.state::<AppState>();
    let cfg = state.config.read().unwrap().clone();
    let s = &cfg.settings;
    let _ = state.audio.send(AudioCmd::Configure {
        output: s.output_device.clone(),
        monitor: s.monitor_device.clone(),
        master: s.master_volume,
        monitor_volume: s.monitor_volume,
    });
    let _ = state.audio.send(AudioCmd::SetCached(
        cfg.buttons
            .iter()
            .filter(|b| b.cached && b.kind == MediaKind::Audio && !b.path.is_empty())
            .map(|b| PathBuf::from(&b.path))
            .collect(),
    ));
    let _ = state
        .deck_tx
        .send(DeckCmd::SetBrightness(s.deck_brightness));

    // Only re-register hotkeys when they actually changed: on Wayland every
    // re-bind may pop up a desktop confirmation dialog.
    let bindings = bindings_for(&cfg);
    let mut last = state.bindings.lock().unwrap();
    if last.as_ref() != Some(&bindings) {
        *last = Some(bindings.clone());
        drop(last);
        hotkeys::apply(app, bindings);
    }

    // Keep the first few button videos opened for an instant start.
    if let Some(v) = &state.video {
        v.send(VideoCmd::SetPreloads(
            cfg.buttons
                .iter()
                .filter(|b| s.video_preload && b.kind == MediaKind::Video && !b.path.is_empty())
                .map(|b| PathBuf::from(&b.path))
                .collect(),
        ));
    }
}

/// Configs from before multi-deck support store key indices without a deck
/// serial. Once a deck is connected, assign them to the smallest connected
/// deck they fit on (single-deck setups keep their layout), save, and tell
/// the UI.
pub fn migrate_legacy_deck_keys(app: &AppHandle) {
    let state = app.state::<AppState>();
    let decks = state.deck.info.lock().unwrap().clone();
    let migrated = {
        let mut cfg = state.config.write().unwrap();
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
        if let Err(e) = cfg.save(&state.config_path) {
            log::error!("saving migrated config: {e:#}");
        }
        cfg.clone()
    };
    let _ = app.emit("config-changed", migrated);
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitialState {
    config: Config,
    decks: Vec<DeckInfo>,
    deck_error: Option<String>,
    hotkeys: HotkeyStatus,
    platform: &'static str,
    wayland: bool,
    config_path: String,
}

#[tauri::command]
fn get_state(state: tauri::State<AppState>) -> InitialState {
    InitialState {
        config: state.config.read().unwrap().clone(),
        decks: state.deck.info.lock().unwrap().clone(),
        deck_error: state.deck.last_error.lock().unwrap().clone(),
        hotkeys: state.hotkeys.status(),
        platform: std::env::consts::OS,
        wayland: hotkeys::use_portal(),
        config_path: state.config_path.display().to_string(),
    }
}

#[tauri::command]
fn save_config(
    app: AppHandle,
    state: tauri::State<AppState>,
    config: Config,
) -> Result<(), String> {
    config
        .save(&state.config_path)
        .map_err(|e| format!("{e:#}"))?;
    *state.config.write().unwrap() = config;
    apply_config(&app);
    // A UI that loaded before the migration may send the old format back.
    migrate_legacy_deck_keys(&app);
    Ok(())
}

#[tauri::command]
fn list_audio_devices() -> Vec<audio::AudioDevice> {
    audio::list_devices()
}

#[tauri::command]
fn trigger(app: AppHandle, id: String) {
    trigger_button(&app, &id);
}

/// Plays an unsaved button (the editor's "Test" button).
#[tauri::command]
fn preview(app: AppHandle, state: tauri::State<AppState>, button: Button) {
    let settings = state.config.read().unwrap().settings.clone();
    play_button(&app, &button, &settings);
}

#[tauri::command]
fn stop_all_cmd(app: AppHandle) {
    stop_all(&app);
}

#[derive(Deserialize)]
struct KeyImage {
    key: u8,
    /// Base64 PNG; `None` clears the key.
    png: Option<String>,
}

#[tauri::command]
fn deck_set_images(
    state: tauri::State<AppState>,
    serial: String,
    images: Vec<KeyImage>,
) -> Result<(), String> {
    let mut decoded = Vec::with_capacity(images.len());
    for img in images {
        let image = match img.png {
            Some(b64) => {
                let b64 = b64.split_once(',').map(|(_, d)| d).unwrap_or(&b64);
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| e.to_string())?;
                Some(image::load_from_memory(&bytes).map_err(|e| e.to_string())?)
            }
            None => None,
        };
        decoded.push((img.key, image));
    }
    state
        .deck_tx
        .send(DeckCmd::SetImages {
            serial,
            images: decoded,
        })
        .map_err(|e| e.to_string())
}

/// Lets the web pages write to the backend log (WebView consoles aren't visible in release builds).
#[tauri::command]
fn ui_log(level: String, message: String) {
    match level.as_str() {
        "error" => log::error!(target: "ui", "{message}"),
        "warn" => log::warn!(target: "ui", "{message}"),
        _ => log::info!(target: "ui", "{message}"),
    }
}

/// Opens the desktop's own dialog for the portal shortcuts (Wayland only).
#[tauri::command]
fn configure_desktop_shortcuts(app: AppHandle) -> Result<(), String> {
    hotkeys::configure(&app)
}

#[tauri::command]
async fn pick_files(app: AppHandle, multiple: bool, images: bool) -> Vec<String> {
    use tauri_plugin_dialog::DialogExt;
    let mut dialog = app.dialog().file();
    dialog = if images {
        dialog.add_filter("Images", &["png", "jpg", "jpeg", "gif", "webp", "svg"])
    } else {
        dialog
            .add_filter(
                "Audio & video",
                // Same list as MEDIA_EXT in ui/app.js.
                &[
                    "mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac", "mp4", "webm", "mkv",
                    "mov", "m4v", "ogv", "avi",
                ],
            )
            .add_filter("All files", &["*"])
    };
    let picked = if multiple {
        dialog.blocking_pick_files().unwrap_or_default()
    } else {
        dialog.blocking_pick_file().into_iter().collect()
    };
    picked
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .map(|p| p.display().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// Command line (also forwarded from later launches to the running instance)
// ---------------------------------------------------------------------------

const USAGE: &str = "Usage: soundboard [--trigger <button id or label>]... [--stop-all] [--show]

Without options, starts the soundboard (or focuses the running one).
--trigger and --stop-all are sent to the running instance, so you can bind
them to keys in your compositor/window manager, scripts or other tools.";

/// Returns true if the args contained an action.
fn handle_cli(app: &AppHandle, args: &[String]) -> bool {
    let mut acted = false;
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--trigger" | "-t" => {
                acted = true;
                let Some(name) = it.next() else { continue };
                let id = {
                    let state = app.state::<AppState>();
                    let cfg = state.config.read().unwrap();
                    cfg.button(name)
                        .or_else(|| {
                            cfg.buttons
                                .iter()
                                .find(|b| b.label.eq_ignore_ascii_case(name))
                        })
                        .map(|b| b.id.clone())
                };
                match id {
                    Some(id) => trigger_button(app, &id),
                    None => log::warn!("--trigger: no button named {name:?}"),
                }
            }
            "--stop-all" => {
                acted = true;
                stop_all(app);
            }
            "--show" => {}
            other => log::warn!("unknown argument {other:?}"),
        }
    }
    acted
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }

    tauri::Builder::default()
        // Must be the first plugin: later launches forward their args here and exit.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !handle_cli(app, &args) || args.iter().any(|a| a == "--show") {
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(hotkeys::plugin())
        .setup(|app| {
            let handle = app.handle().clone();
            // SOUNDBOARD_CONFIG allows portable setups / multiple profiles.
            let config_path = match std::env::var_os("SOUNDBOARD_CONFIG") {
                Some(p) => PathBuf::from(p),
                None => app.path().app_config_dir()?.join("config.json"),
            };
            let config = Config::load(&config_path);
            log::info!("config: {}", config_path.display());

            let (deck_tx, deck_rx) = crossbeam_channel::unbounded();
            let audio_tx = audio::spawn(handle.clone());
            let brightness = config.settings.deck_brightness;
            app.manage(AppState {
                config: RwLock::new(config),
                config_path,
                audio: audio_tx.clone(),
                deck_tx,
                deck: DeckState::default(),
                hotkeys: Hotkeys::default(),
                bindings: Mutex::new(None),
                video: video::VideoPlayer::spawn(handle.clone(), audio_tx)
                    .inspect_err(|e| log::error!("video player failed to start: {e:#}"))
                    .ok(),
            });
            deck::start(handle.clone(), deck_rx, brightness);
            apply_config(&handle);
            let args: Vec<String> = std::env::args().collect();
            handle_cli(&handle, &args);
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the main window quits, even if the video window is open.
            if window.label() == "main" && matches!(event, WindowEvent::CloseRequested { .. }) {
                window.app_handle().exit(0);
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_config,
            list_audio_devices,
            trigger,
            preview,
            stop_all_cmd,
            deck_set_images,
            ui_log,
            configure_desktop_shortcuts,
            pick_files,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Soundboard")
        .run(|app, event| {
            // Put the Stream Decks back to their power-on screen (Elgato logo)
            // instead of leaving our key images on them.
            if let tauri::RunEvent::Exit = event {
                deck::shutdown(&app.state::<AppState>().deck_tx);
            }
        });
}
