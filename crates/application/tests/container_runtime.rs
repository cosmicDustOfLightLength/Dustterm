
use std::{
    collections::BTreeMap,
    ffi::OsString,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    operations::{
        CommandExecutionLimits, CommandExecutionResult, CommandExecutionTarget, CommandInvocation,
        ContainerRuntimeService, ContainerStageCleanupCapability, ContainerStageCleanupRequest,
        OperationsCommandExecutor, OperationsCommandStream,
    },
    sessions::{
        CreateSessionRequest, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot,
        RenderSnapshotRequest, ScrollRequest, SessionDeadline, SessionFilter,
        SessionRuntimeMetadata, SessionService, SessionSubscription, ShellCommandOutcome,
        ShellCommandRequest, TerminalInputEvent, TerminalPalette, TerminalSearchRequest,
        TerminalSearchResult, TerminalSelection, UiCommandLineRequest, UiSessionBinding,
    },
};
use dustterm_domain::{
    files::ContainerRuntime,
    identity::{HostId, SessionId},
    operations::{
        ComposeAction, ComposeProjectTarget, ContainerListQuery, ContainerStatus, ContainerTarget,
    },
    sessions::{
        LocalSessionTarget, SessionInfo, SessionLifecycle, SessionOwner, SessionTarget,
        SshInitialCommand, SshSessionTarget, TerminalSize,
    },
};
use tokio_util::sync::CancellationToken;

struct FixedCommandOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit_code: Option<i32>,
    invocations: Mutex<Vec<(CommandExecutionTarget, CommandInvocation)>>,
}

impl FixedCommandOutput {
    fn new(stdout: impl Into<Vec<u8>>) -> Self {
        Self::with_exit_code(stdout, Some(0))
    }

    fn with_exit_code(stdout: impl Into<Vec<u8>>, exit_code: Option<i32>) -> Self {
        Self::with_result(stdout, Vec::new(), exit_code)
    }

    fn with_result(
        stdout: impl Into<Vec<u8>>,
        stderr: impl Into<Vec<u8>>,
        exit_code: Option<i32>,
    ) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: stderr.into(),
            exit_code,
            invocations: Mutex::new(Vec::new()),
        }
    }

    fn invocations(&self) -> Vec<(CommandExecutionTarget, CommandInvocation)> {
        self.invocations
            .lock()
            .expect("command fixture mutex should not be poisoned")
            .clone()
    }
}

#[async_trait]
impl OperationsCommandExecutor for FixedCommandOutput {
    async fn execute(
        &self,
        target: CommandExecutionTarget,
        invocation: CommandInvocation,
        _limits: CommandExecutionLimits,
        _cancel: CancellationToken,
    ) -> AppResult<CommandExecutionResult> {
        self.invocations
            .lock()
            .expect("command fixture mutex should not be poisoned")
            .push((target, invocation));
        Ok(CommandExecutionResult {
            stdout: self.stdout.clone(),
            stderr: self.stderr.clone(),
            exit_code: self.exit_code,
            truncated: false,
            input_complete: true,
        })
    }

    async fn execute_stream(
        &self,
        _target: CommandExecutionTarget,
        _invocation: CommandInvocation,
        _limits: CommandExecutionLimits,
        _cancel: CancellationToken,
    ) -> AppResult<OperationsCommandStream> {
        Err(AppError::unsupported(
            "container list fixture has no stream",
        ))
    }

    fn reserve_container_stage_cleanup(
        &self,
        _request: ContainerStageCleanupRequest,
    ) -> AppResult<Arc<dyn ContainerStageCleanupCapability>> {
        Err(AppError::unsupported(
            "container list fixture has no staging",
        ))
    }

    fn begin_shutdown(&self, _deadline: tokio::time::Instant) {}

    async fn shutdown_until(&self, _deadline: tokio::time::Instant) -> AppResult<()> {
        Ok(())
    }
}

type CapturedSessionCreate = Arc<Mutex<Option<(CreateSessionRequest, CancellationToken)>>>;

#[derive(Default)]
struct UnusedSessions {
    captured_create: Option<CapturedSessionCreate>,
}

