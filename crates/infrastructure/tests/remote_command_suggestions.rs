
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::CommandSuggestionProvider,
    connections::{
        CommandEvent, CommandInputHandle, CommandStreamHandle, ConnectionIntent, OpenSftpRequest,
        RemoteCommandInput, RemoteCommandStream, RemoteConnectionHandle, RemoteConnectionLease,
        RemoteConnectionService, RemoteForwardHandle, RemoteForwardRequest, RemoteShellKind,
        SftpChannelHandle, ShellScriptRequest, TerminalOpenRequest, TunnelChannelHandle,
        TunnelRequest,
    },
    files::{FileAccessProvider, FileBookmarkRepository, FileService},
    sessions::SessionTransport,
};
use dustterm_domain::{
    commands::{
        CommandHistoryTarget, CommandSuggestionRequest, SuggestionProviderKind, SuggestionQueryMode,
    },
    connections::{ConnectionCapabilities, RemoteProtocol, RemoteShellDialect},
    files::{
        DeleteTargetKind, DirectoryListing, FileBookmark, FileEndpoint, FileEntry, FileEntryKind,
        FilePreview, TextDocument, WriteTextRequest, WriteTextResult,
    },
    identity::HostId,
};
use dustterm_infrastructure::commands::suggestion_sources::{
    RemoteCommandSuggestionProvider, RemoteSuggestionPolicy,
};
use tokio_util::sync::CancellationToken;

fn test_host_id() -> HostId {
    HostId::parse("host-test").expect("test host id is valid")
}

fn provider(
    runtime_available: bool,
    list_calls: Arc<AtomicUsize>,
) -> (
    RemoteCommandSuggestionProvider,
    RemoteSuggestionPolicy,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<FakeRemoteState>,
) {
    provider_with_shell(
        runtime_available,
        list_calls,
        RemoteShellKind::Bash,
        RemoteShellDialect::Posix,
        false,
    )
}

fn provider_with_shell(
    runtime_available: bool,
    list_calls: Arc<AtomicUsize>,
    shell_kind: RemoteShellKind,
    shell_dialect: RemoteShellDialect,
    wait_for_exec_cancel: bool,
) -> (
    RemoteCommandSuggestionProvider,
    RemoteSuggestionPolicy,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<FakeRemoteState>,
) {
    provider_with_shell_and_listings(
        runtime_available,
        list_calls,
        shell_kind,
        shell_dialect,
        wait_for_exec_cancel,
        None,
    )
}

fn provider_with_shell_and_listings(
    runtime_available: bool,
    list_calls: Arc<AtomicUsize>,
    shell_kind: RemoteShellKind,
    shell_dialect: RemoteShellDialect,
    wait_for_exec_cancel: bool,
    listed_paths: Option<Arc<std::sync::Mutex<Vec<String>>>>,
) -> (
    RemoteCommandSuggestionProvider,
    RemoteSuggestionPolicy,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<FakeRemoteState>,
) {
    let files = FileService::new(
        vec![Arc::new(FakeRemoteFiles {
            list_calls,
            started: None,
            wait_for_cancel: false,
            cancellation_observed: None,
            listed_paths,
        })],
        Arc::new(FakeBookmarks),
    )
    .expect("fake file service is valid");
    let policy = RemoteSuggestionPolicy::new(runtime_available);
    let connect_calls = Arc::new(AtomicUsize::new(0));
    let command_calls = Arc::new(AtomicUsize::new(0));
    let state = Arc::new(FakeRemoteState {
        exec_calls: command_calls.clone(),
        exec_requests: std::sync::Mutex::new(Vec::new()),
        stream_close_calls: Arc::new(AtomicUsize::new(0)),
        lease_close_calls: Arc::new(AtomicUsize::new(0)),
        exec_started: Arc::new(tokio::sync::Notify::new()),
        wait_for_exec_cancel,
        shell_kind,
        shell_dialect,
    });
    (
        RemoteCommandSuggestionProvider::new(
            files,
            Arc::new(FakeRemoteConnections {
                host_id: test_host_id(),
                connect_calls: connect_calls.clone(),
                state: state.clone(),
            }),
            policy.clone(),
        ),
        policy,
        command_calls,
        connect_calls,
        state,
    )
}

fn request(input: &str, providers: Vec<SuggestionProviderKind>) -> CommandSuggestionRequest {
    CommandSuggestionRequest {
        input: input.to_owned(),
        cursor: input.chars().count(),
        target: CommandHistoryTarget::Ssh,
        session_id: Some("session-test".to_owned()),
        pane_id: None,
        profile_id: None,
        remote_host_id: Some(test_host_id().as_str().to_owned()),
        cwd: Some("/home/test".to_owned()),
        shell: None,
        providers: Some(providers),
        limit: Some(20),
        mode: SuggestionQueryMode::Inline,
        generation: Some(3),
        context_key: Some("session-test:prompt:3".to_owned()),
    }
}

struct FakeRemoteFiles {
    list_calls: Arc<AtomicUsize>,
    started: Option<Arc<tokio::sync::Notify>>,
    wait_for_cancel: bool,
    cancellation_observed: Option<Arc<AtomicUsize>>,
    listed_paths: Option<Arc<std::sync::Mutex<Vec<String>>>>,
}

#[async_trait]
impl FileAccessProvider for FakeRemoteFiles {
    fn supports(&self, endpoint: &FileEndpoint) -> bool {
        matches!(endpoint, FileEndpoint::Remote { .. })
    }

