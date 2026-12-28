//! Application use cases and ports of the desktop application.

pub mod commands;
pub mod configuration_changes;
pub mod configuration_directory;
pub mod connections;
pub mod data_migration;
pub mod diagnostics;
pub mod error;
pub mod executor;
pub mod files;
pub mod local_shells;
pub mod operations;
pub mod platform;
pub mod preferences;
pub mod sessions;
pub mod transfers;
pub mod updates;
pub mod workspace;

pub use configuration_changes::ConfigurationChangeService;
pub use configuration_directory::{
    ConfigurationDirectoryKind, ConfigurationDirectoryService, OpenConfigurationDirectoryResult,
};
pub use error::{
    AppError, AppResult, AuthenticationFailureDetail, AuthenticationFailureReason, PublicErrorCode,
};
pub use executor::ApplicationTaskExecutor;
pub use preferences::{PreferencesService, ProfileService};
pub use sessions::SessionService;
