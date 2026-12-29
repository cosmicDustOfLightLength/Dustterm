
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        ConnectionIntent, RemoteConnectionLease, RemoteConnectionService,
        management::{
            HostDocumentRevision, HostDraft, HostGroupDeletionReceipt, HostGroupDraft,
            HostGroupSnapshot, HostManagementRepository, HostManagementService, ManagedHost,
        },
    },
    operations::{
        CommandExecutionLimits, CommandExecutionResult, CommandExecutionTarget, CommandInvocation,
        ContainerStageCleanupCapability, ContainerStageCleanupRequest, OperationsCommandExecutor,
        OperationsCommandStream, OperationsService, PortForwardRuntime, PortForwardRuntimeHandle,
        ServerInfoCollector, ServerInfoTier,
    },
    preferences::{ProfileDraft, ProfileRepository, ProfileRevision, VersionedProfile},
    sessions::{
        CreateSessionRequest, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot,
        RenderSnapshotRequest, ScrollRequest, SessionDeadline, SessionFilter,
        SessionRuntimeMetadata, SessionService, SessionSubscription, ShellCommandOutcome,
        ShellCommandRequest, TerminalCommandContext, TerminalInputEvent, TerminalPalette,
        TerminalSearchRequest, TerminalSearchResult, TerminalSelection, UiCommandLineRequest,
        UiSessionBinding,
    },
};
use dustterm_domain::{
    identity::{HostId, SessionId},
    operations::{PortForwardConfig, ServerInfoSnapshot, ServerInfoTarget},
    preferences::{ConfigRevision, TerminalProfile},
    sessions::{SessionInfo, TerminalSize},
};
use tokio_util::sync::CancellationToken;

pub(super) use dustterm_application::connections::management::ManagedLocalHost;

pub(super) fn operations_service() -> Arc<OperationsService> {
    operations_service_with_commands(Arc::new(RejectingExecutor))
}

pub(super) fn operations_service_with_commands(
    commands: Arc<dyn OperationsCommandExecutor>,
) -> Arc<OperationsService> {
    let service = OperationsService::new(
        commands,
        Arc::new(UnusedSessions),
        Arc::new(NoRemote),
        Arc::new(NoProfiles),
        Arc::new(NoServerInfo),
        Arc::new(NoForwards),
    );
    Arc::new(service)
}

pub(super) fn operations_service_with_local_hosts(
    commands: Arc<dyn OperationsCommandExecutor>,
    local_hosts: Vec<ManagedLocalHost>,
) -> Arc<OperationsService> {
    let hosts = HostManagementService::new(Arc::new(MemoryLocalHosts { local_hosts }));
    let service = OperationsService::new(
        commands,
        Arc::new(UnusedSessions),
        Arc::new(NoRemote),
        Arc::new(NoProfiles),
        Arc::new(NoServerInfo),
        Arc::new(NoForwards),
    )
    .with_local_host_service(hosts);
    Arc::new(service)
}

struct MemoryLocalHosts {
    local_hosts: Vec<ManagedLocalHost>,
}

#[async_trait]
impl HostManagementRepository for MemoryLocalHosts {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        unavailable()
    }

    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        Ok(Vec::new())
    }

    async fn load_host(&self, _host_id: &HostId) -> AppResult<Option<ManagedHost>> {
        Ok(None)
    }

    async fn list_local_hosts(&self) -> AppResult<Vec<ManagedLocalHost>> {
        Ok(self.local_hosts.clone())
    }

    async fn load_local_host(&self, host_id: &HostId) -> AppResult<Option<ManagedLocalHost>> {
        Ok(self
            .local_hosts
            .iter()
            .find(|host| &host.id == host_id)
            .cloned())
    }

    async fn save_host(
        &self,
        _host_id: HostId,
        _draft: HostDraft,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        unavailable()
    }

    async fn delete_host(
        &self,
        _host_id: &HostId,
        _expected_revision: &ConfigRevision,
    ) -> AppResult<ManagedHost> {
        unavailable()
    }

    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        Ok(HostGroupSnapshot::default())
    }

    async fn save_group(
        &self,
        _draft: HostGroupDraft,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        unavailable()
    }

    async fn delete_group_and_reassign(
        &self,
        _group_id: String,
        _destination_group_id: Option<String>,
        _expected_group_revision: ConfigRevision,
        _expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        unavailable()
    }
}

