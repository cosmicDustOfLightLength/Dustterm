//! Checks, switches and saves profiles.

use std::collections::BTreeMap;

use super::{
    LeaveConfirmation, PendingProfileDelete, PreferencesEvent, PreferencesPanel,
    PreferencesSection, ProfileTextField, parse_environment, profile_to_draft,
};
use crate::features::preferences::{
    ConfigDraft, DraftSnapshot, DraftStatus, DraftTransitionError, validate_profile,
};
use gpui_kit::{Context, Window};
use dustterm_application::{
    AppError, PublicErrorCode,
    preferences::{ProfileDraft, ProfileRevision, VersionedProfile},
};
use dustterm_domain::preferences::ConfigurationMode;

impl PreferencesPanel {
    pub(super) fn update_profile_text(
        &mut self,
        field: ProfileTextField,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self.loading_profiles
            || self.profile_operation_running
            || self.profile_draft.as_ref().is_some_and(|draft| {
                matches!(
                    draft.status(),
                    DraftStatus::Saving
                        | DraftStatus::OutcomeUnknown
                        | DraftStatus::ExternalConflict
                )
            })
        {
            return;
        }
        let Some(draft) = self.profile_draft.as_mut() else {
            return;
        };
        let mut value = draft.value().clone();
        let (key, parse_error) = match field {
            ProfileTextField::Name => {
                value.name = text;
                ("name", None)
            }
            ProfileTextField::Shell => {
                value.shell = text;
                ("shell", None)
            }
            ProfileTextField::WorkingDirectory => {
                value.cwd = (!text.trim().is_empty()).then_some(text);
                ("working_directory", None)
            }
            ProfileTextField::Arguments => {
                value.args = if text.is_empty() {
                    Vec::new()
                } else {
                    text.split('\n').map(str::to_owned).collect()
                };
                ("arguments", None)
            }
            ProfileTextField::Environment => match parse_environment(&text) {
                Ok(environment) => {
                    value.env = environment;
                    ("environment", None)
                }
                Err(message) => ("environment", Some(message)),
            },
        };
        if let Some(message) = parse_error {
            self.profile_input_errors.insert(key, message);
        } else {
            self.profile_input_errors.remove(key);
            let _ = draft.replace_value(value);
        }
        cx.notify();
    }

