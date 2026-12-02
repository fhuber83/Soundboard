//! The native UI: egui in a winit window, drawn with the shared wgpu device.

pub mod model;
mod ui;
mod window;

pub use ui::{Request, SoundboardUi};
pub use window::MainWindow;
