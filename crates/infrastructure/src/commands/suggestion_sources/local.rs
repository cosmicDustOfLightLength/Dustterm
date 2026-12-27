//! Local suggestions from folders, PATH and Git. Nothing typed is run and shell history is not
//! read.

use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    path::{Component, Path, PathBuf, Prefix},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use dustterm_application::{AppError, AppResult, commands::CommandSuggestionProvider};
use dustterm_domain::commands::{
    CommandHistoryTarget, CommandSuggestionActivation, CommandSuggestionCandidate,
    CommandSuggestionReplacementRange, CommandSuggestionRequest, CommandSuggestionSensitivity,
    SuggestionProviderKind,
};
use tokio::{io::AsyncReadExt, process::Command, sync::Mutex};
use tokio_util::sync::CancellationToken;

use super::{
    prefix_score, requested,
    syntax::{self, ParsedPrefix, ShellFamily},
};

const DIRECTORY_TTL: Duration = Duration::from_secs(2);
const COMMAND_TTL: Duration = Duration::from_secs(20);
const MAX_DIRECTORY_ENTRIES: usize = 4_096;
const MAX_CACHE_DIRECTORIES: usize = 32;
const MAX_PATH_DIRECTORIES: usize = 64;
const MAX_CANDIDATES: usize = 100;

#[derive(Clone)]
struct LocalEntry {
    name: String,
    directory: bool,
    executable: bool,
}

type CachedEntries = (Instant, Arc<Vec<LocalEntry>>);

#[derive(Default)]
pub struct LocalCommandSuggestionProvider {
    directories: Mutex<HashMap<PathBuf, CachedEntries>>,
    commands: Mutex<Option<(Instant, Arc<Vec<String>>)>>,
}

impl LocalCommandSuggestionProvider {
    pub fn new() -> Self {
        Self::default()
    }

