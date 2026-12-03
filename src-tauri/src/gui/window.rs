//! The main window: a winit window that egui draws into with wgpu.

#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::event::WindowEvent;
use winit::window::Window;

use crate::gpu::Gpu;

pub struct MainWindow {
    // Dropped before the window it draws to.
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pub window: Arc<Window>,
    pub ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    /// When egui wants the next frame (animations, tooltips, ...).
    pub repaint_at: Option<Instant>,
}

impl MainWindow {
    pub fn new(gpu: &Gpu, window: Arc<Window>, surface: wgpu::Surface<'static>) -> Self {
        let size = window.inner_size();
        let config = gpu.surface_config(&surface, size.width, size.height);
        if let Err(e) = gpu.configure(&surface, &config) {
            log::error!("main window surface: {e}");
        }
        let ctx = egui::Context::default();
        let state = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(gpu.device.limits().max_texture_dimension_2d as usize),
        );
        let renderer =
            egui_wgpu::Renderer::new(&gpu.device, gpu.format, egui_wgpu::RendererOptions::default());
        MainWindow {
            surface,
            config,
            window,
            ctx,
            state,
            renderer,
            repaint_at: Some(Instant::now()),
        }
    }

    /// Feeds a window event to egui; requests a redraw if egui wants one.
    pub fn on_event(&mut self, gpu: &Gpu, event: &WindowEvent) {
        if let WindowEvent::Resized(size) = event
            && size.width > 0
            && size.height > 0
        {
            (self.config.width, self.config.height) = (size.width, size.height);
            if let Err(e) = gpu.configure(&self.surface, &self.config) {
                log::error!("main window surface: {e}");
            }
        }
        if self.state.on_window_event(&self.window, event).repaint {
            self.window.request_redraw();
        }
    }

    #[cfg(target_os = "linux")]
    /// A drag from another app that winit doesn't report (Wayland): files
    /// hovering at `pos` (logical pixels), dropped if `dropped` is `Some`,
    /// or gone with `pos == None`.
    pub fn file_drag(&mut self, pos: Option<egui::Pos2>, dropped: Option<Vec<PathBuf>>) {
        let input = self.state.egui_input_mut();
        match pos {
            Some(p) => input.events.push(egui::Event::PointerMoved(p)),
            None => input.events.push(egui::Event::PointerGone),
        }
        input.hovered_files.clear();
        match dropped {
            Some(paths) => input.dropped_files.extend(
                paths
                    .into_iter()
                    .map(|path| Arc::new(PathFile(path)) as egui::DroppedFileHandle),
            ),
            None if pos.is_some() => input.hovered_files.push(egui::HoveredFile::default()),
            None => {}
        }
        self.window.request_redraw();
    }

    /// Runs the UI and draws the result.
    pub fn redraw(&mut self, gpu: &Gpu, run_ui: impl FnMut(&mut egui::Ui)) {
        let input = self.state.take_egui_input(&self.window);
        let mut output = self.ctx.run_ui(input, run_ui);
        self.state
            .handle_platform_output(&self.window, output.platform_output);

        let delay = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        self.repaint_at = (delay < Duration::from_secs(3600)).then(|| Instant::now() + delay);

        let jobs = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        // Drained: egui asserts that every delta was applied.
        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in &deltas {
                self.renderer
                    .update_texture(&gpu.device, &gpu.queue, id, delta);
            }
        }

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => Some(t),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if let Err(e) = gpu.configure(&self.surface, &self.config) {
                    log::error!("main window surface: {e}");
                }
                self.window.request_redraw();
                None
            }
            _ => None,
        };
        if let Some(frame) = frame {
            let screen = egui_wgpu::ScreenDescriptor {
                size_in_pixels: [self.config.width, self.config.height],
                pixels_per_point: output.pixels_per_point,
            };
            let view = frame.texture.create_view(&Default::default());
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            let mut cmds =
                self.renderer
                    .update_buffers(&gpu.device, &gpu.queue, &mut enc, &jobs, &screen);
            {
                let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                self.renderer
                    .render(&mut pass.forget_lifetime(), &jobs, &screen);
            }
            cmds.push(enc.finish());
            gpu.queue.submit(cmds);
            self.window.pre_present_notify();
            gpu.queue.present(frame);
        }

        for id in output.textures_delta.free.drain() {
            self.renderer.free_texture(&id);
        }
    }
}

/// A dropped file for egui.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct PathFile(PathBuf);

#[cfg(target_os = "linux")]
impl egui::DroppedFile for PathFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}
