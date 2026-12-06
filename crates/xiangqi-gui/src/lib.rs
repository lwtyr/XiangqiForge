//! Native Chinese chess application built on the core and engine crates.

mod analysis;
mod app;
mod audio;
mod editor;
pub mod engine_bridge;
mod fonts;
mod logs;
pub mod match_game;
mod settings;
pub mod state;
mod theme;
mod ui_preferences;
mod widgets;

pub use app::XiangqiApp;
pub use settings::StartupOptions;
