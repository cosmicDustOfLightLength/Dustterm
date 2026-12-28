//! The search for new versions, shared by all windows.

use std::{sync::Arc, time::Duration};

use dustterm_application::{
    ApplicationTaskExecutor,
    updates::{AvailableUpdate, DownloadProgress, UpdateService},
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global};

/// The first look comes after the terminals of the last session have opened.
const START_PAUSE: Duration = Duration::from_secs(20);
/// The service asks GitHub at most once a day; a failed try is repeated after this time.
const PAUSE: Duration = Duration::from_secs(60 * 60);
const PROGRESS_PAUSE: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Default)]
pub(crate) enum UpdatePhase {
    /// Nothing is happening; `Updates::found` tells whether there is something new.
    #[default]
    Idle,
    Checking,
    UpToDate,
    Downloading(DownloadProgress),
    Downloaded,
    /// Waits for the program to close.
    Installing,
    Failed(&'static str),
}

pub(crate) struct Updates {
    service: Arc<dyn UpdateService>,
    executor: ApplicationTaskExecutor,
    /// Off until the settings are loaded.
    automatic: bool,
    pub(crate) phase: UpdatePhase,
    pub(crate) found: Option<AvailableUpdate>,
}

struct SharedUpdates(Entity<Updates>);

impl Global for SharedUpdates {}

/// The same state for every window.
pub(crate) fn shared_updates(
    service: Option<&Arc<dyn UpdateService>>,
    executor: &ApplicationTaskExecutor,
    cx: &mut App,
) -> Option<Entity<Updates>> {
    if let Some(shared) = cx.try_global::<SharedUpdates>() {
        return Some(shared.0.clone());
    }
    let service = service?.clone();
    let executor = executor.clone();
    let updates = cx.new(|cx| Updates::new(service, executor, cx));
    cx.set_global(SharedUpdates(updates.clone()));
    Some(updates)
}

impl Updates {
    fn new(
        service: Arc<dyn UpdateService>,
        executor: ApplicationTaskExecutor,
        cx: &mut Context<Self>,
    ) -> Self {
        if service.checks_by_itself() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(START_PAUSE).await;
                while this
                    .update(cx, |updates, cx| {
                        if updates.automatic && !updates.is_busy() {
                            updates.check(false, cx);
                        }
                    })
                    .is_ok()
                {
                    cx.background_executor().timer(PAUSE).await;
                }
            })
            .detach();
        }
        Self {
            service,
            executor,
            automatic: false,
            phase: UpdatePhase::Idle,
            found: None,
        }
    }

    pub(crate) fn set_automatic(&mut self, automatic: bool) {
        self.automatic = automatic;
    }

    pub(crate) fn release_page(&self) -> &'static str {
        self.service.release_page()
    }

    /// A downloaded update is not thrown away by another check.
    fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            UpdatePhase::Checking
                | UpdatePhase::Downloading(_)
                | UpdatePhase::Downloaded
                | UpdatePhase::Installing
        )
    }

    pub(crate) fn check_now(&mut self, cx: &mut Context<Self>) {
        if !self.is_busy() {
            self.phase = UpdatePhase::Checking;
            self.check(true, cx);
        }
    }

    /// Only a check asked for by the user shows its progress and errors.
    fn check(&mut self, asked: bool, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move { service.check(asked, cancel).await })
                .await;
            let _ = this.update(cx, |updates, cx| {
                let expected = matches!(updates.phase, UpdatePhase::Checking) == asked;
                if !expected || (!asked && updates.is_busy()) {
                    return;
                }
                match result {
                    Ok(found) => {
                        updates.phase = match (&found, asked) {
                            (None, true) => UpdatePhase::UpToDate,
                            _ => UpdatePhase::Idle,
                        };
                        updates.found = found;
                    }
                    Err(error) => {
                        tracing::warn!(event = "UPDATE_CHECK_FAILED", %error);
                        if asked {
                            updates.phase = UpdatePhase::Failed(
                                "Could not check for a new version. Check the internet connection and try again.",
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn download(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() || !self.found.as_ref().is_some_and(|update| update.can_install) {
            return;
        }
        let progress = DownloadProgress::default();
        self.phase = UpdatePhase::Downloading(progress.clone());
        cx.notify();
        let service = self.service.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move { service.download(progress, cancel).await })
                .await;
            let _ = this.update(cx, |updates, cx| {
                updates.phase = match result {
                    Ok(()) => UpdatePhase::Downloaded,
                    Err(error) => {
                        tracing::warn!(event = "UPDATE_DOWNLOAD_FAILED", %error);
                        UpdatePhase::Failed(
                            "The update could not be downloaded or its signature is wrong. Nothing was installed.",
                        )
                    }
                };
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_PAUSE).await;
                let running = this.update(cx, |updates, cx| {
                    cx.notify();
                    matches!(updates.phase, UpdatePhase::Downloading(_))
                });
                if !running.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// True when the program should close now.
    pub(crate) fn install(&mut self, cx: &mut Context<Self>) -> bool {
        match self.phase {
            UpdatePhase::Installing => return true,
            UpdatePhase::Downloaded => {}
            _ => return false,
        }
        self.phase = match self.service.install_after_exit() {
            Ok(()) => UpdatePhase::Installing,
            Err(_) => UpdatePhase::Failed("The downloaded update is missing. Download it again."),
        };
        cx.notify();
        matches!(self.phase, UpdatePhase::Installing)
    }
}
