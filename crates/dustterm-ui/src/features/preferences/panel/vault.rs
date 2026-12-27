//! Reads whether the vault is ready.

use gpui_kit::Context;
use dustterm_application::{PublicErrorCode, connections::credentials::VaultKeyAvailability};

use super::PreferencesPanel;

impl PreferencesPanel {
    pub(in crate::features::preferences) fn refresh_vault_availability(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.vault_loading || self.vault_busy {
            return;
        }
        let Some(service) = self.vault_keys.clone() else {
            self.vault_error =
                Some(crate::locale::text("The Vault key service is unavailable.").to_string());
            cx.notify();
            return;
        };

        self.vault_loading = true;
        self.vault_error = None;
        let executor = self.executor.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(|_| async move { service.availability().await })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.vault_loading = false;
                match result {
                    Ok(availability) => {
                        let ready = matches!(
                            availability,
                            VaultKeyAvailability::Ready { .. }
                                | VaultKeyAvailability::Created { .. }
                        );
                        panel.vault_availability = Some(availability);
                        panel.vault_error = None;
                        if ready {
                            panel.vault_outcome_unknown = false;
                            panel.vault_status = None;
                        }
                    }
                    Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                        panel.vault_outcome_unknown = true;
                        panel.vault_availability = None;
                        panel.vault_status = None;
                        panel.vault_error = Some(super::localized_error(&error));
                    }
                    Err(error) => panel.vault_error = Some(super::localized_error(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_integrations(&mut self, cx: &mut Context<Self>) {
        self.refresh_vault_protection(cx);
        let loading_documents = self.connectivity.load_documents(self.vault_keys.clone(), false, cx);
        if !loading_documents {
            self.refresh_vault_availability(cx);
        }
    }

    pub(in crate::features::preferences) fn refresh_integrations_on_modal_open(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.refresh_vault_protection(cx);
        let loading_documents = self.connectivity.load_documents(self.vault_keys.clone(), true, cx);
        if !loading_documents {
            self.refresh_vault_availability(cx);
        }
    }
}
