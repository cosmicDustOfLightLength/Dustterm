//! Search panel with limited requests that can be cancelled.

use std::collections::BTreeMap;

use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, IntoElement,
    MouseButton, Render, Stateful, Window,
    component::{
        Disableable as _, FocusTrapElement as _,
        command::{Command, CommandItem, CommandState},
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::{
    AppError,
    commands::{CommandHistoryAvailability, CommandsService},
};
use dustterm_domain::{
    commands::{
        CommandHistoryListRequest, SnippetCatalogListRequest, SnippetRisk, WorkflowListRequest,
    },
    connections::RemoteProtocol,
};
use tokio_util::sync::CancellationToken;

use crate::{AppServices, keybindings::KeybindingAction, theme::ThemeTokens};

use super::{
    QuickOpenEntry, QuickOpenEvent, QuickOpenMode, QuickOpenOpenContext, QuickOpenSelection,
    model::{
        MAX_QUICK_OPEN_ENTRIES, QuickOpenSourceStatus, push_matching, text, workspace_entries,
    },
};

pub struct QuickOpenView {
    services: AppServices,
    command_state: Entity<CommandState>,
    modal_focus: FocusHandle,
    mode: Option<QuickOpenMode>,
    context: Option<QuickOpenOpenContext>,
    query: String,
    entries: Vec<QuickOpenEntry>,
    source_status: Vec<QuickOpenSourceStatus>,
    loading: bool,
    generation: u64,
    query_cancellation: Option<CancellationToken>,
}

impl EventEmitter<QuickOpenEvent> for QuickOpenView {}

impl QuickOpenView {
    pub(crate) fn is_open(&self) -> bool {
        self.mode.is_some()
    }

    pub fn new(services: AppServices, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            services,
            command_state: cx.new(|cx| CommandState::new(window, cx)),
            modal_focus: cx.focus_handle(),
            mode: None,
            context: None,
            query: String::new(),
            entries: Vec::new(),
            source_status: Vec::new(),
            loading: false,
            generation: 0,
            query_cancellation: None,
        }
    }

    pub fn open(
        &mut self,
        mode: QuickOpenMode,
        context: QuickOpenOpenContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_query();
        self.mode = Some(mode);
        self.context = Some(context);
        self.query.clear();
        self.source_status.clear();
        self.command_state
            .update(cx, |state, cx| state.set_query("", window, cx));
        self.command_state
            .update(cx, |state, cx| state.focus(window, cx));
        self.start_query(String::new(), window, cx);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode.is_none() {
            return;
        }
        let origin_binding = self
            .context
            .as_ref()
            .and_then(|context| context.terminal_binding.clone());
        self.cancel_query();
        self.mode = None;
        self.context = None;
        self.query.clear();
        self.entries.clear();
        self.source_status.clear();
        self.loading = false;
        self.command_state
            .update(cx, |state, cx| state.set_query("", window, cx));
        cx.emit(QuickOpenEvent::Dismissed { origin_binding });
        cx.notify();
    }

    fn confirm(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self
            .entries
            .get(index)
            .filter(|entry| !entry.disabled)
            .and_then(|entry| entry.selection.clone())
        else {
            return;
        };
        let origin = self.context.as_ref().and_then(|context| {
            context.terminal.as_ref().filter(|target| {
                target.binding.session_id == target.context.session_id
                    && target.binding.owner == target.context.owner
                    && target.binding.session_generation == target.context.session_generation
            })
        });
        let origin = origin.cloned().map(Box::new);
        let terminal_binding = self
            .context
            .as_ref()
            .and_then(|context| context.terminal_binding.clone());
        self.cancel_query();
        self.mode = None;
        self.context = None;
        self.query.clear();
        self.entries.clear();
        self.source_status.clear();
        self.loading = false;
        self.command_state
            .update(cx, |state, cx| state.set_query("", window, cx));
        cx.emit(QuickOpenEvent::Selected {
            selection,
            origin,
            terminal_binding,
        });
        cx.notify();
    }

    fn start_query(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode.is_none() {
            return;
        }
        self.cancel_query();
        self.query = query.trim().to_owned();
        self.generation = self.generation.wrapping_add(1).max(1);
        let generation = self.generation;
        let cancellation = CancellationToken::new();
        self.query_cancellation = Some(cancellation.clone());
        let mode = self.mode.unwrap_or(QuickOpenMode::QuickOpen);
        let context = self.context.clone().unwrap_or(QuickOpenOpenContext {
            workspace: None,
            terminal: None,
            terminal_binding: None,
            action_shortcuts: BTreeMap::new(),
        });
        let query = self.query.clone();
        let local_entries = self.local_entries(mode, &context, &query);
        self.entries = local_entries.clone();
        self.source_status.clear();
        self.loading = true;
        self.command_state
            .update(cx, |state, cx| state.set_loading(true, window, cx));

        let services = self.services.clone();
        let executor = services.executor.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |worker_cancel| async move {
                    let mut entries = local_entries;
                    let mut statuses = vec![QuickOpenSourceStatus::Info(text(
                        "Path search covers open files and current terminal directories.",
                    ))];

                    if worker_cancel.is_cancelled() {
                        return Err(AppError::cancelled("Quick Open query was cancelled"));
                    }
                    append_hosts(
                        &services,
                        &query,
                        &worker_cancel,
                        &mut entries,
                        &mut statuses,
                    )
                    .await;
                    if worker_cancel.is_cancelled() {
                        return Err(AppError::cancelled("Quick Open query was cancelled"));
                    }
                    append_command_catalogs(
                        services.commands.as_deref(),
                        &context,
                        &query,
                        &worker_cancel,
                        &mut entries,
                        &mut statuses,
                    )
                    .await;
                    if worker_cancel.is_cancelled() {
                        return Err(AppError::cancelled("Quick Open query was cancelled"));
                    }
                    entries.truncate(MAX_QUICK_OPEN_ENTRIES);
                    Ok((entries, statuses))
                })
                .await;
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |view, cx| {
                    if view.generation != generation || view.mode.is_none() {
                        return;
                    }
                    view.loading = false;
                    view.query_cancellation = None;
                    match result {
                        Ok((entries, statuses)) => {
                            view.entries = entries;
                            view.source_status = statuses;
                        }
                        Err(error)
                            if error.public_code()
                                == dustterm_application::PublicErrorCode::Cancelled => {}
                        Err(error) => {
                            view.source_status = vec![QuickOpenSourceStatus::Error(
                                crate::locale::static_text(error.public_message()).to_owned(),
                            )]
                        }
                    }
                    view.command_state
                        .update(cx, |state, cx| state.set_loading(false, window, cx));
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_query(&mut self) {
        if let Some(cancellation) = self.query_cancellation.take() {
            cancellation.cancel();
        }
        self.generation = self.generation.wrapping_add(1).max(1);
    }

    fn local_entries(
        &self,
        mode: QuickOpenMode,
        context: &QuickOpenOpenContext,
        query: &str,
    ) -> Vec<QuickOpenEntry> {
        local_search_entries(context, mode, query)
    }
}

impl Render for QuickOpenView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.mode.is_none() {
            return div().id("quick-open-closed").size_0();
        }
        let theme = ThemeTokens::current(window, cx);
        let layout = quick_open_layout(window.viewport_size(), window.rem_size());
        let view = cx.entity().clone();
        let query_view = view.clone();
        let confirm_view = view.clone();
        let cancel_view = view.clone();
        let command_items = self.entries.iter().map(|entry| {
            let disabled = entry.disabled || entry.selection.is_none();
            let label = entry.label.clone();
            let detail = entry.detail.clone();
            let shortcut = entry.shortcut.clone();
            let mut item = CommandItem::new()
                .label(format!("{}  ·  {}", entry.label, entry.detail))
                .keywords(entry.keywords.clone())
                .child(move |_, _| {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .max_w_full()
                                        .truncate()
                                        .child(label.clone()),
                                )
                                .when(!detail.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .text_size(theme.text_xs)
                                            .opacity(0.68)
                                            .child(detail.clone()),
                                    )
                                }),
                        )
                        .when_some(shortcut.clone(), |row, shortcut| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(theme.radius_sm)
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.background)
                                    .text_size(theme.text_xs)
                                    .text_color(theme.muted)
                                    .when(disabled, |badge| badge.opacity(0.65))
                                    .child(shortcut),
                            )
                        })
                });
            if disabled {
                item = item.disabled(true);
            }
            item
        });
        let placeholder = match self.mode {
            Some(QuickOpenMode::QuickOpen) => {
                text("Search tabs, panes, files, hosts, or commands…")
            }
            Some(QuickOpenMode::CommandPalette) => {
                text("Search actions, tabs, files, hosts, or commands…")
            }
            None => String::new(),
        };
        let footer_status = self.source_status.clone();
        let has_footer_status = !footer_status.is_empty();
        let command = Command::new(&self.command_state)
            .items(command_items)
            .filterable(false)
            .placeholder(placeholder)
            .bordered(false)
            .max_h(layout.list_height)
            .when(has_footer_status, |command| {
                command.footer(move |_, _, _| {
                    div()
                        .id("quick-open-source-status")
                        .max_h(gpui_kit::rems(4.))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .text_size(theme.text_xs)
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(footer_status.iter().map(|status| {
                            let (message, color) = match status {
                                QuickOpenSourceStatus::Info(message) => {
                                    (message.clone(), theme.muted)
                                }
                                QuickOpenSourceStatus::Error(message) => {
                                    (message.clone(), theme.error)
                                }
                            };
                            div()
                                .min_w_0()
                                .max_w_full()
                                .text_color(color)
                                .child(crate::locale::text(message))
                        }))
                })
            })
            .on_query(move |query, window, app| {
                let query = query.to_string();
                query_view.update(app, |view, cx| view.start_query(query, window, cx));
            })
            .on_confirm(move |index, window, app| {
                confirm_view.update(app, |view, cx| view.confirm(index.row, window, cx));
            })
            .on_cancel(move |window, app| {
                let cancel_view = cancel_view.clone();
                window.defer(app, move |window, app| {
                    cancel_view.update(app, |view, cx| view.close(window, cx));
                });
            });

        quick_open_overlay_surface(
            theme,
            cx.listener(|view, _: &ClickEvent, window, cx| {
                view.close(window, cx);
            }),
        )
        .child(
            quick_open_modal_surface()
                .debug_selector(|| "quick-open-modal".to_owned())
                .key_context("Modal")
                .mt(layout.top)
                .w(layout.width)
                .max_h(layout.height)
                .overflow_hidden()
                .bg(theme.panel)
                .border_1()
                .border_color(theme.border)
                .rounded(theme.radius_dialog)
                .shadow_lg()
                .text_color(theme.foreground)
                .child(command)
                .focus_trap("quick-open-focus-trap", &self.modal_focus),
        )
    }
}

