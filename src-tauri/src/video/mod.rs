//! Native video player: FFmpeg decoding (see [`decode`]) and a winit window
//! drawn with wgpu. It runs its own event loop on a dedicated thread, so it
//! does not depend on Tauri's windowing.
//!
//! The soundtrack is played by the audio engine ([`AudioCmd::PlayStream`]),
//! on the same output and monitor devices as sound buttons. Its playback
//! position is the clock the video frames are shown against.
//!
//! One video plays at a time. The window is created for a video and closed
//! when it ends (or kept black, with "close on end" off). Up to a few button
//! videos are kept opened and decoded up to their first frame, so they start
//! without delay.

pub mod decode;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use tauri::{AppHandle, Emitter};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId, WindowLevel};

use crate::audio::{AudioCmd, AudioStream};
use decode::{FrameQueue, Prepared, VideoFrame};

pub struct PlayRequest {
    pub id: String,
    pub path: PathBuf,
    pub volume: f32,
    pub looped: bool,
    pub toggle: bool,
    pub fullscreen: bool,
    pub on_top: bool,
    pub close_on_end: bool,
    /// Physical position of the monitor to go fullscreen on.
    pub monitor: Option<(i32, i32)>,
}

pub enum VideoCmd {
    Play(PlayRequest),
    /// Stops playback; with `close`, closes the window too.
    Stop {
        close: bool,
    },
    /// Videos to keep opened for an instant start.
    SetPreloads(Vec<PathBuf>),
}

enum UserEvent {
    Cmd(VideoCmd),
    Prepared(PathBuf, Result<Box<Prepared>, String>),
}

/// Handle to the video thread.
#[derive(Clone)]
pub struct VideoPlayer {
    proxy: EventLoopProxy<UserEvent>,
}

impl VideoPlayer {
    pub fn spawn(app: AppHandle, audio: Sender<AudioCmd>) -> anyhow::Result<VideoPlayer> {
        decode::init();
        let (tx, rx) = crossbeam_channel::bounded(1);
        std::thread::Builder::new()
            .name("video".into())
            .spawn(move || {
                let event_loop = match build_event_loop() {
                    Ok(el) => el,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let proxy = event_loop.create_proxy();
                let _ = tx.send(Ok(proxy.clone()));
                let mut player = Player::new(app, audio, proxy);
                if let Err(e) = event_loop.run_app(&mut player) {
                    log::error!("video event loop: {e}");
                }
            })?;
        let proxy = rx.recv()??;
        Ok(VideoPlayer { proxy })
    }

    pub fn send(&self, cmd: VideoCmd) {
        let _ = self.proxy.send_event(UserEvent::Cmd(cmd));
    }
}

fn build_event_loop() -> anyhow::Result<EventLoop<UserEvent>> {
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    // Tauri owns the main thread; winit may run elsewhere on Linux/Windows.
    #[cfg(target_os = "linux")]
    winit::platform::wayland::EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
    #[cfg(target_os = "linux")]
    winit::platform::x11::EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
    #[cfg(windows)]
    winit::platform::windows::EventLoopBuilderExtWindows::with_any_thread(&mut builder, true);
    Ok(builder.build()?)
}

/// What the decoder thread hands back once the file is open.
#[derive(Default)]
struct Session {
    queue: Arc<FrameQueue>,
    /// Set once the file is open: the soundtrack, if any.
    audio: OnceLock<Option<AudioStream>>,
}

impl Session {
    fn stop(&self) {
        self.queue.stop();
        if let Some(Some(a)) = self.audio.get() {
            a.stop();
        }
    }
}

struct Playing {
    id: String,
    session: Arc<Session>,
    close_on_end: bool,
    requested: Instant,
    /// Set once the first frame is on screen and the sound started.
    clock: Option<Clock>,
    /// End time of the frame on screen (seconds).
    shown_until: f64,
}

/// Playback clock: the soundtrack's position, or wall time for silent
/// videos (and after the soundtrack ended or its device went away).
struct Clock {
    audio: Option<AudioStream>,
    wall_start: Instant,
    wall_offset: f64,
    last: f64,
    last_change: Instant,
}

impl Clock {
    fn new(audio: Option<AudioStream>) -> Self {
        let now = Instant::now();
        Clock {
            audio,
            wall_start: now,
            wall_offset: 0.0,
            last: 0.0,
            last_change: now,
        }
    }

