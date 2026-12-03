# Soundboard

A cross-platform (Linux + Windows) soundboard: play sounds and videos with
**global hotkeys**, mouse clicks or an **Elgato Stream Deck**. It uses only
open-source libraries and needs neither the Elgato software nor an account.

A single native Rust binary: the UI is [egui](https://github.com/emilk/egui)
on winit + wgpu, video is decoded with FFmpeg. No WebView, no Electron.

## Installing

The [GitHub Actions builds](../../actions) produce a `.deb` and an AppImage
for Linux and an NSIS installer for Windows (per-user, no admin rights). The
`.deb` also installs the udev rule for the Stream Deck; with the AppImage,
install it by hand (see [Stream Deck setup](#stream-deck-setup)).

## Features

- Grid of buttons for audio (mp3, wav, ogg/vorbis, flac, m4a/aac) and video
  (mp4, webm, mkv, mov, …). Drag files onto the window to add them, and drag
  tiles to reorder them.
- Per button: label, color, icon image, volume, loop, and what a press does
  while the sound is still playing (restart, overlap, or stop/toggle).
- **Global hotkeys** that work while other apps are focused:
  - Windows and Linux/X11: native key grabs.
  - Linux/Wayland: the XDG *GlobalShortcuts* portal (KDE Plasma 6, GNOME 48+,
    Hyprland, …). The first time, your desktop asks you to confirm the
    shortcuts. You can rebind them later under Settings → *Configure in
    desktop…* or in your desktop's shortcut settings.
- **Stream Deck** via [`elgato-streamdeck`](https://github.com/OpenActionAPI/rust-elgato-streamdeck)
  (hidapi). Hot-plug support, and several decks can be used at once. Keys
  show the button's color, icon and label, and get a white frame while
  playing. One key per deck can act as "Stop all".
  Supported: every model with LCD keys that `elgato-streamdeck` knows:
  Original/V2/MK.2, Mini/Mini MK.2, XL/XL V2, Plus, Plus XL, Neo, and the
  module variants. The Pedal has no displays and isn't supported yet.
- **Output device selection** plus an optional **monitor output**: send
  sounds to a virtual mic for Discord/OBS and hear them on your headphones at
  the same time.
- Videos open in a separate black window (fullscreen and always-on-top are
  optional) that you can capture in OBS or put on a second screen. They are
  decoded with FFmpeg on the GPU (CUDA/VAAPI/Vulkan on Linux, D3D11VA/DXVA2
  on Windows, CPU as fallback), and their sound goes to the same output and
  monitor devices as audio buttons. Button videos are preloaded so they start
  instantly; turn this off in Settings to save memory (they then start in
  about 20–50 ms).
- **Command line**: `soundboard --trigger "Airhorn"` / `soundboard --stop-all`
  sends the command to the running instance. Use this to bind keys in
  compositors without the portal (Sway, …), in scripts, or in macro tools.

## Building

Prerequisites: Rust (stable), clang (for the FFmpeg bindings) and the FFmpeg
libraries.

**Linux** packages:

| Distro | Packages |
|---|---|
| Arch / CachyOS | `ffmpeg clang` |
| Debian / Ubuntu | `libudev-dev libasound2-dev libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev clang pkg-config` |
| Fedora | `systemd-devel alsa-lib-devel ffmpeg-free-devel clang` |

```sh
cd app
cargo run                 # debug build
cargo build --release     # -> target/release/soundboard
```

Release builds for Linux link a trimmed FFmpeg statically, so the binary
runs on any recent distro. Build it once (needs `nasm`, `meson`, `ninja`,
`libva-dev`/`libva`, zlib headers and git) and enable the feature:

```sh
scripts/build-ffmpeg.sh        # into app/ffmpeg-static/
PKG_CONFIG_PATH=$PWD/app/ffmpeg-static/lib/pkgconfig \
  cargo build --release --manifest-path app/Cargo.toml --features static-ffmpeg
```

For hardware video decoding you need the usual driver bits: VA-API drivers
(`intel-media-driver`, Mesa) on Intel/AMD, the proprietary driver on NVIDIA.
Set `SOUNDBOARD_HWDEC=cuda|vaapi|vulkan|d3d11va|dxva2|none` to pick a
decoder or turn hardware decoding off; the log shows which one is used.

**Windows** needs the MSVC build tools and a shared FFmpeg build: extract
e.g. `win64-lgpl-shared` from BtbN/FFmpeg-Builds to `app/ffmpeg/` and
set `FFMPEG_DIR` to that folder. `soundboard.exe` needs the DLLs from its
`bin/` next to it (or put `app/ffmpeg/bin` on `PATH` for `cargo run`).

### Cross-compiling for Windows from Linux

Needs LLVM (`clang`, `lld`, `llvm-rc`) and `cargo install cargo-xwin --locked`.
`cargo-xwin` downloads the Microsoft CRT and Windows SDK, which means you
accept Microsoft's license for them.

```sh
cd app
FFMPEG_DIR=$PWD/ffmpeg cargo xwin build --release --target x86_64-pc-windows-msvc
# -> target/x86_64-pc-windows-msvc/release/soundboard.exe (+ the FFmpeg DLLs)
```

### Installers

Installers are built with [cargo-packager](https://github.com/crabnebula-dev/cargo-packager)
(`cargo install cargo-packager --locked`) from the release binary, into
`app/target/packages/`:

```sh
cd app
cargo build --release [--features static-ffmpeg]
cargo packager --release -f deb,appimage   # Linux
cargo packager --release -f nsis           # Windows: copy ffmpeg/bin/*.dll to target/release/ first
```

The configuration is under `[package.metadata.packager]` in `app/Cargo.toml`.
The AppImage step can fail on two things: if it says `AppRun` "needs at least
mode 0755", run `chmod 755 ~/.cache/.cargo-packager/AppImage/AppRun-x86_64`;
if `strip` can't read a system library (newer distros), set `NO_STRIP=1`.
`.github/workflows/build.yml` builds all of them on every push.

## Stream Deck setup

- **Linux**: give your user access to the device. Install the udev rule once,
  then unplug and replug the deck:
  ```sh
  sudo cp linux/70-streamdeck.rules /etc/udev/rules.d/
  sudo udevadm control --reload-rules && sudo udevadm trigger
  ```
  The `.deb` package installs this rule automatically.
- **Windows**: quit the official Elgato Stream Deck app first. It holds the
  device exclusively.

While a deck is connected, the main window is split: the library of sounds
on the left, a live picture of each connected deck on the right. Drag a
sound onto a key to assign it. Drag a key onto another key to move it (on
the same deck, the two swap), and hold Ctrl to copy it to another deck
instead of moving it. Drop a key back on the library to clear it, drag the
red *Stop all* chip onto a key to make it the stop key, or drop files from
your file manager straight onto a key. Clicking a key plays it and
right-clicking edits it. The divider between the two panes can be dragged.

Keys can also be assigned in a button's editor (*Stream Deck key*). With
several decks connected, the editor shows one picker per deck, and a button can sit on any
of them (or on several). Assignments are stored per deck serial number, so
they survive replugging and stay put while a deck is unplugged. The "Stop
all" key is set per deck in Settings.

## Routing sounds into voice chat (virtual mic)

Linux (PipeWire/PulseAudio):

```sh
# A virtual sink that apps like Discord can use as a microphone:
pactl load-module module-null-sink sink_name=soundboard sink_properties=device.description=Soundboard
pactl load-module module-remap-source master=soundboard.monitor source_name=soundboard_mic source_properties=device.description=Soundboard-Mic
```

Then choose **Soundboard** as *Output device* and your headphones as
*Monitor device* in Settings. In Discord, select **Soundboard-Mic** as your
input (or mix it with your real mic using `module-loopback`, qpwgraph, or
Helvum).

Windows: install a virtual audio cable (e.g. VB-CABLE), choose *CABLE Input*
as the output device and your headphones as the monitor.

Video soundtracks take the same route, so they reach the virtual mic too.

## Configuration

Config is stored in JSON at:

- Linux: `~/.config/dev.soundboard.Soundboard/config.json`
- Windows: `%APPDATA%\dev.soundboard.Soundboard\config.json`

Set `SOUNDBOARD_CONFIG=/path/to/profile.json` to use a different file
(portable setups, multiple profiles).

Hotkeys are stored as `Modifiers+Code` using DOM `KeyboardEvent.code` names,
e.g. `Ctrl+Alt+Digit1`, `Shift+F13`, `Numpad7`.

## Architecture

```
app/src/
  main.rs              startup: single-instance check, wiring, run the loop
  app.rs               the winit event loop (main thread): main window, video window, hotkeys
  core.rs              config, triggering, CLI; reports to the UI through events
  gpu.rs               wgpu device shared by all windows
  gui/                 egui UI: window.rs (egui-winit + egui-wgpu), ui.rs, model.rs
  ipc.rs               single instance over a local socket / named pipe
  config.rs            config model + atomic JSON persistence
  audio.rs             rodio/cpal engine thread (main + monitor output)
  hotkeys.rs           global-hotkey / XDG portal backends
  deck.rs              Stream Deck threads (hot-plug manager + one per deck)
  deck_render.rs       draws the Stream Deck key images
  video/mod.rs         video player: winit window + wgpu renderer
  video/decode.rs      FFmpeg demuxing/decoding (hardware accelerated)
```

One winit event loop on the main thread hosts the main window and the video
window; audio, Stream Deck, preloading and IPC run on their own threads and
post events to it. Video frames are decoded on the GPU, copied to system
memory as NV12 and converted to RGB in a shader. The soundtrack is fed into
the audio engine as a live stream; its playback position is the clock that
frames are timed against.

Stream Deck key images (color, icon, label, playing frame) are drawn in Rust
with egui's bundled fonts and sent to the device only when a key changes.

## Known limitations

- On Linux the audio stream appears in pavucontrol as `cpal-pulseaudio-<pid>`.
  That name is hard-coded in cpal, so pick the device in the app's settings
  instead of routing the stream per app.
- Wayland desktops without the GlobalShortcuts portal (e.g. Sway) fall back
  to in-window hotkeys. Use `soundboard --trigger …` bindings there.
