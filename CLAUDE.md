# CLAUDE.md

This file gives Claude Code (claude.ai/code) guidance for working in this repository.

## Project

Soundboard: a cross-platform (Linux + Windows) native app. It plays audio and video from global hotkeys, mouse clicks or an Elgato Stream Deck. Everything is Rust in `app/`. Direction: a lean native binary. The UI is egui in our own winit loop (not eframe), drawn with wgpu; video is FFmpeg + wgpu in the same loop. There is no WebView and no Tauri anymore. `README.md` covers user-facing features, setup, and the architecture overview.

**Migration status** (branch `egui-ui`): the move from Tauri to egui is done (phases 1–4: shared event loop, the full UI in egui, packaging with cargo-packager, Tauri leftovers deleted, `src-tauri/` renamed to `app/`).

## Commands

```sh
cd app && cargo run                                         # run
cargo build --release --manifest-path app/Cargo.toml        # release binary
cargo test --manifest-path app/Cargo.toml                   # all tests (what CI runs)
cargo test --manifest-path app/Cargo.toml ranges            # single test by name
cargo clippy --manifest-path app/Cargo.toml --all-targets
```

Linux release builds link a trimmed static LGPL FFmpeg: `scripts/build-ffmpeg.sh` (into `app/ffmpeg-static/`), then `PKG_CONFIG_PATH=$PWD/app/ffmpeg-static/lib/pkgconfig cargo build --release --features static-ffmpeg`. Without the feature, the system FFmpeg is linked dynamically (fine for development). The script's configure line decides which containers/codecs/hwaccels exist in releases — extend it when adding formats.

