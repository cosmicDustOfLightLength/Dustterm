//! Navigation inside a file workspace.

use super::*;
use crate::features::workspace_tabs::WorkspaceTabEvent;

impl RootView {
    pub(in crate::root) fn open_file_in_host_workspace(
        &mut self,
        endpoint: FileEndpoint,
        lease: Option<ExternalTargetLease>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_file_in_host_workspace_with_browser_context(
            endpoint, lease, None, None, window, cx,
        )
    }

    pub(in crate::root) fn open_file_in_host_workspace_with_browser_context(
        &mut self,
        endpoint: FileEndpoint,
        lease: Option<ExternalTargetLease>,
        browser_context: Option<crate::features::files::FileBrowserContextSnapshot>,
        source_view_mode: Option<crate::features::files::FilesViewMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = super::super::super::workspace_file_navigation::file_navigation_descriptor(
            &endpoint,
            lease.as_ref(),
        )
        .and_then(|(document, transient)| {
            self.open_host_document_descriptor(document, endpoint.clone(), lease, transient, cx)
        });
        match result {
            Ok(id) => {
                if let Some(view_mode) = source_view_mode {
                    self.preferred_files_view_mode = view_mode;
                }
                self.workspace_files
                    .replace_right_browser_context(&id, &endpoint, browser_context);
                self.refresh_workspace_views(cx);
                self.activate_workspace_tab(&id, window, cx);
                if let Some(view_mode) = source_view_mode
                    && let Some(panel) = self.sftp_panel.clone()
                {
                    panel.update(cx, |panel, cx| {
                        panel.set_file_view_mode(view_mode, cx);
                    });
                }
                self.persist_workspace_snapshot(cx);
                true
            }
            Err(error) => {
                self.status = Some(crate::locale::static_text(error.public_message()).into());
                cx.notify();
                false
            }
        }
    }

