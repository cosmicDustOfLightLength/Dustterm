//! OSC 133 command blocks: queries and user actions.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::{ClipboardItem, Context, Entity, EntityId, Image, ImageFormat, Task, Window};
use dustterm_application::sessions::{
    CommandBlockOutputIncompleteReason, CommandBlockOutputSnapshot, CommandBlockOutputState,
    CommandBlockSnapshot, MAX_COMMAND_BLOCK_OUTPUT_BYTES,
};
use dustterm_domain::identity::SessionId;
use tokio_util::sync::CancellationToken;

use crate::features::commands::{CommandsView, SnippetCurrentCommandRequested};
use crate::features::terminal_tools::command_blocks::capture_revision_matches;
use crate::features::terminal_tools::{
    CommandBlockAction, CommandBlockContent, CommandBlockContentUnavailable, CommandBlockEvent,
    CommandBlockProjection, TerminalToolsEvent, TerminalToolsView,
};

use super::RootView;
use super::terminal_tools_runtime::{TerminalToolsOwner, owner_is_current, resolve_owner};

#[derive(Default)]
pub(super) struct CommandBlockRuntime {
    next_generation: u64,
    active: HashMap<RequestKey, ActiveRequest>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RequestKey {
    source_id: EntityId,
    session_id: SessionId,
    operation: RequestOperation,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum RequestOperation {
    Snapshot,
    Transcript(dustterm_application::sessions::CommandBlockId),
    SnippetPrefill(dustterm_application::sessions::CommandBlockId),
    ImageExport(dustterm_application::sessions::CommandBlockId),
}

struct ActiveRequest {
    owner: TerminalToolsOwner,
    generation: u64,
    cancellation: CancellationToken,
    _task: Option<Task<()>>,
}

#[derive(Clone)]
struct RequestTicket {
    key: RequestKey,
    owner: TerminalToolsOwner,
    generation: u64,
    cancellation: CancellationToken,
}

impl CommandBlockRuntime {
    fn begin(&mut self, owner: TerminalToolsOwner, operation: RequestOperation) -> RequestTicket {
        let key = RequestKey {
            source_id: owner.source_id,
            session_id: owner.session_id.clone(),
            operation,
        };
        if let Some(previous) = self.active.remove(&key) {
            previous.cancellation.cancel();
        }

        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let generation = self.next_generation;
        let cancellation = CancellationToken::new();
        self.active.insert(
            key.clone(),
            ActiveRequest {
                owner: owner.clone(),
                generation,
                cancellation: cancellation.clone(),
                _task: None,
            },
        );
        RequestTicket {
            key,
            owner,
            generation,
            cancellation,
        }
    }

    fn finish(&mut self, ticket: &RequestTicket) {
        if self.is_current(ticket) {
            self.active.remove(&ticket.key);
        }
    }

    fn install_task(&mut self, ticket: &RequestTicket, task: Task<()>) {
        if let Some(active) = self.current_mut(ticket) {
            active._task = Some(task);
        }
    }

    fn is_current(&self, ticket: &RequestTicket) -> bool {
        self.active.get(&ticket.key).is_some_and(|active| {
            active.generation == ticket.generation && active.owner == ticket.owner
        })
    }

    fn cancel_source_session(&mut self, source_id: EntityId, session_id: &SessionId) {
        self.active.retain(|key, active| {
            let keep = key.source_id != source_id || &key.session_id != session_id;
            if !keep {
                active.cancellation.cancel();
            }
            keep || matches!(key.operation, RequestOperation::SnippetPrefill(_))
        });
    }

    fn cancel_other_sessions(&mut self, source_id: EntityId, session_id: &SessionId) {
        self.active.retain(|key, active| {
            let keep = key.source_id != source_id || &key.session_id == session_id;
            if !keep {
                active.cancellation.cancel();
            }
            keep || matches!(key.operation, RequestOperation::SnippetPrefill(_))
        });
    }

    fn retain_live_blocks(
        &mut self,
        source_id: EntityId,
        session_id: &SessionId,
        live_blocks: &HashSet<dustterm_application::sessions::CommandBlockId>,
    ) {
        self.active.retain(|key, active| {
            let keep = if key.source_id != source_id || &key.session_id != session_id {
                true
            } else {
                match key.operation {
                    RequestOperation::Snapshot | RequestOperation::SnippetPrefill(_) => true,
                    RequestOperation::Transcript(block_id)
                    | RequestOperation::ImageExport(block_id) => live_blocks.contains(&block_id),
                }
            };
            if !keep {
                active.cancellation.cancel();
            }
            keep || matches!(key.operation, RequestOperation::SnippetPrefill(_))
        });
    }

    fn current_mut(&mut self, ticket: &RequestTicket) -> Option<&mut ActiveRequest> {
        self.active
            .get_mut(&ticket.key)
            .filter(|active| active.generation == ticket.generation && active.owner == ticket.owner)
    }
}

pub(super) fn refresh_from_event(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    session_id: SessionId,
    cx: &mut Context<RootView>,
) {
    let Some(owner) = resolve_owner(root, &source, &session_id, cx) else {
        root.command_block_runtime
            .cancel_source_session(source.entity_id(), &session_id);
        return;
    };
    root.command_block_runtime
        .cancel_other_sessions(source.entity_id(), &session_id);
    let ticket = root
        .command_block_runtime
        .begin(owner.clone(), RequestOperation::Snapshot);
    let sessions = root.services.sessions.clone();
    let executor = root.services.executor.clone();
    let callback_ticket = ticket.clone();
    let callback_owner = owner;
    let query_session = session_id.clone();
    let task_cancellation = ticket.cancellation.clone();

    let task = cx.spawn(async move |this, cx| {
        let service_session = query_session.clone();
        let result = executor
            .run_cancellable(
                task_cancellation,
                move |operation_cancellation| async move {
                    sessions
                        .command_block_snapshot(service_session, &operation_cancellation)
                        .await
                },
            )
            .await;
        let _ = this.update(cx, |root, cx| {
            if !root.command_block_runtime.is_current(&callback_ticket) {
                return;
            }
            if !owner_is_current(root, &callback_owner, cx) {
                return;
            }
            match result {
                Ok(snapshot) if snapshot_matches_session(&snapshot, &query_session) => {
                    let session_generation = snapshot.session_generation;
                    let revision = snapshot.revision;
                    let blocks = project_blocks(snapshot);
                    source.update(cx, |tools, cx| {
                        tools.set_command_blocks(
                            &query_session,
                            session_generation,
                            revision,
                            blocks,
                            cx,
                        );
                    });
                    let live_blocks = source
                        .read(cx)
                        .command_block_ids(cx)
                        .into_iter()
                        .collect::<HashSet<_>>();
                    root.command_block_runtime.retain_live_blocks(
                        source.entity_id(),
                        &query_session,
                        &live_blocks,
                    );
                    let expanded_blocks = source.read(cx).expanded_command_block_ids(cx);
                    for block_id in expanded_blocks {
                        request_transcript(
                            root,
                            callback_owner.clone(),
                            source.clone(),
                            query_session.clone(),
                            session_generation,
                            block_id,
                            cx,
                        );
                    }
                }
                Ok(_) => {
                    let message = crate::locale::text(
                        "Command-block snapshot belongs to a different session",
                    )
                    .to_string();
                    source.update(cx, |tools, cx| {
                        tools.set_command_block_snapshot_error(&query_session, message, cx)
                    });
                }
                Err(error) => {
                    let message = crate::locale::static_text(error.public_message()).to_owned();
                    source.update(cx, |tools, cx| {
                        tools.set_command_block_snapshot_error(&query_session, message.clone(), cx)
                    });
                    root.status = Some(message.into());
                }
            }
            cx.notify();
        });
    });
    root.command_block_runtime.install_task(&ticket, task);
}

pub(super) fn handle_event_from(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    event: &TerminalToolsEvent,
    _window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    let TerminalToolsEvent::CommandBlockAction {
        session_id,
        block_id,
        capture_revision,
        action,
    } = event
    else {
        return false;
    };
    let event = CommandBlockEvent {
        session_id: session_id.clone(),
        block_id: *block_id,
        capture_revision: *capture_revision,
        action: *action,
    };
    handle_action(root, source, event, cx);
    true
}

fn handle_action(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    event: CommandBlockEvent,
    cx: &mut Context<RootView>,
) {
    let Some(owner) = resolve_owner(root, &source, &event.session_id, cx) else {
        return;
    };
    let Some((bound_session, generation)) = source.read(cx).command_block_binding(cx) else {
        return;
    };
    if bound_session != event.session_id
        || !source.read(cx).contains_command_block(event.block_id, cx)
        || source
            .read(cx)
            .command_block_export_text(event.block_id, cx)
            .is_none()
            && !matches!(event.action, CommandBlockAction::ToggleExpanded { .. })
    {
        return;
    }

    if !matches!(event.action, CommandBlockAction::ToggleExpanded { .. })
        && !capture_revision_matches(
            event.capture_revision,
            source
                .read(cx)
                .command_block_export_revision(event.block_id, cx),
        )
    {
        set_notice(
            &source,
            &event,
            generation,
            Some(
                crate::locale::text("Command output changed; choose the action again").to_string(),
            ),
            cx,
        );
        return;
    }

    match event.action {
        CommandBlockAction::ToggleExpanded { expanded } => {
            if expanded {
                source.update(cx, |tools, cx| {
                    tools.set_command_block_content(
                        &event.session_id,
                        generation,
                        event.block_id,
                        CommandBlockContent::Loading,
                        cx,
                    );
                });
                request_transcript(
                    root,
                    owner,
                    source,
                    event.session_id,
                    generation,
                    event.block_id,
                    cx,
                );
            } else {
                root.command_block_runtime.active.retain(|key, active| {
                    let keep = key.source_id != owner.source_id
                        || key.session_id != event.session_id
                        || key.operation != RequestOperation::Transcript(event.block_id);
                    if !keep {
                        active.cancellation.cancel();
                    }
                    keep
                });
            }
        }
        CommandBlockAction::CopyText => {
            let Some(text) = source
                .read(cx)
                .command_block_export_text(event.block_id, cx)
            else {
                return;
            };
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            root.status = Some(crate::locale::text(
                "Command-block text was sent to the system clipboard",
            ));
            set_notice(&source, &event, generation, None, cx);
            cx.notify();
        }
        CommandBlockAction::CopyImage => {
            let Some(text) = source
                .read(cx)
                .command_block_export_text(event.block_id, cx)
            else {
                return;
            };
            request_image_export(root, owner, source, event, generation, text, cx);
        }
    }
}

pub(super) fn request_snippet_current_command(
    root: &mut RootView,
    commands: Entity<CommandsView>,
    event: SnippetCurrentCommandRequested,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let request_id = event.request_id;
    let reject = |commands: &Entity<CommandsView>, cx: &mut Context<RootView>, message: String| {
        commands.update(cx, |view, cx| {
            view.fail_snippet_current_command_request(request_id, message, cx);
        });
    };
    if root
        .commands_view
        .as_ref()
        .is_none_or(|current| current.entity_id() != commands.entity_id())
    {
        commands.update(cx, |view, cx| {
            view.cancel_pending_snippet_command_request(cx)
        });
        return;
    }
    let Some(target) = root.current_logs_target(cx) else {
        reject(
            &commands,
            cx,
            crate::locale::text("There is no terminal command block available.").to_string(),
        );
        return;
    };
    if target.binding() != &event.source.binding {
        reject(
            &commands,
            cx,
            crate::locale::text("The terminal target changed. Start the snippet again.")
                .to_string(),
        );
        return;
    }
    let session_id = event.source.binding.session_id.clone();
    let Some(source) = root.workspace_tools.get(&session_id).cloned() else {
        reject(
            &commands,
            cx,
            crate::locale::text("The current terminal tool view has closed. Try again.")
                .to_string(),
        );
        return;
    };
    let Some(owner) = resolve_owner(root, &source, &session_id, cx) else {
        reject(
            &commands,
            cx,
            crate::locale::text("The current terminal pane is no longer available. Try again.")
                .to_string(),
        );
        return;
    };
    let latest = source
        .read(cx)
        .latest_submitted_command_block(&session_id, cx);
    let Some(latest) = latest.filter(|block| {
        block.id == event.source.block_id
            && block.session_generation == event.source.session_generation
            && block.capture_revision == event.source.capture_revision
            && block.command == event.source.command
    }) else {
        reject(
            &commands,
            cx,
            crate::locale::text("The current command block changed. Start the snippet again.")
                .to_string(),
        );
        return;
    };

    let ticket = root
        .command_block_runtime
        .begin(owner.clone(), RequestOperation::SnippetPrefill(latest.id));
    let sessions = root.services.sessions.clone();
    let executor = root.services.executor.clone();
    let callback_ticket = ticket.clone();
    let callback_owner = owner;
    let callback_source = source;
    let callback_commands = commands;
    let query_session = session_id;
    let block_id = latest.id;
    let command = latest.command;
    let session_generation = event.source.session_generation;
    let capture_revision = event.source.capture_revision;
    let task_cancellation = ticket.cancellation.clone();

    let task = cx.spawn_in(window, async move |this, cx| {
        let service_session = query_session.clone();
        let result = executor
            .run_cancellable(
                task_cancellation,
                move |operation_cancellation| async move {
                    sessions
                        .command_block_output(
                            service_session,
                            block_id,
                            MAX_COMMAND_BLOCK_OUTPUT_BYTES,
                            &operation_cancellation,
                        )
                        .await
                },
            )
            .await;
        let _ = cx.update(|window, app| {
            let _ = this.update(app, |root, cx| {
                if !root.command_block_runtime.is_current(&callback_ticket) {
                    return;
                }
                root.command_block_runtime.finish(&callback_ticket);
                if root
                    .commands_view
                    .as_ref()
                    .is_none_or(|current| current.entity_id() != callback_commands.entity_id())
                {
                    callback_commands
                        .update(cx, |view, cx| view.cancel_pending_snippet_command_request(cx));
                    return;
                }
                if !owner_is_current(root, &callback_owner, cx) {
                    callback_commands.update(cx, |view, cx| {
                        view.fail_snippet_current_command_request(
                            request_id,
                            crate::locale::text(
                                "The original terminal target is no longer available. No snippet was created.",
                            )
                            .to_string(),
                            cx,
                        );
                    });
                    return;
                }
                let current_binding = callback_source.read(cx).command_block_binding(cx);
                if current_binding.as_ref().is_none_or(|(bound_session, bound_generation)| {
                    bound_session != &query_session || *bound_generation != session_generation
                }) || !callback_source.read(cx).contains_command_block(block_id, cx)
                {
                    callback_commands.update(cx, |view, cx| {
                        view.fail_snippet_current_command_request(
                            request_id,
                            crate::locale::text(
                                "The original command block is no longer available. No snippet was created.",
                            )
                            .to_string(),
                            cx,
                        );
                    });
                    return;
                }
                match result {
                    Ok(snapshot) => match snippet_command_block_text(
                        snapshot,
                        &query_session,
                        block_id,
                        session_generation,
                        capture_revision,
                        &command,
                    ) {
                        Ok(text) => {
                            callback_commands.update(cx, |view, cx| {
                                view.complete_snippet_current_command_request(
                                    request_id,
                                    text,
                                    window,
                                    cx,
                                );
                            });
                        }
                        Err(message) => {
                            callback_commands.update(cx, |view, cx| {
                                view.fail_snippet_current_command_request(
                                    request_id,
                                    message,
                                    cx,
                                );
                            });
                        }
                    },
                    Err(error) => {
                        callback_commands.update(cx, |view, cx| {
                            view.fail_snippet_current_command_request(
                                request_id,
                                crate::locale::static_text(error.public_message()).to_owned(),
                                cx,
                            );
                        });
                    }
                }
            });
        });
    });
    root.command_block_runtime.install_task(&ticket, task);
}

fn snippet_command_block_text(
    snapshot: CommandBlockOutputSnapshot,
    session_id: &SessionId,
    block_id: dustterm_application::sessions::CommandBlockId,
    session_generation: u64,
    expected_capture_revision: Option<u64>,
    command: &str,
) -> Result<String, String> {
    if &snapshot.session_id != session_id
        || snapshot.block_id != block_id
        || block_id.session_generation != session_generation
    {
        return Err(
            crate::locale::text("The command output identity changed. Try again.").to_string(),
        );
    }
    if expected_capture_revision.is_some_and(|expected| snapshot.capture_revision != Some(expected))
    {
        return Err(crate::locale::text(
            "The command output changed before it could be read. Start the snippet again.",
        )
        .to_string());
    }
    if snapshot.truncated {
        return Err(crate::locale::text(
            "The current command output exceeds the retained range. No snippet was created.",
        )
        .to_string());
    }
    let output = match snapshot.state {
        CommandBlockOutputState::NotCaptured => {
            return Err(crate::locale::text(
                "The current command output is unavailable. No snippet was created.",
            )
            .to_string());
        }
        CommandBlockOutputState::Evicted => {
            return Err(crate::locale::text(
                "The current command output has expired. No snippet was created.",
            )
            .to_string());
        }
        CommandBlockOutputState::Capturing
        | CommandBlockOutputState::Complete { .. }
        | CommandBlockOutputState::Incomplete(_) => snapshot.text,
    }
    .ok_or_else(|| {
        crate::locale::text(
            "The current command output text is unavailable. No snippet was created.",
        )
        .to_string()
    })?;
    Ok(main_command_block_text(command, output.as_str()))
}

fn main_command_block_text(command: &str, output: &str) -> String {
    const MAIN_OUTPUT_MAX_CHARS: usize = 128_000;
    let tail_start = output.chars().count().saturating_sub(MAIN_OUTPUT_MAX_CHARS);
    let output_tail = output
        .char_indices()
        .nth(tail_start)
        .map_or(output, |(index, _)| &output[index..]);
    let combined = format!("$ {command}\n{output_tail}");
    let mut cleaned = String::with_capacity(combined.len());
    for line in combined.split_inclusive('\n') {
        let (content, newline) = line
            .strip_suffix('\n')
            .map_or((line, false), |content| (content, true));
        cleaned
            .push_str(content.trim_end_matches(|character: char| {
                character.is_whitespace() && character != '\t'
            }));
        if newline {
            cleaned.push('\n');
        }
    }
    cleaned.trim_end().to_owned()
}

fn request_transcript(
    root: &mut RootView,
    owner: TerminalToolsOwner,
    source: Entity<TerminalToolsView>,
    session_id: SessionId,
    session_generation: u64,
    block_id: dustterm_application::sessions::CommandBlockId,
    cx: &mut Context<RootView>,
) {
    let Some((bound_session, bound_generation)) = source.read(cx).command_block_binding(cx) else {
        return;
    };
    if owner.session_id != session_id
        || bound_session != session_id
        || bound_generation != session_generation
        || !source.read(cx).contains_command_block(block_id, cx)
        || !source.read(cx).command_block_is_expanded(block_id, cx)
    {
        return;
    }

    let ticket = root
        .command_block_runtime
        .begin(owner.clone(), RequestOperation::Transcript(block_id));
    let sessions = root.services.sessions.clone();
    let executor = root.services.executor.clone();
    let callback_ticket = ticket.clone();
    let callback_owner = owner;
    let callback_source = source.clone();
    let query_session = session_id.clone();
    let task_cancellation = ticket.cancellation.clone();

    let task = cx.spawn(async move |this, cx| {
        let service_session = query_session.clone();
        let result = executor
            .run_cancellable(
                task_cancellation,
                move |operation_cancellation| async move {
                    sessions
                        .command_block_output(
                            service_session,
                            block_id,
                            MAX_COMMAND_BLOCK_OUTPUT_BYTES,
                            &operation_cancellation,
                        )
                        .await
                },
            )
            .await;
        let _ = this.update(cx, |root, cx| {
            if !root.command_block_runtime.is_current(&callback_ticket)
                || !owner_is_current(root, &callback_owner, cx)
            {
                return;
            }
            let Some((bound_session, bound_generation)) =
                callback_source.read(cx).command_block_binding(cx)
            else {
                return;
            };
            if bound_session != query_session
                || bound_generation != session_generation
                || !callback_source
                    .read(cx)
                    .contains_command_block(block_id, cx)
                || !callback_source
                    .read(cx)
                    .command_block_is_expanded(block_id, cx)
            {
                return;
            }

            match result {
                Ok(snapshot) => {
                    let Some(content) = project_command_block_output(
                        snapshot,
                        &query_session,
                        session_generation,
                        block_id,
                    ) else {
                        return;
                    };
                    callback_source.update(cx, |tools, cx| {
                        tools.set_command_block_content(
                            &query_session,
                            session_generation,
                            block_id,
                            content,
                            cx,
                        );
                    });
                }
                Err(error) => {
                    callback_source.update(cx, |tools, cx| {
                        tools.set_command_block_content(
                            &query_session,
                            session_generation,
                            block_id,
                            CommandBlockContent::Unavailable(
                                CommandBlockContentUnavailable::QueryFailed(
                                    crate::locale::static_text(error.public_message()).to_owned(),
                                ),
                            ),
                            cx,
                        );
                    });
                }
            }
            cx.notify();
        });
    });
    root.command_block_runtime.install_task(&ticket, task);
}

fn project_command_block_output(
    snapshot: CommandBlockOutputSnapshot,
    session_id: &SessionId,
    session_generation: u64,
    block_id: dustterm_application::sessions::CommandBlockId,
) -> Option<CommandBlockContent> {
    if &snapshot.session_id != session_id
        || snapshot.block_id != block_id
        || block_id.session_generation != session_generation
    {
        return None;
    }

    let capture_revision = snapshot.capture_revision;
    let text = snapshot.text.map(|text| text.as_str().to_owned());
    let truncated = snapshot.truncated;
    Some(match snapshot.state {
        CommandBlockOutputState::NotCaptured => {
            CommandBlockContent::Unavailable(CommandBlockContentUnavailable::NotCaptured)
        }
        CommandBlockOutputState::Capturing => match text {
            Some(text) => CommandBlockContent::Available {
                text,
                capture_revision,
                truncated,
                complete: false,
            },
            None => CommandBlockContent::Loading,
        },
        CommandBlockOutputState::Complete { .. } => match text {
            Some(text) => CommandBlockContent::Available {
                text,
                capture_revision,
                truncated,
                complete: true,
            },
            None => {
                CommandBlockContent::Unavailable(CommandBlockContentUnavailable::CaptureUnavailable)
            }
        },
        CommandBlockOutputState::Incomplete(reason) => match text {
            Some(text) => CommandBlockContent::Incomplete {
                text,
                capture_revision,
                reason: incomplete_output_label(reason),
                truncated,
            },
            None => CommandBlockContent::Unavailable(CommandBlockContentUnavailable::Incomplete(
                incomplete_output_label(reason),
            )),
        },
        CommandBlockOutputState::Evicted => {
            CommandBlockContent::Unavailable(CommandBlockContentUnavailable::Evicted)
        }
    })
}

fn incomplete_output_label(reason: CommandBlockOutputIncompleteReason) -> String {
    match reason {
        CommandBlockOutputIncompleteReason::Superseded => {
            crate::locale::text("Superseded by a later command").to_string()
        }
        CommandBlockOutputIncompleteReason::Closed => {
            crate::locale::text("Session closed").to_string()
        }
        CommandBlockOutputIncompleteReason::Disconnected => {
            crate::locale::text("Connection disconnected").to_string()
        }
        CommandBlockOutputIncompleteReason::Reconnected => {
            crate::locale::text("Session reconnected").to_string()
        }
    }
}

fn request_image_export(
    root: &mut RootView,
    owner: TerminalToolsOwner,
    source: Entity<TerminalToolsView>,
    event: CommandBlockEvent,
    session_generation: u64,
    text: String,
    cx: &mut Context<RootView>,
) {
    let ticket = root
        .command_block_runtime
        .begin(owner.clone(), RequestOperation::ImageExport(event.block_id));
    let background = cx.background_executor().clone();
    let callback_ticket = ticket.clone();
    let callback_owner = owner;
    let callback_source = source.clone();
    let callback_event = event.clone();
    let task = cx.spawn(async move |this, cx| {
        let render_text = text.clone();
        let encoded = background
            .spawn(async move {
                let renderer = gpui_kit::SvgRenderer::new(Arc::new(()));
                crate::features::terminal_tools::command_blocks::image_export::encode_command_block_png(
                    &render_text,
                    &renderer,
                )
            })
            .await;
        let _ = this.update(cx, |root, cx| {
            if !root.command_block_runtime.is_current(&callback_ticket) {
                return;
            }
            if !owner_is_current(root, &callback_owner, cx) {
                return;
            }
            callback_source.update(cx, |tools, cx| {
                if tools.command_block_binding(cx).is_none_or(|(session, generation)| {
                    session != callback_event.session_id || generation != session_generation
                }) || !capture_revision_matches(
                    callback_event.capture_revision,
                    tools.command_block_export_revision(callback_event.block_id, cx),
                ) {
                    return;
                }
                match encoded {
                    Ok(png) => {
                        let image = Image::from_bytes(ImageFormat::Png, png);
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                        tools.set_command_block_notice(
                            &callback_event.session_id,
                            session_generation,
                            callback_event.block_id,
                            Some(
                                crate::locale::text(
                                    "PNG image was sent to the system clipboard",
                                )
                                .to_string(),
                            ),
                            cx,
                        );
                    }
                    Err(_) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        tools.set_command_block_notice(
                            &callback_event.session_id,
                            session_generation,
                            callback_event.block_id,
                            Some(
                                crate::locale::text(
                                    "Image generation failed; copied text instead",
                                )
                                .to_string(),
                            ),
                            cx,
                        );
                    }
                }
            });
            cx.notify();
        });
    });
    root.command_block_runtime.install_task(&ticket, task);
}

fn set_notice(
    source: &Entity<TerminalToolsView>,
    event: &CommandBlockEvent,
    generation: u64,
    message: Option<String>,
    cx: &mut Context<RootView>,
) {
    source.update(cx, |tools, cx| {
        tools.set_command_block_notice(&event.session_id, generation, event.block_id, message, cx);
    });
}

fn project_blocks(snapshot: CommandBlockSnapshot) -> Vec<CommandBlockProjection> {
    snapshot
        .blocks
        .into_iter()
        .map(|block| CommandBlockProjection {
            id: block.id,
            command: block.command,
            state: block.state,
            content: CommandBlockContent::NotRequested,
        })
        .collect()
}

fn snapshot_matches_session(snapshot: &CommandBlockSnapshot, session_id: &SessionId) -> bool {
    if &snapshot.session_id != session_id {
        return false;
    }
    let mut seen = HashSet::with_capacity(snapshot.blocks.len());
    snapshot.blocks.iter().all(|block| {
        block.id.session_generation == snapshot.session_generation && seen.insert(block.id)
    })
}

#[cfg(test)]
#[path = "../../tests/unit/root_command_blocks.rs"]
mod tests;
