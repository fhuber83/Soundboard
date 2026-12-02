// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod core;
mod deck;
mod deck_render;
mod hotkeys;
mod video;

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, WindowEvent};

use crate::core::{Core, Event, Events, InitialState};
use config::{Button, Config};

pub const APP_ID: &str = "dev.soundboard.Soundboard";

type State<'a> = tauri::State<'a, Arc<Core>>;

/// Forwards core events to the web UI.
fn emit(app: &AppHandle, event: Event) {
    let _ = match event {
        Event::Triggered(id) => app.emit("triggered", id),
        Event::AudioPlaying(ids) => app.emit("audio-playing", ids),
        Event::Error(msg) => app.emit("app-error", msg),
        Event::DecksChanged(decks) => app.emit("deck-changed", decks),
        Event::DeckError(err) => app.emit("deck-error", err),
        Event::ConfigChanged(cfg) => app.emit("config-changed", cfg),
        Event::HotkeyStatus(status) => app.emit("hotkey-status", status),
    };
}

/// Remembers which monitor shows the main window (videos go fullscreen there).
fn track_monitor(app: &AppHandle) {
    let monitor = app
        .get_webview_window("main")
        .and_then(|w| w.current_monitor().ok().flatten())
        .map(|m| (m.position().x, m.position().y));
    *app.state::<Arc<Core>>().main_monitor.lock().unwrap() = monitor;
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_state(core: State) -> InitialState {
    core.initial_state()
}

#[tauri::command]
fn save_config(core: State, config: Config) -> Result<(), String> {
    core.save_config(config).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn list_audio_devices() -> Vec<audio::AudioDevice> {
    audio::list_devices()
}

#[tauri::command]
fn trigger(core: State, id: String) {
    core.trigger(&id);
}

#[tauri::command]
fn preview(core: State, button: Button) {
    core.preview(&button);
}

#[tauri::command]
fn stop_all_cmd(core: State) {
    core.stop_all();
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
fn configure_desktop_shortcuts(core: State) -> Result<(), String> {
    hotkeys::configure(&core)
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
// Startup
// ---------------------------------------------------------------------------

const USAGE: &str = "Usage: soundboard [--trigger <button id or label>]... [--stop-all] [--show]

Without options, starts the soundboard (or focuses the running one).
--trigger and --stop-all are sent to the running instance, so you can bind
them to keys in your compositor/window manager, scripts or other tools.";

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
            let core = app.state::<Arc<Core>>();
            if !core.handle_cli(&args) || args.iter().any(|a| a == "--show") {
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(hotkeys::plugin())
        .setup(|app| {
            let handle = app.handle().clone();
            hotkeys::set_tauri_app(handle.clone());
            let events = Events::new(move |e| emit(&handle, e));
            let core = Core::start(events, core::config_path()?);
            app.manage(core.clone());
            track_monitor(app.handle());
            core.handle_cli(&std::env::args().collect::<Vec<_>>());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                // Closing the main window quits, even if the video window is open.
                WindowEvent::CloseRequested { .. } => window.app_handle().exit(0),
                WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    track_monitor(window.app_handle())
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_config,
            list_audio_devices,
            trigger,
            preview,
            stop_all_cmd,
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
                app.state::<Arc<Core>>().shutdown();
            }
        });
}
