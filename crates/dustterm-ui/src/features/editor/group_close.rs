//! Closing a group asks about every document first and closes all of them once.

use gpui_kit::Context;
use dustterm_domain::files::{FileEndpoint, FileRevision, editor::EditorPhase};

use super::workspace::{
    EditorTab, FileEditorWorkspace, FileEditorWorkspaceEvent, SearchPanelMode,
    confirmation_endpoint,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct CloseSnapshot {
    load_generation: u64,
    document_generation: u64,
    revision: Option<FileRevision>,
    content: Option<String>,
    dirty: bool,
    loading: bool,
    phase: Option<EditorPhase>,
}

impl CloseSnapshot {
    fn capture(tab: &EditorTab, cx: &gpui_kit::App) -> Self {
        let content = tab
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).text().to_string());
        Self {
            load_generation: tab.load_generation,
            document_generation: tab.document_generation,
            revision: tab
                .session
                .as_ref()
                .map(|session| session.revision().clone()),
            dirty: tab.dirty
                || tab
                    .session
                    .as_ref()
                    .zip(content.as_deref())
                    .is_some_and(|(session, content)| session.is_dirty(content)),
            content,
            loading: tab.loading,
            phase: tab.session.as_ref().map(|session| session.phase()),
        }
    }

    fn permits_close(&self, discard: bool) -> bool {
        !matches!(
            self.phase,
            Some(EditorPhase::Saving | EditorPhase::OutcomeUnknown)
        ) && !(self.loading && self.phase.is_some())
            && (!self.dirty || discard)
    }
}

struct GroupMember {
    endpoint: FileEndpoint,
    load_generation: Option<u64>,
    approval: Option<(Option<CloseSnapshot>, bool)>,
}

pub(super) struct PendingWorkspaceGroupClose {
    operation_id: String,
    generation: u64,
    members: Vec<GroupMember>,
    current: usize,
    advancing: bool,
    prepared: bool,
}

impl FileEditorWorkspace {
    pub fn request_workspace_group_close(
        &mut self,
        operation_id: String,
        endpoints: Vec<FileEndpoint>,
        cx: &mut Context<Self>,
    ) {
        let mut unique = Vec::new();
        for endpoint in endpoints {
            if !unique.contains(&endpoint) {
                unique.push(endpoint);
            }
        }
        if let Some(group) = &self.pending_workspace_group_close {
            let same_request = group.operation_id == operation_id
                && group
                    .members
                    .iter()
                    .map(|member| &member.endpoint)
                    .eq(unique.iter());
            if same_request {
                if group.prepared {
                    cx.emit(FileEditorWorkspaceEvent::WorkspaceGroupClosePrepared {
                        operation_id: group.operation_id.clone(),
                    });
                }
                return;
            }
            if !group.prepared {
                cx.emit(FileEditorWorkspaceEvent::WorkspaceGroupCloseResolved {
                    operation_id,
                    closed: false,
                });
                return;
            }
        }
        self.cancel_workspace_group_close(cx);
        if self.pending_workspace_close.is_some()
            || self.confirmation.is_some()
            || self.quit_flow
            || self
                .tabs
                .iter()
                .any(|tab| tab.save_operation.is_some() || tab.close_after_readback.is_pending())
        {
            cx.emit(FileEditorWorkspaceEvent::WorkspaceGroupCloseResolved {
                operation_id,
                closed: false,
            });
            return;
        }
        let members = unique
            .into_iter()
            .map(|endpoint| GroupMember {
                load_generation: self
                    .tabs
                    .iter()
                    .find(|tab| tab.endpoint == endpoint)
                    .map(|tab| tab.load_generation),
                endpoint,
                approval: None,
            })
            .collect();
        let generation = self.next_workspace_group_generation;
        self.next_workspace_group_generation = generation.wrapping_add(1).max(1);
        self.pending_workspace_group_close = Some(PendingWorkspaceGroupClose {
            operation_id,
            generation,
            members,
            current: 0,
            advancing: false,
            prepared: false,
        });
        self.advance_workspace_group_close(cx);
    }

