//! Paths, places of files and the rules of a transfer.

use crate::identity::{HostId, TransferId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub mod editor;
pub mod transfer_commit_protocol;
pub mod transfer_outcome;

use self::transfer_commit_protocol::{TransferCommitProtocol, TransferCommitTransitionError};
pub use self::transfer_outcome::TransferCommitSummary;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContainerRuntime {
    Docker,
    Podman,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemotePath(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilePathError {
    Empty,
    ControlCharacter,
    InvalidName,
}

impl RemotePath {
    pub fn parse(value: &str) -> Result<Self, FilePathError> {
        if value.is_empty() {
            return Err(FilePathError::Empty);
        }
        if value.chars().any(char::is_control) {
            return Err(FilePathError::ControlCharacter);
        }

        let absolute = value.starts_with('/');
        let mut segments = Vec::new();
        for segment in value.split('/') {
            match segment {
                "" | "." => {}
                _ => segments.push(segment),
            }
        }

        let joined = segments.join("/");
        let normalized = if absolute {
            if joined.is_empty() {
                "/".to_owned()
            } else {
                format!("/{joined}")
            }
        } else if joined.is_empty() {
            ".".to_owned()
        } else {
            joined
        };
        Ok(Self(normalized))
    }

    pub fn parse_container(value: &str) -> Result<Self, FilePathError> {
        if value.is_empty() {
            return Err(FilePathError::Empty);
        }
        if value.chars().any(char::is_control) {
            return Err(FilePathError::ControlCharacter);
        }

        let normalized_input = value.replace('\\', "/");
        let mut segments = Vec::new();
        for segment in normalized_input.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    if segments.pop().is_none() {
                        return Err(FilePathError::InvalidName);
                    }
                }
                value => segments.push(value),
            }
        }

        let normalized = if segments.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", segments.join("/"))
        };
        Self::parse(&normalized)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn parent(&self) -> Option<Self> {
        if self.0 == "/" || self.0 == "." {
            return None;
        }
        let path = self.0.trim_end_matches('/');
        let Some(separator) = path.rfind('/') else {
            return Self::parse(".").ok();
        };
        if separator == 0 {
            return Self::parse("/").ok();
        }
        Self::parse(&path[..separator]).ok()
    }

    pub fn join_name(&self, name: &str) -> Result<Self, FilePathError> {
        if name.contains('\\') {
            return Err(FilePathError::InvalidName);
        }
        self.join_posix_name(name)
    }

    pub fn join_posix_name(&self, name: &str) -> Result<Self, FilePathError> {
        if name.is_empty() {
            return Err(FilePathError::Empty);
        }
        if name == "." || name == ".." || name.contains('/') {
            return Err(FilePathError::InvalidName);
        }
        if name.chars().any(char::is_control) {
            return Err(FilePathError::ControlCharacter);
        }
        let base = self.as_str().trim_end_matches('/');
        let combined = if base.is_empty() {
            format!("/{name}")
        } else if base == "." {
            name.to_owned()
        } else {
            format!("{base}/{name}")
        };
        Self::parse(&combined)
    }
}

impl std::fmt::Display for RemotePath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileEndpoint {
    Local {
        path: PathBuf,
    },
    Remote {
        host_id: HostId,
        path: RemotePath,
    },
    Container {
        host_id: Option<HostId>,
        runtime: ContainerRuntime,
        container_id: String,
        path: RemotePath,
    },
}

impl FileEndpoint {
    pub fn remote(host_id: HostId, path: &str) -> Result<Self, FilePathError> {
        Ok(Self::Remote {
            host_id,
            path: RemotePath::parse(path)?,
        })
    }

