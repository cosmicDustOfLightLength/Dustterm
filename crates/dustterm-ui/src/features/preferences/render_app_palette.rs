//! Choice of the application colours with a preview.

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    WindowAppearance,
    component::{
        FocusableExt as _,
        radio::{Radio, RadioGroup},
    },
    div,
    prelude::FluentBuilder as _,
    relative, rems,
};
use dustterm_application::preferences::{AppColorScheme, ThemeMode};

use crate::theme::ThemeTokens;

use super::panel::PreferencesPanel;

const PALETTE_COLUMN_BASIS_THREE: f32 = 0.30;
const PALETTE_COLUMN_BASIS_TWO: f32 = 0.46;

pub(super) fn app_color_scheme_choices(
    selected: AppColorScheme,
    mode: ThemeMode,
    appearance: WindowAppearance,
    disabled: bool,
    narrow_two_column: bool,
    theme: ThemeTokens,
    cx: &mut Context<PreferencesPanel>,
) -> RadioGroup {
    let column_basis = if narrow_two_column {
        PALETTE_COLUMN_BASIS_TWO
    } else {
        PALETTE_COLUMN_BASIS_THREE
    };
    let radios = AppColorScheme::ALL
        .into_iter()
        .map(|scheme| {
            let name = color_scheme_name(scheme);
            let preview = ThemeTokens::for_scheme(appearance, mode, scheme);
            let selected_here = scheme == selected;
            Radio::new(scheme.as_str())
                .debug_selector(move || format!("app-color-{}", scheme.as_str()))
                .flex_basis(relative(column_basis))
                .flex_grow(1.)
                .max_w(relative(1.))
                .min_w(rems(0.))
                .p_2()
                .rounded(theme.control_radius)
                .border_1()
                .border_color(if selected_here {
                    theme.accent.opacity(0.45)
                } else {
                    theme.border
                })
                .bg(if selected_here {
                    theme.surface_selected()
                } else {
                    theme.muted_surface()
                })
                .when(!disabled, |radio| {
                    radio.hover(move |style| {
                        style.bg(if selected_here {
                            theme.surface_selected()
                        } else {
                            theme.surface_hover()
                        })
                    })
                })
                .when(disabled, |radio| radio.opacity(0.6))
                .label(name)
                .accessibility_label(crate::locale::text(format!("App color scheme: {name}")))
                .focus_ring(true)
                .child(palette_preview(preview))
        })
        .collect::<Vec<_>>();

    RadioGroup::horizontal("app-color-schemes")
        .w_full()
        .min_w(rems(0.))
        .disabled(disabled)
        .selected_index(
            AppColorScheme::ALL
                .iter()
                .position(|scheme| *scheme == selected),
        )
        .children(radios)
        .on_change(cx.listener(|panel, index: &usize, _, cx| {
            if let Some(next) = AppColorScheme::ALL.get(*index).copied() {
                panel.edit_settings(|settings| settings.app_color_scheme = next, cx);
            }
        }))
}

fn color_scheme_name(scheme: AppColorScheme) -> &'static str {
    match scheme {
        AppColorScheme::Dustterm => "Dustterm",
        AppColorScheme::JetBrains => "JetBrains",
        AppColorScheme::Fleet => "Fleet",
        AppColorScheme::Xcode => "Xcode",
        AppColorScheme::Claude => "Claude",
        AppColorScheme::VsCode => "VS Code",
    }
}

fn palette_preview(theme: ThemeTokens) -> impl IntoElement {
    div()
        .w_full()
        .h_8()
        .overflow_hidden()
        .rounded(theme.radius_sm)
        .border_1()
        .border_color(theme.border.opacity(0.65))
        .bg(theme.background)
        .flex()
        .child(div().w_3().h_full().bg(theme.sidebar))
        .child(
            div()
                .flex_1()
                .min_w(rems(0.))
                .h_full()
                .p_1()
                .flex()
                .flex_col()
                .gap_1()
                .bg(theme.panel)
                .child(
                    div()
                        .w_6()
                        .h_1()
                        .rounded(theme.radius_sm)
                        .bg(theme.foreground),
                )
                .child(div().w_8().h_1().rounded(theme.radius_sm).bg(theme.muted))
                .child(div().w_4().h_1().rounded(theme.radius_sm).bg(theme.accent)),
        )
}

#[cfg(test)]
#[path = "../../../tests/unit/preferences_app_palette.rs"]
mod tests;
