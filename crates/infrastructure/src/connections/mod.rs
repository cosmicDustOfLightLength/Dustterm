//! Adapters for remote connections.

mod pool;
mod sftp_over_shell;
mod ssh;
mod terminal;

pub mod android;
pub mod android_terminal;
pub(crate) mod exec;
pub mod known_hosts;
pub mod management;
pub mod probe;
pub mod reachability;
pub mod serial;
pub mod ssh_config_import;
pub mod telnet;

pub use known_hosts::KnownHostsStore;
pub use pool::{PooledRemoteConnectionConfig, PooledRemoteConnectionService};
pub use ssh::{
    RusshConnectionCleanupStatus, RusshRemoteConnectionDependencies, RusshRemoteConnectionService,
};
pub use ssh_config_import::{
    FileSshConfigImportService, SshConfigImportCandidate, SshConfigImportPolicyConflict,
    SshConfigImportPolicyPreview, import_ssh_config_entries, import_ssh_config_entries_with_policy,
    preview_ssh_config_import, preview_ssh_config_import_in_root,
    preview_ssh_config_import_with_root,
};
pub use terminal::SshSessionTransportFactory;
pub(crate) use terminal::attach_owned_ssh_lease;