    pub fn join_name(&self, name: &str) -> Result<Self, FilePathError> {
        match self {
            Self::Local { path } => {
                if name.is_empty() {
                    return Err(FilePathError::Empty);
                }
                if name.chars().any(char::is_control) {
                    return Err(FilePathError::ControlCharacter);
                }
                let mut components = std::path::Path::new(name).components();
                if !matches!(components.next(), Some(std::path::Component::Normal(_)))
                    || components.next().is_some()
                    || name.contains('/')
                    || (cfg!(windows) && !windows_file_name_is_safe(name))
                {
                    return Err(FilePathError::InvalidName);
                }
                Ok(Self::Local {
                    path: path.join(name),
                })
            }
            Self::Remote { host_id, path } => Ok(Self::Remote {
                host_id: host_id.clone(),
                path: path.join_posix_name(name)?,
            }),
            Self::Container {
                host_id,
                runtime,
                container_id,
                path,
            } => Ok(Self::Container {
                host_id: host_id.clone(),
                runtime: *runtime,
                container_id: container_id.clone(),
                path: path.join_name(name)?,
            }),
        }
    }

    pub fn remote_path(&self) -> Option<&RemotePath> {
        match self {
            Self::Remote { path, .. } | Self::Container { path, .. } => Some(path),
            Self::Local { .. } => None,
        }
    }

    pub fn host_id(&self) -> Option<&HostId> {
        match self {
            Self::Remote { host_id, .. } => Some(host_id),
            Self::Container { host_id, .. } => host_id.as_ref(),
            Self::Local { .. } => None,
        }
    }

    pub fn same_object(&self, other: &Self) -> bool {
        self == other
    }

    pub fn same_filesystem(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local { .. }, Self::Local { .. }) => true,
            (Self::Remote { host_id: left, .. }, Self::Remote { host_id: right, .. }) => {
                left == right
            }
            (
                Self::Container {
                    host_id: left_host,
                    runtime: left_runtime,
                    container_id: left_id,
                    ..
                },
                Self::Container {
                    host_id: right_host,
                    runtime: right_runtime,
                    container_id: right_id,
                    ..
                },
            ) => left_host == right_host && left_runtime == right_runtime && left_id == right_id,
            _ => false,
        }
    }
}