    fn now(&mut self) -> f64 {
        if let Some(a) = &self.audio {
            let t = a.clock();
            if t != self.last {
                self.last = t;
                self.last_change = Instant::now();
                return t;
            }
            // Not advancing although there is audio to play: the output is
            // gone (device change, stop-all). Same once the audio ended.
            let stalled =
                self.last_change.elapsed() > Duration::from_millis(500) && a.buffered() > 0.2;
            if !(stalled || a.drained()) {
                return t;
            }
            self.audio = None;
            self.wall_offset = t;
            self.wall_start = Instant::now();
        }
        self.wall_offset + self.wall_start.elapsed().as_secs_f64()
    }

    fn audio_done(&self) -> bool {
        self.audio.as_ref().is_none_or(AudioStream::drained)
    }
}

/// How long to wait for the audio engine to pick up the soundtrack before
/// starting without it.
const AUDIO_ATTACH_TIMEOUT: Duration = Duration::from_millis(300);
const MAX_PRELOADS: usize = 8;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

struct Player {
    app: AppHandle,
    audio: Sender<AudioCmd>,
    proxy: EventLoopProxy<UserEvent>,
    gpu: Option<Gpu>,
    win: Option<VideoWindow>,
    playing: Option<Playing>,
    preloads: HashMap<PathBuf, Box<Prepared>>,
    wanted: Vec<PathBuf>,
    loading: HashSet<PathBuf>,
    preload_tx: Option<Sender<PathBuf>>,
    last_click: Option<Instant>,
}

impl Player {
    fn new(app: AppHandle, audio: Sender<AudioCmd>, proxy: EventLoopProxy<UserEvent>) -> Self {
        Player {
            app,
            audio,
            proxy,
            gpu: None,
            win: None,
            playing: None,
            preloads: HashMap::new(),
            wanted: Vec::new(),
            loading: HashSet::new(),
            preload_tx: None,
            last_click: None,
        }
    }

    fn error(&self, msg: String) {
        log::error!("{msg}");
        let _ = self.app.emit("app-error", msg);
    }

    fn play(&mut self, el: &ActiveEventLoop, req: PlayRequest) {
        if req.toggle && self.playing.as_ref().is_some_and(|p| p.id == req.id) {
            self.stop(req.close_on_end);
            return;
        }
        self.stop(false);
        if let Err(e) = self.ensure_window(el, &req) {
            self.error(format!("Could not open video window: {e:#}"));
            return;
        }

        let prepared = self.preloads.remove(&req.path);
        if prepared.is_some() {
            // Prepare it again for the next time.
            self.request_preload(req.path.clone());
        }
        log::info!(
            "playing {} ({})",
            req.path.display(),
            if prepared.is_some() {
                "preloaded"
            } else {
                "cold"
            }
        );
        let session = Arc::new(Session::default());
        let s2 = session.clone();
        let audio_tx = self.audio.clone();
        let (id, path, volume, looped) = (req.id.clone(), req.path.clone(), req.volume, req.looped);
        let spawned = std::thread::Builder::new()
            .name("video-decode".into())
            .spawn(move || {
                let p = match prepared {
                    Some(p) => *p,
                    None => match Prepared::open(&path) {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = s2.audio.set(None);
                            s2.queue.fail(format!("{e:#}"));
                            return;
                        }
                    },
                };
                if let Some(hw) = p.hw {
                    log::debug!("decoding {} with {hw}", path.display());
                }
                let stream = p
                    .audio_format()
                    .map(|(ch, rate)| AudioStream::new(ch, rate));
                if let Some(s) = &stream {
                    let _ = audio_tx.send(AudioCmd::PlayStream {
                        id,
                        volume,
                        stream: s.clone(),
                    });
                }
                let _ = s2.audio.set(stream.clone());
                if let Some(s) = &stream
                    && s2.queue.is_stopped()
                {
                    s.stop();
                }
                decode::run(p, s2.queue.clone(), stream, looped);
            });
        if let Err(e) = spawned {
            self.error(format!("Could not start video decoder: {e}"));
            return;
        }
        self.playing = Some(Playing {
            id: req.id,
            session,
            close_on_end: req.close_on_end,
            requested: Instant::now(),
            clock: None,
            shown_until: 0.0,
        });
    }

