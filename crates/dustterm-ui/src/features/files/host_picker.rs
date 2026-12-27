//! Host choice and connection events of the shared SFTP workspace.

use gpui_kit::{
    AppContext as _, Context, Entity, Subscription, Window,
    component::input::{InputEvent, InputState},
};
use dustterm_application::ApplicationTaskExecutor;
use dustterm_domain::{files::FileEndpoint, identity::HostId};
use tokio_util::sync::CancellationToken;

use crate::{
    features::host_picker::{HostPickerGroup, HostPickerListKeyboardState},
    locale,
};

use super::{FilesPane, FilesPaneEvent, SftpHostChoice, localized_error};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilePaneSide {
    Left,
    Right,
}

impl FilePaneSide {
    pub(crate) fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }

    pub(crate) fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Left),
            1 => Some(Self::Right),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SftpHostRequested {
    pub host_id: HostId,
    pub side: FilePaneSide,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CreateSftpHostRequested {
    pub side: FilePaneSide,
    pub generation: u64,
}

#[derive(Default)]
pub(super) struct HostPickerState {
    pub(super) enabled: bool,
    pub(super) expanded_side: Option<FilePaneSide>,
    pub(super) target_unselected: [bool; 2],
    pub(super) target_pending: [bool; 2],
    pub(super) target_errors: [Option<String>; 2],
    pub(super) host_tabs: super::host_tabs::HostTabs,
    pub(super) target_generations: [u64; 2],
    requested_hosts: [Option<HostId>; 2],
    pub(super) restored_targets: bool,
    pub(super) targets_initialized: bool,
    pub(super) last_emitted_endpoints: Option<(FileEndpoint, Option<FileEndpoint>)>,
    pub(super) hosts: Vec<SftpHostChoice>,
    pub(super) groups: Vec<HostPickerGroup>,
    pub(super) loaded: bool,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) query: [String; 2],
    pub(super) generation: u64,
    cancellation: Option<CancellationToken>,
    pub(super) search_inputs: [Option<Entity<InputState>>; 2],
    pub(super) keyboard_states: [Option<Entity<HostPickerListKeyboardState>>; 2],
    search_subscriptions: [Option<Subscription>; 2],
}

impl Drop for HostPickerState {
    fn drop(&mut self) {
        if let Some(cancellation) = self.cancellation.as_ref() {
            cancellation.cancel();
        }
    }
}

impl HostPickerState {
    pub(super) fn refresh_locale(&self, window: &mut Window, cx: &mut Context<FilesPane>) {
        for input in self.search_inputs.iter().flatten() {
            input.update(cx, |input, cx| {
                input.set_placeholder(crate::locale::text("Search hosts…"), window, cx)
            });
        }
    }
}