fn windows_file_name_is_safe(name: &str) -> bool {
    if name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|ch| matches!(ch, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileEntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub endpoint: FileEndpoint,
    pub name: String,
    pub kind: FileEntryKind,
    pub size: Option<u64>,
    pub modified: Option<String>,
    pub permissions: Option<u32>,
    pub is_hidden: bool,
    pub raw: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryListing {
    pub directory: FileEndpoint,
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRevision {
    pub size: u64,
    pub modified: Option<String>,
    pub permissions: Option<u32>,
    pub content_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreview {
    pub endpoint: FileEndpoint,
    pub bytes: Vec<u8>,
    pub total_size: Option<u64>,
    pub truncated: bool,
    pub binary: bool,
    pub revision: Option<FileRevision>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDocument {
    pub endpoint: FileEndpoint,
    pub content: String,
    pub line_ending: LineEnding,
    pub revision: FileRevision,
    pub readonly: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteTextStrategy {
    CompareRevision(FileRevision),
    CreateNew,
    ExplicitOverwrite,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTextRequest {
    pub endpoint: FileEndpoint,
    pub content: String,
    pub strategy: WriteTextStrategy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTextResult {
    pub bytes_written: u64,
    pub revision: FileRevision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteTargetKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    Overwrite,
    Skip,
    Rename,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRequest {
    pub source: FileEndpoint,
    pub destination: FileEndpoint,
    pub kind: TransferKind,
    pub conflict_policy: ConflictPolicy,
    pub idle_timeout_seconds: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStatus {
    Queued,
    Connecting,
    Transferring,
    WaitingForRecovery,
    Committing,
    Cancelling,
    Succeeded,
    Skipped,
    Unchanged,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferPhase {
    Preparing,
    Transferring,
    Verifying,
    Committing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferFailureKind {
    IdleTimeout,
    Connection,
    Permission,
    Conflict,
    InvalidSource,
    Unsupported,
    CommitUnknown,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferTask {
    id: TransferId,
    request: TransferRequest,
    status: TransferStatus,
    bytes_transferred: u64,
    total_bytes: Option<u64>,
    retryable: bool,
    resumable: bool,
    queued_from_checkpoint: bool,
    failure_kind: Option<TransferFailureKind>,
    safe_error: Option<String>,
    actual_destination: Option<FileEndpoint>,
    automatic_recovery_used: bool,
    retry_successor: Option<TransferId>,
    commit_protocol: TransferCommitProtocol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSummary {
    pub id: TransferId,
    pub request: TransferRequest,
    pub status: TransferStatus,
    pub phase: Option<TransferPhase>,
    pub bytes_transferred: u64,
    pub total_bytes: Option<u64>,
    pub speed_bytes_per_second: u64,
    pub last_progress_at: Option<u64>,
    pub effective_idle_timeout_seconds: Option<u64>,
    pub retryable: bool,
    pub resumable: bool,
    pub failure_kind: Option<TransferFailureKind>,
    pub safe_error: Option<String>,
    pub actual_destination: Option<FileEndpoint>,
    pub automatic_recovery_used: bool,
    pub retry_successor: Option<TransferId>,
    pub commit_summary: TransferCommitSummary,
    pub partial_commit: bool,
    pub cleanup_pending: bool,
    pub skipped: TransferSkippedEntries,
}

/// Why a folder transfer left one of its entries out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferSkipReason {
    Link,
    UnusableLink,
    SpecialFile,
    Unreadable,
    Missing,
    /// The file became shorter while it was read, so there is no whole copy.
    Changed,
    /// Copied, but the file was written to at the same time.
    ChangedCopy,
    /// The target cannot hold this name, or already has it in another letter case.
    Name,
    /// The target has a folder where the source has a file, or the other way round.
    OtherType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSkippedEntry {
    /// From the transferred folder.
    pub path: String,
    pub reason: TransferSkipReason,
}

/// Counts every entry and keeps the first ones by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferSkippedEntries {
    count: usize,
    first: Vec<TransferSkippedEntry>,
}

impl TransferSkippedEntries {
    const KEPT: usize = 100;

    pub fn add(&mut self, path: String, reason: TransferSkipReason) {
        self.count += 1;
        if self.first.len() < Self::KEPT {
            self.first.push(TransferSkippedEntry { path, reason });
        }
    }

    pub const fn count(&self) -> usize {
        self.count
    }

    pub fn first(&self) -> &[TransferSkippedEntry] {
        &self.first
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferTransitionError {
    InvalidTransition,
    SameSourceAndDestination,
    ProgressRegressed,
    ProgressExceededTotal,
    RetryNotAllowed,
    RecoveryNotAllowed,
}

impl TransferTask {
    pub fn queued(
        id: TransferId,
        request: TransferRequest,
    ) -> Result<Self, TransferTransitionError> {
        if request.source.same_object(&request.destination) {
            return Err(TransferTransitionError::SameSourceAndDestination);
        }
        Ok(Self {
            id,
            request,
            status: TransferStatus::Queued,
            bytes_transferred: 0,
            total_bytes: None,
            retryable: false,
            resumable: false,
            queued_from_checkpoint: false,
            failure_kind: None,
            safe_error: None,
            actual_destination: None,
            automatic_recovery_used: false,
            retry_successor: None,
            commit_protocol: TransferCommitProtocol::default(),
        })
    }

    pub fn begin_connecting(&mut self) -> Result<(), TransferTransitionError> {
        match self.status {
            TransferStatus::Queued | TransferStatus::WaitingForRecovery => {
                self.status = TransferStatus::Connecting;
                self.queued_from_checkpoint = false;
                self.failure_kind = None;
                self.safe_error = None;
                Ok(())
            }
            _ => Err(TransferTransitionError::InvalidTransition),
        }
    }

    pub fn id(&self) -> &TransferId {
        &self.id
    }

    pub fn request(&self) -> &TransferRequest {
        &self.request
    }

    pub const fn status(&self) -> TransferStatus {
        self.status
    }

    pub const fn bytes_transferred(&self) -> u64 {
        self.bytes_transferred
    }

    pub const fn total_bytes(&self) -> Option<u64> {
        self.total_bytes
    }

    pub const fn retryable(&self) -> bool {
        self.retryable
    }

    pub const fn resumable(&self) -> bool {
        self.resumable
    }

    pub const fn automatic_recovery_used(&self) -> bool {
        self.automatic_recovery_used
    }

    pub fn actual_destination(&self) -> Option<&FileEndpoint> {
        self.actual_destination.as_ref()
    }

    pub fn retry_successor(&self) -> Option<&TransferId> {
        self.retry_successor.as_ref()
    }

    pub fn failure_kind(&self) -> Option<TransferFailureKind> {
        self.failure_kind
    }

    pub fn restore_confirmed_progress(
        &mut self,
        bytes: u64,
        total: Option<u64>,
    ) -> Result<(), TransferTransitionError> {
        if self.status != TransferStatus::Queued || total.is_some_and(|limit| bytes > limit) {
            return Err(TransferTransitionError::InvalidTransition);
        }
        self.bytes_transferred = bytes;
        self.total_bytes = total;
        Ok(())
    }

    pub fn resume_from_checkpoint(
        &mut self,
        bytes: u64,
        total: Option<u64>,
    ) -> Result<(), TransferTransitionError> {
        if !matches!(
            self.status,
            TransferStatus::Cancelled | TransferStatus::Failed
        ) || !self.resumable
            || self.retry_successor.is_some()
            || self.commit_protocol.item_in_progress()
            || self.commit_protocol.is_outcome_unknown()
            || self.commit_protocol.is_finalized()
            || !self.commit_protocol.summary().is_empty()
            || total.is_some_and(|limit| bytes > limit)
        {
            return Err(TransferTransitionError::RecoveryNotAllowed);
        }
        self.status = TransferStatus::Queued;
        self.bytes_transferred = bytes;
        self.total_bytes = total;
        self.retryable = false;
        self.resumable = false;
        self.queued_from_checkpoint = true;
        self.failure_kind = None;
        self.safe_error = None;
        self.automatic_recovery_used = false;
        self.commit_protocol = TransferCommitProtocol::default();
        Ok(())
    }

    pub fn begin_transferring(
        &mut self,
        total_bytes: Option<u64>,
    ) -> Result<(), TransferTransitionError> {
        if self.status != TransferStatus::Connecting {
            return Err(TransferTransitionError::InvalidTransition);
        }
        self.status = TransferStatus::Transferring;
        self.total_bytes = total_bytes;
        Ok(())
    }

    pub fn select_actual_destination(
        &mut self,
        destination: FileEndpoint,
    ) -> Result<(), TransferTransitionError> {
        if !matches!(
            self.status,
            TransferStatus::Queued | TransferStatus::Connecting | TransferStatus::Transferring
        ) {
            return Err(TransferTransitionError::InvalidTransition);
        }
        if self
            .actual_destination
            .as_ref()
            .is_some_and(|existing| existing != &destination)
        {
            return Err(TransferTransitionError::InvalidTransition);
        }
        self.actual_destination = Some(destination);
        Ok(())
    }

    pub fn record_progress(
        &mut self,
        bytes: u64,
        total: Option<u64>,
    ) -> Result<(), TransferTransitionError> {
        if self.status != TransferStatus::Transferring {
            return Err(TransferTransitionError::InvalidTransition);
        }
        if bytes < self.bytes_transferred {
            return Err(TransferTransitionError::ProgressRegressed);
        }
        let effective_total = total.or(self.total_bytes);
        if effective_total.is_some_and(|limit| bytes > limit) {
            return Err(TransferTransitionError::ProgressExceededTotal);
        }
        self.bytes_transferred = bytes;
        self.total_bytes = effective_total;
        Ok(())
    }

    pub fn begin_commit(
        &mut self,
        actual_destination: FileEndpoint,
    ) -> Result<(), TransferTransitionError> {
        match self.status {
            TransferStatus::Transferring => {
                self.commit_protocol
                    .begin_item()
                    .map_err(map_commit_protocol_error)?;
                self.status = TransferStatus::Committing;
                self.actual_destination = Some(actual_destination);
                Ok(())
            }
            TransferStatus::Committing
                if self.commit_protocol.between_items()
                    && self.actual_destination.as_ref() == Some(&actual_destination) =>
            {
                self.commit_protocol
                    .begin_item()
                    .map_err(map_commit_protocol_error)
            }
            _ => Err(TransferTransitionError::InvalidTransition),
        }
    }

    pub fn record_committed_entry(
        &mut self,
        committed_bytes: u64,
    ) -> Result<TransferCommitSummary, TransferTransitionError> {
        if self.status != TransferStatus::Committing {
            return Err(TransferTransitionError::InvalidTransition);
        }
        let summary = self
            .commit_protocol
            .record_confirmed_receipt(committed_bytes)
            .map_err(map_commit_protocol_error)?;
        if self.commit_protocol.cancellation_requested() {
            self.status = TransferStatus::Cancelling;
        }
        Ok(summary)
    }

    pub fn confirm_commit_item_unchanged(
        &mut self,
    ) -> Result<TransferCommitSummary, TransferTransitionError> {
        if self.status != TransferStatus::Committing {
            return Err(TransferTransitionError::InvalidTransition);
        }
        let summary = self
            .commit_protocol
            .confirm_item_unchanged()
            .map_err(map_commit_protocol_error)?;
        if self.commit_protocol.cancellation_requested() {
            self.status = TransferStatus::Cancelling;
        } else if summary.is_empty() {
            self.status = TransferStatus::Transferring;
        }
        Ok(summary)
    }

    pub fn finish_commit(&mut self) -> Result<TransferCommitSummary, TransferTransitionError> {
        if !matches!(
            self.status,
            TransferStatus::Committing | TransferStatus::Cancelling
        ) {
            return Err(TransferTransitionError::InvalidTransition);
        }
        self.commit_protocol
            .finish_receipts()
            .map_err(map_commit_protocol_error)
    }

    pub const fn commit_item_in_progress(&self) -> bool {
        self.commit_protocol.item_in_progress()
    }

    pub const fn commit_between_items(&self) -> bool {
        self.commit_protocol.between_items()
    }

    pub const fn commit_cancel_requested(&self) -> bool {
        self.commit_protocol.cancellation_requested()
    }

    pub fn abort_unacknowledged_commit_item(&mut self) -> Result<(), TransferTransitionError> {
        let summary = self
            .commit_protocol
            .abort_unacknowledged_item()
            .map_err(map_commit_protocol_error)?;
        if self.commit_protocol.cancellation_requested() {
            self.status = TransferStatus::Cancelling;
        } else if summary.is_empty() {
            self.status = TransferStatus::Transferring;
        }
        Ok(())
    }

    pub fn confirm_commit(
        &mut self,
        actual_destination: FileEndpoint,
    ) -> Result<(), TransferTransitionError> {
        self.begin_commit(actual_destination)?;
        self.record_committed_entry(0)?;
        self.finish_commit()?;
        Ok(())
    }

    pub fn complete(&mut self) -> Result<(), TransferTransitionError> {
        if !matches!(
            self.status,
            TransferStatus::Committing | TransferStatus::Cancelling
        ) || !self.commit_protocol.is_finalized()
        {
            return Err(TransferTransitionError::InvalidTransition);
        }
        self.status = TransferStatus::Succeeded;
        self.retryable = false;
        self.resumable = false;
        Ok(())
    }

    pub fn finish_no_changes(&mut self) -> Result<TransferCommitSummary, TransferTransitionError> {
        if self.status != TransferStatus::Transferring
            || self.request.kind != TransferKind::Directory
            || !self.commit_protocol.summary().is_empty()
            || self.commit_protocol.cancellation_requested()
        {
            return Err(TransferTransitionError::InvalidTransition);
        }
        let summary = self
            .commit_protocol
            .finish_no_changes()
            .map_err(map_commit_protocol_error)?;
        self.status = TransferStatus::Unchanged;
        self.retryable = false;
        self.resumable = false;
        Ok(summary)
    }

    pub fn skip(&mut self) -> Result<(), TransferTransitionError> {
        if self.status != TransferStatus::Transferring || self.bytes_transferred != 0 {
            return Err(TransferTransitionError::InvalidTransition);
        }
        self.status = TransferStatus::Skipped;
        self.retryable = false;
        self.resumable = false;
        Ok(())
    }

    pub fn request_cancel(&mut self) -> bool {
        match self.status {
            TransferStatus::Queued => {
                self.status = TransferStatus::Cancelled;
                self.retryable = self.queued_from_checkpoint;
                self.resumable = self.queued_from_checkpoint;
                self.queued_from_checkpoint = false;
                true
            }
            TransferStatus::Connecting
            | TransferStatus::Transferring
            | TransferStatus::WaitingForRecovery => {
                self.status = TransferStatus::Cancelling;
                true
            }
            TransferStatus::Committing => {
                if !self.commit_protocol.item_in_progress() && !self.commit_protocol.between_items()
                {
                    return false;
                }
                self.commit_protocol.request_cancel();
                if self.commit_protocol.between_items() {
                    self.status = TransferStatus::Cancelling;
                }
                true
            }
            TransferStatus::Cancelling
            | TransferStatus::Succeeded
            | TransferStatus::Skipped
            | TransferStatus::Unchanged
            | TransferStatus::Failed
            | TransferStatus::Cancelled => false,
        }
    }

    pub fn confirm_cancelled(&mut self, resumable: bool) -> Result<(), TransferTransitionError> {
        if self.status != TransferStatus::Cancelling
            || self.commit_protocol.item_in_progress()
            || self.commit_protocol.is_outcome_unknown()
        {
            return Err(TransferTransitionError::InvalidTransition);
        }
        self.status = TransferStatus::Cancelled;
        self.retryable = self.commit_protocol.summary().is_empty();
        self.resumable = resumable && self.retryable;
        Ok(())
    }

    pub fn record_cancellation_checkpoint_progress(
        &mut self,
        bytes: u64,
        total: Option<u64>,
    ) -> Result<(), TransferTransitionError> {
        if self.status != TransferStatus::Cancelling
            || self.commit_protocol.item_in_progress()
            || self.commit_protocol.is_outcome_unknown()
        {
            return Err(TransferTransitionError::InvalidTransition);
        }
        if bytes < self.bytes_transferred {
            return Err(TransferTransitionError::ProgressRegressed);
        }
        if self
            .total_bytes
            .zip(total)
            .is_some_and(|(existing, requested)| existing != requested)
        {
            return Err(TransferTransitionError::InvalidTransition);
        }
        let effective_total = total.or(self.total_bytes);
        if effective_total.is_some_and(|limit| bytes > limit) {
            return Err(TransferTransitionError::ProgressExceededTotal);
        }
        self.bytes_transferred = bytes;
        self.total_bytes = effective_total;
        Ok(())
    }

    pub fn begin_automatic_recovery(
        &mut self,
        resumable: bool,
    ) -> Result<(), TransferTransitionError> {
        let has_resumed_bytes =
            self.status == TransferStatus::Connecting && self.bytes_transferred > 0;
        if (self.status != TransferStatus::Transferring && !has_resumed_bytes)
            || !resumable
            || self.automatic_recovery_used
        {
            return Err(TransferTransitionError::RecoveryNotAllowed);
        }
        self.status = TransferStatus::WaitingForRecovery;
        self.resumable = true;
        self.automatic_recovery_used = true;
        Ok(())
    }

    pub fn begin_automatic_recovery_from_checkpoint(
        &mut self,
        bytes: u64,
        total: Option<u64>,
    ) -> Result<(), TransferTransitionError> {
        let effective_total = total.or(self.total_bytes);
        if bytes > self.bytes_transferred
            || effective_total.is_some_and(|limit| bytes > limit)
            || self
                .total_bytes
                .zip(total)
                .is_some_and(|(existing, requested)| existing != requested)
        {
            return Err(TransferTransitionError::RecoveryNotAllowed);
        }
        self.begin_automatic_recovery(true)?;
        self.bytes_transferred = bytes;
        self.total_bytes = effective_total;
        Ok(())
    }

    pub fn fail(
        &mut self,
        kind: TransferFailureKind,
        safe_error: String,
        retryable: bool,
        resumable: bool,
    ) -> Result<(), TransferTransitionError> {
        if matches!(
            self.status,
            TransferStatus::Succeeded
                | TransferStatus::Skipped
                | TransferStatus::Unchanged
                | TransferStatus::Failed
                | TransferStatus::Cancelled
        ) {
            return Err(TransferTransitionError::InvalidTransition);
        }
        if kind == TransferFailureKind::CommitUnknown
            && self.commit_protocol.mark_outcome_unknown().is_err()
        {
            return Err(TransferTransitionError::InvalidTransition);
        }
        let no_committed_entries = self.commit_protocol.summary().is_empty();
        self.status = TransferStatus::Failed;
        self.failure_kind = Some(kind);
        self.safe_error = Some(safe_error);
        self.resumable =
            resumable && no_committed_entries && kind != TransferFailureKind::CommitUnknown;
        self.retryable =
            retryable && no_committed_entries && kind != TransferFailureKind::CommitUnknown;
        Ok(())
    }

    pub fn set_retry_successor(
        &mut self,
        successor: TransferId,
    ) -> Result<(), TransferTransitionError> {
        if let Some(existing) = &self.retry_successor {
            return if existing == &successor {
                Ok(())
            } else {
                Err(TransferTransitionError::RetryNotAllowed)
            };
        }
        if !self.retryable
            || !matches!(
                self.status,
                TransferStatus::Failed | TransferStatus::Cancelled
            )
        {
            return Err(TransferTransitionError::RetryNotAllowed);
        }
        self.retry_successor = Some(successor);
        Ok(())
    }

    pub fn summary(&self) -> TransferSummary {
        let commit_summary = self.commit_protocol.summary();
        let partial_commit = !commit_summary.is_empty()
            && !self.commit_protocol.is_finalized()
            && !matches!(
                self.status,
                TransferStatus::Succeeded | TransferStatus::Skipped | TransferStatus::Unchanged
            );
        TransferSummary {
            id: self.id.clone(),
            request: self.request.clone(),
            status: self.status,
            phase: None,
            bytes_transferred: self.bytes_transferred,
            total_bytes: self.total_bytes,
            speed_bytes_per_second: 0,
            last_progress_at: None,
            effective_idle_timeout_seconds: self.request.idle_timeout_seconds.map(u64::from),
            retryable: self.retryable,
            resumable: self.resumable,
            failure_kind: self.failure_kind,
            safe_error: self.safe_error.clone(),
            actual_destination: self.actual_destination.clone(),
            automatic_recovery_used: self.automatic_recovery_used,
            retry_successor: self.retry_successor.clone(),
            commit_summary,
            partial_commit,
            cleanup_pending: false,
            skipped: TransferSkippedEntries::default(),
        }
    }
}

fn map_commit_protocol_error(_error: TransferCommitTransitionError) -> TransferTransitionError {
    TransferTransitionError::InvalidTransition
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum BookmarkTarget {
    Local,
    #[serde(rename = "ssh")]
    Remote {
        host_id: HostId,
    },
    #[serde(rename = "dockerContainer")]
    Container {
        #[serde(skip_serializing_if = "Option::is_none")]
        host_id: Option<HostId>,
        runtime: ContainerRuntime,
        container_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileBookmark {
    pub created_at_unix_ms: i64,
    pub target: BookmarkTarget,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}
