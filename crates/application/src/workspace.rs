//! Workspace layout use cases shared by the interface and the storage.

mod session_document;

pub use session_document::{
    FileWorkspaceItem, FileWorkspaceState, WorkspaceContainerRuntime, WorkspaceFileAccess,
    WorkspaceFileSource, WorkspaceLocalMachineScope, WorkspaceMachineStatus, WorkspacePaneMode,
    WorkspacePinnedContainer, pinned_container_id, WorkspaceSessionDocument, WorkspaceSessionPane,
    WorkspaceSessionSnapshot, WorkspaceSessionTab, WorkspaceTabGroup, WorkspaceTabGroupColor,
    WorkspaceTabGroupId, WorkspaceTargetRef, WorkspaceTargetUnavailableReason,
    WorkspaceTmuxBinding,
};

use std::{fmt, sync::Arc};

use async_trait::async_trait;
use dustterm_domain::{
    identity::PaneId,
    workspace::{SplitDirection, SplitLayoutSizes, TerminalLayoutNode, WorkspaceLayoutError},
};
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct WorkspaceSessionRevision(String);

impl WorkspaceSessionRevision {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkspaceSessionRevision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceSessionExpectedRevision {
    Missing,
    Revision(WorkspaceSessionRevision),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceSessionInvalidReason {
    MalformedJson,
    InvalidRoot,
    InvalidSchema,
    CredentialMaterial,
}

impl From<WorkspaceSessionInvalidReason> for AppError {
    fn from(_reason: WorkspaceSessionInvalidReason) -> Self {
        AppError::configuration_corrupt("Workspace session")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceSessionLoad {
    Missing,
    Loaded {
        document: WorkspaceSessionDocument,
        revision: WorkspaceSessionRevision,
    },
    Invalid {
        reason: WorkspaceSessionInvalidReason,
    },
    Unsupported {
        version: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceSessionSaveOutcome {
    Saved {
        revision: WorkspaceSessionRevision,
        document: WorkspaceSessionDocument,
    },
    Conflict {
        latest: WorkspaceSessionLoad,
    },
    OutcomeUnknown,
}

#[async_trait]
pub trait WorkspaceSessionRepository: Send + Sync + 'static {
    async fn load(&self, cancellation: CancellationToken) -> AppResult<WorkspaceSessionLoad>;

    async fn save(
        &self,
        cancellation: CancellationToken,
        document: &WorkspaceSessionDocument,
        expected_revision: WorkspaceSessionExpectedRevision,
    ) -> AppResult<WorkspaceSessionRevision>;
}

#[derive(Clone)]
pub struct WorkspaceSessionService {
    repository: Arc<dyn WorkspaceSessionRepository>,
}

impl WorkspaceSessionService {
    pub fn new(repository: Arc<dyn WorkspaceSessionRepository>) -> Self {
        Self { repository }
    }

    pub async fn load(&self, cancellation: CancellationToken) -> AppResult<WorkspaceSessionLoad> {
        self.repository.load(cancellation).await
    }

    pub async fn save(
        &self,
        cancellation: CancellationToken,
        document: &WorkspaceSessionDocument,
        expected_revision: WorkspaceSessionExpectedRevision,
    ) -> AppResult<WorkspaceSessionRevision> {
        self.repository
            .save(cancellation, document, expected_revision)
            .await
    }

    pub async fn save_workspace_snapshot(
        &self,
        cancellation: CancellationToken,
        base_document: &WorkspaceSessionDocument,
        expected_revision: WorkspaceSessionExpectedRevision,
        base_snapshot: &WorkspaceSessionSnapshot,
        desired_snapshot: &WorkspaceSessionSnapshot,
    ) -> AppResult<WorkspaceSessionSaveOutcome> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Saving the workspace was cancelled"));
        }
        if base_document.workspace_snapshot()? != *base_snapshot {
            return Err(AppError::conflict("The workspace save baseline changed; reload it"));
        }
        if expected_revision == WorkspaceSessionExpectedRevision::Missing
            && base_document != &WorkspaceSessionDocument::empty_v3()
        {
            return Err(AppError::conflict(
                "A missing workspace cannot use a loaded document as its save baseline",
            ));
        }
        desired_snapshot.validate()?;

        let mut proposed = base_document.clone();
        proposed.update_known_fields(desired_snapshot)?;
        match self
            .repository
            .save(cancellation.clone(), &proposed, expected_revision.clone())
            .await
        {
            Ok(revision) => {
                return Ok(WorkspaceSessionSaveOutcome::Saved {
                    revision,
                    document: proposed,
                });
            }
            Err(error) if error.public_code() == crate::PublicErrorCode::OutcomeUnknown => {
                return Ok(WorkspaceSessionSaveOutcome::OutcomeUnknown);
            }
            Err(error) if error.public_code() != crate::PublicErrorCode::Conflict => {
                return Err(error);
            }
            Err(_) => {}
        }

        let latest = self.repository.load(cancellation.clone()).await?;
        let (latest_document, retry_revision) = match &latest {
            WorkspaceSessionLoad::Loaded { document, revision }
                if document.workspace_snapshot()? == *base_snapshot =>
            {
                (
                    document.clone(),
                    WorkspaceSessionExpectedRevision::Revision(revision.clone()),
                )
            }
            WorkspaceSessionLoad::Missing
                if expected_revision == WorkspaceSessionExpectedRevision::Missing =>
            {
                (
                    WorkspaceSessionDocument::empty_v3(),
                    WorkspaceSessionExpectedRevision::Missing,
                )
            }
            _ => return Ok(WorkspaceSessionSaveOutcome::Conflict { latest }),
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Saving the workspace was cancelled"));
        }

        let mut merged = latest_document;
        merged.update_known_fields(desired_snapshot)?;
        match self
            .repository
            .save(cancellation, &merged, retry_revision)
            .await
        {
            Ok(revision) => Ok(WorkspaceSessionSaveOutcome::Saved {
                revision,
                document: merged,
            }),
            Err(error) if error.public_code() == crate::PublicErrorCode::OutcomeUnknown => {
                Ok(WorkspaceSessionSaveOutcome::OutcomeUnknown)
            }
            Err(error) if error.public_code() == crate::PublicErrorCode::Conflict => {
                Ok(WorkspaceSessionSaveOutcome::Conflict { latest })
            }
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WorkspaceService;

impl WorkspaceService {
    pub const fn new() -> Self {
        Self
    }

    pub fn new_terminal_layout(&self, pane_id: PaneId) -> TerminalLayoutNode {
        TerminalLayoutNode::pane(pane_id)
    }

    pub fn validate_layout(&self, layout: &TerminalLayoutNode) -> AppResult<()> {
        layout.validate().map_err(map_layout_error)
    }

    pub fn split_pane(
        &self,
        layout: &TerminalLayoutNode,
        target: &PaneId,
        new_pane: PaneId,
        direction: SplitDirection,
        split_id: impl Into<String>,
        before: bool,
    ) -> AppResult<TerminalLayoutNode> {
        layout
            .split_pane(target, new_pane, direction, split_id, before)
            .map_err(map_layout_error)
    }

    pub fn add_sibling_pane(
        &self,
        layout: &TerminalLayoutNode,
        target: &PaneId,
        new_pane: PaneId,
        direction: SplitDirection,
        before: bool,
    ) -> AppResult<Option<TerminalLayoutNode>> {
        layout
            .add_sibling_pane(target, new_pane, direction, before)
            .map_err(map_layout_error)
    }

    pub fn resize_split(
        &self,
        layout: &TerminalLayoutNode,
        split_id: &str,
        sizes: SplitLayoutSizes,
    ) -> AppResult<TerminalLayoutNode> {
        layout
            .resize_split(split_id, sizes)
            .map_err(map_layout_error)
    }

    pub fn close_pane(
        &self,
        layout: &TerminalLayoutNode,
        pane_id: &PaneId,
    ) -> AppResult<Option<TerminalLayoutNode>> {
        layout.remove_pane(pane_id).map_err(map_layout_error)
    }

    pub fn swap_panes(
        &self,
        layout: &TerminalLayoutNode,
        first: &PaneId,
        second: &PaneId,
    ) -> AppResult<TerminalLayoutNode> {
        layout.swap_panes(first, second).map_err(map_layout_error)
    }
}

fn map_layout_error(error: WorkspaceLayoutError) -> AppError {
    match error {
        WorkspaceLayoutError::PaneNotFound(_) => AppError::not_found("The terminal pane does not exist"),
        WorkspaceLayoutError::DuplicatePane(_) | WorkspaceLayoutError::DuplicateSplit(_) => {
            AppError::conflict("The terminal layout identifier already exists")
        }
        WorkspaceLayoutError::SplitNotFound(_) => AppError::not_found("The terminal split pane does not exist"),
        WorkspaceLayoutError::InvalidStructure(_) | WorkspaceLayoutError::InvalidSplitSizes(_) => {
            AppError::invalid("The terminal layout could not be verified")
        }
    }
}
