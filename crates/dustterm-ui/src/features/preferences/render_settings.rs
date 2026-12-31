//! Theme, interface look and background.

use super::{
    BackgroundFit, InterfaceDensity, ThemeMode, WindowBackdrop,
    layout::{
        SettingsChoiceTileSpec, settings_block, settings_choice_tile, settings_field,
        settings_group, settings_group_body, settings_page_header, settings_readable_width,
        settings_row, settings_scroll_page, settings_section_heading,
    },
    panel::{PreferencesPanel, keyboard_platform},
    render_app_palette::{app_color_editor, app_color_scheme_choices},
    render_interface_font::interface_font_select,
    validate_settings,
};
use crate::theme::{ThemeTokens, is_dark_mode};
use gpui_kit::{
    ClickEvent, Context, Entity, IntoElement, SharedString, Window,
    assets::IconName,
    component::{
        Disableable, Sizable as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        input::Input,
        select::Select,
        slider::{Slider, SliderState},
        switch::Switch,
    },
    div,
    prelude::*,
    px, relative, rems,
};
use dustterm_application::preferences::settings::{MAX_INTERFACE_SCALE, MIN_INTERFACE_SCALE};

pub(super) fn settings_input(
    input: &Entity<gpui_kit::component::input::InputState>,
    theme: ThemeTokens,
) -> Input {
    Input::new(input)
        .bg(theme.field_surface())
        .border_color(theme.strong_border())
        .rounded(theme.control_radius)
        .font_weight(gpui_kit::FontWeight::NORMAL)
}

pub(super) fn settings_ghost_variant(
    theme: ThemeTokens,
    cx: &gpui_kit::App,
) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .foreground(theme.settings_choice_foreground(false))
        .hover(theme.surface_hover())
        .active(theme.surface_hover())
}

#[derive(Clone, Copy)]
struct DensityChoiceSpec {
    id: &'static str,
    value: InterfaceDensity,
    label_en: &'static str,
    description_en: &'static str,
}

const DENSITY_CHOICES: [DensityChoiceSpec; 3] = [
    DensityChoiceSpec {
        id: "density-compact",
        value: InterfaceDensity::Compact,
        label_en: "Compact",
        description_en: "More compact for smaller screens.",
    },
    DensityChoiceSpec {
        id: "density-comfortable",
        value: InterfaceDensity::Comfortable,
        label_en: "Comfortable",
        description_en: "Default spacing.",
    },
    DensityChoiceSpec {
        id: "density-spacious",
        value: InterfaceDensity::Spacious,
        label_en: "Spacious",
        description_en: "More spacing.",
    },
];

/// Marked places of the interface size slider, in percent; the values between them can be chosen too.
const INTERFACE_SCALE_MARKS: [u16; 6] = [80, 100, 125, 150, 175, 200];

#[derive(Clone, Copy)]
struct WindowBackdropChoiceSpec {
    id: &'static str,
    value: WindowBackdrop,
    label_en: &'static str,
    description_en: &'static str,
}

const WINDOW_BACKDROP_CHOICES: [WindowBackdropChoiceSpec; 2] = [
    WindowBackdropChoiceSpec {
        id: "backdrop-blurred",
        value: WindowBackdrop::Blurred,
        label_en: "Frosted blur",
        description_en: "Reveal the desktop with system blur.",
    },
    WindowBackdropChoiceSpec {
        id: "backdrop-transparent",
        value: WindowBackdrop::Transparent,
        label_en: "Transparent",
        description_en: "Reveal the desktop and windows behind directly.",
    },
];

#[derive(Clone, Copy)]
struct BackgroundFitChoiceSpec {
    id: &'static str,
    value: BackgroundFit,
    label_en: &'static str,
    description_en: &'static str,
}

