//! Host navigation and events of saved connections.

use std::collections::HashSet;

use gpui_kit::{
    AppContext as _, Context, Entity, PathPromptOptions, Window, component::WindowExt as _,
};
use dustterm_application::{
    connections::serial_port_hosts::serial_port_key,
    workspace::{
        WorkspacePinnedContainer, WorkspaceSessionSnapshot, WorkspaceSessionTab,
        WorkspaceTargetRef, pinned_container_id,
    },
};
use dustterm_domain::{
    connections::RemoteProtocol,
    files::{ContainerRuntime, FileEndpoint},
    identity::{HostId, PaneId, TabId},
    operations::{ContainerSummary, ContainerTarget},
    sessions::{ContainerSessionTarget, SessionTarget},
};

use super::workspace_files::{FilesWorkspaceSelection, sftp_transfer_tab_for_host};
use crate::features::connections::{
    ConnectionsEvent, GroupEditorSettlement, HostFilePickerTarget, HostNavigationEvent,
    HostSessionProjection, HostSessionStatus,
};
use crate::features::files::{FilePaneSide, FilesPane};
use crate::features::operations::ContainerPanelContext;
use crate::features::workspace_controller::{WorkspaceControllerEffect, WorkspacePersistenceState};

use super::workspace_runtime::RuntimePanePhase;
use super::{CenterPanel, RootView, TerminalTargetRequest};

impl RootView {
    pub(crate) fn host_navigation_entity(
        &self,
    ) -> Option<Entity<crate::features::connections::HostNavigation>> {
        self.host_navigation.clone()
    }
}

pub(super) struct SftpNavigationRequest {
    pub(super) request_id: String,
    pub(super) navigation_generation: u64,
}

