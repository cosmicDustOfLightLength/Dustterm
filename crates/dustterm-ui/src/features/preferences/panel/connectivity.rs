//! The parts of the settings that talk to services: the vault key and the notifications.

use std::sync::Arc;

use gpui_kit::{
    AppContext as _, Context, Entity, Subscription, Window,
    component::input::{InputEvent, TextareaState},
};
use dustterm_application::{
    AppError, ApplicationTaskExecutor, PublicErrorCode,
    connections::credentials::{
        VaultKeyAvailability, VaultKeyDocument, VaultKeyManagementService, VaultProtection,
    },
    platform::DesktopNotificationService,
};

use super::PreferencesPanel;

const KEY_DOCUMENT_MIN_HEIGHT: f32 = 256.0;

pub(in crate::features::preferences) struct ConnectivityState {
    pub(in crate::features::preferences) key_document: Entity<TextareaState>,
    pub(in crate::features::preferences) key_document_height: f32,
    /// The key decrypts all saved passwords, so it is shown only on request.
    pub(in crate::features::preferences) key_visible: bool,
    key_document_resize_origin: Option<(f32, f32)>,
    _key_subscription: Subscription,
    pub(in crate::features::preferences) key_loading: bool,
    pub(in crate::features::preferences) key_saving: bool,
    pub(in crate::features::preferences) key_loaded: bool,
    key_outcome_unknown: bool,
    key_refresh_pending: bool,
    pub(in crate::features::preferences) key_error: Option<String>,
    pub(in crate::features::preferences) key_status: Option<String>,
    key_generation: u64,
    key_edit_generation: u64,
    key_edited: bool,
    pub(super) executor: ApplicationTaskExecutor,
    notifications: Option<Arc<DesktopNotificationService>>,
}

