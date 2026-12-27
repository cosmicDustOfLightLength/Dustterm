//! Input and display of file permissions; FileService does the reading and chmod.

use gpui_kit::{
    AppContext as _, Context, Entity, Subscription, Window,
    component::input::{InputEvent, InputState},
};
use dustterm_domain::files::{FileEndpoint, FileEntry, FileEntryKind};

pub(super) mod mode;

pub(super) fn format_posix_mode(kind: FileEntryKind, mode: u32) -> String {
    let kind_prefix = match kind {
        FileEntryKind::Directory => 'd',
        FileEntryKind::File => '-',
        FileEntryKind::Symlink => 'l',
        FileEntryKind::Other => '?',
    };
    format!("{kind_prefix}{}", mode::format_symbolic_mode(mode))
}

pub(super) fn format_octal_mode(mode: u32) -> String {
    mode::format_octal_mode(mode)
}

use crate::locale;

pub(super) struct PermissionEditor {
    pub(super) input: Option<Entity<InputState>>,
    _subscription: Option<Subscription>,
    selected_endpoint: Option<FileEndpoint>,
    unsupported_endpoints: Vec<FileEndpoint>,
    pub(super) busy: bool,
}

impl Default for PermissionEditor {
    fn default() -> Self {
        Self {
            input: None,
            _subscription: None,
            selected_endpoint: None,
            unsupported_endpoints: Vec::new(),
            busy: false,
        }
    }
}