const BACKGROUND_FIT_CHOICES: [BackgroundFitChoiceSpec; 3] = [
    BackgroundFitChoiceSpec {
        id: "fit-cover",
        value: BackgroundFit::Cover,
        label_en: "Fill canvas",
        description_en: "Fill the workbench.",
    },
    BackgroundFitChoiceSpec {
        id: "fit-contain",
        value: BackgroundFit::Contain,
        label_en: "Fit image",
        description_en: "Show the whole image without cropping.",
    },
    BackgroundFitChoiceSpec {
        id: "fit-tile",
        value: BackgroundFit::Tile,
        label_en: "Tile texture",
        description_en: "Repeat the image as a tile.",
    },
];

impl PreferencesPanel {
    pub(super) fn settings_controls_locked(&self) -> bool {
        self.loading_settings
            || self.recovery.mode
                == dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery
            || self.settings.as_ref().is_some_and(|draft| {
                matches!(
                    draft.status(),
                    super::DraftStatus::ExternalConflict | super::DraftStatus::OutcomeUnknown
                )
            })
    }

    pub(super) fn render_appearance(
        &mut self,
        theme: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return self.render_settings_loading(theme);
        };
        let controls_locked = self.settings_controls_locked();
        let mode = settings.theme_mode;
        let density = settings.interface_density;
        let background_enabled = settings.background_enabled;
        let background_fit = settings.background_fit;
        let readable_width = settings_readable_width(&self.content_scroll, window);
        let rem = window.rem_size().as_f32().max(12.0);
        let multi_column = readable_width >= rem * 34.0;
        let issue_rows = self
            .settings_issues
            .iter()
            .map(|issue| settings_issue_row(issue, theme))
            .collect::<Vec<_>>();
        let input_errors = self
            .settings_input_errors
            .values()
            .map(|message| issue_row(message, theme))
            .collect::<Vec<_>>();

