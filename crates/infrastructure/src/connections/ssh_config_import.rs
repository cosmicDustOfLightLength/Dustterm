//! Reads an OpenSSH config file and imports hosts from it.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::{
        SshConfigImportConflict, SshConfigImportEntry, SshConfigImportFailure,
        SshConfigImportPreview, SshConfigImportReport, SshConfigImportService,
        SshConfigImportSkipped,
        management::{
            HostAuthenticationMode, HostDraft, HostManagementService,
            HostTerminalOptions, ManagedHost,
        },
    },
};
use dustterm_domain::{
    connections::{
        DEFAULT_SSH_KEEPALIVE_MS, HostEndpoint, RemoteProtocol, SshAuthentication, SshHostKeyPolicy,
    },
    identity::HostId,
};

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_INCLUDE_DEPTH: usize = 4;
const MAX_FILES: usize = 256;
const MAX_STATEMENTS: usize = 16_384;
const MAX_HOST_PATTERNS: usize = 4_096;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshConfigImportCandidate {
    pub entry: SshConfigImportEntry,
    pub host_key_policy: SshHostKeyPolicy,
    pub keepalive_interval_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshConfigImportPolicyConflict {
    pub candidate: SshConfigImportCandidate,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SshConfigImportPolicyPreview {
    pub candidates: Vec<SshConfigImportCandidate>,
    pub conflicts: Vec<SshConfigImportPolicyConflict>,
    pub skipped: Vec<SshConfigImportSkipped>,
}

pub struct FileSshConfigImportService;

#[async_trait]
impl SshConfigImportService for FileSshConfigImportService {
    async fn preview(
        &self,
        path: Option<&Path>,
        existing_hosts: &[ManagedHost],
    ) -> AppResult<SshConfigImportPreview> {
        preview_ssh_config_import(path, existing_hosts).await
    }

    async fn import(
        &self,
        entries: Vec<SshConfigImportEntry>,
        hosts: &HostManagementService,
        group_id: Option<String>,
    ) -> AppResult<SshConfigImportReport> {
        import_ssh_config_entries(entries, hosts, group_id).await
    }
}

pub async fn preview_ssh_config_import(
    path: Option<&Path>,
    existing_hosts: &[ManagedHost],
) -> AppResult<SshConfigImportPreview> {
    let ssh_directory = dirs::home_dir()
        .ok_or_else(|| AppError::not_found("The user's home directory could not be determined"))?
        .join(".ssh");
    let preview = preview_ssh_config_import_with_root(path, &ssh_directory, existing_hosts).await?;
    Ok(legacy_preview(preview))
}

pub async fn preview_ssh_config_import_with_root(
    path: Option<&Path>,
    include_root: &Path,
    existing_hosts: &[ManagedHost],
) -> AppResult<SshConfigImportPolicyPreview> {
    let path = path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| include_root.join("config"));
    let include_root = include_root.to_path_buf();
    let existing = existing_hosts.to_vec();
    tokio::task::spawn_blocking(move || preview_blocking(&path, &include_root, &existing))
        .await
        .map_err(|error| AppError::infrastructure_with_source("The SSH config parse task failed", error))?
}

fn legacy_preview(preview: SshConfigImportPolicyPreview) -> SshConfigImportPreview {
    let mut result = SshConfigImportPreview {
        skipped: preview.skipped,
        ..Default::default()
    };
    for candidate in preview.candidates {
        if candidate.host_key_policy == SshHostKeyPolicy::Strict {
            result.skipped.push(SshConfigImportSkipped {
                name: candidate.entry.name,
                reason: "A strict host key policy needs the import interface that carries the policy".into(),
            });
        } else {
            result.candidates.push(candidate.entry);
        }
    }
    for conflict in preview.conflicts {
        if conflict.candidate.host_key_policy == SshHostKeyPolicy::Strict {
            result.skipped.push(SshConfigImportSkipped {
                name: conflict.candidate.entry.name,
                reason: "A strict host key policy needs the import interface that carries the policy".into(),
            });
        } else {
            result.conflicts.push(SshConfigImportConflict {
                entry: conflict.candidate.entry,
                reason: conflict.reason,
            });
        }
    }
    result
}

pub async fn preview_ssh_config_import_in_root(
    path: Option<&Path>,
    include_root: &Path,
    existing_hosts: &[ManagedHost],
) -> AppResult<SshConfigImportPreview> {
    Ok(legacy_preview(
        preview_ssh_config_import_with_root(path, include_root, existing_hosts).await?,
    ))
}

pub async fn import_ssh_config_entries(
    entries: Vec<SshConfigImportEntry>,
    hosts: &HostManagementService,
    group_id: Option<String>,
) -> AppResult<SshConfigImportReport> {
    let entries = entries
        .into_iter()
        .map(|entry| {
            let keepalive_interval_ms = entry.keepalive_interval_ms;
            SshConfigImportCandidate {
                entry,
                host_key_policy: SshHostKeyPolicy::AutoTrust,
                keepalive_interval_ms,
            }
        })
        .collect();
    import_ssh_config_entries_with_policy(entries, hosts, group_id).await
}

pub async fn import_ssh_config_entries_with_policy(
    entries: Vec<SshConfigImportCandidate>,
    hosts: &HostManagementService,
    group_id: Option<String>,
) -> AppResult<SshConfigImportReport> {
    let mut report = SshConfigImportReport::default();
    let mut entries = entries.into_iter();
    while let Some(candidate) = entries.next() {
        let SshConfigImportCandidate {
            entry,
            host_key_policy,
            keepalive_interval_ms,
        } = candidate;
        if let Err(error) = validate_import_entry(&entry) {
            report.failed.push(SshConfigImportFailure {
                name: entry.name,
                host_id: None,
                error,
            });
            continue;
        }
        let existing = match hosts.list_hosts().await {
            Ok(existing) => existing,
            Err(error) => {
                report.failed.push(SshConfigImportFailure {
                    name: entry.name,
                    host_id: None,
                    error,
                });
                report
                    .skipped
                    .extend(entries.map(|candidate| SshConfigImportSkipped {
                        name: candidate.entry.name,
                        reason: "The host directory cannot be read; nothing more was written".into(),
                    }));
                break;
            }
        };
        if let Some(reason) = conflict_reason(&entry, &existing) {
            report.skipped.push(SshConfigImportSkipped {
                name: entry.name,
                reason,
            });
            continue;
        }
        let id = HostId::new();
        let name = entry.name.clone();
        match hosts
            .save_host(
                entry_to_draft(
                    entry,
                    id.clone(),
                    group_id.clone(),
                    host_key_policy,
                    keepalive_interval_ms,
                ),
                None,
            )
            .await
        {
            Ok(host) => report.imported.push(host),
            Err(error) => {
                let unknown = error.public_code() == PublicErrorCode::OutcomeUnknown;
                report.failed.push(SshConfigImportFailure {
                    name,
                    host_id: Some(id),
                    error,
                });
                if unknown {
                    report
                        .skipped
                        .extend(entries.map(|candidate| SshConfigImportSkipped {
                            name: candidate.entry.name,
                            reason: "The previous write result is unknown; read it back by host ID first".into(),
                        }));
                    break;
                }
            }
        }
    }
    Ok(report)
}

fn validate_import_entry(entry: &SshConfigImportEntry) -> AppResult<()> {
    if entry.name.trim().is_empty()
        || entry.name.chars().count() > 128
        || entry.name.chars().any(char::is_control)
        || entry.endpoint.validate().is_err()
    {
        return Err(AppError::invalid("The configuration of an imported SSH host is invalid"));
    }
    if entry.identity_file.as_ref().is_some_and(|path| {
        path.to_str()
            .is_none_or(|value| value.trim().is_empty() || value.chars().any(char::is_control))
    }) {
        return Err(AppError::invalid("The imported SSH private key path is invalid"));
    }
    Ok(())
}

fn authentication_for_path(
    path: Option<PathBuf>,
) -> (Option<SshAuthentication>, HostAuthenticationMode) {
    match path {
        Some(path) => (
            Some(SshAuthentication::PrivateKey {
                path: Some(path),
                secret: None,
                passphrase: None,
            }),
            HostAuthenticationMode::PrivateKey,
        ),
        None => (
            Some(SshAuthentication::Agent),
            HostAuthenticationMode::Agent,
        ),
    }
}

fn entry_to_draft(
    entry: SshConfigImportEntry,
    id: HostId,
    group_id: Option<String>,
    host_key_policy: SshHostKeyPolicy,
    keepalive_interval_ms: Option<u64>,
) -> HostDraft {
    let (authentication, authentication_mode) = authentication_for_path(entry.identity_file);
    HostDraft {
        icon: None,
        id: Some(id),
        group_id,
        name: entry.name,
        note: None,
        protocol: RemoteProtocol::Ssh,
        endpoint: entry.endpoint,
        authentication,
        authentication_mode,
        serial: None,
        tags: Vec::new(),
        sort_order: 0,
        alive_check: None,
        connect_timeout_ms: 30_000,
        keepalive_interval_ms,
        terminal_options: HostTerminalOptions {
            forward_agent: entry.forward_agent,
            host_key_policy,
            // As for a host added by hand.
            plain_shell: true,
            ..Default::default()
        },
        sftp_options: Default::default(),
    }
}

fn same_endpoint(left: &HostEndpoint, right: &HostEndpoint) -> bool {
    left.port == right.port && left.host.eq_ignore_ascii_case(&right.host)
}

fn conflict_reason(entry: &SshConfigImportEntry, existing: &[ManagedHost]) -> Option<String> {
    let normalized_name = entry.name.to_lowercase();
    if existing
        .iter()
        .any(|host| host.name.to_lowercase() == normalized_name)
    {
        Some("A host with the same name exists".into())
    } else if existing
        .iter()
        .any(|host| same_endpoint(&host.endpoint, &entry.endpoint))
    {
        Some("The same SSH network endpoint exists".into())
    } else {
        None
    }
}

#[derive(Clone)]
enum Statement {
    Host(Vec<String>),
    Option(String, Vec<String>),
    Include(Vec<Statement>),
    Match,
}

#[derive(Default)]
struct Loader {
    aliases: Vec<String>,
    skipped: Vec<SshConfigImportSkipped>,
    files: usize,
    total_bytes: usize,
    statements: usize,
    include_root: Option<PathBuf>,
}

impl Loader {
    fn include_root(&mut self, base: &Path) -> AppResult<PathBuf> {
        if let Some(root) = &self.include_root {
            return Ok(root.clone());
        }
        let root = fs::canonicalize(base).map_err(|error| {
            AppError::infrastructure_with_source("The SSH Include root directory cannot be read", error)
        })?;
        self.include_root = Some(root.clone());
        Ok(root)
    }
}

fn preview_blocking(
    path: &Path,
    include_root: &Path,
    existing: &[ManagedHost],
) -> AppResult<SshConfigImportPolicyPreview> {
    let mut loader = Loader::default();
    let statements = load_file(path, include_root, 0, &mut Vec::new(), &mut loader)?;
    let mut preview = SshConfigImportPolicyPreview {
        skipped: loader.skipped,
        ..Default::default()
    };
    let mut seen_names = HashSet::new();
    for alias in loader.aliases {
        if !seen_names.insert(alias.to_ascii_lowercase()) {
            continue;
        }
        let mut discovery = Evaluated::default();
        evaluate(&statements, &alias, &mut true, &mut discovery);
        if !discovery.discovered {
            preview.skipped.push(SshConfigImportSkipped {
                name: alias,
                reason: "The Include condition around this alias does not apply to it".into(),
            });
            continue;
        }
        let entry = match resolve_entry(&alias, &statements) {
            Ok(entry) => entry,
            Err(reason) => {
                preview.skipped.push(SshConfigImportSkipped {
                    name: alias,
                    reason,
                });
                continue;
            }
        };
        let conflict = conflict_reason(&entry.entry, existing).or_else(|| {
            preview
                .candidates
                .iter()
                .find(|other| same_endpoint(&entry.entry.endpoint, &other.entry.endpoint))
                .map(|_| "Has the same network endpoint as another host in this preview".to_owned())
        });
        if let Some(reason) = conflict {
            preview.conflicts.push(SshConfigImportPolicyConflict {
                candidate: entry,
                reason,
            });
        } else {
            preview.candidates.push(entry);
        }
    }
    Ok(preview)
}

fn open_ssh_config_file(path: &Path, include_root: Option<&Path>) -> AppResult<File> {
    let file = File::open(path)
        .map_err(|error| AppError::infrastructure_with_source("The SSH config file cannot be read", error))?;
    if let Some(root) = include_root {
        let actual = opened_config_path(&file)?;
        if !actual.starts_with(root) {
            return Err(AppError::invalid(
                "A file opened by SSH Include is outside the allowed configuration root",
            ));
        }
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn opened_config_path(file: &File) -> AppResult<PathBuf> {
    use std::os::fd::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|error| {
        AppError::infrastructure_with_source("The SSH Include handle path cannot be read", error)
    })
}

#[cfg(target_os = "macos")]
fn opened_config_path(file: &File) -> AppResult<PathBuf> {
    use std::{
        ffi::CStr,
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
    };
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: The file descriptor is valid and F_GETPATH writes into a buffer of PATH_MAX that
    // outlives the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) } < 0 {
        return Err(AppError::infrastructure_with_source(
            "The SSH Include handle path cannot be read",
            std::io::Error::last_os_error(),
        ));
    }
    let bytes = CStr::from_bytes_until_nul(&buffer)
        .map_err(|_| AppError::invalid("The SSH Include handle path is invalid"))?
        .to_bytes();
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(windows)]
fn opened_config_path(file: &File) -> AppResult<PathBuf> {
    use std::{
        os::windows::{ffi::OsStringExt, io::AsRawHandle},
        ptr,
    };
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    // SAFETY: The file handle outlives the call; with length zero the system only returns the
    // needed size.
    let needed = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), ptr::null_mut(), 0, 0) };
    if needed == 0 {
        return Err(AppError::infrastructure_with_source(
            "The SSH Include handle path cannot be read",
            std::io::Error::last_os_error(),
        ));
    }
    let capacity = needed
        .checked_add(1)
        .ok_or_else(|| AppError::invalid("The SSH Include handle path is too long"))?;
    let mut buffer = vec![0u16; capacity as usize];
    // SAFETY: The handle is valid, and the buffer is writable and as large as stated.
    let written = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buffer.as_mut_ptr(), capacity, 0)
    };
    if written == 0 || written >= capacity {
        return Err(AppError::infrastructure_with_source(
            "The SSH Include handle path cannot be read",
            std::io::Error::last_os_error(),
        ));
    }
    buffer.truncate(written as usize);
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer)))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn opened_config_path(_: &File) -> AppResult<PathBuf> {
    Err(AppError::unsupported(
        "This platform cannot verify SSH Include file handles",
    ))
}

