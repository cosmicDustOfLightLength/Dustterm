//! Adapters for the operating system.

pub mod appimage;
pub mod color_sampler;
pub mod configuration_directory;
pub mod default_shell;
pub mod file_clipboard;
pub mod local_shells;
pub(crate) mod locked_memory;
pub mod notification;
pub mod parent_exit;
pub mod screen_lock;
pub mod security_key;
pub mod tray;
pub mod window_state;
