//! Docker and Podman use cases. Calls use structured arguments; interactive exec goes to the shared
//! sessions.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dustterm_domain::{
    operations::{
        ComposeAction, ComposeActionReceipt, ComposeMetadata, ComposeProjectTarget,
        ContainerAction, ContainerInspect, ContainerListQuery, ContainerMutationReceipt,
        ContainerRuntime, ContainerStats, ContainerStatus, ContainerSummary, ContainerTarget,
    },
    sessions::{
        ContainerSessionTarget as SessionContainerTarget, SessionInfo, SessionOwner, SessionTarget,
        TerminalSize,
    },
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    AppError, AppResult, PublicErrorCode,
    sessions::{CreateSessionRequest, SessionService},
};

use super::{
    CommandExecutionLimits, CommandExecutionTarget, CommandInvocation, OperationsCommandExecutor,
    execute_with_deadline, runtime_program,
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const JSON_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const LOG_OUTPUT_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct ContainerRuntimeService {
    commands: Arc<dyn OperationsCommandExecutor>,
    sessions: Arc<dyn SessionService>,
    compose_projects: Arc<Mutex<Vec<ComposeProjectTarget>>>,
}

impl ContainerRuntimeService {
    pub async fn open_logs(
        &self,
        target: ContainerTarget,
        owner: SessionOwner,
        size: TerminalSize,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        validate_container_id(&target.container_id)?;
        let program = runtime_program(target.runtime).to_owned();
        let args = vec![
            "logs".to_owned(),
            "--tail".to_owned(),
            "200".to_owned(),
            "-f".to_owned(),
            target.container_id,
        ];
        let target = if let Some(host_id) = target.host_id {
            SessionTarget::Ssh(dustterm_domain::sessions::SshSessionTarget {
                host_id,
                working_directory: None,
                command: Some(dustterm_domain::sessions::SshInitialCommand::Process {
                    program,
                    args,
                }),
            })
        } else {
            SessionTarget::Local(dustterm_domain::sessions::LocalSessionTarget {
                program: program.into(),
                args: args.into_iter().map(Into::into).collect(),
                working_directory: None,
                environment: Default::default(),
            })
        };
        self.sessions
            .create_cancellable(
                CreateSessionRequest {
                    target,
                    owner,
                    size,
                    initial_palette: None,
                },
                cancellation,
            )
            .await
    }

    pub fn new(
        commands: Arc<dyn OperationsCommandExecutor>,
        sessions: Arc<dyn SessionService>,
    ) -> Self {
        Self {
            commands,
            sessions,
            compose_projects: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub async fn list(
        &self,
        query: ContainerListQuery,
        cancel: CancellationToken,
    ) -> AppResult<Vec<ContainerSummary>> {
        let mut arguments = vec!["ps".to_owned(), "--no-trunc".to_owned()];
        if query.include_stopped {
            arguments.push("--all".to_owned());
        }
        arguments.extend(["--format".to_owned(), "{{json .}}".to_owned()]);
        let host_id = query.host_id.clone();
        let output = self
            .execute_runtime(
                host_id.clone(),
                query.runtime,
                arguments,
                JSON_OUTPUT_LIMIT,
                cancel,
            )
            .await?;
        ensure_complete(&output)?;
        ensure_success(&output, query.runtime)?;
        let containers = parse_container_list_output(&output.stdout, host_id, query.runtime)?;
        for container in &containers {
            let Some(metadata) = container.compose.as_ref() else {
                continue;
            };
            let (Some(project), Some(working_dir)) =
                (metadata.project.as_ref(), metadata.working_dir.as_ref())
            else {
                continue;
            };
            let target = ComposeProjectTarget {
                host_id: container.target.host_id.clone(),
                runtime: container.target.runtime,
                project: project.clone(),
                working_dir: working_dir.clone(),
                config_files: metadata.config_files.clone(),
            };
            if validate_compose_target(&target).is_ok() {
                self.remember_compose_project(target)?;
            }
        }
        Ok(containers)
    }

    pub fn known_compose_projects(
        &self,
        host_id: &Option<dustterm_domain::identity::HostId>,
        runtime: ContainerRuntime,
    ) -> AppResult<Vec<ComposeProjectTarget>> {
        let projects = self
            .compose_projects
            .lock()
            .map_err(|_| AppError::infrastructure("The Compose project directory is unavailable"))?;
        Ok(projects
            .iter()
            .filter(|target| &target.host_id == host_id && target.runtime == runtime)
            .cloned()
            .collect())
    }

    fn remember_compose_project(&self, target: ComposeProjectTarget) -> AppResult<()> {
        let mut projects = self
            .compose_projects
            .lock()
            .map_err(|_| AppError::infrastructure("The Compose project directory is unavailable"))?;
        if !projects.contains(&target) {
            if projects.len() >= 2048 {
                return Err(AppError::conflict(
                    "The Compose project catalog is full; restart and read the target again",
                ));
            }
            projects.push(target);
        }
        Ok(())
    }

    pub async fn inspect(
        &self,
        target: ContainerTarget,
        cancel: CancellationToken,
    ) -> AppResult<ContainerInspect> {
        validate_container_id(&target.container_id)?;
        let output = self
            .execute_runtime(
                target.host_id.clone(),
                target.runtime,
                vec![
                    "inspect".to_owned(),
                    "--type".to_owned(),
                    "container".to_owned(),
                    target.container_id.clone(),
                ],
                JSON_OUTPUT_LIMIT,
                cancel,
            )
            .await?;
        ensure_complete(&output)?;
        ensure_success(&output, target.runtime)?;
        let document: Value = serde_json::from_slice(&output.stdout)
            .map_err(|_| AppError::infrastructure("The container inspect result could not be parsed"))?;
        let item = document
            .as_array()
            .and_then(|items| items.first())
            .ok_or_else(|| AppError::not_found("The container does not exist"))?;
        parse_container_inspect(item, target)
    }

    pub async fn stats(
        &self,
        target: ContainerTarget,
        cancel: CancellationToken,
    ) -> AppResult<ContainerStats> {
        validate_container_id(&target.container_id)?;
        let output = self
            .execute_runtime(
                target.host_id.clone(),
                target.runtime,
                vec![
                    "stats".to_owned(),
                    "--no-stream".to_owned(),
                    "--format".to_owned(),
                    "{{json .}}".to_owned(),
                    target.container_id.clone(),
                ],
                JSON_OUTPUT_LIMIT,
                cancel,
            )
            .await?;
        ensure_complete(&output)?;
        ensure_stats_success(&output, target.runtime)?;
        let line = output
            .stdout
            .split(|byte| *byte == b'\n')
            .find(|line| !line.iter().all(u8::is_ascii_whitespace))
            .ok_or_else(|| AppError::not_found("The container statistics are empty"))?;
        let value: Value = serde_json::from_slice(line)
            .map_err(|_| AppError::infrastructure("The container statistics could not be parsed"))?;
        Ok(ContainerStats {
            target,
            cpu_percent: json_string(&value, &["CPUPerc", "cpuPercent"]),
            memory_percent: json_string(&value, &["MemPerc", "memoryPercent"]),
            memory_usage: json_string(&value, &["MemUsage", "memoryUsage"]),
            network_io: json_string(&value, &["NetIO", "networkIO"]),
            block_io: json_string(&value, &["BlockIO", "blockIO"]),
            pids: json_string(&value, &["PIDs", "Pids", "pids"]),
            raw: String::from_utf8_lossy(line).into_owned(),
        })
    }

    pub async fn logs(
        &self,
        target: ContainerTarget,
        tail_lines: u32,
        cancel: CancellationToken,
    ) -> AppResult<ContainerLogs> {
        validate_container_id(&target.container_id)?;
        let tail_lines = tail_lines.clamp(1, 10_000);
        let output = self
            .execute_runtime(
                target.host_id.clone(),
                target.runtime,
                vec![
                    "logs".to_owned(),
                    "--timestamps".to_owned(),
                    "--tail".to_owned(),
                    tail_lines.to_string(),
                    target.container_id.clone(),
                ],
                LOG_OUTPUT_LIMIT,
                cancel,
            )
            .await?;
        ensure_success(&output, target.runtime)?;
        Ok(ContainerLogs {
            target,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            truncated: output.truncated,
        })
    }

    pub async fn mutate(
        &self,
        target: ContainerTarget,
        action: ContainerAction,
        cancel: CancellationToken,
    ) -> AppResult<ContainerMutationReceipt> {
        self.mutate_with_force(target, action, true, cancel).await
    }

    pub async fn mutate_with_force(
        &self,
        target: ContainerTarget,
        action: ContainerAction,
        force: bool,
        cancel: CancellationToken,
    ) -> AppResult<ContainerMutationReceipt> {
        validate_container_id(&target.container_id)?;
        let mut arguments = match action {
            ContainerAction::Start => vec!["start".to_owned()],
            ContainerAction::Stop => vec!["stop".to_owned(), "--time".to_owned(), "10".to_owned()],
            ContainerAction::Restart => {
                vec!["restart".to_owned(), "--time".to_owned(), "10".to_owned()]
            }
            ContainerAction::Remove => {
                let mut arguments = vec!["rm".to_owned()];
                if force {
                    arguments.push("--force".to_owned());
                }
                arguments
            }
        };
        arguments.push(target.container_id.clone());
        let output = self
            .execute_runtime(
                target.host_id.clone(),
                target.runtime,
                arguments,
                64 * 1024,
                cancel,
            )
            .await
            .map_err(map_mutation_outcome_error)?;
        let missing_remove = action == ContainerAction::Remove
            && !output.stderr.is_empty()
            && String::from_utf8_lossy(&output.stderr)
                .to_ascii_lowercase()
                .contains("no such container");
        if output.exit_code != Some(0) && !missing_remove {
            return Err(runtime_failure(&output, target.runtime));
        }
        Ok(ContainerMutationReceipt {
            target,
            action,
            applied: !missing_remove,
            refresh_required: true,
        })
    }

    pub async fn compose_action(
        &self,
        target: ComposeProjectTarget,
        action: ComposeAction,
        cancel: CancellationToken,
    ) -> AppResult<ComposeActionReceipt> {
        validate_compose_target(&target)?;
        self.remember_compose_project(target.clone())?;
        let mut arguments = vec![
            "compose".to_owned(),
            "--project-name".to_owned(),
            target.project.clone(),
        ];
        for file in &target.config_files {
            arguments.extend(["--file".to_owned(), file.clone()]);
        }
        match action {
            ComposeAction::Up => arguments.extend(["up".to_owned(), "--detach".to_owned()]),
            ComposeAction::Stop => arguments.push("stop".to_owned()),
            ComposeAction::Down => arguments.push("down".to_owned()),
            ComposeAction::Restart => arguments.push("restart".to_owned()),
        }
        let output = execute_with_deadline(
            self.commands.as_ref(),
            target
                .host_id
                .clone()
                .map_or(CommandExecutionTarget::Local, CommandExecutionTarget::Host),
            CommandInvocation {
                program: runtime_program(target.runtime).to_owned(),
                arguments,
                environment: Default::default(),
                working_directory: Some(target.working_dir.clone()),
            },
            CommandExecutionLimits {
                timeout: Duration::from_secs(10 * 60),
                max_output_bytes: 2 * 1024 * 1024,
            },
            cancel,
        )
        .await
        .map_err(map_mutation_outcome_error)?;
        ensure_complete(&output)?;
        ensure_success(&output, target.runtime)?;
        Ok(ComposeActionReceipt {
            target,
            action,
            refresh_required: true,
        })
    }

    pub async fn open_exec(
        &self,
        target: ContainerTarget,
        command: Vec<String>,
        owner: SessionOwner,
        size: TerminalSize,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        validate_container_id(&target.container_id)?;
        if command.is_empty()
            || command
                .iter()
                .any(|part| part.is_empty() || part.chars().any(char::is_control))
        {
            return Err(AppError::invalid("The container exec command is invalid"));
        }
        let session_target = SessionTarget::Container(SessionContainerTarget {
            host_id: target.host_id,
            runtime: target.runtime,
            container_id: target.container_id,
            command: command.into_iter().map(Into::into).collect(),
        });
        self.sessions
            .create_cancellable(
                CreateSessionRequest {
                    target: session_target,
                    owner,
                    size,
                    initial_palette: None,
                },
                cancellation,
            )
            .await
    }

    async fn execute_runtime(
        &self,
        host_id: Option<dustterm_domain::identity::HostId>,
        runtime: ContainerRuntime,
        arguments: Vec<String>,
        max_output_bytes: usize,
        cancel: CancellationToken,
    ) -> AppResult<super::CommandExecutionResult> {
        execute_with_deadline(
            self.commands.as_ref(),
            host_id.map_or(CommandExecutionTarget::Local, CommandExecutionTarget::Host),
            CommandInvocation::new(runtime_program(runtime), arguments),
            CommandExecutionLimits {
                timeout: COMMAND_TIMEOUT,
                max_output_bytes,
            },
            cancel,
        )
        .await
    }
}

fn map_mutation_outcome_error(error: AppError) -> AppError {
    match error.public_code() {
        PublicErrorCode::Cancelled | PublicErrorCode::Timeout | PublicErrorCode::Infrastructure => {
            AppError::outcome_unknown_with_source(
                "The result of the container change is unknown; refresh the container state before retrying",
                error,
            )
        }
        _ => error,
    }
}

fn validate_compose_target(target: &ComposeProjectTarget) -> AppResult<()> {
    if target.project.is_empty()
        || target.project.len() > 128
        || !target
            .project
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        || !is_absolute_compose_directory(&target.working_dir)
        || target.working_dir.len() > 4096
        || target.working_dir.chars().any(char::is_control)
        || target.config_files.is_empty()
        || target.config_files.len() > 32
        || target
            .config_files
            .iter()
            .any(|path| path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control))
    {
        return Err(AppError::invalid("The Compose project metadata is invalid"));
    }
    Ok(())
}

fn is_absolute_compose_directory(path: &str) -> bool {
    if path.starts_with('/') {
        return true;
    }
    let bytes = path.as_bytes();
    let drive_path = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let unc_path = path.strip_prefix("\\\\").is_some_and(|tail| {
        let mut parts = tail.split('\\').filter(|part| !part.is_empty());
        parts.next().is_some() && parts.next().is_some()
    });
    drive_path || unc_path
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerLogs {
    pub target: ContainerTarget,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

fn validate_container_id(value: &str) -> AppResult<()> {
    let mut characters = value.chars();
    let valid_first = characters
        .next()
        .is_some_and(|character| character.is_ascii_alphanumeric());
    if !valid_first
        || value.len() > 128
        || !characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
    {
        return Err(AppError::invalid("The container identifier format is invalid"));
    }
    Ok(())
}

fn ensure_complete(output: &super::CommandExecutionResult) -> AppResult<()> {
    if output.truncated {
        Err(AppError::infrastructure("The container command output exceeds the read limit"))
    } else {
        Ok(())
    }
}

fn ensure_success(
    output: &super::CommandExecutionResult,
    runtime: ContainerRuntime,
) -> AppResult<()> {
    if output.exit_code == Some(0) {
        Ok(())
    } else {
        Err(runtime_failure(output, runtime))
    }
}

/// Tells in plain words why Docker or Podman refused, for the reasons met most often.
fn runtime_failure(output: &super::CommandExecutionResult, runtime: ContainerRuntime) -> AppError {
    let reason = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let says = |texts: &[&str]| texts.iter().any(|text| reason.contains(text));
    let docker = runtime == ContainerRuntime::Docker;
    let message = if output.exit_code == Some(127) {
        if docker {
            "Docker is not installed on this host, or it is not in PATH"
        } else {
            "Podman is not installed on this host, or it is not in PATH"
        }
    } else if docker && says(&["permission denied", "access is denied"]) {
        "Your user may not use Docker on this host. Add it to the group docker there (sudo usermod -aG docker USER) and start Dustterm again. Note that this group has the same power as root"
    } else if docker
        && says(&[
            "cannot connect to the docker daemon",
            "failed to connect to the docker api",
            "is the docker daemon running",
            "error during connect",
        ])
    {
        "Docker is installed, but it is not running on this host"
    } else {
        return AppError::remote_exit(output.exit_code);
    };
    AppError::DiagnosticSource {
        code: PublicErrorCode::RemoteExit,
        message,
        source: Arc::new(AppError::remote_exit(output.exit_code)),
    }
}

fn ensure_stats_success(
    output: &super::CommandExecutionResult,
    runtime: ContainerRuntime,
) -> AppResult<()> {
    if output.exit_code == Some(0) {
        return Ok(());
    }

    let mut stderr = output.stderr.as_slice();
    while stderr
        .last()
        .is_some_and(|byte| matches!(*byte, b'\r' | b'\n'))
    {
        stderr = &stderr[..stderr.len() - 1];
    }
    let stderr = stderr.strip_prefix(b"Error: ").unwrap_or(stderr);
    if runtime == ContainerRuntime::Podman
        && output.exit_code == Some(125)
        && stderr == b"Container stats resource only available for cgroup v2"
    {
        let source = AppError::remote_exit(Some(125));
        return Err(AppError::DiagnosticSource {
            code: PublicErrorCode::RemoteExit,
            message: "Podman container statistics are unavailable: this environment needs cgroup v2",
            source: Arc::new(source),
        });
    }

    Err(runtime_failure(output, runtime))
}

fn parse_container_summary(
    value: &Value,
    host_id: Option<dustterm_domain::identity::HostId>,
    runtime: ContainerRuntime,
) -> AppResult<ContainerSummary> {
    if !value.is_object() {
        return Err(container_list_shape_error());
    }
    let (id, name, image, status_text, labels, ports) = match runtime {
        ContainerRuntime::Docker => (
            required_json_string(value, "ID")?,
            required_json_string(value, "Names")?,
            required_json_string(value, "Image")?,
            required_json_string(value, "Status")?,
            parse_docker_labels(required_json_string(value, "Labels")?.as_str())?,
            parse_docker_ports(required_json_string(value, "Ports")?.as_str()),
        ),
        ContainerRuntime::Podman => (
            required_json_string(value, "Id")?,
            parse_podman_names(value.get("Names").ok_or_else(container_list_shape_error)?)?,
            required_json_string(value, "Image")?,
            required_json_string(value, "Status")?,
            parse_podman_labels(value.get("Labels").ok_or_else(container_list_shape_error)?)?,
            parse_podman_ports(value.get("Ports").ok_or_else(container_list_shape_error)?)?,
        ),
    };
    validate_container_id(&id)?;
    let compose = compose_metadata(&labels);
    Ok(ContainerSummary {
        target: ContainerTarget {
            host_id,
            runtime,
            container_id: id.clone(),
        },
        short_id: id.chars().take(12).collect(),
        name,
        image,
        status: parse_container_status(&status_text),
        status_text,
        ports,
        labels,
        compose,
    })
}

fn parse_container_list_output(
    output: &[u8],
    host_id: Option<dustterm_domain::identity::HostId>,
    runtime: ContainerRuntime,
) -> AppResult<Vec<ContainerSummary>> {
    if output.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    match runtime {
        ContainerRuntime::Docker => output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
            .map(|line| {
                let value: Value = serde_json::from_slice(line)
                    .map_err(|_| AppError::infrastructure("A Docker container list row could not be parsed"))?;
                parse_container_summary(&value, host_id.clone(), runtime)
            })
            .collect(),
        ContainerRuntime::Podman => {
            let value: Value = serde_json::from_slice(output)
                .map_err(|_| AppError::infrastructure("The Podman container list could not be parsed"))?;
            let rows = value.as_array().ok_or_else(container_list_shape_error)?;
            rows.iter()
                .map(|row| parse_container_summary(row, host_id.clone(), runtime))
                .collect()
        }
    }
}

fn required_json_string(value: &Value, key: &str) -> AppResult<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(container_list_shape_error)
}

fn container_list_shape_error() -> AppError {
    AppError::infrastructure("The container list field format is invalid")
}

fn parse_podman_names(value: &Value) -> AppResult<String> {
    let names = value
        .as_array()
        .ok_or_else(container_list_shape_error)?
        .iter()
        .map(|name| {
            name.as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .ok_or_else(container_list_shape_error)
        })
        .collect::<AppResult<Vec<_>>>()?;
    if names.is_empty() {
        return Err(container_list_shape_error());
    }
    Ok(names.join(", "))
}

fn parse_podman_labels(value: &Value) -> AppResult<Vec<(String, String)>> {
    let Some(labels) = value.as_object() else {
        return if value.is_null() {
            Ok(Vec::new())
        } else {
            Err(container_list_shape_error())
        };
    };
    let mut parsed = labels
        .iter()
        .map(|(key, value)| {
            value
                .as_str()
                .map(|value| (key.clone(), value.to_owned()))
                .ok_or_else(container_list_shape_error)
        })
        .collect::<AppResult<Vec<_>>>()?;
    parsed.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(parsed)
}

fn parse_docker_labels(value: &str) -> AppResult<Vec<(String, String)>> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let mut parsed = Vec::new();
    let mut current: Option<(String, String)> = None;
    for part in value.split(',') {
        if let Some((key, label_value)) = part.split_once('=') {
            if key.is_empty() {
                return Err(container_list_shape_error());
            }
            if let Some(previous) = current.replace((key.to_owned(), label_value.to_owned())) {
                parsed.push(previous);
            }
        } else if let Some((_, label_value)) = current.as_mut() {
            label_value.push(',');
            label_value.push_str(part);
        } else {
            return Err(container_list_shape_error());
        }
    }
    if let Some(last) = current {
        parsed.push(last);
    }
    parsed.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(parsed)
}

fn parse_docker_ports(value: &str) -> Vec<String> {
    if value.is_empty() {
        Vec::new()
    } else {
        value.split(", ").map(str::to_owned).collect()
    }
}

fn parse_podman_ports(value: &Value) -> AppResult<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    value
        .as_array()
        .ok_or_else(container_list_shape_error)?
        .iter()
        .map(parse_podman_port)
        .collect()
}

fn parse_podman_port(value: &Value) -> AppResult<String> {
    let integer = |key| {
        value
            .get(key)
            .and_then(Value::as_i64)
            .filter(|port| (0..=u16::MAX as i64).contains(port))
            .map(|port| port.to_string())
            .ok_or_else(container_list_shape_error)
    };
    let host_port = integer("hostPort")?;
    let container_port = integer("containerPort")?;
    let host_ip = required_json_string(value, "hostIP")?;
    let protocol = required_json_string(value, "protocol")?;
    if protocol.is_empty() {
        return Err(container_list_shape_error());
    }
    let formatted_host = if host_ip.is_empty() {
        "0.0.0.0".to_owned()
    } else if host_ip.contains(':') && !host_ip.starts_with('[') {
        format!("[{host_ip}]")
    } else {
        host_ip
    };
    let binding = format!("{formatted_host}:{host_port}");
    Ok(format!("{binding}->{container_port}/{protocol}"))
}

fn parse_container_inspect(value: &Value, target: ContainerTarget) -> AppResult<ContainerInspect> {
    let config = value.get("Config").unwrap_or(&Value::Null);
    let state = value.get("State").unwrap_or(&Value::Null);
    let id = json_string(value, &["Id", "ID"])
        .ok_or_else(|| AppError::infrastructure("The container inspect result has no identifier"))?;
    let name = json_string(value, &["Name"])
        .unwrap_or_else(|| target.container_id.clone())
        .trim_start_matches('/')
        .to_owned();
    Ok(ContainerInspect {
        target,
        id,
        name,
        image: json_string(config, &["Image"]).unwrap_or_default(),
        status: json_string(state, &["Status"]).unwrap_or_default(),
        running: state
            .get("Running")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        created: json_string(value, &["Created"]),
        started_at: json_string(state, &["StartedAt"]),
        finished_at: json_string(state, &["FinishedAt"]),
        entrypoint: json_array_strings(config, "Entrypoint"),
        command: json_array_strings(config, "Cmd"),
        working_dir: json_string(config, &["WorkingDir"]),
        user: json_string(config, &["User"]),
        ports: value
            .pointer("/NetworkSettings/Ports")
            .and_then(Value::as_object)
            .map(|ports| ports.keys().cloned().collect())
            .unwrap_or_default(),
        networks: value
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
            .map(|networks| networks.keys().cloned().collect())
            .unwrap_or_default(),
        labels: parse_podman_labels(config.get("Labels").unwrap_or(&Value::Null))?,
    })
}

fn json_string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value.get(*key).and_then(|field| match field {
            Value::String(value) => Some(value.clone()),
            Value::Number(value) => Some(value.to_string()),
            _ => None,
        })
    })
}

