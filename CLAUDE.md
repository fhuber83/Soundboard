# CLAUDE.md

This file gives Claude Code (claude.ai/code) guidance for working in this repository.

## Project

Soundboard: a cross-platform (Linux + Windows) Tauri 2 app. It plays audio and video from global hotkeys, mouse clicks or an Elgato Stream Deck. The Rust backend is in `src-tauri/`. Direction: a lean native binary. Video is already native (FFmpeg + winit + wgpu); the web UI is slated to be replaced by a native one later, so prefer choices that don't deepen the dependency on Tauri/WebView. The UI in `ui/` is plain HTML/CSS/JS with **no bundler and no npm**. It uses the global `window.__TAURI__` API (`withGlobalTauri: true`), and `frontendDist` points straight at `../ui`. `README.md` covers user-facing features, setup, and the architecture overview.

## Commands

```sh
cargo tauri dev                                    # run with auto-rebuild
cargo tauri build                                  # release build + bundles (deb/rpm/AppImage/NSIS/MSI)
cd src-tauri && cargo run                          # run without the Tauri CLI
cargo test --manifest-path src-tauri/Cargo.toml    # all tests (what CI runs)
cargo test --manifest-path src-tauri/Cargo.toml ranges        # single test by name
cargo clippy --manifest-path src-tauri/Cargo.toml
```

Linux release builds link a trimmed static LGPL FFmpeg: `scripts/build-ffmpeg.sh` (into `src-tauri/ffmpeg-static/`), then `PKG_CONFIG_PATH=$PWD/src-tauri/ffmpeg-static/lib/pkgconfig cargo tauri build --features static-ffmpeg`. Without the feature, the system FFmpeg is linked dynamically (fine for development). The script's configure line decides which containers/codecs/hwaccels exist in releases — extend it when adding formats.

Cross-build for Windows from Linux: `FFMPEG_DIR=/path/to/ffmpeg-win64-lgpl-shared cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --no-bundle` (FFmpeg dev build from BtbN/FFmpeg-Builds; CI extracts it to `src-tauri/ffmpeg/`, and `tauri.windows.conf.json` bundles its DLLs).

`SOUNDBOARD_HWDEC=cuda|vaapi|vulkan|d3d11va|dxva2|none` forces a video decoder backend (default: first that works).

`SOUNDBOARD_TEST_MEDIA=/dir cargo test --manifest-path src-tauri/Cargo.toml media_matrix -- --ignored --nocapture` decodes every file in `/dir` (once and looped) and prints decoder, frame count, video/audio length and timestamp problems. Run it with `--features static-ffmpeg` to check what release builds can play.

Logging uses `env_logger` (default level `info`; override with `RUST_LOG`). UI code logs to the backend through the `ui_log` command, because WebView consoles aren't visible in release builds.

`SOUNDBOARD_CONFIG=/path/to/file.json` points the app at a different config file. Use it to test without touching your real config.

## Architecture

