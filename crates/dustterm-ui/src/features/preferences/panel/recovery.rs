//! Opens the folder when configuration files need recovery.

use gpui_kit::Context;
use dustterm_application::configuration_directory::ConfigurationDirectoryKind;

use super::{PreferencesPanel, RecoveryDirectoryStatus};

impl PreferencesPanel {
    pub(in crate::features::preferences) fn open_recovery_configuration_directory(
        &mut self,
        kind: ConfigurationDirectoryKind,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.recovery_directory_status.as_ref(),
            Some(&RecoveryDirectoryStatus::Requesting)
        ) {
            return;
        }
        let Some(directory) = self.configuration_directory.clone() else {
            self.recovery_directory_status = Some(RecoveryDirectoryStatus::Failed(
                crate::locale::text("The configuration directory service is unavailable.")
                    .to_string(),
            ));
            cx.notify();
            return;
        };

        self.recovery_directory_status = Some(RecoveryDirectoryStatus::Requesting);
        let executor = self.executor.clone();
        let cancellation = self.configuration_change_cancellation.child_token();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |operation_cancellation| async move {
                    directory
                        .open(kind, operation_cancellation)
                        .await
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.recovery_directory_status = Some(match result {
                    Ok(_) => RecoveryDirectoryStatus::Accepted,
                    Err(error) => {
                        RecoveryDirectoryStatus::Failed(crate::locale::static_text(error.public_message()).to_owned())
                    }
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