pub(super) fn local_host_fixture(shell: &str, cwd: Option<&str>) -> ManagedLocalHost {
    ManagedLocalHost {
        icon: None,
        id: HostId::new(),
        group_id: None,
        name: "fixture local host".to_owned(),
        shell: shell.to_owned(),
        args: Vec::new(),
        cwd: cwd.map(str::to_owned),
        environment_ref: None,
        sort_order: 0,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        updated_at: "2026-01-01T00:00:00Z".to_owned(),
        revision: ConfigRevision::from_sha256("local-host-revision-1".to_owned()),
        migration_origin: None,
    }
}

#[derive(Clone)]
pub(super) struct TmuxCommandScript {
    state: Arc<Mutex<TmuxCommandState>>,
    release: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
}

struct TmuxCommandState {
    probe: TmuxProbeReply,
    probe_replies: VecDeque<TmuxProbeReply>,
    list_replies: VecDeque<TmuxListReply>,
    host_list_replies: HashMap<HostId, TmuxListReply>,
    host_list_sequences: HashMap<HostId, VecDeque<TmuxListReply>>,
    kill_reply: TmuxKillReply,
    detach_reply: TmuxKillReply,
    list_gate: Option<tokio::sync::oneshot::Receiver<()>>,
    list_waiting: bool,
    probe_calls: usize,
    list_calls: usize,
    kill_calls: usize,
    detach_calls: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TmuxProbeReply {
    Available,
    Unavailable,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TmuxListReply {
    Success,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TmuxKillReply {
    Killed,
    Error,
}

impl Default for TmuxCommandState {
    fn default() -> Self {
        Self {
            probe: TmuxProbeReply::Available,
            probe_replies: VecDeque::new(),
            list_replies: VecDeque::new(),
            host_list_replies: HashMap::new(),
            host_list_sequences: HashMap::new(),
            kill_reply: TmuxKillReply::Killed,
            detach_reply: TmuxKillReply::Killed,
            list_gate: None,
            list_waiting: false,
            probe_calls: 0,
            list_calls: 0,
            kill_calls: 0,
            detach_calls: 0,
        }
    }
}

impl TmuxCommandScript {
    pub(super) fn new(probe: TmuxProbeReply) -> Self {
        Self {
            state: Arc::new(Mutex::new(TmuxCommandState {
                probe,
                ..TmuxCommandState::default()
            })),
            release: Arc::new(Mutex::new(None)),
        }
    }

    pub(super) fn with_probe_replies(
        self,
        replies: impl IntoIterator<Item = TmuxProbeReply>,
    ) -> Self {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .probe_replies = replies.into_iter().collect();
        self
    }

    pub(super) fn with_list_replies(
        self,
        replies: impl IntoIterator<Item = TmuxListReply>,
    ) -> Self {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .list_replies = replies.into_iter().collect();
        self
    }

    pub(super) fn with_host_list_reply(self, host_id: HostId, reply: TmuxListReply) -> Self {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .host_list_replies
            .insert(host_id, reply);
        self
    }

    pub(super) fn with_host_list_sequence(
        self,
        host_id: HostId,
        replies: impl IntoIterator<Item = TmuxListReply>,
    ) -> Self {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .host_list_sequences
            .insert(host_id, replies.into_iter().collect());
        self
    }

    pub(super) fn with_kill_reply(self, reply: TmuxKillReply) -> Self {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .kill_reply = reply;
        self
    }

    pub(super) fn with_detach_reply(self, reply: TmuxKillReply) -> Self {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .detach_reply = reply;
        self
    }

    pub(super) fn hold_next_list(&self) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut state = self.state.lock().expect("tmux command fixture poisoned");
        state.list_gate = Some(receiver);
        state.list_waiting = false;
        *self.release.lock().expect("tmux command fixture poisoned") = Some(sender);
    }

    pub(super) fn list_waiting(&self) -> bool {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .list_waiting
    }

    pub(super) fn release_list(&self) {
        if let Some(sender) = self
            .release
            .lock()
            .expect("tmux command fixture poisoned")
            .take()
        {
            let _ = sender.send(());
        }
    }

    pub(super) fn probe_calls(&self) -> usize {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .probe_calls
    }

    pub(super) fn list_calls(&self) -> usize {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .list_calls
    }

    pub(super) fn kill_calls(&self) -> usize {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .kill_calls
    }

    pub(super) fn detach_calls(&self) -> usize {
        self.state
            .lock()
            .expect("tmux command fixture poisoned")
            .detach_calls
    }
}

#[async_trait]
impl OperationsCommandExecutor for TmuxCommandScript {
    async fn execute(
        &self,
        target: CommandExecutionTarget,
        invocation: CommandInvocation,
        _limits: CommandExecutionLimits,
        cancel: CancellationToken,
    ) -> AppResult<CommandExecutionResult> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("fixture command cancelled"));
        }
        let command = invocation
            .arguments
            .iter()
            .find(|argument| {
                matches!(
                    argument.as_str(),
                    "-V" | "list-sessions" | "kill-session" | "list-windows" | "detach-client"
                )
            })
            .cloned()
            .ok_or_else(|| AppError::unsupported("fixture only serves explicit tmux argv"))?;
        let (reply, gate) = {
            let mut state = self.state.lock().expect("tmux command fixture poisoned");
            match command.as_str() {
                "-V" => {
                    state.probe_calls += 1;
                    let reply = state.probe_replies.pop_front().unwrap_or(state.probe);
                    (probe_result(reply), None)
                }
                "list-sessions" => {
                    state.list_calls += 1;
                    state.list_waiting = state.list_gate.is_some();
                    let gate = state.list_gate.take();
                    let reply = match target {
                        CommandExecutionTarget::Host(host_id) => {
                            let sequenced = state
                                .host_list_sequences
                                .get_mut(&host_id)
                                .and_then(VecDeque::pop_front);
                            sequenced
                                .or_else(|| state.host_list_replies.get(&host_id).copied())
                                .unwrap_or(TmuxListReply::Error)
                        }
                        CommandExecutionTarget::Local => state
                            .list_replies
                            .pop_front()
                            .unwrap_or(TmuxListReply::Error),
                    };
                    (list_result(reply), gate)
                }
                "kill-session" => {
                    state.kill_calls += 1;
                    (kill_result(state.kill_reply), None)
                }
                "detach-client" => {
                    state.detach_calls += 1;
                    (detach_result(state.detach_reply), None)
                }
                "list-windows" => (
                    Err(AppError::unsupported("fixture rejects tmux detail IO")),
                    None,
                ),
                _ => unreachable!("command filter only admits known tmux argv"),
            }
        };
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        reply
    }

    async fn execute_stream(
        &self,
        _target: CommandExecutionTarget,
        _invocation: CommandInvocation,
        _limits: CommandExecutionLimits,
        _cancel: CancellationToken,
    ) -> AppResult<OperationsCommandStream> {
        unavailable()
    }

    fn reserve_container_stage_cleanup(
        &self,
        _request: ContainerStageCleanupRequest,
    ) -> AppResult<Arc<dyn ContainerStageCleanupCapability>> {
        unavailable()
    }

    fn begin_shutdown(&self, _deadline: tokio::time::Instant) {}

    async fn shutdown_until(&self, _deadline: tokio::time::Instant) -> AppResult<()> {
        Ok(())
    }
}

