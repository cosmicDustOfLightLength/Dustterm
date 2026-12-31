//! Startup recovery window and path rules. The view gets data without secrets; the host does disk
//! checks and migration.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, Subscription, Window, component::TitleBar,
};
#[cfg(target_os = "linux")]
use gpui::WindowDecorations;
use gpui::{WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size};
use dustterm_application::{
    AppError,
    data_migration::{
        DataMigrationInspection, DataMigrationReport, DataMigrationService, RecoveryAction,
    },
};
use dustterm_ui::{
    StartupRecoveryBusyState, StartupRecoveryEvent, StartupRecoveryFeedback,
    StartupRecoveryPresentation, StartupRecoveryView,
};

use crate::{bootstrap::StartupMigrationError, config_root::ConfigRoot};

pub(crate) use crate::recovery_directory::{RecoveryOpenError, open_directory_in_background};
pub(crate) use crate::recovery_support::{RecoveryContextState, presentation_for_parts_with_state};
pub(crate) use crate::recovery_text::{localized_app_error, localized_recovery_text};

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use crate::recovery_support::{
    MIGRATION_DIRECTORY_NAME, PENDING_BACKUP_RECEIPT_NAME, RECOVERY_DIRECTORY_NAME,
    data_root_display, is_plain_directory, normalized_active_root,
};
#[cfg(test)]
pub(crate) use dustterm_ui::StartupRecoveryDataState;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DesktopStartupPhase {
    Inspecting,
    Maintaining,
    Recovering,
    Composing,
    Running,
    Closing,
}

#[derive(Debug)]
pub(crate) struct DesktopStartupCoordinator {
    phase: DesktopStartupPhase,
}

impl DesktopStartupCoordinator {
    pub fn new() -> Self {
        Self {
            phase: DesktopStartupPhase::Inspecting,
        }
    }

    pub fn phase(&self) -> DesktopStartupPhase {
        self.phase
    }

    pub fn transition(&mut self, phase: DesktopStartupPhase) {
        self.phase = phase;
    }
}

impl Default for DesktopStartupCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub(crate) struct StartupContext {
    pub root: ConfigRoot,
    pub migration: DataMigrationService,
    pub legacy_window_state: Option<PathBuf>,
    pub recovery_state: RecoveryContextState,
}

impl StartupContext {
    pub fn new(
        root: ConfigRoot,
        migration: DataMigrationService,
        legacy_window_state: Option<PathBuf>,
    ) -> Self {
        Self {
            root,
            migration,
            legacy_window_state,
            recovery_state: RecoveryContextState::default(),
        }
    }

    pub fn observe_report(&mut self, report: &DataMigrationReport) {
        self.recovery_state.observe_report(report);
    }
}

#[derive(Clone)]
pub(crate) struct RecoveryWindow {
    handle: AnyWindowHandle,
    view: Entity<StartupRecoveryView>,
    _subscription: Rc<Subscription>,
}

impl RecoveryWindow {
    pub fn update_presentation(
        &self,
        presentation: StartupRecoveryPresentation,
        cx: &mut App,
    ) -> bool {
        self.view
            .update(cx, |view, cx| view.update_presentation(presentation, cx));
        true
    }

    pub fn busy_state(&self, cx: &App) -> Option<StartupRecoveryBusyState> {
        Some(self.view.read(cx).busy_state())
    }

    pub fn set_busy(&self, busy: StartupRecoveryBusyState, cx: &mut App) -> bool {
        self.view.update(cx, |view, cx| view.set_busy(busy, cx));
        true
    }

    pub fn set_feedback(&self, feedback: Option<StartupRecoveryFeedback>, cx: &mut App) -> bool {
        self.view
            .update(cx, |view, cx| view.set_inline_feedback(feedback, cx));
        true
    }

    pub fn close(&self, cx: &mut App) -> bool {
        self.handle
            .update(cx, |_, window: &mut Window, _| window.remove_window())
            .is_ok()
    }
}

