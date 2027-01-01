//! State of the connection navigation and host events.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui_kit::{
    AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable, Window,
    component::input::InputState,
};
use dustterm_application::{
    AppError, ApplicationTaskExecutor, ConfigurationChangeService, ProfileService, PublicErrorCode,
    configuration_changes::{ConfigurationChangeEvent, ConfigurationChangeMessage},
    connections::{
        KnownHostsRepository, SerialPortDescriptor,
        SerialPortService, SshConfigImportService,
        management::{
            CredentialCleanupStatus, HostAuthenticationMode, HostCredentialChange,
            HostCredentialSlot, HostDeletionReceipt, HostDraft, HostGroup,
            HostGroupCascadeDeletionReceipt, HostGroupDeletionReceipt, HostGroupDraft,
            HostGroupSnapshot, HostManagementService, HostSaveRecoveryToken, ManagedHost,
            RecoverableHostSaveOutcome,
        },
        probe::{
            ConnectionProbeOutcome, ConnectionProbeRequest, ConnectionProbeService, ProbeField,
        },
    },
};
use dustterm_domain::{
    connections::{CredentialRef, RemoteProtocol, SshAuthentication},
    files::FileEndpoint,
    identity::HostId,
    preferences::{ConfigRevision, ConfigurationMode, ConfigurationRecoveryState},
    sessions::{SessionTarget, SshSessionTarget, TelnetSessionTarget},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct HostSnapshotReadGeneration(u64);

impl HostSnapshotReadGeneration {
    fn capture(&self) -> u64 {
        self.0
    }

    fn invalidate_after_confirmed_save(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }

    fn invalidate_after_authoritative_readback(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }

    fn accepts(&self, read_generation: u64) -> bool {
        self.0 == read_generation
    }
}

fn upsert_saved_host_row(rows: &mut Vec<ManagedHost>, saved_host: ManagedHost) {
    rows.retain(|row| row.id != saved_host.id);
    rows.push(saved_host);
}

fn apply_host_snapshot_read_if_current(
    generation: &HostSnapshotReadGeneration,
    read_generation: u64,
    rows: &mut Vec<ManagedHost>,
    groups: &mut Vec<HostGroup>,
    group_revision: &mut Option<ConfigRevision>,
    loaded_rows: Vec<ManagedHost>,
    loaded_groups: HostGroupSnapshot,
) -> bool {
    if !generation.accepts(read_generation) {
        return false;
    }
    *rows = loaded_rows;
    *groups = loaded_groups.groups;
    *group_revision = loaded_groups.revision;
    true
}
use super::host_icon_select::{HostIconSelect, icon_select};
use super::{
    form::{
        HostEditor, HostEditorField, HostEditorSection, HostEditorValidationIssue, clear_textarea,
        set_input_placeholder,
    },
    host_key_dialog::{
        HostKeyDecision, HostKeyIssue, host_key_issue_from_error, open_host_key_dialog,
        record_and_verify_host_key,
    },
};

fn editor_validation_focus_handle(
    editor: &HostEditor,
    field: HostEditorField,
    cx: &gpui_kit::App,
) -> Option<FocusHandle> {
    let focus = match field {
        HostEditorField::Name => editor.inputs.name.read(cx).focus_handle(cx),
        HostEditorField::Group => editor.group_select.read(cx).focus_handle(cx),
        HostEditorField::Host => editor.inputs.host.read(cx).focus_handle(cx),
        HostEditorField::Port => editor.inputs.port.read(cx).focus_handle(cx),
        HostEditorField::Username => editor.inputs.username.read(cx).focus_handle(cx),
        HostEditorField::Authentication => match editor.authentication_mode {
            HostAuthenticationMode::Password => editor.inputs.secret.read(cx).focus_handle(cx),
            HostAuthenticationMode::PrivateKey => editor.private_key_focus_handle(cx),
            HostAuthenticationMode::Agent | HostAuthenticationMode::NoAuth => return None,
        },
        HostEditorField::PrivateKey => editor.private_key_focus_handle(cx),
        HostEditorField::Note => editor.inputs.note.read(cx).focus_handle(cx),
        HostEditorField::SerialBaud => editor.inputs.serial_baud.read(cx).focus_handle(cx),
        HostEditorField::Network => editor.inputs.connect_timeout.read(cx).focus_handle(cx),
        HostEditorField::Terminal => editor.inputs.term.read(cx).focus_handle(cx),
        HostEditorField::Transfer => editor.inputs.sftp_concurrency.read(cx).focus_handle(cx),
        HostEditorField::SftpRemoteDirectory => editor
            .inputs
            .sftp_remote_directory
            .read(cx)
            .focus_handle(cx),
        HostEditorField::Tags => editor.inputs.tags.read(cx).focus_handle(cx),
    };
    Some(focus)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionsEvent {
    OpenProfileSettings,
    PickHostFile {
        generation: u64,
        target: HostFilePickerTarget,
    },
    HostSelected {
        host_id: HostId,
    },
    HostSaved {
        host_id: HostId,
    },
    LocalProfileSaved {
        profile_id: String,
    },
    ConnectRequested {
        host_id: HostId,
        target: SessionTarget,
        intent_id: Option<String>,
    },
    ConnectLocalProfileRequested {
        profile_id: String,
    },
    SftpOpenStarted {
        request_id: String,
    },
    SftpHostCreationSaved {
        request_id: String,
        host_id: HostId,
        can_open_sftp: bool,
    },
    SftpHostCreationCancelled {
        request_id: String,
    },
    SftpTransferTabOpenStarted {
        request_id: String,
    },
    OpenSftpRequested {
        request_id: String,
        endpoint: FileEndpoint,
        initial_local_directory: Option<std::path::PathBuf>,
    },
    SftpSelectionReady {
        request_id: String,
        endpoint: FileEndpoint,
        initial_local_directory: Option<PathBuf>,
    },
    SftpSelectionFinished {
        request_id: String,
        message: Option<String>,
        interrupted: bool,
    },
    CreateSftpTransferTabRequested {
        request_id: String,
        endpoint: FileEndpoint,
        title: String,
        initial_local_directory: Option<PathBuf>,
    },
    GroupRenameCancelled,
    GroupRenameSaved,
    HostDeletionDismissed,
    HostDeletionFinished {
        message: String,
    },
    GroupDeletionFinished {
        message: String,
    },
    LocalHostDeletionFinished {
        message: String,
    },
    DeletionNotice {
        message: String,
    },
}

pub(super) fn saved_selection_event(target: SavedSelectionTarget) -> ConnectionsEvent {
    match target {
        SavedSelectionTarget::Host(host_id) => ConnectionsEvent::HostSaved { host_id },
        SavedSelectionTarget::LocalProfile(profile_id) => {
            ConnectionsEvent::LocalProfileSaved { profile_id }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SavedSelectionTarget {
    Host(HostId),
    LocalProfile(String),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HostFilePickerTarget {
    PrivateKey,
    LocalShell,
    LocalWorkingDirectory,
    SftpLocalDirectory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConnectionsEditorKind {
    Remote,
    Local,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ConflictReloadTarget {
    Remote(HostId),
    Local(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GroupEditorReturn {
    editor_kind: ConnectionsEditorKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PendingAction {
    Terminal {
        host_id: HostId,
        target: SessionTarget,
        intent_id: Option<String>,
    },
    Sftp {
        endpoint: FileEndpoint,
        request_id: String,
    },
    SftpSelection {
        endpoint: FileEndpoint,
        request_id: String,
    },
    SftpTransferTab {
        request_id: String,
        endpoint: FileEndpoint,
        title: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SerialPortScanIssue {
    ServiceUnavailable,
    Cancelled,
    EnumerationFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingHostDeletion {
    pub(super) host_id: HostId,
    pub(super) revision: dustterm_domain::preferences::ConfigRevision,
    pub(super) error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingGroupDeletion {
    pub(super) group_id: String,
    pub(super) revision: dustterm_domain::preferences::ConfigRevision,
    pub(super) delete_hosts: bool,
    pub(super) error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum PendingDeleteLookup {
    Host(HostId),
    Group(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GroupSaveReconciliation {
    NeedsReadback,
    AwaitingUserDecision,
}

fn group_save_reconciliation_after_readback(
    current: Option<GroupSaveReconciliation>,
    explicitly_requested_review: bool,
    readback_succeeded: bool,
) -> Option<GroupSaveReconciliation> {
    match (current, explicitly_requested_review, readback_succeeded) {
        (Some(GroupSaveReconciliation::NeedsReadback), true, true) => {
            Some(GroupSaveReconciliation::AwaitingUserDecision)
        }
        (state, _, _) => state,
    }
}

fn group_save_reconciliation_after_acknowledgement(
    current: Option<GroupSaveReconciliation>,
    group_editor_active: bool,
) -> Option<GroupSaveReconciliation> {
    if group_editor_active && current == Some(GroupSaveReconciliation::AwaitingUserDecision) {
        None
    } else {
        current
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingHostSaveRecovery {
    host_id: HostId,
    candidate: HostDraft,
    baseline_revision: Option<ConfigRevision>,
    credential_changes: Vec<(HostCredentialSlot, HostCredentialRecoveryAction)>,
    credential_cleanup: Option<HostSaveRecoveryToken>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostCredentialRecoveryAction {
    Replace,
    Clear,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostSaveReadbackDecision {
    ConfirmedUnsubmitted,
    ConfirmedCommitted,
    RequiresAdoption,
}

fn host_editor_replacement_blocked(
    saving: bool,
    outcome_unknown: bool,
    recovery_present: bool,
) -> bool {
    saving || outcome_unknown || recovery_present
}

fn conflict_editor_reload_enabled(has_conflict: bool, has_target: bool, busy: bool) -> bool {
    has_conflict && has_target && !busy
}

fn conflict_reload_blocks_editor_mutation(pending_confirmation: bool, in_progress: bool) -> bool {
    pending_confirmation || in_progress
}

fn conflict_reload_response_matches(
    request_generation: u64,
    current_generation: u64,
    active_target: Option<&ConflictReloadTarget>,
    expected_target: &ConflictReloadTarget,
) -> bool {
    request_generation == current_generation && active_target == Some(expected_target)
}

fn host_save_readback_matches_pending(
    generation: u64,
    current_generation: u64,
    outcome_unknown: bool,
    recovery: Option<&PendingHostSaveRecovery>,
    host_id: &HostId,
) -> bool {
    generation == current_generation
        && outcome_unknown
        && recovery.is_some_and(|recovery| &recovery.host_id == host_id)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostSaveReadback {
    generation: u64,
    host_id: HostId,
    host: Option<ManagedHost>,
    decision: HostSaveReadbackDecision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HostSaveReadbackSummary {
    pub(super) host_id: String,
    pub(super) exists: bool,
    pub(super) name: Option<String>,
    pub(super) protocol: Option<RemoteProtocol>,
    pub(super) host: Option<String>,
    pub(super) port: Option<u16>,
    pub(super) username: Option<String>,
    pub(super) note: Option<String>,
}

fn host_save_readback_summary(
    readback: &HostSaveReadback,
    current_generation: u64,
    expected_host_id: &HostId,
) -> Option<HostSaveReadbackSummary> {
    if readback.generation != current_generation || &readback.host_id != expected_host_id {
        return None;
    }
    let fields = readback.host.as_ref().map(|host| {
        (
            host.name.clone(),
            host.protocol,
            host.endpoint.host.clone(),
            host.endpoint.port,
            host.endpoint.username.clone(),
            host.note.clone(),
        )
    });
    Some(HostSaveReadbackSummary {
        host_id: readback.host_id.to_string(),
        exists: fields.is_some(),
        name: fields.as_ref().map(|fields| fields.0.clone()),
        protocol: fields.as_ref().map(|fields| fields.1),
        host: fields.as_ref().map(|fields| fields.2.clone()),
        port: fields.as_ref().map(|fields| fields.3),
        username: fields.as_ref().map(|fields| fields.4.clone()),
        note: fields.and_then(|fields| fields.5),
    })
}

fn host_credential_recovery_actions(
    changes: &[HostCredentialChange],
) -> Vec<(HostCredentialSlot, HostCredentialRecoveryAction)> {
    changes
        .iter()
        .map(|change| match change {
            HostCredentialChange::Replace { slot, .. } => {
                (*slot, HostCredentialRecoveryAction::Replace)
            }
            HostCredentialChange::Clear { slot } => (*slot, HostCredentialRecoveryAction::Clear),
        })
        .collect()
}

fn host_authentication_save_issue(
    draft: &HostDraft,
    changes: &[HostCredentialChange],
) -> Option<&'static str> {
    if !matches!(draft.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
        return None;
    }
    match draft.authentication_mode {
        HostAuthenticationMode::Password => {
            let has_saved_password = matches!(
                draft.authentication.as_ref(),
                Some(SshAuthentication::Password { .. })
            );
            let replaces_password = changes.iter().any(|change| {
                matches!(
                    change,
                    HostCredentialChange::Replace {
                        slot: HostCredentialSlot::TargetPassword,
                        ..
                    }
                )
            });
            let clears_password = changes.iter().any(|change| {
                matches!(
                    change,
                    HostCredentialChange::Clear {
                        slot: HostCredentialSlot::TargetPassword
                    }
                )
            });
            (!replaces_password && (!has_saved_password || clears_password))
                .then_some("Password authentication needs a new password or the saved vault credential.")
        }
        HostAuthenticationMode::PrivateKey => {
            (!private_key_save_has_material(draft.authentication.as_ref(), changes))
                .then_some("Private key authentication needs a key file, a pasted key or the saved private key.")
        }
        HostAuthenticationMode::Agent | HostAuthenticationMode::NoAuth => None,
    }
}

fn private_key_save_has_material(
    authentication: Option<&SshAuthentication>,
    changes: &[HostCredentialChange],
) -> bool {
    let Some(SshAuthentication::PrivateKey { path, secret, .. }) = authentication else {
        return false;
    };
    let replacement = changes.iter().any(|change| {
        matches!(
            change,
            HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPrivateKey,
                ..
            }
        )
    });
    let cleared = changes.iter().any(|change| {
        matches!(
            change,
            HostCredentialChange::Clear {
                slot: HostCredentialSlot::TargetPrivateKey
            }
        )
    });
    path.is_some() || replacement || (secret.is_some() && !cleared)
}

fn host_save_readback_decision(
    recovery: &PendingHostSaveRecovery,
    current: Option<&ManagedHost>,
) -> HostSaveReadbackDecision {
    if let Some(current) = current {
        if current.id != recovery.host_id {
            return HostSaveReadbackDecision::RequiresAdoption;
        }
        if recovery
            .baseline_revision
            .as_ref()
            .is_some_and(|revision| revision == &current.revision)
        {
            return HostSaveReadbackDecision::ConfirmedUnsubmitted;
        }
        let mut expected = recovery.candidate.clone();
        let actual = host_draft_from_managed_host(current);
        if recovery.credential_changes.iter().all(|(slot, action)| {
            reconcile_candidate_credential_reference(&mut expected, &actual, *slot, *action)
        }) && expected == actual
        {
            return if recovery
                .credential_changes
                .iter()
                .any(|(_, action)| *action == HostCredentialRecoveryAction::Replace)
            {
                HostSaveReadbackDecision::RequiresAdoption
            } else {
                HostSaveReadbackDecision::ConfirmedCommitted
            };
        }
        return HostSaveReadbackDecision::RequiresAdoption;
    }

    if recovery.baseline_revision.is_none() {
        HostSaveReadbackDecision::ConfirmedUnsubmitted
    } else {
        HostSaveReadbackDecision::RequiresAdoption
    }
}

fn reconcile_candidate_credential_reference(
    expected: &mut HostDraft,
    actual: &HostDraft,
    slot: HostCredentialSlot,
    action: HostCredentialRecoveryAction,
) -> bool {
    let previous = draft_credential_reference(expected, slot).cloned();
    let current = draft_credential_reference(actual, slot).cloned();
    match action {
        HostCredentialRecoveryAction::Replace if current.is_some() && current != previous => {
            set_draft_credential_reference(expected, slot, current)
        }
        HostCredentialRecoveryAction::Clear if current.is_none() => {
            previous.is_none() || set_draft_credential_reference(expected, slot, None)
        }
        _ => false,
    }
}

fn host_draft_from_managed_host(host: &ManagedHost) -> HostDraft {
    HostDraft {
        icon: host.icon.clone(),
        id: Some(host.id.clone()),
        group_id: host.group_id.clone(),
        name: host.name.clone(),
        note: host.note.clone(),
        protocol: host.protocol,
        endpoint: host.endpoint.clone(),
        authentication: host.authentication.clone(),
        authentication_mode: host.authentication_mode,
        serial: host.serial.clone(),
        tags: host.tags.clone(),
        sort_order: host.sort_order,
        alive_check: host.alive_check,
        connect_timeout_ms: host.connect_timeout_ms,
        keepalive_interval_ms: host.keepalive_interval_ms,
        terminal_options: host.terminal_options.clone(),
        sftp_options: host.sftp_options.clone(),
    }
}

fn draft_credential_reference(
    draft: &HostDraft,
    slot: HostCredentialSlot,
) -> Option<&CredentialRef> {
    match slot {
        HostCredentialSlot::TargetPassword => match draft.authentication.as_ref() {
            Some(SshAuthentication::Password { secret }) => Some(secret),
            _ => None,
        },
        HostCredentialSlot::TargetPrivateKey => match draft.authentication.as_ref() {
            Some(SshAuthentication::PrivateKey { secret, .. }) => secret.as_ref(),
            _ => None,
        },
        HostCredentialSlot::TargetKeyPassphrase => match draft.authentication.as_ref() {
            Some(SshAuthentication::PrivateKey { passphrase, .. }) => passphrase.as_ref(),
            _ => None,
        },
    }
}

fn set_draft_credential_reference(
    draft: &mut HostDraft,
    slot: HostCredentialSlot,
    reference: Option<CredentialRef>,
) -> bool {
    match slot {
        HostCredentialSlot::TargetPassword => match draft.authentication.as_mut() {
            Some(SshAuthentication::Password { secret }) => {
                if let Some(reference) = reference {
                    *secret = reference;
                } else {
                    return false;
                }
                true
            }
            _ => false,
        },
        HostCredentialSlot::TargetPrivateKey => match draft.authentication.as_mut() {
            Some(SshAuthentication::PrivateKey { secret, .. }) => {
                *secret = reference;
                true
            }
            _ => false,
        },
        HostCredentialSlot::TargetKeyPassphrase => match draft.authentication.as_mut() {
            Some(SshAuthentication::PrivateKey { passphrase, .. }) => {
                *passphrase = reference;
                true
            }
            _ => false,
        },
    }
}

pub(super) fn group_save_review_facts(
    groups: &[HostGroup],
    draft_group_id: Option<&str>,
    draft_name: &str,
) -> String {
    let matching_groups = groups
        .iter()
        .filter(|group| match draft_group_id {
            Some(group_id) => group.id == group_id,
            None => group.name.eq_ignore_ascii_case(draft_name.trim()),
        })
        .collect::<Vec<_>>();

    if matching_groups.is_empty() {
        return match draft_group_id {
            Some(group_id) => crate::locale::text(format!(
                "Original group ID {group_id} was not found; draft name: {draft_name}"
            ))
            .to_string(),
            None => {
                crate::locale::text(format!("No group named “{}” was found.", draft_name.trim()))
                    .to_string()
            }
        };
    }

    let mut facts = matching_groups
        .iter()
        .take(3)
        .map(|group| format!("{} · {}", group.id, group.name))
        .collect::<Vec<_>>();
    if matching_groups.len() > facts.len() {
        facts.push(crate::locale::text(format!("{} more", matching_groups.len() - 3)).to_string());
    }
    crate::locale::text(format!(
        "Current matching configuration (not proof of prior save success): {}",
        facts.join("; ")
    ))
    .to_string()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ConnectionsPresentation {
    #[default]
    HostSelection,
    GroupRename,
}

/// What `settle_group_editor` found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GroupEditorSettlement {
    NotOpen,
    Closed,
    /// It has changes or a save that is not settled; the user has to decide.
    Unsaved,
}

impl ConnectionsPresentation {
    fn show_host_selection(&mut self) {
        if *self != Self::GroupRename {
            *self = Self::HostSelection;
        }
    }

    fn show_group_editor(&mut self) {
        *self = Self::GroupRename;
    }

    fn finish_group_editor(&mut self) {
        if *self == Self::GroupRename {
            *self = Self::HostSelection;
        }
    }

    pub(super) fn shows_group_editor(self) -> bool {
        self == Self::GroupRename
    }
}

pub(super) struct ConnectionRequestCancellation {
    state: Arc<Mutex<ConnectionRequestCancellationState>>,
}

struct ConnectionRequestCancellationState {
    cancelled: bool,
    operation_token: Option<CancellationToken>,
}

impl Clone for ConnectionRequestCancellation {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
        }
    }
}

impl ConnectionRequestCancellation {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ConnectionRequestCancellationState {
                cancelled: false,
                operation_token: None,
            })),
        }
    }

    pub(super) fn bind_to(&self, executor_token: &CancellationToken) -> CancellationToken {
        let operation_token = executor_token.child_token();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.operation_token = Some(operation_token.clone());
        if state.cancelled {
            operation_token.cancel();
        }
        operation_token
    }

    fn cancel(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.cancelled = true;
        if let Some(operation_token) = &state.operation_token {
            operation_token.cancel();
        }
    }

    pub(super) fn is_cancelled(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.cancelled
            || state
                .operation_token
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
    }
}

pub(super) struct ConnectionRequestEpoch {
    generation: u64,
    cancellation: ConnectionRequestCancellation,
}

impl ConnectionRequestEpoch {
    fn new() -> Self {
        Self {
            generation: 0,
            cancellation: ConnectionRequestCancellation::new(),
        }
    }

    fn begin(&mut self) -> (u64, ConnectionRequestCancellation) {
        self.cancellation.cancel();
        self.generation = self.generation.wrapping_add(1);
        self.cancellation = ConnectionRequestCancellation::new();
        (self.generation, self.cancellation.clone())
    }

    pub(super) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.cancellation.cancel();
    }

    pub(super) fn is_current(
        &self,
        generation: u64,
        request: &ConnectionRequestCancellation,
    ) -> bool {
        self.generation == generation
            && Arc::ptr_eq(&self.cancellation.state, &request.state)
            && !request.is_cancelled()
    }
}

#[derive(Clone)]
struct ProbeAttempt {
    generation: u64,
    cancellation: ConnectionRequestCancellation,
    editor_host_input: EntityId,
}

impl ProbeAttempt {
    fn is_current(&self, panel: &ConnectionsPanel) -> bool {
        panel
            .probe_request
            .is_current(self.generation, &self.cancellation)
            && panel
                .editor
                .as_ref()
                .is_some_and(|editor| editor.inputs.host.entity_id() == self.editor_host_input)
    }
}

pub struct ConnectionsPanel {
    pub(super) hosts: HostManagementService,
    pub(super) ssh_config_import_service: Option<Arc<dyn SshConfigImportService>>,
    pub(super) ssh_config_import_dialog:
        Option<Entity<super::ssh_config_import_dialog::SshConfigImportDialog>>,
    pub(super) ssh_config_import_subscription: Option<gpui_kit::Subscription>,
    pub(super) ssh_config_import_unknown: bool,
    pub(super) executor: ApplicationTaskExecutor,
    pub(super) recovery: ConfigurationRecoveryState,
    pub(super) serial_port_service: Option<Arc<SerialPortService>>,
    pub(super) serial_ports: Vec<SerialPortDescriptor>,
    pub(super) serial_ports_loaded: bool,
    pub(super) serial_ports_loading: bool,
    pub(super) serial_ports_issue: Option<SerialPortScanIssue>,
    pub(super) rows: Vec<ManagedHost>,
    catalog_loaded: bool,
    pub(super) extra_group_memberships: Vec<String>,
    pub(super) groups: Vec<HostGroup>,
    pub(super) group_revision: Option<dustterm_domain::preferences::ConfigRevision>,
    pub(super) selected_host: Option<HostId>,
    pub(super) presentation: ConnectionsPresentation,
    pub(super) group_name_input: Entity<InputState>,
    pub(super) group_icon_select: Entity<HostIconSelect>,
    pub(super) editing_group_id: Option<String>,
    pub(super) group_save_reconciliation: Option<GroupSaveReconciliation>,
    pub(super) pending_host_deletion: Option<PendingHostDeletion>,
    pub(super) pending_group_deletion: Option<PendingGroupDeletion>,
    pending_delete_lookup: Option<PendingDeleteLookup>,
    pub(super) configuration_mutation_busy: bool,
    status_after_reload: Option<String>,
    pub(super) editor: Option<HostEditor>,
    pub(super) local_hosts: super::local_hosts::LocalHostState,
    pub(super) active_editor_kind: Option<ConnectionsEditorKind>,
    group_editor_return: Option<GroupEditorReturn>,
    pub(super) pending_editor_discard: bool,
    pub(super) discard_focus: FocusHandle,
    pub(super) editor_fields_focus: FocusHandle,
    editor_discard_return_focus: Option<FocusHandle>,
    sftp_host_creation_flow_id: Option<String>,
    pub(super) save_outcome_unknown: bool,
    pending_host_save_recovery: Option<PendingHostSaveRecovery>,
    host_save_readback: Option<HostSaveReadback>,
    host_save_readback_generation: u64,
    host_save_readback_in_progress: bool,
    pending_new_host_id: Option<HostId>,
    pub(super) probe_service: Option<Arc<ConnectionProbeService>>,
    known_hosts: Option<Arc<dyn KnownHostsRepository>>,
    pub(super) probe_running: bool,
    pub(super) probe_cancelled: bool,
    pub(super) probe_outcome: Option<ConnectionProbeOutcome>,
    pub(super) probe_error: Option<String>,
    probe_request: ConnectionRequestEpoch,
    pub(super) connection_request: ConnectionRequestEpoch,
    pub(super) sftp_selection_request_id: Option<String>,
    sidebar_container_intent: Option<String>,
    sidebar_container_failure: Option<(String, String)>,
    pub(super) loading: bool,
    pub(super) saving: bool,
    pub(super) status: Option<String>,
    pub(super) configuration_changes: Option<ConfigurationChangeService>,
    configuration_watch_cancellation: CancellationToken,
    configuration_watch_started: bool,
    serial_port_scan_cancellation: ConnectionRequestCancellation,
    serial_port_scan_generation: u64,
    editor_credentials_cancellation: ConnectionRequestCancellation,
    editor_credentials_generation: u64,
    reload_pending: bool,
    host_snapshot_generation: HostSnapshotReadGeneration,
    external_conflict: bool,
    pending_conflict_reload_after_discard: Option<ConflictReloadTarget>,
    pub(super) conflict_reload_in_progress: Option<ConflictReloadTarget>,
    conflict_reload_generation: u64,
    editor_group_revision: Option<dustterm_domain::preferences::ConfigRevision>,
    last_selected_group: Option<String>,
    host_file_picker_generation: u64,
    pending_host_file_picker: Option<(u64, HostFilePickerTarget)>,
}

impl EventEmitter<ConnectionsEvent> for ConnectionsPanel {}

impl ConnectionsPanel {
    pub fn new(
        hosts: HostManagementService,
        executor: ApplicationTaskExecutor,
        recovery: ConfigurationRecoveryState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        super::ssh_config_import_dialog::register_panel(window, cx);
        let group_name_placeholder = crate::locale::text("New group name");
        let group_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(group_name_placeholder));
        let group_icon_select =
            icon_select(None, crate::locale::text("No icon"), window, cx);
        cx.observe(&group_icon_select, |_, _, cx| cx.notify()).detach();
        let discard_focus = cx.focus_handle().tab_stop(false);
        let editor_fields_focus = cx.focus_handle().tab_stop(false);
        let mut panel = Self {
            hosts,
            ssh_config_import_service: None,
            ssh_config_import_dialog: None,
            ssh_config_import_subscription: None,
            ssh_config_import_unknown: false,
            executor,
            recovery,
            serial_port_service: None,
            serial_ports: Vec::new(),
            serial_ports_loaded: false,
            serial_ports_loading: false,
            serial_ports_issue: None,
            rows: Vec::new(),
            catalog_loaded: false,
            extra_group_memberships: Vec::new(),
            groups: Vec::new(),
            group_revision: None,
            selected_host: None,
            presentation: ConnectionsPresentation::default(),
            group_name_input,
            group_icon_select,
            editing_group_id: None,
            group_save_reconciliation: None,
            pending_host_deletion: None,
            pending_group_deletion: None,
            pending_delete_lookup: None,
            configuration_mutation_busy: false,
            status_after_reload: None,
            editor: None,
            local_hosts: super::local_hosts::LocalHostState::default(),
            active_editor_kind: None,
            group_editor_return: None,
            pending_editor_discard: false,
            discard_focus,
            editor_fields_focus,
            editor_discard_return_focus: None,
            sftp_host_creation_flow_id: None,
            save_outcome_unknown: false,
            pending_host_save_recovery: None,
            host_save_readback: None,
            host_save_readback_generation: 0,
            host_save_readback_in_progress: false,
            pending_new_host_id: None,
            probe_service: None,
            known_hosts: None,
            probe_running: false,
            probe_cancelled: false,
            probe_outcome: None,
            probe_error: None,
            probe_request: ConnectionRequestEpoch::new(),
            connection_request: ConnectionRequestEpoch::new(),
            sftp_selection_request_id: None,
            sidebar_container_intent: None,
            sidebar_container_failure: None,
            loading: false,
            saving: false,
            status: None,
            configuration_changes: None,
            configuration_watch_cancellation: CancellationToken::new(),
            configuration_watch_started: false,
            serial_port_scan_cancellation: ConnectionRequestCancellation::new(),
            serial_port_scan_generation: 0,
            editor_credentials_cancellation: ConnectionRequestCancellation::new(),
            editor_credentials_generation: 0,
            reload_pending: false,
            host_snapshot_generation: HostSnapshotReadGeneration::default(),
            external_conflict: false,
            pending_conflict_reload_after_discard: None,
            conflict_reload_in_progress: None,
            conflict_reload_generation: 0,
            editor_group_revision: None,
            last_selected_group: None,
            host_file_picker_generation: 0,
            pending_host_file_picker: None,
        };
        panel.reload(cx);
        panel
    }

    pub fn set_ssh_config_import_service(&mut self, service: Arc<dyn SshConfigImportService>) {
        self.ssh_config_import_service = Some(service);
    }

    pub(super) fn ssh_config_import_finished(
        &mut self,
        imported: Vec<ManagedHost>,
        unknown: bool,
        cx: &mut Context<Self>,
    ) {
        if !imported.is_empty() {
            self.host_snapshot_generation
                .invalidate_after_confirmed_save();
            for host in imported {
                upsert_saved_host_row(&mut self.rows, host);
            }
        }
        self.ssh_config_import_unknown |= unknown;
        self.reload(cx);
    }

    pub(super) fn ssh_config_import_reconciled(&mut self, cx: &mut Context<Self>) {
        self.ssh_config_import_unknown = false;
        self.reload(cx);
    }

    pub fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        set_input_placeholder(
            &self.group_name_input,
            crate::locale::text("New group name"),
            window,
            cx,
        );
        if let Some(editor) = &self.editor {
            editor.refresh_locale(window, cx);
        }
        cx.notify();
    }

    pub fn with_configuration_changes(mut self, service: ConfigurationChangeService) -> Self {
        self.configuration_changes = Some(service);
        self
    }

    pub fn with_profiles(mut self, profiles: ProfileService, cx: &mut Context<Self>) -> Self {
        self.local_hosts.set_service(profiles);
        self.reload_local_hosts(cx);
        self
    }

    pub fn with_serial_port_service(mut self, service: Arc<SerialPortService>) -> Self {
        self.serial_port_service = Some(service);
        self
    }

    pub fn with_connection_probe_service(mut self, service: Arc<ConnectionProbeService>) -> Self {
        self.probe_service = Some(service);
        self
    }

    pub fn with_known_hosts(mut self, repository: Arc<dyn KnownHostsRepository>) -> Self {
        self.known_hosts = Some(repository);
        self
    }

    pub fn editor_open(&self) -> bool {
        self.editor.is_some()
            || self.local_hosts.editor.is_some()
            || self.local_hosts.editor_load_intent.is_some()
    }

    pub(super) fn is_sftp_host_creation_flow(&self) -> bool {
        self.sftp_host_creation_flow_id.is_some()
    }

    pub fn nested_editor_open(&self) -> bool {
        self.pending_editor_discard || self.presentation.shows_group_editor()
    }

    pub(super) fn editor_protocol_locked(&self) -> bool {
        match self.active_editor_kind {
            Some(ConnectionsEditorKind::Remote) => self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.original.is_some()),
            Some(ConnectionsEditorKind::Local) => {
                self.local_hosts.editor.as_ref().is_some_and(|editor| {
                    editor.mode == super::local_hosts::LocalHostEditorMode::Edit
                })
            }
            None => self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.original.is_some()),
        }
    }

    pub(super) fn request_host_file_picker(
        &mut self,
        target: HostFilePickerTarget,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !self.host_file_target_is_available(target) {
            return None;
        }
        self.host_file_picker_generation = self.host_file_picker_generation.wrapping_add(1);
        let generation = self.host_file_picker_generation;
        self.pending_host_file_picker = Some((generation, target));
        cx.emit(ConnectionsEvent::PickHostFile { generation, target });
        Some(generation)
    }

    pub(crate) fn set_host_file_path(
        &mut self,
        generation: u64,
        target: HostFilePickerTarget,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_pending_host_file_picker(generation, target) {
            return false;
        }
        self.pending_host_file_picker = None;
        let Some(path) = path else {
            cx.notify();
            return true;
        };
        let Some(path) = path.to_str() else {
            self.status = Some(
                crate::locale::text("The selected path is not valid UTF-8. Choose another path.")
                    .to_string(),
            );
            cx.notify();
            return true;
        };
        match target {
            HostFilePickerTarget::PrivateKey => {
                let Some(editor) = self.editor.as_mut() else {
                    return false;
                };
                editor
                    .inputs
                    .key_path
                    .update(cx, |input, cx| input.set_value(path.to_owned(), window, cx));
                editor.private_key_file_source = super::form::private_key_file_source_selected(
                    path,
                    editor.has_target_private_key(),
                );
                editor.private_key_input_mode = super::form::PrivateKeyInputMode::File;
                clear_textarea(&editor.inputs.private_key, window, cx);
                self.reset_connection_probe();
            }
            HostFilePickerTarget::SftpLocalDirectory => {
                let Some(editor) = self.editor.as_mut() else {
                    return false;
                };
                editor
                    .inputs
                    .sftp_local_directory
                    .update(cx, |input, cx| input.set_value(path.to_owned(), window, cx));
                self.reset_connection_probe();
            }
            HostFilePickerTarget::LocalShell | HostFilePickerTarget::LocalWorkingDirectory => {
                if !self.set_local_host_picker_path(target, path, window, cx) {
                    return false;
                }
            }
        }
        self.status = None;
        cx.notify();
        true
    }

    pub(crate) fn set_host_file_picker_error(
        &mut self,
        generation: u64,
        target: HostFilePickerTarget,
        message: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_pending_host_file_picker(generation, target) {
            return false;
        }
        self.pending_host_file_picker = None;
        self.status = Some(message);
        cx.notify();
        true
    }

    pub(super) fn is_pending_host_file_picker(
        &self,
        generation: u64,
        target: HostFilePickerTarget,
    ) -> bool {
        self.pending_host_file_picker == Some((generation, target))
            && generation == self.host_file_picker_generation
            && self.host_file_target_is_available(target)
    }

    fn host_file_target_is_available(&self, target: HostFilePickerTarget) -> bool {
        match (self.active_editor_kind, target) {
            (Some(ConnectionsEditorKind::Remote), HostFilePickerTarget::PrivateKey) => {
                self.editor.as_ref().is_some_and(|editor| {
                    matches!(editor.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp)
                        && editor.authentication_mode == HostAuthenticationMode::PrivateKey
                })
            }
            (Some(ConnectionsEditorKind::Remote), HostFilePickerTarget::SftpLocalDirectory) => {
                self.editor.as_ref().is_some_and(|editor| {
                    matches!(editor.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp)
                        && editor.sftp_enabled
                })
            }
            (Some(ConnectionsEditorKind::Local), HostFilePickerTarget::LocalShell)
            | (Some(ConnectionsEditorKind::Local), HostFilePickerTarget::LocalWorkingDirectory) => {
                self.local_hosts.editor.is_some()
            }
            _ => false,
        }
    }

    pub(super) fn invalidate_host_file_picker(&mut self) {
        self.host_file_picker_generation = self.host_file_picker_generation.wrapping_add(1);
        self.pending_host_file_picker = None;
    }

    pub fn focus_editor_primary_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let local =
            self.active_editor_kind == Some(ConnectionsEditorKind::Local) || self.editor.is_none();
        let disabled = if local {
            self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
                || self.local_hosts.saving
                || self.local_hosts.save_outcome_unknown
                || self.conflicted_host_editor_reload_in_progress()
        } else {
            self.host_editor_fields_disabled()
        };
        if disabled {
            window.focus(&self.editor_fields_focus, cx);
            return;
        }
        let focus = if local {
            self.local_hosts
                .editor
                .as_ref()
                .map(|editor| match editor.section {
                    super::local_hosts::LocalHostEditorSection::Properties => {
                        editor.name.read(cx).focus_handle(cx)
                    }
                    super::local_hosts::LocalHostEditorSection::Terminal => {
                        editor.args.read(cx).focus_handle(cx)
                    }
                })
        } else if let Some(editor) = self.editor.as_ref() {
            let input = match editor.section {
                HostEditorSection::Properties | HostEditorSection::Authentication => {
                    Some(&editor.inputs.host)
                }
                HostEditorSection::Terminal if editor.protocol == RemoteProtocol::Serial => None,
                HostEditorSection::Terminal => Some(&editor.inputs.term),
                HostEditorSection::Network => Some(&editor.inputs.connect_timeout),
                HostEditorSection::Transfer
                    if editor.protocol == RemoteProtocol::Sftp || editor.sftp_enabled =>
                {
                    Some(&editor.inputs.sftp_local_directory)
                }
                _ => None,
            };
            input
                .map(|input| input.read(cx).focus_handle(cx))
                .or_else(|| {
                    (editor.protocol == RemoteProtocol::Serial
                        && editor.section == HostEditorSection::Terminal)
                        .then(|| editor.serial_data_bits_select.read(cx).focus_handle(cx))
                })
        } else {
            None
        };
        window.focus(focus.as_ref().unwrap_or(&self.editor_fields_focus), cx);
    }

    pub(super) fn begin_editor_discard_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pending_editor_discard {
            self.editor_discard_return_focus = window
                .focused(cx)
                .filter(|focus| self.editor_fields_focus.contains(focus, window));
        }
        self.pending_editor_discard = true;
        window.focus(&self.discard_focus, cx);
    }

    pub fn request_editor_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presentation.shows_group_editor() {
            self.cancel_group_rename(window, cx);
            return;
        }
        if self.pending_editor_discard {
            self.keep_editor_open(window, cx);
            return;
        }
        self.cancel_editor(window, cx);
    }

    pub fn quit_block_reason(&self, cx: &gpui_kit::App) -> Option<String> {
        let unresolved_write = self.saving
            || self.save_outcome_unknown
            || self.local_hosts.saving
            || self.local_hosts.save_outcome_unknown
            || self.local_hosts.delete_checking
            || self.local_hosts.readback_in_progress
            || self.configuration_mutation_busy
            || self.has_active_or_pending_deletion()
            || self.group_save_reconciliation.is_some()
            || self.ssh_config_import_unknown
            || self
                .ssh_config_import_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.read(cx).close_blocked());
        if unresolved_write {
            return Some(crate::locale::text(
                "A connection configuration write, deletion, or outcome review is still pending. Finish or cancel it before quitting.",
            ).to_string());
        }
        let remote_dirty = self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx));
        let local_dirty = self.local_host_is_dirty(cx);
        let group_dirty = self.group_editor_is_dirty(cx);
        (remote_dirty || local_dirty || group_dirty || self.pending_editor_discard).then(|| {
            crate::locale::text(
                "Connection edits contain unsaved changes. Save or explicitly discard them before quitting.",
            ).to_string()
        })
    }

    pub(crate) fn start_configuration_watch(&mut self, cx: &mut Context<Self>) {
        if self.configuration_watch_started {
            return;
        }
        let Some(service) = self.configuration_changes.clone() else {
            return;
        };
        self.configuration_watch_started = true;
        let mut subscription = service.subscribe();
        let cancellation = self.configuration_watch_cancellation.child_token();
        cx.spawn(async move |this, cx| {
            loop {
                match subscription.recv(cancellation.clone()).await {
                    ConfigurationChangeMessage::Changed(event) => {
                        let _ = this
                            .update(cx, |panel, cx| panel.apply_configuration_change(event, cx));
                    }
                    ConfigurationChangeMessage::RescanRequired => {
                        let recovery = service.recovery_state();
                        let _ = this.update(cx, |panel, cx| {
                            panel.apply_configuration_rescan(recovery, cx)
                        });
                    }
                    ConfigurationChangeMessage::Cancelled | ConfigurationChangeMessage::Closed => {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn apply_configuration_change(
        &mut self,
        event: ConfigurationChangeEvent,
        cx: &mut Context<Self>,
    ) {
        self.recovery = event.recovery_state;
        let hosts_changed =
            host_configuration_changed(&event.relative_paths, event.full_rescan_required);
        let profiles_changed =
            profile_configuration_changed(&event.relative_paths, event.full_rescan_required);
        if hosts_changed {
            self.refresh_for_external_change(cx);
        }
        if hosts_changed || profiles_changed {
            self.reload_local_hosts(cx);
        }
        if !hosts_changed && !profiles_changed {
            cx.notify();
        }
    }

    fn apply_configuration_rescan(
        &mut self,
        recovery: ConfigurationRecoveryState,
        cx: &mut Context<Self>,
    ) {
        self.recovery = recovery;
        self.refresh_for_external_change(cx);
        self.reload_local_hosts(cx);
    }

    fn refresh_for_external_change(&mut self, cx: &mut Context<Self>) {
        if self.saving
            || self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty(cx))
        {
            self.external_conflict = true;
            self.status = Some(crate::locale::text(
                "Configuration changed externally. Your draft is preserved; saving will check for a revision conflict.",
            ).to_string());
        } else {
            self.external_conflict = false;
        }
        self.reload(cx);
    }

    pub fn selected_host_id(&self) -> Option<HostId> {
        self.selected_host.clone()
    }

    pub(super) fn refresh_clean_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.save_outcome_unknown {
            return;
        }
        let Some((host_id, revision)) = self
            .editor
            .as_ref()
            .and_then(|editor| editor.original.as_ref())
            .map(|host| (host.id.clone(), host.revision.clone()))
        else {
            return;
        };
        let latest = self.rows.iter().find(|host| host.id == host_id).cloned();
        let snapshot_changed = self.editor_group_revision != self.group_revision
            || latest.as_ref().is_none_or(|host| host.revision != revision);
        if !snapshot_changed
            || self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty(cx))
        {
            return;
        }
        if let Some(host) = latest {
            let needs_serial_scan = host.protocol == RemoteProtocol::Serial;
            self.cancel_serial_port_scan();
            self.cancel_editor_credentials_load();
            if let Some(mut editor) = self.editor.take() {
                editor.clear_secrets(window, cx);
            }
            self.editor = Some(HostEditor::new(
                Some(host.clone()),
                &self.groups,
                window,
                cx,
            ));
            self.editor_group_revision = self.group_revision.clone();
            self.external_conflict = false;
            self.status = None;
            self.load_editor_credentials(host, window, cx);
            if needs_serial_scan {
                self.refresh_serial_ports(cx);
            }
        } else {
            self.cancel_serial_port_scan();
            self.cancel_editor_credentials_load();
            if let Some(mut editor) = self.editor.take() {
                editor.clear_secrets(window, cx);
            }
            self.editor_group_revision = None;
            self.external_conflict = false;
            self.status = Some(
                crate::locale::text(
                    "This host was removed from configuration; the clean editor has been closed.",
                )
                .to_string(),
            );
        }
        cx.notify();
    }

    fn conflicted_editor_reload_target(&self) -> Option<ConflictReloadTarget> {
        match self.active_editor_kind {
            Some(ConnectionsEditorKind::Remote) if self.external_conflict => self
                .editor
                .as_ref()?
                .original
                .as_ref()
                .map(|host| ConflictReloadTarget::Remote(host.id.clone())),
            Some(ConnectionsEditorKind::Local) => {
                let editor = self.local_hosts.editor.as_ref()?;
                (editor.external_conflict
                    && !editor.profile_id.is_empty()
                    && self.local_hosts.service.is_some())
                .then(|| ConflictReloadTarget::Local(editor.profile_id.clone()))
            }
            _ => None,
        }
    }

    pub(super) fn can_reload_conflicted_host_editor(&self) -> bool {
        let target = self.conflicted_editor_reload_target();
        let busy = self.saving
            || self.probe_running
            || self.save_outcome_unknown
            || self.pending_host_save_recovery.is_some()
            || self.local_hosts.saving
            || self.local_hosts.save_outcome_unknown
            || self.local_hosts.delete_checking
            || self.local_hosts.readback_in_progress
            || self.local_hosts.editor_load_pending
            || self.configuration_mutation_busy
            || self.has_active_or_pending_deletion()
            || self.group_save_reconciliation.is_some()
            || self.presentation.shows_group_editor()
            || self.pending_host_file_picker.is_some()
            || self.pending_editor_discard
            || self.pending_conflict_reload_after_discard.is_some()
            || self.conflict_reload_in_progress.is_some();
        conflict_editor_reload_enabled(target.is_some(), target.is_some(), busy)
    }

    pub(super) fn reload_conflicted_host_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_reload_conflicted_host_editor() {
            return;
        }
        let Some(target) = self.conflicted_editor_reload_target() else {
            return;
        };
        let dirty = match target {
            ConflictReloadTarget::Remote(_) => self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty(cx)),
            ConflictReloadTarget::Local(_) => self.local_host_is_dirty(cx),
        };
        if dirty {
            if let ConflictReloadTarget::Local(profile_id) = &target {
                self.local_hosts.pending_action = Some(
                    super::local_hosts::LocalHostPendingAction::Edit(profile_id.clone()),
                );
            }
            self.pending_conflict_reload_after_discard = Some(target);
            self.begin_editor_discard_confirmation(window, cx);
            self.status = Some(crate::locale::text(
                "Confirming reloads the current configuration by its original ID and discards these edits. Cancel keeps the draft.",
            ).to_string());
            cx.notify();
            return;
        }
        match target {
            ConflictReloadTarget::Remote(host_id) => self.start_remote_conflict_reload(host_id, cx),
            ConflictReloadTarget::Local(profile_id) => {
                self.start_local_conflict_reload(profile_id, window, cx)
            }
        }
    }

    pub(super) fn conflicted_host_editor_reload_in_progress(&self) -> bool {
        self.conflict_reload_in_progress.is_some()
    }

    fn invalidate_conflicted_host_reload(&mut self) {
        self.conflict_reload_generation = self.conflict_reload_generation.wrapping_add(1);
        self.pending_conflict_reload_after_discard = None;
        self.conflict_reload_in_progress = None;
    }

    fn start_remote_conflict_reload(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if !self.can_reload_conflicted_host_editor() {
            return;
        }
        let current_id = self
            .editor
            .as_ref()
            .and_then(|editor| editor.original.as_ref())
            .map(|host| host.id.clone());
        if self.active_editor_kind != Some(ConnectionsEditorKind::Remote)
            || current_id.as_ref() != Some(&host_id)
            || !self.external_conflict
        {
            self.status = Some(crate::locale::text(
                "The conflicted host changed. The current form was preserved; select the intended target again.",
            ).to_string());
            cx.notify();
            return;
        }
        self.conflict_reload_generation = self.conflict_reload_generation.wrapping_add(1);
        let generation = self.conflict_reload_generation;
        let target = ConflictReloadTarget::Remote(host_id.clone());
        self.conflict_reload_in_progress = Some(target.clone());
        self.reset_connection_probe();
        self.status = Some(crate::locale::text(
            "Reloading configuration by the original host ID. The current draft will remain if the read fails.",
        ).to_string());
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        let request_host_id = host_id.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { hosts.load_host(&request_host_id).await })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_remote_conflict_reload(generation, target, host_id, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_remote_conflict_reload(
        &mut self,
        generation: u64,
        target: ConflictReloadTarget,
        host_id: HostId,
        result: Result<Option<ManagedHost>, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_editor_id = self
            .editor
            .as_ref()
            .and_then(|editor| editor.original.as_ref())
            .map(|host| &host.id);
        if !conflict_reload_response_matches(
            generation,
            self.conflict_reload_generation,
            self.conflict_reload_in_progress.as_ref(),
            &target,
        ) || self.active_editor_kind != Some(ConnectionsEditorKind::Remote)
            || current_editor_id != Some(&host_id)
        {
            return;
        }
        self.conflict_reload_in_progress = None;
        match result {
            Ok(Some(host)) if host.id == host_id => {
                let needs_serial_scan = host.protocol == RemoteProtocol::Serial;
                self.host_snapshot_generation
                    .invalidate_after_authoritative_readback();
                self.cancel_serial_port_scan();
                self.cancel_editor_credentials_load();
                self.invalidate_host_file_picker();
                self.reset_connection_probe();
                if let Some(mut editor) = self.editor.take() {
                    editor.clear_secrets(window, cx);
                }
                upsert_saved_host_row(&mut self.rows, host.clone());
                self.selected_host = Some(host_id);
                self.editor = Some(HostEditor::new(
                    Some(host.clone()),
                    &self.groups,
                    window,
                    cx,
                ));
                self.editor_group_revision = self.group_revision.clone();
                self.pending_new_host_id = None;
                self.external_conflict = false;
                self.status = Some(crate::locale::text(
                    "The current host configuration was reloaded. The form now uses its latest revision.",
                ).to_string());
                self.load_editor_credentials(host, window, cx);
                if needs_serial_scan {
                    self.refresh_serial_ports(cx);
                }
            }
            Ok(Some(_)) => {
                self.status = Some(crate::locale::text(
                    "The read returned a different host ID. The original form was preserved; retry the reload.",
                ).to_string());
            }
            Ok(None) => {
                self.status = Some(crate::locale::text(
                    "This host no longer exists. The original form remains available; retry the read or cancel editing.",
                ).to_string());
            }
            Err(error) => {
                self.status = Some(
                    crate::locale::text(format!(
                        "Reload failed and the original form was preserved. You can retry: {}",
                        localized_error(&error)
                    ))
                    .to_string(),
                );
            }
        }
        cx.notify();
    }

    fn start_local_conflict_reload(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_reload_conflicted_host_editor() {
            return;
        }
        let still_target =
            self.active_editor_kind == Some(ConnectionsEditorKind::Local)
                && self.local_hosts.editor.as_ref().is_some_and(|editor| {
                    editor.profile_id == profile_id && editor.external_conflict
                });
        if !still_target {
            self.local_hosts.pending_action = None;
            self.status = Some(crate::locale::text(
                "The conflicted local host changed. The current form was preserved; select the intended target again.",
            ).to_string());
            cx.notify();
            return;
        }
        self.local_hosts.pending_action = None;
        self.cancel_local_host_background_requests();
        self.conflict_reload_in_progress = Some(ConflictReloadTarget::Local(profile_id.clone()));
        self.load_local_profile_editor(
            profile_id,
            super::local_hosts::LocalHostEditorMode::Edit,
            window,
            cx,
        );
    }

    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_with_group_save_review(false, cx);
    }

    pub(crate) fn sync_from_peer_window(&mut self, cx: &mut Context<Self>) {
        if !self.saving && !self.editor_open() && !self.presentation.shows_group_editor() {
            self.reload(cx);
        }
    }

    fn reload_with_group_save_review(
        &mut self,
        explicitly_requested_review: bool,
        cx: &mut Context<Self>,
    ) {
        if self.loading {
            if !explicitly_requested_review {
                self.reload_pending = true;
            }
            return;
        }
        self.loading = true;
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        let read_generation = self.host_snapshot_generation.capture();
        let review_group_save_on_success = explicitly_requested_review;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let catalog = hosts.list_catalog().await?;
                    let groups = hosts.load_groups().await?;
                    let extra_group_memberships = catalog
                        .local_hosts
                        .into_iter()
                        .filter_map(|host| host.group_id)
                        .collect::<Vec<_>>();
                    Ok((
                        catalog.hosts,
                        extra_group_memberships,
                        groups,
                    ))
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |panel, cx| {
                    panel.loading = false;
                    match result {
                        Ok((rows, extra_group_memberships, groups)) => {
                            if !apply_host_snapshot_read_if_current(
                                &panel.host_snapshot_generation,
                                read_generation,
                                &mut panel.rows,
                                &mut panel.groups,
                                &mut panel.group_revision,
                                rows,
                                groups,
                            ) {
                                panel.restart_stale_host_snapshot_read(
                                    review_group_save_on_success,
                                    cx,
                                );
                                return;
                            }
                            panel.catalog_loaded = true;
                            panel.extra_group_memberships = extra_group_memberships;
                            panel.group_save_reconciliation =
                                group_save_reconciliation_after_readback(
                                    panel.group_save_reconciliation,
                                    review_group_save_on_success,
                                    true,
                                );
                            if panel
                                .selected_host
                                .as_ref()
                                .is_some_and(|id| !panel.rows.iter().any(|row| &row.id == id))
                            {
                                panel.selected_host = None;
                            }
                            if let Some(status) = panel.reconcile_pending_deletions_after_reload(cx)
                                && panel.status_after_reload.is_none()
                            {
                                panel.status_after_reload = Some(status);
                            }
                            if !panel.reload_pending
                                && let Some(lookup) = panel.pending_delete_lookup.take()
                            {
                                panel.resolve_pending_delete_lookup(lookup, cx);
                            }
                            if let Some(status) = panel.status_after_reload.take() {
                                panel.status = Some(status);
                            } else if !panel.external_conflict && !panel.save_outcome_unknown {
                                panel.status = None;
                            }
                        }
                        Err(error) => {
                            if !panel.host_snapshot_generation.accepts(read_generation) {
                                panel.restart_stale_host_snapshot_read(
                                    review_group_save_on_success,
                                    cx,
                                );
                                return;
                            }
                            if review_group_save_on_success {
                                panel.status_after_reload = None;
                            }
                            let message = localized_error(&error);
                            if !panel.reload_pending && panel.pending_delete_lookup.take().is_some()
                            {
                                cx.emit(ConnectionsEvent::DeletionNotice {
                                    message: message.clone(),
                                });
                            }
                            panel.status = Some(message);
                        }
                    }
                    cx.notify();
                    if panel.reload_pending {
                        panel.reload_pending = false;
                        panel.reload(cx);
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn restart_stale_host_snapshot_read(
        &mut self,
        explicitly_requested_review: bool,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        self.reload_pending = false;
        self.reload_with_group_save_review(explicitly_requested_review, cx);
    }

    pub(super) fn select_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        self.cancel_connection_request(cx);
        self.status = None;
        self.selected_host = Some(host_id.clone());
        cx.emit(ConnectionsEvent::HostSelected { host_id });
        cx.notify();
    }

    pub(super) fn cancel_connection_request(&mut self, cx: &mut Context<Self>) {
        self.cancel_connection_request_with_reason(true, cx);
    }

    fn cancel_connection_request_with_reason(&mut self, interrupted: bool, cx: &mut Context<Self>) {
        self.connection_request.cancel();
        self.sidebar_container_intent = None;
        self.sidebar_container_failure = None;
        if let Some(request_id) = self.sftp_selection_request_id.take() {
            cx.emit(ConnectionsEvent::SftpSelectionFinished {
                request_id,
                message: None,
                interrupted,
            });
        }
    }

    pub(crate) fn request_sftp_selection(
        &mut self,
        host_id: &HostId,
        request_id: String,
        cx: &mut Context<Self>,
    ) {
        self.cancel_connection_request(cx);
        let host = self.rows.iter().find(|host| &host.id == host_id).cloned();
        let Some(host) = host else {
            self.reject_sftp_selection(
                request_id,
                crate::locale::text(
                    "The host is unavailable, SFTP is disabled, or its start directory is invalid. Refresh and try again.",
                )
                .to_string(),
                cx,
            );
            return;
        };
        let endpoint = host_sftp_capable(host.protocol, host.sftp_options.enabled)
            .then(|| {
                FileEndpoint::remote(
                    host.id.clone(),
                    host.sftp_options
                        .remote_start_directory
                        .as_deref()
                        .unwrap_or("/"),
                )
                .ok()
            })
            .flatten();
        let Some(endpoint) = endpoint else {
            self.reject_sftp_selection(
                request_id,
                crate::locale::text(
                    "The host is unavailable, SFTP is disabled, or its start directory is invalid. Refresh and try again.",
                )
                .to_string(),
                cx,
            );
            return;
        };
        self.sftp_selection_request_id = Some(request_id.clone());
        self.emit_action(
            PendingAction::SftpSelection {
                endpoint,
                request_id,
            },
            cx,
        );
    }

    fn reject_sftp_selection(
        &mut self,
        request_id: String,
        message: String,
        cx: &mut Context<Self>,
    ) {
        cx.emit(ConnectionsEvent::SftpSelectionFinished {
            request_id,
            message: Some(message),
            interrupted: false,
        });
        self.reload(cx);
    }

    pub(crate) fn cancel_sftp_selection(&mut self, request_id: &str, cx: &mut Context<Self>) {
        if self.sftp_selection_request_id.as_deref() != Some(request_id) {
            return;
        }
        self.cancel_connection_request_with_reason(false, cx);
        cx.notify();
    }

    pub fn request_connect_host(&mut self, host_id: &HostId, cx: &mut Context<Self>) {
        self.select_host(host_id.clone(), cx);
        self.connect_selected(false, cx);
    }

    pub(crate) fn request_connect_host_for_container(
        &mut self,
        host_id: &HostId,
        intent_id: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if !host_rows_contain_protocol(
            self.rows.iter().map(|host| (&host.id, host.protocol)),
            host_id,
            RemoteProtocol::Ssh,
        ) {
            return false;
        }
        self.select_host(host_id.clone(), cx);
        self.sidebar_container_failure = None;
        self.sidebar_container_intent = Some(intent_id.clone());
        self.emit_action(
            PendingAction::Terminal {
                host_id: host_id.clone(),
                target: SessionTarget::Ssh(SshSessionTarget {
                    host_id: host_id.clone(),
                    working_directory: None,
                    command: None,
                }),
                intent_id: Some(intent_id),
            },
            cx,
        );
        true
    }

    pub(crate) fn sidebar_container_intent_is_current(&self, intent_id: &str) -> bool {
        self.sidebar_container_intent.as_deref() == Some(intent_id)
    }

    pub(crate) fn sidebar_container_failure(&self, intent_id: &str) -> Option<&str> {
        self.sidebar_container_failure
            .as_ref()
            .filter(|(id, _)| id == intent_id)
            .map(|(_, message)| message.as_str())
    }

    pub fn request_connect_host_for_protocol(
        &mut self,
        host_id: &HostId,
        expected_protocol: RemoteProtocol,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .host(host_id)
            .is_none_or(|host| host.protocol != expected_protocol)
        {
            return false;
        }
        self.request_connect_host(host_id, cx);
        true
    }

    pub fn request_open_sftp_host(&mut self, host_id: &HostId, cx: &mut Context<Self>) {
        self.select_host(host_id.clone(), cx);
        self.connect_selected(true, cx);
    }

    pub fn request_create_sftp_transfer_tab_host(
        &mut self,
        host_id: &HostId,
        cx: &mut Context<Self>,
    ) {
        self.select_host(host_id.clone(), cx);
        self.connect_selected_for_transfer_tab(cx);
    }

    fn select_saved_host(&mut self, host_id: &HostId, cx: &mut Context<Self>) {
        if !self.configuration_mutation_busy {
            self.pending_host_deletion = None;
            self.pending_group_deletion = None;
        }
        self.presentation.show_host_selection();
        self.select_host(host_id.clone(), cx);
    }

    pub fn edit_saved_host(
        &mut self,
        host_id: &HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_host_editor_replacement(cx) {
            return;
        }
        self.select_saved_host(host_id, cx);
        self.edit_host(host_id, window, cx);
    }

    pub fn duplicate_saved_host(
        &mut self,
        host_id: &HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.duplicate_saved_host_with_protocol(host_id, None, window, cx);
    }

    pub fn duplicate_saved_host_as_ssh(
        &mut self,
        host_id: &HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.duplicate_saved_host_with_protocol(host_id, Some(RemoteProtocol::Ssh), window, cx);
    }

    fn duplicate_saved_host_with_protocol(
        &mut self,
        host_id: &HostId,
        protocol: Option<RemoteProtocol>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_host_editor_replacement(cx) {
            return;
        }
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is read-only during recovery; hosts cannot be duplicated.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(mut host) = self.host(host_id) else {
            self.status = Some(
                crate::locale::text("The host no longer exists. Refresh the list.").to_string(),
            );
            self.reload(cx);
            return;
        };
        if let Some(protocol) = protocol {
            if host.protocol != RemoteProtocol::Sftp {
                self.status = Some(
                    crate::locale::text(
                        "The source protocol changed. Refresh the list and try again.",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            }
            host.protocol = protocol;
        }
        self.select_saved_host(host_id, cx);
        self.cancel_serial_port_scan();
        self.cancel_editor_credentials_load();
        if let Some(mut editor) = self.editor.take() {
            editor.clear_secrets(window, cx);
        }
        self.editor = Some(HostEditor::duplicate(&host, &self.groups, window, cx));
        self.pending_new_host_id = None;
        self.editor_group_revision = self.group_revision.clone();
        self.external_conflict = false;
        self.status = Some(crate::locale::text(
            "A new unsaved copy is ready. Credentials were not copied; enter them for this host.",
        ).to_string());
        cx.notify();
    }

    pub fn begin_create_host_in_group(
        &mut self,
        group_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(group_id) = group_id
            && !self.groups.iter().any(|group| group.id == group_id)
        {
            self.status = Some(
                crate::locale::text("The group no longer exists. Refresh and try again.")
                    .to_string(),
            );
            self.reload(cx);
            return;
        }
        if !self.create_host(window, cx) {
            return;
        }
        if let Some(editor) = self.editor.as_mut() {
            editor.preselect_group(group_id.map(str::to_owned), window, cx);
        }
        self.last_selected_group = group_id.map(str::to_owned);
        cx.notify();
    }

    pub(crate) fn catalog_loaded(&self) -> bool {
        self.catalog_loaded
    }

    pub(crate) fn contains_remote_host(&self, host_id: &HostId) -> bool {
        self.host(host_id).is_some()
    }

    /// A saved host or a connected serial port.
    fn host(&self, host_id: &HostId) -> Option<ManagedHost> {
        self.rows
            .iter()
            .find(|host| &host.id == host_id)
            .cloned()
            .or_else(|| self.hosts.serial_port_host(host_id))
    }

    fn guard_deletion_request(&mut self, cx: &mut Context<Self>) -> bool {
        if self.configuration_mutation_busy
            || self.local_hosts.saving
            || self.local_hosts.save_outcome_unknown
            || self.has_active_or_pending_deletion()
            || self.editor_open()
            || self.presentation.shows_group_editor()
        {
            let message = crate::locale::text(
                "Finish or cancel the current operation before starting another deletion.",
            )
            .to_string();
            self.status = Some(message.clone());
            cx.emit(ConnectionsEvent::DeletionNotice { message });
            cx.notify();
            return false;
        }
        true
    }

    fn resolve_pending_delete_lookup(
        &mut self,
        lookup: PendingDeleteLookup,
        cx: &mut Context<Self>,
    ) {
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
            || self.configuration_mutation_busy
            || self.local_hosts.saving
            || self.local_hosts.save_outcome_unknown
            || self.has_active_or_pending_deletion()
            || self.editor_open()
            || self.presentation.shows_group_editor()
        {
            return;
        }
        match lookup {
            PendingDeleteLookup::Host(host_id) => {
                if let Some(revision) = self
                    .rows
                    .iter()
                    .find(|host| host.id == host_id)
                    .map(|host| host.revision.clone())
                {
                    self.pending_host_deletion = Some(PendingHostDeletion {
                        host_id,
                        revision,
                        error: None,
                    });
                    self.status = None;
                } else {
                    let message =
                        crate::locale::text("The host no longer exists. Refresh and try again.")
                            .to_string();
                    self.status = Some(message.clone());
                    cx.emit(ConnectionsEvent::DeletionNotice { message });
                }
            }
            PendingDeleteLookup::Group(group_id) => {
                if let Some(revision) = self.group_revision.clone()
                    && self.groups.iter().any(|group| group.id == group_id)
                {
                    self.pending_group_deletion = Some(PendingGroupDeletion {
                        group_id,
                        revision,
                        delete_hosts: true,
                        error: None,
                    });
                    self.editing_group_id = None;
                    self.status = None;
                } else {
                    let message =
                        crate::locale::text("The group no longer exists. Refresh and try again.")
                            .to_string();
                    self.status = Some(message.clone());
                    cx.emit(ConnectionsEvent::DeletionNotice { message });
                }
            }
        }
    }

    pub fn request_delete_host(&mut self, host_id: &HostId, cx: &mut Context<Self>) {
        self.start_configuration_watch(cx);
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            let message = crate::locale::text(
                "Configuration is read-only during recovery; hosts cannot be deleted.",
            )
            .to_string();
            self.status = Some(message.clone());
            cx.emit(ConnectionsEvent::DeletionNotice { message });
            cx.notify();
            return;
        }
        if !self.guard_deletion_request(cx) {
            return;
        }
        if !self.loading
            && let Some(revision) = self
                .rows
                .iter()
                .find(|host| &host.id == host_id)
                .map(|host| host.revision.clone())
        {
            self.pending_delete_lookup = None;
            self.pending_host_deletion = Some(PendingHostDeletion {
                host_id: host_id.clone(),
                revision,
                error: None,
            });
            self.status = None;
            cx.notify();
            return;
        }
        self.pending_delete_lookup = Some(PendingDeleteLookup::Host(host_id.clone()));
        self.reload(cx);
    }

    pub(crate) fn has_pending_deletion_confirmation(&self) -> bool {
        self.pending_host_deletion.is_some()
            || self.pending_group_deletion.is_some()
            || self.local_hosts.pending_delete.is_some()
    }

    pub(crate) fn has_active_or_pending_deletion(&self) -> bool {
        self.has_pending_deletion_confirmation()
            || self.pending_delete_lookup.is_some()
            || self.local_hosts.delete_checking
    }

    pub(crate) fn cancel_pending_deletion_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.local_hosts.pending_delete.is_some() {
            if self.local_hosts.saving || self.local_hosts.save_outcome_unknown {
                let message = if self.local_hosts.save_outcome_unknown {
                    crate::locale::text(
                        "The local host delete receipt is unknown. Refresh and review first.",
                    )
                    .to_string()
                } else {
                    crate::locale::text(
                        "The local host deletion is being submitted; its confirmation cannot be cancelled yet.",
                    )
                    .to_string()
                };
                self.status = Some(message);
                cx.notify();
                return;
            }
            self.cancel_delete_local_host(cx);
            self.status = Some(
                crate::locale::text("Local host deletion confirmation cancelled.").to_string(),
            );
            cx.notify();
        } else if self.pending_host_deletion.is_some() {
            if self.configuration_mutation_busy {
                let message = crate::locale::text(
                    "The host deletion is being submitted; its confirmation cannot be cancelled yet.",
                )
                .to_string();
                if let Some(pending) = self.pending_host_deletion.as_mut() {
                    pending.error = Some(message.clone());
                }
                self.status = Some(message);
                cx.notify();
                return;
            }
            self.cancel_host_deletion(cx);
            if self.pending_host_deletion.is_none() {
                self.status =
                    Some(crate::locale::text("Host deletion confirmation cancelled.").to_string());
            }
            cx.notify();
        } else if self.pending_group_deletion.is_some() {
            if self.configuration_mutation_busy {
                let message = crate::locale::text(
                    "The group deletion is being submitted; its confirmation cannot be cancelled yet.",
                )
                .to_string();
                if let Some(pending) = self.pending_group_deletion.as_mut() {
                    pending.error = Some(message.clone());
                }
                self.status = Some(message);
                cx.notify();
                return;
            }
            self.cancel_group_deletion(cx);
            if self.pending_group_deletion.is_none() {
                self.status =
                    Some(crate::locale::text("Group deletion confirmation cancelled.").to_string());
            }
            cx.notify();
        }
    }

    fn reconcile_pending_deletions_after_reload(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let mut status = None;
        if self.pending_host_deletion.is_some() && !self.host_deletion_confirmation_visible() {
            if self.configuration_mutation_busy {
                status = Some(
                    crate::locale::text(
                        "The host deletion target was removed by the refresh; its outcome is still being confirmed and will not be retried automatically.",
                    )
                    .to_string(),
                );
            } else {
                self.cancel_host_deletion(cx);
                status = Some(
                    crate::locale::text(
                        "The host deletion target no longer exists; the confirmation was cancelled.",
                    )
                    .to_string(),
                );
            }
        }
        if self.pending_group_deletion.is_some() && !self.group_deletion_confirmation_visible() {
            if self.configuration_mutation_busy {
                status.get_or_insert_with(|| {
                    crate::locale::text(
                        "The group deletion target was removed by the refresh; its outcome is still being confirmed and will not be retried automatically.",
                    )
                    .to_string()
                });
            } else {
                self.cancel_group_deletion(cx);
                status = Some(
                    crate::locale::text(
                        "The group deletion target no longer exists; the confirmation was cancelled.",
                    )
                    .to_string(),
                );
            }
        }
        status
    }

    pub fn cancel_host_deletion(&mut self, cx: &mut Context<Self>) {
        if !self.configuration_mutation_busy {
            self.pending_host_deletion = None;
            cx.emit(ConnectionsEvent::HostDeletionDismissed);
            cx.notify();
        }
    }

    pub fn confirm_host_deletion(&mut self, cx: &mut Context<Self>) {
        if self.configuration_mutation_busy
            || self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
        {
            return;
        }
        let Some(pending) = self.pending_host_deletion.as_mut() else {
            return;
        };
        pending.error = None;
        let pending = pending.clone();
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        self.configuration_mutation_busy = true;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    hosts.delete_host(&pending.host_id, &pending.revision).await
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |panel, cx| panel.finish_host_deletion(result, cx));
            });
        })
        .detach();
        self.status = Some(crate::locale::text("Deleting host configuration…").to_string());
        cx.notify();
    }

    pub(super) fn affected_hosts_in_group(&self, group_id: &str) -> usize {
        let remote = self
            .rows
            .iter()
            .filter(|host| host.group_id.as_deref() == Some(group_id))
            .count();
        let local = self
            .extra_group_memberships
            .iter()
            .filter(|member| member.as_str() == group_id)
            .count();
        remote + local        
    }

    pub fn set_group_deletion_include_hosts(&mut self, delete_hosts: bool, cx: &mut Context<Self>) {
        if self.configuration_mutation_busy {
            return;
        }
        if let Some(pending) = self.pending_group_deletion.as_mut() {
            pending.delete_hosts = delete_hosts;
            pending.error = None;
            cx.notify();
        }
    }

    pub fn request_delete_group(&mut self, group_id: &str, cx: &mut Context<Self>) {
        self.start_configuration_watch(cx);
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            let message = crate::locale::text(
                "Configuration is read-only during recovery; groups cannot be deleted.",
            )
            .to_string();
            self.status = Some(message.clone());
            cx.emit(ConnectionsEvent::DeletionNotice { message });
            cx.notify();
            return;
        }
        if !self.guard_deletion_request(cx) {
            return;
        }
        if !self.loading
            && let Some(revision) = self.group_revision.clone()
            && self.groups.iter().any(|group| group.id == group_id)
        {
            self.pending_delete_lookup = None;
            self.pending_group_deletion = Some(PendingGroupDeletion {
                group_id: group_id.to_owned(),
                revision,
                delete_hosts: true,
                error: None,
            });
            self.editing_group_id = None;
            self.status = None;
            cx.notify();
            return;
        }
        self.pending_delete_lookup = Some(PendingDeleteLookup::Group(group_id.to_owned()));
        self.reload(cx);
    }

    pub fn cancel_group_deletion(&mut self, cx: &mut Context<Self>) {
        if !self.configuration_mutation_busy {
            self.pending_group_deletion = None;
            cx.notify();
        }
    }

    pub fn confirm_group_deletion(&mut self, cx: &mut Context<Self>) {
        if self.configuration_mutation_busy
            || self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
        {
            return;
        }
        let Some(pending) = self.pending_group_deletion.as_mut() else {
            return;
        };
        pending.error = None;
        let pending = pending.clone();
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        self.configuration_mutation_busy = true;
        if pending.delete_hosts {
            cx.spawn(async move |this, cx| {
                let result = executor
                    .run(move |_| async move {
                        hosts
                            .delete_group_and_hosts(pending.group_id, pending.revision)
                            .await
                    })
                    .await;
                cx.update(|app| {
                    let _ = this.update(app, |panel, cx| {
                        panel.finish_group_cascade_deletion(result, cx)
                    });
                });
            })
            .detach();
            self.status = Some(crate::locale::text("Deleting group and hosts…").to_string());
        } else {
            cx.spawn(async move |this, cx| {
                let result = executor
                    .run(move |_| async move {
                        hosts
                            .delete_group(pending.group_id, None, pending.revision)
                            .await
                    })
                    .await;
                cx.update(|app| {
                    let _ = this.update(app, |panel, cx| panel.finish_group_deletion(result, cx));
                });
            })
            .detach();
            self.status = Some(crate::locale::text("Deleting group…").to_string());
        }
        cx.notify();
    }

    pub fn begin_create_group(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.begin_create_group_internal(false, window, cx)
    }

    pub(super) fn begin_create_group_for_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.group_editor_return.is_some() {
            self.status = Some(
                crate::locale::text(
                    "The current group creation is still active. Save or cancel it first.",
                )
                .to_string(),
            );
            cx.notify();
            return false;
        }
        let Some(editor_kind) = self.active_editor_kind.filter(|kind| match kind {
            ConnectionsEditorKind::Remote => self.editor.is_some(),
            ConnectionsEditorKind::Local => self.local_hosts.editor.is_some(),
        }) else {
            return false;
        };
        if self.begin_create_group_internal(true, window, cx) {
            self.group_editor_return = Some(GroupEditorReturn { editor_kind });
            true
        } else {
            false
        }
    }

    fn begin_create_group_internal(
        &mut self,
        keep_host_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.configuration_mutation_busy
            || (!keep_host_editor && (self.editor.is_some() || self.local_hosts.editor.is_some()))
        {
            self.status = Some(crate::locale::text(
                "Finish the current configuration operation or host edit before creating a group.",
            ).to_string());
            cx.notify();
            return false;
        }
        if self.has_active_or_pending_deletion()
            || self.local_hosts.saving
            || self.local_hosts.save_outcome_unknown
        {
            self.status = Some(
                crate::locale::text(
                    "Finish or cancel the pending deletion before creating a group.",
                )
                .to_string(),
            );
            cx.notify();
            return false;
        }
        if self.group_save_reconciliation.is_some() {
            self.presentation.show_group_editor();
            self.group_name_input
                .update(cx, |input, cx| input.focus(window, cx));
            self.status = Some(
                crate::locale::text(
                    "Review the previous group save outcome first. The current draft is preserved.",
                )
                .to_string(),
            );
        } else {
            if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
                self.status = Some(
                    crate::locale::text(
                        "Configuration is read-only during recovery; groups cannot be created.",
                    )
                    .to_string(),
                );
                cx.notify();
                return false;
            }
            if self.presentation.shows_group_editor() || self.editing_group_id.is_some() {
                self.status = Some(
                    crate::locale::text("A group editor is already open. Save or cancel it first.")
                        .to_string(),
                );
                cx.notify();
                return false;
            }
            self.presentation.show_group_editor();
            self.editing_group_id = None;
            self.group_name_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
                input.focus(window, cx);
            });
            self.set_group_icon(None, window, cx);
            self.status = None;
        }
        cx.notify();
        true
    }

    pub fn verify_group_save_outcome(&mut self, cx: &mut Context<Self>) {
        if self.configuration_mutation_busy
            || self.loading
            || !self.presentation.shows_group_editor()
            || self.group_save_reconciliation != Some(GroupSaveReconciliation::NeedsReadback)
        {
            return;
        }
        self.status_after_reload = Some(crate::locale::text(
            "Group configuration was re-read. The current facts below do not confirm that the prior save succeeded.",
        ).to_string());
        self.reload_with_group_save_review(true, cx);
    }

    pub fn acknowledge_group_save_review(&mut self, cx: &mut Context<Self>) {
        if !self.presentation.shows_group_editor()
            || self.group_save_reconciliation != Some(GroupSaveReconciliation::AwaitingUserDecision)
        {
            return;
        }
        self.group_save_reconciliation = group_save_reconciliation_after_acknowledgement(
            self.group_save_reconciliation,
            self.presentation.shows_group_editor(),
        );
        self.status = Some(
            crate::locale::text(
                "Review complete. Click Save again only if you still want to submit a new request.",
            )
            .to_string(),
        );
        cx.notify();
    }

    pub fn begin_rename_group(
        &mut self,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.configuration_mutation_busy {
            self.status = Some(
                crate::locale::text(
                    "Another configuration change is in progress. Try again shortly.",
                )
                .to_string(),
            );
            cx.notify();
            return false;
        }
        if self.editor.is_some() || self.local_hosts.editor.is_some() {
            self.status = Some(
                crate::locale::text(
                    "Finish or cancel the current host edit before renaming a group.",
                )
                .to_string(),
            );
            cx.notify();
            return false;
        }
        if self.presentation.shows_group_editor() && self.group_save_reconciliation.is_none() {
            self.status = Some(
                crate::locale::text("A group editor is already open. Save or cancel it first.")
                    .to_string(),
            );
            cx.notify();
            return false;
        }
        if self.group_save_reconciliation.is_some() {
            self.presentation.show_group_editor();
            self.group_name_input
                .update(cx, |input, cx| input.focus(window, cx));
            self.status = Some(crate::locale::text(
                "Review the previous group save outcome first. The current draft was preserved.",
            ).to_string());
            cx.notify();
            return true;
        }
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is read-only during recovery; groups cannot be renamed.",
                )
                .to_string(),
            );
            cx.notify();
            return false;
        }
        if self.has_active_or_pending_deletion()
            || self.local_hosts.saving
            || self.local_hosts.save_outcome_unknown
        {
            self.status = Some(
                crate::locale::text(
                    "Finish or cancel the pending deletion before renaming a group.",
                )
                .to_string(),
            );
            cx.notify();
            return false;
        }
        let Some(group) = self.groups.iter().find(|group| group.id == group_id).cloned() else {
            self.status = Some(
                crate::locale::text("The group no longer exists. Refresh and try again.")
                    .to_string(),
            );
            self.reload(cx);
            return false;
        };
        self.presentation.show_group_editor();
        self.group_name_input.update(cx, |input, cx| {
            input.set_value(group.name.clone(), window, cx);
            input.focus(window, cx);
        });
        self.set_group_icon(group.icon.clone(), window, cx);
        self.editing_group_id = Some(group_id.to_owned());
        self.pending_group_deletion = None;
        self.status = None;
        cx.notify();
        true
    }

    /// The icon chosen in the group editor.
    fn group_icon(&self, cx: &gpui_kit::App) -> Option<String> {
        self.group_icon_select.read(cx).selected_value().cloned().flatten()
    }

    fn set_group_icon(
        &self,
        icon: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.group_icon_select.update(cx, |select, cx| {
            select.set_selected_value(&icon, window, cx);
        });
    }

    pub(crate) fn focus_group_name_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presentation.shows_group_editor() {
            self.group_name_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn group_editor_is_dirty(&self, cx: &gpui_kit::App) -> bool {
        if !self.presentation.shows_group_editor() {
            return false;
        }
        let name = self.group_name_input.read(cx).value().to_string();
        self.editing_group_id
            .as_deref()
            .and_then(|id| self.groups.iter().find(|group| group.id == id))
            .map_or_else(
                || !name.trim().is_empty(),
                |group| group.name != name || group.icon != self.group_icon(cx),
            )
    }

    /// Before another change from the host list: closes a group form without changes.
    ///
    /// The form stays open when the user goes to another page, and would block that change from
    /// there, out of sight.
    pub(crate) fn settle_group_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> GroupEditorSettlement {
        // Inside a host form it belongs to that form.
        if !self.presentation.shows_group_editor() || self.editor_open() {
            return GroupEditorSettlement::NotOpen;
        }
        if self.configuration_mutation_busy
            || self.group_save_reconciliation.is_some()
            || self.group_editor_is_dirty(cx)
        {
            return GroupEditorSettlement::Unsaved;
        }
        self.editing_group_id = None;
        self.group_name_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        self.presentation.finish_group_editor();
        cx.notify();
        GroupEditorSettlement::Closed
    }

    pub fn cancel_group_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.configuration_mutation_busy || !self.presentation.shows_group_editor() {
            return;
        }
        if self.group_editor_return.is_some() && self.group_save_reconciliation.is_some() {
            self.status = Some(
                crate::locale::text(
                    "Reconcile the group save outcome before returning to host editing.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let inline_return = self.group_editor_return.take();
        if self.group_save_reconciliation.is_none() {
            self.editing_group_id = None;
            self.group_name_input
                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        self.presentation.finish_group_editor();
        if inline_return.is_none() {
            cx.emit(ConnectionsEvent::GroupRenameCancelled);
        } else if let Some(inline_return) = inline_return {
            self.focus_host_group_control(inline_return.editor_kind, window, cx);
        }
        cx.notify();
    }

    fn focus_host_group_control(
        &mut self,
        editor_kind: ConnectionsEditorKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match editor_kind {
            ConnectionsEditorKind::Remote => {
                if let Some(editor) = self.editor.as_ref() {
                    editor
                        .group_select
                        .update(cx, |select, cx| select.focus(window, cx));
                }
            }
            ConnectionsEditorKind::Local => {
                if let Some(editor) = self.local_hosts.editor.as_ref() {
                    editor
                        .group_select
                        .update(cx, |select, cx| select.focus(window, cx));
                }
            }
        }
    }

    fn finish_host_deletion(
        &mut self,
        result: Result<HostDeletionReceipt, AppError>,
        cx: &mut Context<Self>,
    ) {
        self.configuration_mutation_busy = false;
        match result {
            Ok(receipt) => {
                let message = host_deletion_notice(receipt);
                if let Some(pending) = self.pending_host_deletion.take() {
                    self.rows.retain(|host| host.id != pending.host_id);
                    if self.selected_host.as_ref() == Some(&pending.host_id) {
                        self.selected_host = None;
                    }
                }
                self.status_after_reload = Some(message.clone());
                self.external_conflict = false;
                self.reload(cx);
                cx.emit(ConnectionsEvent::HostDeletionFinished { message });
            }
            Err(error)
                if matches!(
                    error.public_code(),
                    PublicErrorCode::OutcomeUnknown | PublicErrorCode::Conflict
                ) =>
            {
                let message = if error.public_code() == PublicErrorCode::OutcomeUnknown {
                    crate::locale::text("The delete outcome is unknown. The list was refreshed; verify whether the host remains before deciding manually. No automatic retry was made.").to_string()
                } else {
                    crate::locale::text("Host configuration changed. The list was refreshed; confirm deletion again if needed.").to_string()
                };
                self.pending_host_deletion = None;
                self.status_after_reload = Some(message.clone());
                self.external_conflict = false;
                self.reload(cx);
                cx.emit(ConnectionsEvent::HostDeletionFinished { message });
            }
            Err(error) => {
                let message = localized_error(&error);
                if let Some(pending) = self.pending_host_deletion.as_mut() {
                    pending.error = Some(message.clone());
                }
                self.status = Some(message);
            }
        }
        cx.notify();
    }

    fn finish_group_deletion(
        &mut self,
        result: Result<HostGroupDeletionReceipt, AppError>,
        cx: &mut Context<Self>,
    ) {
        self.configuration_mutation_busy = false;
        match result {
            Ok(receipt) => {
                let message = if receipt.reassigned_hosts == 0 {
                    crate::locale::text("Group deleted.").to_string()
                } else {
                    crate::locale::text(format!(
                        "Group deleted; {} hosts are now ungrouped.",
                        receipt.reassigned_hosts
                    ))
                    .to_string()
                };
                self.pending_group_deletion = None;
                self.groups = receipt.groups.groups;
                self.group_revision = receipt.groups.revision;
                self.status_after_reload = Some(message.clone());
                self.reload(cx);
                self.reload_local_hosts(cx);
                cx.emit(ConnectionsEvent::GroupDeletionFinished { message });
            }
            Err(error)
                if matches!(
                    error.public_code(),
                    PublicErrorCode::OutcomeUnknown | PublicErrorCode::Conflict
                ) =>
            {
                let message = if error.public_code() == PublicErrorCode::OutcomeUnknown {
                    crate::locale::text("The group transaction outcome is unknown. Groups and hosts were refreshed; verify membership before deciding manually. No automatic retry was made.").to_string()
                } else {
                    crate::locale::text("Group or host configuration changed. The lists were refreshed; confirm the operation again if needed.").to_string()
                };
                self.pending_group_deletion = None;
                self.status_after_reload = Some(message.clone());
                self.external_conflict = false;
                self.reload(cx);
                self.reload_local_hosts(cx);
                cx.emit(ConnectionsEvent::GroupDeletionFinished { message });
            }
            Err(error) => {
                let message = localized_error(&error);
                if let Some(pending) = self.pending_group_deletion.as_mut() {
                    pending.error = Some(message.clone());
                }
                self.status = Some(message);
            }
        }
        cx.notify();
    }

    fn finish_group_cascade_deletion(
        &mut self,
        result: Result<HostGroupCascadeDeletionReceipt, AppError>,
        cx: &mut Context<Self>,
    ) {
        self.configuration_mutation_busy = false;
        match result {
            Ok(receipt) => {
                let message = group_cascade_deletion_notice(&receipt);
                if let Some(pending) = self.pending_group_deletion.take() {
                    self.rows
                        .retain(|host| host.group_id.as_deref() != Some(pending.group_id.as_str()));
                    self.extra_group_memberships
                        .retain(|group| group != &pending.group_id);
                    if self
                        .selected_host
                        .as_ref()
                        .is_some_and(|id| !self.rows.iter().any(|row| &row.id == id))
                    {
                        self.selected_host = None;
                    }
                }
                self.groups = receipt.groups.groups;
                self.group_revision = receipt.groups.revision;
                self.status_after_reload = Some(message.clone());
                self.reload(cx);
                self.reload_local_hosts(cx);
                cx.emit(ConnectionsEvent::GroupDeletionFinished { message });
            }
            Err(error)
                if matches!(
                    error.public_code(),
                    PublicErrorCode::OutcomeUnknown | PublicErrorCode::Conflict
                ) =>
            {
                let message = if error.public_code() == PublicErrorCode::OutcomeUnknown {
                    crate::locale::text(
                        "The group deletion outcome is unknown. Groups and hosts were refreshed; verify before deciding manually. No automatic retry was made.",
                    )
                    .to_string()
                } else {
                    crate::locale::text(
                        "Group or host configuration changed. The lists were refreshed; confirm deletion again if needed.",
                    )
                    .to_string()
                };
                self.pending_group_deletion = None;
                self.status_after_reload = Some(message.clone());
                self.external_conflict = false;
                self.reload(cx);
                self.reload_local_hosts(cx);
                cx.emit(ConnectionsEvent::GroupDeletionFinished { message });
            }
            Err(error) => {
                let message = localized_error(&error);
                if let Some(pending) = self.pending_group_deletion.as_mut() {
                    pending.error = Some(message.clone());
                }
                self.status = Some(message);
            }
        }
        cx.notify();
    }

    pub(super) fn connect_selected(&mut self, sftp: bool, cx: &mut Context<Self>) {
        self.connect_selected_with_destination(sftp, false, None, cx);
    }

    fn connect_selected_for_transfer_tab(&mut self, cx: &mut Context<Self>) {
        self.connect_selected_with_destination(true, true, None, cx);
    }

    fn connect_selected_with_destination(
        &mut self,
        sftp: bool,
        create_transfer_tab: bool,
        intent_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_connection_request(cx);
        let Some(host_id) = self.selected_host.clone() else {
            self.status = Some(crate::locale::text("Select a host first.").to_string());
            cx.notify();
            return;
        };
        let Some(host) = self.host(&host_id) else {
            self.status = Some(
                crate::locale::text("The selected host no longer exists. Refresh the list.")
                    .to_string(),
            );
            self.reload(cx);
            return;
        };
        if (sftp || host.protocol == RemoteProtocol::Sftp)
            && !host_sftp_capable(host.protocol, host.sftp_options.enabled)
        {
            self.status = Some(
                if matches!(host.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
                    crate::locale::text(
                        "SFTP is disabled for this host. Enable it in file transfer settings.",
                    )
                } else {
                    crate::locale::text("This protocol does not support SFTP.")
                }
                .to_string(),
            );
            cx.notify();
            return;
        }
        let action = match (host.protocol, sftp) {
            (RemoteProtocol::Ssh, true)
            | (RemoteProtocol::Sftp, true)
            | (RemoteProtocol::Sftp, false) => match FileEndpoint::remote(
                host.id.clone(),
                host.sftp_options
                    .remote_start_directory
                    .as_deref()
                    .unwrap_or("/"),
            ) {
                Ok(endpoint) if create_transfer_tab => PendingAction::SftpTransferTab {
                    endpoint,
                    title: crate::locale::text(format!("Transfer · {}", host.name)).to_string(),
                    request_id: uuid::Uuid::new_v4().to_string(),
                },
                Ok(endpoint) => PendingAction::Sftp {
                    endpoint,
                    request_id: uuid::Uuid::new_v4().to_string(),
                },
                Err(_) => {
                    self.status = Some(
                        crate::locale::text("Could not create the remote file target.").to_string(),
                    );
                    cx.notify();
                    return;
                }
            },
            (RemoteProtocol::Ssh, false) => PendingAction::Terminal {
                host_id: host.id.clone(),
                intent_id: intent_id.clone(),
                target: SessionTarget::Ssh(SshSessionTarget {
                    host_id: host.id.clone(),
                    working_directory: None,
                    command: None,
                }),
            },
            (RemoteProtocol::Telnet, false) => PendingAction::Terminal {
                host_id: host.id.clone(),
                intent_id: intent_id.clone(),
                target: SessionTarget::Telnet(TelnetSessionTarget {
                    host: host.endpoint.host.clone(),
                    port: host.endpoint.port,
                }),
            },
            (RemoteProtocol::Serial, false) => match host.serial.clone() {
                Some(serial) => PendingAction::Terminal {
                    host_id: host.id.clone(),
                    intent_id: intent_id.clone(),
                    target: SessionTarget::Serial(serial),
                },
                None => {
                    self.status = Some(
                        crate::locale::text(
                            "Serial settings are missing. Edit the host configuration.",
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                }
            },
            (_, true) => {
                self.status =
                    Some(crate::locale::text("This protocol does not support SFTP.").to_string());
                cx.notify();
                return;
            }
        };
        if let Some(event) = action.sftp_started_event() {
            cx.emit(event);
        }
        self.emit_action(action, cx);
    }

    pub(super) fn create_host(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.refuse_host_editor_replacement(cx) {
            return false;
        }
        self.cancel_sftp_host_creation_intent(cx);
        self.create_host_with_protocol(RemoteProtocol::Ssh, window, cx)
    }

    fn create_host_with_protocol(
        &mut self,
        protocol: RemoteProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.refuse_host_editor_replacement(cx) {
            return false;
        }
        self.cancel_local_host_background_requests();
        self.invalidate_host_file_picker();
        self.cancel_serial_port_scan();
        self.cancel_editor_credentials_load();
        self.reset_connection_probe();
        if let Some(mut editor) = self.editor.take() {
            editor.clear_secrets(window, cx);
        }
        self.pending_editor_discard = false;
        self.editor = Some(HostEditor::new_with_protocol(
            None,
            &self.groups,
            protocol,
            window,
            cx,
        ));
        let remembered_group = self
            .last_selected_group
            .clone()
            .filter(|group_id| self.groups.iter().any(|group| group.id == *group_id));
        if let Some(editor) = self.editor.as_mut() {
            editor.preselect_group(remembered_group, window, cx);
        }
        self.active_editor_kind = Some(ConnectionsEditorKind::Remote);
        self.pending_new_host_id = None;
        self.editor_group_revision = self.group_revision.clone();
        self.external_conflict = false;
        self.status = None;
        cx.notify();
        true
    }

    pub fn begin_create_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.create_host(window, cx);
    }

    pub fn begin_create_sftp_host(
        &mut self,
        request_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.refuse_host_editor_replacement(cx) || self.editor.is_some() || self.saving {
            return false;
        }
        if self.create_host_with_protocol(RemoteProtocol::Sftp, window, cx) {
            self.sftp_host_creation_flow_id = Some(request_id);
            true
        } else {
            false
        }
    }

    fn cancel_sftp_host_creation_intent(&mut self, cx: &mut Context<Self>) {
        if let Some(request_id) = self.sftp_host_creation_flow_id.take() {
            cx.emit(ConnectionsEvent::SftpHostCreationCancelled { request_id });
        }
    }

    pub(super) fn refuse_host_editor_replacement(&mut self, cx: &mut Context<Self>) -> bool {
        if self.refuse_conflict_reload_mutation(cx) {
            return true;
        }
        if !host_editor_replacement_blocked(
            self.saving,
            self.save_outcome_unknown,
            self.pending_host_save_recovery.is_some(),
        ) {
            return false;
        }
        self.status = Some(crate::locale::text(
            "A host save is active or unresolved. Complete its explicit readback before replacing the current draft.",
        ).to_string());
        cx.notify();
        true
    }

    pub(super) fn refuse_conflict_reload_mutation(&mut self, cx: &mut Context<Self>) -> bool {
        if !conflict_reload_blocks_editor_mutation(
            self.pending_conflict_reload_after_discard.is_some(),
            self.conflict_reload_in_progress.is_some(),
        ) {
            return false;
        }
        self.status = Some(crate::locale::text(
            "A conflicted host is being reloaded. Saving, testing, and target changes are paused until the read completes or is cancelled.",
        ).to_string());
        cx.notify();
        true
    }

    pub(super) fn cancel_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.local_hosts.saving {
            self.status = Some(
                crate::locale::text(
                    "A host or local Profile save is still running. Wait for a confirmed result before closing.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self.save_outcome_unknown || self.pending_host_save_recovery.is_some() {
            self.status = Some(crate::locale::text(
                "The save outcome still needs explicit readback. Review it or adopt the readback before closing.",
            ).to_string());
            cx.notify();
            return;
        }
        if self.local_hosts.mutation_blocked() && !self.local_hosts.can_cancel_editor_load() {
            self.status = Some(crate::locale::text(
                "A local host operation is still being reconciled. Finish its readback before closing the editor.",
            ).to_string());
            cx.notify();
            return;
        }
        let remote_dirty = self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx));
        let local_dirty = self.local_host_is_dirty(cx);
        if unified_editor_requires_discard(remote_dirty, local_dirty, self.save_outcome_unknown)
        {
            self.begin_editor_discard_confirmation(window, cx);
            cx.notify();
            return;
        }
        self.close_unified_editor(window, cx);
    }

    pub(super) fn confirm_discard_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_editor_discard {
            self.editor_discard_return_focus = None;
            if let Some(target) = self.pending_conflict_reload_after_discard.take() {
                self.pending_editor_discard = false;
                match target {
                    ConflictReloadTarget::Remote(host_id) => {
                        self.start_remote_conflict_reload(host_id, cx);
                    }
                    ConflictReloadTarget::Local(profile_id) => {
                        self.local_hosts.pending_action = None;
                        self.start_local_conflict_reload(profile_id, window, cx);
                    }
                }
                return;
            }
            if should_continue_local_host_action_after_discard(
                self.active_editor_kind == Some(ConnectionsEditorKind::Local),
                self.has_pending_local_host_action(),
            ) {
                self.discard_local_host(window, cx);
                if self.active_editor_kind.is_none() && self.editor.is_some() {
                    self.active_editor_kind = Some(ConnectionsEditorKind::Remote);
                }
            } else {
                self.close_unified_editor(window, cx);
            }
        }
    }

    pub(super) fn keep_editor_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cancelled_reload = self.pending_conflict_reload_after_discard.is_some()
            || self.conflict_reload_in_progress.is_some();
        if matches!(
            self.conflict_reload_in_progress.as_ref(),
            Some(ConflictReloadTarget::Local(_))
        ) {
            self.local_hosts.cancel_editor_load();
        }
        self.invalidate_conflicted_host_reload();
        if self.active_editor_kind == Some(ConnectionsEditorKind::Local) {
            self.keep_local_host_editor();
        }
        self.pending_editor_discard = false;
        if cancelled_reload {
            self.status = Some(
                crate::locale::text(
                    "The current form was kept and the conflict reload was cancelled.",
                )
                .to_string(),
            );
            self.local_hosts.status = self.status.clone();
        }
        if let Some(focus) = self.editor_discard_return_focus.take().filter(|focus| {
            !self.host_editor_fields_disabled() && self.editor_fields_focus.contains(focus, window)
        }) {
            window.focus(&focus, cx);
        } else {
            self.focus_editor_primary_input(window, cx);
        }
        cx.notify();
    }

    pub(super) fn close_unified_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_outcome_unknown || self.pending_host_save_recovery.is_some() {
            self.status = Some(crate::locale::text(
                "The save outcome still needs explicit readback. The editor and its secrets remain available for reconciliation.",
            ).to_string());
            cx.notify();
            return;
        }
        self.invalidate_conflicted_host_reload();
        let outcome_unknown = self.save_outcome_unknown;
        self.cancel_sftp_host_creation_intent(cx);
        self.cancel_serial_port_scan();
        self.cancel_editor_credentials_load();
        self.invalidate_host_file_picker();
        self.reset_connection_probe();
        if let Some(editor) = self.editor.as_mut() {
            editor.clear_secrets(window, cx);
        }
        self.editor = None;
        self.clear_local_host_editor_for_unified_close(window, cx);
        self.pending_editor_discard = false;
        self.editor_discard_return_focus = None;
        self.editor_group_revision = None;
        self.pending_new_host_id = None;
        self.external_conflict = false;
        self.active_editor_kind = None;
        if !outcome_unknown {
            self.status = None;
        }
        cx.notify();
        if outcome_unknown {
            self.reload(cx);
        }
    }

    pub(super) fn edit_host(
        &mut self,
        host_id: &HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_host_editor_replacement(cx) {
            return;
        }
        let Some(host) = self.rows.iter().find(|host| &host.id == host_id).cloned() else {
            self.status = Some(
                crate::locale::text("The host no longer exists. Refresh the list.").to_string(),
            );
            cx.notify();
            return;
        };
        let needs_serial_scan = host.protocol == RemoteProtocol::Serial;
        self.cancel_local_host_background_requests();
        self.invalidate_host_file_picker();
        self.cancel_serial_port_scan();
        self.cancel_editor_credentials_load();
        self.reset_connection_probe();
        if let Some(mut editor) = self.editor.take() {
            editor.clear_secrets(window, cx);
        }
        self.pending_editor_discard = false;
        self.editor = Some(HostEditor::new(
            Some(host.clone()),
            &self.groups,
            window,
            cx,
        ));
        self.active_editor_kind = Some(ConnectionsEditorKind::Remote);
        self.pending_new_host_id = None;
        self.editor_group_revision = self.group_revision.clone();
        self.external_conflict = false;
        self.status = None;
        self.load_editor_credentials(host, window, cx);
        if needs_serial_scan {
            self.refresh_serial_ports(cx);
        }
        cx.notify();
    }

    fn cancel_editor_credentials_load(&mut self) {
        self.editor_credentials_generation = self.editor_credentials_generation.wrapping_add(1);
        self.editor_credentials_cancellation.cancel();
    }

    fn load_editor_credentials(
        &mut self,
        host: ManagedHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_editor_credentials_load();
        if !self.hosts.can_resolve_credentials() {
            return;
        }
        let Some(editor_name_id) = self
            .editor
            .as_ref()
            .map(|editor| editor.inputs.name.entity_id())
        else {
            return;
        };
        let generation = self.editor_credentials_generation;
        let request_cancellation = ConnectionRequestCancellation::new();
        self.editor_credentials_cancellation = request_cancellation.clone();
        let host_id = host.id.clone();
        let revision = host.revision.clone();
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |executor_cancel| async move {
                    let operation_cancel = request_cancellation.bind_to(&executor_cancel);
                    hosts
                        .load_editable_credentials(&host, &operation_cancel)
                        .await
                })
                .await;
            let _ = cx.update_window(window_handle, |_, window, app| {
                let _ = this.update(app, |panel, cx| {
                    if panel.editor_credentials_generation != generation
                        || panel.active_editor_kind != Some(ConnectionsEditorKind::Remote)
                    {
                        return;
                    }
                    let Some(editor) = panel.editor.as_mut() else {
                        return;
                    };
                    if editor.inputs.name.entity_id() != editor_name_id
                        || editor
                            .original
                            .as_ref()
                            .is_none_or(|orig| orig.id != host_id || orig.revision != revision)
                    {
                        return;
                    }
                    match result {
                        Ok(credentials) => {
                            editor.apply_loaded_credentials(credentials, window, cx);
                            cx.notify();
                        }
                        Err(error)
                            if !matches!(
                                error.public_code(),
                                PublicErrorCode::Cancelled | PublicErrorCode::Unsupported
                            ) =>
                        {
                            panel.status = Some(localized_error(&error));
                            cx.notify();
                        }
                        Err(_) => {}
                    }
                });
            });
        })
        .detach();
    }

    fn cancel_serial_port_scan(&mut self) {
        self.serial_port_scan_generation = self.serial_port_scan_generation.wrapping_add(1);
        self.serial_port_scan_cancellation.cancel();
        self.serial_ports_loading = false;
    }

    pub(super) fn refresh_serial_ports(&mut self, cx: &mut Context<Self>) {
        if !self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.protocol == RemoteProtocol::Serial)
        {
            return;
        }

        self.cancel_serial_port_scan();
        let generation = self.serial_port_scan_generation;
        self.serial_ports_issue = None;
        let Some(service) = self.serial_port_service.clone() else {
            self.serial_ports_issue = Some(SerialPortScanIssue::ServiceUnavailable);
            cx.notify();
            return;
        };

        let request_cancellation = ConnectionRequestCancellation::new();
        self.serial_port_scan_cancellation = request_cancellation.clone();
        self.serial_ports_loading = true;
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |executor_cancel| async move {
                    let operation_cancel = request_cancellation.bind_to(&executor_cancel);
                    service.list(operation_cancel).await
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |panel, cx| {
                    if panel.serial_port_scan_generation != generation
                        || !panel
                            .editor
                            .as_ref()
                            .is_some_and(|editor| editor.protocol == RemoteProtocol::Serial)
                    {
                        return;
                    }
                    panel.serial_ports_loading = false;
                    panel.serial_ports_loaded = true;
                    match result {
                        Ok(ports) => panel.serial_ports = ports,
                        Err(error) => {
                            panel.serial_ports_issue =
                                Some(if error.public_code() == PublicErrorCode::Cancelled {
                                    SerialPortScanIssue::Cancelled
                                } else {
                                    SerialPortScanIssue::EnumerationFailed
                                });
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn select_serial_port(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        if editor.protocol != RemoteProtocol::Serial
            || !self.serial_ports.iter().any(|port| port.name == name)
        {
            return;
        }
        editor
            .inputs
            .host
            .update(cx, |state, cx| state.set_value(name, window, cx));
        cx.notify();
    }

    pub(super) fn test_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_conflict_reload_mutation(cx) {
            return;
        }
        self.run_connection_probe(false, window, cx);
    }

    pub(super) fn cancel_connection_probe(&mut self, cx: &mut Context<Self>) {
        if !self.probe_running {
            return;
        }
        self.probe_request.cancel();
        self.probe_running = false;
        self.probe_cancelled = true;
        self.probe_outcome = None;
        self.probe_error = None;
        cx.notify();
    }

    fn run_connection_probe(
        &mut self,
        retried_after_host_key_trust: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_editor_fields_disabled() {
            return;
        }
        self.reset_connection_probe();
        self.status = None;
        let Some(service) = self.probe_service.clone() else {
            return;
        };
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let draft = match editor.to_draft(&self.groups, cx) {
            Ok(draft) => draft,
            Err(error) => {
                self.probe_outcome = None;
                self.set_editor_validation_error(&error, window, cx);
                return;
            }
        };
        let credential_changes = editor.credential_changes(cx);
        let request = ConnectionProbeRequest {
            draft,
            credential_changes,
            timeout: Duration::from_secs(20),
        };
        let executor = self.executor.clone();
        let (generation, request_cancellation) = self.probe_request.begin();
        let attempt = ProbeAttempt {
            generation,
            cancellation: request_cancellation.clone(),
            editor_host_input: editor.inputs.host.entity_id(),
        };
        self.probe_running = true;
        self.probe_outcome = None;
        self.probe_error = None;
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |executor_token| async move {
                    let cancellation = request_cancellation.bind_to(&executor_token);
                    service.probe(request, cancellation).await
                })
                .await;
            let _ = cx.update_window(window_handle, |_, window, app| {
                let _ = this.update(app, |panel, cx| {
                    if !attempt.is_current(panel) {
                        return;
                    }
                    panel.probe_running = false;
                    match result {
                        Ok(ConnectionProbeOutcome::InvalidInput { field, message }) => {
                            panel.probe_outcome = None;
                            let field = match field {
                                ProbeField::SerialDevice => HostEditorField::Host,
                                ProbeField::SerialBaud => HostEditorField::SerialBaud,
                            };
                            if let Some(editor) = panel.editor.as_mut() {
                                editor.section = HostEditorSection::Properties;
                                editor.validation_issue = Some(HostEditorValidationIssue {
                                    field,
                                    section: HostEditorSection::Properties,
                                    message: localized_error(&AppError::invalid(message)),
                                });
                            }
                            panel.focus_editor_validation(window, cx);
                        }
                        Ok(outcome) => {
                            panel.probe_outcome = Some(outcome);
                            panel.probe_error = None;
                        }
                        Err(error) => {
                            panel.probe_outcome = None;
                            if let Some(issue) = host_key_issue_from_error(&error) {
                                panel.present_probe_host_key_issue(
                                    issue,
                                    attempt,
                                    retried_after_host_key_trust,
                                    window,
                                    cx,
                                );
                            } else {
                                panel.probe_cancelled =
                                    error.public_code() == PublicErrorCode::Cancelled;
                                panel.probe_error =
                                    (!panel.probe_cancelled).then(|| localized_error(&error));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn present_probe_host_key_issue(
        &mut self,
        issue: HostKeyIssue,
        attempt: ProbeAttempt,
        retried_after_host_key_trust: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let challenge = issue.challenge();
        if retried_after_host_key_trust {
            self.probe_error = Some(crate::locale::text(
                "The retry encountered an unconfirmed host fingerprint. The connection test stopped.",
            ).to_string());
            return;
        }
        let Some(known_hosts) = self.known_hosts.clone() else {
            self.probe_error = Some(crate::locale::text(
                "The host fingerprint is unknown and known_hosts storage is unavailable. The connection test stopped.",
            ).to_string());
            return;
        };
        self.probe_running = true;
        let panel = cx.weak_entity();
        open_host_key_dialog(challenge, window, cx, move |decision, window, app| {
            let _ = panel.update(app, |panel, cx| {
                if !attempt.is_current(panel) {
                    return;
                }
                match decision {
                    HostKeyDecision::Cancel => {
                        panel.cancel_connection_probe(cx);
                        panel.probe_error = Some(crate::locale::text(
                            "Host fingerprint trust was cancelled. The connection test stopped.",
                        ).to_string());
                    }
                    HostKeyDecision::TrustAndContinue => panel.verify_probe_host_key(
                        attempt.clone(),
                        known_hosts.clone(),
                        issue.clone(),
                        window,
                        cx,
                    ),
                }
            });
        });
    }

    fn verify_probe_host_key(
        &mut self,
        attempt: ProbeAttempt,
        known_hosts: Arc<dyn KnownHostsRepository>,
        issue: HostKeyIssue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let executor = self.executor.clone();
        let cancellation = attempt.cancellation.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |token| async move {
                    if cancellation.bind_to(&token).is_cancelled() {
                        return Err(AppError::cancelled("Host fingerprint confirmation was cancelled"));
                    }
                    record_and_verify_host_key(known_hosts.as_ref(), &issue).await
                })
                .await;
            let _ = cx.update_window(window_handle, |_, window, app| {
                let _ = this.update(app, |panel, cx| {
                    if !attempt.is_current(panel) {
                        return;
                    }
                    panel.probe_running = false;
                    match result {
                        Ok(()) => panel.run_connection_probe(true, window, cx),
                        Err(error) => {
                            let message = crate::locale::text(
                                "Could not verify the stored host fingerprint. The connection test stopped.",
                            );
                            panel.probe_error = Some(format!("{message} {}", localized_error(&error)));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn reset_connection_probe(&mut self) {
        self.probe_request.cancel();
        self.probe_running = false;
        self.probe_cancelled = false;
        self.probe_outcome = None;
        self.probe_error = None;
        let cleared_validation_issue = self
            .editor
            .as_mut()
            .is_some_and(|editor| editor.validation_issue.take().is_some());
        if cleared_validation_issue {
            self.status = None;
        }
    }

    fn set_editor_validation_error(
        &mut self,
        error: &AppError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = localized_error(error);
        let issue = HostEditorValidationIssue::from_error(error, message.clone());
        if let Some(editor) = self.editor.as_mut() {
            if let Some(issue) = &issue {
                // A stale or cross-protocol error must remain visible in the summary instead of
                // selecting a section that the current protocol cannot render.
                editor.section = HostEditorSection::normalize(editor.protocol, issue.section);
            }
            editor.validation_issue = issue.clone();
        }
        self.status = issue.is_none().then_some(message);
        if issue.is_some() {
            self.focus_editor_validation(window, cx);
        }
        cx.notify();
    }

    pub(super) fn focus_editor_validation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let Some(issue) = editor.validation_issue.as_ref() else {
            return;
        };
        let focus = editor_validation_focus_handle(editor, issue.field, cx);
        let anchor = editor.validation_anchor.clone();
        let protocol = editor.protocol;
        let editor_name_id = editor.inputs.name.entity_id();
        let issue = issue.clone();
        let panel_entity = cx.entity().clone();
        window.on_next_frame(move |window, cx| {
            panel_entity.update(cx, |panel, cx| {
                if panel.pending_editor_discard || panel.presentation.shows_group_editor() {
                    return;
                }
                let Some(editor) = panel.editor.as_ref() else {
                    return;
                };
                if editor.inputs.name.entity_id() != editor_name_id
                    || editor.protocol != protocol
                    || editor.validation_issue.as_ref() != Some(&issue)
                {
                    return;
                }
                anchor.scroll_to(window, cx);
                if let Some(focus) = focus {
                    window.focus(&focus, cx);
                }
            });
        });
    }

    pub(super) fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if self.refuse_conflict_reload_mutation(cx) {
            return;
        }
        if self.local_hosts.saving || self.local_hosts.save_outcome_unknown {
            self.status = Some(crate::locale::text(
                "A local host save is active or unresolved, so a remote host cannot be saved yet.",
            ).to_string());
            cx.notify();
            return;
        }
        if self.save_outcome_unknown {
            self.status = Some(crate::locale::text(
                "The previous save outcome is still unknown. Read back the original host ID; retry is available only after the pre-save state is confirmed.",
            ).to_string());
            cx.notify();
            return;
        }
        if self.probe_running {
            self.status = Some(
                crate::locale::text(
                    "A connection test is still running. Cancel it or wait for its result first.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is in read-only recovery mode; host changes are disabled.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let mut draft = match editor.to_draft(&self.groups, cx) {
            Ok(draft) => draft,
            Err(error) => {
                self.set_editor_validation_error(&error, window, cx);
                cx.notify();
                return;
            }
        };
        if draft.id.is_none() {
            let host_id = self.pending_new_host_id.get_or_insert_with(HostId::new);
            draft.id = Some(host_id.clone());
        }
        let changes = editor.credential_changes(cx);
        if let Some(message) = host_authentication_save_issue(&draft, &changes) {
            self.set_editor_validation_error(&AppError::invalid(message), window, cx);
            cx.notify();
            return;
        }
        let revision = editor.original.as_ref().map(|host| host.revision.clone());
        let recovery = PendingHostSaveRecovery {
            host_id: draft
                .id
                .clone()
                .expect("remote host save always has a preallocated stable ID"),
            candidate: draft.clone(),
            baseline_revision: revision.clone(),
            credential_changes: host_credential_recovery_actions(&changes),
            credential_cleanup: None,
        };
        let executor = self.executor.clone();
        let hosts = self.hosts.clone();
        self.reset_connection_probe();
        self.saving = true;
        self.host_save_readback = None;
        self.host_save_readback_in_progress = false;
        self.status = Some(crate::locale::text("Saving host configuration securely…").to_string());
        cx.spawn(async move |this, cx| {
            let recovery = recovery.clone();
            let result = executor
                .run(move |cancel| async move {
                    hosts
                        .save_host_with_credentials_recoverable(draft, revision, changes, cancel)
                        .await
                })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_save(result, recovery, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_save(
        &mut self,
        result: Result<RecoverableHostSaveOutcome, AppError>,
        mut recovery: PendingHostSaveRecovery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        let result = match result {
            Ok(RecoverableHostSaveOutcome::Saved(receipt)) => Ok(*receipt),
            Ok(RecoverableHostSaveOutcome::OutcomeUnknown {
                error,
                recovery: cleanup,
            }) => {
                recovery.credential_cleanup = Some(cleanup);
                Err(error)
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(receipt) => {
                let saved_host = receipt.host.clone();
                self.selected_host = Some(receipt.host.id.clone());
                self.save_outcome_unknown = false;
                self.pending_host_save_recovery = None;
                self.host_save_readback = None;
                self.host_save_readback_in_progress = false;
                self.host_save_readback_generation =
                    self.host_save_readback_generation.wrapping_add(1);
                self.pending_new_host_id = None;
                let success_status = match receipt.cleanup {
                    dustterm_application::connections::management::CredentialCleanupStatus::Complete => crate::locale::text("Host and credentials saved.").to_string(),
                    dustterm_application::connections::management::CredentialCleanupStatus::Deferred { remaining } => crate::locale::text(format!("Host saved; {} old credentials still need secure cleanup.", remaining)).to_string(),
                };
                self.host_snapshot_generation
                    .invalidate_after_confirmed_save();
                upsert_saved_host_row(&mut self.rows, saved_host.clone());
                cx.emit(saved_selection_event(SavedSelectionTarget::Host(
                    saved_host.id.clone(),
                )));
                if let Some(event) = sftp_host_creation_saved_event(
                    self.sftp_host_creation_flow_id.take(),
                    saved_host.id.clone(),
                    saved_host.protocol,
                    saved_host.sftp_options.enabled,
                ) {
                    cx.emit(event);
                }
                self.close_unified_editor(window, cx);
                self.status = Some(success_status);
                self.reload(cx);
            }
            Err(error) => {
                let unknown = error.public_code() == PublicErrorCode::OutcomeUnknown;
                self.save_outcome_unknown = unknown;
                if unknown {
                    self.pending_host_save_recovery = Some(recovery);
                    self.host_save_readback = None;
                    self.host_save_readback_in_progress = false;
                    self.host_save_readback_generation =
                        self.host_save_readback_generation.wrapping_add(1);
                } else {
                    self.pending_host_save_recovery = None;
                    self.host_save_readback = None;
                    self.host_save_readback_in_progress = false;
                }
                if error.public_code() == PublicErrorCode::Conflict {
                    self.external_conflict = true;
                }
                if unknown {
                    self.status = Some(crate::locale::text("The save outcome is unknown. The draft and credentials are preserved. Read back this host explicitly; ordinary refresh will not clear the gate or retry the save.").to_string());
                } else if error.public_code() == PublicErrorCode::Invalid {
                    self.set_editor_validation_error(&error, window, cx);
                } else {
                    self.status = Some(localized_error(&error));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn review_unknown_host_save(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.save_outcome_unknown || self.host_save_readback_in_progress {
            return;
        }
        let Some(recovery) = self.pending_host_save_recovery.as_ref() else {
            self.status = Some(crate::locale::text(
                "The original save target is unavailable. Its outcome remains unknown; do not retry.",
            ).to_string());
            cx.notify();
            return;
        };
        let host_id = recovery.host_id.clone();
        let request_host_id = host_id.clone();
        let generation = self.host_save_readback_generation.wrapping_add(1);
        self.host_save_readback_generation = generation;
        self.host_save_readback_in_progress = true;
        self.host_save_readback = None;
        self.status = Some(
            crate::locale::text("Reading the current configuration by the original host ID…")
                .to_string(),
        );
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { hosts.load_host(&request_host_id).await })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_unknown_host_save_readback(generation, host_id, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn unknown_host_save_review_in_progress(&self) -> bool {
        self.save_outcome_unknown && self.host_save_readback_in_progress
    }

    pub(super) fn unknown_host_save_readback_available(&self) -> bool {
        let Some(recovery) = self.pending_host_save_recovery.as_ref() else {
            return false;
        };
        self.save_outcome_unknown
            && !self.host_save_readback_in_progress
            && self.host_save_readback.as_ref().is_some_and(|readback| {
                readback.generation == self.host_save_readback_generation
                    && readback.host_id == recovery.host_id
                    && readback.decision == HostSaveReadbackDecision::RequiresAdoption
            })
    }

    pub(super) fn unknown_host_save_readback_summary(&self) -> Option<HostSaveReadbackSummary> {
        if !self.unknown_host_save_readback_available() {
            return None;
        }
        let recovery = self.pending_host_save_recovery.as_ref()?;
        let readback = self.host_save_readback.as_ref()?;
        host_save_readback_summary(
            readback,
            self.host_save_readback_generation,
            &recovery.host_id,
        )
    }

    pub(super) fn use_host_save_readback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.unknown_host_save_readback_available() {
            return;
        }
        let Some(readback) = self.host_save_readback.take() else {
            return;
        };
        let host_id = readback.host_id.clone();
        self.host_snapshot_generation
            .invalidate_after_authoritative_readback();
        let status = if let Some(host) = readback.host {
            self.selected_host = Some(host.id.clone());
            upsert_saved_host_row(&mut self.rows, host.clone());
            cx.emit(saved_selection_event(SavedSelectionTarget::Host(
                host.id.clone(),
            )));
            if let Some(event) = sftp_host_creation_saved_event(
                self.sftp_host_creation_flow_id.take(),
                host.id.clone(),
                host.protocol,
                host.sftp_options.enabled,
            ) {
                cx.emit(event);
            }
            crate::locale::text(
                "The explicitly read-back host configuration was adopted. The old draft and unconfirmed secrets were discarded.",
            ).to_string()
        } else {
            self.rows.retain(|host| host.id != host_id);
            if self.selected_host.as_ref() == Some(&host_id) {
                self.selected_host = None;
            }
            self.cancel_sftp_host_creation_intent(cx);
            crate::locale::text(
                "Readback confirms this host ID is currently absent. The old draft was discarded.",
            )
            .to_string()
        };
        self.save_outcome_unknown = false;
        self.pending_host_save_recovery = None;
        self.host_save_readback = None;
        self.host_save_readback_in_progress = false;
        self.host_save_readback_generation = self.host_save_readback_generation.wrapping_add(1);
        self.pending_new_host_id = None;
        self.external_conflict = false;
        self.close_unified_editor(window, cx);
        self.status_after_reload = Some(status);
        self.reload(cx);
    }

    fn finish_unknown_host_credential_cleanup(
        &mut self,
        generation: u64,
        host_id: HostId,
        host: Option<ManagedHost>,
        result: Result<CredentialCleanupStatus, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !host_save_readback_matches_pending(
            generation,
            self.host_save_readback_generation,
            self.save_outcome_unknown,
            self.pending_host_save_recovery.as_ref(),
            &host_id,
        ) {
            return;
        }
        self.host_save_readback_in_progress = false;
        match result {
            Ok(CredentialCleanupStatus::Complete) => {
                if let Some(recovery) = self.pending_host_save_recovery.as_mut() {
                    recovery.credential_cleanup = None;
                }
                self.finish_unknown_host_save_readback(generation, host_id, Ok(host), window, cx);
                return;
            }
            Ok(CredentialCleanupStatus::Deferred { remaining }) => {
                self.status = Some(crate::locale::text(
                    format!("Configuration was read back, but {remaining} credentials still require safe cleanup. The gate remains; retry readback."),
                ).to_string());
            }
            Err(error) => {
                self.status = Some(crate::locale::text(
                    format!("Configuration was read back, but credential recovery failed. The gate remains; resolve the issue and retry: {}", localized_error(&error)),
                ).to_string());
            }
        }
        self.host_save_readback = None;
        cx.notify();
    }

    fn finish_unknown_host_save_readback(
        &mut self,
        generation: u64,
        host_id: HostId,
        result: Result<Option<ManagedHost>, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_current = host_save_readback_matches_pending(
            generation,
            self.host_save_readback_generation,
            self.save_outcome_unknown,
            self.pending_host_save_recovery.as_ref(),
            &host_id,
        );
        if !is_current {
            return;
        }
        self.host_save_readback_in_progress = false;
        match result {
            Ok(host) => {
                if let Some(token) = self
                    .pending_host_save_recovery
                    .as_ref()
                    .and_then(|recovery| recovery.credential_cleanup.clone())
                {
                    self.host_save_readback_in_progress = true;
                    self.status = Some(crate::locale::text(
                        "Configuration was read back. Checking references and safely cleaning unused credentials from this save…",
                    ).to_string());
                    let hosts = self.hosts.clone();
                    let executor = self.executor.clone();
                    cx.spawn(async move |this, cx| {
                        let result =
                            executor
                                .run(move |_| async move {
                                    hosts.recover_unknown_host_save(&token).await
                                })
                                .await;
                        let _ = this.update_in(cx, |panel, window, cx| {
                            panel.finish_unknown_host_credential_cleanup(
                                generation, host_id, host, result, window, cx,
                            );
                        });
                    })
                    .detach();
                    cx.notify();
                    return;
                }
                let decision = self
                    .pending_host_save_recovery
                    .as_ref()
                    .map(|recovery| host_save_readback_decision(recovery, host.as_ref()))
                    .unwrap_or(HostSaveReadbackDecision::RequiresAdoption);
                self.host_snapshot_generation
                    .invalidate_after_authoritative_readback();
                match decision {
                    HostSaveReadbackDecision::ConfirmedUnsubmitted => {
                        if let Some(host) = host {
                            upsert_saved_host_row(&mut self.rows, host);
                        } else {
                            self.rows.retain(|candidate| candidate.id != host_id);
                        }
                        let retry_id = self
                            .pending_host_save_recovery
                            .as_ref()
                            .filter(|recovery| recovery.baseline_revision.is_none())
                            .map(|recovery| recovery.host_id.clone());
                        self.save_outcome_unknown = false;
                        self.pending_host_save_recovery = None;
                        self.host_save_readback = None;
                        self.pending_new_host_id = retry_id;
                        self.status = Some(crate::locale::text(
                            "Readback confirms the current configuration is still at its pre-save state. The draft is preserved and may now be explicitly retried.",
                        ).to_string());
                    }
                    HostSaveReadbackDecision::ConfirmedCommitted => {
                        let Some(host) = host else {
                            return;
                        };
                        self.selected_host = Some(host.id.clone());
                        upsert_saved_host_row(&mut self.rows, host.clone());
                        cx.emit(saved_selection_event(SavedSelectionTarget::Host(
                            host.id.clone(),
                        )));
                        if let Some(event) = sftp_host_creation_saved_event(
                            self.sftp_host_creation_flow_id.take(),
                            host.id.clone(),
                            host.protocol,
                            host.sftp_options.enabled,
                        ) {
                            cx.emit(event);
                        }
                        self.save_outcome_unknown = false;
                        self.pending_host_save_recovery = None;
                        self.host_save_readback = None;
                        self.pending_new_host_id = None;
                        self.close_unified_editor(window, cx);
                        self.status_after_reload = Some(crate::locale::text(
                            "Targeted readback confirms the host configuration was saved. This review covers configuration and credential-reference state only.",
                        ).to_string());
                        self.reload(cx);
                    }
                    HostSaveReadbackDecision::RequiresAdoption => {
                        self.host_save_readback = Some(HostSaveReadback {
                            generation,
                            host_id,
                            host,
                            decision,
                        });
                        self.status = Some(crate::locale::text(
                            "Readback differs from the pre-save state or contains credential changes that cannot be attributed to this save. The gate remains; review the snapshot and explicitly adopt it to continue.",
                        ).to_string());
                    }
                }
            }
            Err(error) => {
                self.host_save_readback = None;
                self.status = Some(crate::locale::text(
                    format!("Targeted readback failed; the save outcome remains unknown and the gate stays active. Resolve configuration recovery, then retry readback: {}", localized_error(&error)),
                ).to_string());
            }
        }
        cx.notify();
    }

    pub(super) fn create_group(&mut self, cx: &mut Context<Self>) {
        if !self.presentation.shows_group_editor() {
            return;
        }
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is in read-only recovery mode; groups cannot be created.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self.configuration_mutation_busy {
            return;
        }
        if self.group_save_reconciliation.is_some() {
            self.status = Some(crate::locale::text(
                "Review the previous group save outcome first. No automatic retry will be made.",
            ).to_string());
            cx.notify();
            return;
        }
        let name = self
            .group_name_input
            .update(cx, |input, _| input.value().to_string());
        if name.trim().is_empty() {
            self.status = Some(crate::locale::text("Enter a group name first.").to_string());
            cx.notify();
            return;
        }
        let editing_group_id = self.editing_group_id.clone();
        let submitted_name = name.clone();
        let saved_group_id = editing_group_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let existing_group = editing_group_id
            .as_ref()
            .and_then(|id| self.groups.iter().find(|group| &group.id == id));
        if editing_group_id.is_some() && existing_group.is_none() {
            self.status = Some(
                crate::locale::text("The group no longer exists. Refresh and try again.")
                    .to_string(),
            );
            self.reload(cx);
            return;
        }
        let draft = HostGroupDraft {
            id: Some(saved_group_id.clone()),
            name,
            icon: self.group_icon(cx),
            sort_order: existing_group.map_or_else(
                || {
                    self.groups
                        .iter()
                        .map(|group| group.sort_order)
                        .max()
                        .unwrap_or(-1)
                        + 1
                },
                |group| group.sort_order,
            ),
        };
        let expected = self.group_revision.clone();
        if editing_group_id.is_some() && expected.is_none() {
            self.status = Some(
                crate::locale::text("The group revision is not ready. Refresh and try again.")
                    .to_string(),
            );
            self.reload(cx);
            return;
        }
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        self.configuration_mutation_busy = true;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { hosts.save_group(draft, expected).await })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                    panel.configuration_mutation_busy = false;
                    let current_name = panel
                        .group_name_input
                        .update(cx, |input, _| input.value().to_string());
                    let finish_group_editor = Self::should_finish_group_editor(
                        result.is_ok(),
                        panel.presentation.shows_group_editor(),
                        editing_group_id.as_deref(),
                        panel.editing_group_id.as_deref(),
                        submitted_name.as_str(),
                        current_name.as_str(),
                    );
                    match result {
                        Ok(snapshot) => {
                            panel.groups = snapshot.groups;
                            panel.group_revision = snapshot.revision;
                            if finish_group_editor {
                                panel.group_save_reconciliation = None;
                                panel.editing_group_id = None;
                                if let Some(inline_return) = panel.group_editor_return.take() {
                                    let created_group_id = panel
                                        .groups
                                        .iter()
                                        .find(|group| group.id == saved_group_id)
                                        .map(|group| group.id.clone());
                                    if let Some(group_id) = created_group_id {
                                        panel.presentation.finish_group_editor();
                                        panel.last_selected_group = Some(group_id.clone());
                                        match inline_return.editor_kind {
                                            ConnectionsEditorKind::Remote => {
                                                if let Some(editor) = panel.editor.as_mut() {
                                                    editor.select_group_after_inline_create(
                                                        &panel.groups,
                                                        group_id,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }
                                            ConnectionsEditorKind::Local => {
                                                panel.select_local_host_group_after_inline_create(
                                                    group_id,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        }
                                    } else {
                                        panel.group_editor_return = Some(inline_return);
                                        panel.status = Some(crate::locale::text(
                                            "The group save was confirmed, but its matching group was absent from the receipt. Reload and reconcile.",
                                        ).to_string());
                                    }
                                } else {
                                    panel.presentation.finish_group_editor();
                                    cx.emit(ConnectionsEvent::GroupRenameSaved);
                                }
                            }
                            if panel.status.is_none() || panel.group_editor_return.is_none() {
                                panel.status = Some(
                                    crate::locale::text("Host group saved.")
                                        .to_string(),
                                );
                            }
                            cx.notify();
                        }
                        Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                            panel.group_save_reconciliation =
                                Some(GroupSaveReconciliation::NeedsReadback);
                            panel.status_after_reload = None;
                            panel.presentation.show_group_editor();
                            panel.status = Some(crate::locale::text(
                                "The group save outcome is unknown. Review the current group configuration first. The draft is preserved and will not be retried automatically.",
                            ).to_string());
                            cx.notify();
                        }
                        Err(error) => {
                            panel.status = Some(localized_error(&error));
                            cx.notify();
                        }
                    }
            });
        })
        .detach();
        self.status = Some(crate::locale::text("Saving host group…").to_string());
        cx.notify();
    }

    fn should_finish_group_editor(
        save_succeeded: bool,
        group_editor_active: bool,
        saved_group_id: Option<&str>,
        current_group_id: Option<&str>,
        submitted_name: &str,
        current_name: &str,
    ) -> bool {
        save_succeeded
            && group_editor_active
            && saved_group_id == current_group_id
            && submitted_name == current_name
    }

    pub(super) fn set_protocol(
        &mut self,
        protocol: RemoteProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_conflict_reload_mutation(cx) {
            return;
        }
        self.active_editor_kind = Some(ConnectionsEditorKind::Remote);
        if self.editor_protocol_locked() {
            self.status = Some(crate::locale::text(
                "A saved host's protocol is fixed. Edit its connection fields under the original protocol.",
            ).to_string());
            cx.notify();
            return;
        }
        let was_serial = self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.protocol == RemoteProtocol::Serial);
        let mut changed = false;
        if let Some(editor) = self.editor.as_mut() {
            changed = editor.switch_new_protocol(protocol, window, cx);
            if changed {
                editor.refresh_locale(window, cx);
            }
        }
        if changed {
            self.invalidate_host_file_picker();
            self.status = None;
            self.focus_editor_primary_input(window, cx);
            cx.notify();
        }
        if !changed
            && self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.protocol == protocol)
        {
            return;
        }
        self.reset_connection_probe();
        if was_serial && protocol != RemoteProtocol::Serial {
            self.cancel_serial_port_scan();
            self.serial_ports.clear();
            self.serial_ports_loaded = false;
            self.serial_ports_issue = None;
        } else if protocol == RemoteProtocol::Serial {
            self.refresh_serial_ports(cx);
        }
    }

    pub(super) fn activate_local_host_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_conflict_reload_mutation(cx) {
            return;
        }
        self.invalidate_host_file_picker();
        self.reset_connection_probe();
        if self.local_hosts.editor.is_some() {
            let returning_to_local = self.active_editor_kind != Some(ConnectionsEditorKind::Local);
            self.active_editor_kind = Some(ConnectionsEditorKind::Local);
            if returning_to_local {
                if let Some(editor) = self.local_hosts.editor.as_ref() {
                    editor.scroll_handle.set_offset(Default::default());
                }
                self.resume_local_host_default_target(cx);
                self.resume_local_shell_discovery(cx);
                self.focus_editor_primary_input(window, cx);
            }
            cx.notify();
        } else {
            let selected_group = self
                .editor
                .as_ref()
                .and_then(|editor| editor.selected_group.clone());
            self.begin_create_local_host(selected_group, window, cx);
            self.focus_editor_primary_input(window, cx);
        }
    }

    pub(super) fn activate_remote_protocol(
        &mut self,
        protocol: RemoteProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_conflict_reload_mutation(cx) {
            return;
        }
        let returning_to_remote =
            self.active_editor_kind != Some(ConnectionsEditorKind::Remote);
        let pending_local_defaults = self.local_hosts.default_target_request.take();
        self.cancel_local_host_background_requests();
        self.invalidate_host_file_picker();
        if self.editor.is_none() {
            self.create_host(window, cx);
        }
        self.local_hosts.default_target_request = pending_local_defaults;
        self.active_editor_kind = Some(ConnectionsEditorKind::Remote);
        self.set_protocol(protocol, window, cx);
        if returning_to_remote {
            if let Some(editor) = self.editor.as_ref() {
                editor.scroll_handle.set_offset(Default::default());
            }
            self.focus_editor_primary_input(window, cx);
        }
        cx.notify();
    }

    pub(super) fn select_editor_section(
        &mut self,
        section: HostEditorSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.editor.as_mut() {
            let section = HostEditorSection::normalize(editor.protocol, section);
            if editor.section == section {
                return;
            }
            editor.scroll_handle.set_offset(Default::default());
            editor.section = section;
            self.focus_editor_primary_input(window, cx);
            cx.notify();
        }
    }

    pub(super) fn set_authentication_mode(
        &mut self,
        mode: HostAuthenticationMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.editor.as_mut() {
            if editor.authentication_mode == mode {
                return;
            }
            editor.authentication_mode = mode;
            let focus = match mode {
                HostAuthenticationMode::Password => editor.inputs.secret.read(cx).focus_handle(cx),
                HostAuthenticationMode::PrivateKey => editor.private_key_focus_handle(cx),
                HostAuthenticationMode::Agent | HostAuthenticationMode::NoAuth => {
                    self.editor_fields_focus.clone()
                }
            };
            window.focus(&focus, cx);
            cx.notify();
        }
        self.reset_connection_probe();
    }

    pub(super) fn select_editor_group(&mut self, group_id: Option<String>, cx: &mut Context<Self>) {
        self.last_selected_group = group_id
            .clone()
            .filter(|id| self.groups.iter().any(|group| &group.id == id));
        if let Some(editor) = self.editor.as_mut() {
            editor.selected_group = group_id;
            cx.notify();
        }
        self.reset_connection_probe();
    }

    pub(super) fn select_editor_icon(&mut self, icon: Option<String>, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.icon = icon;
            cx.notify();
        }
    }

    pub(super) fn host_editor_fields_disabled(&self) -> bool {
        self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
            || self.saving
            || self.conflicted_host_editor_reload_in_progress()
            || self.save_outcome_unknown
    }

    pub(super) fn emit_action(&mut self, action: PendingAction, cx: &mut Context<Self>) {
        match action {
            PendingAction::Terminal {
                host_id,
                target,
                intent_id,
            } => cx.emit(ConnectionsEvent::ConnectRequested {
                host_id,
                target,
                intent_id,
            }),
            PendingAction::Sftp {
                endpoint,
                request_id,
            } => {
                let initial_local_directory = endpoint
                    .host_id()
                    .and_then(|host_id| self.rows.iter().find(|host| &host.id == host_id))
                    .and_then(|host| host.sftp_options.local_start_directory.clone());
                cx.emit(ConnectionsEvent::OpenSftpRequested {
                    request_id,
                    endpoint,
                    initial_local_directory,
                })
            }
            PendingAction::SftpSelection {
                endpoint,
                request_id,
            } => {
                if self.sftp_selection_request_id.as_deref() != Some(request_id.as_str()) {
                    return;
                }
                self.sftp_selection_request_id = None;
                let initial_local_directory = endpoint
                    .host_id()
                    .and_then(|host_id| self.rows.iter().find(|host| &host.id == host_id))
                    .and_then(|host| host.sftp_options.local_start_directory.clone());
                cx.emit(ConnectionsEvent::SftpSelectionReady {
                    request_id,
                    endpoint,
                    initial_local_directory,
                });
            }
            PendingAction::SftpTransferTab {
                request_id,
                endpoint,
                title,
            } => {
                let initial_local_directory = endpoint
                    .host_id()
                    .and_then(|host_id| self.rows.iter().find(|host| &host.id == host_id))
                    .and_then(|host| host.sftp_options.local_start_directory.clone());
                cx.emit(ConnectionsEvent::CreateSftpTransferTabRequested {
                    request_id,
                    endpoint,
                    title,
                    initial_local_directory,
                })
            }
        }
        cx.notify();
    }
}

impl ConnectionsPanel {
    pub(super) fn host_deletion_confirmation_visible(&self) -> bool {
        self.pending_host_deletion
            .as_ref()
            .is_some_and(|pending| self.rows.iter().any(|host| host.id == pending.host_id))
    }

    pub(super) fn group_deletion_confirmation_visible(&self) -> bool {
        self.pending_group_deletion
            .as_ref()
            .is_some_and(|pending| self.groups.iter().any(|group| group.id == pending.group_id))
    }

    /// Shown above every page, so the question stays visible after changing the page.
    pub(crate) fn root_confirmation_active(&self) -> bool {
        self.host_deletion_confirmation_visible()
            || self.group_deletion_confirmation_visible()
            || self.local_hosts.pending_delete.is_some()
    }

    /// Escape cancels the question; a deletion in progress keeps it.
    pub(crate) fn cancel_root_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.has_pending_deletion_confirmation() {
            self.cancel_pending_deletion_confirmation(cx);
        }
    }
}

impl PendingAction {
    fn sftp_started_event(&self) -> Option<ConnectionsEvent> {
        match self {
            Self::Sftp { request_id, .. } => Some(ConnectionsEvent::SftpOpenStarted {
                request_id: request_id.clone(),
            }),
            Self::SftpTransferTab { request_id, .. } => {
                Some(ConnectionsEvent::SftpTransferTabOpenStarted {
                    request_id: request_id.clone(),
                })
            }
            _ => None,
        }
    }
}

impl Drop for ConnectionsPanel {
    fn drop(&mut self) {
        self.configuration_watch_cancellation.cancel();
        self.connection_request.cancel();
        self.probe_request.cancel();
        self.serial_port_scan_cancellation.cancel();
    }
}

fn localized_authentication_methods(methods: &[String]) -> String {
    methods
        .iter()
        .map(|method| match method.as_str() {
            "none" => crate::locale::text("No authentication (none)").to_string(),
            "password" => crate::locale::text("Password (password)").to_string(),
            "publickey" => crate::locale::text("Public key (publickey)").to_string(),
            "hostbased" => crate::locale::text("Host-based (hostbased)").to_string(),
            "keyboard-interactive" => {
                crate::locale::text("Keyboard-interactive (keyboard-interactive)").to_string()
            }
            "gssapi-with-mic" => crate::locale::text("GSSAPI (gssapi-with-mic)").to_string(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn localized_error(error: &AppError) -> String {
    if error.public_code() == PublicErrorCode::AuthenticationFailed
        && let Some(detail) = error.authentication_failure_detail()
    {
        match detail.reason {
            dustterm_application::AuthenticationFailureReason::AdditionalAuthenticationRequired => {
                return if detail.remaining_methods.is_empty() {
                    crate::locale::text(
                        "The server did not complete sign-in and still requires additional authentication. This authentication method cannot continue.",
                    )
                    .to_string()
                } else {
                    let methods = localized_authentication_methods(&detail.remaining_methods);
                    crate::locale::text(
                        format!("The server did not complete sign-in and still requires additional authentication ({methods}). This authentication method cannot continue."),
                    )
                    .to_string()
                };
            }
            dustterm_application::AuthenticationFailureReason::NoAuthRejected => {
                return if detail.remaining_methods.is_empty() {
                    crate::locale::text(
                        "No-credential sign-in did not succeed, and no usable follow-up authentication methods were obtained. Check the server's authentication configuration.",
                    )
                    .to_string()
                } else {
                    let methods = localized_authentication_methods(&detail.remaining_methods);
                    crate::locale::text(
                        format!("No-credential sign-in did not succeed. Authentication methods offered by the server: {methods}. Select a matching authentication method in the host settings."),
                    )
                    .to_string()
                };
            }
            dustterm_application::AuthenticationFailureReason::Rejected => {}
        }
    }
    if let Some(english) = match error.public_message() {
        "SSH known_hosts atomic commit failed" | "Writing SSH known_hosts failed" => {
            Some("Could not write to known_hosts.")
        }
        "The stored host fingerprint does not match; the connection did not continue" => {
            Some("The stored host fingerprint did not match the confirmed key.")
        }
        "SSH private-key file could not be read" => Some(
            "Couldn't read the private key file. Select a readable private key file and try again.",
        ),
        "SSH private-key encoding is invalid" | "SSH private key could not be decoded" => Some(
            "Couldn't open the SSH private key. Check that you selected a private key, then verify its format and passphrase.",
        ),
        _ if error.public_code() == PublicErrorCode::AuthenticationFailed => {
            Some("Authentication failed. Check the username and credentials, then try again.")
        }
        _ => None,
    } {
        return crate::locale::text(english).to_string();
    }
    let message = match error.public_message() {
        "SSH TCP connection failed" => "Cannot connect to the SSH host. Check the network, address and port, then retry.",
        message => message,
    };
    let english = match message {
        "Cannot connect to the SSH host. Check the network, address and port, then retry." => {
            "Cannot connect to the SSH host. Check the network, address and port, then retry."
        }
        "The host name must be 1 to 128 visible characters" => {
            "Host name must contain 1 to 128 visible characters"
        }
        "The host address is required, and network protocols need a non-zero port" => {
            "Host address is required and network protocols need a non-zero port"
        }
        "This protocol needs a valid username" => "This protocol requires a valid username",
        "The selected host group no longer exists; refresh and select again" => {
            "The selected host group no longer exists; refresh and choose again"
        }
        "The connection port must be 1 to 65535" => "Connection port must be between 1 and 65535",
        "Password authentication needs a new password or the saved vault credential." => {
            "Password authentication needs a new password or an existing vault credential"
        }
        "Private key authentication needs a key path or an existing private key credential." => {
            "Private-key authentication needs a key path or a saved private-key credential"
        }
        "The baud rate must be 300 to 4000000" => "Baud rate must be between 300 and 4000000",
        "The serial baud rate must be greater than zero" => "Serial baud rate must be greater than zero",
        "A serial connection needs complete serial parameters" => {
            "Serial connections require complete line settings"
        }
        "The serial endpoint must come from the device path and contain no network port or username" => {
            "Serial target must use a device path without a network port or username"
        }
        "The serial device path must be valid UTF-8" => "Serial device path must be valid UTF-8",
        "The serial device path cannot be empty" => "Serial device path is required",
        "SSH timeout must be 1 to 600 seconds" => "SSH timeout must be between 1 and 600 seconds",
        "SSH keepalive must be 0 to 600 seconds" => "SSH keepalive must be between 0 and 600 seconds",
        "SSH timeout and keepalive must be between 1 and 600 seconds" => {
            "SSH timeout and keepalive must be between 1 and 600 seconds"
        }
        "The SSH terminal type or default directory is invalid" => {
            "SSH terminal type or initial directory is invalid"
        }
        "SFTP host concurrency must be 1 to 8" => "SFTP host concurrency must be between 1 and 8",
        "The SFTP start directory or host concurrency is invalid" => {
            "SFTP start directory or host concurrency is invalid"
        }
        "Host tags cannot contain control characters" => "Host tags cannot contain control characters",
        "Invalid tag format; put a tag that contains a comma in double quotes and double any inner quotes" => {
            "Invalid tag quotes. Quote tags containing commas and double quotes inside each tag"
        }
        "Serial parameters belong in the serial settings, not in the host tags" => {
            "Serial line settings belong in serial options, not host tags"
        }
        "The host authentication mode does not match the credential fields" => {
            "Host authentication mode does not match its credential fields"
        }
        "This protocol does not accept saved connection credentials" => {
            "This protocol does not accept saved credentials"
        }
        "The private key path cannot contain control characters" => {
            "Private-key path cannot contain control characters"
        }
        "The username cannot be empty" => "Username cannot be empty",
        _ => match error.public_code() {
            PublicErrorCode::Invalid => "The connection details are invalid",
            PublicErrorCode::NotFound => "The requested host or group was not found",
            PublicErrorCode::Unsupported | PublicErrorCode::CapabilityNotSupported => {
                "This connection does not support the requested operation"
            }
            PublicErrorCode::Conflict => {
                "Configuration changed; review the latest revision and retry"
            }
            PublicErrorCode::Cancelled => "The operation was cancelled",
            PublicErrorCode::Infrastructure => "The connection operation failed",
            PublicErrorCode::OutcomeUnknown => {
                "The save outcome is unknown; refresh before retrying"
            }
            PublicErrorCode::AuthenticationFailed => "Connection authentication failed",
            PublicErrorCode::Timeout => "The operation timed out",
            PublicErrorCode::RemoteExit => "The remote command exited",
            PublicErrorCode::ConfigurationCorrupt => {
                "Configuration is damaged and requires recovery"
            }
        },
    };
    crate::locale::text(english).to_string()
}

fn host_configuration_changed(paths: &[String], full_rescan_required: bool) -> bool {
    full_rescan_required
        || paths.iter().any(|path| {
            let path = path.replace('\\', "/");
            path == "hosts/groups.toml" || (path.starts_with("hosts/") && path.ends_with(".toml"))
        })
}

fn profile_configuration_changed(paths: &[String], full_rescan_required: bool) -> bool {
    full_rescan_required
        || paths.iter().any(|path| {
            let path = path.replace('\\', "/");
            path.starts_with("profiles/") && path.ends_with(".toml")
        })
}

fn group_cascade_deletion_notice(receipt: &HostGroupCascadeDeletionReceipt) -> String {
    if receipt.deleted_hosts == 0 {
        return crate::locale::text("Group deleted.").to_string();
    }
    let deleted = receipt.deleted_hosts;
    match receipt.credential_cleanup {
        CredentialCleanupStatus::Complete => crate::locale::text(
            if deleted == 1 {
                "Group and 1 host were deleted.".to_owned()
            } else {
                format!("Group and {deleted} hosts were deleted.")
            },
        )
        .to_string(),
        CredentialCleanupStatus::Deferred { remaining } => crate::locale::text(
            if deleted == 1 {
                format!(
                    "Group and 1 host were deleted; {remaining} credential references remain in use or could not be confirmed as cleaned."
                )
            } else {
                format!(
                    "Group and {deleted} hosts were deleted; {remaining} credential references remain in use or could not be confirmed as cleaned."
                )
            },
        )
        .to_string(),
    }
}

fn host_deletion_notice(receipt: HostDeletionReceipt) -> String {
    match receipt.credential_cleanup {
        CredentialCleanupStatus::Complete => crate::locale::text(
            "Host configuration was deleted and unreferenced credentials were cleaned up.",
        )
        .to_string(),
        CredentialCleanupStatus::Deferred { remaining } => crate::locale::text(
            format!(
                "Host configuration was deleted; {} credential references remain in use or could not be confirmed as cleaned. Do not repeat the host deletion.",
                remaining
            ),
        )
        .to_string(),
    }
}

pub(super) fn host_rows_contain_protocol<'a>(
    rows: impl IntoIterator<Item = (&'a HostId, RemoteProtocol)>,
    host_id: &HostId,
    expected_protocol: RemoteProtocol,
) -> bool {
    rows.into_iter()
        .any(|(row_id, protocol)| row_id == host_id && protocol == expected_protocol)
}

pub(super) fn unified_editor_requires_discard(
    remote_dirty: bool,
    local_dirty: bool,
    remote_outcome_unknown: bool,
) -> bool {
    remote_dirty || local_dirty || remote_outcome_unknown
}

pub(super) fn should_continue_local_host_action_after_discard(
    local_editor_active: bool,
    pending_local_action: bool,
) -> bool {
    local_editor_active && pending_local_action
}

pub(super) fn host_sftp_capable(protocol: RemoteProtocol, enabled: bool) -> bool {
    dustterm_application::connections::management::HostSftpOptions::enabled_for(protocol, enabled)
}

pub(super) fn sftp_host_creation_saved_event(
    request_id: Option<String>,
    host_id: HostId,
    protocol: RemoteProtocol,
    sftp_enabled: bool,
) -> Option<ConnectionsEvent> {
    Some(ConnectionsEvent::SftpHostCreationSaved {
        request_id: request_id?,
        host_id,
        can_open_sftp: host_sftp_capable(protocol, sftp_enabled),
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/connections_watch.rs"]
mod connections_watch_tests;

#[cfg(test)]
#[path = "../../../tests/unit/connections_preflight.rs"]
mod connections_preflight_tests;

#[cfg(test)]
#[path = "../../../tests/unit/connections_guardrails.rs"]
mod connections_guardrails_tests;

#[cfg(test)]
#[path = "../../../tests/unit/connections_panel.rs"]
mod connections_panel_tests;

#[cfg(test)]
#[path = "../../../tests/unit/connections_editor_dirty.rs"]
pub(super) mod connections_editor_dirty_tests;

#[cfg(test)]
#[path = "../../../tests/unit/connections_ssh_security.rs"]
mod connections_ssh_security_tests;

#[cfg(test)]
#[path = "../../../tests/unit/connections_probe_host_key.rs"]
mod connections_probe_host_key_tests;
