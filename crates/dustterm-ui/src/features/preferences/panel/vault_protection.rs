//! Optional protection of saved passwords by a security key such as a YubiKey.

use dustterm_application::{
    AppResult, PublicErrorCode,
    connections::credentials::{SecretValue, VaultKeyManagementService, VaultProtection},
};
use gpui_kit::{
    AppContext as _, ClickEvent, ClipboardItem, Context, Entity, IntoElement, Window,
    assets::IconName,
    component::{Disableable, button::Button, input::InputState},
    div,
    prelude::*,
    px, rems,
};
use zeroize::Zeroizing;

use super::{
    super::{
        layout::{settings_group, settings_inline_notice, settings_row},
        render_settings::settings_input,
    },
    PreferencesPanel,
};
use crate::theme::ThemeTokens;

pub(in crate::features::preferences) struct VaultProtectionState {
    protection: Option<VaultProtection>,
    running: bool,
    error: Option<String>,
    /// Shown until the user confirms that it is written down; it exists nowhere else.
    recovery_code: Option<Zeroizing<String>>,
    code_input: Entity<InputState>,
}

#[derive(Clone, Copy)]
enum Action {
    TurnOn,
    TurnOff,
    Unlock,
    Lock,
}

impl VaultProtectionState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<PreferencesPanel>) -> Self {
        let code_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(crate::locale::text("Recovery code"))
        });
        Self {
            protection: None,
            running: false,
            error: None,
            recovery_code: None,
            code_input,
        }
    }

    /// The plain key can be shown and edited only while no security key protects it.
    pub(in crate::features::preferences) fn key_is_plain(&self) -> bool {
        !matches!(
            self.protection,
            Some(VaultProtection::Locked | VaultProtection::Unlocked)
        )
    }
}

impl PreferencesPanel {
    pub(super) fn refresh_vault_protection(&mut self, cx: &mut Context<Self>) {
        self.run_vault_protection(cx, |_| async { Ok(None) });
    }

    fn start_vault_action(&mut self, action: Action, cx: &mut Context<Self>) {
        self.run_vault_protection(cx, move |keys| async move {
            match action {
                Action::TurnOn => return keys.protect().await.map(Some),
                Action::TurnOff => keys.unprotect().await?,
                Action::Unlock => keys.unlock().await?,
                Action::Lock => keys.lock().await?,
            }
            Ok(None)
        });
    }

