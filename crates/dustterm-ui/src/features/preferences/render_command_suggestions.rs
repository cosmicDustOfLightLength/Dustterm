//! Command suggestion settings.

use gpui_kit::{
    Context, Entity, IntoElement, SharedString, Window,
    assets::IconName,
    component::{Disableable as _, Sizable as _, select::Select, switch::Switch},
    div,
    prelude::*,
    px,
};
use dustterm_application::preferences::{
    TerminalCommandSuggestionPresentation, TerminalCommandSuggestionRemoteRefresh,
};

use crate::theme::ThemeTokens;

use super::{
    layout::{
        settings_block, settings_field, settings_group, settings_group_body, settings_page_header,
        settings_readable_width, settings_row, settings_scroll_page, settings_section_heading,
    },
    panel::{PreferencesPanel, terminal::SuggestionSelectOption},
    render_settings::{SettingsGridGap, settings_grid_rows},
};

#[derive(Clone, Copy)]
enum SuggestionProvider {
    History,
    RemotePath,
    RemoteCommand,
    Git,
    Spec,
}

struct ProviderToggleConfig {
    provider: SuggestionProvider,
    id: &'static str,
    icon: IconName,
    label: SharedString,
    description: SharedString,
    checked: bool,
    disabled: bool,
}

impl PreferencesPanel {
    pub(in crate::features::preferences) fn render_command_suggestions(
        &mut self,
        theme: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return self.render_settings_loading(theme);
        };

        let rem = window.rem_size().as_f32().max(12.0);
        let readable_width = settings_readable_width(&self.content_scroll, window);
        let select_columns: &[f32] = if readable_width >= rem * 36.0 {
            &[1.0, 1.0, 1.0]
        } else if readable_width >= rem * 24.0 {
            &[1.0, 1.0]
        } else {
            &[1.0]
        };
        let suggestion = settings.terminal.inline_suggestion;
        let locked = self.settings_controls_locked();

        let master_switch = Switch::new("suggestions-enabled")
            .small()
            .checked(suggestion.enabled)
            .disabled(locked)
            .accessibility_label(crate::locale::text("Enable command suggestions"))
            .flex_shrink_0()
            .on_change(cx.listener(|panel, enabled: &bool, window, cx| {
                panel.edit_settings(
                    |settings| {
                        let suggestion = &mut settings.terminal.inline_suggestion;
                        suggestion.enabled = *enabled;
                        suggestion.presentation = if *enabled {
                            TerminalCommandSuggestionPresentation::InlineAndMenu
                        } else {
                            TerminalCommandSuggestionPresentation::Off
                        };
                    },
                    cx,
                );
                if let Some(settings) = panel.settings.as_ref().map(|draft| draft.value().clone()) {
                    panel
                        .suggestion_selects
                        .sync_from_settings(&settings, window, cx);
                }
            }));

        let select_grid = settings_grid_rows(
            vec![
                suggestion_select_field(
                    crate::locale::text("Display mode"),
                    crate::locale::text("Command suggestion display mode"),
                    "suggestion-presentation",
                    &self.suggestion_selects.presentation,
                    locked,
                    theme,
                )
                .into_any_element(),
                suggestion_select_field(
                    crate::locale::text("Accept key"),
                    crate::locale::text("Command suggestion accept key"),
                    "suggestion-accept-key",
                    &self.suggestion_selects.accept_key,
                    locked,
                    theme,
                )
                .into_any_element(),
                suggestion_select_field(
                    crate::locale::text("Remote refresh"),
                    crate::locale::text("Command suggestion remote refresh"),
                    "suggestion-remote-refresh",
                    &self.suggestion_selects.remote_refresh,
                    locked,
                    theme,
                )
                .into_any_element(),
            ],
            select_columns,
            SettingsGridGap::Standard,
            false,
        );

