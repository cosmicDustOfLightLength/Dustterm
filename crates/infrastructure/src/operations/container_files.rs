//! Files inside Docker and Podman containers. Contents go through exec; paths are always separate
//! arguments.

use std::{error::Error, fmt, sync::Arc, time::Duration};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    files::{FileAccessProvider, MAX_TEXT_FILE_READ_BYTES},
    operations::{
        CommandExecutionLimits, CommandExecutionResult, CommandExecutionTarget, CommandInvocation,
        OperationsCommandExecutor,
    },
};
use dustterm_domain::{
    files::{
        ContainerRuntime, DeleteTargetKind, DirectoryListing, FileEndpoint, FileEntry,
        FileEntryKind, FilePreview, FileRevision, LineEnding, RemotePath, TextDocument,
        WriteTextRequest, WriteTextResult, WriteTextStrategy,
    },
    identity::HostId,
};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const DIRECTORY_OUTPUT_LIMIT: usize = 16 * 1024 * 1024;
const EXIT_NOT_FOUND: i32 = 40;
const EXIT_CONFLICT: i32 = 41;
const EXIT_WRONG_TYPE: i32 = 42;

const METADATA_READ_SCRIPT: &str = "set -eu; p=$1; limit=$2; [ ! -L \"$p\" ] || exit 42; [ -f \"$p\" ] || exit 40; size=$(stat -c '%s' -- \"$p\") || exit 127; modified=$(stat -c '%Y' -- \"$p\") || exit 127; mode=$(stat -c '%a' -- \"$p\") || exit 127; printf '%s\\0%s\\0%s\\0' \"$size\" \"$modified\" \"$mode\"; head -c \"$limit\" -- \"$p\"";
const LIST_DIRECTORY_SCRIPT: &str = "set -eu; p=$1; [ -d \"$p\" ] || exit 40; for entry in \"$p\"/* \"$p\"/.[!.]* \"$p\"/..?*; do [ -e \"$entry\" ] || [ -L \"$entry\" ] || continue; name=${entry##*/}; if [ -L \"$entry\" ]; then kind=l; elif [ -d \"$entry\" ]; then kind=d; elif [ -f \"$entry\" ]; then kind=f; else kind=o; fi; metadata=$(stat -c '%s %Y %a' -- \"$entry\") || exit 127; size=${metadata%% *}; metadata=${metadata#* }; modified=${metadata%% *}; mode=${metadata#* }; printf '%s\\0%s\\0%s\\0%s\\0%s\\0' \"$name\" \"$kind\" \"$size\" \"$modified\" \"$mode\"; done";

pub struct ContainerFileProvider {
    commands: Arc<dyn OperationsCommandExecutor>,
}

impl ContainerFileProvider {
    pub fn new(commands: Arc<dyn OperationsCommandExecutor>) -> Self {
        Self { commands }
    }

    async fn run(
        &self,
        cancellation: CancellationToken,
        endpoint: &FileEndpoint,
        script: &'static str,
        arguments: Vec<String>,
        input: Option<Vec<u8>>,
        max_output_bytes: usize,
    ) -> AppResult<CommandExecutionResult> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The container file action was cancelled"));
        }
        let (host_id, runtime, container_id, _) = container_endpoint(endpoint)?;
        let target = host_id.map_or_else(
            || CommandExecutionTarget::Local,
            |host_id| CommandExecutionTarget::Host(host_id.clone()),
        );
        let mut command_arguments = vec![
            "exec".to_owned(),
            "--interactive".to_owned(),
            container_id.to_owned(),
            "sh".to_owned(),
            "-c".to_owned(),
            script.to_owned(),
            "dustterm".to_owned(),
        ];
        command_arguments.extend(arguments);
        let invocation = CommandInvocation::new(runtime_program(runtime), command_arguments);
        let limits = CommandExecutionLimits {
            timeout: COMMAND_TIMEOUT,
            max_output_bytes,
        };
        let result = match input {
            Some(input) => {
                self.commands
                    .execute_with_input(target, invocation, input, limits, cancellation)
                    .await?
            }
            None => {
                self.commands
                    .execute(target, invocation, limits, cancellation)
                    .await?
            }
        };
        ensure_success(&result).map(|()| result)
    }
}

