//! The native UI: egui in a winit window, drawn with the shared wgpu device.

mod deck_view;
mod editor;
mod keys;
mod library;
pub mod model;
mod settings;
mod textures;
mod theme;
mod ui;
mod widgets;
mod window;

pub use ui::{Pick, Request, SoundboardUi};
pub use window::MainWindow;