pub(super) fn quick_open_layout(
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
    rem: gpui_kit::Pixels,
) -> QuickOpenLayout {
    let rem = rem.as_f32();
    let viewport_width = viewport.width.as_f32().max(0.);
    let viewport_height = viewport.height.as_f32().max(0.);
    let edge = rem.min(viewport_width / 2.).min(viewport_height / 2.);
    let top = (rem * 3.375).min((viewport_height - edge * 2.).max(0.));
    let height = (viewport_height - top - edge).max(0.).min(rem * 35.);
    QuickOpenLayout {
        top: px(top),
        width: px((viewport_width - edge * 2.).max(0.).min(rem * 45.)),
        height: px(height),
        list_height: px((height - rem * 7.5).max(0.).min(rem * 30.)),
    }
}

pub(super) struct QuickOpenLayout {
    pub(super) top: gpui_kit::Pixels,
    pub(super) width: gpui_kit::Pixels,
    pub(super) height: gpui_kit::Pixels,
    pub(super) list_height: gpui_kit::Pixels,
}

pub(super) fn quick_open_overlay_surface(
    theme: ThemeTokens,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id("quick-open-overlay")
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .justify_center()
        .items_start()
        .bg(theme.scrim)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_dismiss(event, window, cx);
        })
}

pub(super) fn quick_open_modal_surface() -> Stateful<Div> {
    div()
        .id("quick-open-modal")
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
}