impl FilesPane {
    pub(crate) fn set_host_picker_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.host_picker.enabled == enabled {
            return;
        }
        self.host_picker.enabled = enabled;
        if enabled {
            if !self.host_picker.targets_initialized {
                self.host_picker.target_unselected = [
                    false,
                    !self.host_picker.restored_targets
                        && matches!(&self.panels[1].endpoint, FileEndpoint::Local { .. }),
                ];
                self.host_picker.targets_initialized = true;
            }
            self.initialize_host_tabs();
            if self.host_picker.target_unselected[1] && !self.host_picker.target_unselected[0] {
                self.active_side = 0;
            }
            self.host_picker.expanded_side = None;
            if self.host_picker.target_unselected[1] && self.initialized {
                self.invalidate_unselected_right_target();
            }
            self.reload_sftp_hosts(cx);
        } else {
            self.host_picker.expanded_side = None;
            for side in [FilePaneSide::Left, FilePaneSide::Right] {
                self.cancel_pending_host_selection(side, cx);
            }
            self.host_picker.query = [String::new(), String::new()];
            self.host_picker.groups.clear();
            self.host_picker.search_inputs = [None, None];
            self.host_picker.keyboard_states = [None, None];
            self.host_picker.search_subscriptions = [None, None];
            if let Some(cancellation) = self.host_picker.cancellation.take() {
                cancellation.cancel();
            }
            self.host_picker.generation = self.host_picker.generation.wrapping_add(1);
            self.host_picker.loading = false;
        }
        cx.notify();
    }

    pub(super) fn ensure_host_search_input(
        &mut self,
        side: FilePaneSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<InputState>> {
        if !self.host_picker.enabled {
            return None;
        }
        let index = side.index();
        if let Some(input) = self.host_picker.search_inputs[index].as_ref() {
            return Some(input.clone());
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text("Search hosts…"))
        });
        let subscription = cx.subscribe(&input, move |pane, input, event, cx| match event {
            InputEvent::Change => {
                pane.host_picker.query[index] = input.read(cx).value().to_string();
                if pane.host_picker.enabled {
                    pane.host_picker.expanded_side = Some(side);
                }
                cx.notify();
            }
            InputEvent::Focus
                if pane.host_picker.enabled && pane.host_picker.expanded_side != Some(side) =>
            {
                pane.host_picker.expanded_side = Some(side);
                pane.reload_sftp_hosts(cx);
                cx.notify();
            }
            _ => {}
        });
        self.host_picker.search_inputs[index] = Some(input.clone());
        self.host_picker.search_subscriptions[index] = Some(subscription);
        Some(input)
    }

    pub(super) fn ensure_host_keyboard_state(
        &mut self,
        side: FilePaneSide,
        cx: &mut Context<Self>,
    ) -> Entity<HostPickerListKeyboardState> {
        let index = side.index();
        if let Some(state) = self.host_picker.keyboard_states[index].as_ref() {
            return state.clone();
        }
        let state = cx.new(|_| HostPickerListKeyboardState::default());
        self.host_picker.keyboard_states[index] = Some(state.clone());
        state
    }

    pub(super) fn reload_sftp_hosts(&mut self, cx: &mut Context<Self>) {
        if !self.host_picker.enabled {
            return;
        }
        if let Some(cancellation) = self.host_picker.cancellation.take() {
            cancellation.cancel();
        }
        self.host_picker.generation = self.host_picker.generation.wrapping_add(1).max(1);
        let generation = self.host_picker.generation;
        let cancellation = CancellationToken::new();
        self.host_picker.cancellation = Some(cancellation.clone());
        self.host_picker.loading = true;
        self.host_picker.error = None;
        let lookup = self.target_name_lookup.clone();
        let executor: ApplicationTaskExecutor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |operation_cancellation| async move {
                    lookup.list_sftp_hosts(operation_cancellation).await
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |pane, cx| {
                    if !pane.host_picker.enabled || pane.host_picker.generation != generation {
                        return;
                    }
                    pane.host_picker.cancellation = None;
                    pane.host_picker.loading = false;
                    match result {
                        Ok(directory) => {
                            pane.host_picker.hosts = directory.hosts;
                            pane.host_picker.groups = directory
                                .groups
                                .into_iter()
                                .map(|group| HostPickerGroup {
                                    id: group.id,
                                    title: group.name.into(),
                                })
                                .collect();
                            pane.host_picker.loaded = true;
                            pane.host_picker.error = None;
                            pane.reconcile_host_tabs(cx);
                        }
                        Err(error) => pane.host_picker.error = Some(localized_error(&error)),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn set_host_picker_open(
        &mut self,
        side: FilePaneSide,
        open: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host_picker.enabled {
            return;
        }
        let next = if open {
            Some(side)
        } else if self.host_picker.expanded_side == Some(side) {
            None
        } else {
            return;
        };
        if self.host_picker.expanded_side == next {
            return;
        }
        self.host_picker.expanded_side = next;
        if open {
            self.reload_sftp_hosts(cx);
        }
        cx.notify();
    }

    pub(super) fn clear_host_search(
        &mut self,
        side: FilePaneSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = side.index();
        self.host_picker.query[index].clear();
        if let Some(input) = self.host_picker.search_inputs[index].as_ref().cloned() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub(super) fn request_sftp_host(
        &mut self,
        side: FilePaneSide,
        host_id: HostId,
        cx: &mut Context<Self>,
    ) {
        self.host_picker.expanded_side = None;
        let index = side.index();
        self.cancel_transfer_preparation_for_side(index, cx);
        self.cancel_pending_host_selection(side, cx);
        let generation = self.begin_host_selection(side);
        self.host_picker.requested_hosts[index] = Some(host_id.clone());
        cx.emit(SftpHostRequested {
            host_id,
            side,
            generation,
        });
        cx.notify();
    }

    pub(super) fn request_create_sftp_host(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        self.host_picker.expanded_side = None;
        self.cancel_transfer_preparation_for_side(side.index(), cx);
        self.cancel_pending_host_selection(side, cx);
        let generation = self.begin_host_selection(side);
        cx.emit(CreateSftpHostRequested { side, generation });
        cx.notify();
    }

    fn begin_host_selection(&mut self, side: FilePaneSide) -> u64 {
        let index = side.index();
        let generation = self.host_picker.target_generations[index]
            .wrapping_add(1)
            .max(1);
        self.host_picker.target_generations[index] = generation;
        self.host_picker.target_pending[index] = true;
        self.host_picker.requested_hosts[index] = None;
        self.host_picker.target_errors[index] = None;
        generation
    }

    pub(super) fn invalidate_host_selection(&mut self, side: FilePaneSide) {
        let index = side.index();
        self.host_picker.target_generations[index] = self.host_picker.target_generations[index]
            .wrapping_add(1)
            .max(1);
        self.host_picker.target_pending[index] = false;
        self.host_picker.requested_hosts[index] = None;
    }

    pub(super) fn cancel_pending_host_selection(
        &mut self,
        side: FilePaneSide,
        cx: &mut Context<Self>,
    ) {
        let index = side.index();
        let pending = self.host_picker.target_pending[index]
            .then_some(self.host_picker.target_generations[index]);
        self.invalidate_host_selection(side);
        if let Some(generation) = pending {
            cx.emit(FilesPaneEvent::CancelHostSelection { side, generation });
        }
    }

    pub(crate) fn host_selection_is_current(&self, side: FilePaneSide, generation: u64) -> bool {
        let index = side.index();
        self.host_picker.enabled
            && self.host_picker.target_pending[index]
            && self.host_picker.target_generations[index] == generation
    }

    pub(crate) fn complete_host_selection(
        &mut self,
        side: FilePaneSide,
        generation: u64,
        endpoint: FileEndpoint,
        initial_local_directory: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.host_selection_is_current(side, generation) {
            return false;
        }
        let index = side.index();
        let FileEndpoint::Remote { host_id, .. } = &endpoint else {
            self.fail_host_selection(
                side,
                generation,
                locale::text("The host returned an invalid file target.").to_string(),
                cx,
            );
            return false;
        };
        if self.host_picker.requested_hosts[index]
            .as_ref()
            .is_some_and(|expected| expected != host_id)
        {
            self.fail_host_selection(
                side,
                generation,
                locale::text("The connection did not match the selected host.").to_string(),
                cx,
            );
            return false;
        }
        let apply_local_start = side == FilePaneSide::Right
            && super::should_apply_shared_host_local_start(
                self.host_picker.enabled,
                self.host_picker.target_unselected[1],
                &self.panels[0].endpoint,
                self.panels[0].navigation_history.is_initial(),
                self.locked_left_host_id.is_some(),
            );
        if apply_local_start && let Some(path) = initial_local_directory {
            let local = FileEndpoint::Local { path: path.clone() };
            self.local_directories[0] = path;
            if self.panels[0].endpoint != local {
                self.invalidate_file_action_presentation(0);
                self.panels[0].endpoint = local.clone();
                self.panels[0].navigation_history.reset(local.clone());
                self.panels[0].listing = None;
                self.panels[0].selected = None;
                self.panels[0].selection.clear();
                self.panels[0].tree.cancel_pending_requests();
                self.load_panel_at(0, local, cx);
            }
        }
        self.host_picker.target_pending[index] = false;
        self.host_picker.requested_hosts[index] = None;
        self.bind_selected_endpoint(side, endpoint, cx);
        true
    }

    pub(crate) fn fail_host_selection(
        &mut self,
        side: FilePaneSide,
        generation: u64,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if !self.host_selection_is_current(side, generation) {
            return;
        }
        let index = side.index();
        self.host_picker.target_pending[index] = false;
        self.host_picker.requested_hosts[index] = None;
        self.host_picker.target_errors[index] = Some(message.clone());
        self.status = Some(message);
        cx.notify();
    }

    pub(crate) fn cancel_host_selection(
        &mut self,
        side: FilePaneSide,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.host_selection_is_current(side, generation) {
            self.invalidate_host_selection(side);
            cx.notify();
        }
    }

    pub(super) fn request_local_host(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        self.host_picker.expanded_side = None;
        self.cancel_pending_host_selection(side, cx);
        self.host_picker.target_errors[side.index()] = None;
        let endpoint = FileEndpoint::Local {
            path: self.local_directories[side.index()].clone(),
        };
        self.bind_selected_endpoint(side, endpoint, cx);
    }

    pub(super) fn bind_selected_endpoint(
        &mut self,
        side: FilePaneSide,
        endpoint: FileEndpoint,
        cx: &mut Context<Self>,
    ) {
        self.add_host_tab(side, endpoint, cx);
    }

    pub(super) fn emit_transfer_endpoints_changed(&mut self, cx: &mut Context<Self>) {
        if !self.host_picker.enabled || self.compact_layout || self.host_picker.target_unselected[0]
        {
            return;
        }
        let endpoints = (
            self.panels[0].endpoint.clone(),
            (!self.host_picker.target_unselected[1]).then(|| self.panels[1].endpoint.clone()),
        );
        if self.host_picker.last_emitted_endpoints.as_ref() == Some(&endpoints) {
            return;
        }
        self.host_picker.last_emitted_endpoints = Some(endpoints.clone());
        cx.emit(FilesPaneEvent::TransferEndpointsChanged {
            left: endpoints.0,
            right: endpoints.1,
        });
    }

    fn invalidate_unselected_right_target(&mut self) {
        self.invalidate_file_action_presentation(1);
        let panel = &mut self.panels[1];
        panel.generation = panel.generation.wrapping_add(1);
        panel.loading = false;
        panel.requested_endpoint = None;
        panel.directory_error = None;
        panel.failed_directory = None;
        panel.listing = None;
        panel.selected = None;
        panel.selection.clear();
        panel.pending_selection = None;
        panel.tree.cancel_pending_requests();
    }
}