fn json_array_strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn compose_metadata(labels: &[(String, String)]) -> Option<ComposeMetadata> {
    let get = |key: &str| {
        labels
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    let project = get("com.docker.compose.project");
    let service = get("com.docker.compose.service");
    if project.is_none() && service.is_none() {
        return None;
    }
    let config_files = get("com.docker.compose.project.config_files")
        .or_else(|| get("com.docker.compose.config_files"))
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    let config_paths = config_files.clone();
    Some(ComposeMetadata {
        project,
        service,
        working_dir: get("com.docker.compose.project.working_dir"),
        config_files,
        config_paths,
        container_number: get("com.docker.compose.container-number"),
        oneoff: get("com.docker.compose.oneoff")
            .is_some_and(|value| value.eq_ignore_ascii_case("true")),
    })
}

fn parse_container_status(status: &str) -> ContainerStatus {
    let status = status.trim().to_ascii_lowercase();
    if status.starts_with("up ") || status == "running" {
        ContainerStatus::Running
    } else if status.starts_with("exited") {
        ContainerStatus::Exited
    } else if status.starts_with("paused") {
        ContainerStatus::Paused
    } else if status.starts_with("restarting") {
        ContainerStatus::Restarting
    } else if status.starts_with("created") {
        ContainerStatus::Created
    } else if status.starts_with("dead") {
        ContainerStatus::Dead
    } else {
        ContainerStatus::Unknown
    }
}