#[async_trait]
impl FileAccessProvider for ContainerFileProvider {
    fn supports(&self, endpoint: &FileEndpoint) -> bool {
        matches!(endpoint, FileEndpoint::Container { .. })
    }

    async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        let endpoint = normalize_container_endpoint(&endpoint)?;
        let (_, _, _, path) = container_endpoint(&endpoint)?;
        let result = self
            .run(
                cancellation,
                &endpoint,
                LIST_DIRECTORY_SCRIPT,
                vec![path.as_str().to_owned()],
                None,
                DIRECTORY_OUTPUT_LIMIT,
            )
            .await?;
        ensure_complete(&result)?;
        let mut entries = parse_directory_entries(&result.stdout, &endpoint)?;
        entries.sort_by(|left, right| {
            let left_directory = left.kind == FileEntryKind::Directory;
            let right_directory = right.kind == FileEntryKind::Directory;
            right_directory
                .cmp(&left_directory)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        Ok(DirectoryListing {
            directory: endpoint,
            entries,
        })
    }

    async fn preview_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<FilePreview> {
        let endpoint = normalize_container_endpoint(&endpoint)?;
        let (_, _, _, path) = container_endpoint(&endpoint)?;
        let result = self
            .run(
                cancellation,
                &endpoint,
                METADATA_READ_SCRIPT,
                vec![path.as_str().to_owned(), max_bytes.to_string()],
                None,
                max_bytes.saturating_add(96),
            )
            .await?;
        ensure_complete(&result)?;
        let (revision, bytes) = parse_metadata_prefix(&result.stdout)?;
        let truncated = revision.size > bytes.len() as u64;
        let binary = bytes.contains(&0) || std::str::from_utf8(&bytes).is_err();
        Ok(FilePreview {
            endpoint,
            bytes,
            total_size: Some(revision.size),
            truncated,
            binary,
            revision: Some(revision),
        })
    }

    async fn read_text_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<TextDocument> {
        let preview = self
            .preview_file(
                cancellation,
                endpoint,
                max_bytes.min(MAX_TEXT_FILE_READ_BYTES),
            )
            .await?;
        if preview.binary {
            return Err(AppError::unsupported("The container file is not UTF-8 text"));
        }
        let truncated = preview.truncated;
        let content = if truncated {
            String::from_utf8_lossy(&preview.bytes).into_owned()
        } else {
            String::from_utf8(preview.bytes.clone())
                .map_err(|_| AppError::unsupported("The container file is not valid UTF-8 text"))?
        };
        let revision = match preview.revision {
            Some(mut revision) if !truncated => {
                revision.content_digest = Some(sha256_hex(&preview.bytes));
                revision
            }
            Some(revision) => revision,
            None => return Err(AppError::infrastructure("The container file metadata is missing")),
        };
        Ok(TextDocument {
            endpoint: preview.endpoint,
            line_ending: line_ending(&content),
            content,
            revision,
            readonly: truncated,
            truncated,
        })
    }

    async fn write_text_file(
        &self,
        cancellation: CancellationToken,
        mut request: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        request.endpoint = normalize_container_endpoint(&request.endpoint)?;
        let (_, _, _, path) = container_endpoint(&request.endpoint)?;
        let content = request.content.into_bytes();
        if content.len() > MAX_TEXT_FILE_READ_BYTES {
            return Err(AppError::invalid("The container text exceeds the editing size limit"));
        }
        let expected = match &request.strategy {
            WriteTextStrategy::CompareRevision(revision) => {
                let current = self
                    .read_text_file(
                        cancellation.child_token(),
                        request.endpoint.clone(),
                        MAX_TEXT_FILE_READ_BYTES,
                    )
                    .await?;
                if current.truncated || !revision_matches(revision, &current.revision) {
                    return Err(AppError::conflict("The container file was changed by another action"));
                }
                Some(revision.clone())
            }
            WriteTextStrategy::CreateNew | WriteTextStrategy::ExplicitOverwrite => None,
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Saving the container text was cancelled"));
        }
        let script = write_script(&request.strategy);
        let mut arguments = vec![path.as_str().to_owned()];
        if let Some(revision) = expected {
            arguments.extend([
                revision.size.to_string(),
                revision.modified.unwrap_or_default(),
                revision
                    .permissions
                    .map(|mode| format!("{mode:o}"))
                    .unwrap_or_default(),
                revision.content_digest.unwrap_or_default(),
            ]);
        }
        let result = self
            .run(
                CancellationToken::new(),
                &request.endpoint,
                script,
                arguments,
                Some(content.clone()),
                256,
            )
            .await
            .map_err(map_container_mutation_outcome_error)?;
        let revision = parse_metadata_prefix(&result.stdout).map(|(mut revision, _)| {
            revision.content_digest = Some(sha256_hex(&content));
            revision
        })?;
        Ok(WriteTextResult {
            bytes_written: content.len() as u64,
            revision,
        })
    }

    async fn create_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<()> {
        let endpoint = normalize_container_endpoint(&endpoint)?;
        let (_, _, _, path) = container_endpoint(&endpoint)?;
        self.run(
            cancellation,
            &endpoint,
            "set -eu; p=$1; if [ -e \"$p\" ] || [ -L \"$p\" ]; then [ -d \"$p\" ] && [ ! -L \"$p\" ] || exit 42; exit 0; fi; if mkdir -p -- \"$p\"; then [ -d \"$p\" ] && [ ! -L \"$p\" ] || exit 42; else status=$?; if [ -e \"$p\" ] || [ -L \"$p\" ]; then [ -d \"$p\" ] && [ ! -L \"$p\" ] && exit 0; exit 42; fi; exit \"$status\"; fi",
            vec![path.as_str().to_owned()],
            None,
            1024,
        )
        .await
        .map_err(map_container_mutation_outcome_error)?;
        Ok(())
    }

    async fn rename(
        &self,
        cancellation: CancellationToken,
        source: FileEndpoint,
        destination: FileEndpoint,
    ) -> AppResult<()> {
        let source = normalize_container_endpoint(&source)?;
        let destination = normalize_container_endpoint(&destination)?;
        if !source.same_filesystem(&destination) {
            return Err(AppError::unsupported("A container rename must stay in the same container file system"));
        }
        let (_, _, _, source_path) = container_endpoint(&source)?;
        let (_, _, _, destination_path) = container_endpoint(&destination)?;
        self.run(
            cancellation,
            &source,
            "set -eu; src=$1; dst=$2; [ -e \"$src\" ] || [ -L \"$src\" ] || exit 40; [ ! -e \"$dst\" ] && [ ! -L \"$dst\" ] || exit 41; mv -nT -- \"$src\" \"$dst\"; [ ! -e \"$src\" ] && [ ! -L \"$src\" ] || exit 41",
            vec![source_path.as_str().to_owned(), destination_path.as_str().to_owned()],
            None,
            1024,
        )
        .await
        .map_err(map_container_mutation_outcome_error)?;
        Ok(())
    }

    async fn chmod(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        mode: u32,
    ) -> AppResult<()> {
        let endpoint = normalize_container_endpoint(&endpoint)?;
        if mode > 0o7777 {
            return Err(AppError::invalid("The container file permissions are outside the supported range"));
        }
        let (_, _, _, path) = container_endpoint(&endpoint)?;
        self.run(
            cancellation,
            &endpoint,
            "set -eu; p=$1; mode=$2; [ -e \"$p\" ] || [ -L \"$p\" ] || exit 40; chmod -- \"$mode\" \"$p\"",
            vec![path.as_str().to_owned(), format!("{mode:o}")],
            None,
            1024,
        )
        .await
        .map_err(map_container_mutation_outcome_error)?;
        Ok(())
    }

    async fn delete(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        kind: DeleteTargetKind,
    ) -> AppResult<()> {
        let endpoint = normalize_container_endpoint(&endpoint)?;
        let (_, _, _, path) = container_endpoint(&endpoint)?;
        if path.as_str() == "/" || contains_parent_segment(path.as_str()) {
            return Err(AppError::invalid("The container root directory or a parent path cannot be deleted"));
        }
        let script = match kind {
            DeleteTargetKind::File => {
                "set -eu; p=$1; if [ ! -e \"$p\" ] && [ ! -L \"$p\" ]; then exit 0; fi; [ ! -d \"$p\" ] || [ -L \"$p\" ] || exit 42; rm -f -- \"$p\""
            }
            DeleteTargetKind::Directory => {
                "set -eu; p=$1; if [ ! -e \"$p\" ] && [ ! -L \"$p\" ]; then exit 0; fi; [ -d \"$p\" ] && [ ! -L \"$p\" ] || exit 42; rm -rf -- \"$p\""
            }
        };
        self.run(
            cancellation,
            &endpoint,
            script,
            vec![path.as_str().to_owned()],
            None,
            1024,
        )
        .await
        .map_err(map_container_mutation_outcome_error)?;
        Ok(())
    }
}

fn normalize_container_endpoint(endpoint: &FileEndpoint) -> AppResult<FileEndpoint> {
    let FileEndpoint::Container {
        host_id,
        runtime,
        container_id,
        path,
    } = endpoint
    else {
        return Err(AppError::unsupported("The container file adapter handles only container targets"));
    };
    validate_container_id(container_id)?;
    let path = RemotePath::parse_container(path.as_str())
        .map_err(|_| AppError::invalid("The container file path is invalid or leaves the root directory"))?;
    if path.as_str().len() > 4096 {
        return Err(AppError::invalid("The container file path is too long"));
    }
    Ok(FileEndpoint::Container {
        host_id: host_id.clone(),
        runtime: *runtime,
        container_id: container_id.clone(),
        path,
    })
}

fn container_endpoint(
    endpoint: &FileEndpoint,
) -> AppResult<(Option<&HostId>, ContainerRuntime, &str, &RemotePath)> {
    let FileEndpoint::Container {
        host_id,
        runtime,
        container_id,
        path,
    } = endpoint
    else {
        return Err(AppError::unsupported("The container file adapter handles only container targets"));
    };
    validate_container_id(container_id)?;
    if path.as_str().len() > 4096
        || !path.as_str().starts_with('/')
        || contains_parent_segment(path.as_str())
    {
        return Err(AppError::invalid("The container file path must be a safe absolute path"));
    }
    Ok((host_id.as_ref(), *runtime, container_id, path))
}

fn validate_container_id(value: &str) -> AppResult<()> {
    let mut characters = value.chars();
    if !characters
        .next()
        .is_some_and(|character| character.is_ascii_alphanumeric())
        || value.len() > 128
        || !characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
    {
        return Err(AppError::invalid("The container identifier format is invalid"));
    }
    Ok(())
}

fn contains_parent_segment(path: &str) -> bool {
    path.split('/').any(|segment| segment == "..")
}

fn runtime_program(runtime: ContainerRuntime) -> &'static str {
    match runtime {
        ContainerRuntime::Docker => "docker",
        ContainerRuntime::Podman => "podman",
    }
}