    async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(started) = &self.started {
            started.notify_one();
        }
        if self.wait_for_cancel {
            cancellation.cancelled().await;
            if let Some(observed) = &self.cancellation_observed {
                observed.fetch_add(1, Ordering::SeqCst);
            }
            return Err(AppError::cancelled("listing"));
        }
        let FileEndpoint::Remote { host_id, path } = &endpoint else {
            return Err(AppError::unsupported("Test text"));
        };
        if let Some(listed_paths) = &self.listed_paths {
            listed_paths.lock().unwrap().push(path.as_str().to_owned());
        }
        if path.as_str() == "/missing-bin" {
            return Err(AppError::not_found("PATH folder"));
        }
        let entries = [
            ("\u{6587}\u{6863}", FileEntryKind::Directory, Some(0o755u32)),
            ("README.md", FileEntryKind::File, Some(0o644u32)),
            ("unsafe name", FileEntryKind::File, Some(0o644u32)),
            ("vim", FileEntryKind::File, Some(0o755u32)),
        ]
        .into_iter()
        .map(|(name, kind, permissions)| FileEntry {
            endpoint: FileEndpoint::Remote {
                host_id: host_id.clone(),
                path: path.join_name(name).expect("fixture path is valid"),
            },
            name: name.to_owned(),
            kind,
            size: None,
            modified: None,
            permissions,
            is_hidden: name.starts_with('.'),
            raw: None,
        })
        .collect();
        Ok(DirectoryListing {
            directory: endpoint,
            entries,
        })
    }

    async fn preview_file(
        &self,
        _cancellation: CancellationToken,
        _endpoint: FileEndpoint,
        _max_bytes: usize,
    ) -> AppResult<FilePreview> {
        Err(AppError::unsupported("Test text 2"))
    }

    async fn read_text_file(
        &self,
        _cancellation: CancellationToken,
        _endpoint: FileEndpoint,
        _max_bytes: usize,
    ) -> AppResult<TextDocument> {
        Err(AppError::unsupported("Test text 3"))
    }

    async fn write_text_file(
        &self,
        _cancellation: CancellationToken,
        _request: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        Err(AppError::unsupported("Test text 4"))
    }

    async fn create_directory(
        &self,
        _cancellation: CancellationToken,
        _endpoint: FileEndpoint,
    ) -> AppResult<()> {
        Err(AppError::unsupported("Test text 5"))
    }

    async fn rename(
        &self,
        _cancellation: CancellationToken,
        _source: FileEndpoint,
        _destination: FileEndpoint,
    ) -> AppResult<()> {
        Err(AppError::unsupported("Test text 6"))
    }

    async fn chmod(
        &self,
        _cancellation: CancellationToken,
        _endpoint: FileEndpoint,
        _mode: u32,
    ) -> AppResult<()> {
        Err(AppError::unsupported("Test text 7"))
    }

    async fn delete(
        &self,
        _cancellation: CancellationToken,
        _endpoint: FileEndpoint,
        _kind: DeleteTargetKind,
    ) -> AppResult<()> {
        Err(AppError::unsupported("Test text 8"))
    }
}

struct FakeBookmarks;

#[async_trait]
impl FileBookmarkRepository for FakeBookmarks {
    async fn list(
        &self,
        _cancellation: CancellationToken,
        _target: dustterm_domain::files::BookmarkTarget,
    ) -> AppResult<Vec<FileBookmark>> {
        Ok(Vec::new())
    }

    async fn set(
        &self,
        _cancellation: CancellationToken,
        _bookmark: FileBookmark,
        _bookmarked: bool,
    ) -> AppResult<Vec<FileBookmark>> {
        Err(AppError::unsupported("Test text 9"))
    }
}

struct FakeRemoteState {
    exec_calls: Arc<AtomicUsize>,
    exec_requests: std::sync::Mutex<Vec<dustterm_application::connections::ExecRequest>>,
    stream_close_calls: Arc<AtomicUsize>,
    lease_close_calls: Arc<AtomicUsize>,
    exec_started: Arc<tokio::sync::Notify>,
    wait_for_exec_cancel: bool,
    shell_kind: RemoteShellKind,
    shell_dialect: RemoteShellDialect,
}

struct FakeRemoteConnections {
    host_id: HostId,
    connect_calls: Arc<AtomicUsize>,
    state: Arc<FakeRemoteState>,
}

#[async_trait]
impl RemoteConnectionService for FakeRemoteConnections {
    async fn connect(
        &self,
        host_id: HostId,
        intent: ConnectionIntent,
        cancellation: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Test text 10"));
        }
        if host_id != self.host_id || intent != ConnectionIntent::Exec {
            return Err(AppError::invalid("Test text 11"));
        }
        self.connect_calls.fetch_add(1, Ordering::SeqCst);
        Ok(RemoteConnectionLease::new(Arc::new(FakeRemoteHandle {
            host_id,
            state: self.state.clone(),
            closed: std::sync::atomic::AtomicBool::new(false),
        })))
    }
}