    fn stop(&mut self, close: bool) {
        if let Some(p) = self.playing.take() {
            p.session.stop();
        }
        if close {
            self.win = None;
        } else if let Some(w) = &mut self.win {
            w.frame = None;
            w.window.request_redraw();
        }
    }

    fn ensure_window(&mut self, el: &ActiveEventLoop, req: &PlayRequest) -> anyhow::Result<()> {
        let fullscreen = req.fullscreen.then(|| {
            let monitor = req.monitor.and_then(|(x, y)| {
                el.available_monitors().find(|m| {
                    let p = m.position();
                    (p.x, p.y) == (x, y)
                })
            });
            Fullscreen::Borderless(monitor)
        });
        let level = if req.on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        };
        if let Some(w) = &self.win {
            if w.window.fullscreen().is_some() != req.fullscreen {
                w.window.set_fullscreen(fullscreen);
            }
            w.window.set_window_level(level);
            return Ok(());
        }

        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title("Soundboard – Video")
            .with_inner_size(LogicalSize::new(960.0, 540.0))
            .with_window_level(level)
            .with_visible(false)
            .with_active(false);
        // On Windows the swap chain is created while the window is still
        // windowed and it goes fullscreen afterwards: creating a DXGI swap
        // chain for a window that starts out fullscreen failed with
        // DXGI_ERROR_INVALID_CALL (seen with the CPU renderer in a VM).
        #[cfg(not(windows))]
        {
            attrs = attrs.with_fullscreen(fullscreen.clone());
        }
        #[cfg(target_os = "linux")]
        {
            use winit::platform::{
                wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11,
            };
            attrs = WindowAttributesExtWayland::with_name(attrs, crate::APP_ID, "video");
            attrs = WindowAttributesExtX11::with_name(attrs, crate::APP_ID, "video");
        }
        let window = Arc::new(el.create_window(attrs)?);
        if self.gpu.is_none() {
            self.gpu = Some(Gpu::new(el, window.clone())?);
        }
        let gpu = self.gpu.as_ref().unwrap();
        let win = VideoWindow::new(gpu, window)?;
        #[cfg(windows)]
        if fullscreen.is_some() {
            win.window.set_fullscreen(fullscreen);
        }
        self.win = Some(win);
        Ok(())
    }

    /// Advances playback: shows the window once the first frame is ready,
    /// reports errors, and ends playback when everything was shown.
    fn tick(&mut self) {
        let Some(p) = &mut self.playing else { return };
        if let Some(e) = p.session.queue.take_error() {
            let msg = format!("Cannot play video: {e}");
            log::error!("{msg}");
            let _ = self.app.emit("app-error", msg);
        }
        match &mut p.clock {
            None => {
                let Some(audio) = p.session.audio.get() else {
                    return; // still opening
                };
                if !p.session.queue.has_frames() {
                    if p.session.queue.finished() {
                        // Nothing to show (failed to open/decode).
                        let close = self.win.as_ref().is_none_or(|w| !w.shown);
                        self.stop(close);
                    }
                    return;
                }
                let attached = audio.as_ref().is_none_or(|a| a.outputs().is_some());
                if !attached && p.requested.elapsed() < AUDIO_ATTACH_TIMEOUT {
                    return;
                }
                let audio = audio.clone().filter(|a| a.outputs().unwrap_or(0) > 0);
                let first = p.session.queue.take_first().unwrap();
                p.shown_until = first.pts + 1.0 / 30.0;
                if let Some(a) = &audio {
                    a.start();
                }
                p.clock = Some(Clock::new(audio));
                log::info!(
                    "video started {} ms after the request",
                    p.requested.elapsed().as_millis()
                );
                if let (Some(w), Some(gpu)) = (&mut self.win, &self.gpu) {
                    w.set_frame(gpu, first);
                    w.show();
                }
            }
            Some(clock) => {
                let t = clock.now();
                if p.session.queue.finished() && t >= p.shown_until && clock.audio_done() {
                    log::info!("video ended at {t:.2} s");
                    let close = p.close_on_end;
                    self.stop(close);
                }
            }
        }
    }

    fn redraw(&mut self) {
        let (Some(w), Some(gpu)) = (&mut self.win, &self.gpu) else {
            return;
        };
        if let Some(p) = &mut self.playing
            && let Some(clock) = &mut p.clock
        {
            let t = clock.now();
            if let Some(f) = p.session.queue.take_due(t) {
                p.shown_until = f.pts + 1.0 / 30.0;
                w.set_frame(gpu, f);
            }
        }
        w.render(gpu);
    }

    fn set_preloads(&mut self, paths: Vec<PathBuf>) {
        let mut seen = HashSet::new();
        self.wanted = paths
            .into_iter()
            .filter(|p| seen.insert(p.clone()))
            .take(MAX_PRELOADS)
            .collect();
        let wanted: HashSet<&PathBuf> = self.wanted.iter().collect();
        self.preloads.retain(|p, _| wanted.contains(p));
        for p in self.wanted.clone() {
            if !self.preloads.contains_key(&p) {
                self.request_preload(p);
            }
        }
    }

    fn request_preload(&mut self, path: PathBuf) {
        if self.loading.contains(&path) {
            return;
        }
        if self.preload_tx.is_none() {
            let (tx, rx) = crossbeam_channel::unbounded::<PathBuf>();
            let proxy = self.proxy.clone();
            let spawned = std::thread::Builder::new()
                .name("video-preload".into())
                .spawn(move || {
                    for path in rx {
                        let result = Prepared::open(&path)
                            .map(Box::new)
                            .map_err(|e| format!("{e:#}"));
                        if proxy.send_event(UserEvent::Prepared(path, result)).is_err() {
                            break;
                        }
                    }
                });
            match spawned {
                Ok(_) => self.preload_tx = Some(tx),
                Err(e) => {
                    log::error!("could not start video preloader: {e}");
                    return;
                }
            }
        }
        self.loading.insert(path.clone());
        let _ = self.preload_tx.as_ref().unwrap().send(path);
    }

    fn prepared(&mut self, path: PathBuf, result: Result<Box<Prepared>, String>) {
        self.loading.remove(&path);
        if !self.wanted.contains(&path) {
            return;
        }
        match result {
            Ok(p) => {
                log::info!(
                    "preloaded {} ({})",
                    path.display(),
                    p.hw.unwrap_or("software decoding")
                );
                self.preloads.insert(path, p);
            }
            Err(e) => log::warn!("could not preload video: {e}"),
        }
    }
}