pub(super) fn local_search_entries(
    context: &QuickOpenOpenContext,
    mode: QuickOpenMode,
    query: &str,
) -> Vec<QuickOpenEntry> {
    let mut entries = Vec::new();
    if mode == QuickOpenMode::CommandPalette {
        for action in KeybindingAction::ALL {
            if matches!(
                action,
                KeybindingAction::WorkspaceQuickOpen | KeybindingAction::WorkspaceCommandPalette
            ) {
                continue;
            }
            let label = action_label(action);
            let terminal_action_without_target =
                action.requires_terminal_binding() && context.terminal_binding.is_none();
            let detail = if terminal_action_without_target {
                text("Requires an open terminal")
            } else {
                action_category(action)
            };
            let shortcut = context.action_shortcuts.get(&action).cloned();
            let mut keywords = vec![action.id().to_owned()];
            if let Some(shortcut) = &shortcut {
                keywords.push(shortcut.clone());
            }
            push_matching(
                &mut entries,
                QuickOpenEntry {
                    label: label.clone(),
                    detail,
                    shortcut,
                    keywords,
                    selection: Some(QuickOpenSelection::Action(action)),
                    disabled: terminal_action_without_target,
                },
                query,
            );
        }
    }
    if let Some(workspace) = context.workspace.as_ref() {
        for entry in workspace_entries(workspace, query) {
            push_matching(&mut entries, entry, query);
        }
    }
    entries.truncate(MAX_QUICK_OPEN_ENTRIES);
    entries
}

