//! State of the read-only Compose YAML preview.

use gpui_kit::{AppContext as _, Context, Entity, Window, component::input::EditorState};
use dustterm_domain::{
    files::{FileEndpoint, FilePreview},
    operations::ComposeProjectTarget,
};

use super::{
    ContainerPanelContext, OperationsEvent, OperationsView,
    container_panel::ContainerPanelActionTicket, render::container_panel::ContainerHostPage,
};

pub(crate) const COMPOSE_YAML_PREVIEW_MAX_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComposeYamlContentIssue {
    InvalidUtf8,
}

#[derive(Clone, Debug)]
struct PendingComposeYamlPreview {
    endpoint: FileEndpoint,
    project: ComposeProjectTarget,
    request_id: u64,
    ticket: ContainerPanelActionTicket,
}

pub(super) struct ComposeYamlPreviewState {
    next_request_id: u64,
    scope: Option<ComposeProjectTarget>,
    selected_path: Option<String>,
    pending: Option<PendingComposeYamlPreview>,
    preview: Option<FilePreview>,
    error: Option<String>,
    editor: Option<Entity<EditorState>>,
}

impl Default for ComposeYamlPreviewState {
    fn default() -> Self {
        Self {
            next_request_id: 0,
            scope: None,
            selected_path: None,
            pending: None,
            preview: None,
            error: None,
            editor: None,
        }
    }
}

impl ComposeYamlPreviewState {
    pub(super) fn invalidate(&mut self) {
        self.scope = None;
        self.selected_path = None;
        self.pending = None;
        self.preview = None;
        self.error = None;
    }

    pub(super) fn select_project(&mut self, project: &ComposeProjectTarget) -> bool {
        if self.scope.as_ref() == Some(project) {
            return false;
        }
        self.invalidate();
        self.scope = Some(project.clone());
        self.selected_path = project.config_files.first().cloned();
        true
    }

    fn select_path(&mut self, path: &str) -> bool {
        let Some(project) = self.scope.as_ref() else {
            return false;
        };
        if !project
            .config_files
            .iter()
            .any(|candidate| candidate == path)
        {
            return false;
        }
        if self.selected_path.as_deref() == Some(path) {
            return true;
        }
        self.selected_path = Some(path.to_owned());
        self.pending = None;
        self.preview = None;
        self.error = None;
        true
    }

    fn begin_request(
        &mut self,
        project: &ComposeProjectTarget,
        path: &str,
        endpoint: FileEndpoint,
        ticket: ContainerPanelActionTicket,
    ) -> Option<u64> {
        if self.scope.as_ref() != Some(project) || !self.select_path(path) {
            return None;
        }
        let Some(request_id) = self.next_request_id.checked_add(1) else {
            self.pending = None;
            self.preview = None;
            self.error = Some(crate::locale::text(
                "Compose YAML preview request IDs are exhausted. Reopen the project and try again.",
            ).to_string());
            return None;
        };
        self.next_request_id = request_id;
        self.pending = Some(PendingComposeYamlPreview {
            endpoint,
            project: project.clone(),
            request_id,
            ticket,
        });
        self.error = None;
        Some(request_id)
    }

    fn response_matches(&self, request_id: u64, endpoint: &FileEndpoint) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.request_id == request_id
                && &pending.endpoint == endpoint
                && self.scope.as_ref() == Some(&pending.project)
        })
    }

    fn ticket_for_response(
        &self,
        request_id: u64,
        endpoint: &FileEndpoint,
    ) -> Option<ContainerPanelActionTicket> {
        self.response_matches(request_id, endpoint)
            .then(|| self.pending.as_ref().map(|pending| pending.ticket.clone()))
            .flatten()
    }

    fn accept_response(
        &mut self,
        request_id: u64,
        endpoint: &FileEndpoint,
        result: Result<FilePreview, String>,
        window: &mut Window,
        cx: &mut Context<OperationsView>,
    ) -> bool {
        if !self.response_matches(request_id, endpoint) {
            return false;
        }
        self.pending = None;
        match result {
            Err(error) => {
                self.preview = None;
                self.error = Some(error);
            }
            Ok(preview) if preview.endpoint != *endpoint => {
                self.preview = None;
                self.error = Some(
                    crate::locale::text(
                        "The file service returned a different Compose YAML path. Try again.",
                    )
                    .to_string(),
                );
            }
            Ok(preview) => {
                match compose_yaml_text(&preview) {
                    Ok(Some(content)) => {
                        self.update_editor(content, window, cx);
                        self.error = None;
                    }
                    Ok(None) => {
                        self.error = Some(
                            crate::locale::text(
                                "Binary content cannot be shown as a Compose YAML preview.",
                            )
                            .to_string(),
                        );
                    }
                    Err(ComposeYamlContentIssue::InvalidUtf8) => {
                        self.error = Some(
                            crate::locale::text(
                                "The file is not valid UTF-8 and cannot be shown as Compose YAML.",
                            )
                            .to_string(),
                        );
                    }
                }
                self.preview = Some(preview);
            }
        }
        true
    }

    fn update_editor(
        &mut self,
        content: String,
        window: &mut Window,
        cx: &mut Context<OperationsView>,
    ) {
        if let Some(editor) = self.editor.as_ref() {
            editor.update(cx, |state, cx| state.set_value(content, window, cx));
            return;
        }
        let editor = cx.new(|cx| EditorState::new(window, cx).language("yaml"));
        editor.update(cx, |state, cx| state.set_value(content, window, cx));
        self.editor = Some(editor);
    }

    fn fail_selected_path(&mut self, path: &str, message: String) {
        if self.select_path(path) {
            self.pending = None;
            self.preview = None;
            self.error = Some(message);
        }
    }

    pub(super) fn selected_path(&self) -> Option<&str> {
        self.selected_path.as_deref()
    }

    pub(super) fn is_loading(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn cancel_pending_preview(&mut self) {
        if self.pending.take().is_some() && self.preview.is_none() && self.error.is_none() {
            self.error = Some(
                crate::locale::text("The Compose YAML read was interrupted; refresh to retry.")
                    .to_string(),
            );
        }
    }

    pub(super) fn preview(&self) -> Option<&FilePreview> {
        self.preview.as_ref()
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn editor(&self) -> Option<&Entity<EditorState>> {
        self.editor.as_ref()
    }
}

fn compose_yaml_text(preview: &FilePreview) -> Result<Option<String>, ComposeYamlContentIssue> {
    if preview.binary {
        return Ok(None);
    }
    std::str::from_utf8(&preview.bytes)
        .map(str::to_owned)
        .map(Some)
        .map_err(|_| ComposeYamlContentIssue::InvalidUtf8)
}

pub(super) fn compose_yaml_display_name(path: &str) -> &str {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return path;
    }
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
}

