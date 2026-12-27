//! Saves the workbench layout; only the last change counts.

use super::{PreferencesEvent, PreferencesPanel};
use crate::features::preferences::DraftStatus;
use gpui_kit::Context;
use dustterm_application::{PublicErrorCode, preferences::WorkbenchLayoutSettings};
use dustterm_domain::preferences::ConfigurationMode;

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkbenchLayoutIntent {
    request_id: u64,
    layout: WorkbenchLayoutSettings,
}

#[derive(Default)]
pub(super) struct WorkbenchLayoutRequests {
    next_request_id: u64,
    pending: Option<WorkbenchLayoutIntent>,
    in_flight: Option<WorkbenchLayoutIntent>,
    blocked_after_failure: bool,
}

impl WorkbenchLayoutRequests {
    fn request(&mut self, layout: WorkbenchLayoutSettings) -> u64 {
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        let request_id = self.next_request_id;
        self.pending = Some(WorkbenchLayoutIntent { request_id, layout });
        self.blocked_after_failure = false;
        request_id
    }

    fn begin(&mut self) -> Option<WorkbenchLayoutIntent> {
        if self.in_flight.is_some() || self.blocked_after_failure {
            return None;
        }
        let intent = self.pending.take()?;
        self.in_flight = Some(intent.clone());
        Some(intent)
    }

    fn finish(&mut self, succeeded: bool) -> Option<WorkbenchLayoutIntent> {
        let intent = self.in_flight.take()?;
        if !succeeded {
            if self.pending.is_none() {
                self.pending = Some(intent.clone());
            }
            self.blocked_after_failure = true;
        }
        Some(intent)
    }

    fn block_on_settings_error(&mut self, code: PublicErrorCode) {
        if self.has_pending()
            && matches!(
                code,
                PublicErrorCode::Conflict | PublicErrorCode::OutcomeUnknown
            )
        {
            self.blocked_after_failure = true;
        }
    }

    fn confirm_readback(
        &mut self,
        layout: &WorkbenchLayoutSettings,
    ) -> Option<WorkbenchLayoutIntent> {
        if !self.blocked_after_failure
            || self.in_flight.is_some()
            || self
                .pending
                .as_ref()
                .is_none_or(|intent| &intent.layout != layout)
        {
            return None;
        }
        self.blocked_after_failure = false;
        self.pending.take()
    }

    fn has_pending(&self) -> bool {
        self.pending.is_some() || self.in_flight.is_some()
    }
}

fn workbench_layout_save_ready(
    status: Option<DraftStatus>,
    dirty: bool,
    loading: bool,
    read_only: bool,
    input_errors: bool,
) -> bool {
    status == Some(DraftStatus::Ready) && !dirty && !loading && !read_only && !input_errors
}

impl PreferencesPanel {
    pub fn request_workbench_layout(
        &mut self,
        layout: WorkbenchLayoutSettings,
        cx: &mut Context<Self>,
    ) -> u64 {
        let request_id = self.workbench_layout_requests.request(layout);
        self.flush_pending_workbench_layout(cx);
        cx.notify();
        request_id
    }

    pub fn flush_pending_workbench_layout(&mut self, cx: &mut Context<Self>) {
        let ready = workbench_layout_save_ready(
            self.settings.as_ref().map(|draft| draft.status()),
            self.settings.as_ref().is_some_and(|draft| draft.is_dirty()),
            self.loading_settings,
            self.recovery.mode == ConfigurationMode::ReadOnlyRecovery,
            !self.settings_input_errors.is_empty(),
        );
        if !ready {
            return;
        }
        let Some(original) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return;
        };
        let Some(intent) = self.workbench_layout_requests.begin() else {
            return;
        };
        if original.workbench_layout == intent.layout {
            self.finish_workbench_layout_saved(original.workbench_layout, cx);
            return;
        }

        let mut candidate = original.clone();
        candidate.workbench_layout = intent.layout;
        let replaced = self
            .settings
            .as_mut()
            .is_some_and(|draft| draft.replace_value(candidate).is_ok());
        if replaced && self.save_settings(cx) {
            return;
        }
        if replaced {
            if let Some(draft) = self.settings.as_mut() {
                let _ = draft.replace_value(original);
            }
            self.refresh_settings_issues();
        }
        let message = self.status.clone().unwrap_or_else(|| {
            crate::locale::text("The layout was not saved. Review Settings before retrying.")
                .to_string()
        });
        self.fail_workbench_layout_save(PublicErrorCode::Invalid, message, cx);
    }

    pub fn has_pending_workbench_layout(&self) -> bool {
        self.workbench_layout_requests.has_pending()
    }

    pub fn is_workbench_layout_save_in_flight(&self) -> bool {
        self.workbench_layout_requests.in_flight.is_some()
    }

    pub fn confirm_workbench_layout_readback(&mut self, cx: &mut Context<Self>) -> bool {
        if !workbench_layout_save_ready(
            self.settings.as_ref().map(|draft| draft.status()),
            self.settings.as_ref().is_some_and(|draft| draft.is_dirty()),
            self.loading_settings,
            self.recovery.mode == ConfigurationMode::ReadOnlyRecovery,
            !self.settings_input_errors.is_empty(),
        ) {
            return false;
        }
        let Some(layout) = self
            .settings
            .as_ref()
            .map(|draft| &draft.value().workbench_layout)
        else {
            return false;
        };
        let Some(intent) = self.workbench_layout_requests.confirm_readback(layout) else {
            return false;
        };
        cx.emit(PreferencesEvent::WorkbenchLayoutPersisted {
            request_id: intent.request_id,
            layout: intent.layout,
        });
        cx.notify();
        true
    }

    pub(super) fn finish_workbench_layout_saved(
        &mut self,
        layout: WorkbenchLayoutSettings,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(intent) = self.workbench_layout_requests.finish(true) else {
            return false;
        };
        cx.emit(PreferencesEvent::WorkbenchLayoutPersisted {
            request_id: intent.request_id,
            layout,
        });
        true
    }

    pub(super) fn fail_workbench_layout_save(
        &mut self,
        code: PublicErrorCode,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.workbench_layout_requests.block_on_settings_error(code);
        if let Some(intent) = self.workbench_layout_requests.finish(false) {
            cx.emit(PreferencesEvent::WorkbenchLayoutSaveFailed {
                request_id: intent.request_id,
                code,
                message,
            });
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/preferences_workbench_layout.rs"]
mod tests;