impl PermissionEditor {
    pub(super) fn ensure_input(&mut self, window: &mut Window, cx: &mut Context<super::FilesPane>) {
        if self.input.is_some() {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale::text("Octal mode, e.g. 0755"))
        });
        let subscription = cx.subscribe(&input, |pane, input, event, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter {
                secondary: false,
                shift: false,
            } if pane.permission_dialog_target.is_some()
                && pane.delete_confirmation.is_none()
                && !input.read(cx).is_composing() =>
            {
                pane.confirm_global_dialog(cx);
            }
            InputEvent::PressEnter { .. } | InputEvent::Focus | InputEvent::Blur => {}
        });
        self.input = Some(input);
        self._subscription = Some(subscription);
    }

    pub(super) fn sync_selection(
        &mut self,
        selected: Option<&FileEntry>,
        window: &mut Window,
        cx: &mut Context<super::FilesPane>,
    ) {
        let endpoint = selected.map(|entry| entry.endpoint.clone());
        if endpoint == self.selected_endpoint {
            return;
        }
        self.selected_endpoint = endpoint.clone();
        if let Some(input) = self.input.as_ref() {
            let value = selected
                .filter(|entry| supports_posix_mode_endpoint(&entry.endpoint))
                .and_then(|entry| entry.permissions)
                .map(mode::format_octal_mode)
                .unwrap_or_default();
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    pub(super) fn value(&self, cx: &mut Context<super::FilesPane>) -> Option<String> {
        self.input
            .as_ref()
            .map(|input| input.update(cx, |state, _| state.value().to_string()))
    }

    pub(super) fn can_edit(&self, selected: Option<&FileEntry>) -> bool {
        self.can_show_editor(selected) && !self.busy
    }

    pub(super) fn can_show_editor(&self, selected: Option<&FileEntry>) -> bool {
        selected.is_some_and(|entry| {
            matches!(entry.kind, FileEntryKind::File | FileEntryKind::Directory)
                && supports_posix_mode_endpoint(&entry.endpoint)
                && entry.permissions.is_some()
                && !self.is_unsupported(&entry.endpoint)
        })
    }

    pub(super) fn explanation(&self, selected: Option<&FileEntry>) -> String {
        let Some(entry) = selected else {
            return locale::text("Select a file or folder to inspect permissions.").to_string();
        };
        if !matches!(entry.kind, FileEntryKind::File | FileEntryKind::Directory) {
            return locale::text("Symlinks and special entries are not editable here.").to_string();
        }
        if !supports_posix_mode_endpoint(&entry.endpoint) {
            return locale::text(
                "Windows local permissions use ACLs; this view does not read or change them.",
            )
            .to_string();
        }
        if self.is_unsupported(&entry.endpoint) {
            return locale::text(
                "chmod is unsupported here; refresh the directory to probe again.",
            )
            .to_string();
        }
        let Some(mode) = entry.permissions else {
            return locale::text(
                "This source did not provide POSIX mode metadata; editing is unavailable.",
            )
            .to_string();
        };
        let mode = mode & 0o7777;
        let special = special_bits_description(mode);
        locale::text(format!(
            "{} · {}{}",
            mode::format_octal_mode(mode),
            mode::format_symbolic_mode(mode),
            special
        ))
        .to_string()
    }

    pub(super) fn mark_unsupported(&mut self, endpoint: FileEndpoint) {
        if !self.unsupported_endpoints.contains(&endpoint) {
            self.unsupported_endpoints.push(endpoint);
        }
    }

    pub(super) fn clear_unsupported_in_directory(&mut self, directory: &FileEndpoint) {
        self.unsupported_endpoints
            .retain(|endpoint| super::parent_endpoint(endpoint).as_ref() != Some(directory));
    }

    pub(super) fn reset_selection(&mut self) {
        self.selected_endpoint = None;
    }

    fn is_unsupported(&self, endpoint: &FileEndpoint) -> bool {
        self.unsupported_endpoints.contains(endpoint)
    }
}

pub(super) fn supports_posix_mode_endpoint(endpoint: &FileEndpoint) -> bool {
    match endpoint {
        FileEndpoint::Local { .. } => cfg!(target_family = "unix"),
        FileEndpoint::Remote { .. } | FileEndpoint::Container { .. } => true,
    }
}

impl super::FilesPane {
    pub(super) fn apply_permissions(&mut self, cx: &mut Context<Self>) {
        let side = self.active_side;
        let Some(entry) = self.panels[side].selected.clone() else {
            self.status = Some(self.permissions.explanation(None));
            cx.notify();
            return;
        };
        if !self.permissions.can_edit(Some(&entry)) {
            self.status = Some(self.permissions.explanation(Some(&entry)));
            cx.notify();
            return;
        }
        let Some(input) = self.permissions.value(cx) else {
            self.status = Some(locale::text("The permission editor is not ready.").to_string());
            cx.notify();
            return;
        };
        let Some(mode) = mode::parse_octal_mode(&input) else {
            self.status = Some(
                locale::text("Enter an octal mode, such as 755, 0755, or 0o4755.").to_string(),
            );
            cx.notify();
            return;
        };

        let endpoint = entry.endpoint.clone();
        let directory = self.panels[side].endpoint.clone();
        let generation = self.directory_navigation_generations[side];
        let dialog_target = self.permission_dialog_target.clone();
        let command_endpoint = endpoint.clone();
        let selected_name = entry.name.clone();
        let external_target_lease = self.external_target_lease_for_endpoint(&endpoint);
        let files = self.files.clone();
        let executor = self.executor.clone();
        self.permissions.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    let _external_target_scope = external_target_lease;
                    files.chmod(cancel, command_endpoint, mode).await
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |pane, cx| {
                    pane.permissions.busy = false;
                    if !pane.file_action_directory_is_current(side, generation, &directory)
                        || pane.permission_dialog_target != dialog_target
                        || pane.panels[side]
                            .selected
                            .as_ref()
                            .is_none_or(|entry| entry.endpoint != endpoint)
                    {
                        cx.notify();
                        return;
                    }
                    match result {
                        Ok(()) => {
                            if pane
                                .permission_dialog_target
                                .as_ref()
                                .is_some_and(|(_, target)| target == &endpoint)
                            {
                                pane.permission_dialog_target = None;
                            }
                            pane.status = None;
                            pane.permissions.reset_selection();
                            let parent = super::parent_endpoint(&endpoint);
                            if parent.as_ref() == Some(&pane.panels[side].endpoint) {
                                pane.panels[side].pending_selection =
                                    Some(super::PendingSelection::Required(selected_name));
                                pane.load_panel(side, cx);
                            } else if pane.view_mode == super::view_mode::FilesViewMode::Tree
                                && let Some(parent) = parent
                            {
                                pane.panels[side].pending_tree_selection = Some(endpoint.clone());
                                if !pane.refresh_tree_directory(side, parent, cx) {
                                    pane.panels[side].pending_tree_selection = None;
                                    pane.load_panel(side, cx);
                                }
                            } else {
                                pane.load_panel(side, cx);
                            }
                        }
                        Err(error) => {
                            if matches!(
                                error.public_code(),
                                dustterm_application::PublicErrorCode::Unsupported
                                    | dustterm_application::PublicErrorCode::CapabilityNotSupported
                            ) {
                                pane.permissions.mark_unsupported(endpoint.clone());
                            }
                            pane.status = Some(super::localized_error(&error));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

fn special_bits_description(mode: u32) -> String {
    let mut bits: Vec<String> = Vec::new();
    if mode & 0o4000 != 0 {
        bits.push(locale::text("setuid").to_string());
    }
    if mode & 0o2000 != 0 {
        bits.push(locale::text("setgid").to_string());
    }
    if mode & 0o1000 != 0 {
        bits.push(locale::text("sticky").to_string());
    }
    if bits.is_empty() {
        String::new()
    } else {
        format!(" · {}", bits.join("/"))
    }
}