fn ensure_success(result: &CommandExecutionResult) -> AppResult<()> {
    if !result.input_complete {
        return Err(AppError::outcome_unknown_with_source(
            "The container file input was not confirmed as fully delivered; read the target again first",
            IncompleteContainerInput {
                result: result.clone(),
            },
        ));
    }
    if result.truncated {
        return Err(AppError::infrastructure("The container file command output exceeds the read limit"));
    }
    match result.exit_code {
        Some(0) => Ok(()),
        Some(EXIT_NOT_FOUND) => Err(AppError::not_found("The container file or directory does not exist")),
        Some(EXIT_CONFLICT) => Err(AppError::conflict("The container file target already exists or changed")),
        Some(EXIT_WRONG_TYPE) => Err(AppError::conflict("The container file type does not match the action")),
        Some(127) => Err(AppError::unsupported(
            "The container needs a POSIX sh and compatible stat and file tools",
        )),
        code => Err(AppError::remote_exit(code)),
    }
}

struct IncompleteContainerInput {
    result: CommandExecutionResult,
}

impl fmt::Debug for IncompleteContainerInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IncompleteContainerInput")
            .field("exit_code", &self.result.exit_code)
            .field("stdout_bytes", &self.result.stdout.len())
            .field("stderr_bytes", &self.result.stderr.len())
            .field("truncated", &self.result.truncated)
            .finish()
    }
}

