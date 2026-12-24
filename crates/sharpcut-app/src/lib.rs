slint::include_modules!();

pub mod app;
pub mod appearance;
pub mod bind;
pub mod cli;
pub mod events;
pub mod gpu;
pub mod language;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod message_text;
mod modal_paint;
pub mod open_prompt;
pub mod settings_export_model;
pub mod settings_model;
pub mod shortcuts;
#[cfg(target_os = "linux")]
pub mod signals;
pub mod sink;
pub mod timeline_model;
mod ui_bridge;

/// The name of the Linux menu entry in packaging/linux, by which a desktop finds the icon and
/// name of our windows. Wayland windows have no icon of their own.
pub const LINUX_APP_ID: &str = "co.conflagrate.sharpcut";
