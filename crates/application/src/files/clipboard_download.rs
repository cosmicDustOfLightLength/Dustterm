//! Downloads a remote file and puts it on the system file clipboard.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use dustterm_domain::{
    files::{
        ConflictPolicy, DirectoryListing, FileEndpoint, FileEntryKind, TransferKind,
        TransferRequest, TransferStatus, TransferSummary,
    },
    identity::TransferId,
};
use tokio_util::sync::CancellationToken;

use crate::{
    AppError, AppResult,
    files::FileService,
    transfers::{TransferQueueSubscription, TransferService},
};

const TRANSFER_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteClipboardSource {
    pub endpoint: FileEndpoint,
    pub kind: TransferKind,
}

#[async_trait]
pub trait FileClipboardPort: Send + Sync + 'static {
    async fn reserve_download_target(&self, name: String, kind: TransferKind)
    -> AppResult<PathBuf>;

    async fn publish_files(&self, paths: Vec<PathBuf>) -> AppResult<()>;

    async fn remove_download_target(&self, path: PathBuf, kind: TransferKind) -> AppResult<()>;

    fn ensure_supported(&self) -> AppResult<()>;
}

#[derive(Clone)]
pub struct FileClipboardDownloadService {
    files: FileService,
    transfers: TransferService,
    clipboard: Arc<dyn FileClipboardPort>,
}

impl FileClipboardDownloadService {
    pub fn new(
        files: FileService,
        transfers: TransferService,
        clipboard: Arc<dyn FileClipboardPort>,
    ) -> Self {
        Self {
            files,
            transfers,
            clipboard,
        }
    }

