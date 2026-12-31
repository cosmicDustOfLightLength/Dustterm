use crate::features::quick_open::QuickOpenOpenContext;
use dustterm_domain::{commands::SnippetRisk, connections::RemoteProtocol};
use tokio_util::sync::CancellationToken;

use super::{append_command_catalogs, remote_protocol_label, snippet_risk_label};

#[test]
fn quick_open_metadata_uses_readable_protocol_and_risk_labels() {
    assert_ne!(remote_protocol_label(RemoteProtocol::Ssh), "Host · Ssh");
    assert_ne!(snippet_risk_label(SnippetRisk::Inspect), "Inspect");
}

#[test]
fn missing_command_service_keeps_a_visible_status() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let context = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
    };
    let mut entries = Vec::new();
    let mut statuses = Vec::new();

    runtime.block_on(append_command_catalogs(
        None,
        &context,
        "",
        &CancellationToken::new(),
        &mut entries,
        &mut statuses,
    ));

    assert!(entries.is_empty());
    assert_eq!(statuses.len(), 1);
}
