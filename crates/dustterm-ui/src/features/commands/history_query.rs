//! Search range and paging shared by the history panel and the command workspace.

use gpui_kit::SharedString;
use dustterm_application::commands::CommandHistoryClearRequest;
use dustterm_domain::{
    commands::{
        CommandHistoryEntry, CommandHistoryListRequest, CommandHistorySource, CommandHistoryTarget,
    },
    identity::{HostId, PaneId, SessionId},
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct HistoryReadState {
    generation: u64,
    cancellation: Option<CancellationToken>,
}

impl HistoryReadState {
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn is_loading(&self) -> bool {
        self.cancellation.is_some()
    }

    pub(super) fn begin(&mut self) -> (u64, CancellationToken) {
        self.cancel();
        let cancellation = CancellationToken::new();
        self.cancellation = Some(cancellation.clone());
        (self.generation, cancellation)
    }

    pub(super) fn finish(&mut self, generation: u64) -> bool {
        if self.generation != generation || !self.is_loading() {
            return false;
        }
        self.cancellation = None;
        true
    }

    pub(super) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
        }
    }
}

pub(super) const PAGE_SIZE: usize = 8;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct HistoryScope {
    pub(super) target: Option<CommandHistoryTarget>,
    pub(super) pane_id: Option<PaneId>,
    pub(super) remote_host_id: Option<HostId>,
    pub(super) session_id: Option<SessionId>,
}

impl HistoryScope {
    pub(super) fn session(session_id: Option<SessionId>) -> Self {
        Self {
            session_id,
            ..Self::default()
        }
    }

    pub(super) fn pane(
        target: CommandHistoryTarget,
        pane_id: PaneId,
        remote_host_id: Option<HostId>,
    ) -> Self {
        Self {
            target: Some(target),
            pane_id: Some(pane_id),
            remote_host_id,
            session_id: None,
        }
    }

    pub(super) fn list_request(
        &self,
        query: String,
        source: Option<CommandHistorySource>,
        limit: usize,
    ) -> CommandHistoryListRequest {
        CommandHistoryListRequest {
            query: (!query.trim().is_empty()).then_some(query),
            source,
            target: self.target,
            pane_id: self.pane_id.clone(),
            remote_host_id: self.remote_host_id.clone(),
            session_id: self.session_id.clone(),
            limit: Some(limit),
        }
    }

    pub(super) fn clear_request(&self) -> CommandHistoryClearRequest {
        CommandHistoryClearRequest {
            target: self.target,
            pane_id: self.pane_id.clone(),
            remote_host_id: self.remote_host_id.clone(),
            session_id: self.session_id.clone(),
        }
    }

    pub(super) fn contains_entry(&self, entry: &CommandHistoryEntry) -> bool {
        self.target.is_none_or(|target| entry.target == target)
            && self
                .pane_id
                .as_ref()
                .is_none_or(|pane_id| entry.pane_id.as_ref() == Some(pane_id))
            && self
                .remote_host_id
                .as_ref()
                .is_none_or(|host_id| entry.remote_host_id.as_ref() == Some(host_id))
            && self
                .session_id
                .as_ref()
                .is_none_or(|session_id| entry.session_id.as_ref() == Some(session_id))
    }
}

pub(super) fn page_window(page: usize, total: usize, page_size: usize) -> (usize, usize, usize) {
    let page_size = page_size.max(1);
    let page_count = total.div_ceil(page_size).max(1);
    let page = page.clamp(1, page_count);
    let start = (page - 1) * page_size;
    (page, start, (start + page_size).min(total))
}

pub(super) fn history_timestamp(value: &str) -> String {
    value
        .parse::<i64>()
        .ok()
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|timestamp| {
            timestamp
                .with_timezone(&chrono::Local)
                .format("%m/%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| value.to_owned())
}

pub(super) fn source_label(source: CommandHistorySource) -> SharedString {
    match source {
        CommandHistorySource::User => crate::locale::text("User"),
        CommandHistorySource::Broadcast => crate::locale::text("Broadcast"),
        CommandHistorySource::Snippet => crate::locale::text("Snippet"),
        CommandHistorySource::Workflow => crate::locale::text("Workflow"),
        CommandHistorySource::Tool => crate::locale::text("Tool"),
    }
}

pub(super) fn target_label(target: CommandHistoryTarget) -> SharedString {
    match target {
        CommandHistoryTarget::Local => crate::locale::text("Local"),
        CommandHistoryTarget::Ssh => crate::locale::text("SSH"),
        CommandHistoryTarget::Telnet => crate::locale::text("Telnet"),
        CommandHistoryTarget::Serial => crate::locale::text("Serial"),
        CommandHistoryTarget::Container => crate::locale::text("Container"),
    }
}

pub(super) fn history_workspace_metadata(entry: &CommandHistoryEntry) -> String {
    let source = source_label(entry.source);
    let target = target_label(entry.target);
    let cwd = entry
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| crate::locale::text("Working directory unknown").to_string());
    let created_at = history_timestamp(&entry.created_at);
    if created_at.trim().is_empty() {
        format!("{source} · {target} · {cwd}")
    } else {
        format!("{source} · {target} · {cwd} · {created_at}")
    }
}
