//! The app's event loop: one winit loop on the main thread hosts the egui
//! main window and the video window (winit allows a single event loop per
//! process). Other threads reach it through [`AppEvent`]s.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::core::{Core, Event};
use crate::gpu::Gpu;
use crate::gui::model::{AUDIO_EXT, IMAGE_EXT, VIDEO_EXT};
use crate::gui::{MainWindow, Pick, Request, SoundboardUi};
use crate::hotkeys::{self, Binding, GlobalHotkeys};
use crate::video::{Player, VideoEvent};

pub enum AppEvent {
    Core(Event),
    Video(VideoEvent),
    /// The command line of a later launch.
    Cli(Vec<String>),
    /// Hotkeys to register (global-hotkey backend).
    Hotkeys(Vec<Binding>),
    /// Files chosen in a file dialog.
    Picked(Pick, Vec<PathBuf>),
    /// Something for the UI arrived through a channel: redraw.
    Repaint,
    /// Files dragged over the window (Wayland, where winit has no drops).
    #[cfg(target_os = "linux")]
    FileDrag(crate::wayland_dnd::FileDrag),
}

pub struct App {
    core: Arc<Core>,
    proxy: EventLoopProxy<AppEvent>,
    player: Player,
    hotkeys: Option<GlobalHotkeys>,
    gpu: Option<Arc<Gpu>>,
    main: Option<MainWindow>,
    ui: SoundboardUi,
    /// A file dialog is open (only one at a time).
    picking: bool,
    modifiers: ModifiersState,
}

impl App {
    pub fn new(core: Arc<Core>, proxy: EventLoopProxy<AppEvent>, player: Player) -> App {
        let hotkeys = (!hotkeys::use_portal())
            .then(|| GlobalHotkeys::new(&core))
            .flatten();
        let wake = {
            let proxy = proxy.clone();
            Arc::new(move || {
                let _ = proxy.send_event(AppEvent::Repaint);
            })
        };
        App {
            ui: SoundboardUi::new(core.clone(), wake),
            core,
            proxy,
            player,
            hotkeys,
            gpu: None,
            main: None,
            picking: false,
            modifiers: ModifiersState::empty(),
        }
    }

    fn create_main_window(&mut self, el: &ActiveEventLoop) -> anyhow::Result<()> {
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title("Soundboard")
            .with_window_icon(crate::window_icon())
            .with_inner_size(LogicalSize::new(1100.0, 720.0))
            .with_min_inner_size(LogicalSize::new(520.0, 400.0));
        #[cfg(target_os = "linux")]
        {
            use winit::platform::{
                wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11,
            };
            attrs = WindowAttributesExtWayland::with_name(attrs, crate::APP_ID, "main");
            attrs = WindowAttributesExtX11::with_name(attrs, crate::APP_ID, "main");
        }
        let window = Arc::new(el.create_window(attrs)?);
        #[cfg(target_os = "linux")]
        {
            let proxy = self.proxy.clone();
            if let Err(e) = crate::wayland_dnd::start(&window, move |d| {
                let _ = proxy.send_event(AppEvent::FileDrag(d));
            }) {
                log::warn!("file drops from other apps won't work: {e:#}");
            }
        }
        let (gpu, surface) = Gpu::new(el, window.clone())?;
        let gpu = Arc::new(gpu);
        self.player.set_gpu(gpu.clone());
        self.main = Some(MainWindow::new(&gpu, window, surface));
        self.gpu = Some(gpu);
        self.track_monitor();
        Ok(())
    }

    /// Videos go fullscreen on the monitor showing the main window.
    fn track_monitor(&self) {
        let monitor = self
            .main
            .as_ref()
            .and_then(|m| m.window.current_monitor())
            .map(|m| (m.position().x, m.position().y));
        *self.core.main_monitor.lock().unwrap() = monitor;
    }

    fn show_main(&self) {
        if let Some(m) = &self.main {
            m.window.set_minimized(false);
            m.window.set_visible(true);
            m.window.focus_window();
        }
    }

    fn request_redraw(&self) {
        if let Some(m) = &self.main {
            m.window.request_redraw();
        }
    }

