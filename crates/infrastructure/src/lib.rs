//! Adapters for persistence, operating-system services, and remote transports.

pub mod command_history;
pub mod commands;
pub mod configuration;
pub mod configuration_changes;
pub mod connections;
pub mod data_migration;
mod diagnostics;
pub mod files;
pub mod kerminal_import;
pub mod local_pty;
pub mod operations;
pub mod platform;
pub(crate) mod process_tree;
pub mod session_logs;
pub mod sessions;
pub mod shell_integration;
pub mod storage;
pub mod updates;
pub mod vault;
pub mod workspace;

pub fn encode_lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}
