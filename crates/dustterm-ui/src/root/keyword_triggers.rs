//! Keyword actions with a shared limit, so tabs and notifications do not repeat.

use std::collections::HashMap;

use gpui_kit::Context;
use dustterm_application::{
    platform::DesktopNotificationEvent,
    preferences::{TerminalKeywordHighlightSettings, settings::TerminalKeywordTriggerAction},
    sessions::{RenderSnapshotRequest, TerminalCommandContext, UiSessionBinding},
};
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use dustterm_terminal::snapshot::RenderSnapshot;

use super::RootView;
use crate::features::terminal_tools::keywords::{KeywordTrigger, KeywordTriggerTracker};

fn snapshot_binding_is_stale(
    current: Option<&UiSessionBinding>,
    incoming: &UiSessionBinding,
) -> bool {
    current.is_some_and(|current| {
        current != incoming && incoming.session_generation < current.session_generation
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct KeywordScreenState {
    session_id: SessionId,
    screen_epoch: u64,
    grid_epoch: Option<u64>,
    alternate_screen: bool,
}

impl KeywordScreenState {
    fn matches(&self, current: &Self) -> bool {
        self.session_id == current.session_id
            && self.screen_epoch == current.screen_epoch
            && self.alternate_screen == current.alternate_screen
            && match (self.grid_epoch, current.grid_epoch) {
                (Some(expected), Some(current)) => expected == current,
                _ => true,
            }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct KeywordScreenIdentity {
    owner: SessionOwner,
    session_generation: u64,
    screen: KeywordScreenState,
}

impl KeywordScreenIdentity {
    fn from_binding_snapshot(binding: &UiSessionBinding, snapshot: &RenderSnapshot) -> Self {
        Self::from_parts(
            binding,
            KeywordScreenState {
                session_id: binding.session_id.clone(),
                screen_epoch: snapshot.modes.screen_epoch,
                grid_epoch: Some(snapshot.grid_epoch),
                alternate_screen: snapshot.modes.alternate_screen,
            },
        )
    }

    fn from_binding_watermark(
        binding: &UiSessionBinding,
        watermark: &KeywordScreenWatermark,
    ) -> Self {
        Self::from_parts(
            binding,
            KeywordScreenState {
                session_id: watermark.session_id.clone(),
                screen_epoch: watermark.screen_epoch,
                grid_epoch: Some(watermark.grid_epoch),
                alternate_screen: watermark.alternate_screen,
            },
        )
    }

    fn from_watermark(watermark: &KeywordScreenWatermark, binding: &UiSessionBinding) -> Self {
        Self::from_binding_watermark(binding, watermark)
    }

    fn from_terminal_context(context: &TerminalCommandContext) -> Self {
        Self {
            owner: context.owner.clone(),
            session_generation: context.session_generation,
            screen: KeywordScreenState {
                session_id: context.session_id.clone(),
                screen_epoch: context.screen_epoch,
                grid_epoch: None,
                alternate_screen: context.alternate_screen,
            },
        }
    }

    fn from_parts(binding: &UiSessionBinding, screen: KeywordScreenState) -> Self {
        Self {
            owner: binding.owner.clone(),
            session_generation: binding.session_generation,
            screen,
        }
    }

    fn matches(&self, current: &Self) -> bool {
        self.owner == current.owner
            && self.session_generation == current.session_generation
            && self.screen.matches(&current.screen)
    }
}

fn keyword_notification_screen_is_current(
    target: &KeywordScreenIdentity,
    current: &TerminalCommandContext,
) -> bool {
    target.matches(&KeywordScreenIdentity::from_terminal_context(current))
}

#[derive(Clone)]
struct KeywordScreenWatermark {
    session_id: SessionId,
    #[allow(
        dead_code)]
    revision: u64,
    grid_epoch: u64,
    screen_epoch: u64,
    alternate_screen: bool,
}

impl KeywordScreenWatermark {
    fn from_snapshot(snapshot: &RenderSnapshot) -> Self {
        Self {
            session_id: snapshot.session_id.clone(),
            revision: snapshot.revision,
            grid_epoch: snapshot.grid_epoch,
            screen_epoch: snapshot.modes.screen_epoch,
            alternate_screen: snapshot.modes.alternate_screen,
        }
    }

    #[allow(
        dead_code)]
    fn supersedes(&self, incoming: &RenderSnapshot) -> bool {
        self.supersedes_watermark(&Self::from_snapshot(incoming))
    }

    #[allow(
        dead_code)]
    fn supersedes_watermark(&self, incoming: &Self) -> bool {
        if self.session_id != incoming.session_id {
            return false;
        }
        let incoming_state = KeywordScreenState {
            session_id: incoming.session_id.clone(),
            screen_epoch: incoming.screen_epoch,
            grid_epoch: Some(incoming.grid_epoch),
            alternate_screen: incoming.alternate_screen,
        };
        let current_state = KeywordScreenState {
            session_id: self.session_id.clone(),
            screen_epoch: self.screen_epoch,
            grid_epoch: Some(self.grid_epoch),
            alternate_screen: self.alternate_screen,
        };
        !incoming_state.matches(&current_state)
    }
}