fn action_label(action: KeybindingAction) -> String {
    let en = match action {
        KeybindingAction::ApplicationQuit => "Quit Dustterm",
        KeybindingAction::SettingsOpen => "Open settings",
        KeybindingAction::SettingsKeybindings => "Keyboard shortcuts",
        KeybindingAction::TerminalFocus => "Focus terminal",
        KeybindingAction::TerminalSearch => "Search terminal",
        KeybindingAction::TerminalClearScrollback => "Clear terminal and scrollback",
        KeybindingAction::TerminalPaste => "Paste into terminal",
        KeybindingAction::TerminalNewTab => "New terminal tab",
        KeybindingAction::TerminalDetachTabToNewWindow => "Move terminal tab to another window",
        KeybindingAction::TerminalCloseTab => "Close terminal tab",
        KeybindingAction::TerminalClosePane => "Close terminal pane",
        KeybindingAction::TerminalSplitHorizontal => "Split horizontally",
        KeybindingAction::TerminalSplitVertical => "Split vertically",
        KeybindingAction::TerminalPreviousTab => "Previous tab",
        KeybindingAction::TerminalNextTab => "Next tab",
        KeybindingAction::ToolSystem => "Open system information",
        KeybindingAction::ToolSftp => "Open SFTP",
        KeybindingAction::ToolPorts => "Open port forwards",
        KeybindingAction::ToolSnippets => "Open command snippets",
        KeybindingAction::ToolLogs => "Open command history",
        KeybindingAction::TerminalJumpPreviousPrompt => "Jump to previous prompt",
        KeybindingAction::TerminalJumpNextPrompt => "Jump to next prompt",
        KeybindingAction::TerminalDuplicateTab => "Duplicate terminal tab",
        KeybindingAction::TerminalCopyLastCommandOutput => "Copy last command output",
        KeybindingAction::TerminalToggleCopyMode => "Toggle Vi Copy Mode",
        KeybindingAction::TerminalQuickSelect => "Quick Select terminal content",
        KeybindingAction::TerminalToggleSessionLog => "Toggle terminal recording",
        KeybindingAction::TerminalToggleBroadcast => "Toggle synchronized input",
        KeybindingAction::TerminalZoomIn => "Zoom terminal text in",
        KeybindingAction::TerminalZoomOut => "Zoom terminal text out",
        KeybindingAction::TerminalZoomReset => "Reset terminal text size",
        KeybindingAction::TerminalFocusPaneUp => "Focus pane above",
        KeybindingAction::TerminalFocusPaneDown => "Focus pane below",
        KeybindingAction::TerminalFocusPaneLeft => "Focus pane left",
        KeybindingAction::TerminalFocusPaneRight => "Focus pane right",
        KeybindingAction::TerminalTogglePaneZoom => "Toggle pane zoom",
        KeybindingAction::TerminalResizePaneUp => "Resize pane up",
        KeybindingAction::TerminalResizePaneDown => "Resize pane down",
        KeybindingAction::TerminalResizePaneLeft => "Resize pane left",
        KeybindingAction::TerminalResizePaneRight => "Resize pane right",
        KeybindingAction::TerminalSelectTab1 => "Select tab 1",
        KeybindingAction::TerminalSelectTab2 => "Select tab 2",
        KeybindingAction::TerminalSelectTab3 => "Select tab 3",
        KeybindingAction::TerminalSelectTab4 => "Select tab 4",
        KeybindingAction::TerminalSelectTab5 => "Select tab 5",
        KeybindingAction::TerminalSelectTab6 => "Select tab 6",
        KeybindingAction::TerminalSelectTab7 => "Select tab 7",
        KeybindingAction::TerminalSelectTab8 => "Select tab 8",
        KeybindingAction::TerminalSelectTab9 => "Select tab 9",
        KeybindingAction::ToolTmux => "Open tmux",
        KeybindingAction::ToolContainers => "Open containers",
        KeybindingAction::WorkspaceNewWindow => "New window",
        KeybindingAction::WorkspaceQuickOpen => "Quick Open",
        KeybindingAction::WorkspaceCommandPalette => "Command Palette",
    };
    text(en)
}