pub(super) fn compose_yaml_metadata_items(preview: &FilePreview) -> Vec<String> {
    let mut items = Vec::new();
    let size = preview
        .total_size
        .or_else(|| preview.revision.as_ref().map(|revision| revision.size));
    if let Some(size) = size {
        let size = format_byte_count(size);
        items.push(if preview.truncated {
            format!("{}/{}", format_byte_count(preview.bytes.len() as u64), size)
        } else {
            size
        });
    } else if preview.truncated {
        items.push(format!(
            "{}+",
            format_byte_count(preview.bytes.len() as u64)
        ));
    } else {
        items.push(format_byte_count(preview.bytes.len() as u64));
    }
    if let Some(permissions) = preview
        .revision
        .as_ref()
        .and_then(|value| value.permissions)
    {
        items.push(format!("{:04o}", permissions & 0o7777));
    }
    items.push(if preview.binary {
        "BINARY".to_owned()
    } else {
        "UTF-8".to_owned()
    });
    if !preview.binary
        && let Some(line_ending) = line_ending(&preview.bytes)
    {
        items.push(line_ending.to_owned());
    }
    items.push("RO".to_owned());
    if let Some(modified) = preview
        .revision
        .as_ref()
        .and_then(|revision| revision.modified.as_ref())
    {
        items.push(modified.clone());
    }
    items
}

fn format_byte_count(value: u64) -> String {
    if value < 1024 {
        return format!("{value} B");
    }
    let units = ["KB", "MB", "GB"];
    let mut size = value as f64 / 1024.0;
    let mut unit_index = 0;
    while size >= 1024.0 && unit_index < units.len() - 1 {
        size /= 1024.0;
        unit_index += 1;
    }
    format!(
        "{} {}",
        if size >= 10.0 {
            format!("{size:.0}")
        } else {
            format!("{size:.1}")
        },
        units[unit_index]
    )
}

fn line_ending(bytes: &[u8]) -> Option<&'static str> {
    let mut crlf = false;
    let mut lf = false;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            if index > 0 && bytes[index - 1] == b'\r' {
                crlf = true;
            } else {
                lf = true;
            }
        }
    }
    match (crlf, lf) {
        (true, true) => Some("MIXED"),
        (true, false) => Some("CRLF"),
        (false, true) => Some("LF"),
        (false, false) => None,
    }
}

impl OperationsView {
    pub(super) fn request_compose_yaml_preview(
        &mut self,
        project: &ComposeProjectTarget,
        path: &str,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !self.container_action_ticket_is_current(ticket, None)
            || !matches!(
                self.container_panel_context.as_ref(),
                None | Some(ContainerPanelContext::Host { .. })
                    | Some(ContainerPanelContext::WorkspaceHost { .. })
            )
            || self.host_target != project.host_id
            || self.runtime != project.runtime
            || !matches!(
                self.container_host.page(),
                ContainerHostPage::ComposeProject { target } if target == project
            )
        {
            return None;
        }
        self.compose_yaml.select_project(project);
        if !project
            .config_files
            .iter()
            .any(|candidate| candidate == path)
        {
            return None;
        }
        if let Some(request_id) = self.begin_compose_yaml_preview(project, path, ticket, cx) {
            return Some(request_id);
        }
        None
    }

    fn begin_compose_yaml_preview(
        &mut self,
        project: &ComposeProjectTarget,
        path: &str,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let Some((endpoint, _)) = super::actions::compose_config_endpoint(
            project.host_id.clone(),
            path,
            Some(&project.working_dir),
        ) else {
            self.compose_yaml
                .fail_selected_path(path, compose_yaml_unresolvable_path());
            cx.notify();
            return None;
        };
        let request_id =
            self.compose_yaml
                .begin_request(project, path, endpoint.clone(), ticket.clone())?;
        cx.emit(OperationsEvent::ComposeYamlPreviewRequested {
            context: ticket.context.clone(),
            request_id,
            endpoint,
        });
        cx.notify();
        Some(request_id)
    }

    pub(crate) fn report_compose_yaml_preview(
        &mut self,
        request_id: u64,
        endpoint: FileEndpoint,
        result: Result<FilePreview, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ticket) = self.compose_yaml.ticket_for_response(request_id, &endpoint) else {
            return false;
        };
        if !self.container_read_ticket_is_current(&ticket) {
            return false;
        }
        let accepted = self
            .compose_yaml
            .accept_response(request_id, &endpoint, result, window, cx);
        if accepted {
            cx.notify();
        }
        accepted
    }
}

fn compose_yaml_unresolvable_path() -> String {
    crate::locale::text(
        "The config path in the labels cannot be located on this host. Check which host and file the path refers to.",
    ).to_string()
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_compose_yaml.rs"]
mod tests;