struct KeywordResultContext {
    settings_changed: bool,
    session_current: bool,
    observed_newer_output: bool,
    installed_binding: Option<UiSessionBinding>,
    latest_observed: Option<KeywordScreenWatermark>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KeywordSnapshotDisposition {
    Accept,
    Drop,
    Retry,
}

#[derive(Default)]
pub(super) struct KeywordTriggerRuntime {
    sessions: HashMap<SessionId, KeywordSession>,
    next_request: u64,
}

#[derive(Default)]
pub(super) struct KeywordSession {
    binding: Option<UiSessionBinding>,
    tracker: KeywordTriggerTracker,
    request: Option<u64>,
    dirty: bool,
}

impl KeywordSession {
    fn begin_request(&mut self, request: u64) -> bool {
        if self.request.is_some() {
            self.dirty = true;
            return false;
        }
        self.request = Some(request);
        self.dirty = false;
        true
    }

    fn observe_new_output(&mut self) {
        self.dirty = true;
    }

    fn complete_request(&mut self, request: u64) -> Option<bool> {
        if self.request != Some(request) {
            return None;
        }
        self.request = None;
        Some(std::mem::take(&mut self.dirty))
    }

    fn snapshot_disposition(
        &self,
        context: &KeywordResultContext,
        binding: &UiSessionBinding,
        snapshot: &RenderSnapshot,
    ) -> KeywordSnapshotDisposition {
        if !context.session_current || snapshot.session_id != binding.session_id {
            return KeywordSnapshotDisposition::Drop;
        }
        if let Some(installed) = context.installed_binding.as_ref()
            && installed != binding
        {
            if installed.session_id != binding.session_id || installed.owner != binding.owner {
                return KeywordSnapshotDisposition::Drop;
            }
            return if installed.session_generation > binding.session_generation {
                KeywordSnapshotDisposition::Retry
            } else {
                KeywordSnapshotDisposition::Drop
            };
        }
        if snapshot_binding_is_stale(self.binding.as_ref(), binding) {
            return KeywordSnapshotDisposition::Drop;
        }
        if context.settings_changed {
            return KeywordSnapshotDisposition::Retry;
        }
        let target = KeywordScreenIdentity::from_binding_snapshot(binding, snapshot);
        if let Some(latest) = context.latest_observed.as_ref() {
            let current = KeywordScreenIdentity::from_watermark(latest, binding);
            if !target.matches(&current) {
                return KeywordSnapshotDisposition::Retry;
            }
        } else if context.observed_newer_output {
            return KeywordSnapshotDisposition::Retry;
        }
        KeywordSnapshotDisposition::Accept
    }

    fn evaluate_snapshot(
        &mut self,
        settings: &TerminalKeywordHighlightSettings,
        context: &KeywordResultContext,
        binding: &UiSessionBinding,
        snapshot: &RenderSnapshot,
    ) -> Result<(KeywordSnapshotDisposition, Vec<KeywordTrigger>), String> {
        let disposition = self.snapshot_disposition(context, binding, snapshot);
        if disposition != KeywordSnapshotDisposition::Accept {
            return Ok((disposition, Vec::new()));
        }
        if self
            .binding
            .as_ref()
            .is_some_and(|current| current != binding)
        {
            self.tracker = KeywordTriggerTracker::default();
        }
        self.binding = Some(binding.clone());
        let events = self.tracker.observe(settings, snapshot)?;
        Ok((KeywordSnapshotDisposition::Accept, events))
    }
}

impl RootView {
    pub(super) fn seed_keyword_trigger_snapshot(
        &mut self,
        session_id: &SessionId,
        snapshot: &dustterm_terminal::snapshot::RenderSnapshot,
        cx: &mut Context<Self>,
    ) {
        let Some(settings) = self
            .settings_snapshot
            .as_ref()
            .map(|settings| &settings.terminal.keyword_highlights)
        else {
            return;
        };
        if !settings.enabled
            || !settings.rules.iter().any(|rule| {
                rule.enabled && rule.trigger_action != TerminalKeywordTriggerAction::None
            })
        {
            return;
        }
        let state = self
            .keyword_triggers
            .sessions
            .entry(session_id.clone())
            .or_default();
        if let Err(error) = state.tracker.observe(settings, snapshot) {
            self.status = Some(error.into());
            cx.notify();
        }
    }