#[async_trait]
impl SessionService for UnusedSessions {
    async fn create(&self, _request: CreateSessionRequest) -> AppResult<SessionInfo> {
        unused_session_api()
    }

    async fn create_cancellable(
        &self,
        request: CreateSessionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        let Some(captured_create) = &self.captured_create else {
            return unused_session_api();
        };
        *captured_create
            .lock()
            .expect("session request capture mutex should not be poisoned") =
            Some((request.clone(), cancellation));
        Ok(SessionInfo {
            session_id: SessionId::new(),
            target: request.target,
            owner: request.owner,
            size: request.size,
            lifecycle: SessionLifecycle::Running,
            exit_status: None,
        })
    }

    async fn list(&self, _filter: SessionFilter) -> AppResult<Vec<SessionInfo>> {
        unused_session_api()
    }

    async fn runtime_metadata(&self, _session_id: SessionId) -> AppResult<SessionRuntimeMetadata> {
        unused_session_api()
    }

    async fn write(&self, _session_id: SessionId, _bytes: Vec<u8>) -> AppResult<()> {
        unused_session_api()
    }

    async fn write_input(
        &self,
        _session_id: SessionId,
        _event: TerminalInputEvent,
    ) -> AppResult<()> {
        unused_session_api()
    }

    async fn submit_ui_command_line(
        &self,
        _request: UiCommandLineRequest,
    ) -> AppResult<dustterm_application::sessions::TerminalCommandContext> {
        unused_session_api()
    }

    async fn resize(&self, _session_id: SessionId, _size: TerminalSize) -> AppResult<()> {
        unused_session_api()
    }

    async fn render_snapshot(
        &self,
        _session_id: SessionId,
        _request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        unused_session_api()
    }

    async fn set_palette(
        &self,
        _session_id: SessionId,
        _palette: TerminalPalette,
    ) -> AppResult<()> {
        unused_session_api()
    }

    async fn set_scrollback_limit(
        &self,
        _session_id: SessionId,
        _lines: usize,
    ) -> AppResult<usize> {
        unused_session_api()
    }

    async fn plaintext_snapshot(
        &self,
        _session_id: SessionId,
        _request: PlainTextSnapshotRequest,
    ) -> AppResult<PlainTextSnapshot> {
        unused_session_api()
    }

    async fn scroll(&self, _session_id: SessionId, _request: ScrollRequest) -> AppResult<()> {
        unused_session_api()
    }

    async fn scroll_ui(
        &self,
        _binding: UiSessionBinding,
        _request: ScrollRequest,
    ) -> AppResult<()> {
        unused_session_api()
    }

    async fn set_selection(
        &self,
        _session_id: SessionId,
        _selection: Option<TerminalSelection>,
    ) -> AppResult<()> {
        unused_session_api()
    }

    async fn selected_text(&self, _session_id: SessionId) -> AppResult<Option<String>> {
        unused_session_api()
    }

    async fn search(
        &self,
        _session_id: SessionId,
        _request: TerminalSearchRequest,
    ) -> AppResult<TerminalSearchResult> {
        unused_session_api()
    }

    async fn reconnect_cancellable(
        &self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unused_session_api()
    }

    async fn close(&self, _session_id: SessionId) -> AppResult<()> {
        unused_session_api()
    }

    async fn close_until(
        &self,
        _session_id: SessionId,
        _deadline: SessionDeadline,
    ) -> AppResult<()> {
        unused_session_api()
    }

    async fn close_all(&self) -> AppResult<()> {
        unused_session_api()
    }

    async fn subscribe(&self, _session_id: SessionId) -> AppResult<SessionSubscription> {
        unused_session_api()
    }

