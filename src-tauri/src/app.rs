//! The app's event loop: one winit loop on the main thread hosts the egui
//! main window and the video window (winit allows a single event loop per
//! process). Other threads reach it through [`AppEvent`]s.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::window::{Window, WindowId};

use crate::core::{Core, Event};
use crate::gpu::Gpu;
use crate::gui::{MainWindow, Request, SoundboardUi};
use crate::hotkeys::{self, Binding, GlobalHotkeys};
use crate::video::{Player, VideoEvent};

pub enum AppEvent {
    Core(Event),
    Video(VideoEvent),
    /// The command line of a later launch.
    Cli(Vec<String>),
    /// Hotkeys to register (global-hotkey backend).
    Hotkeys(Vec<Binding>),
    /// Files chosen in the file dialog.
    Picked(Vec<PathBuf>),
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
}

impl App {
    pub fn new(core: Arc<Core>, proxy: EventLoopProxy<AppEvent>, player: Player) -> App {
        let hotkeys = (!hotkeys::use_portal())
            .then(|| GlobalHotkeys::new(&core))
            .flatten();
        App {
            ui: SoundboardUi::new(core.clone()),
            core,
            proxy,
            player,
            hotkeys,
            gpu: None,
            main: None,
            picking: false,
        }
    }

    fn create_main_window(&mut self, el: &ActiveEventLoop) -> anyhow::Result<()> {
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title("Soundboard")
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

    fn pick_files(&mut self) {
        if self.picking {
            return;
        }
        self.picking = true;
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("file-dialog".into())
            .spawn(move || {
                let picked = pollster::block_on(
                    rfd::AsyncFileDialog::new()
                        .set_title("Add sounds")
                        .add_filter(
                            "Audio & video",
                            &[
                                crate::gui::model::AUDIO_EXT,
                                crate::gui::model::VIDEO_EXT,
                            ]
                            .concat(),
                        )
                        .add_filter("All files", &["*"])
                        .pick_files(),
                );
                let paths = picked
                    .unwrap_or_default()
                    .into_iter()
                    .map(|f| f.path().to_path_buf())
                    .collect();
                let _ = proxy.send_event(AppEvent::Picked(paths));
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
            AppEvent::Picked(paths) => {
                self.picking = false;
                if !paths.is_empty() {
                    self.ui.add_files(&paths);
                    self.request_redraw();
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
                        Request::PickFiles => self.pick_files(),
                    }
                }
                return;
            }
            WindowEvent::DroppedFile(path) => {
                self.ui.add_files(std::slice::from_ref(path));
                main.window.request_redraw();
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