fn action_category(action: KeybindingAction) -> String {
    let en = match action {
        KeybindingAction::ApplicationQuit => "Application",
        KeybindingAction::SettingsOpen | KeybindingAction::SettingsKeybindings => "Settings",
        KeybindingAction::TerminalFocus
        | KeybindingAction::TerminalSearch
        | KeybindingAction::TerminalClearScrollback
        | KeybindingAction::TerminalPaste
        | KeybindingAction::TerminalNewTab
        | KeybindingAction::TerminalDetachTabToNewWindow
        | KeybindingAction::TerminalCloseTab
        | KeybindingAction::TerminalClosePane
        | KeybindingAction::TerminalSplitHorizontal
        | KeybindingAction::TerminalSplitVertical
        | KeybindingAction::TerminalJumpPreviousPrompt
        | KeybindingAction::TerminalJumpNextPrompt
        | KeybindingAction::TerminalDuplicateTab
        | KeybindingAction::TerminalCopyLastCommandOutput
        | KeybindingAction::TerminalToggleCopyMode
        | KeybindingAction::TerminalQuickSelect
        | KeybindingAction::TerminalToggleSessionLog
        | KeybindingAction::TerminalToggleBroadcast
        | KeybindingAction::TerminalZoomIn
        | KeybindingAction::TerminalZoomOut
        | KeybindingAction::TerminalZoomReset
        | KeybindingAction::TerminalFocusPaneUp
        | KeybindingAction::TerminalFocusPaneDown
        | KeybindingAction::TerminalFocusPaneLeft
        | KeybindingAction::TerminalFocusPaneRight
        | KeybindingAction::TerminalTogglePaneZoom
        | KeybindingAction::TerminalResizePaneUp
        | KeybindingAction::TerminalResizePaneDown
        | KeybindingAction::TerminalResizePaneLeft
        | KeybindingAction::TerminalResizePaneRight => "Terminal",
        KeybindingAction::ToolSystem
        | KeybindingAction::ToolSftp
        | KeybindingAction::ToolPorts
        | KeybindingAction::ToolSnippets
        | KeybindingAction::ToolLogs
        | KeybindingAction::ToolTmux
        | KeybindingAction::ToolContainers => "Tools",
        KeybindingAction::WorkspaceNewWindow
        | KeybindingAction::WorkspaceQuickOpen
        | KeybindingAction::WorkspaceCommandPalette
        | KeybindingAction::TerminalPreviousTab
        | KeybindingAction::TerminalNextTab
        | KeybindingAction::TerminalSelectTab1
        | KeybindingAction::TerminalSelectTab2
        | KeybindingAction::TerminalSelectTab3
        | KeybindingAction::TerminalSelectTab4
        | KeybindingAction::TerminalSelectTab5
        | KeybindingAction::TerminalSelectTab6
        | KeybindingAction::TerminalSelectTab7
        | KeybindingAction::TerminalSelectTab8
        | KeybindingAction::TerminalSelectTab9 => "Workspace",
    };
    text(en)
}