    pub(super) fn cancel_workspace_group_close(&mut self, cx: &mut Context<Self>) {
        let Some(group) = self.pending_workspace_group_close.take() else {
            return;
        };
        if self.confirmation.as_ref().is_some_and(|confirmation| {
            group
                .members
                .get(group.current)
                .is_some_and(|member| &member.endpoint == confirmation_endpoint(confirmation))
        }) {
            self.confirmation = None;
        }
        for tab in &mut self.tabs {
            if group
                .members
                .iter()
                .any(|member| member.endpoint == tab.endpoint)
            {
                tab.close_after_readback.clear();
            }
        }
        cx.emit(FileEditorWorkspaceEvent::WorkspaceGroupCloseResolved {
            operation_id: group.operation_id,
            closed: false,
        });
        cx.notify();
    }

    pub(super) fn workspace_group_close_matches(
        &self,
        endpoint: &FileEndpoint,
        generation: Option<u64>,
    ) -> bool {
        self.pending_workspace_group_close
            .as_ref()
            .and_then(|group| group.members.get(group.current))
            .is_some_and(|member| {
                &member.endpoint == endpoint && member.load_generation == generation
            })
    }

    pub(super) fn bind_workspace_group_readback(
        &mut self,
        endpoint: &FileEndpoint,
        generation: u64,
    ) {
        if let Some(member) = self
            .pending_workspace_group_close
            .as_mut()
            .and_then(|group| group.members.get_mut(group.current))
            .filter(|member| &member.endpoint == endpoint)
        {
            member.load_generation = Some(generation);
        }
    }

    pub(super) fn workspace_group_save_generation(&self, endpoint: &FileEndpoint) -> Option<u64> {
        self.pending_workspace_group_close
            .as_ref()
            .filter(|group| {
                group
                    .members
                    .get(group.current)
                    .is_some_and(|member| &member.endpoint == endpoint)
            })
            .map(|group| group.generation)
    }