fn probe_result(reply: TmuxProbeReply) -> AppResult<CommandExecutionResult> {
    match reply {
        TmuxProbeReply::Available => Ok(command_result(b"tmux 3.4\n", 0)),
        TmuxProbeReply::Unavailable => Ok(command_result(b"", 1)),
        TmuxProbeReply::Error => Err(AppError::unsupported("fixture tmux probe failed")),
    }
}

fn list_result(reply: TmuxListReply) -> AppResult<CommandExecutionResult> {
    match reply {
        TmuxListReply::Success => Ok(command_result(b"", 0)),
        TmuxListReply::Error => Err(AppError::unsupported("fixture tmux list failed")),
    }
}

fn kill_result(reply: TmuxKillReply) -> AppResult<CommandExecutionResult> {
    match reply {
        TmuxKillReply::Killed => Ok(command_result(b"", 0)),
        TmuxKillReply::Error => Err(AppError::unsupported("fixture tmux kill failed")),
    }
}

fn detach_result(reply: TmuxKillReply) -> AppResult<CommandExecutionResult> {
    match reply {
        TmuxKillReply::Killed => Ok(command_result(b"", 0)),
        TmuxKillReply::Error => Err(AppError::unsupported("fixture tmux detach failed")),
    }
}

fn command_result(stdout: &[u8], exit_code: i32) -> CommandExecutionResult {
    CommandExecutionResult {
        stdout: stdout.to_vec(),
        stderr: Vec::new(),
        exit_code: Some(exit_code),
        truncated: false,
        input_complete: true,
    }
}