impl ApplicationHandler<UserEvent> for Player {
    fn resumed(&mut self, _el: &ActiveEventLoop) {}

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Cmd(VideoCmd::Play(req)) => self.play(el, req),
            UserEvent::Cmd(VideoCmd::Stop { close }) => self.stop(close),
            UserEvent::Cmd(VideoCmd::SetPreloads(paths)) => self.set_preloads(paths),
            UserEvent::Prepared(path, result) => self.prepared(path, result),
        }
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(w) = &mut self.win else { return };
        if w.window.id() != id {
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.stop(true),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = &self.gpu {
                    w.resize(gpu, size.width, size.height);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed
                    && event.logical_key == Key::Named(NamedKey::Escape) =>
            {
                // Cancels playback, also in fullscreen.
                self.stop(true);
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let now = Instant::now();
                if self.last_click.is_some_and(|t| now - t < DOUBLE_CLICK) {
                    self.last_click = None;
                    let fs = w
                        .window
                        .fullscreen()
                        .is_none()
                        .then_some(Fullscreen::Borderless(None));
                    w.window.set_fullscreen(fs);
                } else {
                    self.last_click = Some(now);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.tick();
        let started = self.playing.as_ref().is_some_and(|p| p.clock.is_some());
        if started && let Some(w) = &self.win {
            // Presenting with vsync paces this loop.
            w.window.request_redraw();
            el.set_control_flow(ControlFlow::Wait);
        } else if self.playing.is_some() {
            // Waiting for the first frame.
            el.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(4),
            ));
        } else {
            el.set_control_flow(ControlFlow::Wait);
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
    /// Stand-in for the V plane with NV12 frames.
    dummy: wgpu::TextureView,
}

const SHADER: &str = r#"
struct Params { m: mat4x4<f32>, nv12: u32, swap: u32, flip_x: u32, flip_y: u32 }
@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var u_tex: texture_2d<f32>;
@group(0) @binding(2) var v_tex: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;
@group(0) @binding(4) var<uniform> params: Params;

struct VsOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }

@vertex fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VsOut;
    o.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv;
    return o;
}