    async fn execute_shell_command(
        &self,
        _request: ShellCommandRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<ShellCommandOutcome> {
        unused_session_api()
    }
}

fn unused_session_api<T>() -> AppResult<T> {
    Err(AppError::unsupported(
        "container list fixture does not use sessions",
    ))
}

fn service_with_session_capture() -> (
    ContainerRuntimeService,
    CapturedSessionCreate,
    Arc<FixedCommandOutput>,
) {
    let executor = Arc::new(FixedCommandOutput::new(Vec::new()));
    let captured_create = Arc::new(Mutex::new(None));
    let sessions = Arc::new(UnusedSessions {
        captured_create: Some(captured_create.clone()),
    });
    (
        ContainerRuntimeService::new(executor.clone(), sessions),
        captured_create,
        executor,
    )
}

#[tokio::test]
async fn open_logs_preserves_local_and_ssh_targets_owner_size_and_cancellation() {
    let (service, captured_create, executor) = service_with_session_capture();
    let size = TerminalSize::new(104, 32, 0, 0).unwrap();
    let owner = SessionOwner::Service {
        name: "container logs fixture".to_owned(),
    };
    let container_id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let remote_host = HostId::new();

    for (runtime, host_id) in [
        (ContainerRuntime::Docker, None),
        (ContainerRuntime::Podman, Some(remote_host.clone())),
    ] {
        let cancellation = CancellationToken::new();
        let info = service
            .open_logs(
                ContainerTarget {
                    host_id: host_id.clone(),
                    runtime,
                    container_id: container_id.to_owned(),
                },
                owner.clone(),
                size,
                cancellation.clone(),
            )
            .await
            .expect("fake session service should return its captured log session");

        let (request, received_cancellation) = captured_create
            .lock()
            .expect("session request capture mutex should not be poisoned")
            .take()
            .expect("open_logs should create one cancellable session");
        let program = match runtime {
            ContainerRuntime::Docker => "docker",
            ContainerRuntime::Podman => "podman",
        };
        let arguments = ["logs", "--tail", "200", "-f", container_id];
        let expected_target = match host_id {
            None => SessionTarget::Local(LocalSessionTarget {
                program: OsString::from(program),
                args: arguments.into_iter().map(OsString::from).collect(),
                working_directory: None,
                environment: BTreeMap::new(),
            }),
            Some(host_id) => SessionTarget::Ssh(SshSessionTarget {
                host_id,
                working_directory: None,
                command: Some(SshInitialCommand::Process {
                    program: program.to_owned(),
                    args: arguments.into_iter().map(str::to_owned).collect(),
                }),
            }),
        };
        assert_eq!(request.target, expected_target);
        assert_eq!(request.owner, owner);
        assert_eq!(request.size, size);
        assert_eq!(request.initial_palette, None);
        assert_eq!(info.target, expected_target);
        assert_eq!(info.owner, owner);
        assert_eq!(info.size, size);

        cancellation.cancel();
        assert!(received_cancellation.is_cancelled());
    }

    assert!(executor.invocations().is_empty());
}

#[tokio::test]
async fn docker_ndjson_maps_string_names_labels_and_ports() {
    let stdout = concat!(
        "{\"ID\":\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\",",
        "\"Names\":\"docker-web\",\"Image\":\"nginx:latest\",\"Status\":\"Up 2 minutes\",",
        "\"Ports\":\"0.0.0.0:8080->80/tcp, :::8443->443/tcp\",",
        "\"Labels\":\"com.docker.compose.project=demo,com.docker.compose.service=web,",
        "com.docker.compose.project.working_dir=/srv/demo,",
        "com.docker.compose.project.config_files=/srv/demo/compose.yml,/srv/demo/override.yml,",
        "com.docker.compose.config_files=/legacy/compose.yml\"}\n",
        "\n",
        "{\"ID\":\"1123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\",",
        "\"Names\":\"docker-worker\",\"Image\":\"busybox:latest\",\"Status\":\"Exited (0)\",",
        "\"Ports\":\"\",\"Labels\":\"\"}"
    );
    let (service, executor) = service(stdout.as_bytes());

    let rows = service
        .list(query(ContainerRuntime::Docker), CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "docker-web");
    assert_eq!(rows[0].image, "nginx:latest");
    assert_eq!(rows[0].status, ContainerStatus::Running);
    assert_eq!(
        rows[0].ports,
        vec![
            "0.0.0.0:8080->80/tcp".to_owned(),
            ":::8443->443/tcp".to_owned(),
        ]
    );
    assert_eq!(
        rows[0].compose.as_ref().unwrap().config_files,
        vec![
            "/srv/demo/compose.yml".to_owned(),
            "/srv/demo/override.yml".to_owned(),
        ]
    );
    assert_eq!(
        rows[0].compose.as_ref().unwrap().working_dir.as_deref(),
        Some("/srv/demo")
    );
    assert_eq!(rows[1].status, ContainerStatus::Exited);
    assert!(rows[1].labels.is_empty());
    assert_list_invocation(&executor, ContainerRuntime::Docker);
}

#[tokio::test]
async fn podman_array_maps_null_and_populated_runtime_fields() {
    let stdout = br#"[
      {
        "Id":"2123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "Names":["stopped-fixture"],
        "Image":"docker.io/library/alpine:latest",
        "Status":"Exited (137) 5 minutes ago",
        "Labels":{"dustterm.acceptance.fixture":"container-list-shape"},
        "Ports":null
      },
      {
        "Id":"3123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "Names":["podman-web","web-alias"],
        "Image":"docker.io/library/nginx:latest",
        "Status":"Up 6 minutes",
        "Labels":{
          "com.docker.compose.project":"demo",
          "com.docker.compose.service":"web",
          "com.docker.compose.project.working_dir":"/srv/demo",
          "com.docker.compose.config_files":"/srv/demo/compose.yml,/srv/demo/override.yml"
        },
        "Ports":[
          {"hostPort":8080,"containerPort":80,"protocol":"tcp","hostIP":"0.0.0.0"},
          {"hostPort":8443,"containerPort":443,"protocol":"tcp","hostIP":"::"},
          {"hostPort":8081,"containerPort":81,"protocol":"tcp","hostIP":""}
        ]
      },
      {
        "Id":"4123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "Names":["podman-no-mappings"],
        "Image":"docker.io/library/alpine:latest",
        "Status":"Created",
        "Labels":null,
        "Ports":[]
      }
    ]"#;
    let (service, executor) = service(stdout);