fn load_file(
    path: &Path,
    base: &Path,
    depth: usize,
    stack: &mut Vec<PathBuf>,
    loader: &mut Loader,
) -> AppResult<Vec<Statement>> {
    if depth > MAX_INCLUDE_DEPTH || loader.files >= MAX_FILES {
        return Err(AppError::invalid("SSH Include is nested too deeply or has too many files"));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|error| AppError::infrastructure_with_source("The SSH config file cannot be opened", error))?;
    let include_root = if depth > 0 {
        let root = loader.include_root(base)?;
        if !canonical.starts_with(&root) {
            return Err(AppError::invalid("SSH Include leaves the allowed configuration root"));
        }
        Some(root)
    } else {
        None
    };
    if stack.contains(&canonical) {
        return Err(AppError::invalid("SSH Include contains a circular reference"));
    }
    loader.files += 1;
    let file = open_ssh_config_file(&canonical, include_root.as_deref())?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| AppError::infrastructure_with_source("Reading the SSH config file failed", error))?;
    if bytes.len() > MAX_FILE_BYTES as usize
        || loader.total_bytes.saturating_add(bytes.len()) > MAX_TOTAL_BYTES
    {
        return Err(AppError::invalid("The SSH config file is too large"));
    }
    loader.total_bytes += bytes.len();
    let content = std::str::from_utf8(&bytes)
        .map_err(|error| AppError::infrastructure_with_source("The SSH config file encoding is invalid", error))?;
    stack.push(canonical);
    let mut result = Vec::new();
    for line in content.lines() {
        let mut words =
            tokenize(line).map_err(|_| AppError::invalid("The SSH config contains an invalid quote or escape"))?;
        if words.is_empty() {
            continue;
        }
        loader.statements += 1;
        if loader.statements > MAX_STATEMENTS {
            return Err(AppError::invalid("The SSH config has too many directives"));
        }
        let keyword = words.remove(0).to_ascii_lowercase();
        match keyword.as_str() {
            "host" => {
                if words.is_empty() {
                    return Err(AppError::invalid("An SSH Host entry has no pattern"));
                }
                for pattern in &words {
                    if loader.aliases.len() + loader.skipped.len() >= MAX_HOST_PATTERNS {
                        return Err(AppError::invalid("Too many SSH Host patterns"));
                    }
                    if pattern.contains(['*', '?', '!']) {
                        loader.skipped.push(SshConfigImportSkipped {
                            name: pattern.clone(),
                            reason: "Wildcard or negated patterns are not imported as separate hosts".into(),
                        });
                    } else {
                        loader.aliases.push(pattern.clone());
                    }
                }
                result.push(Statement::Host(words));
            }
            "include" => {
                if words.is_empty() {
                    return Err(AppError::invalid("SSH Include has no path"));
                }
                for word in words {
                    let root = loader.include_root(base)?;
                    for included in expand_include(&word, base, &root)? {
                        result.push(Statement::Include(load_file(
                            &included,
                            base,
                            depth + 1,
                            stack,
                            loader,
                        )?));
                    }
                }
            }
            "match" => result.push(Statement::Match),
            _ => result.push(Statement::Option(keyword, words)),
        }
    }
    stack.pop();
    Ok(result)
}