impl SftpNavigationRequest {
    pub(super) fn accepts(&self, request_id: &str, navigation_generation: u64) -> bool {
        self.request_id == request_id && self.navigation_generation == navigation_generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SftpNavigationReceiptDisposition {
    Accepted,
    NavigationChanged,
    Superseded,
    Missing,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingSftpHostCreation {
    pub(super) request_id: String,
    pub(super) workbench_tab_id: TabId,
    pub(super) navigation_generation: u64,
    pub(super) saved_host: Option<(HostId, bool)>,
    pub(super) origin: Option<FileSftpOrigin>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FileSftpOrigin {
    pub(super) source: FilesWorkspaceSelection,
    pub(super) pane_id: u64,
    pub(super) side: FilePaneSide,
    pub(super) generation: u64,
    pub(super) navigation_generation: u64,
}

#[derive(Clone, Debug)]
pub(super) struct FileSftpSelectionRequest {
    pub(super) request_id: String,
    pub(super) host_id: HostId,
    pub(super) origin: FileSftpOrigin,
}

pub(super) fn consume_sftp_navigation_receipt(
    pending: &mut Option<SftpNavigationRequest>,
    latest_request_id: Option<&str>,
    request_id: &str,
    navigation_generation: u64,
) -> SftpNavigationReceiptDisposition {
    if latest_request_id.is_some_and(|latest| latest != request_id)
        || pending
            .as_ref()
            .is_some_and(|current| current.request_id != request_id)
    {
        return SftpNavigationReceiptDisposition::Superseded;
    }
    let Some(current) = pending.take() else {
        return SftpNavigationReceiptDisposition::Missing;
    };
    if current.accepts(request_id, navigation_generation) {
        SftpNavigationReceiptDisposition::Accepted
    } else {
        SftpNavigationReceiptDisposition::NavigationChanged
    }
}

pub(super) fn sftp_transfer_tab_activation(
    disposition: SftpNavigationReceiptDisposition,
) -> Option<bool> {
    match disposition {
        SftpNavigationReceiptDisposition::Accepted => Some(true),
        SftpNavigationReceiptDisposition::NavigationChanged => Some(false),
        SftpNavigationReceiptDisposition::Superseded
        | SftpNavigationReceiptDisposition::Missing => None,
    }
}

fn sftp_host_creation_source_is_current(
    pending: &PendingSftpHostCreation,
    request_id: &str,
    current_workbench_tab_id: &TabId,
    navigation_generation: u64,
    workbench_selected: bool,
) -> bool {
    pending.request_id == request_id
        && &pending.workbench_tab_id == current_workbench_tab_id
        && pending.navigation_generation == navigation_generation
        && workbench_selected
}

impl RootView {
    fn file_sftp_origin_pane(&self, origin: &FileSftpOrigin) -> Option<Entity<FilesPane>> {
        let pane = match &origin.source {
            FilesWorkspaceSelection::Workbench => self.files_pane.clone(),
            FilesWorkspaceSelection::TransferTab(tab_id) => self.workspace_files.files_pane(tab_id),
        }?;
        (pane.entity_id().as_u64() == origin.pane_id).then_some(pane)
    }

    fn file_sftp_origin_is_current(&self, origin: &FileSftpOrigin, cx: &mut Context<Self>) -> bool {
        self.center_panel == CenterPanel::Files
            && self.surface_navigation_generation == origin.navigation_generation
            && self.files_workspace_selection == origin.source
            && match &origin.source {
                FilesWorkspaceSelection::Workbench => self.shared_sftp_workbench_is_selected(),
                FilesWorkspaceSelection::TransferTab(tab_id) => {
                    self.nonterminal_workspace_tab_is_visible(tab_id)
                }
            }
            && self.file_sftp_origin_pane(origin).is_some_and(|pane| {
                pane.read(cx)
                    .host_selection_is_current(origin.side, origin.generation)
            })
    }

    fn capture_file_sftp_origin(
        &self,
        pane: &Entity<FilesPane>,
        side: FilePaneSide,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Option<FileSftpOrigin> {
        let origin = FileSftpOrigin {
            source: self.files_workspace_selection.clone(),
            pane_id: pane.entity_id().as_u64(),
            side,
            generation,
            navigation_generation: self.surface_navigation_generation,
        };
        self.file_sftp_origin_is_current(&origin, cx)
            .then_some(origin)
    }

    pub(super) fn request_file_sftp_host(
        &mut self,
        pane: &Entity<FilesPane>,
        side: FilePaneSide,
        generation: u64,
        host_id: HostId,
        cx: &mut Context<Self>,
    ) {
        let Some(origin) = self.capture_file_sftp_origin(pane, side, generation, cx) else {
            return;
        };
        self.enqueue_file_sftp_host(origin, host_id, cx);
    }

    fn enqueue_file_sftp_host(
        &mut self,
        origin: FileSftpOrigin,
        host_id: HostId,
        cx: &mut Context<Self>,
    ) {
        let same_side = |request: &FileSftpSelectionRequest| {
            request.origin.pane_id == origin.pane_id && request.origin.side == origin.side
        };
        if self
            .active_file_sftp_selection
            .as_ref()
            .is_some_and(|request| {
                same_side(request)
                    && request.origin.generation == origin.generation
                    && request.host_id == host_id
            })
            || self.pending_file_sftp_selections.iter().any(|request| {
                same_side(request)
                    && request.origin.generation == origin.generation
                    && request.host_id == host_id
            })
        {
            return;
        }
        self.pending_file_sftp_selections
            .retain(|request| !same_side(request));
        let active_to_cancel = self
            .active_file_sftp_selection
            .as_ref()
            .filter(|request| same_side(request))
            .map(|request| request.request_id.clone());
        self.pending_file_sftp_selections
            .push_back(FileSftpSelectionRequest {
                request_id: uuid::Uuid::new_v4().to_string(),
                host_id,
                origin,
            });
        if let Some(request_id) = active_to_cancel
            && let Some(panel) = self.connections_panel.clone()
        {
            panel.update(cx, |panel, cx| panel.cancel_sftp_selection(&request_id, cx));
        }
        self.advance_file_sftp_selections(cx);
    }

    pub(super) fn advance_file_sftp_selections(&mut self, cx: &mut Context<Self>) {
        if self.active_file_sftp_selection.is_some()
            || self.connections_modal_open
            || self.connection_prompt_modal_open
        {
            return;
        }
        while let Some(request) = self.pending_file_sftp_selections.pop_front() {
            if !self.file_sftp_origin_is_current(&request.origin, cx) {
                if let Some(pane) = self.file_sftp_origin_pane(&request.origin) {
                    pane.update(cx, |pane, cx| {
                        pane.cancel_host_selection(
                            request.origin.side,
                            request.origin.generation,
                            cx,
                        )
                    });
                }
                continue;
            }
            let Some(panel) = self.connections_panel.clone() else {
                if let Some(pane) = self.file_sftp_origin_pane(&request.origin) {
                    pane.update(cx, |pane, cx| {
                        pane.fail_host_selection(
                            request.origin.side,
                            request.origin.generation,
                            crate::locale::text("The host connection service is unavailable.")
                                .to_string(),
                            cx,
                        )
                    });
                }
                continue;
            };
            self.active_file_sftp_selection = Some(request.clone());
            panel.update(cx, |panel, cx| {
                panel.request_sftp_selection(&request.host_id, request.request_id.clone(), cx);
            });
            return;
        }
    }

    pub(super) fn cancel_file_sftp_selections(&mut self, cx: &mut Context<Self>) {
        let pending = std::mem::take(&mut self.pending_file_sftp_selections);
        for request in pending {
            if let Some(pane) = self.file_sftp_origin_pane(&request.origin) {
                pane.update(cx, |pane, cx| {
                    pane.cancel_host_selection(request.origin.side, request.origin.generation, cx)
                });
            }
        }
        if let Some(request) = self.active_file_sftp_selection.clone() {
            if let Some(pane) = self.file_sftp_origin_pane(&request.origin) {
                pane.update(cx, |pane, cx| {
                    pane.cancel_host_selection(request.origin.side, request.origin.generation, cx)
                });
            }
            if let Some(panel) = self.connections_panel.clone() {
                panel.update(cx, |panel, cx| {
                    panel.cancel_sftp_selection(&request.request_id, cx)
                });
            } else {
                self.active_file_sftp_selection = None;
            }
        }
    }

    pub(super) fn cancel_file_sftp_selection(
        &mut self,
        pane: &Entity<FilesPane>,
        side: FilePaneSide,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let matches = |request: &FileSftpSelectionRequest| {
            request.origin.pane_id == pane.entity_id().as_u64()
                && request.origin.side == side
                && request.origin.generation == generation
        };
        self.pending_file_sftp_selections
            .retain(|request| !matches(request));
        if let Some(request_id) = self
            .active_file_sftp_selection
            .as_ref()
            .filter(|request| matches(request))
            .map(|request| request.request_id.clone())
            && let Some(panel) = self.connections_panel.clone()
        {
            panel.update(cx, |panel, cx| panel.cancel_sftp_selection(&request_id, cx));
        }
    }

    pub(super) fn cancel_file_sftp_selections_for_tab(
        &mut self,
        tab_id: &TabId,
        cx: &mut Context<Self>,
    ) {
        let belongs_to_tab = |request: &FileSftpSelectionRequest| matches!(&request.origin.source, FilesWorkspaceSelection::TransferTab(id) if id == tab_id);
        let mut cancelled = Vec::new();
        self.pending_file_sftp_selections.retain(|request| {
            if belongs_to_tab(request) {
                cancelled.push(request.clone());
                false
            } else {
                true
            }
        });
        if let Some(request) = self
            .active_file_sftp_selection
            .as_ref()
            .filter(|request| belongs_to_tab(request))
            .cloned()
        {
            cancelled.push(request.clone());
            if let Some(panel) = self.connections_panel.clone() {
                panel.update(cx, |panel, cx| {
                    panel.cancel_sftp_selection(&request.request_id, cx)
                });
            } else {
                self.active_file_sftp_selection = None;
            }
        }
        for request in cancelled {
            if let Some(pane) = self.file_sftp_origin_pane(&request.origin) {
                pane.update(cx, |pane, cx| {
                    pane.cancel_host_selection(request.origin.side, request.origin.generation, cx)
                });
            }
        }
    }

    pub(super) fn reveal_host_in_navigation(
        &mut self,
        host_id: &HostId,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(navigation) = self.host_navigation.clone() else {
            self.status = Some(crate::locale::text(
                "Host navigation is unavailable, so the host was not selected.",
            ));
            cx.notify();
            return false;
        };
        if self.host_sidebar_collapsed {
            self.set_host_sidebar_collapsed(false, cx);
        }
        let selected = navigation.update(cx, |navigation, cx| {
            navigation.select_host_in_list(host_id, cx)
        });
        if !selected {
            self.status = Some(crate::locale::text(
                "This host no longer exists. Refresh the list and try again.",
            ));
            cx.notify();
        }
        selected
    }

    pub(super) fn begin_create_sftp_host_from_workbench(
        &mut self,
        pane: &Entity<FilesPane>,
        side: FilePaneSide,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(origin) = self.capture_file_sftp_origin(pane, side, generation, cx) else {
            return false;
        };
        let Some(panel) = self.connections_panel.clone() else {
            self.status = Some(crate::locale::text(
                "Host connection services are unavailable.",
            ));
            pane.update(cx, |pane, cx| {
                pane.fail_host_selection(
                    side,
                    generation,
                    crate::locale::text("The host connection service is unavailable.").to_string(),
                    cx,
                )
            });
            cx.notify();
            return false;
        };
        if !self.prepare_connection_editor_modal(window, cx) {
            pane.update(cx, |pane, cx| {
                pane.fail_host_selection(
                    side,
                    generation,
                    crate::locale::text("The connection editor is unavailable.").to_string(),
                    cx,
                )
            });
            return false;
        }

        self.pending_file_sftp_selections.retain(|request| {
            request.origin.pane_id != origin.pane_id || request.origin.side != origin.side
        });
        if let Some(request_id) = self
            .active_file_sftp_selection
            .as_ref()
            .filter(|request| {
                request.origin.pane_id == origin.pane_id && request.origin.side == origin.side
            })
            .map(|request| request.request_id.clone())
        {
            panel.update(cx, |panel, cx| panel.cancel_sftp_selection(&request_id, cx));
        }
        self.pending_sftp_navigation = None;
        let request_id = uuid::Uuid::new_v4().to_string();
        let source_tab_id = match &origin.source {
            FilesWorkspaceSelection::Workbench => self.sftp_workbench_tab_id.clone(),
            FilesWorkspaceSelection::TransferTab(tab_id) => tab_id.clone(),
        };
        self.pending_sftp_host_creation = Some(PendingSftpHostCreation {
            request_id: request_id.clone(),
            workbench_tab_id: source_tab_id,
            navigation_generation: self.surface_navigation_generation,
            saved_host: None,
            origin: Some(origin),
        });
        let started = panel.update(cx, |panel, cx| {
            panel.begin_create_sftp_host(request_id, window, cx)
        });
        if !started {
            self.pending_sftp_host_creation = None;
            self.close_connection_editor_modal(window, cx);
            self.status = Some(crate::locale::text(
                "The connection editor is handling another draft and cannot start an SFTP host yet.",
            ));
            pane.update(cx, |pane, cx| {
                pane.fail_host_selection(
                    side,
                    generation,
                    crate::locale::text("The connection editor is busy. Try again shortly.")
                        .to_string(),
                    cx,
                )
            });
            cx.notify();
        }
        started
    }

    pub(super) fn resume_sftp_host_creation(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_sftp_host_creation.as_ref() else {
            return;
        };
        let Some((host_id, can_open_sftp)) = pending.saved_host.clone() else {
            return;
        };
        let request_id = pending.request_id.clone();
        let origin = pending.origin.clone();
        let source_current = origin
            .as_ref()
            .is_some_and(|origin| self.file_sftp_origin_is_current(origin, cx));
        let current_tab_id = self
            .visible_workspace_tab_id()
            .unwrap_or_else(|| self.sftp_workbench_tab_id.clone());
        if !sftp_host_creation_source_is_current(
            pending,
            &request_id,
            &current_tab_id,
            self.surface_navigation_generation,
            source_current,
        ) {
            if let Some(origin) = origin.as_ref()
                && let Some(pane) = self.file_sftp_origin_pane(origin)
            {
                pane.update(cx, |pane, cx| {
                    pane.cancel_host_selection(origin.side, origin.generation, cx)
                });
            }
            self.pending_sftp_host_creation = None;
            return;
        }
        if self.connections_modal_open || self.connection_prompt_modal_open {
            return;
        }

        self.pending_sftp_host_creation = None;
        if !can_open_sftp {
            self.status = Some(crate::locale::text(
                "The host was saved without SFTP enabled. You can choose another host from the picker.",
            ));
            if let Some(origin) = origin.as_ref()
                && let Some(pane) = self.file_sftp_origin_pane(origin)
            {
                pane.update(cx, |pane, cx| {
                    pane.fail_host_selection(
                        origin.side,
                        origin.generation,
                        crate::locale::text("The host was saved without SFTP enabled.").to_string(),
                        cx,
                    )
                });
            }
            cx.notify();
            return;
        }
        if let Some(origin) = origin {
            self.enqueue_file_sftp_host(origin, host_id, cx);
        } else {
            self.status = Some(crate::locale::text(
                "The host was saved, but the connection service closed. Reopen SFTP from the picker.",
            ));
            cx.notify();
        }
    }
}

pub(super) fn handle_connections_event(
    root: &mut RootView,
    event: &ConnectionsEvent,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    match event {
        ConnectionsEvent::OpenProfileSettings => {
            if root.connections_modal_open
                && !root.connections_modal_suspended_for_preferences
                && !root.connection_prompt_modal_open
                && root.root_confirmation_owner.is_none()
            {
                root.connections_modal_suspended_for_preferences = true;
                root.open_preferences_tab(window, cx);
                root.preferences_panel.update(cx, |panel, cx| {
                    panel.set_return_to_host_editor(true, cx);
                    panel.show_profiles(cx);
                });
            }
            true
        }
        ConnectionsEvent::PickHostFile { generation, target } => {
            let Some(panel) = root.connections_panel.clone() else {
                return true;
            };
            let generation = *generation;
            let target = *target;
            let window_handle = window.window_handle();
            let selected_paths = cx.prompt_for_paths(host_file_picker_options(target));
            cx.spawn(async move |_, cx| {
                let selection = selected_paths.await;
                let _ = cx.update_window(window_handle, move |_, window, app| {
                    panel.update(app, |panel, cx| match selection {
                        Ok(Ok(Some(paths))) => {
                            let path = paths.into_iter().next();
                            panel.set_host_file_path(generation, target, path, window, cx);
                        }
                        Ok(Ok(None)) => {
                            panel.set_host_file_path(generation, target, None, window, cx);
                        }
                        Ok(Err(_)) => {
                            panel.set_host_file_picker_error(
                                generation,
                                target,
                                crate::locale::text(
                                    "The system file picker is unavailable. Check the desktop file picker service.",
                                ).to_string(),
                                cx,
                            );
                        }
                        Err(_) => {
                            panel.set_host_file_picker_error(
                                generation,
                                target,
                                crate::locale::text(
                                    "File selection did not complete. Try again.",
                                ).to_string(),
                                cx,
                            );
                        }
                    });
                });
            })
            .detach();
            true
        }
        ConnectionsEvent::HostSelected { host_id } => {
            root.group_rename_return_surface = None;
            root.selected_host_id = Some(host_id.clone());
            root.refresh_operations_panel_targets(cx);
            cx.notify();
            true
        }
        ConnectionsEvent::HostSaved { host_id } => {
            root.group_rename_return_surface = None;
            root.selected_host_id = Some(host_id.clone());
            root.refresh_operations_panel_targets(cx);
            if let Some(navigation) = root.host_navigation.clone() {
                navigation.update(cx, |navigation, cx| {
                    navigation.select_saved_host(host_id.clone(), cx)
                });
            }
            cx.emit(super::RootViewEvent::HostDirectoryCommitted);
            cx.notify();
            true
        }
        ConnectionsEvent::LocalProfileSaved { profile_id } => {
            root.group_rename_return_surface = None;
            root.selected_host_id = None;
            root.refresh_operations_panel_targets(cx);
            if let Some(navigation) = root.host_navigation.clone() {
                navigation.update(cx, |navigation, cx| {
                    navigation.select_saved_profile(profile_id.clone(), cx)
                });
            }
            cx.emit(super::RootViewEvent::HostDirectoryCommitted);
            cx.notify();
            true
        }
        ConnectionsEvent::ConnectRequested {
            host_id,
            target,
            intent_id,
        } => {
            if let Some(intent_id) = intent_id {
                super::sidebar_containers::accept_connection(
                    root, intent_id, host_id, target, window, cx,
                );
            } else {
                root.pending_sidebar_container = None;
                root.create_terminal_for_target(
                    TerminalTargetRequest::ExplicitHost {
                        host_id: host_id.clone(),
                        target: target.clone(),
                    },
                    window,
                    cx,
                );
            }
            true
        }
        ConnectionsEvent::ConnectLocalProfileRequested { profile_id } => {
            root.selected_host_id = None;
            root.refresh_operations_panel_targets(cx);
            root.create_terminal_for_target(
                local_profile_target_request(profile_id),
                window,
                cx,
            );
            true
        }
        ConnectionsEvent::CreateSftpTransferTabRequested {
            request_id,
            endpoint,
            initial_local_directory,
            title,
        } => {
            let disposition = consume_sftp_navigation_receipt(
                &mut root.pending_sftp_transfer_navigation,
                root.latest_sftp_request_id.as_deref(),
                request_id,
                root.surface_navigation_generation,
            );
            if let Some(should_activate) = sftp_transfer_tab_activation(disposition) {
                let created = create_sftp_transfer_workspace_tab(
                    root,
                    endpoint,
                    title,
                    initial_local_directory.as_deref(),
                    should_activate,
                    window,
                    cx,
                );
                if created && !should_activate {
                    root.status = Some(crate::locale::text(
                        "The transfer tab was created in the background; the current page stayed open.",
                    ));
                    cx.notify();
                }
            }
            true
        }
        ConnectionsEvent::GroupRenameCancelled => {
            finish_group_rename_return(root, window, cx);
            true
        }
        ConnectionsEvent::GroupRenameSaved => {
            finish_group_rename_return(root, window, cx);
            cx.emit(super::RootViewEvent::HostDirectoryCommitted);
            true
        }
        ConnectionsEvent::HostDeletionDismissed => true,
        ConnectionsEvent::HostDeletionFinished { message }
        | ConnectionsEvent::GroupDeletionFinished { message }
        | ConnectionsEvent::LocalHostDeletionFinished { message } => {
            root.status = Some(message.clone().into());
            if let Some(panel) = root.connections_panel.clone() {
                reconcile_selected_host_with_catalog(root, &panel, cx);
            }
            if let Some(navigation) = root.host_navigation.clone() {
                navigation.update(cx, |navigation, cx| navigation.reload(cx));
            }
            cx.emit(super::RootViewEvent::HostDirectoryCommitted);
            cx.notify();
            true
        }
        ConnectionsEvent::DeletionNotice { message } => {
            root.status = Some(message.clone().into());
            cx.notify();
            true
        }
        ConnectionsEvent::SftpOpenStarted { request_id } => {
            root.latest_sftp_request_id = Some(request_id.clone());
            root.pending_sftp_transfer_navigation = None;
            root.pending_sftp_host_creation = None;
            root.pending_sftp_navigation = Some(SftpNavigationRequest {
                request_id: request_id.clone(),
                navigation_generation: root.surface_navigation_generation,
            });
            true
        }
        ConnectionsEvent::SftpTransferTabOpenStarted { request_id } => {
            root.latest_sftp_request_id = Some(request_id.clone());
            root.pending_sftp_navigation = None;
            root.pending_sftp_host_creation = None;
            root.pending_sftp_transfer_navigation = Some(SftpNavigationRequest {
                request_id: request_id.clone(),
                navigation_generation: root.surface_navigation_generation,
            });
            true
        }
        ConnectionsEvent::SftpHostCreationSaved {
            request_id,
            host_id,
            can_open_sftp,
        } => {
            if let Some(navigation) = root.host_navigation.clone() {
                navigation.update(cx, |navigation, cx| navigation.reload(cx));
            }
            if let Some(pending) = root
                .pending_sftp_host_creation
                .as_mut()
                .filter(|pending| pending.request_id == *request_id)
            {
                pending.saved_host = Some((host_id.clone(), *can_open_sftp));
                root.resume_sftp_host_creation(window, cx);
            }
            true
        }
        ConnectionsEvent::SftpHostCreationCancelled { request_id } => {
            if root
                .pending_sftp_host_creation
                .as_ref()
                .is_some_and(|pending| pending.request_id == *request_id)
                && let Some(pending) = root.pending_sftp_host_creation.take()
                && let Some(origin) = pending.origin
                && let Some(pane) = root.file_sftp_origin_pane(&origin)
            {
                pane.update(cx, |pane, cx| {
                    pane.cancel_host_selection(origin.side, origin.generation, cx)
                });
            }
            true
        }
        ConnectionsEvent::SftpSelectionReady {
            request_id,
            endpoint,
            initial_local_directory,
        } => {
            if !root
                .active_file_sftp_selection
                .as_ref()
                .is_some_and(|request| &request.request_id == request_id)
            {
                return true;
            }
            let Some(request) = root.active_file_sftp_selection.take() else {
                return true;
            };
            let current = root.file_sftp_origin_is_current(&request.origin, cx);
            if let Some(pane) = root.file_sftp_origin_pane(&request.origin) {
                pane.update(cx, |pane, cx| {
                    if current {
                        pane.complete_host_selection(
                            request.origin.side,
                            request.origin.generation,
                            endpoint.clone(),
                            initial_local_directory.clone(),
                            cx,
                        );
                    } else {
                        pane.cancel_host_selection(
                            request.origin.side,
                            request.origin.generation,
                            cx,
                        );
                    }
                });
            }
            root.advance_file_sftp_selections(cx);
            true
        }
        ConnectionsEvent::SftpSelectionFinished {
            request_id,
            message,
            interrupted,
        } => {
            if !root
                .active_file_sftp_selection
                .as_ref()
                .is_some_and(|request| &request.request_id == request_id)
            {
                return true;
            }
            let Some(request) = root.active_file_sftp_selection.take() else {
                return true;
            };
            let current = root.file_sftp_origin_is_current(&request.origin, cx);
            if let Some(pane) = root.file_sftp_origin_pane(&request.origin) {
                pane.update(cx, |pane, cx| {
                    if current && let Some(message) = message {
                        pane.fail_host_selection(
                            request.origin.side,
                            request.origin.generation,
                            message.clone(),
                            cx,
                        );
                    } else {
                        pane.cancel_host_selection(
                            request.origin.side,
                            request.origin.generation,
                            cx,
                        );
                    }
                });
            }
            if *interrupted {
                root.cancel_file_sftp_selections(cx);
            } else {
                root.advance_file_sftp_selections(cx);
            }
            true
        }
        ConnectionsEvent::OpenSftpRequested {
            request_id,
            endpoint,
            initial_local_directory,
        } => {
            let disposition = consume_sftp_navigation_receipt(
                &mut root.pending_sftp_navigation,
                root.latest_sftp_request_id.as_deref(),
                request_id,
                root.surface_navigation_generation,
            );
            if disposition != SftpNavigationReceiptDisposition::Accepted {
                if !matches!(
                    disposition,
                    SftpNavigationReceiptDisposition::Superseded
                        | SftpNavigationReceiptDisposition::Missing
                ) {
                    root.status = Some(crate::locale::text(
                        "Navigation changed while SFTP was preparing. Select the host again to open it.",
                    ));
                    cx.notify();
                }
                return true;
            }
            let Some(files) = root.files_pane.clone() else {
                root.status = Some(crate::locale::text(
                    "File services are unavailable, so the SFTP workspace cannot be opened.",
                ));
                cx.notify();
                return true;
            };
            let endpoint = endpoint.clone();
            let initial_local_directory = initial_local_directory.clone();
            files.update(cx, |pane, cx| {
                pane.open_host_endpoint(endpoint, initial_local_directory, cx);
            });
            root.open_shared_sftp_workbench(window, cx);
            true
        }
    }
}

fn host_file_picker_options(target: HostFilePickerTarget) -> PathPromptOptions {
    let (files, directories, prompt) = match target {
        HostFilePickerTarget::PrivateKey => (
            true,
            false,
            crate::locale::text("Select an SSH private key"),
        ),
        HostFilePickerTarget::LocalShell => (
            true,
            false,
            crate::locale::text("Select a shell executable"),
        ),
        HostFilePickerTarget::LocalWorkingDirectory => (
            false,
            true,
            crate::locale::text("Select a working directory"),
        ),
        HostFilePickerTarget::SftpLocalDirectory => (
            false,
            true,
            crate::locale::text("Select a local transfer directory"),
        ),
    };
    PathPromptOptions {
        files,
        directories,
        multiple: false,
        prompt: Some(prompt),
    }
}

fn create_sftp_transfer_workspace_tab(
    root: &mut RootView,
    endpoint: &FileEndpoint,
    title: &str,
    initial_local_directory: Option<&std::path::Path>,
    should_activate: bool,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    let FileEndpoint::Remote { host_id, path } = endpoint else {
        root.status = Some(crate::locale::text(
            "A transfer tab requires an explicit remote host.",
        ));
        cx.notify();
        return false;
    };
    if host_id.as_str().starts_with("external:") {
        root.status = Some(crate::locale::text(
            "Temporary external targets cannot be saved as restorable transfer tabs.",
        ));
        cx.notify();
        return false;
    }
    if root.host_shutdown_requested || root.workspace_load_pending {
        root.status = Some(crate::locale::text(
            "The workspace is loading or shutting down; a transfer tab cannot be created yet.",
        ));
        cx.notify();
        return false;
    }
    let Some(controller) = root.workspace_controller.as_ref() else {
        root.status = Some(crate::locale::text(
            "The workspace is in read-only recovery and cannot create a transfer tab.",
        ));
        cx.notify();
        return false;
    };
    if controller.pending_resource_operation().is_some()
        || matches!(
            controller.persistence_state(),
            WorkspacePersistenceState::Conflict { .. }
                | WorkspacePersistenceState::OutcomeUnknown { .. }
                | WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
        )
    {
        root.status = Some(crate::locale::text(
            "Resolve the pending workspace resource or save conflict before creating a transfer tab.",
        ));
        cx.notify();
        return false;
    }

    let initial_left_path = match initial_local_directory {
        Some(path) => match path.to_str() {
            Some(path) if !path.trim().is_empty() => Some(path.to_owned()),
            Some(_) => None,
            None => {
                root.status = Some(crate::locale::text(
                    "The host's local start directory cannot be stored in the workspace tab.",
                ));
                cx.notify();
                return false;
            }
        },
        None => None,
    };
    let tab_id = TabId::new();
    let tab = sftp_transfer_tab_for_host(
        tab_id.clone(),
        host_id.clone(),
        initial_left_path,
        path,
        title,
    );
    let mut snapshot = controller.snapshot().clone();
    if snapshot
        .terminal_tabs
        .iter()
        .any(|existing| existing.id() == &tab_id)
    {
        root.status = Some(crate::locale::text(
            "A workspace tab identity conflicted; no transfer tab was created.",
        ));
        cx.notify();
        return false;
    }
    snapshot.terminal_tabs.push(tab.clone());
    if should_activate {
        snapshot.active_tab_id = Some(tab_id.clone());
        snapshot.focused_pane_id = None;
        snapshot.selected_machine_id = Some(host_id.as_str().to_owned());
    }

    if !root.workspace_files.register_pending_sftp_transfer_tab(tab) {
        root.status = Some(crate::locale::text(
            "The file workspace is not ready or the tab already exists; no transfer tab was created.",
        ));
        cx.notify();
        return false;
    }
    if let Err(error) = root
        .workspace_controller
        .as_mut()
        .expect("controller was checked above")
        .synchronize_snapshot(snapshot)
    {
        root.remove_workspace_file_tab_after_close(&tab_id);
        root.status = Some(crate::locale::static_text(error.public_message()).into());
        cx.notify();
        return false;
    }

    root.refresh_workspace_views(cx);
    if should_activate {
        root.activate_workspace_tab(&tab_id, window, cx);
    }
    root.persist_workspace_snapshot(cx);
    true
}
fn group_rename_return_target(
    current_panel: CenterPanel,
    return_panel: Option<CenterPanel>,
) -> Option<CenterPanel> {
    if current_panel == CenterPanel::Connections {
        return_panel
    } else {
        None
    }
}

fn finish_group_rename_return(
    root: &mut RootView,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let return_panel = root.group_rename_return_surface.take();
    let Some(return_panel) = group_rename_return_target(root.center_panel, return_panel) else {
        return;
    };
    if root.center_panel != return_panel {
        let files_selection = root.files_workspace_selection.clone();
        root.set_center_panel(return_panel, window, cx);
        if return_panel == CenterPanel::Files {
            root.files_workspace_selection = files_selection;
        }
    }
}

pub(super) fn pin_container_from_operations(
    root: &mut RootView,
    context: Option<&ContainerPanelContext>,
    target: &ContainerTarget,
    container: &ContainerSummary,
    cx: &mut Context<RootView>,
) {
    let context_host_id = match context {
        Some(ContainerPanelContext::Host {
            host_id: Some(host_id),
            ..
        }) => host_id,
        Some(ContainerPanelContext::WorkspaceHost { host_id, .. }) => host_id,
        _ => {
            root.status = Some(crate::locale::text(
                "Pinning a container requires the current SSH host context.",
            ));
            cx.notify();
            return;
        }
    };
    let Some(host_id) = target.host_id.as_ref() else {
        root.status = Some(crate::locale::text(
            "Only containers on a remote SSH host can be pinned.",
        ));
        cx.notify();
        return;
    };
    if host_id != context_host_id || container.target != *target {
        root.status = Some(crate::locale::text(
            "The container target changed; nothing was pinned.",
        ));
        cx.notify();
        return;
    }
    let Some(navigation) = root.host_navigation.as_ref() else {
        root.status = Some(crate::locale::text(
            "Host navigation is unavailable; the container was not pinned.",
        ));
        cx.notify();
        return;
    };
    let Some(group_id) = navigation.read(cx).ssh_host_group_id(host_id) else {
        root.status = Some(crate::locale::text(
            "The SSH host no longer exists or its protocol changed; the container was not pinned.",
        ));
        cx.notify();
        return;
    };
    let Some(mut snapshot) = root
        .workspace_controller
        .as_ref()
        .map(|controller| controller.snapshot().clone())
    else {
        root.status = Some(crate::locale::text(
            "The workspace is not ready; the container was not pinned.",
        ));
        cx.notify();
        return;
    };
    let name = if container.name.trim().is_empty() {
        container.short_id.clone()
    } else {
        container.name.clone()
    };
    let description = match (container.image.trim(), container.status_text.trim()) {
        ("", status) => status.to_owned(),
        (image, "") => image.to_owned(),
        (image, status) => format!("{image} · {status}"),
    };
    let pin = WorkspacePinnedContainer {
        target: target.clone(),
        name,
        description,
        group_id,
    };
    upsert_pinned_container_snapshot(&mut snapshot, pin);
    synchronize_sidebar_snapshot(root, snapshot, cx);
}

fn upsert_pinned_container_snapshot(
    snapshot: &mut WorkspaceSessionSnapshot,
    container: WorkspacePinnedContainer,
) -> bool {
    let stable_id = container.stable_id();
    let changed_pin = match snapshot
        .pinned_containers
        .iter_mut()
        .find(|existing| existing.stable_id() == stable_id)
    {
        Some(existing) => {
            let changed = existing != &container;
            if changed {
                *existing = container;
            }
            changed
        }
        None => {
            snapshot.pinned_containers.push(container);
            true
        }
    };
    let changed_selection = snapshot.selected_machine_id.as_deref() != Some(stable_id.as_str());
    if changed_selection {
        snapshot.selected_machine_id = Some(stable_id);
    }
    changed_pin || changed_selection
}

fn select_pinned_container_snapshot(
    snapshot: &mut WorkspaceSessionSnapshot,
    stable_id: &str,
) -> bool {
    if !snapshot
        .pinned_containers
        .iter()
        .any(|container| container.stable_id() == stable_id)
        || snapshot.selected_machine_id.as_deref() == Some(stable_id)
    {
        return false;
    }
    snapshot.selected_machine_id = Some(stable_id.to_owned());
    true
}

fn remove_pinned_container_snapshot(
    snapshot: &mut WorkspaceSessionSnapshot,
    stable_id: &str,
) -> bool {
    let Some(index) = snapshot
        .pinned_containers
        .iter()
        .position(|container| container.stable_id() == stable_id)
    else {
        return false;
    };
    snapshot.pinned_containers.remove(index);
    if snapshot.selected_machine_id.as_deref() == Some(stable_id) {
        snapshot.selected_machine_id = None;
    }
    true
}

fn synchronize_sidebar_snapshot(
    root: &mut RootView,
    snapshot: WorkspaceSessionSnapshot,
    cx: &mut Context<RootView>,
) -> bool {
    let result = root
        .workspace_controller
        .as_mut()
        .map(|controller| controller.synchronize_snapshot(snapshot));
    match result {
        Some(Ok(WorkspaceControllerEffect::Changed { .. })) => {
            root.refresh_workspace_views(cx);
            root.persist_workspace_snapshot(cx);
            true
        }
        Some(Ok(WorkspaceControllerEffect::Unchanged)) => false,
        Some(Ok(WorkspaceControllerEffect::ResourceOperation(operation))) => {
            root.handle_workspace_resource_operation(operation, cx);
            false
        }
        Some(Err(error)) => {
            root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
            cx.notify();
            false
        }
        None => {
            root.status = Some(crate::locale::text(
                "The workspace is not ready. Try again shortly.",
            ));
            cx.notify();
            false
        }
    }
}

fn existing_container_session_target(
    root: &RootView,
    requested: &ContainerTarget,
) -> ExistingContainerSessionTarget {
    let Some(controller) = root.workspace_controller.as_ref() else {
        return ExistingContainerSessionTarget::Missing;
    };
    let snapshot = controller.snapshot();
    let candidates = root
        .workspace_runtime
        .panes()
        .filter_map(|(pane_id, pane)| {
            if !matches!(
                session_status_for_phase(pane.phase),
                Some(HostSessionStatus::Ready | HostSessionStatus::Opening)
            ) {
                return None;
            }
            let matches_target = matches!(
                &pane.persisted.target,
                Some(WorkspaceTargetRef::DockerContainer {
                    host_id,
                    container_id,
                    runtime,
                    ..
                }) if Some(host_id) == requested.host_id.as_ref()
                    && container_id == &requested.container_id
                    && *runtime == workspace_container_runtime(requested.runtime)
            );
            if !matches_target
                || pane
                    .persisted
                    .remote_host_id
                    .as_ref()
                    .is_some_and(|host_id| Some(host_id) != requested.host_id.as_ref())
            {
                return None;
            }
            if let Some(target) = pane.target.as_ref() {
                if !runtime_container_target_matches(requested, target) {
                    return None;
                }
            } else if pane.phase == RuntimePanePhase::Ready || pane.session_id.is_some() {
                return None;
            }
            if pane.phase == RuntimePanePhase::Ready && pane.session_id.is_none() {
                return None;
            }
            let tab_contains_pane = snapshot.terminal_tabs.iter().any(|tab| {
                tab.id() == &pane.tab_id
                    && tab
                        .terminal_layout()
                        .is_some_and(|layout| layout.contains_pane(pane_id))
            });
            tab_contains_pane.then(|| (pane.tab_id.clone(), pane_id.clone()))
        })
        .collect();
    select_existing_container_session_target(candidates)
}

/// Convert file/runtime identity once when comparing a persisted container target.
fn workspace_container_runtime(
    runtime: ContainerRuntime,
) -> dustterm_application::workspace::WorkspaceContainerRuntime {
    match runtime {
        ContainerRuntime::Docker => {
            dustterm_application::workspace::WorkspaceContainerRuntime::Docker
        }
        ContainerRuntime::Podman => {
            dustterm_application::workspace::WorkspaceContainerRuntime::Podman
        }
    }
}

fn runtime_container_target_matches(requested: &ContainerTarget, target: &SessionTarget) -> bool {
    matches!(target, SessionTarget::Container(target)
        if target.host_id == requested.host_id
            && target.runtime == requested.runtime
            && target.container_id == requested.container_id)
}

fn handle_pinned_container_selection(
    root: &mut RootView,
    stable_id: &str,
    cx: &mut Context<RootView>,
) {
    let Some(mut snapshot) = root
        .workspace_controller
        .as_ref()
        .map(|controller| controller.snapshot().clone())
    else {
        return;
    };
    if select_pinned_container_snapshot(&mut snapshot, stable_id) {
        synchronize_sidebar_snapshot(root, snapshot, cx);
    }
}

fn handle_pinned_container_removal(
    root: &mut RootView,
    stable_id: &str,
    cx: &mut Context<RootView>,
) {
    let Some(mut snapshot) = root
        .workspace_controller
        .as_ref()
        .map(|controller| controller.snapshot().clone())
    else {
        return;
    };
    if remove_pinned_container_snapshot(&mut snapshot, stable_id) {
        synchronize_sidebar_snapshot(root, snapshot, cx);
    }
}

fn open_pinned_container(
    root: &mut RootView,
    stable_id: &str,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let Some(mut snapshot) = root
        .workspace_controller
        .as_ref()
        .map(|controller| controller.snapshot().clone())
    else {
        return;
    };
    let Some(container) = snapshot
        .pinned_containers
        .iter()
        .find(|container| container.stable_id() == stable_id)
        .cloned()
    else {
        root.refresh_workspace_views(cx);
        return;
    };
    let Some(host_id) = container.target.host_id.clone() else {
        root.status = Some(crate::locale::text(
            "This pinned container has no SSH host target and cannot be opened.",
        ));
        cx.notify();
        return;
    };
    let existing = existing_container_session_target(root, &container.target);
    if matches!(&existing, ExistingContainerSessionTarget::Missing) {
    }
    let Some(navigation) = root.host_navigation.as_ref() else {
        root.status = Some(crate::locale::text(
            "Host navigation is unavailable; the container terminal cannot be opened.",
        ));
        cx.notify();
        return;
    };
    if navigation.read(cx).ssh_host_group_id(&host_id).is_none() {
        root.status = Some(crate::locale::text(
            "The SSH host no longer exists or its protocol changed; the container terminal cannot be opened.",
        ));
        cx.notify();
        return;
    }
    if select_pinned_container_snapshot(&mut snapshot, stable_id) {
        synchronize_sidebar_snapshot(root, snapshot, cx);
    }

    match existing {
        ExistingContainerSessionTarget::Unique { tab_id, pane_id } => {
            activate_container_session_target(root, &tab_id, &pane_id, window, cx);
            return;
        }
        ExistingContainerSessionTarget::Multiple => {
            root.status = Some(crate::locale::text(
                "This container has multiple active sessions. Choose the intended tab and pane in the workspace.",
            ));
            cx.notify();
            return;
        }
        ExistingContainerSessionTarget::Missing => {}
    }
    root.create_terminal_for_target(
        TerminalTargetRequest::ExplicitHost {
            host_id: host_id.clone(),
            target: SessionTarget::Container(ContainerSessionTarget {
                host_id: Some(host_id),
                runtime: container.target.runtime,
                container_id: container.target.container_id,
                command: Vec::new(),
            }),
        },
        window,
        cx,
    );
}

/// Events that start a change of hosts or groups, for which no other form may be open.
fn changes_host_list(event: &HostNavigationEvent) -> bool {
    matches!(
        event,
        HostNavigationEvent::CreateHostRequested { .. }
            | HostNavigationEvent::EditHostRequested { .. }
            | HostNavigationEvent::CopyHostRequested { .. }
            | HostNavigationEvent::CopyHostAsSshRequested { .. }
            | HostNavigationEvent::DeleteHostRequested { .. }
            | HostNavigationEvent::CreateLocalProfileRequested { .. }
            | HostNavigationEvent::EditLocalProfileRequested { .. }
            | HostNavigationEvent::CopyLocalProfileRequested { .. }
            | HostNavigationEvent::DeleteLocalProfileRequested { .. }
            | HostNavigationEvent::DeleteGroupRequested { .. }
    )
}

/// Closes an unchanged group form, or brings one with changes back into view.
///
/// Returns false when the user has to save or cancel that form first.
fn settle_group_editor(
    root: &mut RootView,
    opens_group_editor: bool,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    let Some(panel) = root.connections_panel.clone() else {
        return true;
    };
    match panel.update(cx, |panel, cx| panel.settle_group_editor(window, cx)) {
        GroupEditorSettlement::NotOpen => true,
        GroupEditorSettlement::Closed => {
            if opens_group_editor {
                // The new form takes the same place and later returns to the same page.
                if let Some(page) = root.group_rename_return_surface.take() {
                    root.center_panel = page;
                }
            } else {
                finish_group_rename_return(root, window, cx);
            }
            true
        }
        GroupEditorSettlement::Unsaved => {
            let return_panel = root
                .group_rename_return_surface
                .unwrap_or(root.center_panel);
            if root.center_panel != CenterPanel::Connections {
                root.set_center_panel(CenterPanel::Connections, window, cx);
                root.group_rename_return_surface = Some(return_panel);
            }
            panel.update(cx, |panel, cx| panel.focus_group_name_input(window, cx));
            root.status = Some(crate::locale::text(
                "A group editor is already open. Save or cancel it first.",
            ));
            cx.notify();
            false
        }
    }
}

pub(super) fn handle_host_navigation_event(
    root: &mut RootView,
    event: &HostNavigationEvent,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    root.pending_sidebar_container = None;
    match event {
        HostNavigationEvent::PinnedContainerDetailsRequested { stable_id } => {
            super::sidebar_containers::open_pinned_details(root, stable_id, window, cx);
            return;
        }
        HostNavigationEvent::PinnedContainerFilesRequested { stable_id } => {
            super::sidebar_containers::open_pinned_files(root, stable_id, window, cx);
            return;
        }
        HostNavigationEvent::PinnedContainerSelected { stable_id } => {
            handle_pinned_container_selection(root, stable_id, cx);
            return;
        }
        HostNavigationEvent::PinnedContainerOpenRequested { stable_id } => {
            open_pinned_container(root, stable_id, window, cx);
            return;
        }
        HostNavigationEvent::PinnedContainerRemoveRequested { stable_id } => {
            handle_pinned_container_removal(root, stable_id, cx);
            return;
        }
        _ => {}
    }
    let opens_group_editor = matches!(
        event,
        HostNavigationEvent::CreateGroupRequested
            | HostNavigationEvent::RenameGroupRequested { .. }
    );
    if (opens_group_editor || changes_host_list(event))
        && !settle_group_editor(root, opens_group_editor, window, cx)
    {
        return;
    }
    let group_editor_return_panel = if opens_group_editor {
        Some(
            root.group_rename_return_surface
                .unwrap_or(root.center_panel),
        )
    } else {
        root.group_rename_return_surface = None;
        None
    };
    if group_editor_return_panel.is_some() && root.group_rename_return_surface.is_some() {
        return;
    }
    match event {
        HostNavigationEvent::OpenSftpWorkbenchRequested => {
            root.open_shared_sftp_workbench(window, cx);
            return;
        }
        HostNavigationEvent::LocalProfileConnectRequested {
            profile_id,
            new_tab,
        } => {
            let is_host = |_: &PaneId, target: &WorkspaceTargetRef| matches!(target, WorkspaceTargetRef::Local { profile_id: Some(open) } if open == profile_id);
            if !new_tab && reuses_host_tab(root) && show_open_host_tab(root, is_host, window, cx) {
                return;
            }
            root.create_terminal_for_target(
                local_profile_target_request(profile_id),
                window,
                cx,
            );
            return;
        }
        HostNavigationEvent::LocalProfileSelected { .. } => {
            root.selected_host_id = None;
            root.refresh_operations_panel_targets(cx);
            cx.notify();
            return;
        }
        HostNavigationEvent::HostSelected { host_id } => {
            root.selected_host_id = Some(host_id.clone());
            root.refresh_operations_panel_targets(cx);
            cx.notify();
            return;
        }
        HostNavigationEvent::SerialPortSpeedChosen { port, speed } => {
            root.choose_serial_port_speed(port, *speed, cx);
            return;
        }
        HostNavigationEvent::OrderChanged { ids } => {
            root.preferences_panel.update(cx, |panel, cx| {
                panel.place_in_host_list(ids.clone(), cx);
            });
            return;
        }
        HostNavigationEvent::DeviceGroupPinRequested {
            serial_ports,
            pinned,
        } => {
            root.preferences_panel.update(cx, |panel, cx| {
                panel.set_device_group_pinned(*serial_ports, *pinned, cx);
            });
            return;
        }
        HostNavigationEvent::ConnectRequested { host_id, new_tab } => {
            // A port can be opened only once, so its terminal is always shown, whether it was
            // opened from the connected ports or from a saved host.
            let port = root
                .host_navigation
                .as_ref()
                .and_then(|navigation| navigation.read(cx).serial_device(host_id))
                .map(|device| serial_port_key(&device.to_string_lossy()));
            if let Some(port) = port {
                let panes = serial_panes(root, cx)
                    .into_iter()
                    .filter(|(_, open)| *open == port)
                    .map(|(pane_id, _)| pane_id)
                    .collect::<HashSet<_>>();
                if show_open_host_tab(root, |pane_id, _| panes.contains(pane_id), window, cx) {
                    return;
                }
            } else {
                let is_host = |_: &PaneId, target: &WorkspaceTargetRef| match target {
                    WorkspaceTargetRef::Ssh { host_id: open }
                    | WorkspaceTargetRef::Telnet { host_id: open } => open == host_id,
                    _ => false,
                };
                if !new_tab
                    && reuses_host_tab(root)
                    && show_open_host_tab(root, is_host, window, cx)
                {
                    return;
                }
            }
        }
        HostNavigationEvent::OpenSftpRequested { .. } => {}
        HostNavigationEvent::CreateSftpTransferTabRequested { .. } => {}
        HostNavigationEvent::EditHostRequested { .. }
        | HostNavigationEvent::CopyHostRequested { .. }
        | HostNavigationEvent::CopyHostAsSshRequested { .. }
        | HostNavigationEvent::CreateHostRequested { .. }
        | HostNavigationEvent::CreateLocalProfileRequested { .. }
        | HostNavigationEvent::EditLocalProfileRequested { .. }
        | HostNavigationEvent::CopyLocalProfileRequested { .. } => {
            if root.connections_panel.is_some() && !root.prepare_connection_editor_modal(window, cx)
            {
                return;
            }
        }
        HostNavigationEvent::DeleteHostRequested { .. }
        | HostNavigationEvent::DeleteLocalProfileRequested { .. }
        | HostNavigationEvent::DeleteGroupRequested { .. } => {
        }
        HostNavigationEvent::ImportSshConfigRequested => {
            if root.connections_modal_is_active()
                || root.connection_prompt_modal_open
                || root.root_confirmation_owner.is_some()
                || root.snippet_editor_modal_open
                || window.has_active_dialog(cx)
            {
                return;
            }
            let Some(panel) = root.connections_panel.clone() else {
                root.status = Some(crate::locale::text(
                    "Host connection services are unavailable.",
                ));
                cx.notify();
                return;
            };
            if !panel.read(cx).can_open_ssh_config_import() {
                panel.update(cx, |panel, cx| panel.open_ssh_config_import(window, cx));
                return;
            }
            if root.compact_host_drawer_open {
                root.close_compact_drawer(window, cx);
            }
            panel.update(cx, |panel, cx| panel.open_ssh_config_import(window, cx));
            return;
        }
        HostNavigationEvent::CreateGroupRequested
        | HostNavigationEvent::RenameGroupRequested { .. } => {
            root.set_center_panel(CenterPanel::Connections, window, cx);
        }
        HostNavigationEvent::PinnedContainerSelected { .. }
        | HostNavigationEvent::PinnedContainerOpenRequested { .. }
        | HostNavigationEvent::PinnedContainerRemoveRequested { .. }
        | HostNavigationEvent::PinnedContainerDetailsRequested { .. }
        | HostNavigationEvent::PinnedContainerFilesRequested { .. } => {}
    }

    let Some(panel) = root.connections_panel.clone() else {
        root.status = Some(crate::locale::text(
            "Host connection services are unavailable.",
        ));
        if let Some(return_panel) = group_editor_return_panel
            && root.center_panel != return_panel
        {
            root.set_center_panel(return_panel, window, cx);
        }
        cx.notify();
        return;
    };

    let mut group_editor_started = false;
    let mut group_editor_failed = false;
    panel.update(cx, |panel, cx| match event {
        HostNavigationEvent::OpenSftpWorkbenchRequested
        | HostNavigationEvent::SerialPortSpeedChosen { .. }
        | HostNavigationEvent::DeviceGroupPinRequested { .. }
        | HostNavigationEvent::OrderChanged { .. }
        | HostNavigationEvent::HostSelected { .. }
        | HostNavigationEvent::LocalProfileSelected { .. }
        | HostNavigationEvent::LocalProfileConnectRequested { .. }
        | HostNavigationEvent::PinnedContainerSelected { .. }
        | HostNavigationEvent::PinnedContainerOpenRequested { .. }
        | HostNavigationEvent::PinnedContainerRemoveRequested { .. }
        | HostNavigationEvent::PinnedContainerDetailsRequested { .. }
        | HostNavigationEvent::PinnedContainerFilesRequested { .. } => {}
        HostNavigationEvent::ConnectRequested { host_id, .. } => {
            panel.request_connect_host(host_id, cx)
        }
        HostNavigationEvent::OpenSftpRequested { host_id } => {
            panel.request_open_sftp_host(host_id, cx)
        }
        HostNavigationEvent::CreateSftpTransferTabRequested { host_id } => {
            panel.request_create_sftp_transfer_tab_host(host_id, cx)
        }
        HostNavigationEvent::EditHostRequested { host_id } => {
            panel.edit_saved_host(host_id, window, cx)
        }
        HostNavigationEvent::CopyHostRequested { host_id } => {
            panel.duplicate_saved_host(host_id, window, cx)
        }
        HostNavigationEvent::CopyHostAsSshRequested { host_id } => {
            panel.duplicate_saved_host_as_ssh(host_id, window, cx)
        }
        HostNavigationEvent::DeleteHostRequested { host_id } => {
            panel.request_delete_host(host_id, cx)
        }
        HostNavigationEvent::CreateHostRequested {
            group_id,
            group_explicit,
        } => {
            if *group_explicit {
                panel.begin_create_host_in_group(group_id.as_deref(), window, cx)
            } else {
                panel.begin_create_host(window, cx)
            }
        }
        HostNavigationEvent::CreateLocalProfileRequested { group_id } => {
            panel.begin_create_local_host(group_id.clone(), window, cx)
        }
        HostNavigationEvent::EditLocalProfileRequested { profile_id } => {
            panel.begin_edit_local_host(profile_id.clone(), window, cx)
        }
        HostNavigationEvent::CopyLocalProfileRequested { profile_id } => {
            panel.begin_duplicate_local_host(profile_id.clone(), window, cx)
        }
        HostNavigationEvent::DeleteLocalProfileRequested { profile_id } => {
            panel.request_delete_local_host(profile_id.clone(), window, cx)
        }
        HostNavigationEvent::CreateGroupRequested => {
            group_editor_started = panel.begin_create_group(window, cx);
            group_editor_failed = !group_editor_started;
        }
        HostNavigationEvent::RenameGroupRequested { group_id } => {
            group_editor_started = panel.begin_rename_group(group_id, window, cx);
            group_editor_failed = !group_editor_started;
        }
        HostNavigationEvent::DeleteGroupRequested { group_id } => {
            panel.request_delete_group(group_id, cx)
        }
        HostNavigationEvent::ImportSshConfigRequested => {}
    });
    if let Some(return_panel) = group_editor_return_panel {
        if group_editor_started {
            root.group_rename_return_surface = Some(return_panel);
            if root.compact_host_drawer_open {
                root.close_compact_drawer(window, cx);
                panel.update(cx, |panel, cx| panel.focus_group_name_input(window, cx));
            }
        } else if root.center_panel != return_panel {
            root.set_center_panel(return_panel, window, cx);
        }
    }
    if group_editor_failed {
        root.status = Some(crate::locale::text(
            "The group editor could not be opened. Check recovery mode and finish pending edits or deletions before retrying.",
        ));
        cx.notify();
    }
}

/// Shows the open tab of a host. Of several tabs the visible one wins, then the leftmost.
fn show_open_host_tab(
    root: &mut RootView,
    is_host: impl Fn(&PaneId, &WorkspaceTargetRef) -> bool,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    let candidates = root
        .workspace_runtime
        .panes()
        .filter(|(pane_id, pane)| {
            matches!(
                session_status_for_phase(pane.phase),
                Some(HostSessionStatus::Ready | HostSessionStatus::Opening)
            ) && pane
                .persisted
                .target
                .as_ref()
                .is_some_and(|target| is_host(pane_id, target))
        })
        .map(|(pane_id, pane)| (pane.tab_id.clone(), pane_id.clone()))
        .collect::<Vec<_>>();
    let tab_order = root
        .workspace_controller
        .as_ref()
        .map(|controller| {
            let tabs = &controller.snapshot().terminal_tabs;
            tabs.iter().map(|tab| tab.id().clone()).collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let visible = root.visible_workspace_tab_id();
    let Some((tab_id, pane_id)) = candidates.into_iter().min_by_key(|(tab_id, _)| {
        (
            Some(tab_id) != visible.as_ref(),
            tab_order.iter().position(|id| id == tab_id).unwrap_or(usize::MAX),
        )
    }) else {
        return false;
    };
    root.activate_workspace_tab(&tab_id, window, cx);
    root.focus_workspace_pane(tab_id.clone(), pane_id.clone(), window, cx);
    if root.pane_session_disconnected(&pane_id)
        && let Some(action) = root.session_action_projection(&pane_id)
        && !action.busy
    {
        root.reconnect_workspace_pane(tab_id, pane_id, action.binding, window, cx);
    }
    true
}

fn reuses_host_tab(root: &RootView) -> bool {
    root.settings_snapshot
        .as_ref()
        .is_some_and(|settings| settings.terminal.reuse_host_tab)
}

pub(super) fn reconcile_selected_host_with_catalog(
    root: &mut RootView,
    panel: &Entity<crate::features::connections::ConnectionsPanel>,
    cx: &mut Context<RootView>,
) -> bool {
    let selection_cleared = root
        .selected_host_id
        .as_ref()
        .is_some_and(|id| !panel.read(cx).contains_remote_host(id));
    if selection_cleared {
        root.selected_host_id = None;
        root.refresh_operations_panel_targets(cx);
    }
    selection_cleared
}

pub(super) fn local_profile_target_request(profile_id: &str) -> TerminalTargetRequest {
    TerminalTargetRequest::ProfileLocal {
        profile_id: profile_id.to_owned(),
    }
}

fn select_existing_container_session_target(
    candidates: Vec<(TabId, PaneId)>,
) -> ExistingContainerSessionTarget {
    match candidates.as_slice() {
        [] => ExistingContainerSessionTarget::Missing,
        [(tab_id, pane_id)] => ExistingContainerSessionTarget::Unique {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        },
        _ => ExistingContainerSessionTarget::Multiple,
    }
}

fn activate_container_session_target(
    root: &mut RootView,
    tab_id: &TabId,
    pane_id: &PaneId,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    root.activate_workspace_tab(tab_id, window, cx);
    root.focus_workspace_pane(tab_id.clone(), pane_id.clone(), window, cx);
}

#[derive(Debug, Eq, PartialEq)]
enum ExistingContainerSessionTarget {
    Missing,
    Unique { tab_id: TabId, pane_id: PaneId },
    Multiple,
}

pub(super) fn refresh_host_session_projection(root: &mut RootView, cx: &mut Context<RootView>) {
    let Some(navigation) = root.host_navigation.clone() else {
        return;
    };

    let projection = root
        .workspace_runtime
        .panes()
        .filter_map(|(_, pane)| {
            let (host_id, protocol) = persisted_remote_host(&pane.persisted.target)?;
            if pane
                .persisted
                .remote_host_id
                .as_ref()
                .is_some_and(|persisted_id| persisted_id != &host_id)
            {
                return None;
            }
            if let Some(target) = pane.target.as_ref() {
                if !runtime_target_matches(&host_id, protocol, target) {
                    return None;
                }
            } else if pane.phase == RuntimePanePhase::Ready {
                return None;
            }

            Some(HostSessionProjection {
                host_id,
                status: session_status_for_phase(pane.phase)?,
            })
        })
        .collect();
    let mut open = open_tab_rows(root);
    let mut connected_ports = HashSet::new();
    for (pane_id, port) in serial_panes(root, cx) {
        if root.pane_connected(&pane_id) == Some(true) {
            connected_ports.insert(port.clone());
        }
        open.insert(port);
    }
    navigation.update(cx, |navigation, cx| {
        navigation.set_session_projection(projection, cx);
        navigation.set_open_tabs(open, connected_ports, cx);
    });
}

/// Panes with a serial port and the key of that port.
fn serial_panes(root: &RootView, cx: &gpui_kit::App) -> Vec<(PaneId, String)> {
    root.workspace_runtime
        .panes()
        .filter(|(_, pane)| pane.phase != RuntimePanePhase::Closing)
        .filter_map(|(pane_id, pane)| {
            let device = match (pane.target.as_ref(), pane.persisted.target.as_ref()?) {
                (Some(SessionTarget::Serial(target)), _) => target.device.clone(),
                (_, WorkspaceTargetRef::Serial { host_id }) => {
                    root.host_navigation.as_ref()?.read(cx).serial_device(host_id)?
                }
                _ => return None,
            };
            Some((pane_id.clone(), serial_port_key(&device.to_string_lossy())))
        })
        .collect()
}

/// Rows of the host list with an open tab, also when its session has ended.
fn open_tab_rows(root: &RootView) -> HashSet<String> {
    let Some(controller) = root.workspace_controller.as_ref() else {
        return HashSet::new();
    };
    let panes = root
        .workspace_runtime
        .panes()
        .filter(|(_, pane)| pane.phase != RuntimePanePhase::Closing)
        .filter_map(|(_, pane)| host_list_row(pane.persisted.target.as_ref()?));
    let files = controller
        .snapshot()
        .terminal_tabs
        .iter()
        .flat_map(|tab| match tab {
            WorkspaceSessionTab::SftpTransfer {
                left_host_id,
                right_host_id,
                ..
            } => [left_host_id, right_host_id]
                .into_iter()
                .flatten()
                .map(|id| id.as_str().to_owned())
                .collect::<Vec<_>>(),
            WorkspaceSessionTab::FileWorkspace { target, .. }
            | WorkspaceSessionTab::WorkspaceFile { target, .. } => {
                host_list_row(target).into_iter().collect()
            }
            _ => Vec::new(),
        });
    panes.chain(files).collect()
}

fn host_list_row(target: &WorkspaceTargetRef) -> Option<String> {
    match target {
        WorkspaceTargetRef::Local { profile_id } => profile_id.clone(),
        WorkspaceTargetRef::Ssh { host_id }
        | WorkspaceTargetRef::Telnet { host_id }
        | WorkspaceTargetRef::Serial { host_id } => Some(host_id.as_str().to_owned()),
        WorkspaceTargetRef::DockerContainer {
            host_id,
            container_id,
            runtime,
            ..
        } => Some(pinned_container_id(*runtime, Some(host_id), container_id)),
        WorkspaceTargetRef::Unavailable { .. } => None,
    }
}

fn persisted_remote_host(target: &Option<WorkspaceTargetRef>) -> Option<(HostId, RemoteProtocol)> {
    match target.as_ref()? {
        WorkspaceTargetRef::Ssh { host_id } => Some((host_id.clone(), RemoteProtocol::Ssh)),
        WorkspaceTargetRef::Telnet { host_id } => Some((host_id.clone(), RemoteProtocol::Telnet)),
        WorkspaceTargetRef::Serial { host_id } => Some((host_id.clone(), RemoteProtocol::Serial)),
        WorkspaceTargetRef::Local { .. }
        | WorkspaceTargetRef::DockerContainer { .. }
        | WorkspaceTargetRef::Unavailable { .. } => None,
    }
}

fn runtime_target_matches(
    host_id: &HostId,
    protocol: RemoteProtocol,
    target: &SessionTarget,
) -> bool {
    match (protocol, target) {
        (RemoteProtocol::Ssh, SessionTarget::Ssh(target)) => &target.host_id == host_id,
        (RemoteProtocol::Telnet, SessionTarget::Telnet(_)) => true,
        (RemoteProtocol::Serial, SessionTarget::Serial(_)) => true,
        _ => false,
    }
}

fn session_status_for_phase(phase: RuntimePanePhase) -> Option<HostSessionStatus> {
    match phase {
        RuntimePanePhase::RestorePending => Some(HostSessionStatus::Opening),
        RuntimePanePhase::Ready => Some(HostSessionStatus::Ready),
        RuntimePanePhase::RestoreFailed | RuntimePanePhase::CloseFailed => {
            Some(HostSessionStatus::Failed)
        }
        RuntimePanePhase::Closing => None,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_connections.rs"]
mod tests;