impl fmt::Display for IncompleteContainerInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("The container file command did not confirm full stdin delivery")
    }
}

impl Error for IncompleteContainerInput {}

fn map_container_mutation_outcome_error(error: AppError) -> AppError {
    match error.public_code() {
        PublicErrorCode::Cancelled | PublicErrorCode::Timeout | PublicErrorCode::Infrastructure => {
            AppError::outcome_unknown_with_source("The result of the container file action is unknown; read the target again first", error)
        }
        _ => error,
    }
}

fn ensure_complete(result: &CommandExecutionResult) -> AppResult<()> {
    if result.truncated {
        Err(AppError::infrastructure("The container directory has more entries than the read limit"))
    } else {
        Ok(())
    }
}

fn parse_directory_entries(output: &[u8], directory: &FileEndpoint) -> AppResult<Vec<FileEntry>> {
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let mut fields: Vec<&[u8]> = output.split(|byte| *byte == 0).collect();
    if fields.last().is_some_and(|field| field.is_empty()) {
        fields.pop();
    }
    let (entries, remainder) = fields.as_chunks::<5>();
    if !remainder.is_empty() {
        return Err(AppError::infrastructure("The container directory metadata format is invalid"));
    }
    entries
        .iter()
        .map(|entry| {
            let name = std::str::from_utf8(entry[0])
                .map_err(|_| AppError::unsupported("The container file name is not valid UTF-8"))?
                .to_owned();
            let child_path = match directory {
                FileEndpoint::Container { path, .. } => path
                    .join_name(&name)
                    .map_err(|_| AppError::unsupported("The container file name contains unsupported characters"))?,
                _ => return Err(AppError::unsupported("The container directory endpoint is invalid")),
            };
            let endpoint = match directory {
                FileEndpoint::Container {
                    host_id,
                    runtime,
                    container_id,
                    ..
                } => FileEndpoint::Container {
                    host_id: host_id.clone(),
                    runtime: *runtime,
                    container_id: container_id.clone(),
                    path: child_path,
                },
                _ => return Err(AppError::unsupported("The container directory endpoint is invalid")),
            };
            let kind = match entry[1] {
                [b'f'] => FileEntryKind::File,
                [b'd'] => FileEntryKind::Directory,
                [b'l'] => FileEntryKind::Symlink,
                _ => FileEntryKind::Other,
            };
            let size = std::str::from_utf8(entry[2])
                .ok()
                .and_then(|value| value.parse().ok());
            let modified = std::str::from_utf8(entry[3]).ok().map(str::to_owned);
            let permissions = std::str::from_utf8(entry[4])
                .ok()
                .and_then(|value| u32::from_str_radix(value, 8).ok());
            let is_hidden = name.starts_with('.');
            Ok(FileEntry {
                endpoint,
                name,
                kind,
                size,
                modified,
                permissions,
                is_hidden,
                raw: None,
            })
        })
        .collect()
}

