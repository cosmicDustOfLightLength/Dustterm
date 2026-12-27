//! Shell scan results; overwriting goes through the same checks as profiles.

use gpui_kit::{
    Anchor, Context, Window,
    component::{WindowExt as _, notification::Notification},
};
use dustterm_application::{
    AppResult, PublicErrorCode,
    preferences::{ProfileScanConflict, ProfileScanReport},
};
use dustterm_domain::preferences::ConfigurationMode;
use tokio_util::sync::CancellationToken;

use super::{PreferencesEvent, PreferencesPanel};
use crate::features::preferences::DraftStatus;

#[derive(Default)]
pub(in crate::features::preferences) struct ProfileScanState {
    cancellation: Option<CancellationToken>,
    pub(in crate::features::preferences) conflicts: Vec<ProfileScanConflict>,
    pub(in crate::features::preferences) requires_readback: bool,
}

impl PreferencesPanel {
    pub(in crate::features::preferences) fn can_rescan_profiles(&self) -> bool {
        self.recovery.mode != ConfigurationMode::ReadOnlyRecovery
            && !self.profile_operation_running
            && !self.loading_profiles
            && !self.profile_scan.requires_readback
            && self.profile_input_errors.is_empty()
            && self.profile_draft.as_ref().is_none_or(|draft| {
                !draft.is_dirty()
                    && !matches!(
                        draft.status(),
                        DraftStatus::Saving
                            | DraftStatus::OutcomeUnknown
                            | DraftStatus::ExternalConflict
                    )
            })
    }

    pub(in crate::features::preferences) fn rescan_profiles_running(&self) -> bool {
        self.profile_scan.cancellation.is_some()
    }

    pub(in crate::features::preferences) fn rescan_profiles(&mut self, cx: &mut Context<Self>) {
        if !self.can_rescan_profiles() {
            return;
        }
        let cancellation = CancellationToken::new();
        self.profile_scan.cancellation = Some(cancellation.clone());
        self.profile_scan.conflicts.clear();
        self.profile_operation_running = true;
        let service = self.profiles.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |cancel| async move {
                    service.rescan_system_profiles(cancel).await
                })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_profile_scan(result, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn cancel_profile_scan(&self) {
        if let Some(cancellation) = &self.profile_scan.cancellation {
            cancellation.cancel();
        }
    }

    fn finish_profile_scan(
        &mut self,
        result: AppResult<ProfileScanReport>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cancelled = self
            .profile_scan
            .cancellation
            .take()
            .is_some_and(|token| token.is_cancelled());
        self.profile_operation_running = false;
        let (added, skipped, conflicts, stopped) = match result {
            Ok(report) => {
                let (added, skipped) = (report.added(), report.skipped());
                let (conflicts, stopped) = report.into_review();
                (added, skipped, conflicts, stopped)
            }
            Err(error) => (0, 0, Vec::new(), Some(error)),
        };
        let code = stopped
            .as_ref()
            .map(dustterm_application::AppError::public_code);
        if !cancelled
            && !matches!(
                code,
                Some(PublicErrorCode::OutcomeUnknown | PublicErrorCode::Cancelled)
            )
        {
            self.profile_scan.conflicts = conflicts;
        }
        if added > 0 {
            cx.emit(PreferencesEvent::ProfilesChanged);
        }
        if code == Some(PublicErrorCode::OutcomeUnknown) {
            self.profile_scan.requires_readback = true;
            let message = crate::locale::text(format!(
                "{added} added. One write result is unknown. Reload profiles to verify it."
            ));
            self.status = Some(message.to_string());
            notify_profile_scan(Notification::warning(message), window, cx);
        } else {
            if added > 0 || code == Some(PublicErrorCode::Conflict) {
                self.load_profiles_again(cx);
            }
            if cancelled || code == Some(PublicErrorCode::Cancelled) {
                if added > 0 {
                    notify_profile_scan(
                        Notification::info(crate::locale::text(format!(
                            "Scan cancelled. The {added} profiles already added were kept."
                        ))),
                        window,
                        cx,
                    );
                }
            } else if let Some(error) = stopped {
                let reason = super::localized_error(&error);
                notify_profile_scan(
                    Notification::error(crate::locale::text(format!(
                        "Scan stopped after adding {added}: {reason}"
                    ))),
                    window,
                    cx,
                );
            } else {
                let conflicts = self.profile_scan.conflicts.len();
                let summary = if added == 0 && conflicts == 0 && skipped == 0 {
                    crate::locale::text("No new shells or profile updates found.")
                } else {
                    crate::locale::text(format!(
                        "{added} added, {conflicts} to review, {skipped} skipped."
                    ))
                };
                notify_profile_scan(Notification::info(summary), window, cx);
            }
        }
        cx.notify();
    }

    pub(in crate::features::preferences) fn overwrite_scanned_profile(
        &mut self,
        conflict: ProfileScanConflict,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_rescan_profiles()
            || !self.profile_scan.conflicts.iter().any(|pending| {
                pending.current().profile.id == conflict.current().profile.id
                    && pending.current().revision == conflict.current().revision
                    && pending.suggested() == conflict.suggested()
            })
        {
            return;
        }
        self.profile_scan
            .conflicts
            .retain(|pending| pending.current().profile.id != conflict.current().profile.id);
        self.install_profile(conflict.current().clone(), window, cx);
        let suggested = conflict.suggested();
        if self
            .profile_draft
            .as_mut()
            .is_some_and(|draft| draft.replace_value(suggested.clone()).is_ok())
        {
            self.sync_profile_inputs(suggested, window, cx);
            self.save_profile(cx);
        }
    }
}

fn notify_profile_scan(
    notification: Notification,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) {
    window.push_notification(
        notification
            .id::<ProfileScanState>()
            .placement(Anchor::BottomRight),
        cx,
    );
}
