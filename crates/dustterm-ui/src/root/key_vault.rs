//! The padlock in the toolbar: shows whether the key vault is locked, and locks or unlocks it.

use std::time::Duration;

use dustterm_application::{PublicErrorCode, connections::credentials::VaultProtection};
use gpui_kit::{Context, SharedString};

use super::RootView;

/// What the padlock tells; `None` means that the vault is locked.
pub(super) fn tooltip(left: Option<Duration>) -> SharedString {
    match left {
        None => crate::locale::text("The key vault is locked. Click to unlock it."),
        Some(Duration::MAX) => crate::locale::text(
            "The key vault is unlocked until Dustterm closes. Click to lock it.",
        ),
        Some(left) => {
            let minutes = left.as_secs().div_ceil(60);
            let time = match (minutes / 60, minutes % 60) {
                (0, minutes) => format!("{minutes} min"),
                (hours, 0) => format!("{hours} h"),
                (hours, minutes) => format!("{hours} h {minutes} min"),
            };
            crate::locale::text(format!(
                "The key vault is unlocked and locks in {time}. Click to lock it."
            ))
        }
    }
}

impl RootView {
    pub(super) fn watch_key_vault(&mut self, cx: &mut Context<Self>) {
        let Some(keys) = self.services.vault_keys.clone() else {
            return;
        };
        let Some(mut changes) = keys.lock_changes() else {
            return;
        };
        let executor = self.services.executor.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let keys = keys.clone();
                let protection = executor
                    .run(move |_| async move { keys.protection().await })
                    .await;
                let shown = this.update(cx, |root, cx| {
                    // Without an answer the padlock stays as it was.
                    if let Ok(protection) = protection {
                        root.show_key_vault_state(protection, cx);
                    }
                });
                if shown.is_err() || changes.changed().await.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn show_key_vault_state(&mut self, protection: VaultProtection, cx: &mut Context<Self>) {
        let unlocked = match protection {
            VaultProtection::Off { .. } => None,
            VaultProtection::On { unlocked, .. } => Some(unlocked),
        };
        self.preferences_panel.update(cx, |panel, cx| {
            panel.show_vault_protection(protection, cx);
        });
        if self.key_vault_unlocked != unlocked {
            self.key_vault_unlocked = unlocked;
            if let Some(logs) = self.logs_view.clone() {
                logs.update(cx, |logs, cx| logs.key_vault_changed(cx));
            }
            cx.notify();
        }
    }

    pub(super) fn toggle_key_vault(&mut self, cx: &mut Context<Self>) {
        let (Some(keys), Some(unlocked)) =
            (self.services.vault_keys.clone(), self.key_vault_unlocked)
        else {
            return;
        };
        if self.key_vault_busy {
            return;
        }
        self.key_vault_busy = true;
        let executor = self.services.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    if unlocked { keys.lock().await } else { keys.unlock().await }
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                root.key_vault_busy = false;
                // Whoever closed the question knows that the vault stays locked.
                if let Err(error) = result
                    && error.public_code() != PublicErrorCode::Cancelled
                {
                    root.status =
                        Some(crate::locale::static_text(error.public_message()).to_owned().into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_padlock_tells_the_time_left() {
        let text = |seconds| tooltip(Some(Duration::from_secs(seconds))).to_string();
        assert!(text(1).contains(" 1 min."));
        assert!(text(42 * 60).contains(" 42 min."));
        assert!(text(4 * 3600).contains(" 4 h."));
        assert!(text(3 * 3600 + 5 * 60 - 20).contains(" 3 h 5 min."));
        assert!(tooltip(Some(Duration::MAX)).contains("closes"));
        assert!(tooltip(None).contains("locked. "));
    }
}