    pub(super) fn create_profile_in_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.section = PreferencesSection::Profiles;
        let next_order = self
            .profile_rows
            .iter()
            .map(|row| row.profile.sort_order)
            .max()
            .map_or(0, |sort_order| sort_order.saturating_add(1));
        self.selected_profile_id = None;
        self.reset_profile_form(
            ProfileDraft {
                icon: None,
                id: Some(uuid::Uuid::new_v4().to_string()),
                name: String::new(),
                shell: String::new(),
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
                sidebar_group_id: None,
                sort_order: next_order,
            },
            None,
            false,
            window,
            cx,
        );
        self.status =
            Some(crate::locale::text("Enter a name and shell, then save the profile.").to_string());
        cx.notify();
    }

    pub(in crate::features::preferences) fn request_profile_selection(
        &mut self,
        selection: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_leave_confirmation() {
            return;
        }
        if self
            .profile_draft
            .as_ref()
            .is_some_and(|draft| draft.status() == DraftStatus::OutcomeUnknown)
        {
            self.status = Some(
                crate::locale::text(
                    "The profile write result is unknown. Reload the list and verify it first.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self
            .profile_draft
            .as_ref()
            .is_some_and(ConfigDraft::is_dirty)
        {
            self.pending_profile_selection = Some(selection);
            self.profile_switch_confirmation = true;
            self.schedule_leave_confirmation_focus(LeaveConfirmation::ProfileSwitch, cx);
            cx.notify();
            return;
        }
        self.apply_profile_selection(selection, window, cx);
    }

    fn apply_profile_selection(
        &mut self,
        selection: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.profile_switch_confirmation = false;
        self.pending_profile_selection = None;
        match selection {
            Some(id) => {
                if let Some(row) = self
                    .profile_rows
                    .iter()
                    .find(|row| row.profile.id == id)
                    .cloned()
                {
                    self.install_profile(row, window, cx);
                }
            }
            None => self.create_profile_in_group(window, cx),
        }
        cx.notify();
    }

    pub(in crate::features::preferences) fn confirm_profile_discard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.profile_switch_confirmation {
            return;
        }
        let selection = self.pending_profile_selection.take();
        self.profile_switch_confirmation = false;
        self.restore_leave_confirmation_focus(LeaveConfirmation::ProfileSwitch, cx);
        let Some(selection) = selection else {
            self.status = Some(
                crate::locale::text(
                    "The target is no longer available. The profile draft was preserved.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        if selection
            .as_ref()
            .is_some_and(|id| !self.profile_rows.iter().any(|row| row.profile.id == *id))
        {
            self.status = Some(
                crate::locale::text(
                    "The target profile no longer exists. The profile draft was preserved.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if let Some(draft) = self.profile_draft.as_mut()
            && let Err(error) = draft.discard_changes()
        {
            self.status = Some(
                match error {
                    DraftTransitionError::ReadBackRequired => crate::locale::text(
                        "The profile write result is unknown. Read it back and verify it first.",
                    ),
                    _ => crate::locale::text(
                        "The profile is being saved. Wait for the result before switching.",
                    ),
                }
                .to_string(),
            );
            cx.notify();
            return;
        }
        self.apply_profile_selection(selection, window, cx);
    }

    pub(in crate::features::preferences) fn cancel_profile_switch(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if !self.profile_switch_confirmation {
            return;
        }
        self.profile_switch_confirmation = false;
        self.pending_profile_selection = None;
        self.restore_leave_confirmation_focus(LeaveConfirmation::ProfileSwitch, cx);
        cx.notify();
    }

    pub(in crate::features::preferences) fn save_profile(&mut self, cx: &mut Context<Self>) {
        if self.profile_operation_running || self.profile_scan.requires_readback {
            return;
        }
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is in read-only recovery mode and profiles cannot be saved yet.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if !self.profile_input_errors.is_empty() {
            self.status =
                Some(crate::locale::text("Fix the environment variable format first.").to_string());
            cx.notify();
            return;
        }
        let Some(draft) = self.profile_draft.as_mut() else {
            return;
        };
        self.profile_issues = validate_profile(draft.value());
        if !self.profile_issues.is_empty() {
            self.status = Some(
                crate::locale::text("Profile validation failed. Review the messages below.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        if let Err(error) = draft.begin_save() {
            self.status = Some(match error {
                DraftTransitionError::NoChanges => {
                    crate::locale::text("There are no profile changes to save.").to_string()
                }
                DraftTransitionError::ReloadRequired => {
                    crate::locale::text("The profile changed externally. Reload it before saving.")
                        .to_string()
                }
                DraftTransitionError::ReadBackRequired => crate::locale::text(
                    "The profile write result is unknown. Read it back and verify it first.",
                )
                .to_string(),
                _ => crate::locale::text("The profile is being saved. Please wait.").to_string(),
            });
            cx.notify();
            return;
        }
        let profile = draft.value().clone();
        let revision = draft.revision().clone();
        let service = self.profiles.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { service.save_profile(profile, revision).await })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_profile_save(result, window, cx)
            });
        })
        .detach();
        self.status = Some(crate::locale::text("Saving profile…").to_string());
        cx.notify();
    }

    fn finish_profile_save(
        &mut self,
        result: Result<VersionedProfile, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(saved) => {
                cx.emit(PreferencesEvent::ProfilesChanged);
                let id = saved.profile.id.clone();
                if let Some(draft) = self.profile_draft.as_mut() {
                    let value = profile_to_draft(saved.profile.clone());
                    let _ = draft.save_succeeded(DraftSnapshot {
                        value,
                        revision: Some(saved.revision.clone()),
                    });
                }
                self.selected_profile_id = Some(id);
                self.profile_input_errors.clear();
                self.profile_issues.clear();
                self.status = Some(crate::locale::text("Profile saved.").to_string());
                self.load_profiles_again(cx);
            }
            Err(error) => {
                if let Some(draft) = self.profile_draft.as_mut() {
                    if error.public_code() == PublicErrorCode::Conflict {
                        let _ = draft.save_conflicted();
                    } else if error.public_code() == PublicErrorCode::OutcomeUnknown {
                        let _ = draft.save_outcome_unknown();
                        self.profile_unknown_readback = None;
                    } else {
                        let _ = draft.save_failed();
                    }
                }
                self.status = Some(super::localized_error(&error));
            }
        }
        let _ = window;
        cx.notify();
    }

    pub(in crate::features::preferences) fn reload_profiles(&mut self, cx: &mut Context<Self>) {
        if self.has_leave_confirmation()
            || self.loading_profiles
            || self.profile_operation_running
            || self
                .profile_draft
                .as_ref()
                .is_some_and(|draft| draft.status() == DraftStatus::Saving)
        {
            return;
        }
        if self
            .profile_draft
            .as_ref()
            .is_some_and(|draft| draft.status() == DraftStatus::OutcomeUnknown)
        {
            self.load_profiles_again(cx);
            return;
        }
        if self.profile_draft.as_ref().is_some_and(|draft| {
            draft.is_dirty() || draft.status() == DraftStatus::ExternalConflict
        }) {
            self.profile_reload_confirmation = true;
            self.schedule_leave_confirmation_focus(LeaveConfirmation::ProfileReload, cx);
            cx.notify();
            return;
        }
        self.load_profiles_again(cx);
    }

    pub(in crate::features::preferences) fn confirm_profile_reload(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if !self.profile_reload_confirmation {
            return;
        }
        self.profile_reload_confirmation = false;
        self.restore_leave_confirmation_focus(LeaveConfirmation::ProfileReload, cx);
        if let Some(draft) = self.profile_draft.as_mut() {
            let _ = draft.discard_changes();
        }
        self.load_profiles_again(cx);
    }

    pub(in crate::features::preferences) fn use_profile_unknown_readback(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Some(current)) = self.profile_unknown_readback.take() else {
            return;
        };
        self.install_profile(current, window, cx);
        cx.emit(PreferencesEvent::ProfilesChanged);
        self.profile_list_error = None;
        self.status = Some(crate::locale::text("Current profile adopted.").to_string());
        cx.notify();
    }

    pub(in crate::features::preferences) fn keep_profile_unknown_draft(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let Some(readback) = self.profile_unknown_readback.take() else {
            return;
        };
        let Some(draft) = self.profile_draft.as_mut() else {
            return;
        };
        let value = draft.value().clone();
        let (baseline, revision, is_default) = match readback {
            Some(current) => (
                profile_to_draft(current.profile.clone()),
                Some(current.revision),
                current.profile.is_default,
            ),
            None => (
                ProfileDraft {
                    icon: None,
                    id: value.id.clone(),
                    name: String::new(),
                    shell: String::new(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                    sidebar_group_id: value.sidebar_group_id.clone(),
                    sort_order: value.sort_order,
                },
                None,
                false,
            ),
        };
        if draft
            .reload(DraftSnapshot {
                value: baseline,
                revision,
            })
            .is_err()
            || draft.replace_value(value.clone()).is_err()
        {
            self.status = Some(
                crate::locale::text("Could not restore the profile draft. Reload it again.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        self.selected_profile_id = value.id;
        self.selected_profile_is_default = is_default;
        self.profile_list_error = None;
        self.status =
            Some(crate::locale::text("Draft retained. Review it before saving again.").to_string());
        cx.notify();
    }

    pub(in crate::features::preferences) fn cancel_profile_reload(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if !self.profile_reload_confirmation {
            return;
        }
        self.profile_reload_confirmation = false;
        self.restore_leave_confirmation_focus(LeaveConfirmation::ProfileReload, cx);
        cx.notify();
    }

    pub(super) fn load_profiles_again(&mut self, cx: &mut Context<Self>) {
        self.loading_profiles = true;
        self.profiles_load_started = true;
        self.spawn_profile_load(cx);
        cx.notify();
    }

    pub(in crate::features::preferences) fn request_delete_profile(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.has_leave_confirmation()
            || self.loading_profiles
            || self.profile_operation_running
            || self.profile_scan.requires_readback
            || self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
        {
            return;
        }
        let (Some(id), Some(draft)) = (
            self.selected_profile_id.clone(),
            self.profile_draft.as_ref(),
        ) else {
            return;
        };
        let Some(revision) = draft.revision().clone() else {
            return;
        };
        if draft.is_dirty()
            || matches!(
                draft.status(),
                DraftStatus::Saving | DraftStatus::OutcomeUnknown
            )
        {
            return;
        }
        self.pending_profile_delete = Some(PendingProfileDelete {
            id,
            revision,
            name: draft.value().name.clone(),
        });
        self.profile_delete_confirmation = true;
        self.schedule_leave_confirmation_focus(LeaveConfirmation::ProfileDelete, cx);
        cx.notify();
    }

    pub(in crate::features::preferences) fn cancel_delete_profile(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if !self.profile_delete_confirmation {
            return;
        }
        self.profile_delete_confirmation = false;
        self.pending_profile_delete = None;
        self.restore_leave_confirmation_focus(LeaveConfirmation::ProfileDelete, cx);
        cx.notify();
    }

    pub(in crate::features::preferences) fn confirm_delete_profile(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if !self.profile_delete_confirmation {
            return;
        }
        self.profile_delete_confirmation = false;
        let pending = self.pending_profile_delete.take();
        self.restore_leave_confirmation_focus(LeaveConfirmation::ProfileDelete, cx);
        let still_matches = pending.as_ref().is_some_and(|pending| {
            self.selected_profile_id.as_deref() == Some(pending.id.as_str())
                && self.profile_draft.as_ref().is_some_and(|draft| {
                    draft.revision().as_ref() == Some(&pending.revision) && !draft.is_dirty()
                })
        });
        if !still_matches {
            self.status = Some(
                crate::locale::text("The profile changed. Review it before deleting again.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        self.delete_profile(cx);
    }

    fn delete_profile(&mut self, cx: &mut Context<Self>) {
        if self.profile_operation_running || self.profile_scan.requires_readback {
            return;
        }
        let (Some(id), Some(draft), Some(revision)) = (
            self.selected_profile_id.clone(),
            self.profile_draft.as_ref(),
            self.profile_draft
                .as_ref()
                .and_then(|draft| draft.revision().clone()),
        ) else {
            return;
        };
        if draft.is_dirty() || draft.status() == DraftStatus::Saving {
            self.status = Some(
                crate::locale::text("Save or discard the profile changes before deleting it.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(crate::locale::text(
                "Configuration is in read-only recovery mode and profiles cannot be deleted yet.",
            ).to_string());
            cx.notify();
            return;
        }
        let service = self.profiles.clone();
        let executor = self.executor.clone();
        self.profile_operation_running = true;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { service.delete_profile(&id, revision).await })
                .await;
            let _ = this.update_in(cx, |panel, _window, cx| {
                panel.profile_operation_running = false;
                match result {
                    Ok(true) => {
                        cx.emit(PreferencesEvent::ProfilesChanged);
                        panel.selected_profile_id = None;
                        panel.profile_draft = None;
                        panel.status = Some(crate::locale::text("Profile deleted.").to_string());
                        panel.load_profiles_again(cx);
                    }
                    Ok(false) => {
                        panel.status = Some(crate::locale::text(
                            "The profile no longer exists. Reloading the list.",
                        ).to_string());
                        panel.load_profiles_again(cx);
                    }
                    Err(error) => {
                        if error.public_code() == PublicErrorCode::OutcomeUnknown {
                            panel.profile_delete_outcome_unknown = true;
                            if let Some(draft) = panel.profile_draft.as_mut() {
                                draft.mark_outcome_unknown();
                            }
                            panel.status = Some(crate::locale::text(
                                "The delete result is unknown. Reload the profile list and verify it before continuing.",
                            ).to_string());
                        } else {
                            panel.status = Some(super::localized_error(&error));
                        }
                        if error.public_code() == PublicErrorCode::Conflict {
                            panel.load_profiles_again(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        self.status = Some(crate::locale::text("Deleting profile…").to_string());
        cx.notify();
    }

    pub(in crate::features::preferences) fn set_default_profile(&mut self, cx: &mut Context<Self>) {
        if self.profile_operation_running
            || self.profile_scan.requires_readback
            || self.profile_list_error.is_some()
            || self.loading_profiles
            || self.profile_draft.as_ref().is_some_and(|draft| {
                matches!(
                    draft.status(),
                    DraftStatus::Saving | DraftStatus::OutcomeUnknown
                )
            })
        {
            return;
        }
        let Some(id) = self.selected_profile_id.clone() else {
            return;
        };
        if self.selected_profile_is_default
            || self.recovery.mode == ConfigurationMode::ReadOnlyRecovery
        {
            return;
        }
        if self
            .profile_draft
            .as_ref()
            .is_some_and(ConfigDraft::is_dirty)
        {
            self.status = Some(
                crate::locale::text(
                    "Save or discard the profile changes before changing the default.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let expected = self
            .profile_rows
            .iter()
            .map(|row| ProfileRevision {
                profile_id: row.profile.id.clone(),
                revision: row.revision.clone(),
            })
            .collect::<Vec<_>>();
        let service = self.profiles.clone();
        let executor = self.executor.clone();
        self.profile_operation_running = true;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { service.set_default_profile(&id, expected).await })
                .await;
            let _ = this.update_in(cx, |panel, _window, cx| {
                panel.profile_operation_running = false;
                match result {
                    Ok(saved) => {
                        cx.emit(PreferencesEvent::ProfilesChanged);
                        panel.selected_profile_id = Some(saved.profile.id);
                        panel.status = Some(crate::locale::text("Default profile updated.").to_string());
                        panel.load_profiles_again(cx);
                    }
                    Err(error) => {
                        if error.public_code() == PublicErrorCode::OutcomeUnknown {
                            panel.profile_default_outcome_unknown = true;
                            if let Some(draft) = panel.profile_draft.as_mut() {
                                draft.mark_outcome_unknown();
                            }
                            panel.status = Some(crate::locale::text(
                                "The default profile update result is unknown. Reload the list and verify it before continuing.",
                            ).to_string());
                        } else {
                            panel.status = Some(super::localized_error(&error));
                        }
                        if error.public_code() == PublicErrorCode::Conflict {
                            panel.load_profiles_again(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        self.status = Some(crate::locale::text("Updating the default profile…").to_string());
        cx.notify();
    }
}