        let policy_block = settings_block()
            .id("settings-command-suggestions-policy-panel")
            .gap(theme.metrics.gap * 1.5)
            .child(settings_page_header(
                crate::locale::text("Command suggestions"),
                Some(crate::locale::text(
                    "Configure inline ghost suggestions, acceptance keys, candidate menus, and remote refresh behavior.",
                )),
                None,
                theme,
            ))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(theme.metrics.gap)
                    .child(settings_section_heading(
                        crate::locale::text("Suggestion policy"),
                        None,
                        theme,
                    ))
                    .child(
                        settings_group(theme)
                            .child(settings_row(
                                Some(IconName::Sparkles),
                                crate::locale::text(
                                    "Enable command suggestions",
                                ),
                                Some(crate::locale::text(
                                    "Show inline ghost completions and candidate suggestions while typing.",
                                )),
                                master_switch,
                                false,
                                theme,
                            ))
                            .child(
                                settings_group_body(theme)
                                    .border_t_1()
                                    .border_color(theme.border)
                                    .child(select_grid),
                            )
                            .child(settings_row(
                                None,
                                crate::locale::text(
                                    "Allow partial acceptance with Alt+Right",
                                ),
                                None,
                                Switch::new("suggestion-partial-accept")
                                    .small()
                                    .checked(suggestion.partial_accept)
                                    .disabled(locked)
                                    .accessibility_label(crate::locale::text(
                                        "Allow partial command suggestion acceptance",
                                    ))
                                    .flex_shrink_0()
                                    .on_change(cx.listener(|panel, enabled: &bool, _, cx| {
                                        panel.edit_settings(
                                            |settings| {
                                                settings
                                                    .terminal
                                                    .inline_suggestion
                                                    .partial_accept = *enabled;
                                            },
                                            cx,
                                        );
                                    })),
                                true,
                                theme,
                            ))
                            .child(settings_row(
                                None,
                                crate::locale::text(
                                    "Allow Tab to open the suggestion list",
                                ),
                                None,
                                Switch::new("suggestion-tab-opens-menu")
                                    .small()
                                    .checked(suggestion.tab_opens_menu)
                                    .disabled(locked)
                                    .accessibility_label(crate::locale::text(
                                        "Allow Tab to open command suggestions",
                                    ))
                                    .flex_shrink_0()
                                    .on_change(cx.listener(|panel, enabled: &bool, _, cx| {
                                        panel.edit_settings(
                                            |settings| {
                                                settings
                                                    .terminal
                                                    .inline_suggestion
                                                    .tab_opens_menu = *enabled;
                                            },
                                            cx,
                                        );
                                    })),
                                true,
                                theme,
                            ))
                            .child(settings_row(
                                Some(IconName::Network),
                                crate::locale::text(
                                    "Allow read-only remote probes",
                                ),
                                None,
                                Switch::new("suggestion-remote-probe")
                                    .small()
                                    .checked(suggestion.remote_probe_enabled)
                                    .disabled(locked)
                                    .accessibility_label(crate::locale::text(
                                        "Allow read-only remote probes",
                                    ))
                                    .flex_shrink_0()
                                    .on_change(cx.listener(|panel, enabled: &bool, window, cx| {
                                        panel.edit_settings(
                                            |settings| {
                                                let suggestion =
                                                    &mut settings.terminal.inline_suggestion;
                                                suggestion.remote_probe_enabled = *enabled;
                                                suggestion.remote_refresh = if *enabled {
                                                    TerminalCommandSuggestionRemoteRefresh::Safe
                                                } else {
                                                    TerminalCommandSuggestionRemoteRefresh::Off
                                                };
                                            },
                                            cx,
                                        );
                                        if let Some(settings) = panel
                                            .settings
                                            .as_ref()
                                            .map(|draft| draft.value().clone())
                                        {
                                            panel
                                                .suggestion_selects
                                                .sync_from_settings(&settings, window, cx);
                                        }
                                    })),
                                true,
                                theme,
                            )),
                    ),
            );

        let provider_specs = [
            ProviderToggleConfig {
                provider: SuggestionProvider::History,
                id: "suggestion-provider-history",
                icon: IconName::RotateCcwClock,
                label: crate::locale::text("History"),
                description: crate::locale::text("Suggest frequent commands from command history."),
                checked: suggestion.providers.history,
                disabled: locked,
            },
            ProviderToggleConfig {
                provider: SuggestionProvider::RemotePath,
                id: "suggestion-provider-remote-path",
                icon: IconName::FolderTree,
                label: crate::locale::text("Remote paths"),
                description: crate::locale::text(
                    "Complete file and directory paths from the remote working directory.",
                ),
                checked: suggestion.providers.remote_path,
                disabled: locked,
            },
            ProviderToggleConfig {
                provider: SuggestionProvider::RemoteCommand,
                id: "suggestion-provider-remote-command",
                icon: IconName::Terminal,
                label: crate::locale::text("Remote commands"),
                description: crate::locale::text(
                    "Suggest available executables on the remote host.",
                ),
                checked: suggestion.providers.remote_command,
                disabled: locked,
            },
            ProviderToggleConfig {
                provider: SuggestionProvider::Git,
                id: "suggestion-provider-git",
                icon: IconName::GitBranch,
                label: crate::locale::text("Git"),
                description: crate::locale::text(
                    "Suggest Git subcommands, branches, and common options.",
                ),
                checked: suggestion.providers.git,
                disabled: locked,
            },
            ProviderToggleConfig {
                provider: SuggestionProvider::Spec,
                id: "suggestion-provider-spec",
                icon: IconName::BookOpen,
                label: crate::locale::text("CLI Spec"),
                description: crate::locale::text(
                    "Suggest subcommands and flags from built-in CLI specs.",
                ),
                checked: suggestion.providers.spec,
                disabled: locked,
            },
        ];

        let mut providers_group = settings_group(theme);
        for (index, provider) in provider_specs.into_iter().enumerate() {
            providers_group =
                providers_group.child(provider_toggle(provider, index > 0, theme, cx));
        }

        let providers_block = settings_block()
            .id("settings-command-suggestions-providers-panel")
            .gap(theme.metrics.gap)
            .child(settings_section_heading(
                crate::locale::text("Data sources"),
                None,
                theme,
            ))
            .child(providers_group);

        settings_scroll_page("settings-suggestions-panel", &self.content_scroll, theme)
            .child(policy_block)
            .child(providers_block)
            .child(settings_block().child(self.render_save_notice(theme)))
    }
}

