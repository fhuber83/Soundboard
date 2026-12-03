// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod config;
mod core;
mod deck;
mod deck_render;
mod gpu;
mod gui;
mod hotkeys;
mod ipc;
mod video;
#[cfg(target_os = "linux")]
mod wayland_dnd;

use std::sync::Arc;

use winit::event_loop::EventLoop;

use crate::app::{App, AppEvent};
use crate::core::{Core, Events};
use crate::video::{Player, VideoPlayer, VideoSender};

pub const APP_ID: &str = "dev.soundboard.Soundboard";

/// The app icon for window decorations and taskbars (X11, Windows; Wayland
/// takes it from the desktop file that matches `APP_ID`).
pub fn window_icon() -> Option<winit::window::Icon> {
    let img = image::load_from_memory(include_bytes!("../icons/64x64.png"))
        .ok()?
        .into_rgba8();
    let (w, h) = img.dimensions();
    winit::window::Icon::from_rgba(img.into_raw(), w, h).ok()
}

const USAGE: &str = "Usage: soundboard [--trigger <button id or label>]... [--stop-all] [--show]

Without options, starts the soundboard (or focuses the running one).
--trigger and --stop-all are sent to the running instance, so you can bind
them to keys in your compositor/window manager, scripts or other tools.";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    if let Err(e) = run(args) {
        log::error!("{e:#}");
        std::process::exit(1);
    }
}

fn run(args: Vec<String>) -> anyhow::Result<()> {
    // A running instance takes over (and shows itself without actions).
    if ipc::send_to_running(&args) {
        return Ok(());
    }

    let event_loop = EventLoop::<AppEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();

    let events = {
        let proxy = proxy.clone();
        Events::new(move |e| {
            let _ = proxy.send_event(AppEvent::Core(e));
        })
    };
    let video_sender: VideoSender = {
        let proxy = proxy.clone();
        Arc::new(move |e| {
            let _ = proxy.send_event(AppEvent::Video(e));
        })
    };
    {
        let proxy = proxy.clone();
        hotkeys::set_registrar(move |bindings| {
            let _ = proxy.send_event(AppEvent::Hotkeys(bindings));
        });
    }

    let core = Core::start(
        events.clone(),
        core::config_path()?,
        VideoPlayer::new(video_sender.clone()),
    );
    {
        let proxy = proxy.clone();
        if let Err(e) = ipc::listen(move |args| {
            let _ = proxy.send_event(AppEvent::Cli(args));
        }) {
            log::warn!("other launches can't reach this one: {e}");
        }
    }
    core.handle_cli(&args);

    let player = Player::new(events, core.audio(), video_sender);
    let mut app = App::new(core.clone(), proxy, player);
    let result = event_loop.run_app(&mut app);
    // Put the Stream Decks back to their power-on screen (Elgato logo)
    // instead of leaving our key images on them.
    core.shutdown();
    Ok(result?)
}