        let theme_choices = [
            (
                "theme-dark",
                IconName::Moon,
                ThemeMode::Dark,
                crate::locale::text("Dark"),
            ),
            (
                "theme-light",
                IconName::Sun,
                ThemeMode::Light,
                crate::locale::text("Light"),
            ),
            (
                "theme-system",
                IconName::MonitorCog,
                ThemeMode::System,
                crate::locale::text("System"),
            ),
        ]
        .into_iter()
        .map(|(id, icon, target_mode, label)| {
            settings_choice_tile(
                SettingsChoiceTileSpec {
                    id,
                    icon: Some(icon),
                    accessibility_label: crate::locale::text(format!("Theme: {label}")),
                    label,
                    description: None,
                    selected: mode == target_mode,
                    disabled: controls_locked,
                },
                theme,
                cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.edit_settings(|settings| settings.theme_mode = target_mode, cx)
                }),
                cx,
            )
            .into_any_element()
        })
        .collect::<Vec<_>>();

        let density_cards = DENSITY_CHOICES
            .into_iter()
            .map(|choice| {
                let label = crate::locale::text(choice.label_en);
                let description = crate::locale::text(choice.description_en);
                settings_choice_tile(
                    SettingsChoiceTileSpec {
                        id: choice.id,
                        icon: None,
                        accessibility_label: crate::locale::text(format!("{label}: {description}")),
                        label,
                        description: Some(description),
                        selected: density == choice.value,
                        disabled: controls_locked,
                    },
                    theme,
                    cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel
                            .edit_settings(|settings| settings.interface_density = choice.value, cx)
                    }),
                    cx,
                )
                .into_any_element()
            })
            .collect::<Vec<_>>();

        let interface_font =
            interface_font_select(&settings, cx.entity(), controls_locked, theme, window, cx);
        let interface_scale_control = self.interface_scale_control(controls_locked, theme, cx);

        let window_backdrop = settings.window_backdrop;
        let window_opaque = settings.window_opacity >= 100;
        let window_backdrop_cards = WINDOW_BACKDROP_CHOICES
            .into_iter()
            .map(|choice| {
                let label = crate::locale::text(choice.label_en);
                let description = crate::locale::text(choice.description_en);
                settings_choice_tile(
                    SettingsChoiceTileSpec {
                        id: choice.id,
                        icon: None,
                        accessibility_label: crate::locale::text(format!("{label}: {description}")),
                        label,
                        description: Some(description),
                        selected: window_backdrop == choice.value,
                        disabled: controls_locked,
                    },
                    theme,
                    cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel.edit_settings(|settings| settings.window_backdrop = choice.value, cx)
                    }),
                    cx,
                )
                .into_any_element()
            })
            .collect::<Vec<_>>();

        let background_fit_cards = BACKGROUND_FIT_CHOICES
            .into_iter()
            .map(|choice| {
                let label = crate::locale::text(choice.label_en);
                let description = crate::locale::text(choice.description_en);
                settings_choice_tile(
                    SettingsChoiceTileSpec {
                        id: choice.id,
                        icon: None,
                        accessibility_label: crate::locale::text(format!("{label}: {description}")),
                        label,
                        description: Some(description),
                        selected: background_fit == choice.value,
                        disabled: controls_locked,
                    },
                    theme,
                    cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel.edit_settings(|settings| settings.background_fit = choice.value, cx)
                    }),
                    cx,
                )
                .into_any_element()
            })
            .collect::<Vec<_>>();

        let top_row_items = vec![
            settings_field(
                crate::locale::text("Interface language"),
                Select::new(&self.interface_language_select)
                    .bg(theme.field_surface())
                    .border_color(theme.strong_border())
                    .rounded(theme.control_radius)
                    .id("settings-interface-language-select")
                    .w_full()
                    .h(theme.metrics.control_height)
                    .disabled(controls_locked)
                    .accessibility_label(crate::locale::text("Interface language")),
                None,
                theme,
            )
            .into_any_element(),
            settings_field(
                crate::locale::text("App appearance"),
                settings_grid_rows(
                    theme_choices,
                    if multi_column {
                        &[1.0, 1.0, 1.0]
                    } else {
                        &[1.0]
                    },
                    SettingsGridGap::Compact,
                    false,
                ),
                None,
                theme,
            )
            .into_any_element(),
        ];

        let basic_section = settings_block()
            .gap(theme.metrics.section_gap)
            .child(settings_page_header(
                crate::locale::text("Appearance"),
                Some(crate::locale::text(
                    "Customize language, appearance mode, app color scheme, density, and workbench background. Changes apply immediately.",
                )),
                None,
                theme,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(theme.metrics.gap)
                    .child(settings_section_heading(
                        crate::locale::text("Basic appearance"),
                        None,
                        theme,
                    ))
                    .child(
                        settings_group(theme).child(
                            settings_group_body(theme)
                                .child(settings_grid_rows(
                                    top_row_items,
                                    if multi_column { &[1.0, 1.45] } else { &[1.0] },
                                    SettingsGridGap::Standard,
                                    false,
                                ))
                                .child(settings_field(
                                    crate::locale::text("App color scheme"),
                                    app_color_scheme_choices(
                                        &settings,
                                        window.appearance(),
                                        controls_locked,
                                        readable_width < rem * 24.0,
                                        theme,
                                        cx,
                                    ),
                                    None,
                                    theme,
                                ))
                                .when(
                                    settings.app_color_scheme
                                        == dustterm_application::preferences::AppColorScheme::Custom,
                                    |body| {
                                        body.child(app_color_editor(
                                            &self.color_fields,
                                            is_dark_mode(mode, window.appearance()),
                                            controls_locked,
                                            readable_width >= rem * 24.0,
                                            theme,
                                            cx,
                                        ))
                                    },
                                )
                                .child(settings_field(
                                    crate::locale::text("Interface density"),
                                    settings_grid_rows(
                                        density_cards,
                                        if multi_column {
                                            &[1.0, 1.0, 1.0]
                                        } else {
                                            &[1.0]
                                        },
                                        SettingsGridGap::Compact,
                                        false,
                                    ),
                                    None,
                                    theme,
                                ))
                                .child(settings_field(
                                    crate::locale::text("Interface font"),
                                    interface_font,
                                    Some(crate::locale::text(
                                        "Menus, settings and lists. The terminal font is chosen in the Terminal settings.",
                                    )),
                                    theme,
                                ))
                                .child(settings_field(
                                    crate::locale::text("Interface size"),
                                    interface_scale_control,
                                    Some(crate::locale::text(
                                        "Icons, menus and texts. The terminal font has its own size in the Terminal settings.",
                                    )),
                                    theme,
                                ))
                                .child(percentage_control(
                                    crate::locale::text("Window opacity"),
                                    &self.window_opacity_slider,
                                    settings.window_opacity,
                                    controls_locked,
                                    theme,
                                ))
                                .child(
                                    div()
                                        .id("window-backdrop-controls")
                                        .w_full()
                                        .when(window_opaque, |field| field.opacity(0.72))
                                        .child(settings_field(
                                            crate::locale::text(
                                                "Window backdrop",
                                            ),
                                            settings_grid_rows(
                                                window_backdrop_cards,
                                                if multi_column {
                                                    &[1.0, 1.0]
                                                } else {
                                                    &[1.0]
                                                },
                                                SettingsGridGap::Compact,
                                                false,
                                            ),
                                            Some(crate::locale::text(
                                                "Takes effect when window opacity is below 100%.",
                                            )),
                                            theme,
                                        )),
                                ),
                        ),
                    ),
            );

        let background_section = settings_block()
            .gap(theme.metrics.gap)
            .child(settings_section_heading(
                crate::locale::text("Workbench background"),
                None,
                theme,
            ))
            .child(
                settings_group(theme)
                    .child(settings_row(
                        Some(IconName::Image),
                        crate::locale::text("Enable workbench background"),
                        Some(crate::locale::text(
                            "Display a local image behind the workbench with readable content surfaces.",
                        )),
                        Switch::new("preferences-background-enabled")
                            .checked(background_enabled)
                            .disabled(controls_locked)
                            .accessibility_label(crate::locale::text(
                                "Enable workbench background",
                            ))
                            .on_change(cx.listener(|panel, enabled: &bool, _, cx| {
                                panel.edit_settings(
                                    |settings| settings.background_enabled = *enabled,
                                    cx,
                                )
                            })),
                        false,
                        theme,
                    ))
                    .child(
                        div()
                            .w_full()
                            .border_t_1()
                            .border_color(theme.border)
                            .when(!background_enabled, |body| body.opacity(0.72))
                            .child(
                                settings_group_body(theme)
                                    .child(
                                        div().id("background-path-control").child(settings_field(
                                            crate::locale::text(
                                                "Background image path",
                                            ),
                                            div()
                                                .w_full()
                                                .min_w(px(0.))
                                                .flex()
                                                .when(multi_column, |row| {
                                                    row.flex_row().items_center()
                                                })
                                                .when(!multi_column, |column| column.flex_col())
                                                .gap(theme.metrics.gap)
                                                .child(
                                                    gpui_kit::Styled::h(
                                                        settings_input(
                                                            &self.settings_inputs.background_path,
                                                            theme,
                                                        ),
                                                        theme.metrics.control_height,
                                                    )
                                                    .disabled(controls_locked)
                                                    .w_full()
                                                    .min_w(px(0.)),
                                                )
                                                .child(
                                                    Button::new("preferences-choose-background")
                                                        .compact()
                                                        .outline()
                                                        .flex_shrink_0()
                                                        .h(theme.metrics.control_height)
                                                        .label(crate::locale::text("Browse"))
                                                        .icon(IconName::Image)
                                                        .disabled(controls_locked)
                                                        .on_click(cx.listener(
                                                            |panel, _: &ClickEvent, _, cx| {
                                                                panel.choose_background_image(cx)
                                                            },
                                                        )),
                                                ),
                                            None,
                                            theme,
                                        )),
                                    )
                                    .child(
                                        div().id("background-fit-controls").child(settings_field(
                                            crate::locale::text("Image fit"),
                                            settings_grid_rows(
                                                background_fit_cards,
                                                if multi_column {
                                                    &[1.0, 1.0, 1.0]
                                                } else {
                                                    &[1.0]
                                                },
                                                SettingsGridGap::Compact,
                                                false,
                                            ),
                                            None,
                                            theme,
                                        )),
                                    )
                                    .child(div().id("background-opacity-control").child(
                                        percentage_control(
                                            crate::locale::text(
                                                "Background opacity",
                                            ),
                                            &self.background_opacity_slider,
                                            settings.background_opacity,
                                            controls_locked,
                                            theme,
                                        ),
                                    )),
                            ),
                    ),
            );

        settings_scroll_page("preferences-appearance", &self.content_scroll, theme)
            .child(basic_section)
            .child(background_section)
            .when(!issue_rows.is_empty() || !input_errors.is_empty(), |page| {
                page.child(
                    settings_block()
                        .gap_1()
                        .children(issue_rows)
                        .children(input_errors),
                )
            })
            .child(settings_block().child(self.render_save_notice(theme)))
    }

    pub(in crate::features::preferences) fn render_settings_loading(
        &self,
        theme: ThemeTokens,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let message = self.settings_error.clone().unwrap_or_else(|| {
            if self.loading_settings {
                crate::locale::text("Loading preferences…").to_string()
            } else {
                crate::locale::text("Settings snapshot is unavailable.").to_string()
            }
        });
        div()
            .id("preferences-settings-loading")
            .flex_1()
            .w_full()
            .px(gpui_kit::rems(super::layout::SETTINGS_PAGE_PAD_X_REMS))
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme.text_sm)
            .text_color(if self.settings_error.is_some() {
                theme.error
            } else {
                theme.muted
            })
            .child(crate::locale::text(message))
    }
}