    fn unlock_vault_with_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.vault_protection.code_input.clone();
        let code = SecretValue::new(input.read(cx).value().to_string());
        super::set_input(&input, String::new(), window, cx);
        self.run_vault_protection(cx, move |keys| async move {
            keys.unlock_with_code(code).await?;
            Ok(None)
        });
    }

    /// Runs `work`, then reads the state back.
    fn run_vault_protection<W, F>(&mut self, cx: &mut Context<Self>, work: W)
    where
        W: FnOnce(VaultKeyManagementService) -> F + Send + 'static,
        F: Future<Output = AppResult<Option<SecretValue>>> + Send,
    {
        let Some(keys) = self.vault_keys.clone() else {
            return;
        };
        if self.vault_protection.running {
            return;
        }
        self.vault_protection.running = true;
        self.vault_protection.error = None;
        let was_plain = self.vault_protection.key_is_plain();
        let executor = self.executor.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let result = work(keys.clone()).await;
                    Ok((result, keys.protection().await))
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                let state = &mut panel.vault_protection;
                state.running = false;
                let (result, protection) = match result {
                    Ok(result) => result,
                    Err(error) => (Err(error.clone()), Err(error)),
                };
                state.protection = protection.ok();
                match result {
                    Ok(Some(code)) => state.recovery_code = Some(code.into_zeroizing()),
                    Ok(None) => {}
                    Err(error) => {
                        state.error = Some(match error.public_code() {
                            PublicErrorCode::OutcomeUnknown => super::localized_error(&error),
                            _ => crate::locale::text(crate::locale::static_text(error.public_message())).to_string(),
                        });
                    }
                }
                if was_plain != state.key_is_plain() {
                    panel.connectivity.key_visible = false;
                    panel
                        .connectivity
                        .forget_document(panel.vault_keys.clone(), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::features::preferences) fn render_vault_protection(
        &self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = &self.vault_protection;
        let description = match state.protection {
            None | Some(VaultProtection::Unavailable) => {
                "Works only on Windows for now, with a key such as a YubiKey."
            }
            Some(VaultProtection::Off) => {
                "Off. When it is on, saved passwords open only after the PIN and a touch of a key such as a YubiKey."
            }
            Some(VaultProtection::Locked) => {
                "On. Saved passwords are locked; the first connection asks for the key."
            }
            Some(VaultProtection::Unlocked) => {
                "On. Saved passwords are unlocked and lock again after 15 minutes without use."
            }
        };
        let button = |id: &'static str, label: &'static str, action: Action, cx: &mut Context<Self>| {
            Button::new(id)
                .compact()
                .outline()
                .label(crate::locale::text(label))
                .disabled(state.running)
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.start_vault_action(action, cx);
                }))
        };
        let mut buttons = div().flex().flex_wrap().items_center().gap_2();
        match state.protection {
            None | Some(VaultProtection::Unavailable) => {}
            Some(VaultProtection::Off) => {
                buttons = buttons.child(button("vault-key-on", "Turn on", Action::TurnOn, cx));
            }
            Some(VaultProtection::Locked) => {
                buttons = buttons
                    .child(button("vault-key-unlock", "Unlock", Action::Unlock, cx))
                    .child(button("vault-key-off", "Turn off", Action::TurnOff, cx));
            }
            Some(VaultProtection::Unlocked) => {
                buttons = buttons
                    .child(button("vault-key-lock", "Lock now", Action::Lock, cx))
                    .child(button("vault-key-off", "Turn off", Action::TurnOff, cx));
            }
        }
        let details = || {
            div()
                .w_full()
                .px(theme.metrics.panel_padding)
                .pb(theme.metrics.panel_padding)
                .flex()
                .flex_col()
                .gap(theme.metrics.gap)
        };

        settings_group(theme)
            .child(settings_row(
                Some(IconName::ShieldAlert),
                crate::locale::text("Security key"),
                Some(crate::locale::text(description).into()),
                buttons,
                false,
                theme,
            ))
            .when(state.protection == Some(VaultProtection::Locked), |card| {
                card.child(
                    details().child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(rems(12.))
                                    .child(settings_input(&state.code_input, theme)),
                            )
                            .child(
                                Button::new("vault-key-code")
                                    .compact()
                                    .outline()
                                    .label(crate::locale::text("Unlock with the code"))
                                    .disabled(state.running)
                                    .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                        panel.unlock_vault_with_code(window, cx);
                                    })),
                            ),
                    ),
                )
            })
            .when_some(state.recovery_code.clone(), |card, code| {
                let copied = code.clone();
                card.child(
                    details()
                        .child(settings_inline_notice(
                            IconName::TriangleAlert,
                            crate::locale::text(
                                "Write this recovery code down and keep it away from this computer. It opens the saved passwords if the key is lost or broken, and it is shown only now.",
                            ),
                            theme.warning,
                            theme,
                        ))
                        .child(
                            div()
                                .w_full()
                                .p(theme.metrics.gap)
                                .bg(theme.code_surface())
                                .border_1()
                                .border_color(theme.border)
                                .rounded(theme.control_radius)
                                .font_family("monospace")
                                .text_size(theme.text_sm)
                                .line_height(px(22.))
                                .child(code.to_string()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    Button::new("vault-key-code-copy")
                                        .compact()
                                        .outline()
                                        .label(crate::locale::text("Copy"))
                                        .on_click(move |_: &ClickEvent, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copied.to_string(),
                                            ));
                                        }),
                                )
                                .child(
                                    Button::new("vault-key-code-done")
                                        .compact()
                                        .outline()
                                        .label(crate::locale::text("I have written it down"))
                                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                            panel.vault_protection.recovery_code = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .when_some(state.error.clone(), |card, error| {
                card.child(details().child(settings_inline_notice(
                    IconName::CircleAlert,
                    error,
                    theme.error,
                    theme,
                )))
            })
    }
}