fn suggestion_select_field(
    label: SharedString,
    accessibility_label: SharedString,
    id: &'static str,
    state: &Entity<gpui_kit::component::select::SelectState<Vec<SuggestionSelectOption>>>,
    disabled: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    settings_field(
        label,
        Select::new(state)
            .id(id)
            .h(theme.metrics.control_height)
            .bg(theme.field_surface())
            .border_color(theme.strong_border())
            .rounded(theme.control_radius)
            .accessibility_label(accessibility_label)
            .disabled(disabled)
            .w_full(),
        None,
        theme,
    )
}

fn provider_toggle(
    config: ProviderToggleConfig,
    divider: bool,
    theme: ThemeTokens,
    cx: &mut Context<PreferencesPanel>,
) -> impl IntoElement {
    let ProviderToggleConfig {
        provider,
        id,
        icon,
        label,
        description,
        checked,
        disabled,
    } = config;
    let accessibility_label = label.clone();
    settings_row(
        Some(icon),
        label,
        Some(description),
        Switch::new(id)
            .small()
            .checked(checked)
            .disabled(disabled)
            .accessibility_label(accessibility_label)
            .flex_shrink_0()
            .on_change(cx.listener(move |panel, enabled: &bool, _, cx| {
                panel.edit_settings(
                    |settings| {
                        let providers = &mut settings.terminal.inline_suggestion.providers;
                        match provider {
                            SuggestionProvider::History => providers.history = *enabled,
                            SuggestionProvider::RemotePath => providers.remote_path = *enabled,
                            SuggestionProvider::RemoteCommand => {
                                providers.remote_command = *enabled
                            }
                            SuggestionProvider::Git => providers.git = *enabled,
                            SuggestionProvider::Spec => providers.spec = *enabled,
                        }
                    },
                    cx,
                );
            })),
        divider,
        theme,
    )
}
