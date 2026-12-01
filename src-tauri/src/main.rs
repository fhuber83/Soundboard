// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod deck;
mod hotkeys;
mod media_server;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use base64::Engine as _;
use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use audio::AudioCmd;
use config::{Button, Config, MediaKind, PlayMode};
use deck::{DeckCmd, DeckInfo, DeckState};
use hotkeys::{Action, HotkeyStatus, Hotkeys};

pub const APP_ID: &str = "dev.soundboard.Soundboard";
const VIDEO_WINDOW: &str = "video";

type Binding = (String, Action, String);

pub struct AppState {
    config: RwLock<Config>,
    config_path: PathBuf,
    audio: Sender<AudioCmd>,
    deck_tx: Sender<DeckCmd>,
    pub deck: DeckState,
    pub hotkeys: Hotkeys,
    bindings: Mutex<Option<Vec<Binding>>>,
    video: Mutex<VideoSlot>,
    media: Option<Arc<media_server::MediaServer>>,
}

/// Hand-over between the backend and the (long-lived, usually hidden) video
/// window. Until the page has registered its event listeners (signalled by
/// its `take_pending_video` call), requests are parked in `pending` instead of
/// being emitted, so none get lost while the window is still loading.
#[derive(Default)]
struct VideoSlot {
    ready: bool,
    pending: Option<VideoRequest>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VideoRequest {
    id: String,
    path: String,
    url: String,
    volume: f32,
    looped: bool,
    toggle: bool,
    close_on_end: bool,
    /// Whether the window is (being) made fullscreen; the page waits for the
    /// viewport to reach full size before showing the first frame.
    fullscreen: bool,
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
    state.video.lock().unwrap().pending = None;
    if let Some(win) = app.get_webview_window(VIDEO_WINDOW) {
        // The page blanks the video and then hides the window itself (via
        // `video_finished`), so no stale frame is shown when it reappears.
        let _ = win.emit("video-stop", close);
    }
}

fn play_video(app: &AppHandle, button: &Button, settings: &config::Settings) {
    let Some(media) = app.state::<AppState>().media.clone() else {
        let _ = app.emit(
            "app-error",
            "Video playback is unavailable (media server failed to start)",
        );
        return;
    };
    let req = VideoRequest {
        id: button.id.clone(),
        path: button.path.clone(),
        url: media.url_for(std::path::Path::new(&button.path)),
        volume: (button.volume * settings.master_volume).clamp(0.0, 1.0),
        looped: button.looped,
        toggle: button.mode == PlayMode::Toggle,
        close_on_end: settings.video_close_on_end,
        fullscreen: settings.video_fullscreen,
    };
    let fullscreen = settings.video_fullscreen;
    let on_top = settings.video_always_on_top;
    let app2 = app.clone();
    // Window creation must happen on the main thread (deadlocks on Windows otherwise).
    let _ = app.run_on_main_thread(move || {
        let Some(win) = ensure_video_window(&app2, fullscreen, on_top) else {
            return;
        };
        // The window is shown by the page (`video_show`) once the first frame
        // is decoded; apply settings that may have changed while it was hidden.
        if win.is_fullscreen().ok() != Some(fullscreen) {
            let _ = win.set_fullscreen(fullscreen);
        }
        let _ = win.set_always_on_top(on_top);
        let state = app2.state::<AppState>();
        let mut slot = state.video.lock().unwrap();
        if slot.ready {
            drop(slot);
            let _ = win.emit("video-play", req);
        } else {
            slot.pending = Some(req);
        }
    });
}

/// Returns the video window, creating it hidden if needed. The window lives
/// for the whole session (closing only hides it) so later plays skip the
/// WebView start-up. Must run on the main thread.
fn ensure_video_window(
    app: &AppHandle,
    fullscreen: bool,
    on_top: bool,
) -> Option<tauri::WebviewWindow> {
    if let Some(win) = app.get_webview_window(VIDEO_WINDOW) {
        return Some(win);
    }
    let mut builder =
        WebviewWindowBuilder::new(app, VIDEO_WINDOW, WebviewUrl::App("video.html".into()))
            .title("Soundboard – Video")
            .inner_size(960.0, 540.0)
            .fullscreen(fullscreen)
            .always_on_top(on_top)
            .background_color(tauri::window::Color(0, 0, 0, 255))
            .visible(false)
            .focused(false);
    // Create a fullscreen window at the monitor's size right away. Otherwise
    // it is created at 960x540 and then grows, and the web view draws the
    // first frames into the small top-left area before it catches up.
    if fullscreen && let Some(m) = video_monitor(app) {
        let size = m.size().to_logical::<f64>(m.scale_factor());
        let pos = m.position().to_logical::<f64>(m.scale_factor());
        log::info!(
            "video window: monitor {:?} {}x{} @ {},{} (scale {})",
            m.name(),
            size.width,
            size.height,
            pos.x,
            pos.y,
            m.scale_factor()
        );
        builder = builder
            .inner_size(size.width, size.height)
            .position(pos.x, pos.y);
    }
    match builder.build() {
        Ok(win) => Some(win),
        Err(e) => {
            log::error!("could not open video window: {e}");
            let _ = app.emit("app-error", format!("Could not open video window: {e}"));
            None
        }
    }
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

    // Pre-create the (hidden) video window so the first video starts fast.
    if state.media.is_some() && cfg.buttons.iter().any(|b| b.kind == MediaKind::Video) {
        let (fullscreen, on_top) = (s.video_fullscreen, s.video_always_on_top);
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(win) = ensure_video_window(&app2, fullscreen, on_top) {
                // Lost if the page is still loading; it then asks by itself.
                let _ = win.emit("video-preload", ());
            }
        });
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

/// The monitor the fullscreen video will most likely land on: the one showing
/// the main window, else the primary one, else the first one.
fn video_monitor(app: &AppHandle) -> Option<tauri::Monitor> {
    app.get_webview_window("main")
        .and_then(|w| w.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten())
        .or_else(|| app.available_monitors().ok()?.into_iter().next())
}

#[tauri::command]
fn take_pending_video(state: tauri::State<AppState>) -> Option<VideoRequest> {
    let mut slot = state.video.lock().unwrap();
    slot.ready = true;
    slot.pending.take()
}

/// How many button videos the video page keeps loaded at once.
const MAX_PRELOADED_VIDEOS: usize = 8;

/// URLs of the videos the video page keeps loaded for an instant start.
#[tauri::command]
fn video_preloads(state: tauri::State<AppState>) -> Vec<String> {
    let Some(media) = &state.media else {
        return Vec::new();
    };
    state
        .config
        .read()
        .unwrap()
        .buttons
        .iter()
        .filter(|b| b.kind == MediaKind::Video && !b.path.is_empty())
        .take(MAX_PRELOADED_VIDEOS)
        .map(|b| media.url_for(std::path::Path::new(&b.path)))
        .collect()
}

/// Called by the video page once the first frame is ready to be drawn.
#[tauri::command]
fn video_show(app: AppHandle) {
    if let Some(win) = app.get_webview_window(VIDEO_WINDOW) {
        let _ = win.show();
    }
}

/// Hides the video window; it is kept alive for the next video.
#[tauri::command]
fn video_finished(app: AppHandle) {
    if let Some(win) = app.get_webview_window(VIDEO_WINDOW) {
        let _ = win.hide();
    }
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
                &[
                    "mp3", "wav", "ogg", "flac", "m4a", "aac", "mp4", "webm", "mkv", "mov", "m4v",
                    "ogv",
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
            let brightness = config.settings.deck_brightness;
            app.manage(AppState {
                config: RwLock::new(config),
                config_path,
                audio: audio::spawn(handle.clone()),
                deck_tx,
                deck: DeckState::default(),
                hotkeys: Hotkeys::default(),
                bindings: Mutex::new(None),
                video: Mutex::new(VideoSlot::default()),
                media: media_server::MediaServer::start()
                    .inspect_err(|e| log::error!("media server failed to start: {e}"))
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
            if window.label() == VIDEO_WINDOW {
                match event {
                    // Keep the video window alive (hidden) for fast restarts.
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let _ = window.emit("video-stop", true);
                    }
                    WindowEvent::Destroyed => {
                        *window
                            .app_handle()
                            .state::<AppState>()
                            .video
                            .lock()
                            .unwrap() = VideoSlot::default();
                    }
                    _ => {}
                }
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
            take_pending_video,
            ui_log,
            configure_desktop_shortcuts,
            video_show,
            video_preloads,
            video_finished,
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