impl ConnectivityState {
    pub(super) fn new(
        executor: ApplicationTaskExecutor,
        window: &mut Window,
        cx: &mut Context<PreferencesPanel>,
    ) -> Self {
        let key_document =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("schema_version = 1"));
        let _key_subscription = cx.subscribe(&key_document, |panel, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                panel.connectivity.key_edit_generation = panel
                    .connectivity
                    .key_edit_generation
                    .wrapping_add(1)
                    .max(1);
                panel.connectivity.key_edited = true;
                panel.connectivity.key_error = None;
                panel.connectivity.key_status = None;
                cx.notify();
            }
        });

        Self {
            key_document,
            key_document_height: KEY_DOCUMENT_MIN_HEIGHT,
            key_visible: false,
            key_document_resize_origin: None,
            _key_subscription,
            key_loading: false,
            key_saving: false,
            key_loaded: false,
            key_outcome_unknown: false,
            key_refresh_pending: false,
            key_error: None,
            key_status: None,
            key_generation: 0,
            key_edit_generation: 0,
            key_edited: false,
            executor,
            notifications: None,
        }
    }

    pub(in crate::features::preferences) fn begin_key_document_resize(&mut self, pointer_y: f32) {
        self.key_document_resize_origin = Some((pointer_y, self.key_document_height));
    }

    pub(in crate::features::preferences) fn resize_key_document(&mut self, pointer_y: f32) -> bool {
        let Some((origin_y, origin_height)) = self.key_document_resize_origin else {
            return false;
        };
        if !pointer_y.is_finite() {
            return false;
        }
        let next_height = (origin_height + pointer_y - origin_y).max(KEY_DOCUMENT_MIN_HEIGHT);
        if (next_height - self.key_document_height).abs() < f32::EPSILON {
            return false;
        }
        self.key_document_height = next_height;
        true
    }

    pub(in crate::features::preferences) fn finish_key_document_resize(&mut self) -> bool {
        self.key_document_resize_origin.take().is_some()
    }

    pub(super) fn load_documents(
        &mut self,
        vault_keys: Option<VaultKeyManagementService>,
        refresh: bool,
        cx: &mut Context<PreferencesPanel>,
    ) -> bool {
        if self.key_loading || self.key_saving {
            self.key_refresh_pending |= refresh;
            return false;
        }
        if self.key_edited || self.key_outcome_unknown {
            self.key_refresh_pending = false;
            return false;
        }
        if self.key_loaded && !refresh {
            return false;
        }
        self.key_refresh_pending = false;
        let Some(vault_keys) = vault_keys else {
            self.key_loaded = true;
            self.key_error =
                Some(crate::locale::text("The workspace key service is unavailable.").to_string());
            cx.notify();
            return false;
        };
        self.key_generation = self.key_generation.wrapping_add(1).max(1);
        let generation = self.key_generation;
        let edit_generation = self.key_edit_generation;
        let executor = self.executor.clone();
        self.key_loading = true;
        self.key_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let (availability, key_result) = read_vault_key_document(vault_keys).await;
                    Ok::<_, AppError>((availability, key_result))
                })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                let should_retry = {
                    let state = &mut panel.connectivity;
                    if generation != state.key_generation {
                        return;
                    }
                    state.key_loading = false;
                    state.key_loaded = true;
                    match result {
                        Ok((availability, key_result)) => {
                            panel.vault_availability = availability.clone();
                            panel.vault_error = None;
                            if availability.as_ref().is_some_and(|availability| {
                                matches!(
                                    availability,
                                    VaultKeyAvailability::Ready { .. }
                                        | VaultKeyAvailability::Created { .. }
                                )
                            }) {
                                panel.vault_outcome_unknown = false;
                                panel.vault_status = None;
                            }
                            if availability.is_none()
                                && let Err(error) = &key_result
                            {
                                panel.vault_outcome_unknown =
                                    error.public_code() == PublicErrorCode::OutcomeUnknown;
                                panel.vault_error = Some(super::localized_error(error));
                            }
                            if edit_generation == state.key_edit_generation {
                                match key_result {
                                    Ok(Some(document)) => {
                                        let source = document.as_str().to_owned();
                                        super::set_textarea(
                                            &state.key_document,
                                            source,
                                            window,
                                            cx,
                                        );
                                        state.key_edited = false;
                                        state.key_error = None;
                                    }
                                    Ok(None) => {
                                        super::set_textarea(
                                            &state.key_document,
                                            String::new(),
                                            window,
                                            cx,
                                        );
                                        state.key_edited = false;
                                        state.key_error = None;
                                    }
                                    Err(error) => {
                                        state.key_error = Some(super::localized_error(&error));
                                    }
                                }
                            } else {
                                state.key_edited = true;
                                if let Err(error) = key_result {
                                    state.key_error = Some(super::localized_error(&error));
                                }
                            }
                        }
                        Err(error) => {
                            let message = super::localized_error(&error);
                            state.key_error = Some(message.clone());
                            panel.vault_availability = None;
                            panel.vault_error = Some(message);
                            panel.vault_outcome_unknown =
                                error.public_code() == PublicErrorCode::OutcomeUnknown;
                        }
                    }
                    state.key_refresh_pending
                        && !state.key_edited
                        && !state.key_outcome_unknown
                };
                if should_retry {
                    panel.connectivity.load_documents(panel.vault_keys.clone(), true, cx);
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// The key file changed on disk: drops the text, also an edited one, and reads it again.
    pub(super) fn forget_document(
        &mut self,
        vault_keys: Option<VaultKeyManagementService>,
        cx: &mut Context<PreferencesPanel>,
    ) {
        self.key_edited = false;
        self.key_status = None;
        self.key_error = None;
        self.load_documents(vault_keys, true, cx);
    }

    pub(in crate::features::preferences) fn save_key(
        &mut self,
        service: Option<VaultKeyManagementService>,
        cx: &mut Context<PreferencesPanel>,
    ) {
        if self.key_loading || self.key_saving {
            return;
        }
        let Some(service) = service else {
            self.key_error = Some("The vault key service is unavailable".to_owned());
            cx.notify();
            return;
        };
        let source = self.key_document.read(cx).value().to_string();
        if source.trim().is_empty() {
            self.key_error =
                Some(crate::locale::text("The key document cannot be empty.").to_string());
            cx.notify();
            return;
        }

        let document = VaultKeyDocument::new(source.clone());
        let expected = VaultKeyDocument::new(source);
        let edit_generation = self.key_edit_generation;
        let executor = self.executor.clone();
        self.key_generation = self.key_generation.wrapping_add(1).max(1);
        let generation = self.key_generation;
        self.key_saving = true;
        self.key_error = None;
        self.key_status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    match service.save(document).await {
                        Ok(receipt) => Ok(KeySaveReceipt::Saved(receipt.backup_created)),
                        Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                            match service.read().await {
                                Ok(current) if current.as_str() == expected.as_str() => {
                                    Ok(KeySaveReceipt::Confirmed)
                                }
                                _ => Err(error),
                            }
                        }
                        Err(error) => Err(error),
                    }
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                let should_retry = {
                    let state = &mut panel.connectivity;
                    if state.key_generation != generation {
                        return;
                    }
                    state.key_saving = false;
                    match result {
                        Ok(KeySaveReceipt::Saved(backup)) => {
                            let unchanged = state.key_edit_generation == edit_generation;
                            state.key_edited = !unchanged;
                            state.key_outcome_unknown = false;
                            state.key_status = Some(if !unchanged {
                                crate::locale::text(
                                    "The submitted content was saved; newer edits are still unsaved",
                                ).to_string()
                            } else if backup {
                                crate::locale::text("Key saved with a backup of the previous file").to_string()
                            } else {
                                crate::locale::text("Key saved").to_string()
                            });
                            state.key_error = None;
                        }
                        Ok(KeySaveReceipt::Confirmed) => {
                            let unchanged = state.key_edit_generation == edit_generation;
                            state.key_edited = !unchanged;
                            state.key_outcome_unknown = false;
                            state.key_status = Some(if unchanged {
                                crate::locale::text(
                                    "Readback matches the edited key; the save is confirmed",
                                ).to_string()
                            } else {
                                crate::locale::text(
                                    "The submitted content was confirmed; newer edits are still unsaved",
                                ).to_string()
                            });
                        }
                        Err(error) => {
                            state.key_outcome_unknown |=
                                error.public_code() == PublicErrorCode::OutcomeUnknown;
                            state.key_error = Some(super::localized_error(&error));
                        }
                    }
                    if state.key_edited || state.key_outcome_unknown {
                        state.key_refresh_pending = false;
                    }
                    state.key_refresh_pending
                        && !state.key_edited
                        && !state.key_outcome_unknown
                };
                if should_retry {
                    panel.connectivity.load_documents(panel.vault_keys.clone(), true, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl PreferencesPanel {
    pub(crate) fn attach_notifications(
        &mut self,
        notifications: Option<Arc<DesktopNotificationService>>,
    ) {
        self.connectivity.notifications = notifications;
    }
}

enum KeySaveReceipt {
    Saved(bool),
    Confirmed,
}

async fn read_vault_key_document(
    service: VaultKeyManagementService,
) -> (
    Option<VaultKeyAvailability>,
    Result<Option<VaultKeyDocument>, AppError>,
) {
    let availability = match service.availability().await {
        Ok(availability) => availability,
        Err(error) => return (None, Err(error)),
    };

    let availability = if matches!(&availability, VaultKeyAvailability::NotInitialized) {
        match service.ensure().await {
            Ok(availability) => availability,
            Err(error) => return (None, Err(error)),
        }
    } else {
        availability
    };

    let protected = matches!(
        service.protection().await,
        Ok(VaultProtection::On { .. })
    );
    let document = if protected || matches!(&availability, VaultKeyAvailability::NotInitialized) {
        Ok(None)
    } else {
        service.read().await.map(Some)
    };

    (Some(availability), document)
}

#[cfg(test)]
#[path = "../../../../tests/unit/preferences_vault_bootstrap.rs"]
mod bootstrap_tests;
