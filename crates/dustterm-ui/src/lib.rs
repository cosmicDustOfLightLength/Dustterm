//! The interface of Dustterm, built on GPUI.

extern crate gpui_kit as gpui;

pub mod features;
mod dialog_focus;
mod keybindings;
pub mod locale;
pub mod panels;
pub mod recovery;
mod root;
mod shell_arguments;
mod terminal_background;
mod terminal_canvas;
mod terminal_input_handler;
mod terminal_interaction;
mod terminal_metrics;
mod theme;
mod ui_button;
mod ui_motion;
mod ui_popup;
mod ui_surface;
pub mod window_state;
mod window_surface;

#[cfg(test)]
#[path = "../tests/unit/focus_trap.rs"]
mod focus_trap_tests;

#[cfg(test)]
#[path = "../tests/support/root_commands_service.rs"]
pub(crate) mod root_commands_service;

pub use features::{editor::FileEditorWorkspace, preferences::PreferencesPanel};
pub use keybindings::KeybindingPlatform;
pub use recovery::{
    StartupRecoveryBusyState, StartupRecoveryDataState, StartupRecoveryEvent,
    StartupRecoveryFeedback, StartupRecoveryPresentation, StartupRecoveryView,
};
pub use root::{
    AppServices, DetachedPaneRuntime, DetachedTabTransfer, QuitIntent, RootHostLifecycle, RootView,
    RootViewEvent, WindowCoordinator, WindowRole,
};
pub use theme::window_background_for_settings;

pub fn init(cx: &mut gpui_kit::App) {
    gpui_kit::init(cx);
    window_surface::init(cx);
    features::input_composition::init(cx);
    terminal_input_handler::init(cx);
}