struct FakeRemoteHandle {
    host_id: HostId,
    state: Arc<FakeRemoteState>,
    closed: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl RemoteConnectionHandle for FakeRemoteHandle {
    fn host_id(&self) -> &HostId {
        &self.host_id
    }

    fn capabilities(&self) -> ConnectionCapabilities {
        ConnectionCapabilities::for_protocol(RemoteProtocol::Ssh)
    }

    fn shell_dialect(&self) -> RemoteShellDialect {
        self.state.shell_dialect
    }

    fn shell_kind(&self) -> RemoteShellKind {
        self.state.shell_kind
    }

    async fn open_terminal(
        &self,
        _request: TerminalOpenRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        Err(AppError::unsupported("terminal"))
    }

    async fn exec_stream(
        &self,
        request: dustterm_application::connections::ExecRequest,
        cancellation: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        self.state.exec_calls.fetch_add(1, Ordering::SeqCst);
        self.state
            .exec_requests
            .lock()
            .map_err(|_| AppError::infrastructure("Test text 12"))?
            .push(request.clone());
        self.state.exec_started.notify_one();
        if self.state.wait_for_exec_cancel {
            cancellation.cancelled().await;
            return Err(AppError::cancelled("Test exec"));
        }
        let stdout = if request.program == "printenv" && request.args == ["PATH"] {
            b"/bin\n".to_vec()
        } else if request.program == "Get-Item" && request.args == ["Env:Path"] {
            b"Name Value\n---- -----\nPath C:\\Windows\\System32;C:\\Tools\n".to_vec()
        } else if request.program == "git"
            && request
                .args
                .first()
                .is_some_and(|arg| arg == "for-each-ref")
        {
            b"feature/login\nfeature/$expand\nmain\n".to_vec()
        } else if request.program == "git"
            && request.args.first().is_some_and(|arg| arg == "remote")
        {
            b"origin\n".to_vec()
        } else {
            Vec::new()
        };
        let mut events = VecDeque::new();
        if !stdout.is_empty() {
            events.push_back(CommandEvent::Stdout(stdout));
        }
        events.push_back(CommandEvent::Exited {
            code: Some(0),
            signal: None,
        });
        Ok(CommandStreamHandle::new(Box::new(FakeSuggestionStream {
            events,
            close_calls: self.state.stream_close_calls.clone(),
        })))
    }

    async fn exec_shell(
        &self,
        _request: ShellScriptRequest,
        _cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        Err(AppError::unsupported("shell"))
    }

    async fn open_sftp(
        &self,
        _request: OpenSftpRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        Err(AppError::unsupported("SFTP"))
    }

    async fn open_tunnel(
        &self,
        _request: TunnelRequest,
        _cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        Err(AppError::unsupported("tunnel"))
    }

    async fn request_remote_forward(
        &self,
        _request: RemoteForwardRequest,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        Err(AppError::unsupported("remote forward"))
    }

    async fn close_until(&self, _deadline: tokio::time::Instant, _reason: &str) -> AppResult<()> {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.state.lease_close_calls.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

struct FakeSuggestionInput;

#[async_trait]
impl RemoteCommandInput for FakeSuggestionInput {
    async fn write_stdin(&self, _bytes: Vec<u8>) -> AppResult<()> {
        Err(AppError::unsupported("stdin"))
    }

    async fn close_stdin(&self) -> AppResult<()> {
        Ok(())
    }
}

struct FakeSuggestionStream {
    events: VecDeque<CommandEvent>,
    close_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl RemoteCommandStream for FakeSuggestionStream {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        Ok(self.events.pop_front())
    }

    fn input_handle(&self) -> CommandInputHandle {
        CommandInputHandle::new(Arc::new(FakeSuggestionInput))
    }

    async fn close_until(&mut self, _deadline: tokio::time::Instant) -> AppResult<()> {
        self.close_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn runtime_gate_is_checked_before_remote_io() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (service, policy, command_calls, connect_calls, _) = provider(false, calls.clone());
    let query = request("cd \u{6587}", vec![SuggestionProviderKind::RemotePath]);
    let cancellation = CancellationToken::new();

    assert!(
        service
            .suggest(query.clone(), cancellation.clone())
            .await
            .expect("disabled remote suggestions return empty")
            .is_empty()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    policy.set_runtime_available(true);
    let candidates = service
        .suggest(query, cancellation)
        .await
        .expect("path suggestion succeeds");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
    let candidate = candidates
        .iter()
        .find(|candidate| candidate.display_text == "\u{6587}\u{6863}/")
        .expect("directory candidate exists");
    assert_eq!(candidate.replacement_text, "\u{6587}\u{6863}/");
    assert_eq!(candidate.replacement_range.start, 3);
    assert_eq!(candidate.replacement_range.end, 4);
}

#[tokio::test]
async fn remote_path_uses_snapshot_shell_to_preserve_quoted_names() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (service, _, _, connect_calls, _) = provider(true, calls);
    let mut query = request("cat \"uns", vec![SuggestionProviderKind::RemotePath]);
    query.shell = Some("bash".to_owned());
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .unwrap();
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.replacement_text == "\"unsafe name\"")
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_powershell_windows_paths_preserve_typed_prefix() {
    let listed_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (service, _, command_calls, connect_calls, _) = provider_with_shell_and_listings(
        true,
        Arc::new(AtomicUsize::new(0)),
        RemoteShellKind::PowerShell,
        RemoteShellDialect::PowerShell,
        false,
        Some(listed_paths.clone()),
    );
    for (input, expected_directory) in [
        (
            "cd C:\\Users\\demo\\projects\\\u{6587}",
            "/C:/Users/demo/projects",
        ),
        ("cd folder\\\u{6587}", "/C:/Users/demo/folder"),
        (
            "cd \"C:\\Users\\demo\\with space\\\u{6587}",
            "/C:/Users/demo/with space",
        ),
    ] {
        let mut query = request(input, vec![SuggestionProviderKind::RemotePath]);
        query.cwd = Some("C:\\Users\\demo".to_owned());
        query.shell = Some("powershell".to_owned());
        let candidates = service
            .suggest(query, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            listed_paths.lock().unwrap().last().map(String::as_str),
            Some(expected_directory),
            "input: {input:?}"
        );
        let candidate = candidates
            .iter()
            .find(|candidate| candidate.display_text.starts_with("\u{6587}\u{6863}"))
            .expect("directory candidate exists");
        let typed_token = input.strip_prefix("cd ").unwrap();
        let suffix = candidate
            .replacement_text
            .strip_prefix(typed_token)
            .expect("candidate preserves the complete typed token");
        if typed_token.starts_with('"') {
            assert!(matches!(suffix, "\u{6863}/\"" | "\u{6863}\\\""));
        } else {
            assert!(matches!(suffix, "\u{6863}/" | "\u{6863}\\"));
        }
    }
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_posix_path_keeps_literal_backslash_in_directory() {
    let listed_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (service, _, command_calls, connect_calls, _) = provider_with_shell_and_listings(
        true,
        Arc::new(AtomicUsize::new(0)),
        RemoteShellKind::Bash,
        RemoteShellDialect::Posix,
        false,
        Some(listed_paths.clone()),
    );
    let mut query = request(
        "cd 'folder\\literal/\u{6587}",
        vec![SuggestionProviderKind::RemotePath],
    );
    query.shell = Some("bash".to_owned());
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        listed_paths.lock().unwrap().as_slice(),
        ["/home/test/folder\\literal"]
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.replacement_text == "'folder\\literal/\u{6587}\u{6863}/'")
    );
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_posix_drive_like_path_is_relative_to_cwd() {
    let listed_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (service, _, command_calls, connect_calls, _) = provider_with_shell_and_listings(
        true,
        Arc::new(AtomicUsize::new(0)),
        RemoteShellKind::Bash,
        RemoteShellDialect::Posix,
        false,
        Some(listed_paths.clone()),
    );
    let mut query = request("cd C:/\u{6587}", vec![SuggestionProviderKind::RemotePath]);
    query.shell = Some("bash".to_owned());
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(listed_paths.lock().unwrap().as_slice(), ["/home/test/C:"]);
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.replacement_text == "C:/\u{6587}\u{6863}/")
    );
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_powershell_unconfirmed_drive_paths_do_not_probe() {
    let calls = Arc::new(AtomicUsize::new(0));
    let listed_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (service, _, command_calls, connect_calls, _) = provider_with_shell_and_listings(
        true,
        calls.clone(),
        RemoteShellKind::PowerShell,
        RemoteShellDialect::PowerShell,
        false,
        Some(listed_paths.clone()),
    );
    for cwd in [Some("/home/test"), None] {
        for input in [
            "cd C:\\projects\\\u{6587}",
            "cd C:/projects/\u{6587}",
            "cd C:folder\\\u{6587}",
        ] {
            let mut query = request(input, vec![SuggestionProviderKind::RemotePath]);
            query.cwd = cwd.map(str::to_owned);
            query.shell = Some("powershell".to_owned());
            assert!(
                service
                    .suggest(query, CancellationToken::new())
                    .await
                    .unwrap()
                    .is_empty(),
                "input: {input:?}, cwd: {cwd:?}"
            );
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(listed_paths.lock().unwrap().is_empty());
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_powershell_posix_absolute_path_works_without_cwd() {
    let listed_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (service, _, command_calls, connect_calls, _) = provider_with_shell_and_listings(
        true,
        Arc::new(AtomicUsize::new(0)),
        RemoteShellKind::PowerShell,
        RemoteShellDialect::PowerShell,
        false,
        Some(listed_paths.clone()),
    );
    let mut query = request("cd /var/\u{6587}", vec![SuggestionProviderKind::RemotePath]);
    query.cwd = None;
    query.shell = Some("powershell".to_owned());
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(listed_paths.lock().unwrap().as_slice(), ["/var"]);
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.replacement_text == "/var/\u{6587}\u{6863}/")
    );
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_powershell_ambiguous_windows_paths_do_not_probe() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(true, calls.clone());
    for input in [
        "cd C:folder\\\u{6587}",
        "cd \\\\server\\share\\\u{6587}",
        "cd \\folder\\\u{6587}",
        "cd /folder/\u{6587}",
    ] {
        let mut query = request(input, vec![SuggestionProviderKind::RemotePath]);
        query.cwd = Some("C:\\Users\\demo".to_owned());
        query.shell = Some("powershell".to_owned());
        assert!(
            service
                .suggest(query, CancellationToken::new())
                .await
                .unwrap()
                .is_empty(),
            "input: {input:?}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn runtime_gate_blocks_all_remote_sources_before_io() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(false, list_calls.clone());

    let path = request("cd \u{6587}", vec![SuggestionProviderKind::RemotePath]);
    let commands = request("vi", vec![SuggestionProviderKind::RemoteCommand]);
    let git = request("git checkout feat", vec![SuggestionProviderKind::Git]);
    for query in [path, commands, git] {
        assert!(
            service
                .suggest(query, CancellationToken::new())
                .await
                .expect("closed runtime gate returns empty")
                .is_empty()
        );
    }

    assert_eq!(list_calls.load(Ordering::SeqCst), 0);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_suggestions_require_bounded_explicit_context() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(true, list_calls.clone());
    let mut missing_session = request("cd \u{6587}", vec![SuggestionProviderKind::RemotePath]);
    missing_session.session_id = None;
    let mut missing_generation = request("cd \u{6587}", vec![SuggestionProviderKind::RemotePath]);
    missing_generation.generation = None;
    let oversized = request(&"x".repeat(4_097), vec![SuggestionProviderKind::RemotePath]);

    assert!(
        service
            .suggest(missing_session, CancellationToken::new())
            .await
            .expect("missing session safely returns no candidates")
            .is_empty()
    );
    assert!(
        service
            .suggest(missing_generation, CancellationToken::new())
            .await
            .expect("missing generation safely returns no candidates")
            .is_empty()
    );
    assert!(
        service
            .suggest(oversized, CancellationToken::new())
            .await
            .expect("oversized input safely returns no candidates")
            .is_empty()
    );
    assert_eq!(list_calls.load(Ordering::SeqCst), 0);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn git_status_suggestions_are_static_and_context_bound() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(true, calls.clone());
    let query = request("git status --s", vec![SuggestionProviderKind::Git]);
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .expect("static Git suggestion succeeds");

    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.display_text == "--short")
    );
    assert!(
        candidates
            .iter()
            .all(|candidate| { candidate.context_key.as_deref() == Some("session-test:prompt:3") })
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn remote_command_suggestions_use_executable_path_entries() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, state) = provider(true, list_calls.clone());
    let query = request("vi", vec![SuggestionProviderKind::RemoteCommand]);
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .expect("remote command suggestion succeeds");

    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.display_text == "vim")
    );
    assert_eq!(command_calls.load(Ordering::SeqCst), 1);
    assert_eq!(list_calls.load(Ordering::SeqCst), 1);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    let exec_requests = state.exec_requests.lock().expect("exec request lock");
    assert_eq!(exec_requests[0].program, "printenv");
    assert_eq!(exec_requests[0].args, ["PATH"]);
}

#[tokio::test]
async fn remote_command_suggestions_support_powershell_windows_paths() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, state) = provider_with_shell(
        true,
        list_calls.clone(),
        RemoteShellKind::PowerShell,
        RemoteShellDialect::PowerShell,
        false,
    );
    let mut query = request("vi", vec![SuggestionProviderKind::RemoteCommand]);
    query.cwd = Some("C:\\Users\\demo".to_owned());
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .expect("PowerShell remote command suggestion succeeds");

    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.display_text == "vim")
    );
    assert_eq!(command_calls.load(Ordering::SeqCst), 1);
    assert_eq!(list_calls.load(Ordering::SeqCst), 2);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    let exec_requests = state.exec_requests.lock().expect("exec request lock");
    assert_eq!(exec_requests[0].program, "Get-Item");
    assert_eq!(exec_requests[0].args, ["Env:Path"]);
    assert_eq!(
        exec_requests[0].working_directory, None,
    );
}

