# CLAUDE.md

This file gives Claude Code (claude.ai/code) guidance for working in this repository.

## Project

Soundboard: a cross-platform (Linux + Windows) Tauri 2 app. It plays audio and video from global hotkeys, mouse clicks or an Elgato Stream Deck. The Rust backend is in `src-tauri/`. The UI in `ui/` is plain HTML/CSS/JS with **no bundler and no npm**. It uses the global `window.__TAURI__` API (`withGlobalTauri: true`), and `frontendDist` points straight at `../ui`. `README.md` covers user-facing features, setup, and the architecture overview.

## Commands

```sh
cargo tauri dev                                    # run with auto-rebuild
cargo tauri build                                  # release build + bundles (deb/rpm/AppImage/NSIS/MSI)
cd src-tauri && cargo run                          # run without the Tauri CLI
cargo test --manifest-path src-tauri/Cargo.toml    # all tests (what CI runs)
cargo test --manifest-path src-tauri/Cargo.toml ranges        # single test by name
cargo clippy --manifest-path src-tauri/Cargo.toml
```

Cross-build for Windows from Linux: `cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --no-bundle`.

Logging uses `env_logger` (default level `info`; override with `RUST_LOG`). UI code logs to the backend through the `ui_log` command, because WebView consoles aren't visible in release builds.

`SOUNDBOARD_CONFIG=/path/to/file.json` points the app at a different config file. Use it to test without touching your real config.

## Architecture

- **`main.rs`**: `AppState` (managed Tauri state), every `#[tauri::command]`, triggering (`dispatch` → `trigger_button` → `play_button`), the CLI (`--trigger`, `--stop-all`, `--show`), and the video window. `tauri_plugin_single_instance` must stay the **first** plugin. Later launches forward their argv to the running instance through it, and that forwarding is how the CLI works.
- **Worker threads talk over channels.** `audio.rs` and `deck.rs` each run their own thread and take commands over a `crossbeam_channel` (`AudioCmd`, `DeckCmd`). They report back to the UI with Tauri events. Don't call audio or device APIs directly from command handlers. Send a command instead.
- **Config flow.** The UI owns editing. It sends the **whole** `Config` back with `save_config`, which saves the file atomically (tmp + rename) and then calls `apply_config`. `apply_config` reconfigures audio, sets deck brightness, and re-registers hotkeys **only if the bindings changed**: on Wayland every re-bind can pop up a desktop confirmation dialog.
- **Config model (`config.rs`).** Fields are serde `camelCase` with `#[serde(default)]`, so older config files still load. Keep new fields defaultable. An invalid config is copied to `config.json.broken` and the app starts with defaults.
- **Hotkeys (`hotkeys.rs`).** There are two backends. Windows and X11 use `tauri-plugin-global-shortcut`. Wayland uses the XDG GlobalShortcuts portal through `ashpd`, on Linux only, decided by `use_portal()`. Accelerators are stored as `Modifiers+Code` with DOM `KeyboardEvent.code` names (e.g. `Ctrl+Alt+Digit1`), and `to_xdg_trigger` converts them for the portal.
- **Stream Deck (`deck.rs`).** Uses `elgato-streamdeck` over hidapi, with hot-plug support for any number of decks: a manager thread scans every 2 s and owns one worker thread per connected deck. Decks are identified by serial number. Key assignments are `Button.deckKeys` / `Settings.deckStopAllKeys` (serial → key index). The old serial-less `deckKey` / `deckStopAllKey` fields are still read and get moved onto a deck by `migrate_legacy_deck_keys` once one connects (the backend saves and emits `config-changed`). The UI draws key images on a `<canvas>` (in `ui/app.js`) and sends them per deck as base64 PNGs through `deck_set_images` (only keys that changed). The backend only decodes and scales them.
- **Video.** Plays in a separate `video` window (`ui/video.html` / `video.js`). Create that window on the main thread (`run_on_main_thread`), because it deadlocks on Windows otherwise. The window is pre-created hidden (by `apply_config`, when any video button exists) and lives for the whole session: closing, stop-all and close-on-end only hide it. Requests go through the `video-play` event once the page is ready (`AppState.video` / `take_pending_video`; earlier ones are parked as pending). The page shows the window itself (`video_show`) once the first frame is decoded, and blanks itself before hiding (`video_finished`) so no stale frame flashes. It keeps up to `MAX_PRELOADED_VIDEOS` button videos loaded in their own `<video>` elements (`video_preloads`, refreshed on `video-preload`), so they start instantly. `media_server.rs` is a loopback HTTP server with Range support. It exists because WebKitGTK can't stream `<video>` from `asset://`. Only files assigned to buttons can be fetched, each behind a random token.
- **Events** (backend → UI): `triggered`, `audio-playing`, `app-error`, `deck-changed` (list of connected decks), `deck-error`, `config-changed`, `hotkey-status`, `video-play`, `video-stop`, `video-preload`.

## Conventions / gotchas

- When you add a command, register it in `generate_handler![...]` in `main.rs`. Tauri maps camelCase JS arguments to snake_case Rust arguments.
- Windows can open the `main` and `video` windows. Their permissions are in `src-tauri/capabilities/default.json`. The CSP in `tauri.conf.json` allows media from `http://127.0.0.1:*` for the media server.
- The code is platform-specific in places: `cfg(target_os = "linux")` covers ashpd, tokio and cpal-pulseaudio, and `cfg(windows)` covers hidapi `windows-native`. Make sure changes still compile on both platforms.
- Rust edition 2024.
- In-window drag and drop (library reordering, assigning tiles to Stream Deck keys in the split view) uses pointer events, not HTML5 DnD. With Tauri's OS file drop turned on, WebView2 on Windows never fires HTML5 drag events. OS file drops arrive through `onDragDropEvent` with physical-pixel positions.