- **`core.rs`**: `Core` (config, triggering via `dispatch` → `trigger` → `play_button`, `save_config`/`apply_config`, the CLI's `handle_cli`), independent of the UI toolkit. It reports to the UI through `Events` (an `Event` enum: `Triggered`, `AudioPlaying`, `Error`, `DecksChanged`, `DeckError`, `ConfigChanged`, `HotkeyStatus`). Worker threads get `Events`, or `Arc<Core>` where they call back (deck keys, hotkeys).
- **`main.rs`**: the Tauri adapter, being replaced by a native egui UI. It manages `Arc<Core>` as Tauri state, turns `Event`s into web events, and wraps `Core` methods as `#[tauri::command]`s. `tauri_plugin_single_instance` must stay the **first** plugin. Later launches forward their argv to the running instance through it, and that forwarding is how the CLI works.
- **Worker threads talk over channels.** `audio.rs` and `deck.rs` each run their own thread and take commands over a `crossbeam_channel` (`AudioCmd`, `DeckCmd`). They report back through `Events`. Don't call audio or device APIs directly from command handlers. Send a command instead.
- **Config flow.** The UI owns editing. It sends the **whole** `Config` back with `save_config`, which saves the file atomically (tmp + rename) and then calls `apply_config`. `apply_config` reconfigures audio, sets deck brightness, and re-registers hotkeys **only if the bindings changed**: on Wayland every re-bind can pop up a desktop confirmation dialog.
- **Config model (`config.rs`).** Fields are serde `camelCase` with `#[serde(default)]`, so older config files still load. Keep new fields defaultable. An invalid config is copied to `config.json.broken` and the app starts with defaults.
- **Hotkeys (`hotkeys.rs`).** There are two backends. Windows and X11 use `tauri-plugin-global-shortcut`. Wayland uses the XDG GlobalShortcuts portal through `ashpd`, on Linux only, decided by `use_portal()`. Accelerators are stored as `Modifiers+Code` with DOM `KeyboardEvent.code` names (e.g. `Ctrl+Alt+Digit1`), and `to_xdg_trigger` converts them for the portal.
- **Stream Deck (`deck.rs`).** Uses `elgato-streamdeck` over hidapi, with hot-plug support for any number of decks: a manager thread scans every 2 s and owns one worker thread per connected deck. Decks are identified by serial number. Key assignments are `Button.deckKeys` / `Settings.deckStopAllKeys` (serial → key index). The old serial-less `deckKey` / `deckStopAllKey` fields are still read and get moved onto a deck by `migrate_legacy_deck_keys` once one connects (the backend saves and emits `config-changed`). The deck manager draws the key images itself (`deck_render.rs`: color, cover-fit icon, label in egui's bundled fonts, playing frame) from the config (`DeckCmd::Layout`, sent by `apply_config`) and the playing set (`DeckCmd::Playing`), and sends only keys that changed. The web UI's deck view still draws its own previews on a `<canvas>`.
- **Video (`video/`).** Native, no WebView. `video/mod.rs` runs its own winit event loop on a `video` thread (`with_any_thread`; Tauri keeps the main thread) and takes `VideoCmd`s through an `EventLoopProxy`. One video plays at a time; its window is created per playback (Wayland can't hide windows) and closed at the end, or kept black when "close on end" is off. `video/decode.rs` decodes with FFmpeg (`ffmpeg-next`, raw `ffi` for hwaccel): hardware device chosen once (`hw_device`), frames downloaded to NV12/I420 and converted to RGB in a wgpu shader. The soundtrack goes to the audio engine as an `AudioStream` (`AudioCmd::PlayStream`), so it uses the output + monitor devices; the primary output's played-sample count is the A/V clock (falls back to wall time when there's no audio, it ended, or the device stalls). With `Settings.videoPreload` (default on), up to `MAX_PRELOADS` button videos are kept opened and decoded to their first frame (`Prepared`) for an instant start; each holds an open (GPU) decoder.
- **Events** (backend → web UI, from `Event` in `main.rs`): `triggered`, `audio-playing`, `app-error`, `deck-changed` (list of connected decks), `deck-error`, `config-changed`, `hotkey-status`.

## Conventions / gotchas

- When you add a command, register it in `generate_handler![...]` in `main.rs`. Tauri maps camelCase JS arguments to snake_case Rust arguments.
- Only the `main` window is a Tauri window; its permissions are in `src-tauri/capabilities/default.json`.
- The code is platform-specific in places: `cfg(target_os = "linux")` covers ashpd, tokio and cpal-pulseaudio, and `cfg(windows)` covers hidapi `windows-native`. Make sure changes still compile on both platforms.
- Rust edition 2024.
- `.cargo/config.toml` (repo root, so it also applies with `--manifest-path`) raises the Windows main-thread stack to 8 MiB: FFmpeg's bindgen build script overflows the default 1 MiB.
- In-window drag and drop (library reordering, assigning tiles to Stream Deck keys in the split view) uses pointer events, not HTML5 DnD. With Tauri's OS file drop turned on, WebView2 on Windows never fires HTML5 drag events. OS file drops arrive through `onDragDropEvent` with physical-pixel positions.
