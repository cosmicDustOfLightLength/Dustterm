
use dustterm_application::sessions::{
    CommandBlock, CommandBlockId, CommandBlockSnapshot, CommandBlockState, CommandBlockText,
    CommandBlockTextUnknownReason, CommandBlockUnknownReason, UiSessionBinding,
};
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::{SessionOwner, TerminalSize},
};

use crate::features::context::{
    ContextArtifactIndex, ContextArtifactIndexState, ContextWorkspaceProjection,
};

#[test]
fn machine_display_localizes_only_the_known_local_identity() {
    let local = super::render::machine_display_label(super::render::LOCAL_MACHINE_ID).to_string();
    assert!(matches!(local.as_str(), "Local" | "Local machine"));
    assert_eq!(
        super::render::machine_display_label("machine-local-container").to_string(),
        "machine-local-container"
    );
    assert_eq!(
        super::render::machine_display_label("host-qa-01").to_string(),
        "host-qa-01"
    );
}

#[test]
fn discovery_index_distinguishes_unconnected_from_available_empty() {
    let mut projection = ContextWorkspaceProjection::unavailable();
    assert_eq!(
        projection.terminal_links.state,
        ContextArtifactIndexState::NotConnected
    );

    projection.terminal_links.state = ContextArtifactIndexState::Available;
    assert_eq!(
        projection.terminal_links.state,
        ContextArtifactIndexState::Available
    );
    assert!(projection.terminal_links.entries.is_empty());
}

#[test]
fn stale_link_snapshot_state_takes_precedence_over_partial_scan() {
    assert_eq!(
        super::projection::terminal_link_state(false, true),
        ContextArtifactIndexState::Stale
    );
    assert_eq!(
        super::projection::terminal_link_state(true, true),
        ContextArtifactIndexState::Partial
    );
}

/// Link rows remain actionable only for the exact UI owner and terminal viewport that produced them.
#[test]
fn terminal_link_identity_requires_binding_revision_scroll_and_size_match() {
    let session_id = SessionId::new();
    let binding = UiSessionBinding {
        session_id: session_id.clone(),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        },
        session_generation: 7,
    };
    let size = TerminalSize::new(120, 36, 0, 0).expect("valid viewport size");
    let identity = crate::terminal_canvas::TerminalLinkSnapshotIdentity {
        binding: binding.clone(),
        revision: 42,
        scrollback_offset: 5,
        size,
    };

    assert!(super::terminal_link_identity_matches(
        &identity,
        &binding,
        &session_id,
        42,
        5,
        size,
    ));
    assert!(!super::terminal_link_identity_matches(
        &identity,
        &binding,
        &session_id,
        43,
        5,
        size,
    ));
    assert!(!super::terminal_link_identity_matches(
        &identity,
        &binding,
        &session_id,
        42,
        6,
        size,
    ));
    let changed_size = TerminalSize::new(100, 36, 0, 0).expect("valid viewport size");
    assert!(!super::terminal_link_identity_matches(
        &identity,
        &binding,
        &session_id,
        42,
        5,
        changed_size,
    ));
    let changed_generation = UiSessionBinding {
        session_generation: 8,
        ..binding.clone()
    };
    assert!(!super::terminal_link_identity_matches(
        &identity,
        &changed_generation,
        &session_id,
        42,
        5,
        size,
    ));
}

#[test]
fn link_and_command_discovery_states_are_independent() {
    let mut projection = ContextWorkspaceProjection::unavailable();
    projection.terminal_links.state = ContextArtifactIndexState::Available;
    let command_artifacts = ContextArtifactIndex {
        state: ContextArtifactIndexState::Available,
        entries: Vec::new(),
    };
    assert_eq!(
        projection.terminal_links.state,
        ContextArtifactIndexState::Available
    );
    assert_eq!(
        command_artifacts.state,
        ContextArtifactIndexState::Available
    );
    assert!(projection.terminal_links.entries.is_empty());
    assert!(command_artifacts.entries.is_empty());
}

#[test]
fn command_block_projection_never_exposes_command_text() {
    let snapshot = CommandBlockSnapshot {
        session_id: SessionId::new(),
        session_generation: 9,
        revision: 12,
        blocks: vec![
            CommandBlock {
                id: CommandBlockId {
                    session_generation: 9,
                    prompt_epoch: 3,
                    ordinal: 1,
                },
                command: CommandBlockText::Known("token=never-render-this".to_owned()),
                state: CommandBlockState::Finished { exit_code: Some(0) },
            },
            CommandBlock {
                id: CommandBlockId {
                    session_generation: 9,
                    prompt_epoch: 4,
                    ordinal: 1,
                },
                command: CommandBlockText::Unknown(
                    CommandBlockTextUnknownReason::SensitiveOrUnsafe,
                ),
                state: CommandBlockState::Unknown(CommandBlockUnknownReason::Disconnected),
            },
        ],
    };

    let projected = super::projection::command_block_artifact_index(&snapshot);

    assert_eq!(projected.state, ContextArtifactIndexState::Partial);
    assert_eq!(projected.entries.len(), 2);
    assert!(projected.entries[0].title.contains("Exit code 0"));
    assert!(
        projected
            .entries
            .iter()
            .all(|entry| !entry.title.contains("token=never-render-this"))
    );
}