fn parse_metadata_prefix(output: &[u8]) -> AppResult<(FileRevision, Vec<u8>)> {
    let mut separators = output
        .iter()
        .enumerate()
        .filter_map(|(index, byte)| (*byte == 0).then_some(index));
    let first = separators
        .next()
        .ok_or_else(|| AppError::infrastructure("The container file metadata is missing"))?;
    let second = separators
        .next()
        .ok_or_else(|| AppError::infrastructure("The container file metadata is missing"))?;
    let third = separators
        .next()
        .ok_or_else(|| AppError::infrastructure("The container file metadata is missing"))?;
    let size = parse_ascii_u64(&output[..first])?;
    let modified = parse_ascii_string(&output[first + 1..second])?;
    let mode = parse_ascii_string(&output[second + 1..third])?;
    let permissions = u32::from_str_radix(&mode, 8)
        .map_err(|_| AppError::infrastructure("The container file permission metadata is invalid"))?;
    Ok((
        FileRevision {
            size,
            modified: Some(modified),
            permissions: Some(permissions),
            content_digest: None,
        },
        output[third + 1..].to_vec(),
    ))
}

fn parse_ascii_u64(value: &[u8]) -> AppResult<u64> {
    std::str::from_utf8(value)
        .ok()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| AppError::infrastructure("The container file size metadata is invalid"))
}

fn parse_ascii_string(value: &[u8]) -> AppResult<String> {
    std::str::from_utf8(value)
        .map(str::to_owned)
        .map_err(|_| AppError::infrastructure("The container file metadata encoding is invalid"))
}