    async fn directory_entries(
        &self,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> AppResult<Arc<Vec<LocalEntry>>> {
        if let Some((created, entries)) = self.directories.lock().await.get(path)
            && created.elapsed() < DIRECTORY_TTL
        {
            return Ok(Arc::clone(entries));
        }
        let mut directory = tokio::select! {
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Local path suggestions were cancelled")),
            result = tokio::fs::read_dir(path) => match result {
                Ok(directory) => directory,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Arc::new(Vec::new())),
                Err(error) => return Err(AppError::infrastructure_with_source("Reading the local suggestion directory failed", error)),
            }
        };
        let mut entries = Vec::new();
        let mut complete = true;
        loop {
            let entry = tokio::select! {
                _ = cancellation.cancelled() => return Err(AppError::cancelled("Local path suggestions were cancelled")),
                result = directory.next_entry() => result.map_err(|error| AppError::infrastructure_with_source("Reading the local suggestion directory failed", error))?,
            };
            let Some(entry) = entry else { break };
            if entries.len() >= MAX_DIRECTORY_ENTRIES {
                complete = false;
                break;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.chars().any(char::is_control) {
                continue;
            }
            let metadata = tokio::select! {
                _ = cancellation.cancelled() => return Err(AppError::cancelled("Local path suggestions were cancelled")),
                result = entry.metadata() => match result { Ok(value) => value, Err(_) => continue },
            };
            entries.push(LocalEntry {
                executable: is_executable(&name, &metadata),
                directory: metadata.is_dir(),
                name,
            });
        }
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        let entries = Arc::new(entries);
        if complete {
            let mut cache = self.directories.lock().await;
            if cache.len() >= MAX_CACHE_DIRECTORIES
                && !cache.contains_key(path)
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, (created, _))| *created)
                    .map(|(key, _)| key.clone())
            {
                cache.remove(&oldest);
            }
            cache.insert(path.to_owned(), (Instant::now(), Arc::clone(&entries)));
        }
        Ok(entries)
    }

    async fn paths(
        &self,
        request: &CommandSuggestionRequest,
        prefix: &ParsedPrefix,
        cancellation: &CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>> {
        let path_context = prefix.token.value.contains(['/', '\\'])
            || syntax::command_name(prefix).is_some_and(syntax::accepts_bare_path);
        if !path_context {
            return Ok(Vec::new());
        }
        let (parent, typed) = split_path(&prefix.token.value);
        let Some(directory) = resolve_directory(parent, request.cwd.as_deref()) else {
            return Ok(Vec::new());
        };
        let entries = self.directory_entries(&directory, cancellation).await?;
        let separator = if cfg!(windows) && parent.contains('\\') {
            '\\'
        } else if parent.contains('/')
            || matches!(prefix.shell, ShellFamily::Posix | ShellFamily::Fish)
        {
            '/'
        } else {
            std::path::MAIN_SEPARATOR
        };
        let mut candidates = Vec::new();
        #[cfg(windows)]
        let mut case_insensitive = None;
        #[cfg(windows)]
        let mut case_probes = 0usize;
        for entry in entries.iter() {
            if entry.name.starts_with('.') && !typed.starts_with('.') {
                continue;
            }
            let suffix = if let Some(suffix) = entry.name.strip_prefix(typed) {
                suffix
            } else {
                #[cfg(not(windows))]
                {
                    continue;
                }
                #[cfg(windows)]
                {
                    let Some(suffix) = case_variant_suffix(&entry.name, typed) else {
                        continue;
                    };
                    let insensitive = match case_insensitive {
                        Some(value) => value,
                        None => {
                            let value =
                                directory_is_case_insensitive(&directory, cancellation).await?;
                            case_insensitive = Some(value);
                            value
                        }
                    };
                    if !insensitive || case_probes >= MAX_CANDIDATES {
                        continue;
                    }
                    case_probes += 1;
                    let original = directory.join(&entry.name);
                    let variant = directory.join(format!("{typed}{suffix}"));
                    if !same_windows_entry(original, variant, cancellation).await? {
                        continue;
                    }
                    suffix
                }
            };
            let mut display = format!("{parent}{}", entry.name);
            let mut completed = format!("{parent}{typed}{suffix}");
            if entry.directory {
                display.push(separator);
                completed.push(separator);
            }
            let Some(replacement) =
                syntax::append_literal(&request.input, request.cursor, prefix, &completed)
            else {
                continue;
            };
            candidates.push(local_candidate(
                request,
                prefix,
                SuggestionProviderKind::LocalPath,
                &display,
                replacement,
                if entry.directory {
                    "Local directory"
                } else {
                    "Local file"
                },
                prefix_score(typed, &entry.name, entry.directory),
            ));
            if candidates.len() >= MAX_CANDIDATES {
                break;
            }
        }
        Ok(candidates)
    }

    async fn commands(
        &self,
        request: &CommandSuggestionRequest,
        prefix: &ParsedPrefix,
        cancellation: &CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>> {
        if !syntax::is_command_position(prefix)
            || prefix.token.value.is_empty()
            || prefix.token.value.contains(['/', '\\'])
        {
            return Ok(Vec::new());
        }
        let cached = self
            .commands
            .lock()
            .await
            .clone()
            .filter(|(created, _)| created.elapsed() < COMMAND_TTL);
        let names = if let Some((_, names)) = cached {
            names
        } else {
            let mut names = HashSet::new();
            let mut complete = true;
            let path = std::env::var_os("PATH").unwrap_or_default();
            for directory in std::env::split_paths(&path)
                .filter(|path| path.is_absolute())
                .take(MAX_PATH_DIRECTORIES)
            {
                if cancellation.is_cancelled() {
                    return Err(AppError::cancelled("Local command suggestions were cancelled"));
                }
                if is_network_or_device_path(&directory) {
                    complete = false;
                    continue;
                }
                match self.directory_entries(&directory, cancellation).await {
                    Ok(entries) => names.extend(
                        entries
                            .iter()
                            .filter(|entry| entry.executable && !entry.directory)
                            .map(|entry| entry.name.clone()),
                    ),
                    Err(error) if cancellation.is_cancelled() => return Err(error),
                    Err(_) => complete = false,
                }
            }
            let mut names = names.into_iter().collect::<Vec<_>>();
            names.sort();
            names.truncate(8_192);
            let names = Arc::new(names);
            if complete {
                *self.commands.lock().await = Some((Instant::now(), Arc::clone(&names)));
            }
            names
        };
        Ok(names
            .iter()
            .filter(|name| name.starts_with(&prefix.token.value))
            .filter_map(|name| {
                let replacement =
                    syntax::append_literal(&request.input, request.cursor, prefix, name)?;
                Some(local_candidate(
                    request,
                    prefix,
                    SuggestionProviderKind::LocalCommand,
                    name,
                    replacement,
                    "Local PATH command",
                    prefix_score(&prefix.token.value, name, false) - 0.1,
                ))
            })
            .take(MAX_CANDIDATES)
            .collect())
    }
}

#[async_trait::async_trait]
impl CommandSuggestionProvider for LocalCommandSuggestionProvider {
    fn supported_providers(&self) -> Vec<SuggestionProviderKind> {
        vec![
            SuggestionProviderKind::LocalPath,
            SuggestionProviderKind::LocalCommand,
        ]
    }

    fn supports_provider_target(
        &self,
        provider: SuggestionProviderKind,
        target: CommandHistoryTarget,
    ) -> bool {
        target == CommandHistoryTarget::Local
            && matches!(
                provider,
                SuggestionProviderKind::LocalPath | SuggestionProviderKind::LocalCommand
            )
    }

    async fn suggest(
        &self,
        request: CommandSuggestionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The local suggestion query was cancelled"));
        }
        if request.target != CommandHistoryTarget::Local
            || request.cursor != request.input.chars().count()
            || request.input.len() > 32_000
            || request.input.chars().any(char::is_control)
        {
            return Ok(Vec::new());
        }
        let Some(prefix) = syntax::parse_prefix(
            &request.input,
            request.cursor,
            syntax::named_shell_family(request.shell.as_deref()),
        ) else {
            return Ok(Vec::new());
        };
        let mut candidates = Vec::new();
        if requested(&request, SuggestionProviderKind::LocalPath) {
            candidates.extend(self.paths(&request, &prefix, &cancellation).await?);
        }
        if requested(&request, SuggestionProviderKind::LocalCommand) {
            candidates.extend(self.commands(&request, &prefix, &cancellation).await?);
        }
        Ok(candidates)
    }
}