    pub(super) fn approve_workspace_group_tab(
        &mut self,
        endpoint: &FileEndpoint,
        discard: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(group) = self.pending_workspace_group_close.as_ref() else {
            return false;
        };
        let Some(member) = group.members.get(group.current) else {
            return false;
        };
        if &member.endpoint != endpoint {
            self.cancel_workspace_group_close(cx);
            return false;
        }
        let snapshot = self
            .tabs
            .iter()
            .find(|tab| &tab.endpoint == endpoint)
            .map(|tab| CloseSnapshot::capture(tab, cx));
        if snapshot.as_ref().map(|snapshot| snapshot.load_generation) != member.load_generation
            || snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.permits_close(discard))
        {
            self.cancel_workspace_group_close(cx);
            return true;
        }
        let Some(group) = self.pending_workspace_group_close.as_mut() else {
            return true;
        };
        group.members[group.current].approval = Some((snapshot, discard));
        group.current += 1;
        let advancing = group.advancing;
        self.confirmation = None;
        if !advancing {
            self.advance_workspace_group_close(cx);
        }
        true
    }

    fn advance_workspace_group_close(&mut self, cx: &mut Context<Self>) {
        if let Some(group) = self.pending_workspace_group_close.as_mut() {
            if group.prepared || group.advancing {
                return;
            }
            group.advancing = true;
        }
        loop {
            let Some(group) = self.pending_workspace_group_close.as_ref() else {
                return;
            };
            let Some(member) = group.members.get(group.current) else {
                self.commit_workspace_group_close(cx);
                return;
            };
            let endpoint = member.endpoint.clone();
            let current = group.current;
            if member.load_generation.is_none() {
                self.approve_workspace_group_tab(&endpoint, false, cx);
            } else {
                self.active_endpoint = Some(endpoint.clone());
                self.publish_workspace_projection_if_changed(cx);
                self.request_close_impl(endpoint, cx);
            }
            let Some(group) = self.pending_workspace_group_close.as_mut() else {
                return;
            };
            if group.current == current {
                group.advancing = false;
                cx.notify();
                return;
            }
        }
    }

    fn commit_workspace_group_close(&mut self, cx: &mut Context<Self>) {
        let Some(group) = self.pending_workspace_group_close.as_ref() else {
            return;
        };
        if group.prepared {
            return;
        }
        let valid = group.members.iter().all(|member| {
            let current = self
                .tabs
                .iter()
                .find(|tab| tab.endpoint == member.endpoint)
                .map(|tab| CloseSnapshot::capture(tab, cx));
            member.approval.as_ref().is_some_and(|(approved, discard)| {
                approved == &current
                    && current
                        .as_ref()
                        .is_none_or(|snapshot| snapshot.permits_close(*discard))
            })
        });
        if !valid {
            self.cancel_workspace_group_close(cx);
            return;
        }
        let Some(group) = self.pending_workspace_group_close.as_mut() else {
            return;
        };
        group.prepared = true;
        group.advancing = false;
        let operation_id = group.operation_id.clone();
        cx.emit(FileEditorWorkspaceEvent::WorkspaceGroupClosePrepared { operation_id });
        cx.notify();
    }

    pub fn has_prepared_workspace_group_close(&self, operation_id: &str) -> bool {
        self.pending_workspace_group_close
            .as_ref()
            .is_some_and(|group| group.prepared && group.operation_id == operation_id)
    }

    pub fn revalidate_workspace_group_close(&self, operation_id: &str, cx: &gpui_kit::App) -> bool {
        self.pending_workspace_group_close
            .as_ref()
            .is_some_and(|group| {
                group.prepared
                    && group.operation_id == operation_id
                    && group.members.iter().all(|member| {
                        let current = self
                            .tabs
                            .iter()
                            .find(|tab| tab.endpoint == member.endpoint)
                            .map(|tab| CloseSnapshot::capture(tab, cx));
                        member.approval.as_ref().is_some_and(|(approved, discard)| {
                            approved == &current
                                && current
                                    .as_ref()
                                    .is_none_or(|snapshot| snapshot.permits_close(*discard))
                        })
                    })
            })
    }

    pub fn release_workspace_group_close(
        &mut self,
        operation_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let prepared = self
            .pending_workspace_group_close
            .as_ref()
            .is_some_and(|group| group.prepared && group.operation_id == operation_id);
        if !prepared {
            return false;
        }
        if !self.revalidate_workspace_group_close(operation_id, cx) {
            self.cancel_workspace_group_close(cx);
            return false;
        }
        let Some(group) = self.pending_workspace_group_close.take() else {
            return false;
        };
        self.clear_search_projection(cx);
        self.tabs.retain(|tab| {
            !group
                .members
                .iter()
                .any(|member| member.endpoint == tab.endpoint)
        });
        if self.active_endpoint.as_ref().is_some_and(|endpoint| {
            group
                .members
                .iter()
                .any(|member| &member.endpoint == endpoint)
        }) {
            self.active_endpoint = self.tabs.last().map(|tab| tab.endpoint.clone());
        }
        self.confirmation = None;
        self.sync_target_name_requests(cx);
        if self.tabs.is_empty() {
            self.search_panel_mode = SearchPanelMode::Closed;
            if matches!(
                self.status,
                Some(super::workspace::EditorStatus::SaveCompleted)
            ) {
                self.status = None;
            }
        } else if self.search_visible() {
            let query = self.current_search_query(cx);
            self.sync_search_query(query, cx);
        }
        self.publish_workspace_projection_if_changed(cx);
        cx.emit(FileEditorWorkspaceEvent::WorkspaceGroupCloseResolved {
            operation_id: group.operation_id,
            closed: true,
        });
        cx.notify();
        true
    }

    pub fn abort_prepared_workspace_group_close(
        &mut self,
        operation_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let prepared = self
            .pending_workspace_group_close
            .as_ref()
            .is_some_and(|group| group.prepared && group.operation_id == operation_id);
        if !prepared {
            return false;
        }
        self.cancel_workspace_group_close(cx);
        true
    }
}