fn write_script(strategy: &WriteTextStrategy) -> &'static str {
    match strategy {
        WriteTextStrategy::CreateNew => {
            "set -eu; p=$1; dir=${p%/*}; [ -n \"$dir\" ] || dir=/; [ -d \"$dir\" ] || exit 40; [ ! -e \"$p\" ] && [ ! -L \"$p\" ] || exit 41; tmp=$(mktemp \"$dir/.dustterm-write.XXXXXXXX\"); trap 'rm -f -- \"$tmp\"' EXIT; cat > \"$tmp\"; chmod 644 \"$tmp\"; ln -- \"$tmp\" \"$p\" || exit 41; rm -- \"$tmp\"; trap - EXIT; size=$(stat -c '%s' -- \"$p\"); modified=$(stat -c '%Y' -- \"$p\"); mode=$(stat -c '%a' -- \"$p\"); printf '%s\\0%s\\0%s\\0' \"$size\" \"$modified\" \"$mode\""
        }
        WriteTextStrategy::ExplicitOverwrite => {
            "set -eu; p=$1; dir=${p%/*}; [ -n \"$dir\" ] || dir=/; [ -d \"$dir\" ] || exit 40; [ ! -L \"$p\" ] || exit 42; [ ! -d \"$p\" ] || exit 42; mode=644; if [ -e \"$p\" ]; then mode=$(stat -c '%a' -- \"$p\"); fi; tmp=$(mktemp \"$dir/.dustterm-write.XXXXXXXX\"); trap 'rm -f -- \"$tmp\"' EXIT; cat > \"$tmp\"; chmod \"$mode\" \"$tmp\"; mv -fT -- \"$tmp\" \"$p\"; trap - EXIT; size=$(stat -c '%s' -- \"$p\"); modified=$(stat -c '%Y' -- \"$p\"); mode=$(stat -c '%a' -- \"$p\"); printf '%s\\0%s\\0%s\\0' \"$size\" \"$modified\" \"$mode\""
        }
        WriteTextStrategy::CompareRevision(_) => {
            "set -eu; p=$1; expected_size=$2; expected_modified=$3; expected_mode=$4; expected_digest=$5; dir=${p%/*}; [ -n \"$dir\" ] || dir=/; [ -d \"$dir\" ] || exit 40; [ -f \"$p\" ] && [ ! -L \"$p\" ] || exit 42; size=$(stat -c '%s' -- \"$p\"); modified=$(stat -c '%Y' -- \"$p\"); mode=$(stat -c '%a' -- \"$p\"); [ \"$size\" = \"$expected_size\" ] || exit 41; [ -z \"$expected_modified\" ] || [ \"$modified\" = \"$expected_modified\" ] || exit 41; [ -z \"$expected_mode\" ] || [ \"$mode\" = \"$expected_mode\" ] || exit 41; if [ -n \"$expected_digest\" ]; then digest=$(sha256sum -- \"$p\"); digest=${digest%% *}; [ \"$digest\" = \"$expected_digest\" ] || exit 41; fi; tmp=$(mktemp \"$dir/.dustterm-write.XXXXXXXX\"); trap 'rm -f -- \"$tmp\"' EXIT; cat > \"$tmp\"; chmod \"$mode\" \"$tmp\"; mv -fT -- \"$tmp\" \"$p\"; trap - EXIT; size=$(stat -c '%s' -- \"$p\"); modified=$(stat -c '%Y' -- \"$p\"); mode=$(stat -c '%a' -- \"$p\"); printf '%s\\0%s\\0%s\\0' \"$size\" \"$modified\" \"$mode\""
        }
    }
}

fn revision_matches(expected: &FileRevision, current: &FileRevision) -> bool {
    if let Some(expected_digest) = &expected.content_digest {
        current.content_digest.as_ref() == Some(expected_digest)
    } else {
        expected.size == current.size
            && expected.modified == current.modified
            && expected.permissions == current.permissions
    }
}

fn line_ending(text: &str) -> LineEnding {
    let crlf = text.as_bytes().windows(2).any(|window| window == b"\r\n");
    let bare_lf =
        text.as_bytes().iter().enumerate().any(|(index, byte)| {
            *byte == b'\n' && (index == 0 || text.as_bytes()[index - 1] != b'\r')
        });
    match (crlf, bare_lf) {
        (true, true) => LineEnding::Mixed,
        (true, false) => LineEnding::Crlf,
        (false, _) => LineEnding::Lf,
    }
}

fn sha256_hex(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
