//! Compares suggested profile changes with the current ones.

use gpui_kit::{
    Context, IntoElement, SharedString, WeakEntity, Window,
    component::{
        WindowExt as _,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::preferences::ProfileScanConflict;

use crate::{features::preferences::panel::PreferencesPanel, theme::ThemeTokens};

impl PreferencesPanel {
    pub(super) fn review_profile_scan(
        &self,
        theme: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_rescan_profiles() || self.profile_scan.conflicts.is_empty() {
            return;
        }
        let conflicts = self.profile_scan.conflicts.clone();
        let panel = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, _| {
            let single = match conflicts.as_slice() {
                [conflict] => Some(conflict),
                _ => None,
            };
            dialog
                .entrance(gpui_kit::component::dialog::DialogEntrance::Fade)
                .title(crate::locale::text("Review startup settings"))
                .width(px(560.))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted)
                        .child(crate::locale::text(
                            "Replacing updates only the shell path and arguments.",
                        )),
                )
                .child(
                    div()
                        .id("profile-scan-conflicts")
                        .max_h(window.viewport_size().height * 0.45)
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .children(conflicts.iter().map(|conflict| {
                            scan_conflict_row(
                                conflict,
                                theme,
                                single
                                    .is_none()
                                    .then(|| scan_overwrite_button(conflict, panel.clone())),
                            )
                        })),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("profile-scan-close")
                                .label(crate::locale::text("Close"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .when_some(single, |footer, conflict| {
                            footer.child(scan_overwrite_button(conflict, panel.clone()).primary())
                        }),
                )
        });
    }
}

fn scan_conflict_row(
    conflict: &ProfileScanConflict,
    theme: ThemeTokens,
    action: Option<Button>,
) -> impl IntoElement {
    let current = &conflict.current().profile;
    let suggested = conflict.suggested();
    let comparison = div()
        .flex()
        .flex_col()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(scan_launch_values(
            crate::locale::text("Current"),
            &current.shell,
            &current.args,
            theme,
        ))
        .child(
            div()
                .border_t_1()
                .border_color(theme.border)
                .child(scan_launch_values(
                    crate::locale::text("Discovered"),
                    &suggested.shell,
                    &suggested.args,
                    theme,
                )),
        );
    let name = current.name.clone();
    div()
        .flex_shrink_0()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(name),
        )
        .child(comparison)
        .when_some(action, |row, button| {
            row.child(div().flex().justify_end().child(button.compact()))
        })
}

fn scan_overwrite_button(
    conflict: &ProfileScanConflict,
    panel: WeakEntity<PreferencesPanel>,
) -> Button {
    let current = &conflict.current().profile;
    let id = format!("profile-scan-overwrite-{}", current.id);
    let action_label =
        crate::locale::text(format!("Replace startup settings for {}", current.name));
    let conflict = conflict.clone();
    Button::new(id)
        .label(crate::locale::text("Replace startup settings"))
        .accessibility_label(action_label)
        .on_click(move |_, window, cx| {
            window.close_dialog(cx);
            let _ = panel.update(cx, |panel, cx| {
                panel.overwrite_scanned_profile(conflict.clone(), window, cx);
            });
        })
}

fn scan_launch_values(
    label: SharedString,
    shell: &str,
    args: &[String],
    theme: ThemeTokens,
) -> impl IntoElement {
    let arguments: SharedString = if args.is_empty() {
        crate::locale::text("No arguments")
    } else {
        args.iter()
            .map(|arg| format!("{arg:?}"))
            .collect::<Vec<_>>()
            .join("  ")
            .into()
    };
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .text_sm()
        .child(
            div()
                .text_color(theme.field_label)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(label),
        )
        .child(div().min_w_0().child(shell.to_owned()))
        .child(div().min_w_0().text_color(theme.muted).child(arguments))
}