Installers: cargo-packager (config: `[package.metadata.packager]` in `app/Cargo.toml`). In `app/`, after `cargo build --release`: `cargo packager --release -f deb,appimage` (Linux; `NO_STRIP=1` if linuxdeploy's strip chokes on system libraries) or `-f nsis` (Windows, per-user install; bundles the `target/release/*.dll` that `build.rs` copied). Output goes to `app/target/packages/`. The `.deb` names its desktop file `soundboard.desktop` (after the binary); `linux/soundboard.desktop.hbs` adds `StartupWMClass=dev.soundboard.Soundboard` so desktops still match the windows to it. CI (`.github/workflows/build.yml`) runs clippy, the tests and the packaging on Ubuntu 24.04 and Windows, and works around cargo-packager caching AppRun with mode 0764 (current appimagetool wants 0755).

Cross-build/check for Windows from Linux (in `app/`): `FFMPEG_DIR=$PWD/ffmpeg cargo xwin build --release --target x86_64-pc-windows-msvc` (or `cargo xwin clippy --target x86_64-pc-windows-msvc` to check that changes compile on Windows). `ffmpeg/` holds an FFmpeg dev build (win64 LGPL shared, from BtbN/FFmpeg-Builds); `build.rs` copies its DLLs next to the exe when the target is Windows and `FFMPEG_DIR` is set. `build.rs` also embeds the exe icon (`windows/soundboard.rc`, through `embed-resource`; cross builds use `llvm-rc`).

`SOUNDBOARD_HWDEC=cuda|vaapi|vulkan|d3d11va|dxva2|none` forces a video decoder backend (default: first that works).

`SOUNDBOARD_TEST_MEDIA=/dir cargo test --manifest-path app/Cargo.toml media_matrix -- --ignored --nocapture` decodes every file in `/dir` (once and looped) and prints decoder, frame count, video/audio length and timestamp problems. Run it with `--features static-ffmpeg` to check what release builds can play.

Logging uses `env_logger` (default level `info`; override with `RUST_LOG`; `wgpu_core=warn,wgpu_hal=warn,naga=warn` quiets the renderer).

`SOUNDBOARD_CONFIG=/path/to/file.json` points the app at a different config file. Use it to test without touching your real config.

## Architecture

- **`core.rs`**: `Core` (config, triggering via `dispatch` → `trigger` → `play_button`, `save_config`/`apply_config`, the CLI's `handle_cli`), independent of the UI toolkit. It reports to the UI through `Events` (an `Event` enum: `Triggered`, `AudioPlaying`, `Error`, `DecksChanged`, `DeckError`, `ConfigChanged`, `HotkeyStatus`). Worker threads get `Events`, or `Arc<Core>` where they call back (deck keys, hotkeys).
- **`main.rs`**: startup. Hands the command line to a running instance (`ipc::send_to_running`) and exits if there is one; otherwise builds the event loop, wires `Events`, the video sender and the hotkey registrar to `AppEvent`s through the `EventLoopProxy`, starts `Core` and the IPC listener, runs the app, and calls `core.shutdown()` (decks back to the Elgato logo) after the loop ends.
- **`app.rs`**: the one winit event loop, on the main thread (winit allows a single `EventLoop` per process, so nothing else may create one). `App` (`ApplicationHandler<AppEvent>`) owns the main window, the shared `Gpu`, the video `Player` and the `GlobalHotkeys`. Other threads only post `AppEvent`s (`Core`, `Video`, `Cli`, `Hotkeys`, `Picked`). It merges the wake-up times of the player and the UI into the control flow. Closing the main window quits. The file dialog (rfd, async + pollster) runs on a thread and posts `Picked`.
- **`gpu.rs`**: one wgpu instance/adapter/device/queue shared by all windows, a non-sRGB surface format (egui and the video shader output gamma-encoded colors), `surface_config`, and `configure` (error-scoped, so a bad swap chain is an error instead of a panic). `on_uncaptured_error` only logs.
- **`gui/`**: `window.rs` (`MainWindow`: egui-winit `State` + egui-wgpu `Renderer` on a surface; `file_drag` injects Wayland drops into egui's input). `ui.rs` (`SoundboardUi`: holds its own copy of the `Config`, edits it and saves the whole thing through `Core::save_config`; asks the app for loop-bound things via `Request`s; top bar, banner, toasts, key handling, file drops, drag ghost), with more `impl SoundboardUi` blocks in `library.rs` (tile grid), `deck_view.rs` (deck pane; key previews are `deck_render::render_key` output, so they match the device), `editor.rs` and `settings.rs` (egui `Modal`s). `model.rs` holds the editing rules (deck key assign/swap/copy, reorder, `save_button`, `add_files`; unit-tested), `keys.rs` maps winit `KeyCode`s to the stored DOM code names (winit uses the same names), `textures.rs` caches icon and key textures, `theme.rs` the colors. In-window drag and drop uses egui's `DragAndDrop` with `DragItem` payloads. `SOUNDBOARD_DEBUG_OPEN=settings|editor:<id>` (debug builds) opens a dialog at startup, for screenshots.
- **`wayland_dnd.rs`** (Linux): winit 0.30 has no file drops on Wayland, so this binds `wl_data_device` on winit's own connection (`Backend::from_foreign_display`, separate event queue on a thread) and posts `AppEvent::FileDrag` with positions. X11/Windows drops come from winit without a position (the last pointer position is used).
- **`ipc.rs`**: single instance over an `interprocess` local socket (Linux: `$XDG_RUNTIME_DIR/<APP_ID>.sock`, stale sockets replaced; Windows: a per-user named pipe). Later launches send their argv as one JSON line. That is how `--trigger`, `--stop-all` and `--show` work; an argv without actions focuses the window.
- **Worker threads talk over channels.** `audio.rs` and `deck.rs` each run their own thread and take commands over a `crossbeam_channel` (`AudioCmd`, `DeckCmd`). They report back through `Events`. Don't call audio or device APIs directly from command handlers. Send a command instead.
- **Config flow.** The UI owns editing. It sends the **whole** `Config` back with `save_config`, which saves the file atomically (tmp + rename) and then calls `apply_config`. `apply_config` reconfigures audio, sets deck brightness, and re-registers hotkeys **only if the bindings changed**: on Wayland every re-bind can pop up a desktop confirmation dialog.
- **Config model (`config.rs`).** Fields are serde `camelCase` with `#[serde(default)]`, so older config files still load. Keep new fields defaultable. An invalid config is copied to `config.json.broken` and the app starts with defaults.
- **Hotkeys (`hotkeys.rs`).** There are two backends. Windows and X11 use the `global-hotkey` crate: `GlobalHotkeys` lives on the main thread (Windows delivers presses to the registering thread), `hotkeys::apply` reaches it through the registrar (`AppEvent::Hotkeys`), and its event handler dispatches through `Hotkeys.global_map` (hotkey id → actions); accelerators parse with `HotKey::from_str`. Wayland uses the XDG GlobalShortcuts portal through `ashpd`, on Linux only, decided by `use_portal()`. Accelerators are stored as `Modifiers+Code` with DOM `KeyboardEvent.code` names (e.g. `Ctrl+Alt+Digit1`), and `to_xdg_trigger` converts them for the portal.
- **Stream Deck (`deck.rs`).** Uses `elgato-streamdeck` over hidapi, with hot-plug support for any number of decks: a manager thread scans every 2 s and owns one worker thread per connected deck. Decks are identified by serial number. Key assignments are `Button.deckKeys` / `Settings.deckStopAllKeys` (serial → key index). The old serial-less `deckKey` / `deckStopAllKey` fields are still read and get moved onto a deck by `migrate_legacy_deck_keys` once one connects (the backend saves and emits `ConfigChanged`). The deck manager draws the key images itself (`deck_render.rs`: color, cover-fit icon, label in egui's bundled fonts, playing frame) from the config (`DeckCmd::Layout`, sent by `apply_config`) and the playing set (`DeckCmd::Playing`), and sends only keys that changed.
- **Video (`video/`).** Native, no WebView. `video/mod.rs`: `Player` is a component of the app loop (`event`, `window_event`, `about_to_wait` returns its wake-up time) and draws with the shared `Gpu` (its YUV pipeline derefs to it). `Core` holds a `VideoPlayer` handle that posts `VideoCmd`s as `AppEvent::Video`; the preload thread posts its results the same way. One video plays at a time; its window is created per playback (Wayland can't hide windows) and closed at the end, or kept black when "close on end" is off. `video/decode.rs` decodes with FFmpeg (`ffmpeg-next`, raw `ffi` for hwaccel): hardware device chosen once (`hw_device`), frames downloaded to NV12/I420 and converted to RGB in a wgpu shader. The soundtrack goes to the audio engine as an `AudioStream` (`AudioCmd::PlayStream`), so it uses the output + monitor devices; the primary output's played-sample count is the A/V clock (falls back to wall time when there's no audio, it ended, or the device stalls). With `Settings.videoPreload` (default on), up to `MAX_PRELOADS` button videos are kept opened and decoded to their first frame (`Prepared`) for an instant start; each holds an open (GPU) decoder.
- **Events** (backend → UI): `Event`s arrive as `AppEvent::Core` on the main thread; `SoundboardUi::event` applies them and the window redraws.

## Conventions / gotchas

- Windows, surfaces and `GlobalHotKeyManager` are main-thread things: create and use them in `App`, never from worker threads; post an `AppEvent` instead.
- egui 0.38 asserts that every `TexturesDelta` is applied: drain `set`/`free` (see `MainWindow::redraw`), don't just iterate.
- egui's `Context::run` is now `run_ui` (takes a `&mut Ui`), panels are `egui::Panel::top(...)`, and `Id::new` is deprecated (`Id::unique` / `IdSalt`).
- Key presses reach `SoundboardUi::key_pressed` (physical `KeyCode` + modifiers) before egui; it returns true while capturing a hotkey so egui doesn't also get the key.
- The code is platform-specific in places: `cfg(target_os = "linux")` covers ashpd, tokio, cpal-pulseaudio and the Wayland/X11 window names, and `cfg(windows)` covers hidapi `windows-native`. Make sure changes still compile on both platforms.
- Rust edition 2024.
- `.cargo/config.toml` (repo root, so it also applies with `--manifest-path`) raises the Windows main-thread stack to 8 MiB: FFmpeg's bindgen build script overflows the default 1 MiB.
- On Linux, windows are named with `APP_ID` (`dev.soundboard.Soundboard`) via the Wayland/X11 attribute extensions, so desktops match them to the `.desktop` file.
