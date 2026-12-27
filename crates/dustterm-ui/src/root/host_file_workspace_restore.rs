//! Restores a file workspace; files are read in the background.

use super::*;

impl RootView {
    pub(in crate::root) fn ensure_host_file_workspace(
        &mut self,
        id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(runtime) = self.workspace_files.tabs.get(id) else {
            return;
        };
        let WorkspaceSessionTab::FileWorkspace {
            target,
            state,
            machine_id,
            ..
        } = runtime.tab.clone()
        else {
            return;
        };
        let Some(anchor) = self.workspace_files.host_workspace_anchor(id) else {
            self.finish_workspace_file_restore(
                id,
                Err(WorkspaceRestoreFailure::ResourceFailure),
                "The file workspace target could not be restored; the original data was kept.".into(),
                cx,
            );
            return;
        };
        let Some(editor) = self.file_editor_workspace.clone() else {
            self.finish_workspace_file_restore(
                id,
                Err(WorkspaceRestoreFailure::ResourceFailure),
                "The file editor service is unavailable.".into(),
                cx,
            );
            return;
        };
        let lease = runtime.external_target_lease.clone();
        let transient = runtime.transient;
        let active = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| controller.snapshot().active_tab_id.as_ref() == Some(id));
        for item in &state.items {
            let FileWorkspaceItem::Document {
                id: item_id,
                title,
                path,
                root_path,
                access,
                source,
            } = item
            else {
                continue;
            };
            let endpoint = match self
                .workspace_files
                .host_document_endpoint(id, item_id)
                .ok_or_else(|| AppError::invalid("The document source or path does not match the file workspace target"))
            {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    self.finish_workspace_file_restore(
                        id,
                        Err(WorkspaceRestoreFailure::ResourceFailure),
                        crate::locale::static_text(error.public_message()).into(),
                        cx,
                    );
                    return;
                }
            };
            let readonly = self
                .workspace_files
                .workspace_file_requires_readonly(&endpoint)
                || *access == WorkspaceFileAccess::Readonly;
            let result = editor.update(cx, |workspace, cx| {
                workspace.open_workspace_file(
                    endpoint.clone(),
                    title.clone(),
                    readonly,
                    active && state.active_item_id.as_ref() == Some(item_id),
                    cx,
                )
            });
            if let Err(error) = result {
                self.finish_workspace_file_restore(
                    id,
                    Err(WorkspaceRestoreFailure::ResourceFailure),
                    crate::locale::static_text(error.public_message()).into(),
                    cx,
                );
                return;
            }
            self.workspace_files.documents.insert(
                (id.clone(), item_id.clone()),
                WorkspaceFileTabRuntime {
                    tab: WorkspaceSessionTab::WorkspaceFile {
                        id: item_id.clone(),
                        tab_group_id: None,
                        title: title.clone(),
                        machine_id: machine_id.clone(),
                        target: target.clone(),
                        path: path.clone(),
                        root_path: root_path.clone(),
                        access: *access,
                        source: *source,
                    },
                    status: WorkspaceFileRestoreState::Ready,
                    endpoint: Some(endpoint),
                    files_pane: None,
                    files_subscriptions: None,
                    external_target_lease: lease.clone(),
                    transient,
                    pending_transfer_endpoints: None,
                },
            );
        }
        self.finish_workspace_file_restore(id, Ok(Some(anchor)), SharedString::default(), cx);
        if active {
            self.activate_host_file_workspace(id, window, cx);
        }
    }

    fn ensure_host_directory(
        &mut self,
        owner: &TabId,
        item: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AppResult<()> {
        let key = (owner.clone(), item.clone());
        if self.workspace_files.directories.contains_key(&key) {
            return Ok(());
        }
        let (path, lease, origins) = {
            let runtime = self
                .workspace_files
                .tabs
                .get(owner)
                .ok_or_else(|| AppError::not_found("The file workspace is closed"))?;
            let WorkspaceSessionTab::FileWorkspace { state, .. } = &runtime.tab else {
                return Err(AppError::conflict("The file workspace type changed"));
            };
            let FileWorkspaceItem::Directory { path, .. } = state
                .items
                .iter()
                .find(|entry| entry.id() == item)
                .ok_or_else(|| AppError::not_found("The directory tab is closed"))?
            else {
                return Err(AppError::invalid("The current tab is not a directory"));
            };
            (
                path.clone(),
                runtime.external_target_lease.clone(),
                workspace_origins(owner, state),
            )
        };
        let endpoint = endpoint_at_path(
            &self
                .workspace_files
                .host_workspace_anchor(owner)
                .ok_or_else(|| AppError::conflict("The directory target is no longer valid"))?,
            &path,
        )?;
        let files = self
            .services
            .files
            .clone()
            .ok_or_else(|| AppError::conflict("The file service is not configured"))?;
        let transfers = self
            .services
            .transfers
            .clone()
            .ok_or_else(|| AppError::conflict("The transfer service is not configured"))?;
        let executor = self.services.executor.clone();
        let lookup = crate::features::files::FileTargetNameLookup::new(
            self.services.hosts.clone(),
            self.services.operations.clone(),
        );
        let pane = cx.new(|_| FilesPane::new(files, transfers, executor, lookup, endpoint.clone()));
        let density = super::super::super::preferences::current_interface_density(self);
        pane.update(cx, |pane, cx| {
            pane.set_interface_density(density, cx);
            pane.configure_file_workspace(endpoint, lease, origins, cx)
        })?;
        let subscriptions = Self::subscribe_files_pane_events(&pane, window, cx);
        self.workspace_files
            .directories
            .insert(key, (pane, subscriptions));
        Ok(())
    }

    pub(in crate::root) fn activate_host_file_workspace(
        &mut self,
        id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.workspace_files.restore_state(id),
            Some(WorkspaceFileRestoreState::Ready)
        ) {
            return;
        }
        let Some(WorkspaceFileTabRuntime {
            tab: WorkspaceSessionTab::FileWorkspace { state, .. },
            ..
        }) = self.workspace_files.tabs.get(id)
        else {
            return;
        };
        let Some(item) = state
            .active_item_id
            .as_ref()
            .and_then(|active| state.items.iter().find(|item| item.id() == active))
            .or_else(|| {
                state
                    .items
                    .iter()
                    .find(|item| matches!(item, FileWorkspaceItem::Directory { .. }))
            })
            .cloned()
        else {
            return;
        };
        if let Some(editor) = self.file_editor_workspace.clone() {
            editor.update(cx, |editor, cx| editor.set_embedded_navigation(true, cx));
        }
        if let FileWorkspaceItem::Directory { id: item_id, .. } = item {
            if let Some(editor) = self.file_editor_workspace.clone() {
                editor.update(cx, |editor, cx| editor.deactivate_document(cx));
            }
            if let Err(error) = self.ensure_host_directory(id, &item_id, window, cx) {
                self.status = Some(crate::locale::static_text(error.public_message()).into());
            }
        } else if let Some(endpoint) = self.workspace_files.host_active_document(id)
            && let Some(editor) = self.file_editor_workspace.clone()
        {
            editor.update(cx, |editor, cx| {
                editor.activate_open_file(endpoint, cx);
            });
        }
        self.center_panel = CenterPanel::Editor;
        cx.notify();
    }
}