impl PreferencesPanel {
    pub(super) fn refresh_settings_issues(&mut self) {
        if let Some(settings) = &self.settings {
            self.settings_issues = validate_settings(settings.value(), keyboard_platform());
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum SettingsGridGap {
    Compact,
    Standard,
    /// Pairs of a label and a control, with the columns clearly apart.
    Pairs,
}

pub(super) fn settings_grid_rows(
    items: Vec<gpui_kit::AnyElement>,
    column_weights: &[f32],
    gap: SettingsGridGap,
    align_items_end: bool,
) -> gpui_kit::Div {
    // Preserve CSS grid's column widths on the final row instead of stretching its remaining item.
    let columns = column_weights.len().max(1);
    let mut items = items.into_iter();
    let mut rows = Vec::new();

    loop {
        let mut controls = items.by_ref().take(columns).collect::<Vec<_>>();
        if controls.is_empty() {
            break;
        }
        while controls.len() < columns {
            controls.push(div().into_any_element());
        }

        let cells = controls.into_iter().enumerate().map(|(column, control)| {
            let weight = column_weights
                .get(column)
                .copied()
                .filter(|weight| weight.is_finite() && *weight > 0.0)
                .unwrap_or(1.0);
            div()
                .flex()
                .flex_grow(weight)
                .flex_basis(px(0.))
                .min_w(px(0.))
                .child(control)
        });
        let mut row = div().w_full().flex().flex_row();
        row = match gap {
            SettingsGridGap::Compact => row.gap_2(),
            SettingsGridGap::Standard => row.gap_3(),
            SettingsGridGap::Pairs => row.gap_8(),
        };
        if align_items_end {
            row = row.items_end();
        }
        rows.push(row.children(cells));
    }

    let mut grid = div().w_full().flex().flex_col();
    grid = match gap {
        SettingsGridGap::Compact | SettingsGridGap::Pairs => grid.gap_2(),
        SettingsGridGap::Standard => grid.gap_3(),
    };
    grid.children(rows)
}

/// Kit's Custom variant retains 20% of its normal color; compensate only its input alpha to match the intended muted fill.
/// Hover and active colors remain untouched so pointer feedback keeps the component's native state transitions.
pub(super) fn settings_choice_variant_fill(fill: gpui_kit::Hsla) -> gpui_kit::Hsla {
    fill.alpha((fill.a / 0.2).min(1.0))
}

impl PreferencesPanel {
    fn interface_scale_control(
        &self,
        disabled: bool,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let value = self.interface_scale_slider.read(cx).value().end().round() as u16;
        let smallest = f32::from(MIN_INTERFACE_SCALE);
        let range = f32::from(MAX_INTERFACE_SCALE) - smallest;
        let marks = INTERFACE_SCALE_MARKS.map(|percent| {
            let selected = value == percent;
            let label = SharedString::from(format!("{percent}%"));
            div()
                .absolute()
                .left(relative((f32::from(percent) - smallest) / range))
                .ml(rems(-1.75))
                .w(rems(3.5))
                .flex()
                .flex_col()
                .items_center()
                .child(div().w(px(1.)).h(px(5.)).bg(theme.strong_border()))
                .child(
                    Button::new(("interface-scale", usize::from(percent)))
                        .ghost()
                        .xsmall()
                        .disabled(disabled)
                        .toggled(selected)
                        .accessibility_label(crate::locale::text(format!(
                            "Interface size: {percent}%"
                        )))
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(if selected { theme.accent } else { theme.muted })
                                .child(label),
                        )
                        .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                            panel.interface_scale_slider.update(cx, |slider, cx| {
                                slider.set_value(f32::from(percent), window, cx)
                            });
                            panel.edit_settings(|settings| settings.interface_scale = percent, cx)
                        })),
                )
        });
        div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .px(rems(1.25))
                    .child(
                        Slider::new(&self.interface_scale_slider)
                            .w_full()
                            .min_w(px(0.))
                            .h(px(16.))
                            .disabled(disabled)
                            .accessibility_label(crate::locale::text("Interface size")),
                    )
                    .child(div().relative().w_full().h(rems(2.)).mt_1().children(marks)),
            )
            .child(
                div()
                    .flex_none()
                    .w(rems(3.))
                    .text_right()
                    .line_height(px(16.))
                    .text_size(theme.text_sm)
                    .text_color(theme.foreground)
                    .child(format!("{value}%")),
            )
    }
}

fn percentage_control(
    label: impl Into<SharedString>,
    slider: &Entity<SliderState>,
    value: u8,
    disabled: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .font_weight(theme.settings_medium_font_weight())
                        .text_color(theme.field_label)
                        .child(label.into()),
                )
                .child(
                    div()
                        .text_size(theme.text_sm)
                        .text_color(theme.foreground)
                        .child(format!("{value}%")),
                ),
        )
        .child(
            Slider::new(slider)
                .w_full()
                .min_w(px(0.))
                .h(px(16.))
                .disabled(disabled),
        )
}

pub(in crate::features::preferences) fn issue_row(
    message: &str,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .w_full()
        .px_2()
        .py_1()
        .text_size(theme.text_xs)
        .text_color(theme.error)
        .child(message.to_owned())
}

pub(in crate::features::preferences) fn settings_issue_row(
    issue: &super::SettingsIssue,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .w_full()
        .px_2()
        .py_1()
        .text_size(theme.text_xs)
        .text_color(if issue.blocks_save() {
            theme.error
        } else {
            theme.muted
        })
        .child(issue.message.clone())
}

#[cfg(test)]
#[path = "../../../tests/unit/preferences_appearance.rs"]
mod appearance_tests;