    pub(super) fn request_keyword_trigger_snapshot(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let Some(settings) = self
            .settings_snapshot
            .as_ref()
            .map(|settings| settings.terminal.keyword_highlights.clone())
        else {
            return;
        };
        if !settings.enabled
            || !settings.rules.iter().any(|rule| {
                rule.enabled && rule.trigger_action != TerminalKeywordTriggerAction::None
            })
            || self.workspace_runtime.session_for_pane(&pane_id) != Some(&session_id)
        {
            return;
        }
        let state = self
            .keyword_triggers
            .sessions
            .entry(session_id.clone())
            .or_default();
        if state.request.is_some() {
            state.observe_new_output();
            return;
        }
        self.keyword_triggers.next_request =
            self.keyword_triggers.next_request.wrapping_add(1).max(1);
        let request = self.keyword_triggers.next_request;
        if !state.begin_request(request) {
            return;
        }
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let query_session = session_id.clone();
        let owner = SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        };
        cx.spawn(async move |root, cx| {
            let result = executor
                .run(move |_| async move {
                    let context = sessions
                        .terminal_command_context(query_session.clone())
                        .await?;
                    if context.session_id != query_session || context.owner != owner {
                        return Err(dustterm_application::AppError::conflict(
                            "The terminal keyword target changed",
                        ));
                    }
                    let binding = UiSessionBinding {
                        session_id: query_session.clone(),
                        owner,
                        session_generation: context.session_generation,
                    };
                    let snapshot = sessions
                        .render_snapshot_ui(binding.clone(), RenderSnapshotRequest::default())
                        .await?;
                    let latest = sessions.terminal_command_context(query_session).await?;
                    let target = KeywordScreenIdentity::from_binding_snapshot(&binding, &snapshot);
                    if !target.matches(&KeywordScreenIdentity::from_terminal_context(&latest)) {
                        return Err(dustterm_application::AppError::conflict(
                            "The terminal keyword screen state changed",
                        ));
                    }
                    Ok((binding, snapshot))
                })
                .await;
            let _ = root.update(cx, |root, cx| {
                if root.workspace_runtime.session_for_pane(&pane_id) != Some(&session_id) {
                    root.keyword_triggers.sessions.remove(&session_id);
                    return;
                }
                let installed_binding = root.terminal_view_bindings.get(&session_id).cloned();
                let latest_observed = root
                    .snapshot_for_session(&session_id)
                    .map(KeywordScreenWatermark::from_snapshot);
                let session_current = root
                    .workspace_runtime
                    .snapshot_session_is_current(&pane_id, &session_id);
                let settings_changed = root
                    .settings_snapshot
                    .as_ref()
                    .map(|current| &current.terminal.keyword_highlights)
                    != Some(&settings);
                let Some(state) = root.keyword_triggers.sessions.get_mut(&session_id) else {
                    return;
                };
                let Some(observed_newer_output) = state.complete_request(request) else {
                    return;
                };
                let mut dirty = observed_newer_output || settings_changed;
                let mut accepted_binding = None;
                let mut accepted_watermark = None;
                let events = match result {
                    Ok((binding, snapshot)) => {
                        let context = KeywordResultContext {
                            settings_changed,
                            session_current,
                            observed_newer_output,
                            installed_binding,
                            latest_observed,
                        };
                        match state.evaluate_snapshot(&settings, &context, &binding, &snapshot) {
                            Ok((KeywordSnapshotDisposition::Accept, events)) => {
                                accepted_watermark =
                                    Some(KeywordScreenWatermark::from_snapshot(&snapshot));
                                accepted_binding = Some(binding);
                                events
                            }
                            Ok((KeywordSnapshotDisposition::Retry, _)) => {
                                dirty = true;
                                Vec::new()
                            }
                            Ok((KeywordSnapshotDisposition::Drop, _)) => {
                                dirty = false;
                                Vec::new()
                            }
                            Err(error) => {
                                root.status = Some(error.into());
                                Vec::new()
                            }
                        }
                    }
                    Err(error)
                        if matches!(
                            error.public_code(),
                            dustterm_application::PublicErrorCode::Cancelled
                                | dustterm_application::PublicErrorCode::Conflict
                                | dustterm_application::PublicErrorCode::NotFound
                        ) =>
                    {
                        tracing::debug!(
                            event = "KEYWORD_SNAPSHOT_STALE",
                            code = error.public_code().as_str()
                        );
                        if matches!(
                            error.public_code(),
                            dustterm_application::PublicErrorCode::Cancelled
                                | dustterm_application::PublicErrorCode::NotFound
                        ) {
                            dirty = false;
                        }
                        Vec::new()
                    }
                    Err(error) => {
                        root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                        Vec::new()
                    }
                };
                if let (Some(binding), Some(watermark)) = (accepted_binding, accepted_watermark) {
                    root.deliver_keyword_triggers(&tab_id, &binding, &watermark, events, cx);
                }
                if dirty {
                    root.request_keyword_trigger_snapshot(tab_id, pane_id, session_id, cx);
                }
            });
        })
        .detach();
    }