fn unavailable<T>() -> AppResult<T> {
    Err(AppError::unsupported(
        "operations tmux binding fixture rejects live IO",
    ))
}

struct RejectingExecutor;

#[async_trait]
impl OperationsCommandExecutor for RejectingExecutor {
    async fn execute(
        &self,
        _target: CommandExecutionTarget,
        _invocation: CommandInvocation,
        _limits: CommandExecutionLimits,
        _cancel: CancellationToken,
    ) -> AppResult<CommandExecutionResult> {
        unavailable()
    }

    async fn execute_stream(
        &self,
        _target: CommandExecutionTarget,
        _invocation: CommandInvocation,
        _limits: CommandExecutionLimits,
        _cancel: CancellationToken,
    ) -> AppResult<OperationsCommandStream> {
        unavailable()
    }

    fn reserve_container_stage_cleanup(
        &self,
        _request: ContainerStageCleanupRequest,
    ) -> AppResult<Arc<dyn ContainerStageCleanupCapability>> {
        unavailable()
    }

    fn begin_shutdown(&self, _deadline: tokio::time::Instant) {}

    async fn shutdown_until(&self, _deadline: tokio::time::Instant) -> AppResult<()> {
        Ok(())
    }
}

struct UnusedSessions;

#[async_trait]
impl SessionService for UnusedSessions {
    async fn create(&self, _request: CreateSessionRequest) -> AppResult<SessionInfo> {
        unavailable()
    }

    async fn create_cancellable(
        &self,
        _request: CreateSessionRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unavailable()
    }

    async fn list(&self, _filter: SessionFilter) -> AppResult<Vec<SessionInfo>> {
        unavailable()
    }

    async fn runtime_metadata(&self, _session_id: SessionId) -> AppResult<SessionRuntimeMetadata> {
        unavailable()
    }

    async fn write(&self, _session_id: SessionId, _bytes: Vec<u8>) -> AppResult<()> {
        unavailable()
    }

    async fn write_input(
        &self,
        _session_id: SessionId,
        _event: TerminalInputEvent,
    ) -> AppResult<()> {
        unavailable()
    }

    async fn submit_ui_command_line(
        &self,
        _request: UiCommandLineRequest,
    ) -> AppResult<TerminalCommandContext> {
        unavailable()
    }

