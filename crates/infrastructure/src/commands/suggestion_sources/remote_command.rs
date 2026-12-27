//! Programs on the server, from a fixed PATH query and one folder level over SFTP.

use std::{collections::HashSet, sync::Arc};

use dustterm_application::AppResult;
use dustterm_domain::{
    commands::{CommandSuggestionCandidate, SuggestionProviderKind},
    files::FileEntryKind,
};

use super::{
    CandidateContext, MAX_COMMAND_ENTRIES, MAX_PATH_DIRECTORIES, RemoteCommandSuggestionProvider,
    RemoteSuggestionQuery, candidate, prefix_score,
    syntax::{ParsedPrefix, ShellFamily, is_command_position},
};

const POSIX_PATH_PROBE: &str = "printenv";
const POWERSHELL_PATH_PROBE: &str = "Get-Item";
const POWERSHELL_PATH_ARGUMENT: &str = "Env:Path";
const POSIX_BUILTINS: &[&str] = &[
    "alias", "bg", "break", "cd", "command", "continue", "echo", "eval", "exec", "exit", "export",
    "false", "fg", "getopts", "hash", "jobs", "kill", "printf", "pwd", "read", "readonly",
    "return", "set", "shift", "source", "test", "times", "trap", "true", "type", "ulimit", "umask",
    "unalias", "unset", "wait",
];

pub(super) fn requires_remote_query(prefix: &ParsedPrefix) -> bool {
    is_command_position(prefix)
        && !prefix.token.value.is_empty()
        && !prefix.token.value.contains('/')
        && !prefix.token.value.contains('\\')
}

pub(super) async fn suggestions(
    provider: &RemoteCommandSuggestionProvider,
    query: &RemoteSuggestionQuery<'_>,
) -> AppResult<Vec<CommandSuggestionCandidate>> {
    let request = query.request;
    let prefix = query.prefix;
    let host_id = query.host_id;
    let Some((shell_kind, shell_dialect)) = query.trusted_shell else {
        return Ok(Vec::new());
    };
    if !matches!(
        shell_kind,
        dustterm_application::connections::RemoteShellKind::Bash
            | dustterm_application::connections::RemoteShellKind::Zsh
            | dustterm_application::connections::RemoteShellKind::Fish
            | dustterm_application::connections::RemoteShellKind::PowerShell
    ) || shell_dialect == dustterm_domain::connections::RemoteShellDialect::Unknown
        || !is_command_position(prefix)
    {
        return Ok(Vec::new());
    }
    let typed = &prefix.token.value;
    if typed.contains('/') || typed.contains('\\') {
        return Ok(Vec::new());
    }
    let names = executable_names(provider, query).await?;
    let Some(names) = names else {
        return Ok(Vec::new());
    };
    let mut candidates = names
        .iter()
        .filter(|name| name.starts_with(typed))
        .filter_map(|name| {
            let replacement =
                super::syntax::append_literal(&request.input, request.cursor, prefix, name)?;
            let score = prefix_score(typed, name, false) - 0.1;
            Some(candidate(
                CandidateContext {
                    request,
                    provider: SuggestionProviderKind::RemoteCommand,
                    token_start: prefix.token.start,
                },
                name.clone(),
                replacement,
                "Remote executable command",
                score,
                &format!("{}:{}", host_id.as_str(), name),
            ))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.display_text.cmp(&right.display_text))
    });
    candidates.truncate(MAX_COMMAND_ENTRIES.min(100));
    Ok(candidates)
}