    fn deliver_keyword_triggers(
        &mut self,
        tab_id: &TabId,
        binding: &UiSessionBinding,
        accepted: &KeywordScreenWatermark,
        events: Vec<KeywordTrigger>,
        cx: &mut Context<Self>,
    ) {
        let SessionOwner::Ui { pane_id, .. } = &binding.owner else {
            return;
        };
        if !self
            .workspace_runtime
            .snapshot_session_is_current(pane_id, &binding.session_id)
        {
            return;
        }
        let screen_target = KeywordScreenIdentity::from_binding_watermark(binding, accepted);
        if self
            .snapshot_for_session(&binding.session_id)
            .is_some_and(|current| {
                let current = KeywordScreenWatermark::from_snapshot(current);
                !screen_target.matches(&KeywordScreenIdentity::from_watermark(&current, binding))
            })
        {
            return;
        }
        for event in events {
            match event.action {
                TerminalKeywordTriggerAction::TabBadge => self
                    .workspace_tabs_view
                    .update(cx, |tabs, cx| tabs.mark_background_attention(tab_id, cx)),
                TerminalKeywordTriggerAction::Notify => {
                    let Some(notifications) = self.services.notifications.clone() else {
                        continue;
                    };
                    let executor = self.services.executor.clone();
                    let sessions = self.services.sessions.clone();
                    let screen_target = screen_target.clone();
                    let rule_id = event.rule_id;
                    let title = crate::locale::text("Terminal keyword").to_string();
                    let body = crate::locale::text(format!(
                        "Terminal output matched keyword rule {rule_id}."
                    ))
                    .to_string();
                    cx.spawn(async move |_, _| {
                        let result = executor
                            .run(move |_| async move {
                                let current = sessions
                                    .terminal_command_context(
                                        screen_target.screen.session_id.clone(),
                                    )
                                    .await?;
                                if !keyword_notification_screen_is_current(&screen_target, &current)
                                {
                                    return Err(dustterm_application::AppError::cancelled(
                                        "The terminal keyword screen generation changed",
                                    ));
                                }
                                let visibility = notifications.window_visibility()?;
                                notifications
                                    .notify(
                                        DesktopNotificationEvent::TerminalNotification {
                                            session_id: screen_target.screen.session_id,
                                            title: Some(title),
                                            body,
                                        },
                                        visibility,
                                    )
                                    .await?;
                                Ok(())
                            })
                            .await;
                        if let Err(error) = result {
                            tracing::warn!(
                                event = "KEYWORD_NOTIFICATION_FAILED",
                                code = error.public_code().as_str()
                            );
                        }
                    })
                    .detach();
                }
                TerminalKeywordTriggerAction::None => {}
            }
        }
    }

    pub(super) fn take_keyword_state_for_binding(
        &mut self,
        binding: &UiSessionBinding,
    ) -> Option<KeywordSession> {
        self.keyword_triggers
            .sessions
            .remove(&binding.session_id)
            .filter(|state| {
                state
                    .binding
                    .as_ref()
                    .is_none_or(|current| current == binding)
            })
    }

    pub(super) fn restore_keyword_state(
        &mut self,
        session_id: SessionId,
        state: Option<KeywordSession>,
    ) {
        if let Some(state) = state {
            self.keyword_triggers.sessions.insert(session_id, state);
        }
    }

    pub(super) fn invalidate_keyword_triggers(&mut self, session_id: &SessionId) {
        self.keyword_triggers.sessions.remove(session_id);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/keyword_triggers_root.rs"]
mod tests;