    async fn resize(&self, _session_id: SessionId, _size: TerminalSize) -> AppResult<()> {
        unavailable()
    }

    async fn render_snapshot(
        &self,
        _session_id: SessionId,
        _request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        unavailable()
    }

    async fn set_palette(
        &self,
        _session_id: SessionId,
        _palette: TerminalPalette,
    ) -> AppResult<()> {
        unavailable()
    }

    async fn set_scrollback_limit(
        &self,
        _session_id: SessionId,
        _lines: usize,
    ) -> AppResult<usize> {
        unavailable()
    }

    async fn plaintext_snapshot(
        &self,
        _session_id: SessionId,
        _request: PlainTextSnapshotRequest,
    ) -> AppResult<PlainTextSnapshot> {
        unavailable()
    }

    async fn scroll(&self, _session_id: SessionId, _request: ScrollRequest) -> AppResult<()> {
        unavailable()
    }

    async fn scroll_ui(
        &self,
        _binding: UiSessionBinding,
        _request: ScrollRequest,
    ) -> AppResult<()> {
        unavailable()
    }

    async fn set_selection(
        &self,
        _session_id: SessionId,
        _selection: Option<TerminalSelection>,
    ) -> AppResult<()> {
        unavailable()
    }

    async fn selected_text(&self, _session_id: SessionId) -> AppResult<Option<String>> {
        unavailable()
    }

    async fn search(
        &self,
        _session_id: SessionId,
        _request: TerminalSearchRequest,
    ) -> AppResult<TerminalSearchResult> {
        unavailable()
    }

    async fn reconnect_cancellable(
        &self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unavailable()
    }

    async fn close(&self, _session_id: SessionId) -> AppResult<()> {
        unavailable()
    }

    async fn close_until(
        &self,
        _session_id: SessionId,
        _deadline: SessionDeadline,
    ) -> AppResult<()> {
        unavailable()
    }

    async fn close_all(&self) -> AppResult<()> {
        unavailable()
    }

    async fn subscribe(&self, _session_id: SessionId) -> AppResult<SessionSubscription> {
        unavailable()
    }

    async fn execute_shell_command(
        &self,
        _request: ShellCommandRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<ShellCommandOutcome> {
        unavailable()
    }
}

struct NoRemote;

#[async_trait]
impl RemoteConnectionService for NoRemote {
    async fn connect(
        &self,
        _host_id: HostId,
        _intent: ConnectionIntent,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        unavailable()
    }
}

struct NoProfiles;

#[async_trait]
impl ProfileRepository for NoProfiles {
    async fn list_profiles(&self) -> AppResult<Vec<TerminalProfile>> {
        Ok(Vec::new())
    }

    async fn list_versioned_profiles(&self) -> AppResult<Vec<VersionedProfile>> {
        Ok(Vec::new())
    }

    async fn get_profile(&self, _id: &str) -> AppResult<Option<VersionedProfile>> {
        Ok(None)
    }

    async fn save_profile(
        &self,
        _draft: ProfileDraft,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile> {
        unavailable()
    }

    async fn delete_profile(
        &self,
        _id: &str,
        _expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        unavailable()
    }

    async fn set_default_profile(
        &self,
        _id: &str,
        _expected_revisions: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile> {
        unavailable()
    }
}

struct NoServerInfo;

#[async_trait]
impl ServerInfoCollector for NoServerInfo {
    async fn collect(
        &self,
        _target: ServerInfoTarget,
        _tier: ServerInfoTier,
        _cancel: CancellationToken,
    ) -> AppResult<ServerInfoSnapshot> {
        unavailable()
    }
}

struct NoForwards;

#[async_trait]
impl PortForwardRuntime for NoForwards {
    async fn start(
        &self,
        _id: String,
        _config: PortForwardConfig,
        _cancel: CancellationToken,
    ) -> AppResult<Arc<dyn PortForwardRuntimeHandle>> {
        unavailable()
    }
}