    fn pick_files(&mut self, pick: Pick) {
        if self.picking {
            return;
        }
        self.picking = true;
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("file-dialog".into())
            .spawn(move || {
                let media = [AUDIO_EXT, VIDEO_EXT].concat();
                let dialog = rfd::AsyncFileDialog::new();
                let dialog = match pick {
                    Pick::Add => dialog.set_title("Add sounds").add_filter("Audio & video", &media),
                    Pick::Media => dialog.set_title("Choose a file").add_filter("Audio & video", &media),
                    Pick::Icon => dialog.set_title("Choose an icon").add_filter("Images", IMAGE_EXT),
                }
                .add_filter("All files", &["*"]);
                let paths = if matches!(pick, Pick::Add) {
                    pollster::block_on(dialog.pick_files())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|f| f.path().to_path_buf())
                        .collect()
                } else {
                    pollster::block_on(dialog.pick_file())
                        .map(|f| vec![f.path().to_path_buf()])
                        .unwrap_or_default()
                };
                let _ = proxy.send_event(AppEvent::Picked(pick, paths));
            });
        if let Err(e) = spawned {
            self.picking = false;
            self.ui.toast(format!("Could not open the file dialog: {e}"));
        }
    }

    fn quit(&mut self, el: &ActiveEventLoop) {
        el.exit();
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.main.is_none()
            && let Err(e) = self.create_main_window(el)
        {
            log::error!("could not open the main window: {e:#}");
            el.exit();
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::Core(e) => {
                self.ui.event(e);
                self.request_redraw();
            }
            AppEvent::Video(e) => self.player.event(el, e),
            AppEvent::Cli(args) => {
                if !self.core.handle_cli(&args) || args.iter().any(|a| a == "--show") {
                    self.show_main();
                }
            }
            AppEvent::Hotkeys(bindings) => {
                if let Some(h) = &mut self.hotkeys {
                    h.apply(&self.core, bindings);
                }
            }
            AppEvent::Picked(pick, paths) => {
                self.picking = false;
                if !paths.is_empty() {
                    self.ui.picked(pick, paths);
                }
                self.request_redraw();
            }
            AppEvent::Repaint => self.request_redraw(),
            #[cfg(target_os = "linux")]
            AppEvent::FileDrag(d) => {
                use crate::wayland_dnd::FileDrag;
                let pos = |x: f64, y: f64| egui::pos2(x as f32, y as f32);
                if let Some(main) = &mut self.main {
                    match d {
                        FileDrag::Hover(x, y) => main.file_drag(Some(pos(x, y)), None),
                        FileDrag::Leave => main.file_drag(None, None),
                        FileDrag::Drop(x, y, paths) => main.file_drag(Some(pos(x, y)), Some(paths)),
                    }
                }
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.player.owns(id) {
            self.player.window_event(id, event);
            return;
        }
        let (Some(main), Some(gpu)) = (&mut self.main, &self.gpu) else {
            return;
        };
        if main.window.id() != id {
            return;
        }
        match &event {
            // Closing the main window quits, even if the video window is open.
            WindowEvent::CloseRequested => {
                self.quit(el);
                return;
            }
            WindowEvent::RedrawRequested => {
                let ui = &mut self.ui;
                main.redraw(gpu, |egui_ui| ui.show(egui_ui));
                for req in std::mem::take(&mut self.ui.requests) {
                    match req {
                        Request::PickFiles(pick) => self.pick_files(pick),
                    }
                }
                return;
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            // Key presses go to the UI first (hotkey capture, in-window
            // hotkeys) with their physical key; egui only knows logical keys.
            WindowEvent::KeyboardInput { event: key, .. }
                if key.state == ElementState::Pressed
                    && let PhysicalKey::Code(code) = key.physical_key =>
            {
                let typing = main.ctx.egui_wants_keyboard_input();
                if self.ui.key_pressed(code, self.modifiers, key.repeat, typing) {
                    main.window.request_redraw();
                    return;
                }
            }
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.track_monitor();
            }
            _ => {}
        }
        if let Some(main) = &mut self.main {
            main.on_event(gpu, &event);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let mut wake = match self.player.about_to_wait() {
            ControlFlow::WaitUntil(t) => Some(t),
            _ => None,
        };
        if let Some(main) = &self.main {
            let ui_wake = [main.repaint_at, self.ui.next_wakeup()]
                .into_iter()
                .flatten()
                .min();
            if let Some(t) = ui_wake {
                if t <= Instant::now() {
                    main.window.request_redraw();
                } else {
                    wake = Some(wake.map_or(t, |w| w.min(t)));
                }
            }
        }
        el.set_control_flow(match wake {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }
}