fn remote_protocol_label(protocol: RemoteProtocol) -> String {
    let en = match protocol {
        RemoteProtocol::Ssh => "SSH host",
        RemoteProtocol::Sftp => "SFTP file service",
        RemoteProtocol::Telnet => "Telnet host",
        RemoteProtocol::Serial => "Serial device",
    };
    text(en)
}

fn snippet_risk_label(risk: SnippetRisk) -> String {
    let en = match risk {
        SnippetRisk::Inspect => "Read-only inspection",
        SnippetRisk::Change => "Changes content",
        SnippetRisk::Destructive => "High-risk operation",
        SnippetRisk::Unknown => "Risk not specified",
    };
    text(en)
}

async fn append_hosts(
    services: &AppServices,
    query: &str,
    cancellation: &CancellationToken,
    entries: &mut Vec<QuickOpenEntry>,
    statuses: &mut Vec<QuickOpenSourceStatus>,
) {
    let Some(hosts) = services.hosts.as_ref() else {
        statuses.push(QuickOpenSourceStatus::Error(text(
            "Host catalog is not configured",
        )));
        return;
    };
    match hosts.list_hosts().await {
        Ok(hosts) => {
            for host in hosts {
                if cancellation.is_cancelled() || entries.len() >= MAX_QUICK_OPEN_ENTRIES {
                    break;
                }
                push_matching(
                    entries,
                    QuickOpenEntry {
                        label: host.name,
                        detail: remote_protocol_label(host.protocol),
                        shortcut: None,
                        keywords: host.tags,
                        selection: Some(QuickOpenSelection::Host(host.id)),
                        disabled: false,
                    },
                    query,
                );
            }
        }
        Err(error) => statuses.push(source_error("Host catalog", &error)),
    }
}

