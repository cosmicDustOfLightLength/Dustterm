//! Works out from confirmed transfers which folders to read again.

use std::path::{Component, Path};

use gpui_kit::Context;
use dustterm_domain::files::{FileEndpoint, TransferKind, TransferStatus, TransferSummary};

use super::{FilesPane, panel_refresh_target, parent_endpoint};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TransferRefreshScope {
    Directory(FileEndpoint),
    Tree(FileEndpoint),
    All,
}

impl FilesPane {
    pub(super) fn refresh_after_uncertain_transfer_change(&mut self, cx: &mut Context<Self>) {
        let scopes = [TransferRefreshScope::All];
        self.invalidate_inactive_transfer_directories(&scopes);
        for side in 0..self.panels.len() {
            let panel = &self.panels[side];
            if panel_needs_transfer_refresh(
                &panel.endpoint,
                panel.requested_endpoint.as_ref(),
                panel.loading,
                panel.listing.is_some(),
                &scopes,
            ) {
                self.refresh_panel(side, cx);
            }
        }
    }
}

pub(super) fn completed_transfer_refresh_directories(
    previous: &[TransferSummary],
    current: &[TransferSummary],
) -> Vec<TransferRefreshScope> {
    let mut scopes = Vec::new();
    for summary in current {
        if !has_refreshable_commit(summary)
            || previous
                .iter()
                .any(|old| old.id == summary.id && has_refreshable_commit(old))
        {
            continue;
        }
        let Some(destination) = summary.actual_destination.as_ref() else {
            continue;
        };
        if let Some(parent) = parent_endpoint(destination) {
            let scope = TransferRefreshScope::Directory(parent);
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        if summary.request.kind == TransferKind::Directory {
            let scope = TransferRefreshScope::Tree(destination.clone());
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
    }
    scopes
}

fn has_refreshable_commit(summary: &TransferSummary) -> bool {
    matches!(
        summary.status,
        TransferStatus::Succeeded | TransferStatus::Failed | TransferStatus::Cancelled
    ) && summary.commit_summary.committed_entries() > 0
        && summary.actual_destination.is_some()
}

pub(super) fn panel_needs_transfer_refresh(
    committed_endpoint: &FileEndpoint,
    requested_endpoint: Option<&FileEndpoint>,
    loading: bool,
    has_listing: bool,
    refresh_scopes: &[TransferRefreshScope],
) -> bool {
    (has_listing || loading)
        && panel_refresh_target(committed_endpoint, requested_endpoint, loading).is_some_and(
            |target| {
                refresh_scopes.iter().any(|scope| match scope {
                    TransferRefreshScope::Directory(directory) => directory == target,
                    TransferRefreshScope::Tree(root) => endpoint_in_tree(root, target),
                    TransferRefreshScope::All => true,
                })
            },
        )
}

fn endpoint_in_tree(root: &FileEndpoint, candidate: &FileEndpoint) -> bool {
    if !root.same_filesystem(candidate) {
        return false;
    }
    match (root, candidate) {
        (FileEndpoint::Local { path: root }, FileEndpoint::Local { path: candidate }) => {
            if root == Path::new(".") && candidate.is_relative() {
                return !candidate
                    .components()
                    .any(|component| component == Component::ParentDir);
            }
            candidate.strip_prefix(root).is_ok_and(|suffix| {
                !suffix
                    .components()
                    .any(|component| component == Component::ParentDir)
            })
        }
        _ => match (root.remote_path(), candidate.remote_path()) {
            (Some(root), Some(candidate)) => {
                let root = root.as_str();
                let candidate = candidate.as_str();
                let suffix = if root == candidate {
                    Some("")
                } else if root == "/" {
                    candidate.strip_prefix('/')
                } else if root == "." && !candidate.starts_with('/') {
                    Some(candidate)
                } else {
                    candidate
                        .strip_prefix(root)
                        .and_then(|rest| rest.strip_prefix('/'))
                };
                suffix.is_some_and(|suffix| !suffix.split('/').any(|part| part == ".."))
            }
            _ => false,
        },
    }
}
