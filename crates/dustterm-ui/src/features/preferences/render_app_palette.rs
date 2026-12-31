//! Choice of the application colours with a preview.

use gpui_kit::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    WindowAppearance,
    component::{
        FocusableExt as _, Sizable as _,
        button::Button,
        menu::{DropdownMenu as _, PopupMenuItem},
        radio::{Radio, RadioGroup},
    },
    div,
    prelude::FluentBuilder as _,
    px, relative, rems, assets::IconName, component::Disableable as _,
};
use dustterm_application::preferences::{
    AppColorScheme, SettingsSnapshot, settings::CustomAppColors,
};

use crate::theme::ThemeTokens;

use super::{
    panel::{
        PreferencesPanel,
        color_fields::{ColorField, ColorTarget},
    },
    render_settings::{SettingsGridGap, settings_grid_rows, settings_input},
};

const PALETTE_COLUMN_BASIS_THREE: f32 = 0.30;
const PALETTE_COLUMN_BASIS_TWO: f32 = 0.46;

pub(super) fn app_color_scheme_choices(
    settings: &SettingsSnapshot,
    appearance: WindowAppearance,
    disabled: bool,
    narrow_two_column: bool,
    theme: ThemeTokens,
    cx: &mut Context<PreferencesPanel>,
) -> RadioGroup {
    let (selected, mode) = (settings.app_color_scheme, settings.theme_mode);
    let custom = settings.custom_app_colors;
    let column_basis = if narrow_two_column {
        PALETTE_COLUMN_BASIS_TWO
    } else {
        PALETTE_COLUMN_BASIS_THREE
    };
    let radios = AppColorScheme::ALL
        .into_iter()
        .map(|scheme| {
            let name = crate::locale::text(color_scheme_name(scheme));
            // Before the first use the own palette is a copy of the current one.
            let shown = if scheme == AppColorScheme::Custom && custom == CustomAppColors::default() {
                selected
            } else {
                scheme
            };
            let preview = ThemeTokens::for_colors(appearance, mode, shown, &custom);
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
                .label(name.clone())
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
        .on_change(cx.listener(|panel, index: &usize, window, cx| {
            if let Some(next) = AppColorScheme::ALL.get(*index).copied() {
                panel.choose_app_colors(next, window, cx);
            }
        }))
}

/// A label, a picker and a field for `#RRGGBB`.
pub(super) fn color_field_row(
    field: &ColorField,
    locked: bool,
    theme: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let id = field.target.id();
    let label = field.target.label();
    let picker = if locked {
        div()
            .size(px(32.))
            .rounded(theme.control_radius)
            .border_1()
            .border_color(theme.border)
            .bg(field.picker.read(cx).value().unwrap_or(theme.foreground))
            .into_any_element()
    } else {
        field.picker_view.clone().into_any_element()
    };
    div()
        .id(format!("color-row-{id}"))
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(label),
        )
        .child(div().flex_shrink_0().child(picker))
        .child(
            div().w(px(92.)).flex_shrink_0().child(
                settings_input(&field.input, theme)
                    .accessibility_id(format!("color-{id}"))
                    .disabled(locked)
                    .text_size(theme.text_xs)
                    .px_2()
                    .w_full(),
            ),
        )
}

/// The own colours of the mode that is on the screen now.
pub(super) fn app_color_editor(
    fields: &[ColorField],
    dark: bool,
    locked: bool,
    wide: bool,
    theme: ThemeTokens,
    cx: &mut Context<PreferencesPanel>,
) -> impl IntoElement {
    let rows = fields
        .iter()
        .filter(|field| matches!(field.target, ColorTarget::App { dark: of, .. } if of == dark))
        .map(|field| color_field_row(field, locked, theme, cx).into_any_element())
        .collect::<Vec<_>>();
    let panel = cx.entity().downgrade();
    div()
        .id("app-color-editor")
        .w_full()
        .flex()
        .flex_col()
        .gap(theme.metrics.gap)
        .p(theme.metrics.panel_padding)
        .rounded(theme.control_radius)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_size(theme.text_sm).child(crate::locale::text(if dark {
                    "Dark theme"
                } else {
                    "Light theme"
                })))
                .child(
                    Button::new("app-colors-copy")
                        .small()
                        .outline()
                        .icon(IconName::Copy)
                        .label(crate::locale::text("Copy from a palette"))
                        .disabled(locked)
                        .dropdown_menu(move |mut menu, _, _| {
                            for scheme in AppColorScheme::ALL {
                                if scheme == AppColorScheme::Custom {
                                    continue;
                                }
                                let panel = panel.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(color_scheme_name(scheme)).on_click(
                                        move |_, window, app| {
                                            let _ = panel.update(app, |panel, cx| {
                                                panel.copy_app_colors(scheme, dark, window, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                ),
        )
        .child(settings_grid_rows(
            rows,
            if wide { &[1.0, 1.0][..] } else { &[1.0] },
            SettingsGridGap::Pairs,
            false,
        ))
        .child(
            div()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(crate::locale::text(
                    "The dark and the light theme have their own colors; change the appearance mode to set the other one. Text that could not be read becomes lighter or darker by itself.",
                )),
        )
}

fn color_scheme_name(scheme: AppColorScheme) -> &'static str {
    match scheme {
        AppColorScheme::Dustterm => "Dustterm",
        AppColorScheme::JetBrains => "JetBrains",
        AppColorScheme::Fleet => "Fleet",
        AppColorScheme::Xcode => "Xcode",
        AppColorScheme::Claude => "Claude",
        AppColorScheme::VsCode => "VS Code",
        AppColorScheme::Custom => "Custom",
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