    pub async fn copy_remote_files_to_clipboard(
        &self,
        cancellation: CancellationToken,
        sources: Vec<RemoteClipboardSource>,
    ) -> AppResult<()> {
        self.clipboard.ensure_supported()?;
        if sources.is_empty() {
            return Err(AppError::invalid("Select a remote file or directory that can be copied first"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Copying the remote file was cancelled"));
        }

        let names = self
            .resolve_source_names(cancellation.clone(), &sources)
            .await?;
        let mut downloaded = Vec::<(PathBuf, TransferKind)>::new();

        for (source, name) in sources.iter().zip(names) {
            if cancellation.is_cancelled() {
                self.remove_targets_best_effort(&downloaded).await;
                return Err(AppError::cancelled("Copying the remote file was cancelled"));
            }

            let target = match self
                .clipboard
                .reserve_download_target(name, source.kind)
                .await
            {
                Ok(target) => target,
                Err(error) => {
                    self.remove_targets_best_effort(&downloaded).await;
                    return Err(error);
                }
            };
            if cancellation.is_cancelled() {
                self.remove_one_best_effort(&target, source.kind).await;
                self.remove_targets_best_effort(&downloaded).await;
                return Err(AppError::cancelled("Copying the remote file was cancelled"));
            }
            let request = TransferRequest {
                source: source.endpoint.clone(),
                destination: FileEndpoint::Local {
                    path: target.clone(),
                },
                kind: source.kind,
                conflict_policy: ConflictPolicy::Overwrite,
                idle_timeout_seconds: None,
            };
            let mut subscription = self.transfers.subscribe();
            let summary = match self.transfers.enqueue(request).await {
                Ok(summary) => summary,
                Err(error) => {
                    self.remove_one_best_effort(&target, source.kind).await;
                    self.remove_targets_best_effort(&downloaded).await;
                    return Err(error);
                }
            };

            let completion = self
                .wait_for_terminal(&summary.id, &mut subscription, &cancellation)
                .await;
            match completion {
                Ok(summary)
                    if matches!(
                        summary.status,
                        TransferStatus::Succeeded | TransferStatus::Unchanged
                    ) =>
                {
                    downloaded.push((target, source.kind));
                }
                Ok(summary) => {
                    let preserve_target = summary.failure_kind
                        == Some(dustterm_domain::files::TransferFailureKind::CommitUnknown);
                    if preserve_target {
                        self.remove_targets_best_effort(&downloaded).await;
                    } else {
                        self.remove_one_best_effort(&target, source.kind).await;
                        self.remove_targets_best_effort(&downloaded).await;
                    }
                    return Err(transfer_failure(&summary));
                }
                Err(error) => {
                    let terminal = self.cancel_and_drain(&summary.id).await;
                    if terminal.as_ref().is_some_and(|summary| {
                        summary.failure_kind
                            == Some(dustterm_domain::files::TransferFailureKind::CommitUnknown)
                    }) || terminal.is_none()
                    {
                        self.remove_targets_best_effort(&downloaded).await;
                    } else {
                        self.remove_one_best_effort(&target, source.kind).await;
                        self.remove_targets_best_effort(&downloaded).await;
                    }
                    return Err(error);
                }
            }
        }

        if cancellation.is_cancelled() {
            self.remove_targets_best_effort(&downloaded).await;
            return Err(AppError::cancelled("Copying the remote file was cancelled"));
        }

        let paths = downloaded.iter().map(|(path, _)| path.clone()).collect();
        self.clipboard.publish_files(paths).await
    }

    async fn resolve_source_names(
        &self,
        cancellation: CancellationToken,
        sources: &[RemoteClipboardSource],
    ) -> AppResult<Vec<String>> {
        let mut seen = HashSet::new();
        let mut listings = HashMap::<FileEndpoint, DirectoryListing>::new();
        let mut names = Vec::with_capacity(sources.len());

        for source in sources {
            if cancellation.is_cancelled() {
                return Err(AppError::cancelled("Copying the remote file was cancelled"));
            }
            let FileEndpoint::Remote { host_id, path } = &source.endpoint else {
                return Err(AppError::unsupported("The system file clipboard supports only remote SFTP sources"));
            };
            if !seen.insert(source.endpoint.clone()) {
                return Err(AppError::invalid("The system file clipboard cannot copy the same remote item twice"));
            }
            let parent = path
                .parent()
                .ok_or_else(|| AppError::invalid("The remote root directory cannot be copied"))?;
            let directory = FileEndpoint::Remote {
                host_id: host_id.clone(),
                path: parent,
            };
            if !listings.contains_key(&directory) {
                let listing = self
                    .files
                    .list_directory(cancellation.clone(), directory.clone())
                    .await?;
                listings.insert(directory.clone(), listing);
            }
            let entry = listings
                .get(&directory)
                .and_then(|listing| {
                    listing
                        .entries
                        .iter()
                        .find(|entry| entry.endpoint == source.endpoint)
                })
                .ok_or_else(|| AppError::not_found("The remote file or directory no longer exists; refresh and try again"))?;
            if !entry_matches_transfer_kind(entry.kind, source.kind) {
                return Err(AppError::conflict("The remote item type changed; refresh and try again"));
            }
            names.push(entry.name.clone());
        }
        Ok(names)
    }

    async fn wait_for_terminal(
        &self,
        id: &TransferId,
        subscription: &mut TransferQueueSubscription,
        cancellation: &CancellationToken,
    ) -> AppResult<TransferSummary> {
        loop {
            if cancellation.is_cancelled() {
                return Err(AppError::cancelled("Copying the remote file was cancelled"));
            }
            let summary = self.transfers.get(id).await?;
            if is_terminal(summary.status) {
                return Ok(summary);
            }
            if subscription.recv(cancellation.clone()).await.is_none() {
                return Err(AppError::cancelled("Copying the remote file was cancelled"));
            }
        }
    }

    async fn cancel_and_drain(&self, id: &TransferId) -> Option<TransferSummary> {
        let mut subscription = self.transfers.subscribe();
        let drain_cancellation = CancellationToken::new();
        let _ = self.transfers.cancel(id).await;
        tokio::time::timeout(TRANSFER_DRAIN_TIMEOUT, async {
            loop {
                let summary = self.transfers.get(id).await.ok()?;
                if is_terminal(summary.status) {
                    return Some(summary);
                }
                subscription.recv(drain_cancellation.clone()).await?;
            }
        })
        .await
        .ok()
        .flatten()
    }

    async fn remove_targets_best_effort(&self, targets: &[(PathBuf, TransferKind)]) {
        for (path, kind) in targets {
            self.remove_one_best_effort(path, *kind).await;
        }
    }

    async fn remove_one_best_effort(&self, path: &Path, kind: TransferKind) {
        if let Err(error) = self
            .clipboard
            .remove_download_target(path.to_path_buf(), kind)
            .await
        {
            tracing::warn!(
                code = error.public_code().as_str(),
                "remote clipboard download cleanup failed"
            );
        }
    }
}

fn entry_matches_transfer_kind(entry: FileEntryKind, requested: TransferKind) -> bool {
    matches!(
        (entry, requested),
        (FileEntryKind::File, TransferKind::File)
            | (FileEntryKind::Directory, TransferKind::Directory)
    )
}

fn is_terminal(status: TransferStatus) -> bool {
    matches!(
        status,
        TransferStatus::Succeeded
            | TransferStatus::Skipped
            | TransferStatus::Unchanged
            | TransferStatus::Failed
            | TransferStatus::Cancelled
    )
}

fn transfer_failure(summary: &TransferSummary) -> AppError {
    match summary.status {
        TransferStatus::Cancelled => AppError::cancelled("Copying the remote file was cancelled"),
        TransferStatus::Skipped | TransferStatus::Unchanged => {
            AppError::conflict("The remote file was not fully downloaded")
        }
        _ => AppError::infrastructure("Downloading the remote file failed"),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/file_clipboard_download.rs"]
mod tests;