pub(super) async fn git_suggestions(
    request: &CommandSuggestionRequest,
    cancellation: CancellationToken,
) -> AppResult<Vec<CommandSuggestionCandidate>> {
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Local Git suggestions were cancelled"));
    }
    if !requested(request, SuggestionProviderKind::Git)
        || request.cursor != request.input.chars().count()
        || request.input.len() > 32_000
        || request.input.chars().any(char::is_control)
    {
        return Ok(Vec::new());
    }
    let Some(cwd) = request.cwd.as_deref().filter(|cwd| {
        Path::new(cwd).is_absolute()
            && !is_network_or_device_path(Path::new(cwd))
            && !cwd.chars().any(char::is_control)
    }) else {
        return Ok(Vec::new());
    };
    let Some(prefix) = syntax::parse_prefix(
        &request.input,
        request.cursor,
        syntax::named_shell_family(request.shell.as_deref()),
    ) else {
        return Ok(Vec::new());
    };
    let words = prefix
        .preceding_words
        .iter()
        .map(|word| word.value.as_str())
        .collect::<Vec<_>>();
    if words.first().copied() != Some("git") {
        return Ok(Vec::new());
    }
    let choices = if words.len() == 1 {
        [
            "add", "branch", "checkout", "clone", "commit", "diff", "fetch", "log", "merge",
            "pull", "push", "rebase", "restore", "status", "switch", "tag",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
    } else if words.len() == 2
        && matches!(
            words[1],
            "branch"
                | "checkout"
                | "diff"
                | "log"
                | "merge"
                | "rebase"
                | "restore"
                | "show"
                | "switch"
                | "tag"
        )
        && !prefix.token.value.starts_with('-')
    {
        read_git_refs(cwd, &cancellation).await?
    } else {
        Vec::new()
    };
    Ok(choices
        .into_iter()
        .filter(|name| name.starts_with(&prefix.token.value) && !name.starts_with('-'))
        .filter_map(|name| {
            let replacement =
                syntax::append_literal(&request.input, request.cursor, &prefix, &name)?;
            Some(local_candidate(
                request,
                &prefix,
                SuggestionProviderKind::Git,
                &name,
                replacement,
                "Local Git",
                prefix_score(&prefix.token.value, &name, false) - 0.05,
            ))
        })
        .take(MAX_CANDIDATES)
        .collect())
}

