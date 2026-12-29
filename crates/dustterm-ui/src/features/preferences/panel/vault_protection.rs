//! Optional protection of saved passwords by a master password or a key such as a YubiKey.

use dustterm_application::{
    AppResult, PublicErrorCode,
    connections::{
        credentials::{
            NewProtection, ProtectionMethod, SecretValue, VaultKeyManagementService,
            VaultProtection,
        },
        master_password::master_password_problem,
    },
};
use gpui_kit::{
    AppContext as _, ClickEvent, ClipboardItem, Context, Entity, IntoElement, Window,
    assets::IconName,
    component::{
        Disableable,
        button::Button,
        input::{InputEvent, InputState},
    },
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
    /// The form of a new master password is open.
    editing_password: bool,
    password_inputs: [Entity<InputState>; 2],
}

#[derive(Clone, Copy)]
enum Action {
    UseSecurityKey,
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
        let password_inputs = ["New master password", "Repeat the master password"].map(|label| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(crate::locale::text(label))
            });
            cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
            input
        });
        Self {
            editing_password: false,
            password_inputs,
            protection: None,
            running: false,
            error: None,
            recovery_code: None,
            code_input,
        }
    }

    /// The plain key can be shown and edited only while nothing protects it.
    pub(in crate::features::preferences) fn key_is_plain(&self) -> bool {
        !matches!(self.protection, Some(VaultProtection::On { .. }))
    }
}

impl PreferencesPanel {
    pub(super) fn refresh_vault_protection(&mut self, cx: &mut Context<Self>) {
        self.run_vault_protection(cx, |_| async { Ok(None) });
    }

    fn start_vault_action(&mut self, action: Action, cx: &mut Context<Self>) {
        self.run_vault_protection(cx, move |keys| async move {
            match action {
                Action::UseSecurityKey => {
                    return keys.protect(NewProtection::SecurityKey).await.map(Some);
                }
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

    fn show_password_form(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.vault_protection.editing_password = open;
        self.vault_protection.error = None;
        let inputs = self.vault_protection.password_inputs.clone();
        for input in &inputs {
            super::set_input(input, String::new(), window, cx);
        }
        if open {
            inputs[0].update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// What is wrong with the typed passwords; `None` when they can be used.
    fn new_password_problem(&self, cx: &Context<Self>) -> Option<&'static str> {
        let [first, second] = &self.vault_protection.password_inputs;
        let (first, second) = (first.read(cx).value(), second.read(cx).value());
        master_password_problem(&first)
            .or_else(|| (first != second).then_some("Both passwords have to be the same"))
    }

    fn save_new_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault_protection.running || self.new_password_problem(cx).is_some() {
            return;
        }
        let password = self.vault_protection.password_inputs[0].read(cx).value();
        let password = SecretValue::new(password.to_string());
        self.show_password_form(false, window, cx);
        self.run_vault_protection(cx, move |keys| async move {
            keys.protect(NewProtection::MasterPassword(password)).await.map(Some)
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
        let buttons = || div().flex().flex_wrap().items_center().gap_2();
        let password_button = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            Button::new(id)
                .compact()
                .outline()
                .label(crate::locale::text(label))
                .disabled(state.running || state.editing_password)
                .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                    panel.show_password_form(true, window, cx);
                }))
        };
        let row = |icon, title: &'static str, description: &'static str, actions, divider| {
            settings_row(
                Some(icon),
                crate::locale::text(title),
                Some(crate::locale::text(description).into()),
                actions,
                divider,
                theme,
            )
        };
        let locked = matches!(
            state.protection,
            Some(VaultProtection::On { unlocked: false, .. })
        );
        let password_problem = self.new_password_problem(cx);
        let typed = !state.password_inputs[0].read(cx).value().is_empty();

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
            .map(|card| match state.protection {
                None => card,
                Some(VaultProtection::Off { security_key }) => card
                    .child(row(
                        IconName::KeyRound,
                        "Master password",
                        "Off. When it is on, saved passwords open only after you type it. The key on the disk disappears, so a copied folder is not enough to read them.",
                        buttons().child(password_button("vault-password-on", "Turn on", cx)),
                        false,
                    ))
                    // The form of the password takes this place.
                    .when(!state.editing_password, |card| {
                        card.child(row(
                        IconName::ShieldAlert,
                        "Security key",
                        if security_key {
                            "Off. When it is on, saved passwords open only after the PIN and a touch of a key such as a YubiKey."
                        } else {
                            "Works only on Windows for now, with a key such as a YubiKey."
                        },
                        buttons().when(security_key, |actions| {
                            actions.child(button(
                                "vault-key-on",
                                "Turn on",
                                Action::UseSecurityKey,
                                cx,
                            ))
                        }),
                        true,
                    ))
                    }),
                Some(VaultProtection::On { method, unlocked }) => {
                    let password = method == ProtectionMethod::MasterPassword;
                    let description = match (unlocked, password) {
                        (true, _) => {
                            "On. Saved passwords are unlocked and lock again after 15 minutes without use."
                        }
                        (false, true) => {
                            "On. Saved passwords are locked; the first connection asks for the master password."
                        }
                        (false, false) => {
                            "On. Saved passwords are locked; the first connection asks for the key."
                        }
                    };
                    let actions = if unlocked {
                        buttons().child(button("vault-key-lock", "Lock now", Action::Lock, cx))
                    } else {
                        buttons().child(button("vault-key-unlock", "Unlock", Action::Unlock, cx))
                    };
                    card.child(row(
                        if password { IconName::KeyRound } else { IconName::ShieldAlert },
                        if password { "Master password" } else { "Security key" },
                        description,
                        actions
                            .when(password, |actions| {
                                actions.child(password_button("vault-password-change", "Change", cx))
                            })
                            .child(button("vault-key-off", "Turn off", Action::TurnOff, cx)),
                        false,
                    ))
                }
            })
            .when(state.editing_password, |card| {
                card.child(
                    details()
                        .children(
                            state
                                .password_inputs
                                .iter()
                                .map(|input| settings_input(input, theme).mask_toggle()),
                        )
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(match password_problem {
                                    Some(_) if typed => theme.warning,
                                    _ => theme.muted,
                                })
                                .child(crate::locale::text(match password_problem {
                                    Some(problem) if typed => problem,
                                    _ => "A good master password is a few unrelated words. Nobody can recover it.",
                                })),
                        )
                        .child(
                            buttons()
                                .child(
                                    Button::new("vault-password-save")
                                        .compact()
                                        .outline()
                                        .label(crate::locale::text("Protect with this password"))
                                        .disabled(state.running || password_problem.is_some())
                                        .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                            panel.save_new_password(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("vault-password-cancel")
                                        .compact()
                                        .outline()
                                        .label(crate::locale::text("Cancel"))
                                        .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                            panel.show_password_form(false, window, cx);
                                        })),
                                ),
                        ),
                )
            })
            .when(locked, |card| {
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
                                "Write this recovery code down and keep it away from this computer. It opens the saved passwords if you forget the password or lose the key, and it is shown only now.",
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
