//! The window that asks for the master password of the vault.

use std::{cell::RefCell, rc::Rc};

use dustterm_application::connections::master_password::MasterPasswordQuestion;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Window,
    assets::IconName,
    component::{
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};
use zeroize::Zeroizing;

use super::RootView;
use crate::theme::ThemeTokens;

/// Closing the dialog drops the question, which refuses it.
type Pending = Rc<RefCell<Option<MasterPasswordQuestion>>>;

impl RootView {
    pub(super) fn answer_master_password_questions(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.services.master_password.clone() else {
            return;
        };
        let mut questions = prompt.listen();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(question) = questions.recv().await {
                if this
                    .update_in(cx, |_, window, cx| open_question(question, window, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }
}

fn open_question(question: MasterPasswordQuestion, window: &mut Window, cx: &mut App) {
    let wrong = question.wrong;
    let pending: Pending = Rc::new(RefCell::new(Some(question)));
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .masked(true)
            .placeholder(crate::locale::text("Master password"))
    });
    let enter = Rc::new(window.subscribe(&input, cx, {
        let pending = pending.clone();
        move |input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                submit(&pending, &input, window, cx);
            }
        }
    }));
    let field = input.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let theme = ThemeTokens::current(window, cx);
        // The subscription lives as long as the dialog.
        let _ = &enter;
        let (confirmed, confirmed_input) = (pending.clone(), input.clone());
        dialog
            .centered()
            .w(px(420.))
            .close_button(false)
            .overlay_closable(false)
            .title(crate::locale::text("Unlock the key vault"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().child(crate::locale::text(
                        "Type the master password to open the saved passwords and private keys.",
                    )))
                    .child(Input::new(&input).mask_toggle())
                    .when(wrong, |body| {
                        body.child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(theme.error)
                                .child(crate::locale::text("The master password is not correct")),
                        )
                    }),
            )
            .footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("master-password-cancel")
                            .icon(IconName::X)
                            .label(crate::locale::text("Cancel"))
                            .on_click(|_, window, app| window.close_dialog(app)),
                    )
                    .child(
                        Button::new("master-password-unlock")
                            .primary()
                            .icon(IconName::LockOpen)
                            .label(crate::locale::text("Unlock"))
                            .on_click(move |_, window, app| {
                                submit(&confirmed, &confirmed_input, window, app);
                            }),
                    ),
            )
            .on_cancel(|_, _, _| true)
            .on_ok(|_, _, _| false)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| input.focus(window, cx));
    });
}

fn submit(pending: &Pending, input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let password = Zeroizing::new(input.read(cx).value().to_string());
    if password.is_empty() {
        return;
    }
    let Some(question) = pending.borrow_mut().take() else {
        return;
    };
    input.update(cx, |input, cx| input.set_value("", window, cx));
    question.answer(password);
    window.close_dialog(cx);
}