async fn read_git_refs(cwd: &str, cancellation: &CancellationToken) -> AppResult<Vec<String>> {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .args([
            "-c",
            "core.fsmonitor=false",
            "for-each-ref",
            "--count=500",
            "--format=%(refname:short)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(AppError::infrastructure_with_source(
                "Starting the local Git suggestions failed",
                error,
            ));
        }
    };
    let operation = async {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::infrastructure("The local Git output is unavailable"))?;
        let mut bytes = Vec::new();
        stdout
            .take(256 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| {
                AppError::infrastructure_with_source("Reading the local Git references failed", error)
            })?;
        if bytes.len() > 256 * 1024 {
            return Err(AppError::invalid("The local Git reference output exceeds the limit"));
        }
        let status = child.wait().await.map_err(|error| {
            AppError::infrastructure_with_source("Waiting for local Git to finish failed", error)
        })?;
        Ok::<_, AppError>((status, bytes))
    };
    let outcome = tokio::select! {
        _ = cancellation.cancelled() => Err(AppError::cancelled("Local Git suggestions were cancelled")),
        result = tokio::time::timeout(Duration::from_secs(2), operation) => match result {
            Ok(result) => result,
            Err(_) => Err(AppError::timeout("Local Git suggestions timed out")),
        }
    };
    let (status, stdout) = match outcome {
        Ok(output) => output,
        Err(error) => {
            stop_git_process(&mut child).await?;
            return Err(error);
        }
    };
    if !status.success() {
        return Ok(Vec::new());
    }
    let text =
        std::str::from_utf8(&stdout).map_err(|_| AppError::invalid("The local Git reference encoding is invalid"))?;
    let mut refs = text
        .lines()
        .filter(|line| !line.is_empty() && !line.chars().any(char::is_control))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    refs.sort();
    refs.dedup();
    Ok(refs)
}

async fn stop_git_process(child: &mut tokio::process::Child) -> AppResult<()> {
    let _ = child.start_kill();
    match tokio::time::timeout(Duration::from_millis(750), child.wait()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(AppError::infrastructure_with_source(
            "Waiting for the local Git process to exit failed",
            error,
        )),
        Err(_) => Err(AppError::outcome_unknown("The local Git process was not reaped in time")),
    }
}

fn split_path(value: &str) -> (&str, &str) {
    let separator = if cfg!(windows) {
        value.rfind(['/', '\\'])
    } else {
        value.rfind('/')
    };
    match separator {
        Some(index) => (&value[..=index], &value[index + 1..]),
        None => ("", value),
    }
}

#[cfg(windows)]
fn case_variant_suffix<'a>(name: &'a str, typed: &str) -> Option<&'a str> {
    let mut positions = name.char_indices();
    for _ in typed.chars() {
        positions.next()?;
    }
    let end = positions.next().map_or(name.len(), |(index, _)| index);
    (name[..end].to_uppercase() == typed.to_uppercase()).then_some(&name[end..])
}

#[cfg(windows)]
async fn directory_is_case_insensitive(
    path: &Path,
    cancellation: &CancellationToken,
) -> AppResult<bool> {
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Local path suggestions were cancelled"));
    }
    let path = path.to_owned();
    tokio::select! {
        _ = cancellation.cancelled() => Err(AppError::cancelled("Local path suggestions were cancelled")),
        result = tokio::task::spawn_blocking(move || windows_directory_is_case_insensitive(&path)) => {
            result.map_err(|source| AppError::infrastructure_with_source("Querying the case sensitivity of the local directory failed", source))
        }
    }
}