pub(crate) fn open_recovery_window(
    cx: &mut App,
    presentation: StartupRecoveryPresentation,
    on_event: impl FnMut(StartupRecoveryEvent, &mut App) + 'static,
) -> Result<RecoveryWindow, String> {
    let options = recovery_window_options(cx);
    let handler = Rc::new(RefCell::new(on_event));
    let (handle, view) = crate::open_window(options, cx, |window, cx| {
        cx.new(|cx| StartupRecoveryView::new(presentation, window, cx))
    })
    .map_err(|error| {
        tracing::warn!(event = "RECOVERY_WINDOW_OPEN_FAILED", reason = %error);
        localized_recovery_text(
            "Could not open the Dustterm data recovery window. Please retry.",
            None,
        )
    })?;
    let subscription = cx.subscribe(&view, move |_, event, cx| {
        (handler.borrow_mut())(event.clone(), cx);
    });
    Ok(RecoveryWindow {
        handle,
        view,
        _subscription: Rc::new(subscription),
    })
}

fn recovery_window_options(cx: &App) -> WindowOptions {
    const DEFAULT_WIDTH: f32 = 760.0;
    const DEFAULT_HEIGHT: f32 = 700.0;
    const MIN_WIDTH: f32 = 560.0;
    const MIN_HEIGHT: f32 = 480.0;
    WindowOptions {
        window_background: WindowBackgroundAppearance::Opaque,
        window_bounds: Some(WindowBounds::centered(
            None,
            size(px(DEFAULT_WIDTH), px(DEFAULT_HEIGHT)),
            cx,
        )),
        window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
        is_resizable: true,
        titlebar: Some(crate::dustterm_title_bar_options(
            dustterm_ui::locale::text("Dustterm — Data Recovery"),
        )),
        #[cfg(target_os = "linux")]
        app_id: Some("dustterm".to_owned()),
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..TitleBar::window_options()
    }
}

pub(crate) fn presentation_for_failure(
    context: &mut StartupContext,
    failure: &StartupMigrationError,
) -> StartupRecoveryPresentation {
    if !context.recovery_state.read_only_failure {
        context.recovery_state.mutation_attempted = true;
    }
    context
        .recovery_state
        .observe_error(failure.inspection.as_ref(), &failure.error);
    presentation_for_context(context, failure.inspection.clone(), failure.error.clone())
}

pub(crate) fn presentation_for_context(
    context: &StartupContext,
    inspection: Option<DataMigrationInspection>,
    error: AppError,
) -> StartupRecoveryPresentation {
    presentation_for_parts_with_state(
        context.root.as_path(),
        inspection,
        error,
        Some(&context.recovery_state),
    )
}

#[allow(dead_code)]
pub(crate) fn presentation_for_parts(
    root: &Path,
    inspection: Option<DataMigrationInspection>,
    error: AppError,
) -> StartupRecoveryPresentation {
    presentation_for_parts_with_state(root, inspection, error, None)
}

pub(crate) fn presentation_with_error(
    presentation: &StartupRecoveryPresentation,
    error: &AppError,
) -> StartupRecoveryPresentation {
    let mut projected = presentation.clone();
    projected.headline_error = Some(localized_app_error(error, projected.preferred_language));
    projected.diagnostic_json = serde_json::to_string_pretty(&serde_json::json!({
        "inspection": &projected.inspection,
        "error": {
            "code": error.public_code().as_str(),
            "message": error.public_message(),
        }
    }))
    .unwrap_or_else(|_| "{\"error\":\"diagnostic serialization unavailable\"}".to_owned());
    projected
}

pub(crate) fn busy_state_for(action: RecoveryAction) -> StartupRecoveryBusyState {
    match action {
        RecoveryAction::Retry => StartupRecoveryBusyState::Retrying,
        RecoveryAction::ResumeTransaction => StartupRecoveryBusyState::Resuming,
        RecoveryAction::OpenIsolatedWorkspace => StartupRecoveryBusyState::OpeningIsolated,
        RecoveryAction::BackupAndInitialize => StartupRecoveryBusyState::BackingUpAndInitializing,
        RecoveryAction::OpenDataDirectory
        | RecoveryAction::CopyDiagnostics
        | RecoveryAction::Exit => StartupRecoveryBusyState::Idle,
    }
}

#[cfg(test)]
#[path = "../tests/support/startup_coordinator_unit.rs"]
mod tests;