    let rows = service
        .list(query(ContainerRuntime::Podman), CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].name, "stopped-fixture");
    assert_eq!(rows[0].status, ContainerStatus::Exited);
    assert!(rows[0].ports.is_empty());
    assert_eq!(
        rows[0].labels,
        [(
            "dustterm.acceptance.fixture".to_owned(),
            "container-list-shape".to_owned()
        )]
    );
    assert_eq!(rows[1].name, "podman-web, web-alias");
    assert_eq!(rows[1].status, ContainerStatus::Running);
    assert_eq!(
        rows[1].ports,
        vec![
            "0.0.0.0:8080->80/tcp".to_owned(),
            "[::]:8443->443/tcp".to_owned(),
            "0.0.0.0:8081->81/tcp".to_owned(),
        ]
    );
    assert_eq!(
        rows[1].compose.as_ref().unwrap().config_files,
        vec![
            "/srv/demo/compose.yml".to_owned(),
            "/srv/demo/override.yml".to_owned(),
        ]
    );
    assert_eq!(
        rows[1].compose.as_ref().unwrap().working_dir.as_deref(),
        Some("/srv/demo")
    );
    assert_list_invocation(&executor, ContainerRuntime::Podman);
    assert_eq!(rows[2].name, "podman-no-mappings");
    assert!(rows[2].labels.is_empty());
    assert!(rows[2].ports.is_empty());
}