@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
    // Turn the picture upright (rotated phone videos).
    var tc = in.uv;
    if params.swap != 0u { tc = tc.yx; }
    if params.flip_x != 0u { tc.x = 1.0 - tc.x; }
    if params.flip_y != 0u { tc.y = 1.0 - tc.y; }
    let y = textureSample(y_tex, samp, tc).r;
    let u = textureSample(u_tex, samp, tc);
    let v = textureSample(v_tex, samp, tc).r;
    var c = vec2<f32>(u.r, v);
    if params.nv12 != 0u { c = u.rg; }
    let rgb = (params.m * vec4<f32>(y, c.x, c.y, 1.0)).rgb;
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

impl Gpu {
    fn new(el: &ActiveEventLoop, window: Arc<Window>) -> anyhow::Result<Gpu> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(
                Box::new(el.owned_display_handle()),
            ));
        let surface = instance.create_surface(window)?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        let info = adapter.get_info();
        log::info!("video renderer: {} ({:?})", info.name, info.backend);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("video"),
                required_limits:
                    wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
                ..Default::default()
            }))?;
        // wgpu panics on uncaught errors by default, which would take down
        // the video thread and with it all video playback.
        device.on_uncaptured_error(Arc::new(|e| log::error!("video renderer: {e}")));

        // The shader outputs gamma-encoded values: use a non-sRGB target.
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or(caps.formats.first().copied())
            .ok_or_else(|| anyhow::anyhow!("surface has no formats"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("yuv"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("yuv"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                tex_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("yuv"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("yuv"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let dummy = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("dummy"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        Ok(Gpu {
            instance,
            adapter,
            device,
            queue,
            pipeline,
            layout,
            sampler,
            format,
            dummy,
        })
    }
}

struct FrameTextures {
    key: (u32, u32, bool),
    planes: Vec<wgpu::Texture>,
    params: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// Display size (sample aspect ratio applied).
    display: (f64, f64),
}

/// Swap chain sizes tried when the window's own size cannot be configured;
/// the picture is stretched to the window.
const FALLBACK_SIZES: [(u32, u32); 2] = [(1920, 1080), (960, 540)];

/// Configures a surface, returning the error instead of panicking.
fn configure(
    gpu: &Gpu,
    surface: &wgpu::Surface,
    config: &wgpu::SurfaceConfiguration,
) -> Result<(), wgpu::Error> {
    let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    surface.configure(&gpu.device, config);
    match pollster::block_on(scope.pop()) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

struct VideoWindow {
    // Dropped before the window it draws to.
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    window: Arc<Window>,
    frame: Option<FrameTextures>,
    shown: bool,
}

impl VideoWindow {
    fn new(gpu: &Gpu, window: Arc<Window>) -> anyhow::Result<VideoWindow> {
        let surface = gpu.instance.create_surface(window.clone())?;
        let size = window.inner_size();
        let caps = surface.get_capabilities(&gpu.adapter);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: gpu.format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let mut config = config;
        if let Err(e) = configure(gpu, &surface, &config) {
            // Seen with the CPU renderer (no GPU, e.g. in a VM) on a
            // fullscreen window.
            log::warn!("cannot render at {}x{}: {e}", config.width, config.height);
            let mut last = e;
            let ok = FALLBACK_SIZES.iter().any(|&size| {
                (config.width, config.height) = size;
                match configure(gpu, &surface, &config) {
                    Ok(()) => {
                        log::info!("rendering video at {}x{} instead", size.0, size.1);
                        true
                    }
                    Err(e) => {
                        last = e;
                        false
                    }
                }
            });
            if !ok {
                anyhow::bail!("cannot set up video output: {last}");
            }
        }
        Ok(VideoWindow {
            surface,
            config,
            window,
            frame: None,
            shown: false,
        })
    }

    fn show(&mut self) {
        if !self.shown {
            self.shown = true;
            self.window.set_visible(true);
        }
        self.window.request_redraw();
    }

    fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let old = (self.config.width, self.config.height);
        (self.config.width, self.config.height) = (width, height);
        if let Err(e) = configure(gpu, &self.surface, &self.config) {
            log::warn!("cannot render at {width}x{height}: {e}");
            (self.config.width, self.config.height) = old;
            if let Err(e) = configure(gpu, &self.surface, &self.config) {
                log::error!("video output lost: {e}");
            }
        }
        self.window.request_redraw();
    }

    fn set_frame(&mut self, gpu: &Gpu, f: VideoFrame) {
        let (w, h) = (f.frame.width(), f.frame.height());
        let nv12 = f.is_nv12();
        let key = (w, h, nv12);
        if self.frame.as_ref().is_none_or(|t| t.key != key) {
            self.frame = Some(FrameTextures::new(gpu, &f, key));
        }
        let tex = self.frame.as_mut().unwrap();
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let planes: &[(u32, u32, u32)] = if nv12 {
            &[(w, h, 1), (cw, ch, 2)]
        } else {
            &[(w, h, 1), (cw, ch, 1), (cw, ch, 1)]
        };
        for (i, &(pw, ph, bpp)) in planes.iter().enumerate() {
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex.planes[i],
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                f.frame.data(i),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(f.frame.stride(i) as u32),
                    rows_per_image: Some(ph),
                },
                wgpu::Extent3d {
                    width: pw,
                    height: ph,
                    depth_or_array_layers: 1,
                },
            );
            let _ = bpp;
        }
        gpu.queue
            .write_buffer(&tex.params, 0, &params_bytes(&f, nv12));
        let sar = f.frame.aspect_ratio();
        let sar = if sar.numerator() > 0 && sar.denominator() > 0 {
            f64::from(sar)
        } else {
            1.0
        };
        let (dw, dh) = (w as f64 * sar, h as f64);
        tex.display = if f.orientation.swap {
            (dh, dw)
        } else {
            (dw, dh)
        };
    }

    fn render(&mut self, gpu: &Gpu) {
        let st = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if let Err(e) = configure(gpu, &self.surface, &self.config) {
                    log::error!("video output lost: {e}");
                }
                return;
            }
            _ => return,
        };
        let view = st.texture.create_view(&Default::default());
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if let Some(tex) = &self.frame {
                // Letterbox: fit the picture, keep its aspect ratio.
                let (sw, sh) = (self.config.width as f64, self.config.height as f64);
                let scale = (sw / tex.display.0).min(sh / tex.display.1);
                let (dw, dh) = (tex.display.0 * scale, tex.display.1 * scale);
                let (x, y) = (((sw - dw) / 2.0).floor(), ((sh - dh) / 2.0).floor());
                pass.set_viewport(
                    x as f32,
                    y as f32,
                    dw.round() as f32,
                    dh.round() as f32,
                    0.0,
                    1.0,
                );
                pass.set_pipeline(&gpu.pipeline);
                pass.set_bind_group(0, &tex.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        gpu.queue.submit([enc.finish()]);
        self.window.pre_present_notify();
        gpu.queue.present(st);
    }
}

impl FrameTextures {
    fn new(gpu: &Gpu, f: &VideoFrame, key: (u32, u32, bool)) -> FrameTextures {
        let (w, h, nv12) = key;
        let make = |label, width, height, format| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let planes = if nv12 {
            vec![
                make("y", w, h, wgpu::TextureFormat::R8Unorm),
                make("uv", cw, ch, wgpu::TextureFormat::Rg8Unorm),
            ]
        } else {
            vec![
                make("y", w, h, wgpu::TextureFormat::R8Unorm),
                make("u", cw, ch, wgpu::TextureFormat::R8Unorm),
                make("v", cw, ch, wgpu::TextureFormat::R8Unorm),
            ]
        };
        let views: Vec<wgpu::TextureView> = planes
            .iter()
            .map(|t| t.create_view(&Default::default()))
            .collect();
        let params = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: PARAMS_SIZE as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("yuv"),
            layout: &gpu.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(
                        views.get(2).unwrap_or(&gpu.dummy),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&gpu.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        let _ = f;
        FrameTextures {
            key,
            planes,
            params,
            bind_group,
            display: (w as f64, h as f64),
        }
    }
}

const PARAMS_SIZE: usize = 80;

/// Uniforms: the YUV→RGB matrix (column-major, offsets in the 4th column),
/// the NV12 flag and the orientation flags.
fn params_bytes(f: &VideoFrame, nv12: bool) -> [u8; PARAMS_SIZE] {
    let m = yuv_to_rgb(f.bt709(), f.full_range());
    let mut out = [0u8; PARAMS_SIZE];
    let rows = [m[0], m[1], m[2], [0.0, 0.0, 0.0, 1.0]];
    for (r, row) in rows.iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            let i = (c * 4 + r) * 4;
            out[i..i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    let o = f.orientation;
    for (i, flag) in [nv12, o.swap, o.flip_x, o.flip_y].into_iter().enumerate() {
        let at = 64 + i * 4;
        out[at..at + 4].copy_from_slice(&u32::from(flag).to_le_bytes());
    }
    out
}

/// Rows of a 3x4 matrix mapping (Y, U, V, 1) in 0..1 to RGB.
fn yuv_to_rgb(bt709: bool, full: bool) -> [[f32; 4]; 3] {
    let (kr, kb) = if bt709 {
        (0.2126, 0.0722)
    } else {
        (0.299, 0.114)
    };
    let kg = 1.0 - kr - kb;
    // Scale and offset of luma and chroma.
    let (ys, yo, cs) = if full {
        (1.0, 0.0, 1.0)
    } else {
        (255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0)
    };
    let co = 128.0 / 255.0;
    let rv = 2.0 * (1.0 - kr);
    let bu = 2.0 * (1.0 - kb);
    let gu = -bu * kb / kg;
    let gv = -rv * kr / kg;
    // rgb = ys*(Y - yo) + cs*(coeffs · (C - co))
    let row = |u: f64, v: f64| -> [f32; 4] {
        [
            ys as f32,
            (cs * u) as f32,
            (cs * v) as f32,
            (-ys * yo - cs * (u + v) * co) as f32,
        ]
    };
    [row(0.0, rv), row(gu, gv), row(bu, 0.0)]
}

#[cfg(test)]
mod tests {
    use super::yuv_to_rgb;

    fn apply(m: &[[f32; 4]; 3], y: f32, u: f32, v: f32) -> [f32; 3] {
        m.map(|r| r[0] * y + r[1] * u + r[2] * v + r[3])
    }

    #[test]
    fn limited_range_black_and_white() {
        for bt709 in [false, true] {
            let m = yuv_to_rgb(bt709, false);
            let black = apply(&m, 16.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
            let white = apply(&m, 235.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
            for c in black {
                assert!(c.abs() < 1e-4, "{black:?}");
            }
            for c in white {
                assert!((c - 1.0).abs() < 1e-4, "{white:?}");
            }
        }
    }

    #[test]
    fn bt709_red() {
        // Limited-range BT.709 pure red: Y=63, U=102, V=240.
        let m = yuv_to_rgb(true, false);
        let [r, g, b] = apply(&m, 63.0 / 255.0, 102.0 / 255.0, 240.0 / 255.0);
        assert!(
            (r - 1.0).abs() < 0.01 && g.abs() < 0.01 && b.abs() < 0.01,
            "{r} {g} {b}"
        );
    }
}