#[tokio::test]
async fn git_reference_suggestions_use_fixed_read_only_query() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, state) = provider(true, list_calls);
    let query = request("git checkout feat", vec![SuggestionProviderKind::Git]);
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .expect("Git reference suggestion succeeds");

    let candidate = candidates
        .iter()
        .find(|candidate| candidate.display_text == "feature/login")
        .expect("matching Git ref exists");
    assert_eq!(candidate.replacement_text, "feature/login");
    let quoted_reference = candidates
        .iter()
        .find(|candidate| candidate.display_text == "feature/$expand")
        .expect("shell-sensitive Git ref remains available");
    assert_eq!(quoted_reference.replacement_text, "feature/\\$expand");
    assert_eq!(candidate.replacement_range.start, 13);
    assert_eq!(candidate.replacement_range.end, 17);
    assert_eq!(command_calls.load(Ordering::SeqCst), 1);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    let exec_requests = state.exec_requests.lock().expect("exec request lock");
    assert_eq!(exec_requests[0].program, "git");
    assert_eq!(exec_requests[0].args[0], "for-each-ref");
    assert!(
        !exec_requests[0]
            .args
            .iter()
            .any(|argument| argument == "feature")
    );
}

#[tokio::test]
async fn unknown_remote_shell_is_not_guessed_from_request_metadata() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider_with_shell(
        true,
        list_calls,
        RemoteShellKind::Unknown,
        RemoteShellDialect::Unknown,
        false,
    );
    let mut query = request("vi", vec![SuggestionProviderKind::RemoteCommand]);
    query.shell = Some("bash".to_owned());

    assert!(
        service
            .suggest(query, CancellationToken::new())
            .await
            .expect("unknown shell degrades safely")
            .is_empty()
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn static_git_suggestions_do_not_probe_unknown_shell() {
    let (service, _, command_calls, connect_calls, _) = provider_with_shell(
        true,
        Arc::new(AtomicUsize::new(0)),
        RemoteShellKind::Unknown,
        RemoteShellDialect::Unknown,
        false,
    );
    let mut query = request("git status --s", vec![SuggestionProviderKind::Git]);
    query.shell = Some("bash".to_owned());
    let candidates = service
        .suggest(query, CancellationToken::new())
        .await
        .expect("static candidates do not need a remote shell probe");

    assert!(candidates.iter().any(|item| item.display_text == "--short"));
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn git_references_do_not_probe_without_an_absolute_cwd() {
    let (service, _, command_calls, connect_calls, _) =
        provider(true, Arc::new(AtomicUsize::new(0)));
    for cwd in [None, Some("relative/path".to_owned())] {
        let mut query = request("git checkout feat", vec![SuggestionProviderKind::Git]);
        query.cwd = cwd;
        assert!(
            service
                .suggest(query, CancellationToken::new())
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancellation_is_not_reported_as_successful_empty_result() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(true, calls.clone());
    let query = request("cd \u{6587}", vec![SuggestionProviderKind::RemotePath]);
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    assert!(service.suggest(query, cancellation).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancellation_reaches_in_flight_remote_file_operation() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let cancellation_observed = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let files = FileService::new(
        vec![Arc::new(FakeRemoteFiles {
            list_calls: list_calls.clone(),
            started: Some(started.clone()),
            wait_for_cancel: true,
            cancellation_observed: Some(cancellation_observed.clone()),
            listed_paths: None,
        })],
        Arc::new(FakeBookmarks),
    )
    .expect("blocking fake file service is valid");
    let connect_calls = Arc::new(AtomicUsize::new(0));
    let exec_calls = Arc::new(AtomicUsize::new(0));
    let state = Arc::new(FakeRemoteState {
        exec_calls: exec_calls.clone(),
        exec_requests: std::sync::Mutex::new(Vec::new()),
        stream_close_calls: Arc::new(AtomicUsize::new(0)),
        lease_close_calls: Arc::new(AtomicUsize::new(0)),
        exec_started: Arc::new(tokio::sync::Notify::new()),
        wait_for_exec_cancel: false,
        shell_kind: RemoteShellKind::Bash,
        shell_dialect: RemoteShellDialect::Posix,
    });
    let service = RemoteCommandSuggestionProvider::new(
        files,
        Arc::new(FakeRemoteConnections {
            host_id: test_host_id(),
            connect_calls: connect_calls.clone(),
            state,
        }),
        RemoteSuggestionPolicy::new(true),
    );
    let cancellation = CancellationToken::new();
    let worker_cancellation = cancellation.clone();
    let worker = tokio::spawn(async move {
        service
            .suggest(
                request("cd \u{6587}", vec![SuggestionProviderKind::RemotePath]),
                worker_cancellation,
            )
            .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(1), started.notified())
        .await
        .expect("remote file request started");
    cancellation.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .expect("cancelled provider joined within cleanup bound")
        .expect("provider task did not panic");

    assert!(matches!(result, Err(AppError::Cancelled { .. })));
    assert_eq!(list_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cancellation_observed.load(Ordering::SeqCst), 1);
    assert_eq!(connect_calls.load(Ordering::SeqCst), 0);
    assert_eq!(exec_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancellation_joins_and_closes_in_flight_ssh_exec() {
    let (service, _, exec_calls, connect_calls, state) = provider_with_shell(
        true,
        Arc::new(AtomicUsize::new(0)),
        RemoteShellKind::Bash,
        RemoteShellDialect::Posix,
        true,
    );
    let cancellation = CancellationToken::new();
    let worker_cancellation = cancellation.clone();
    let started = state.exec_started.clone();
    let worker = tokio::spawn(async move {
        service
            .suggest(
                request("vi", vec![SuggestionProviderKind::RemoteCommand]),
                worker_cancellation,
            )
            .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(1), started.notified())
        .await
        .expect("SSH exec task started");
    cancellation.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .expect("cancelled provider and exec task are joined")
        .expect("provider task did not panic");

    assert!(matches!(result, Err(AppError::Cancelled { .. })));
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(exec_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.lease_close_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn remote_command_cache_hit_skips_ssh_connect() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(true, list_calls.clone());

    let first = service
        .suggest(
            request("v", vec![SuggestionProviderKind::RemoteCommand]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        first
            .iter()
            .any(|candidate| candidate.display_text == "vim")
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(command_calls.load(Ordering::SeqCst), 1);

    for prefix in ["vi", "vim", "v"] {
        let cached = service
            .suggest(
                request(prefix, vec![SuggestionProviderKind::RemoteCommand]),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(
            cached
                .iter()
                .any(|candidate| candidate.display_text == "vim")
        );
    }
    assert_eq!(
        connect_calls.load(Ordering::SeqCst),
        1,
    );
    assert_eq!(command_calls.load(Ordering::SeqCst), 1);
    assert_eq!(list_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn git_reference_cache_hit_skips_ssh_connect() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(true, list_calls);

    let first = service
        .suggest(
            request("git checkout f", vec![SuggestionProviderKind::Git]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        first
            .iter()
            .any(|candidate| candidate.display_text == "feature/login")
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);

    let second = service
        .suggest(
            request("git checkout feat", vec![SuggestionProviderKind::Git]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        second
            .iter()
            .any(|candidate| candidate.display_text == "feature/login")
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(command_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn changing_cwd_via_cd_does_not_invalidate_remote_command_cache() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider(true, list_calls);

    let mut first = request("cd", vec![SuggestionProviderKind::RemoteCommand]);
    first.cwd = Some("/root".to_owned());
    let _ = service
        .suggest(first, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(command_calls.load(Ordering::SeqCst), 1);

    for cwd in ["/root/snap", "/root/snap/lxd", "/root/snap/lxd/41492"] {
        let mut next = request("vi", vec![SuggestionProviderKind::RemoteCommand]);
        next.cwd = Some(cwd.to_owned());
        let candidates = service
            .suggest(next, CancellationToken::new())
            .await
            .unwrap();
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.display_text == "vim"),
        );
    }

    assert_eq!(
        connect_calls.load(Ordering::SeqCst),
        1,
    );
    assert_eq!(
        command_calls.load(Ordering::SeqCst),
        1,
    );
}

#[tokio::test]
async fn unknown_remote_shell_is_cached_without_reconnecting_on_next_keystroke() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let (service, _, command_calls, connect_calls, _) = provider_with_shell(
        true,
        list_calls,
        RemoteShellKind::Unknown,
        RemoteShellDialect::Unknown,
        false,
    );

    for prefix in ["v", "vi", "vim"] {
        let mut query = request(prefix, vec![SuggestionProviderKind::RemoteCommand]);
        query.shell = Some("bash".to_owned());
        assert!(
            service
                .suggest(query, CancellationToken::new())
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        connect_calls.load(Ordering::SeqCst),
        1,
    );
    assert_eq!(command_calls.load(Ordering::SeqCst), 0);
}

struct FailingRemoteConnections {
    connect_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl RemoteConnectionService for FailingRemoteConnections {
    async fn connect(
        &self,
        _host_id: HostId,
        _intent: ConnectionIntent,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        self.connect_calls.fetch_add(1, Ordering::SeqCst);
        Err(AppError::infrastructure("SSH TCP connection failed"))
    }
}

#[tokio::test]
async fn host_failure_backoff_suppresses_repeated_ssh_connects() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let files = FileService::new(
        vec![Arc::new(FakeRemoteFiles {
            list_calls: list_calls.clone(),
            started: None,
            wait_for_cancel: false,
            cancellation_observed: None,
            listed_paths: None,
        })],
        Arc::new(FakeBookmarks),
    )
    .expect("fake file service is valid");
    let connect_calls = Arc::new(AtomicUsize::new(0));
    let service = RemoteCommandSuggestionProvider::new(
        files,
        Arc::new(FailingRemoteConnections {
            connect_calls: connect_calls.clone(),
        }),
        RemoteSuggestionPolicy::new(true),
    );

    assert!(
        service
            .suggest(
                request("v", vec![SuggestionProviderKind::RemoteCommand]),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);

    let _ = service
        .suggest(
            request("vi", vec![SuggestionProviderKind::RemoteCommand]),
            CancellationToken::new(),
        )
        .await;
    let _ = service
        .suggest(
            request("git checkout m", vec![SuggestionProviderKind::Git]),
            CancellationToken::new(),
        )
        .await;
    let _ = service
        .suggest(
            request("cd /etc/", vec![SuggestionProviderKind::RemotePath]),
            CancellationToken::new(),
        )
        .await;

    assert_eq!(
        connect_calls.load(Ordering::SeqCst),
        1,
    );
    assert_eq!(
        list_calls.load(Ordering::SeqCst),
        0,
    );
}

struct MixedPathRemoteConnections {
    host_id: HostId,
    connect_calls: Arc<AtomicUsize>,
    path_value: &'static str,
}

#[async_trait]
impl RemoteConnectionService for MixedPathRemoteConnections {
    async fn connect(
        &self,
        host_id: HostId,
        intent: ConnectionIntent,
        cancellation: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Test text 10"));
        }
        if host_id != self.host_id || intent != ConnectionIntent::Exec {
            return Err(AppError::invalid("Test text 11"));
        }
        self.connect_calls.fetch_add(1, Ordering::SeqCst);
        Ok(RemoteConnectionLease::new(Arc::new(
            MixedPathRemoteHandle {
                host_id,
                path_value: self.path_value,
            },
        )))
    }
}

struct MixedPathRemoteHandle {
    host_id: HostId,
    path_value: &'static str,
}

#[async_trait]
impl RemoteConnectionHandle for MixedPathRemoteHandle {
    fn host_id(&self) -> &HostId {
        &self.host_id
    }

    fn capabilities(&self) -> ConnectionCapabilities {
        ConnectionCapabilities::for_protocol(RemoteProtocol::Ssh)
    }

    fn shell_dialect(&self) -> RemoteShellDialect {
        RemoteShellDialect::Posix
    }

    fn shell_kind(&self) -> RemoteShellKind {
        RemoteShellKind::Bash
    }

    async fn open_terminal(
        &self,
        _request: TerminalOpenRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        Err(AppError::unsupported("terminal"))
    }

    async fn exec_stream(
        &self,
        request: dustterm_application::connections::ExecRequest,
        _cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        let stdout = if request.program == "printenv" && request.args == ["PATH"] {
            format!("{}\n", self.path_value).into_bytes()
        } else {
            Vec::new()
        };
        let mut events = VecDeque::new();
        if !stdout.is_empty() {
            events.push_back(CommandEvent::Stdout(stdout));
        }
        events.push_back(CommandEvent::Exited {
            code: Some(0),
            signal: None,
        });
        Ok(CommandStreamHandle::new(Box::new(FakeSuggestionStream {
            events,
            close_calls: Arc::new(AtomicUsize::new(0)),
        })))
    }

    async fn exec_shell(
        &self,
        _request: ShellScriptRequest,
        _cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        Err(AppError::unsupported("shell 2"))
    }

    async fn open_sftp(
        &self,
        _request: OpenSftpRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        Err(AppError::unsupported("FileService SFTP"))
    }

    async fn open_tunnel(
        &self,
        _request: TunnelRequest,
        _cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        Err(AppError::unsupported("Test text 13"))
    }

    async fn request_remote_forward(
        &self,
        _request: RemoteForwardRequest,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        Err(AppError::unsupported("Test text 14"))
    }

    async fn close_until(&self, _deadline: tokio::time::Instant, _reason: &str) -> AppResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn missing_path_directory_is_skipped_and_remaining_commands_are_cached() {
    let list_calls = Arc::new(AtomicUsize::new(0));
    let listed_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let files = FileService::new(
        vec![Arc::new(FakeRemoteFiles {
            list_calls: list_calls.clone(),
            started: None,
            wait_for_cancel: false,
            cancellation_observed: None,
            listed_paths: Some(listed_paths.clone()),
        })],
        Arc::new(FakeBookmarks),
    )
    .expect("fake file service is valid");
    let connect_calls = Arc::new(AtomicUsize::new(0));
    let service = RemoteCommandSuggestionProvider::new(
        files,
        Arc::new(MixedPathRemoteConnections {
            host_id: test_host_id(),
            connect_calls: connect_calls.clone(),
            path_value: "/missing-bin:/bin",
        }),
        RemoteSuggestionPolicy::new(true),
    );

    let first = service
        .suggest(
            request("vi", vec![SuggestionProviderKind::RemoteCommand]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        first
            .iter()
            .any(|candidate| candidate.display_text == "vim")
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        listed_paths.lock().unwrap().as_slice(),
        ["/missing-bin", "/bin"]
    );

    let second = service
        .suggest(
            request("vim", vec![SuggestionProviderKind::RemoteCommand]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        second
            .iter()
            .any(|candidate| candidate.display_text == "vim")
    );
    assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
    assert_eq!(list_calls.load(Ordering::SeqCst), 2);
}

struct CountingRemoteConnections {
    inner: Arc<dyn RemoteConnectionService>,
    connect_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl RemoteConnectionService for CountingRemoteConnections {
    async fn connect(
        &self,
        host_id: HostId,
        intent: ConnectionIntent,
        cancellation: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        self.connect_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.connect(host_id, intent, cancellation).await
    }
}

#[tokio::test]
#[ignore = "DUSTTERM_LIVE_CONFIG_ROOT and DUSTTERM_LIVE_HOST_ID"]
async fn live_ssh_host_suggestions_and_monitor_avoid_connection_storm() {
    use dustterm_application::{
        connections::{
            CredentialResolver, HostConnectionRepository, KnownHostsRepository,
            credentials::{CredentialService, CredentialVaultRepository},
            management::{HostManagementRepository, HostManagementService},
        },
        operations::{OperationsCommandExecutor, ServerInfoCollector, ServerInfoTier},
    };
    use dustterm_domain::{files::RemotePath, operations::ServerInfoTarget};
    use dustterm_infrastructure::{
        configuration::ConfigurationStore,
        connections::{
            KnownHostsStore, PooledRemoteConnectionService, RusshRemoteConnectionDependencies,
            RusshRemoteConnectionService, management::HostConfigurationRepository,
        },
        files::SftpFileProvider,
        operations::{StructuredOperationsCommandExecutor, SystemServerInfoCollector},
        vault::VaultStore,
    };

    let config_root = std::env::var_os("DUSTTERM_LIVE_CONFIG_ROOT")
        .expect("DUSTTERM_LIVE_CONFIG_ROOT must be set for live verification");
    let host_id_raw = std::env::var("DUSTTERM_LIVE_HOST_ID")
        .expect("DUSTTERM_LIVE_HOST_ID must be set for live verification");
    let host_id = HostId::parse(&host_id_raw).expect("valid live host id");

    let configuration =
        ConfigurationStore::initialize(std::path::Path::new(&config_root)).expect("init config");
    let storage = configuration.storage_coordinator();
    let vault = Arc::new(VaultStore::open(storage.clone()));
    let saved_hosts_repo = Arc::new(HostConfigurationRepository::new(configuration.clone()));
    let saved_hosts: Arc<dyn HostConnectionRepository> = saved_hosts_repo.clone();
    let known_hosts: Arc<dyn KnownHostsRepository> =
        Arc::new(KnownHostsStore::new(storage.clone(), false));
    let credentials: Arc<dyn CredentialResolver> = vault.clone();
    let credential_vault: Arc<dyn CredentialVaultRepository> = vault.clone();
    let host_management_repo: Arc<dyn HostManagementRepository> = saved_hosts_repo;
    let host_management = HostManagementService::with_credentials(
        host_management_repo,
        CredentialService::new(credential_vault),
    );

    let russh_backend = Arc::new(RusshRemoteConnectionService::new(
        RusshRemoteConnectionDependencies {
            hosts: saved_hosts.clone(),
            credentials,
            known_hosts,
        },
    ));
    let connect_calls = Arc::new(AtomicUsize::new(0));
    let counted_backend: Arc<dyn RemoteConnectionService> = Arc::new(CountingRemoteConnections {
        inner: russh_backend.clone(),
        connect_calls: connect_calls.clone(),
    });
    let pooled = Arc::new(PooledRemoteConnectionService::new(
        counted_backend,
        saved_hosts,
    ));
    let pooled_connections: Arc<dyn RemoteConnectionService> = pooled.clone();

    let sftp_provider: Arc<dyn FileAccessProvider> = Arc::new(
        SftpFileProvider::new(pooled_connections.clone())
            .with_host_management(host_management.clone()),
    );
    let files = FileService::new(vec![sftp_provider], Arc::new(FakeBookmarks)).expect("files");
    let suggestions = RemoteCommandSuggestionProvider::new(
        files.clone(),
        pooled_connections.clone(),
        RemoteSuggestionPolicy::new(true),
    )
    .with_host_management(host_management.clone());

    let make_live_request =
        |input: &str, cwd: &str, providers: Vec<SuggestionProviderKind>| CommandSuggestionRequest {
            input: input.to_owned(),
            cursor: input.chars().count(),
            target: CommandHistoryTarget::Ssh,
            session_id: Some("live-session".to_owned()),
            pane_id: None,
            profile_id: None,
            remote_host_id: Some(host_id.as_str().to_owned()),
            cwd: Some(cwd.to_owned()),
            shell: Some("bash".to_owned()),
            providers: Some(providers),
            limit: Some(20),
            mode: SuggestionQueryMode::Inline,
            generation: Some(1),
            context_key: Some("live-session:prompt:1".to_owned()),
        };

    let first = suggestions
        .suggest(
            make_live_request("sh", "/", vec![SuggestionProviderKind::RemoteCommand]),
            CancellationToken::new(),
        )
        .await
        .expect("live cold command suggestion succeeds");
    println!(
        "[live] cold command suggestions count={} sample={:?} connect_calls={}",
        first.len(),
        first
            .iter()
            .take(5)
            .map(|item| item.display_text.as_str())
            .collect::<Vec<_>>(),
        connect_calls.load(Ordering::SeqCst)
    );
    assert!(
        !first.is_empty(),
        "real POSIX host should return PATH executables"
    );
    assert_eq!(
        connect_calls.load(Ordering::SeqCst),
        1,
    );

    for (dir, prefix) in [
        ("/", "ls"),
        ("/tmp", "ca"),
        ("/usr", "sh"),
        ("/var", "ec"),
        ("/etc", "ps"),
    ] {
        let cmd_items = suggestions
            .suggest(
                make_live_request(prefix, dir, vec![SuggestionProviderKind::RemoteCommand]),
                CancellationToken::new(),
            )
            .await
            .expect("live warm command suggestion after cd succeeds");
        assert!(
            !cmd_items.is_empty(),
            "cached command prefix {prefix:?} in {dir} unexpectedly empty"
        );
        let _path_items = suggestions
            .suggest(
                make_live_request("cd ", dir, vec![SuggestionProviderKind::RemotePath]),
                CancellationToken::new(),
            )
            .await
            .expect("live path suggestion after cd succeeds");
        let listing = files
            .list_directory(
                CancellationToken::new(),
                FileEndpoint::Remote {
                    host_id: host_id.clone(),
                    path: RemotePath::parse(dir).expect("valid dir"),
                },
            )
            .await
            .expect("live SFTP follow-cwd listing succeeds");
        assert!(
            !listing.entries.is_empty(),
            "listing {dir} should not be empty"
        );
    }
    assert_eq!(
        connect_calls.load(Ordering::SeqCst),
        1,
    );

    let executor: Arc<dyn OperationsCommandExecutor> = Arc::new(
        StructuredOperationsCommandExecutor::new(pooled_connections.clone()),
    );
    let collector = SystemServerInfoCollector::new(executor, pooled_connections.clone());
    let target = ServerInfoTarget::Ssh {
        host_id: host_id.clone(),
    };
    match collector
        .collect(
            target.clone(),
            ServerInfoTier::Full,
            CancellationToken::new(),
        )
        .await
    {
        Ok(full_sample) => {
            let fast_sample = collector
                .collect(
                    target.clone(),
                    ServerInfoTier::Fast,
                    CancellationToken::new(),
                )
                .await
                .expect("live fast server info sample succeeds");
            println!(
                "[live] monitor host={:?} os={:?} cpu={:?}% mem={:?}/{:?} total_connects={}",
                full_sample.hostname,
                full_sample.operating_system,
                fast_sample.cpu.usage_percent,
                fast_sample.memory.used_bytes,
                fast_sample.memory.total_bytes,
                connect_calls.load(Ordering::SeqCst)
            );
        }
        Err(error) => {
            println!(
                "[live] monitor skipped on non-Linux host ({}) total_connects={}",
                error.public_code().as_str(),
                connect_calls.load(Ordering::SeqCst)
            );
        }
    }
    assert_eq!(
        connect_calls.load(Ordering::SeqCst),
        1,
    );

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let (collector_res, suggestions_res, pool_res, backend_res) = tokio::join!(
        collector.shutdown_until(deadline),
        suggestions.shutdown_until(deadline),
        pooled.shutdown_until(deadline),
        russh_backend.shutdown_until(deadline),
    );
    collector_res.expect("monitor collector shuts down cleanly");
    suggestions_res.expect("suggestion provider shuts down cleanly");
    pool_res.expect("pooled ssh shuts down cleanly");
    backend_res.expect("russh backend closes cleanly");
    let cleanup_status = russh_backend.cleanup_status();
    assert_eq!(cleanup_status.pending_handshakes, 0);
    assert_eq!(cleanup_status.reserved_route_owners, 0);
}