#[tokio::test]
async fn inspect_labels_share_the_exact_target_and_preserve_the_external_projection() {
    let stdout = br#"[{"Id":"0123456789abcdef","Name":"/fixture","Config":{"Image":"alpine","Labels":{"fixture.owner":"right-rail","fixture.kind":"inspect"}},"State":{"Status":"running","Running":true}}]"#;
    let (service, _) = service(stdout);
    let target = ContainerTarget {
        host_id: Some(HostId::new()),
        runtime: ContainerRuntime::Docker,
        container_id: "0123456789abcdef".to_owned(),
    };
    let details = service
        .inspect(target.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(details.target, target);
    assert_eq!(
        details.labels,
        vec![
            ("fixture.kind".to_owned(), "inspect".to_owned()),
            ("fixture.owner".to_owned(), "right-rail".to_owned()),
        ]
    );
    let serialized = serde_json::to_value(&details).unwrap();
    assert!(serialized.get("labels").is_none());
    let restored: dustterm_domain::operations::ContainerInspect =
        serde_json::from_value(serialized).unwrap();
    assert!(restored.labels.is_empty());
    assert_eq!(restored.target, details.target);
}

#[tokio::test]
async fn empty_runtime_outputs_return_an_empty_list() {
    let (docker, docker_executor) = service(b" \n\t");
    let (podman, podman_executor) = service(b"[]\n");

    assert!(
        docker
            .list(query(ContainerRuntime::Docker), CancellationToken::new())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        podman
            .list(query(ContainerRuntime::Podman), CancellationToken::new())
            .await
            .unwrap()
            .is_empty()
    );
    assert_list_invocation(&docker_executor, ContainerRuntime::Docker);
    assert_list_invocation(&podman_executor, ContainerRuntime::Podman);
}

#[tokio::test]
async fn malformed_rows_and_podman_field_shapes_are_rejected() {
    let (docker, _) = service(
        br#"{"ID":"4123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","Names":"ok","Image":"busybox","Status":"Up 1 second","Ports":"","Labels":""}
{"ID":"bad"}"#,
    );
    let (podman_names_error, _) = service(
        br#"[{"Id":"5123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","Names":"not-an-array","Image":"busybox","Status":"Up 1 second","Labels":{},"Ports":[]}]"#,
    );
    let (podman_ports_error, _) = service(
        br#"[{"Id":"6123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","Names":["bad-ports"],"Image":"busybox","Status":"Up 1 second","Labels":null,"Ports":{"containerPort":80}}]"#,
    );

    let docker_error = docker
        .list(query(ContainerRuntime::Docker), CancellationToken::new())
        .await
        .unwrap_err();
    let podman_names_error = podman_names_error
        .list(query(ContainerRuntime::Podman), CancellationToken::new())
        .await
        .unwrap_err();
    let podman_ports_error = podman_ports_error
        .list(query(ContainerRuntime::Podman), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(
        docker_error.public_code(),
        dustterm_application::PublicErrorCode::Infrastructure
    );
    assert_eq!(
        podman_names_error.public_code(),
        dustterm_application::PublicErrorCode::Infrastructure
    );
    assert_eq!(
        podman_ports_error.public_code(),
        dustterm_application::PublicErrorCode::Infrastructure
    );
}

#[tokio::test]
async fn nonzero_runtime_exit_rejects_empty_or_whitespace_output() {
    for (runtime, stdout) in [
        (ContainerRuntime::Docker, &b""[..]),
        (ContainerRuntime::Docker, &b" \n\t"[..]),
        (ContainerRuntime::Podman, &b""[..]),
        (ContainerRuntime::Podman, &b" \n\t"[..]),
    ] {
        let (service, _) = service_with_exit_code(stdout, Some(17));
        let error = service
            .list(query(runtime), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(
            error.public_code(),
            dustterm_application::PublicErrorCode::RemoteExit
        );
    }
}

#[tokio::test]
async fn nonzero_runtime_exit_precedes_valid_json_parsing() {
    let docker_json = br#"{"ID":"7123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","Names":"docker-web","Image":"nginx:latest","Status":"Up 1 minute","Ports":"","Labels":""}"#;
    let podman_json = br#"[{"Id":"8123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","Names":["podman-web"],"Image":"nginx:latest","Status":"Up 1 minute","Ports":null,"Labels":{}}]"#;

    for (runtime, stdout) in [
        (ContainerRuntime::Docker, &docker_json[..]),
        (ContainerRuntime::Podman, &podman_json[..]),
    ] {
        let (service, _) = service_with_exit_code(stdout, Some(17));
        let error = service
            .list(query(runtime), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(
            error.public_code(),
            dustterm_application::PublicErrorCode::RemoteExit
        );
    }
}

#[tokio::test]
async fn the_reason_why_docker_refuses_is_told() {
    let message = |stderr: &'static str, code, runtime| async move {
        let (service, _) = service_with_result(b"", stderr.as_bytes(), Some(code));
        let error = service
            .list(query(runtime), CancellationToken::new())
            .await
            .expect_err("refused");
        assert_eq!(error.public_code(), dustterm_application::PublicErrorCode::RemoteExit);
        error.public_message()
    };
    let docker = ContainerRuntime::Docker;
    assert!(message("sh: docker: not found", 127, docker).await.starts_with("Docker is not installed"));
    assert!(
        message("sh: podman: not found", 127, ContainerRuntime::Podman)
            .await
            .starts_with("Podman is not installed")
    );
    for denied in [
        "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock",
        "Got permission denied while trying to connect to the Docker daemon socket",
    ] {
        assert!(message(denied, 1, docker).await.contains("group docker"));
    }
    for stopped in [
        "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
        "failed to connect to the docker API at unix:///var/run/docker.sock; check if the path is correct",
        "error during connect: open //./pipe/docker_engine: The system cannot find the file specified.",
    ] {
        assert!(message(stopped, 1, docker).await.ends_with("not running on this host"));
    }
    assert_eq!(message("something else", 1, docker).await, "The remote command exited");
}

#[tokio::test]
async fn podman_cgroup_v2_stats_failure_has_specific_safe_message() {
    let stderr = b"Container stats resource only available for cgroup v2\r\n";
    let (service, executor) = service_with_result(b"", stderr, Some(125));
    let error = service
        .stats(
            container_target(ContainerRuntime::Podman),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::RemoteExit
    );
    assert_eq!(
        error.public_message(),
        "Podman container statistics are unavailable: this environment needs cgroup v2"
    );
    let calls = executor.invocations();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].1.arguments,
        vec![
            "stats".to_owned(),
            "--no-stream".to_owned(),
            "--format".to_owned(),
            "{{json .}}".to_owned(),
            "fixture-container".to_owned(),
        ]
    );
}

#[tokio::test]
async fn podman_cli_error_prefix_keeps_specific_stats_message() {
    let stderr = b"Error: Container stats resource only available for cgroup v2\r\n";
    let (service, _) = service_with_result(b"", stderr, Some(125));
    let error = service
        .stats(
            container_target(ContainerRuntime::Podman),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::RemoteExit
    );
    assert_eq!(
        error.public_message(),
        "Podman container statistics are unavailable: this environment needs cgroup v2"
    );
}

#[tokio::test]
async fn stats_capability_classification_rejects_other_runtime_codes_and_text() {
    let cases = [
        (
            ContainerRuntime::Docker,
            Some(125),
            &b"Container stats resource only available for cgroup v2"[..],
        ),
        (
            ContainerRuntime::Docker,
            Some(125),
            &b"Error: Container stats resource only available for cgroup v2"[..],
        ),
        (
            ContainerRuntime::Podman,
            Some(124),
            &b"Container stats resource only available for cgroup v2"[..],
        ),
        (
            ContainerRuntime::Podman,
            Some(125),
            &b"Container stats resource only available for cgroup v2\nextra diagnostic"[..],
        ),
        (
            ContainerRuntime::Podman,
            Some(125),
            &b"Error: Error: Container stats resource only available for cgroup v2"[..],
        ),
        (
            ContainerRuntime::Podman,
            Some(125),
            &b"Error: Container stats resource only available for cgroup v2\nextra diagnostic"[..],
        ),
        (
            ContainerRuntime::Podman,
            Some(125),
            &b"permission denied"[..],
        ),
    ];

    for (runtime, exit_code, stderr) in cases {
        let (service, _) = service_with_result(b"", stderr, exit_code);
        let error = service
            .stats(container_target(runtime), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(
            error.public_code(),
            dustterm_application::PublicErrorCode::RemoteExit
        );
        assert_eq!(error.public_message(), "The remote command exited");
    }
}

fn query(runtime: ContainerRuntime) -> ContainerListQuery {
    ContainerListQuery {
        host_id: None,
        runtime,
        include_stopped: true,
    }
}

#[tokio::test]
async fn compose_stop_and_down_are_distinct_and_removed_project_remains_startable() {
    let (service, executor) = service(b"");
    let target = ComposeProjectTarget {
        host_id: None,
        runtime: ContainerRuntime::Docker,
        project: "fixture".to_owned(),
        working_dir: "/srv/fixture".to_owned(),
        config_files: vec!["compose.yml".to_owned(), "compose.override.yml".to_owned()],
    };
    for action in [ComposeAction::Stop, ComposeAction::Down, ComposeAction::Up] {
        service
            .compose_action(target.clone(), action, CancellationToken::new())
            .await
            .unwrap();
    }
    let calls = executor.invocations();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].1.arguments.last().unwrap(), "stop");
    assert_eq!(calls[1].1.arguments.last().unwrap(), "down");
    assert_eq!(
        &calls[2].1.arguments[calls[2].1.arguments.len() - 2..],
        ["up", "--detach"]
    );
    for (_, invocation) in &calls {
        assert_eq!(
            invocation.working_directory.as_deref(),
            Some("/srv/fixture")
        );
        assert_eq!(
            &invocation.arguments[..7],
            [
                "compose",
                "--project-name",
                "fixture",
                "--file",
                "compose.yml",
                "--file",
                "compose.override.yml"
            ],
        );
        assert!(
            !invocation
                .arguments
                .iter()
                .any(|argument| argument == "--volumes" || argument == "-v")
        );
    }
    assert_eq!(
        service
            .known_compose_projects(&None, ContainerRuntime::Docker)
            .unwrap(),
        vec![target]
    );
    assert!(
        service
            .known_compose_projects(&None, ContainerRuntime::Podman)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn compose_catalog_keeps_complete_target_identity() {
    let (service, _) = service(b"");
    let first = ComposeProjectTarget {
        host_id: None,
        runtime: ContainerRuntime::Docker,
        project: "same-name".to_owned(),
        working_dir: "/srv/first".to_owned(),
        config_files: vec!["a.yml".to_owned(), "b.yml".to_owned()],
    };
    let mut second = first.clone();
    second.working_dir = "/srv/second".to_owned();
    let mut third = first.clone();
    third.config_files.reverse();
    for target in [&first, &second, &third] {
        service
            .compose_action(
                target.clone(),
                ComposeAction::Down,
                CancellationToken::new(),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        service
            .known_compose_projects(&None, ContainerRuntime::Docker)
            .unwrap(),
        vec![first, second, third]
    );
}

fn container_target(runtime: ContainerRuntime) -> ContainerTarget {
    ContainerTarget {
        host_id: None,
        runtime,
        container_id: "fixture-container".to_owned(),
    }
}

fn service(stdout: &[u8]) -> (ContainerRuntimeService, Arc<FixedCommandOutput>) {
    let executor = Arc::new(FixedCommandOutput::new(stdout.to_vec()));
    (
        ContainerRuntimeService::new(executor.clone(), Arc::new(UnusedSessions::default())),
        executor,
    )
}

fn service_with_exit_code(
    stdout: &[u8],
    exit_code: Option<i32>,
) -> (ContainerRuntimeService, Arc<FixedCommandOutput>) {
    let executor = Arc::new(FixedCommandOutput::with_exit_code(
        stdout.to_vec(),
        exit_code,
    ));
    (
        ContainerRuntimeService::new(executor.clone(), Arc::new(UnusedSessions::default())),
        executor,
    )
}

fn service_with_result(
    stdout: &[u8],
    stderr: &[u8],
    exit_code: Option<i32>,
) -> (ContainerRuntimeService, Arc<FixedCommandOutput>) {
    let executor = Arc::new(FixedCommandOutput::with_result(
        stdout.to_vec(),
        stderr.to_vec(),
        exit_code,
    ));
    (
        ContainerRuntimeService::new(executor.clone(), Arc::new(UnusedSessions::default())),
        executor,
    )
}

fn assert_list_invocation(executor: &FixedCommandOutput, runtime: ContainerRuntime) {
    let calls = executor.invocations();
    assert_eq!(calls.len(), 1);
    let (target, invocation) = &calls[0];
    assert_eq!(target, &CommandExecutionTarget::Local);
    assert_eq!(
        invocation.program.as_str(),
        match runtime {
            ContainerRuntime::Docker => "docker",
            ContainerRuntime::Podman => "podman",
        }
    );
    assert_eq!(
        invocation.arguments,
        vec![
            "ps".to_owned(),
            "--no-trunc".to_owned(),
            "--all".to_owned(),
            "--format".to_owned(),
            "{{json .}}".to_owned(),
        ]
    );
}