fn tokenize(line: &str) -> Result<Vec<String>, ()> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek().is_some_and(|next| {
                next.is_whitespace() || matches!(next, '\\' | '"' | '\'' | '#')
            }) =>
            {
                if let Some(next) = chars.next() {
                    word.push(next);
                    started = true;
                }
            }
            '"' | '\'' if quote == Some(ch) => {
                quote = None;
                started = true;
            }
            '"' | '\'' if quote.is_none() => {
                quote = Some(ch);
                started = true;
            }
            '#' if quote.is_none() => break,
            '=' if quote.is_none() && words.len() <= 1 && !started => {}
            '=' if quote.is_none() && words.is_empty() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            ch if ch.is_whitespace() && quote.is_none() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            _ => {
                word.push(ch);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err(());
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

fn expand_include(value: &str, base: &Path, root: &Path) -> AppResult<Vec<PathBuf>> {
    if value.contains(['[', ']']) {
        return Err(AppError::unsupported(
            "SSH Include character class patterns are not supported yet; the preview might be incomplete",
        ));
    }
    let base = if base.is_absolute() {
        base.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                AppError::infrastructure_with_source("The SSH Include root directory could not be resolved", error)
            })?
            .join(base)
    };
    let base = normalize_include_path(&base)?;
    let input = expand_home(value).map_err(|_| AppError::invalid("The home directory in an SSH Include could not be expanded"))?;
    let path = normalize_include_path(&if input.is_absolute() {
        input
    } else {
        base.join(input)
    })?;
    let relative = path
        .strip_prefix(&base)
        .map_err(|_| AppError::invalid("SSH Include leaves the allowed configuration root"))?;
    let mut paths = vec![root.to_path_buf()];
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(AppError::invalid("The SSH Include path is invalid"));
        };
        let pattern = part.to_string_lossy();
        let mut matches = Vec::new();
        for parent in &paths {
            if pattern.contains(['*', '?']) {
                let entries = match fs::read_dir(parent) {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(AppError::infrastructure_with_source(
                            "Reading the SSH Include directory failed",
                            error,
                        ));
                    }
                };
                for entry in entries {
                    let entry = entry.map_err(|error| {
                        AppError::infrastructure_with_source("Reading the SSH Include directory failed", error)
                    })?;
                    if wildcard_match_case(
                        &pattern,
                        &entry.file_name().to_string_lossy(),
                        cfg!(windows),
                    ) && let Some(path) = canonical_include(&entry.path(), root)?
                    {
                        matches.push(path);
                        if matches.len() > MAX_FILES {
                            return Err(AppError::invalid("An SSH Include matches too many files"));
                        }
                    }
                }
            } else if let Some(path) = canonical_include(&parent.join(part), root)? {
                matches.push(path);
            }
        }
        matches.sort();
        paths = matches;
    }
    Ok(paths)
}