async fn executable_names(
    provider: &RemoteCommandSuggestionProvider,
    query: &RemoteSuggestionQuery<'_>,
) -> AppResult<Option<Arc<Vec<String>>>> {
    let request = query.request;
    let shell = query.prefix.shell;
    let host_id = query.host_id;
    let cancellation = query.cancellation;
    let operation_deadline = query.operation_deadline;
    let key = RemoteCommandSuggestionProvider::command_cache_key(host_id, request);
    if let Some(names) = provider.executables.get(&key).await {
        return Ok(Some(names));
    }
    if provider.executables.is_backing_off(&key).await {
        return Err(dustterm_application::AppError::infrastructure(
            "Remote command suggestions are unavailable right now",
        ));
    }
    if query.lease.is_none() {
        return Ok(None);
    }
    let gate = provider.executables.gate(&key);
    let guard = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(dustterm_application::AppError::cancelled("Remote command suggestions were cancelled")),
        _ = tokio::time::sleep_until(operation_deadline) => return Err(dustterm_application::AppError::timeout("Querying remote command suggestions timed out")),
        guard = super::cache::lock_gate(gate, cancellation) => guard,
    };
    let Some(_guard) = guard else {
        return Err(dustterm_application::AppError::cancelled(
            "Remote command suggestions were cancelled",
        ));
    };
    if let Some(names) = provider.executables.get(&key).await {
        return Ok(Some(names));
    }
    if provider.executables.is_backing_off(&key).await {
        return Err(dustterm_application::AppError::infrastructure(
            "Remote command suggestions are unavailable right now",
        ));
    }

    let (program, arguments) = match shell {
        ShellFamily::Posix | ShellFamily::Fish => (POSIX_PATH_PROBE, vec!["PATH".to_owned()]),
        ShellFamily::PowerShell => (
            POWERSHELL_PATH_PROBE,
            vec![POWERSHELL_PATH_ARGUMENT.to_owned()],
        ),
        ShellFamily::Unknown => return Ok(None),
    };
    let path_output = provider
        .execute_read_only(
            query,
            super::ReadOnlyCommand {
                source: SuggestionProviderKind::RemoteCommand,
                program,
                arguments,
                working_directory: None,
            },
        )
        .await;
    let path_output = match path_output {
        Ok(output) => output,
        Err(error) => {
            if !cancellation.is_cancelled() {
                provider
                    .executables
                    .mark_failure(key, super::REMOTE_FAILURE_BACKOFF)
                    .await;
            }
            return Err(error);
        }
    };
    let Some(path_output) = path_output else {
        provider
            .executables
            .mark_failure(key, super::REMOTE_FAILURE_BACKOFF)
            .await;
        return Err(dustterm_application::AppError::remote_exit(None));
    };
    let Some(path_line) = path_value(&path_output, shell) else {
        provider
            .executables
            .mark_failure(key, super::REMOTE_FAILURE_BACKOFF)
            .await;
        return Err(dustterm_application::AppError::remote_exit(None));
    };
    if path_line.len() > 8 * 1024 || path_line.chars().any(char::is_control) {
        provider
            .executables
            .mark_failure(key, super::REMOTE_FAILURE_BACKOFF)
            .await;
        return Err(dustterm_application::AppError::remote_exit(None));
    }

    let mut directories = Vec::new();
    for path in path_directories(&path_line, shell) {
        if !directories
            .iter()
            .any(|existing: &dustterm_domain::files::RemotePath| existing == &path)
        {
            directories.push(path);
        }
        if directories.len() >= MAX_PATH_DIRECTORIES {
            break;
        }
    }

    let mut names = HashSet::new();
    if shell == ShellFamily::Posix {
        names.extend(POSIX_BUILTINS.iter().map(|name| (*name).to_owned()));
    }
    let (directory_results, completed_all_directories) = match provider
        .batch_directory_entries(
            SuggestionProviderKind::RemoteCommand,
            host_id,
            &directories,
            query.lease,
            cancellation,
            operation_deadline,
        )
        .await
    {
        Ok(result) => result,
        Err(error) => {
            if !cancellation.is_cancelled() {
                provider
                    .executables
                    .mark_failure(key, super::REMOTE_FAILURE_BACKOFF)
                    .await;
            }
            return Err(error);
        }
    };
    for entries in directory_results {
        names.extend(
            entries
                .iter()
                .filter(|entry| {
                    matches!(entry.kind, FileEntryKind::File | FileEntryKind::Symlink)
                        && entry.executable
                })
                .map(|entry| entry.name.clone()),
        );
    }

    let mut names = names.into_iter().collect::<Vec<_>>();
    names.sort();
    names.truncate(MAX_COMMAND_ENTRIES);
    if completed_all_directories {
        provider
            .executables
            .insert(key.clone(), names.clone())
            .await;
        Ok(provider.executables.get(&key).await)
    } else if names.is_empty() {
        provider
            .executables
            .mark_failure(key, super::REMOTE_FAILURE_BACKOFF)
            .await;
        provider.mark_host_failure(host_id, false).await;
        query.mark_host_failure_recorded();
        Ok(None)
    } else {
        provider
            .executables
            .mark_failure(key, super::REMOTE_FAILURE_BACKOFF)
            .await;
        provider.mark_host_failure(host_id, false).await;
        query.mark_host_failure_recorded();
        Ok(Some(Arc::new(names)))
    }
}

fn path_value(output: &[u8], shell: ShellFamily) -> Option<String> {
    let text = std::str::from_utf8(output).ok()?;
    let value = match shell {
        ShellFamily::Posix | ShellFamily::Fish => {
            text.lines().next()?.trim_end_matches('\r').to_owned()
        }
        ShellFamily::PowerShell => text.lines().find_map(|line| {
            let line = line.trim_start();
            let (name, value) = line.split_once(char::is_whitespace)?;
            name.eq_ignore_ascii_case("Path")
                .then(|| value.trim().trim_end_matches('\r').to_owned())
        })?,
        ShellFamily::Unknown => return None,
    };
    if value.is_empty() || value.ends_with("...") || value.ends_with('…') {
        return None;
    }
    Some(value)
}

fn path_directories(value: &str, shell: ShellFamily) -> Vec<dustterm_domain::files::RemotePath> {
    let delimiter = match shell {
        ShellFamily::Posix | ShellFamily::Fish => ':',
        ShellFamily::PowerShell if value.contains(';') || looks_like_windows_path(value) => ';',
        ShellFamily::PowerShell => ':',
        ShellFamily::Unknown => return Vec::new(),
    };
    value
        .split(delimiter)
        .filter_map(|entry| path_directory(entry, shell))
        .take(MAX_PATH_DIRECTORIES)
        .collect()
}

fn path_directory(entry: &str, shell: ShellFamily) -> Option<dustterm_domain::files::RemotePath> {
    let entry = entry.trim();
    if entry.is_empty() || entry.chars().any(char::is_control) {
        return None;
    }
    if entry.starts_with('/') {
        return super::parse_remote_path(entry);
    }
    if shell != ShellFamily::PowerShell
        || entry.starts_with('\\')
        || entry.starts_with('%')
        || entry.starts_with('$')
        || entry.starts_with('~')
    {
        return None;
    }
    let bytes = entry.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
    {
        return None;
    }
    let tail = entry[3..].replace('\\', "/");
    let normalized = if tail.is_empty() {
        format!("/{}/", &entry[..2])
    } else {
        format!("/{}/{}", &entry[..2], tail)
    };
    super::parse_remote_path(&normalized)
}

fn looks_like_windows_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}
