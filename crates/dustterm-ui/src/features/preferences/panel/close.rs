//! Leaving the settings and dropping a draft.

use super::{LeaveConfirmation, PreferencesEvent, PreferencesPanel};
use crate::features::preferences::{CloseRequest, ConfigDraft, DraftStatus};
use gpui_kit::{Context, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseGateAction {
    Wait,
    ConfirmDiscard,
    Proceed,
}

fn close_gate_action(
    settings: CloseRequest,
    profile: CloseRequest,
    staged_inputs: bool,
) -> CloseGateAction {
    if settings == CloseRequest::WaitForSave || profile == CloseRequest::WaitForSave {
        CloseGateAction::Wait
    } else if settings == CloseRequest::ConfirmDiscard
        || profile == CloseRequest::ConfirmDiscard
        || staged_inputs
    {
        CloseGateAction::ConfirmDiscard
    } else {
        CloseGateAction::Proceed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuitDeferral {
    ProfileOperation,
    VaultOperation,
    Saving,
    OutcomeUnknown,
}

fn should_flush_settings_before_close(
    status: Option<DraftStatus>,
    dirty: bool,
    has_input_errors: bool,
) -> bool {
    dirty && !has_input_errors && matches!(status, Some(DraftStatus::Ready | DraftStatus::Failed))
}

fn quit_deferral(
    profile_operation_running: bool,
    vault_busy: bool,
    settings_status: Option<DraftStatus>,
    profile_status: Option<DraftStatus>,
) -> Option<QuitDeferral> {
    if profile_operation_running {
        return Some(QuitDeferral::ProfileOperation);
    }
    if vault_busy {
        return Some(QuitDeferral::VaultOperation);
    }
    if [settings_status, profile_status].contains(&Some(DraftStatus::OutcomeUnknown)) {
        return Some(QuitDeferral::OutcomeUnknown);
    }
    if [settings_status, profile_status].contains(&Some(DraftStatus::Saving)) {
        return Some(QuitDeferral::Saving);
    }
    None
}

impl PreferencesPanel {
    pub fn request_close(&mut self, cx: &mut Context<Self>) {
        if self.has_leave_confirmation() {
            return;
        }
        self.cancel_profile_scan();
        self.cancel_shortcut_capture(cx);
        self.screen_color_sampling.cancel();
        let profile_close = self
            .profile_draft
            .as_mut()
            .map(ConfigDraft::request_close)
            .unwrap_or(CloseRequest::CloseNow);
        self.flush_settings_before_close(cx);
        match close_gate_action(
            CloseRequest::CloseNow,
            profile_close,
            self.keyword_editor.has_unsaved_drafts(),
        ) {
            CloseGateAction::Wait => {
                let outcome_unknown = self
                    .settings
                    .as_ref()
                    .is_some_and(|draft| draft.status() == DraftStatus::OutcomeUnknown)
                    || self
                        .profile_draft
                        .as_ref()
                        .is_some_and(|draft| draft.status() == DraftStatus::OutcomeUnknown);
                self.status = Some(if outcome_unknown {
                    crate::locale::text(
                        "The write result is not confirmed. Read the configuration back before leaving.",
                    )
                    .to_string()
                } else {
                    crate::locale::text("Wait for the save to finish before leaving Preferences.")
                        .to_string()
                });
            }
            CloseGateAction::ConfirmDiscard => {
                if !self.close_confirmation {
                    self.close_confirmation = true;
                    self.schedule_leave_confirmation_focus(LeaveConfirmation::Close, cx);
                }
            }
            CloseGateAction::Proceed => self.emit_leave_event(cx),
        }
        cx.notify();
    }

    fn flush_settings_before_close(&mut self, cx: &mut Context<Self>) {
        let should_flush = should_flush_settings_before_close(
            self.settings.as_ref().map(ConfigDraft::status),
            self.settings.as_ref().is_some_and(ConfigDraft::is_dirty),
            !self.settings_input_errors.is_empty(),
        );
        if should_flush {
            self.save_settings(cx);
        }
    }

    pub(super) fn emit_leave_event(&mut self, cx: &mut Context<Self>) {
        self.theme_import_generation = self.theme_import_generation.wrapping_add(1);
        self.theme_import_loading = false;
        self.theme_import_error = None;
        self.cancel_shortcut_capture(cx);
        self.discard_pending_keyword_rule();
        cx.emit(PreferencesEvent::CloseRequested);
    }

    pub(in crate::features::preferences) fn cancel_close(&mut self, cx: &mut Context<Self>) {
        let was_open = self.close_confirmation;
        self.close_confirmation = false;
        if let Some(draft) = self.settings.as_mut()
            && draft.close_confirmation_open()
        {
            let _ = draft.cancel_close();
        }
        if let Some(draft) = self.profile_draft.as_mut()
            && draft.close_confirmation_open()
        {
            let _ = draft.cancel_close();
        }
        if was_open {
            self.restore_leave_confirmation_focus(LeaveConfirmation::Close, cx);
        }
        cx.notify();
    }

    pub(in crate::features::preferences) fn discard_and_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_confirmation = false;
        cx.emit(PreferencesEvent::LeaveConfirmationChanged);
        if let Some(draft) = self.settings.as_mut() {
            if draft.close_confirmation_open() {
                let _ = draft.discard_and_close();
            } else {
                let _ = draft.discard_changes();
            }
        }
        if let Some(draft) = self.profile_draft.as_mut() {
            if draft.close_confirmation_open() {
                let _ = draft.discard_and_close();
            } else {
                let _ = draft.discard_changes();
            }
        }
        self.clear_keyword_preset_state();
        self.restore_form_inputs(window, cx);
        self.emit_leave_event(cx);
    }

    pub fn request_quit(&mut self, cx: &mut Context<Self>) -> bool {
        self.cancel_profile_scan();
        self.cancel_shortcut_capture(cx);
        self.screen_color_sampling.cancel();
        let should_flush_settings = self.settings.as_ref().is_some_and(|draft| {
            draft.is_dirty() && matches!(draft.status(), DraftStatus::Ready | DraftStatus::Failed)
        }) && self.settings_input_errors.is_empty();
        if should_flush_settings {
            self.save_settings(cx);
        }
        let settings_status = self.settings.as_ref().map(ConfigDraft::status);
        let profile_status = if self.profile_scan.requires_readback {
            Some(DraftStatus::OutcomeUnknown)
        } else {
            self.profile_draft.as_ref().map(ConfigDraft::status)
        };
        if let Some(reason) = quit_deferral(
            self.profile_operation_running,
            self.vault_busy || self.connectivity.key_saving,
            settings_status,
            profile_status,
        ) {
            let message = match reason {
                QuitDeferral::ProfileOperation => crate::locale::text(
                    "A Profile change is still being written. Wait for its result before quitting.",
                ),
                QuitDeferral::VaultOperation => crate::locale::text(
                    "A Vault operation is running and cannot be safely cancelled. Wait for its result before quitting.",
                ),
                QuitDeferral::Saving => crate::locale::text(
                    "Configuration is being saved. Wait for the save receipt before quitting.",
                ),
                QuitDeferral::OutcomeUnknown => crate::locale::text(
                    "A configuration write has an unknown result. Read it back and verify before quitting.",
                ),
            }
            .to_string();
            self.status = Some(message.clone());
            cx.emit(PreferencesEvent::QuitDeferred { message });
            cx.notify();
            return false;
        }
        let settings_close = self
            .settings
            .as_mut()
            .map(ConfigDraft::request_close)
            .unwrap_or(CloseRequest::CloseNow);
        let profile_close = self
            .profile_draft
            .as_mut()
            .map(ConfigDraft::request_close)
            .unwrap_or(CloseRequest::CloseNow);
        if settings_close == CloseRequest::WaitForSave || profile_close == CloseRequest::WaitForSave
        {
            let message = crate::locale::text(
                "Wait for the save receipt or configuration readback before quitting.",
            )
            .to_string();
            self.status = Some(message.clone());
            cx.emit(PreferencesEvent::QuitDeferred { message });
            cx.notify();
            return false;
        }
        if settings_close == CloseRequest::ConfirmDiscard
            || profile_close == CloseRequest::ConfirmDiscard
            || self.keyword_editor.has_unsaved_drafts()
        {
            if !self.quit_confirmation {
                self.quit_confirmation = true;
                self.schedule_leave_confirmation_focus(LeaveConfirmation::Quit, cx);
            }
            cx.emit(PreferencesEvent::QuitConfirmationRequested);
            cx.notify();
            return false;
        }
        true
    }

    pub(in crate::features::preferences) fn confirm_quit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quit_confirmation {
            return;
        }
        self.quit_confirmation = false;
        self.close_confirmation = false;
        self.profile_switch_confirmation = false;
        self.profile_reload_confirmation = false;
        self.profile_delete_confirmation = false;
        self.pending_profile_selection = None;
        self.pending_profile_delete = None;
        cx.emit(PreferencesEvent::LeaveConfirmationChanged);
        self.discard_settings_and_profile_drafts();
        self.restore_form_inputs(window, cx);
        cx.emit(PreferencesEvent::QuitConfirmed);
        cx.notify();
    }

    pub(crate) fn cancel_quit(&mut self, cx: &mut Context<Self>) {
        let was_open = self.quit_confirmation;
        self.quit_confirmation = false;
        self.cancel_draft_close_markers();
        if was_open {
            self.restore_leave_confirmation_focus(LeaveConfirmation::Quit, cx);
        }
        cx.emit(PreferencesEvent::QuitCancelled);
        cx.notify();
    }

    fn discard_settings_and_profile_drafts(&mut self) {
        self.discard_pending_keyword_rule();
        if let Some(draft) = self.settings.as_mut() {
            if draft.close_confirmation_open() {
                let _ = draft.discard_and_close();
            } else {
                let _ = draft.discard_changes();
            }
        }
        if let Some(draft) = self.profile_draft.as_mut() {
            if draft.close_confirmation_open() {
                let _ = draft.discard_and_close();
            } else {
                let _ = draft.discard_changes();
            }
        }
    }

    fn cancel_draft_close_markers(&mut self) {
        if let Some(draft) = self.settings.as_mut()
            && draft.close_confirmation_open()
        {
            let _ = draft.cancel_close();
        }
        if let Some(draft) = self.profile_draft.as_mut()
            && draft.close_confirmation_open()
        {
            let _ = draft.cancel_close();
        }
    }

    fn restore_form_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) {
            self.sync_settings_inputs(&settings, window, cx);
            self.reconcile_keyword_editor(&settings.terminal.keyword_highlights.rules, window, cx);
        }
        if let Some(profile) = self
            .profile_draft
            .as_ref()
            .map(|draft| draft.value().clone())
        {
            self.sync_profile_inputs(&profile, window, cx);
        }
        self.settings_input_errors.clear();
        self.profile_input_errors.clear();
        self.refresh_settings_issues();
        self.profile_issues.clear();
        self.status = None;
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/preferences_quit_gate.rs"]
mod tests;