    pub(in crate::root) fn open_host_document_descriptor(
        &mut self,
        document: WorkspaceSessionTab,
        endpoint: FileEndpoint,
        lease: Option<ExternalTargetLease>,
        transient: bool,
        cx: &mut Context<Self>,
    ) -> AppResult<TabId> {
        let editor = self
            .file_editor_workspace
            .clone()
            .ok_or_else(|| AppError::conflict("The file editing service is not configured"))?;
        let WorkspaceSessionTab::WorkspaceFile {
            id: document_id,
            title: document_title,
            machine_id,
            target,
            path,
            root_path,
            access,
            source,
            ..
        } = document
        else {
            return Err(AppError::invalid("The file host accepts only an explicit document description"));
        };
        if access == WorkspaceFileAccess::Readonly {
            editor.update(cx, |workspace, cx| {
                workspace.workspace_file_readonly_before_restriction(&endpoint, cx)
            })?;
        }
        let owner = self.workspace_files.host_workspace_for_endpoint(&endpoint);
        let mut tab = if let Some(owner) = &owner {
            self.workspace_files
                .tabs
                .get(owner)
                .map(|runtime| runtime.tab.clone())
                .ok_or_else(|| AppError::conflict("The file host is closed"))?
        } else {
            let directory = crate::features::files::parent_endpoint(&endpoint)
                .ok_or_else(|| AppError::invalid("The file's parent directory could not be determined"))?;
            let directory_id = TabId::new();
            let name = match &endpoint {
                FileEndpoint::Local { .. } => crate::locale::text("Local").to_string(),
                FileEndpoint::Remote { host_id, .. } => self
                    .host_navigation
                    .as_ref()
                    .and_then(|navigation| navigation.read(cx).display_name_for(host_id))
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| host_id.as_str().to_owned()),
                FileEndpoint::Container { container_id, .. } => container_id.clone(),
            };
            WorkspaceSessionTab::FileWorkspace {
                id: TabId::new(),
                tab_group_id: None,
                title: format!("{} · {}", name, crate::locale::text("Files")),
                machine_id,
                target,
                state: FileWorkspaceState {
                    items: vec![FileWorkspaceItem::Directory {
                        id: directory_id.clone(),
                        path: endpoint_path(&directory)?,
                    }],
                    active_item_id: Some(directory_id),
                    source_tab_ids: Vec::new(),
                },
            }
        };
        let owner_id = tab.id().clone();
        let anchor = self
            .workspace_files
            .host_workspace_anchor(&owner_id)
            .unwrap_or_else(|| endpoint.clone());
        let WorkspaceSessionTab::FileWorkspace { state, .. } = &mut tab else {
            return Err(AppError::conflict("The file host type changed"));
        };
        let existing = state.items.iter().position(|item| {
            matches!(item, FileWorkspaceItem::Document { path, .. }
            if endpoint_at_path(&anchor, path).is_ok_and(|value| value == endpoint))
        });
        if let Some(index) = existing {
            if access == WorkspaceFileAccess::Readonly
                && let FileWorkspaceItem::Document { access, .. } = &mut state.items[index]
            {
                *access = WorkspaceFileAccess::Readonly;
            }
            state.active_item_id = Some(state.items[index].id().clone());
        } else {
            state.items.push(FileWorkspaceItem::Document {
                id: document_id.clone(),
                title: document_title,
                path,
                root_path,
                access,
                source,
            });
            state.active_item_id = Some(document_id);
        }
        let mut snapshot = self
            .workspace_controller
            .as_ref()
            .ok_or_else(|| AppError::conflict("The workspace is not ready"))?
            .snapshot()
            .clone();
        if let Some(current) = snapshot
            .terminal_tabs
            .iter_mut()
            .find(|entry| entry.id() == &owner_id)
        {
            *current = tab.clone();
        } else {
            snapshot.terminal_tabs.push(tab.clone());
        }
        if let WorkspaceSessionTab::FileWorkspace { machine_id, .. } = &tab {
            snapshot.selected_machine_id = Some(machine_id.clone());
        }
        snapshot.active_tab_id = Some(owner_id.clone());
        snapshot.focused_pane_id = None;
        self.workspace_controller
            .as_mut()
            .ok_or_else(|| AppError::conflict("The workspace is no longer valid"))?
            .synchronize_snapshot(snapshot)?;
        self.workspace_files
            .install_host_descriptor(tab, Some(anchor), lease, transient);
        if let Some(runtime) = self.workspace_files.tabs.get_mut(&owner_id) {
            runtime.status = WorkspaceFileRestoreState::Pending;
        }
        Ok(owner_id)
    }

    pub(in crate::root) fn activate_registered_host_document(
        &mut self,
        endpoint: &FileEndpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(owner) = self.workspace_files.host_workspace_for_endpoint(endpoint) else {
            return false;
        };
        let item = self.workspace_files.tabs.get(&owner).and_then(|runtime| {
            let WorkspaceSessionTab::FileWorkspace { state, .. } = &runtime.tab else {
                return None;
            };
            state.items.iter().find_map(|item| {
                (self
                    .workspace_files
                    .host_document_endpoint(&owner, item.id())
                    .as_ref()
                    == Some(endpoint))
                .then(|| item.id().clone())
            })
        });
        let Some(item) = item else { return false };
        self.activate_host_file_item(&owner, &item, window, cx);
        true
    }

    pub(in crate::root) fn activate_host_file_item(
        &mut self,
        owner: &TabId,
        item_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.update_host_file_state(owner, |state| {
            if !state.items.iter().any(|item| item.id() == item_id) {
                return Err(AppError::not_found("The file workspace tab is closed"));
            }
            state.active_item_id = Some(item_id.clone());
            Ok(())
        });
        if let Err(error) = result {
            self.status = Some(crate::locale::static_text(error.public_message()).into());
            cx.notify();
            return;
        }
        if self.handle_workspace_tab_event(&WorkspaceTabEvent::Activate(owner.clone()), window, cx)
        {
            self.activate_workspace_tab(owner, window, cx);
        }
        self.persist_workspace_snapshot(cx);
    }

    pub(super) fn update_host_file_state(
        &mut self,
        owner: &TabId,
        update: impl FnOnce(&mut FileWorkspaceState) -> AppResult<()>,
    ) -> AppResult<()> {
        let controller = self
            .workspace_controller
            .as_mut()
            .ok_or_else(|| AppError::conflict("The workspace is not ready"))?;
        let mut snapshot = controller.snapshot().clone();
        let tab = snapshot
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == owner)
            .ok_or_else(|| AppError::not_found("The file workspace is closed"))?;
        let WorkspaceSessionTab::FileWorkspace { state, .. } = tab else {
            return Err(AppError::conflict("The workspace type changed"));
        };
        update(state)?;
        let updated = tab.clone();
        controller.synchronize_snapshot(snapshot)?;
        self.workspace_files
            .install_host_descriptor(updated, None, None, false);
        Ok(())
    }
}