async fn append_command_catalogs(
    commands: Option<&CommandsService>,
    context: &QuickOpenOpenContext,
    query: &str,
    cancellation: &CancellationToken,
    entries: &mut Vec<QuickOpenEntry>,
    statuses: &mut Vec<QuickOpenSourceStatus>,
) {
    let Some(commands) = commands else {
        statuses.push(QuickOpenSourceStatus::Error(text(
            "Command catalog is not configured",
        )));
        return;
    };
    let insertion_target = context.terminal.as_ref().filter(|target| {
        target.context.prompt_line_empty
            && target.context.availability
                == dustterm_application::sessions::TerminalCommandAvailability::Available
            && target.binding.session_id == target.context.session_id
            && target.binding.owner == target.context.owner
            && target.binding.session_generation == target.context.session_generation
    });
    match commands.history_availability() {
        CommandHistoryAvailability::Available => {
            let request = CommandHistoryListRequest {
                query: (!query.is_empty()).then(|| query.to_owned()),
                limit: Some(80),
                ..Default::default()
            };
            match commands.list_history(request).await {
                Ok(history) => {
                    for entry in history {
                        if cancellation.is_cancelled()
                            || entries.len() >= MAX_QUICK_OPEN_ENTRIES
                        {
                            break;
                        }
                        let command_safe =
                            QuickOpenEntry::history_command_is_insertable(&entry.command);
                        let can_insert = insertion_target.is_some() && command_safe;
                        let detail = if !command_safe {
                            text("Multiline or control text cannot be inserted safely")
                        } else if insertion_target.is_none() {
                            text("Requires a clean, trusted terminal prompt")
                        } else {
                            format!(
                                "{} · {}",
                                text("Command history"),
                                entry.cwd.as_deref().unwrap_or("")
                            )
                        };
                        push_matching(
                            entries,
                            QuickOpenEntry {
                                label: entry.command.clone(),
                                detail,
                                shortcut: None,
                                keywords: vec![entry.id, entry.shell.unwrap_or_default()],
                                selection: Some(QuickOpenSelection::HistoryCommand(
                                    entry.command,
                                )),
                                disabled: !can_insert,
                            },
                            query,
                        );
                    }
                }
                Err(error) => statuses.push(source_error("Command history", &error)),
            }
        }
        CommandHistoryAvailability::Unavailable { reason } => {
            let english = match reason {
                dustterm_application::commands::CommandHistoryUnavailableReason::MigrationRequired(_) => {
                    "Command history requires the 0.4 data migration before it can be used"
                }
                _ => "Command history is unavailable",
            };
            statuses.push(QuickOpenSourceStatus::Error(text(english)));
        }
    }
    if cancellation.is_cancelled() {
        return;
    }

    match commands
        .list_snippets(SnippetCatalogListRequest {
            query: (!query.is_empty()).then(|| query.to_owned()),
            limit: Some(100),
            ..Default::default()
        })
        .await
    {
        Ok(snippets) => {
            for snippet in snippets {
                if cancellation.is_cancelled() || entries.len() >= MAX_QUICK_OPEN_ENTRIES {
                    break;
                }
                push_matching(
                    entries,
                    QuickOpenEntry {
                        label: snippet.title,
                        detail: format!(
                            "{} · {}",
                            text("Snippet"),
                            snippet_risk_label(snippet.risk)
                        ),
                        shortcut: None,
                        keywords: snippet.tags,
                        selection: Some(QuickOpenSelection::Snippet(snippet.id)),
                        disabled: false,
                    },
                    query,
                );
            }
        }
        Err(error) => statuses.push(source_error("Snippets", &error)),
    }
    if cancellation.is_cancelled() {
        return;
    }

    match commands
        .list_workflows(WorkflowListRequest {
            query: (!query.is_empty()).then(|| query.to_owned()),
            ..Default::default()
        })
        .await
    {
        Ok(workflows) => {
            for workflow in workflows.into_iter().take(100) {
                if cancellation.is_cancelled() || entries.len() >= MAX_QUICK_OPEN_ENTRIES {
                    break;
                }
                push_matching(
                    entries,
                    QuickOpenEntry {
                        label: workflow.title,
                        detail: format!(
                            "{} · {} {}",
                            text("Workflow"),
                            workflow.steps.len(),
                            text("steps")
                        ),
                        shortcut: None,
                        keywords: workflow.tags,
                        selection: Some(QuickOpenSelection::Workflow(workflow.id)),
                        disabled: false,
                    },
                    query,
                );
            }
        }
        Err(error) => statuses.push(source_error("Workflow catalog", &error)),
    }
}

fn source_error(english: &'static str, error: &AppError) -> QuickOpenSourceStatus {
    QuickOpenSourceStatus::Error(format!("{}: {}", text(english), crate::locale::static_text(error.public_message())))
}

#[cfg(test)]
#[path = "../../../tests/unit/quick_open_view.rs"]
mod tests;