fn normalize_include_path(path: &Path) -> AppResult<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(AppError::invalid("The SSH Include path leaves the allowed root directory"));
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    if !normalized.is_absolute() {
        return Err(AppError::invalid("The SSH Include path must be absolute"));
    }
    Ok(normalized)
}

fn canonical_include(path: &Path, root: &Path) -> AppResult<Option<PathBuf>> {
    let canonical = match fs::canonicalize(path) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(AppError::infrastructure_with_source(
                "The SSH Include path cannot be read",
                error,
            ));
        }
    };
    if !canonical.starts_with(root) {
        return Err(AppError::invalid(
            "An SSH Include symbolic link leaves the allowed configuration root",
        ));
    }
    Ok(Some(canonical))
}

fn expand_home(value: &str) -> Result<PathBuf, ()> {
    if value == "~" {
        return dirs::home_dir().ok_or(());
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return dirs::home_dir().map(|home| home.join(rest)).ok_or(());
    }
    if value.starts_with('~') {
        return Err(());
    }
    Ok(PathBuf::from(value))
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    wildcard_match_case(pattern, value, true)
}

fn wildcard_match_case(pattern: &str, value: &str, ignore_case: bool) -> bool {
    let pattern = pattern.as_bytes();
    let value = value.as_bytes();
    let (mut p, mut v, mut star, mut mark) = (0, 0, None, 0);
    while v < value.len() {
        if p < pattern.len()
            && (pattern[p] == b'?'
                || if ignore_case {
                    pattern[p].eq_ignore_ascii_case(&value[v])
                } else {
                    pattern[p] == value[v]
                })
        {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            mark = v;
        } else if let Some(index) = star {
            mark += 1;
            v = mark;
            p = index + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

fn host_matches(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pattern in patterns {
        if let Some(negative) = pattern.strip_prefix('!') {
            if wildcard_match(negative, alias) {
                return false;
            }
        } else if wildcard_match(pattern, alias) {
            matched = true;
        }
    }
    matched
}

#[derive(Default)]
struct Evaluated {
    values: HashMap<String, String>,
    identities: Vec<String>,
    unsupported: Option<String>,
    discovered: bool,
}

fn evaluate(statements: &[Statement], alias: &str, active: &mut bool, values: &mut Evaluated) {
    for statement in statements {
        match statement {
            Statement::Host(patterns) => {
                *active = host_matches(patterns, alias);
                if *active
                    && patterns.iter().any(|pattern| {
                        !pattern.contains(['*', '?', '!']) && pattern.eq_ignore_ascii_case(alias)
                    })
                {
                    values.discovered = true;
                }
            }
            Statement::Include(included) if *active => {
                let mut included_active = *active;
                evaluate(included, alias, &mut included_active, values);
            }
            Statement::Match => {
                values.unsupported = Some("Contains a Match condition that cannot be evaluated safely".into());
                *active = false;
            }
            Statement::Option(key, args) if *active => {
                if key == "identityfile" {
                    if args.len() == 1 {
                        values.identities.push(args[0].clone());
                    } else {
                        values.unsupported = Some("The IdentityFile argument is invalid".into());
                    }
                } else if matches!(key.as_str(), "proxyjump" | "proxycommand") {
                    if !values.values.contains_key("proxyjump")
                        && !values.values.contains_key("proxycommand")
                    {
                        if key == "proxycommand" && !args.is_empty() {
                            values.values.insert(key.clone(), args.join(" "));
                        } else if args.len() == 1 {
                            values.values.insert(key.clone(), args[0].clone());
                        } else {
                            values.unsupported = Some(format!("The {} argument is invalid", key));
                        }
                    }
                } else if matches!(
                    key.as_str(),
                    "hostname"
                        | "user"
                        | "port"
                        | "forwardagent"
                        | "stricthostkeychecking"
                        | "serveraliveinterval"
                ) {
                    if args.len() != 1 {
                        values.unsupported = Some(format!("The {} argument is invalid", key));
                    } else {
                        values
                            .values
                            .entry(key.clone())
                            .or_insert_with(|| args[0].clone());
                    }
                }
            }
            _ => {}
        }
    }
}

struct Resolved {
    endpoint: HostEndpoint,
    identity: Option<PathBuf>,
    forward_agent: bool,
    host_key_policy: SshHostKeyPolicy,
    keepalive_interval_ms: Option<u64>,
}

fn resolve(
    alias: &str,
    statements: &[Statement],
) -> Result<Resolved, String> {
    let mut values = Evaluated::default();
    evaluate(statements, alias, &mut true, &mut values);
    if let Some(reason) = values.unsupported {
        return Err(reason);
    }
    if values
        .values
        .get("proxycommand")
        .is_some_and(|value| !value.eq_ignore_ascii_case("none"))
    {
        return Err("ProxyCommand is not supported".into());
    }
    if values
        .values
        .get("proxyjump")
        .is_some_and(|value| !value.eq_ignore_ascii_case("none"))
    {
        return Err("Jump hosts are not supported".into());
    }
    let hostname = values
        .values
        .get("hostname")
        .map(String::as_str)
        .unwrap_or(alias)
        .replace("%h", alias);
    if hostname.contains('%') {
        return Err("HostName contains an unsupported token".into());
    }
    let username = values
        .values
        .get("user")
        .cloned()
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .ok_or("Could not determine the default SSH username")?;
    let port = match values.values.get("port") {
        Some(port) => port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("The SSH port is invalid")?,
        None => 22,
    };
    let forward_agent = match values
        .values
        .get("forwardagent")
        .map(|value| value.to_ascii_lowercase())
    {
        Some(value) if value == "yes" => true,
        Some(value) if value == "no" => false,
        Some(_) => return Err("ForwardAgent supports only yes or no".into()),
        None => false,
    };
    let host_key_policy = match values
        .values
        .get("stricthostkeychecking")
        .map(|value| value.to_ascii_lowercase())
    {
        Some(value) if value == "yes" => SshHostKeyPolicy::Strict,
        Some(value) if value == "no" || value == "off" => SshHostKeyPolicy::AutoTrust,
        Some(_) => return Err("The StrictHostKeyChecking policy cannot be imported without loss".into()),
        None => SshHostKeyPolicy::AutoTrust,
    };
    let keepalive_interval_ms = match values.values.get("serveraliveinterval") {
        Some(raw) => {
            let seconds = raw
                .parse::<u16>()
                .ok()
                .filter(|seconds| *seconds <= 600)
                .ok_or("ServerAliveInterval must be 0 to 600 seconds")?;
            (seconds != 0).then_some(u64::from(seconds) * 1000)
        }
        None => Some(DEFAULT_SSH_KEEPALIVE_MS),
    };
    let identities: Vec<_> = values
        .identities
        .iter()
        .filter(|identity| !identity.eq_ignore_ascii_case("none"))
        .collect();
    if identities.len() > 1 {
        return Err("Several IdentityFile entries cannot be mapped safely to one private key path".into());
    }
    let identity = match identities.first() {
        Some(path) if path.contains('%') => return Err("IdentityFile contains an unsupported token".into()),
        Some(path) => Some(expand_home(path).map_err(|_| "The home directory in IdentityFile could not be expanded")?),
        None => None,
    };
    let endpoint = HostEndpoint {
        host: hostname,
        port,
        username,
    };
    endpoint
        .validate()
        .map_err(|_| "The SSH host address or username is invalid")?;
    Ok(Resolved {
        endpoint,
        identity,
        forward_agent,
        host_key_policy,
        keepalive_interval_ms,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/ssh_config_import_relative.rs"]
mod relative_include_tests;

fn resolve_entry(
    alias: &str,
    statements: &[Statement],
) -> Result<SshConfigImportCandidate, String> {
    let target = resolve(alias, statements)?;
    Ok(SshConfigImportCandidate {
        host_key_policy: target.host_key_policy,
        keepalive_interval_ms: target.keepalive_interval_ms,
        entry: SshConfigImportEntry {
            name: alias.to_owned(),
            endpoint: target.endpoint,
            identity_file: target.identity,
            forward_agent: target.forward_agent,
            keepalive_interval_ms: target.keepalive_interval_ms,
        },
    })
}