#[cfg(windows)]
fn windows_directory_is_case_insensitive(path: &Path) -> bool {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FileCaseSensitiveInfo,
        GetFileInformationByHandleEx,
    };

    let Ok(directory) = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    else {
        return false;
    };
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // SAFETY: The folder handle stays valid during the call and `info` has the right size.
    let success = unsafe {
        GetFileInformationByHandleEx(
            directory.as_raw_handle(),
            FileCaseSensitiveInfo,
            (&mut info as *mut FILE_CASE_SENSITIVE_INFO).cast(),
            std::mem::size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
        )
    };
    success != 0 && info.Flags == 0
}

#[cfg(windows)]
async fn same_windows_entry(
    original: PathBuf,
    variant: PathBuf,
    cancellation: &CancellationToken,
) -> AppResult<bool> {
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Local path suggestions were cancelled"));
    }
    tokio::select! {
        _ = cancellation.cancelled() => Err(AppError::cancelled("Local path suggestions were cancelled")),
        result = tokio::task::spawn_blocking(move || {
            match (windows_file_identity(&original), windows_file_identity(&variant)) {
                (Some(original), Some(variant)) => original == variant,
                _ => false,
            }
        }) => result.map_err(|source| AppError::infrastructure_with_source("Checking the local path identity failed", source)),
    }
}

#[cfg(windows)]
fn windows_file_identity(path: &Path) -> Option<(u64, [u8; 16])> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut info = FILE_ID_INFO::default();
    // SAFETY: The file handle stays valid during the call and `info` is a writable FILE_ID_INFO.
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if success == 0 || info.FileId.Identifier.iter().all(|byte| *byte == 0) {
        return None;
    }
    Some((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn resolve_directory(parent: &str, cwd: Option<&str>) -> Option<PathBuf> {
    if parent.starts_with(['~', '$']) || parent.chars().any(char::is_control) {
        return None;
    }
    let path = Path::new(parent);
    let directory = if path.is_absolute() {
        path.to_owned()
    } else {
        let cwd = Path::new(cwd?);
        if !cwd.is_absolute() {
            return None;
        }
        cwd.join(path)
    };
    (!is_network_or_device_path(&directory)).then_some(directory)
}

fn is_network_or_device_path(path: &Path) -> bool {
    cfg!(windows)
        && matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if !matches!(prefix.kind(), Prefix::Disk(_))
        )
}

fn is_executable(name: &str, metadata: &std::fs::Metadata) -> bool {
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = name;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        let Some(extension) = Path::new(name).extension().and_then(|value| value.to_str()) else {
            return false;
        };
        let extensions =
            std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
        extension.eq_ignore_ascii_case("ps1")
            || extensions.split(';').any(|value| {
                value
                    .trim_start_matches('.')
                    .eq_ignore_ascii_case(extension)
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = name;
        false
    }
}

fn local_candidate(
    request: &CommandSuggestionRequest,
    prefix: &ParsedPrefix,
    provider: SuggestionProviderKind,
    display: &str,
    replacement: String,
    description: &str,
    score: f64,
) -> CommandSuggestionCandidate {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    provider.hash(&mut hasher);
    request.cwd.hash(&mut hasher);
    display.hash(&mut hasher);
    let id = format!("local:{:016x}", hasher.finish());
    CommandSuggestionCandidate {
        id: id.clone(),
        provider,
        activation: CommandSuggestionActivation::Insert,
        display_text: display.to_owned(),
        replacement_text: replacement,
        replacement_range: CommandSuggestionReplacementRange {
            start: prefix.token.start,
            end: request.cursor,
        },
        suffix: String::new(),
        score,
        sensitivity: CommandSuggestionSensitivity::Normal,
        description: Some(description.to_owned()),
        source_explanation: Some(description.to_owned()),
        merged_source_explanations: Vec::new(),
        source_id: Some(id),
        allowed_presentations: CommandSuggestionCandidate::allowed_for(
            CommandSuggestionSensitivity::Normal,
        ),
        accept_boundaries: Vec::new(),
        context_key: request.context_key.clone(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/local_command_suggestion_sources.rs"]
mod tests;
