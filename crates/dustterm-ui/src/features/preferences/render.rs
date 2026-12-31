//! Layout, navigation and recovery notes of the settings.

use gpui_kit::{
    ClickEvent, Context, Focusable as _, IntoElement, KeyDownEvent, Render, Window,
    assets::IconName,
    base::{FocusTrapElement as _, Selectable},
    component::{
        Disableable, Icon,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px, rems,
};
use dustterm_domain::preferences::{ConfigurationMode, ConfigurationRecoveryState};

use crate::theme::ThemeTokens;
use crate::ui_surface::dialog_actions;

use super::{
    layout::{SETTINGS_SIDEBAR_WIDTH_REMS, settings_sidebar_surface},
    panel::{PreferencesEvent, PreferencesPanel, PreferencesSection, recovery_issue_label},
};

#[path = "render_toolbar.rs"]
mod render_toolbar;

struct NavigationTarget {
    id: String,
    section: PreferencesSection,
    label: gpui_kit::SharedString,
    description: String,
    keywords: String,
    icon: IconName,
    scroll_index: Option<usize>,
    category: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NavigationSearchSelection {
    pub(super) section: PreferencesSection,
    pub(super) selected_target: Option<String>,
    pub(super) has_matches: bool,
    pub(super) scroll_index: Option<usize>,
}

fn matching_navigation_targets(
    settings: Option<&dustterm_application::preferences::SettingsSnapshot>,
    query: &str,
) -> Vec<NavigationTarget> {
    let query = query.trim().to_lowercase();
    let matches = navigation_targets(settings)
        .into_iter()
        .filter(|target| {
            (query.is_empty() || !target.category)
                && matches_navigation_query(&target.keywords, &query)
        })
        .take(if query.is_empty() { usize::MAX } else { 8 })
        .collect::<Vec<_>>();
    if query.is_empty() || !matches.iter().any(|target| !target.category) {
        return matches;
    }
    matches
        .into_iter()
        .filter(|target| !target.category)
        .collect()
}

pub(super) fn resolve_navigation_search_selection(
    query: &str,
    current_section: PreferencesSection,
    current_target: Option<&str>,
    settings: Option<&dustterm_application::preferences::SettingsSnapshot>,
) -> NavigationSearchSelection {
    if query.trim().is_empty() {
        return NavigationSearchSelection {
            section: current_section,
            selected_target: None,
            has_matches: true,
            scroll_index: None,
        };
    }

    let matches = matching_navigation_targets(settings, query);
    let Some(first) = matches.first() else {
        return NavigationSearchSelection {
            section: current_section,
            selected_target: None,
            has_matches: false,
            scroll_index: None,
        };
    };

    if let Some(selected) = current_target.and_then(|id| matches.iter().find(|t| t.id == id)) {
        return NavigationSearchSelection {
            section: selected.section,
            selected_target: Some(selected.id.clone()),
            has_matches: true,
            scroll_index: selected.scroll_index,
        };
    }
    if let Some(current_page_match) = matches
        .iter()
        .find(|target| target.section == current_section)
    {
        return NavigationSearchSelection {
            section: current_section,
            selected_target: Some(current_page_match.id.clone()),
            has_matches: true,
            scroll_index: current_page_match.scroll_index,
        };
    }

    NavigationSearchSelection {
        section: first.section,
        selected_target: Some(first.id.clone()),
        has_matches: true,
        scroll_index: first.scroll_index,
    }
}

struct NavigationTargetSpec<'a> {
    id: &'a str,
    section: PreferencesSection,
    en_label: &'a str,
    keywords: &'a str,
    icon: IconName,
    scroll_index: Option<usize>,
    category: bool,
}

const fn preferences_section_icon(section: PreferencesSection) -> IconName {
    match section {
        PreferencesSection::Appearance => IconName::Palette,
        PreferencesSection::Toolbar => IconName::PanelTop,
        PreferencesSection::Terminal => IconName::Terminal,
        PreferencesSection::Profiles => {
            crate::features::connections::host_icons::local_host_icon_name()
        }
        PreferencesSection::KeywordHighlights => IconName::Highlighter,
        PreferencesSection::CommandSuggestions => IconName::Sparkles,
        PreferencesSection::Sftp => IconName::FolderSync,
        PreferencesSection::SerialPorts => IconName::Cable,
        PreferencesSection::Android => IconName::Smartphone,
        PreferencesSection::DataAndKey => IconName::FileKey,
        PreferencesSection::Desktop => IconName::Bell,
        PreferencesSection::Shortcuts => IconName::Keyboard,
        PreferencesSection::About => IconName::Info,
    }
}

fn section_category_label(section: PreferencesSection) -> gpui_kit::SharedString {
    match section {
        PreferencesSection::Appearance => crate::locale::text("Appearance"),
        PreferencesSection::Toolbar => crate::locale::text("Toolbar"),
        PreferencesSection::Terminal => crate::locale::text("Terminal"),
        PreferencesSection::Profiles => crate::locale::text("Profiles"),
        PreferencesSection::KeywordHighlights => crate::locale::text("Keyword highlights"),
        PreferencesSection::CommandSuggestions => crate::locale::text("Command suggestions"),
        PreferencesSection::Sftp => crate::locale::text("SFTP"),
        PreferencesSection::SerialPorts => crate::locale::text("Serial ports"),
        PreferencesSection::Android => crate::locale::text("Android"),
        PreferencesSection::DataAndKey => crate::locale::text("Key vault"),
        PreferencesSection::Desktop => crate::locale::text("Notifications"),
        PreferencesSection::Shortcuts => crate::locale::text("Keyboard shortcuts"),
        PreferencesSection::About => crate::locale::text("About"),
    }
}

fn navigation_group_heading(section: PreferencesSection) -> (u8, gpui_kit::SharedString) {
    match section {
        PreferencesSection::Appearance | PreferencesSection::Toolbar => {
            (0, crate::locale::text("Workbench"))
        }
        PreferencesSection::Terminal
        | PreferencesSection::Profiles
        | PreferencesSection::KeywordHighlights
        | PreferencesSection::CommandSuggestions => (1, crate::locale::text("Terminal")),
        PreferencesSection::Sftp
        | PreferencesSection::SerialPorts
        | PreferencesSection::Android => {
            (2, crate::locale::text("Connectivity"))
        }
        PreferencesSection::DataAndKey
        | PreferencesSection::Desktop
        | PreferencesSection::Shortcuts
        | PreferencesSection::About => (3, crate::locale::text("System")),
    }
}

fn navigation_targets(
    _settings: Option<&dustterm_application::preferences::SettingsSnapshot>,
) -> Vec<NavigationTarget> {
    let pages = [
        (
            "appearance",
            PreferencesSection::Appearance,
            "Appearance",
            "language theme opacity blur backdrop density background scale zoom size interface icons",
        ),
        ("toolbar", PreferencesSection::Toolbar, "Toolbar", "toolbar floating hide position"),
        (
            "terminal",
            PreferencesSection::Terminal,
            "Terminal",
            "color font cursor scrollback close confirm dialog tab",
        ),
        (
            "profiles",
            PreferencesSection::Profiles,
            "Profiles",
            "default shell profile powershell cmd wsl",
        ),
        (
            "keywords",
            PreferencesSection::KeywordHighlights,
            "Keyword highlights",
            "keyword highlight preset regex",
        ),
        (
            "suggestions",
            PreferencesSection::CommandSuggestions,
            "Command suggestions",
            "suggestion Provider Git CLI Spec Tab",
        ),
        (
            "sftp",
            PreferencesSection::Sftp,
            "SFTP",
            "SFTP concurrency pipeline packet timeout",
        ),
        (
            "serial",
            PreferencesSection::SerialPorts,
            "Serial ports",
            "serial port COM tty USB UART speed baud group szeregowy prędkość",
        ),
        (
            "android",
            PreferencesSection::Android,
            "Android",
            "Android adb phone shell USB debugging platform-tools telefon telefony",
        ),
        (
            "data",
            PreferencesSection::DataAndKey,
            "Key vault",
            "key vault master password YubiKey lock recovery backup copy hasło magazyn",
        ),
        (
            "desktop",
            PreferencesSection::Desktop,
            "Notifications",
            "notification",
        ),
        (
            "shortcuts",
            PreferencesSection::Shortcuts,
            "Keyboard shortcuts",
            "shortcut keyboard Windows macOS binding",
        ),
        (
            "about",
            PreferencesSection::About,
            "About",
            "about version license GitHub update new download data folder logs files logi pliki",
        ),
    ];
    let mut targets: Vec<_> = pages
        .into_iter()
        .map(|(id, section, en_label, keywords)| {
            navigation_target(NavigationTargetSpec {
                id,
                section,
                en_label,
                keywords,
                icon: preferences_section_icon(section),
                scroll_index: Some(0),
                category: true,
            })
        })
        .collect();
    for (id, section, title, description, index) in [
        (
            "settings-interface-appearance-panel",
            PreferencesSection::Appearance,
            "",
            "dark light system app color scheme palette Dustterm JetBrains Fleet Xcode Claude VS Code vscode",
            0,
        ),
        (
            "settings-interface-basics-panel",
            PreferencesSection::Appearance,
            "",
            "language density opacity blur backdrop scale zoom size icons skalowanie rozmiar powiększenie",
            0,
        ),
        (
            "settings-background-panel",
            PreferencesSection::Appearance,
            "",
            "background image",
            1,
        ),
        (
            "settings-toolbar-panel",
            PreferencesSection::Toolbar,
            "",
            "toolbar floating hide position",
            0,
        ),
        (
            "settings-terminal-theme-panel",
            PreferencesSection::Terminal,
            "",
            "terminal color scheme",
            0,
        ),
        (
            "settings-terminal-font-panel",
            PreferencesSection::Terminal,
            "",
            "font size line height",
            0,
        ),
        (
            "settings-terminal-interaction-panel",
            PreferencesSection::Terminal,
            "",
            "copy right click close confirm dialog tab reconnect scrollback start startup restore tray exit zasobnik zamykanie karty",
            1,
        ),
        (
            "settings-terminal-cursor-panel",
            PreferencesSection::Terminal,
            "",
            "cursor blink",
            2,
        ),
        (
            "settings-profiles-panel",
            PreferencesSection::Profiles,
            "Profile",
            "Profile profile local shell powershell cmd wsl",
            0,
        ),
        (
            "settings-keyword-highlights-panel",
            PreferencesSection::KeywordHighlights,
            "",
            "highlight keyword regex word",
            0,
        ),
        (
            "settings-command-suggestions-policy-panel",
            PreferencesSection::CommandSuggestions,
            "",
            "suggestion ghost inline",
            0,
        ),
        (
            "settings-command-suggestions-providers-panel",
            PreferencesSection::CommandSuggestions,
            "Provider",
            "CLI Spec provider history git remote spec",
            1,
        ),
        (
            "settings-sftp-panel",
            PreferencesSection::Sftp,
            "SFTP",
            "SFTP sftp transfer pipeline timeout",
            0,
        ),
        (
            "settings-serial-ports-panel",
            PreferencesSection::SerialPorts,
            "",
            "serial port COM tty USB UART speed baud group szeregowy prędkość",
            0,
        ),
        (
            "settings-android-panel",
            PreferencesSection::Android,
            "",
            "Android adb phone shell USB debugging platform-tools telefon telefony",
            0,
        ),
        (
            "settings-data-panel",
            PreferencesSection::DataAndKey,
            "",
            "key vault master password YubiKey lock recovery backup copy hasło magazyn",
            0,
        ),
        (
            "settings-desktop-panel",
            PreferencesSection::Desktop,
            "",
            "notification desktop background",
            0,
        ),
        (
            "settings-keybindings-panel",
            PreferencesSection::Shortcuts,
            "",
            "Windows macOS keyboard shortcut keybinding",
            0,
        ),
        (
            "settings-about-panel",
            PreferencesSection::About,
            "",
            "about version data folder logs files logi pliki",
            0,
        ),
    ] {
        let mut target = navigation_target(NavigationTargetSpec {
            id,
            section,
            en_label: title,
            keywords: description,
            icon: preferences_section_icon(section),
            scroll_index: Some(index),
            category: false,
        });
        target.description = description.to_owned();
        targets.push(target);
    }

    targets
}

fn navigation_target(spec: NavigationTargetSpec<'_>) -> NavigationTarget {
    let NavigationTargetSpec {
        id,
        section,
        en_label,
        keywords,
        icon,
        scroll_index,
        category,
    } = spec;
    NavigationTarget {
        id: id.to_owned(),
        section,
        label: crate::locale::text(en_label),
        description: String::new(),
        keywords: format!("{en_label} {} {keywords}", crate::locale::polish(en_label)),
        icon,
        scroll_index,
        category,
    }
}

impl Render for PreferencesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_loaded(window, cx);
        let _search_selection = self.reconcile_navigation_search_selection();
        if let Some(index) = self.pending_navigation_search_scroll.take() {
            let scroll = self.content_scroll.clone();
            window.on_next_frame(move |_, _| scroll.scroll_to_top_of_item(index));
        }
        let theme = ThemeTokens::current(window, cx).for_settings();
        let content = match self.section {
            PreferencesSection::Appearance => {
                self.render_appearance(theme, window, cx).into_any_element()
            }
            PreferencesSection::Toolbar => {
                self.render_toolbar(theme, window, cx).into_any_element()
            }
            PreferencesSection::Terminal => {
                self.render_terminal(theme, window, cx).into_any_element()
            }
            PreferencesSection::KeywordHighlights => self
                .render_keyword_highlights(theme, window, cx)
                .into_any_element(),
            PreferencesSection::CommandSuggestions => self
                .render_command_suggestions(theme, window, cx)
                .into_any_element(),
            PreferencesSection::Sftp => self.render_sftp(theme, window, cx).into_any_element(),
            PreferencesSection::SerialPorts => {
                self.render_serial_ports(theme, window, cx).into_any_element()
            }
            PreferencesSection::Android => self.render_android(theme, cx).into_any_element(),
            PreferencesSection::Desktop => {
                self.render_desktop_settings(theme, cx).into_any_element()
            }
            PreferencesSection::About => {
                self.render_about_settings(theme, cx).into_any_element()
            }
            PreferencesSection::Shortcuts => self
                .render_keybindings_settings(theme, cx)
                .into_any_element(),
            PreferencesSection::Profiles => {
                self.render_profiles(theme, window, cx).into_any_element()
            }
            PreferencesSection::DataAndKey => self
                .render_data_and_key(theme, cx)
                .into_any_element(),
        };


        let family = gpui_kit::component::ActiveTheme::theme(&**cx).font_family.clone();
        settings_text_font(
            div()
                .id("preferences-panel")
                .track_focus(&self.settings_panel_focus)
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .font_weight(gpui_kit::FontWeight::NORMAL)
                .text_color(theme.foreground)
                .when(self.return_to_host_editor, |root| {
                    root.child(self.render_return_to_host_editor_bar(theme, cx))
                })
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .w_full()
                        .flex()
                        .flex_row()
                        .overflow_hidden()
                        .child(self.render_sidebar(theme, window, cx))
                        .child(
                            div()
                                .id("preferences-content-pane")
                                .flex_1()
                                .h_full()
                                .min_w(px(0.))
                                .min_h(px(0.))
                                .track_focus(&self.settings_content_focus)
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(self.render_recovery(theme, cx))
                                .child(content)
                                .when_some(
                                    self.render_save_recovery(theme, cx),
                                    |column, feedback| column.child(feedback),
                                ),
                        ),
                )
                .when_some(
                    self.render_close_confirmation(theme, cx),
                    |root, overlay| root.child(overlay),
                )
                .when_some(
                    self.render_profile_switch_confirmation(theme, cx),
                    |root, overlay| root.child(overlay),
                )
                .when_some(
                    self.render_profile_reload_confirmation(theme, cx),
                    |root, overlay| root.child(overlay),
                )
                .when_some(
                    self.render_profile_delete_confirmation(theme, cx),
                    |root, overlay| root.child(overlay),
                )
                .when_some(self.render_quit_confirmation(theme, cx), |root, overlay| {
                    root.child(overlay)
                }),
            family,
        )
    }
}

/// Windows Segoe UI does not contain CJK glyphs; direct its fallback to Microsoft YaHei UI / Microsoft YaHei.
/// The settings subtree owns this fallback so other GPUI surfaces keep their existing platform typography.
fn settings_text_font<T: gpui_kit::Styled>(
    element: T,
    family: gpui_kit::SharedString,
) -> T {
    #[cfg(target_os = "windows")]
    {
        let font = gpui::font(family);
        element.font(gpui::Font {
            fallbacks: Some(gpui::FontFallbacks::from_fonts(vec![
                "Microsoft YaHei UI".to_owned(),
                "Microsoft YaHei".to_owned(),
            ])),
            ..font
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = family;
        element
    }
}

impl PreferencesPanel {
    fn render_return_to_host_editor_bar(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("preferences-return-to-host-editor-bar")
            .w_full()
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.muted_surface())
            .px(px(20.))
            .py(theme.metrics.gap)
            .flex()
            .items_center()
            .justify_between()
            .gap(theme.metrics.gap)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(theme.text_sm)
                    .text_color(theme.muted)
                    .child(crate::locale::text("Opened from the host editor")),
            )
            .child(
                Button::new("preferences-return-to-host-editor")
                    .compact()
                    .custom(super::render_settings::settings_ghost_variant(theme, cx))
                    .icon(IconName::ArrowLeft)
                    .label(crate::locale::text("Return to host editor"))
                    .accessibility_label(crate::locale::text("Return to host editor"))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(PreferencesEvent::ReturnToHostEditorRequested);
                    })),
            )
    }

    fn render_sidebar(
        &mut self,
        theme: ThemeTokens,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query = self.navigation_search_query.trim().to_owned();
        let matches =
            matching_navigation_targets(self.settings.as_ref().map(|draft| draft.value()), &query);
        let matches: Vec<_> = if query.is_empty() {
            matches
                .into_iter()
                .filter(|target| target.category)
                .collect()
        } else {
            matches
        };
        let mut sidebar = div()
            .id("preferences-sidebar")
            .debug_selector(|| "preferences-sidebar".into())
            .w(rems(SETTINGS_SIDEBAR_WIDTH_REMS))
            .flex_shrink_0()
            .h_full()
            .min_h(px(0.))
            .bg(settings_sidebar_surface(theme))
            .border_r_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .p(theme.metrics.panel_padding)
                    .pb(theme.metrics.gap)
                    .child(
                        div().id("preferences-search").child(
                            gpui_kit::Styled::h(
                                super::render_settings::settings_input(
                                    &self.navigation_search,
                                    theme,
                                ),
                                theme.metrics.control_height,
                            )
                            .w_full()
                            .prefix(
                                Icon::new(IconName::Search)
                                    .size(theme.metrics.icon_size)
                                    .text_color(theme.muted),
                            )
                            .suffix(div().when(
                                !self.navigation_search_query.is_empty(),
                                |row| {
                                    row.child(
                                        Button::new("preferences-search-clear")
                                            .custom(super::render_settings::settings_ghost_variant(
                                                theme, cx,
                                            ))
                                            .size(px(24.))
                                            .icon(IconName::Close)
                                            .accessibility_label(crate::locale::text(
                                                "Clear settings search",
                                            ))
                                            .on_click(cx.listener(
                                                |panel, _: &ClickEvent, window, cx| {
                                                    panel.navigation_search_query.clear();
                                                    panel.navigation_search.update(
                                                        cx,
                                                        |input, cx| {
                                                            input.set_value(
                                                                String::new(),
                                                                window,
                                                                cx,
                                                            )
                                                        },
                                                    );
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                },
                            )),
                        ),
                    ),
            );
        let no_matches = !query.is_empty() && matches.is_empty();
        let mut nav_rows = Vec::with_capacity(matches.len() + 6);
        let show_groups = query.is_empty();
        let mut last_group: Option<u8> = None;
        for target in matches {
            if show_groups && target.category {
                let (group_id, group_label) = navigation_group_heading(target.section);
                if last_group != Some(group_id) {
                    let is_first = last_group.is_none();
                    last_group = Some(group_id);
                    nav_rows.push(
                        div()
                            .w_full()
                            .px(theme.metrics.gap)
                            .when(!is_first, |heading| heading.pt(theme.metrics.gap * 1.25))
                            .when(is_first, |heading| heading.pt(px(2.)))
                            .pb(px(2.))
                            .text_size(px(11.))
                            .font_weight(theme.settings_medium_font_weight())
                            .text_color(theme.subtle)
                            .child(group_label)
                            .into_any_element(),
                    );
                }
            }
            nav_rows.push(self.nav_button(target, theme, cx));
        }
        if no_matches {
            nav_rows.push(
                div()
                    .px(theme.metrics.gap)
                    .py(theme.metrics.gap)
                    .text_size(theme.text_sm)
                    .text_color(theme.muted)
                    .child(crate::locale::text("No matching settings found."))
                    .into_any_element(),
            );
        }
        sidebar = sidebar.child(
            div()
                .id("preferences-navigation-results")
                .debug_selector(|| "preferences-navigation-viewport".into())
                .flex_1()
                .min_h(px(0.))
                .px(theme.metrics.panel_padding)
                .pb(theme.metrics.panel_padding)
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(nav_rows),
        );
        sidebar
    }

    fn nav_button(
        &mut self,
        target: NavigationTarget,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let selected = if self.navigation_search_query.trim().is_empty() {
            target.category && self.section == target.section
        } else {
            self.selected_navigation_target.as_deref() == Some(target.id.as_str())
        };
        let target_id = target.id.clone();
        let target_section = target.section;
        let scroll_index = target.scroll_index;
        if !target.category {
            let description = target
                .description
                .split_once(". ")
                .map_or(target.description.as_str(), |(text, _)| text)
                .to_owned();
            let category = section_category_label(target.section);
            let description = format!("{category} · {description}.");
            return Button::new(format!("preferences-nav-{}", target.id))
                .custom(super::render_settings::settings_ghost_variant(theme, cx))
                .selected(selected)
                .when(selected, |button| button.bg(theme.surface_selected()))
                .w_full()
                .h_auto()
                .px(theme.metrics.gap)
                .py(theme.metrics.gap)
                .rounded(theme.control_radius)
                .accessibility_label(crate::locale::text(format!(
                    "Open setting: {}",
                    target.label
                )))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .text_left()
                        .child(
                            div()
                                .text_size(theme.text_sm)
                                .font_weight(theme.settings_medium_font_weight())
                                .text_color(theme.settings_choice_foreground(selected))
                                .child(target.label),
                        )
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(description),
                        ),
                )
                .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                    panel.navigate_to_target(
                        target_id.clone(),
                        target_section,
                        scroll_index,
                        window,
                        cx,
                    );
                }))
                .into_any_element();
        }
        let label = target.label.clone();
        let text_color = theme.settings_choice_foreground(selected);
        let icon_color = if selected { theme.accent } else { theme.muted };
        let button = Button::new(format!("preferences-nav-{}", target.id))
            .w_full()
            .min_h(theme.metrics.row_height)
            .h_auto()
            .compact()
            .px(theme.metrics.gap)
            .py(px(5.))
            .rounded(theme.control_radius)
            .custom(super::render_settings::settings_ghost_variant(theme, cx))
            .selected(selected)
            .when(selected, |button| button.bg(theme.surface_selected()))
            .accessibility_label(label.clone())
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(theme.metrics.gap)
                    .child(
                        Icon::new(target.icon)
                            .size(theme.metrics.icon_size)
                            .text_color(icon_color)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_left()
                            .text_size(theme.text_sm)
                            .font_weight(if selected {
                                gpui_kit::FontWeight::SEMIBOLD
                            } else {
                                theme.settings_medium_font_weight()
                            })
                            .text_color(text_color)
                            .child(label),
                    ),
            )
            .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                panel.navigate_to_target(
                    target_id.clone(),
                    target_section,
                    scroll_index,
                    window,
                    cx,
                );
            }));
        button.into_any_element()
    }

    fn navigate_to_target(
        &mut self,
        id: String,
        section: PreferencesSection,
        scroll_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.section != section
            || self.selected_navigation_target.as_deref() != Some(id.as_str());
        if self.section != section {
            self.cancel_shortcut_capture(cx);
            self.reset_page_disclosures();
            self.clear_transient_status();
        }
        self.section = section;
        match section {
            PreferencesSection::Sftp if id == "settings-sftp-panel" => {
                self.reveal_sftp_advanced(cx)
            }
            PreferencesSection::Desktop if id == "settings-desktop-panel" => {
                self.reveal_desktop_advanced(cx)
            }
            _ => {}
        }
        let focus = match id.as_str() {
            "settings-background-panel" => self
                .settings_inputs
                .background_path
                .read(cx)
                .focus_handle(cx),
            _ => self.settings_content_focus.clone(),
        };
        self.selected_navigation_target = Some(id);
        self.navigation_search_query.clear();
        self.navigation_search
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if changed {
            cx.notify();
        }
        if section != PreferencesSection::Profiles
            && let Some(index) = scroll_index
        {
            let scroll = self.content_scroll.clone();
            window.on_next_frame(move |_, _| scroll.scroll_to_top_of_item(index));
        }
        let panel = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            if panel
                .upgrade()
                .is_some_and(|panel| !panel.read(cx).has_leave_confirmation())
            {
                window.focus(&focus, cx);
            }
        });
    }

    fn render_recovery(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) -> impl IntoElement {
        let can_open_directory = self.configuration_directory.is_some();
        let request_pending = matches!(
            self.recovery_directory_status.as_ref(),
            Some(&super::panel::RecoveryDirectoryStatus::Requesting)
        );
        let status = self.recovery_directory_status.clone();

        div().when_some(recovery_banner(&self.recovery, theme), |root, banner| {
            root.child(banner).child(
                div()
                    .w_full()
                    .px_4()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("preferences-open-config-directory")
                            .compact()
                            .label(crate::locale::text("Open configuration folder"))
                            .disabled(!can_open_directory || request_pending)
                            .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                panel.open_recovery_configuration_directory(
                                        dustterm_application::configuration_directory::ConfigurationDirectoryKind::Root,
                                        cx,
                                    );
                            })),
                    )
                    .when_some(status, |row, status| {
                        let (message, is_error) = match status {
                            super::panel::RecoveryDirectoryStatus::Requesting => (
                                crate::locale::text(
                                    "Requesting the configuration folder…",
                                )
                                .to_string(),
                                false,
                            ),
                            super::panel::RecoveryDirectoryStatus::Accepted => (
                                crate::locale::text(
                                    "The OS accepted the request; folder visibility depends on the system.",
                                )
                                .to_string(),
                                false,
                            ),
                            super::panel::RecoveryDirectoryStatus::Failed(message) => {
                                (message, true)
                            }
                        };
                        row.child(
                            div()
                                .flex_1()
                                .text_size(theme.text_xs)
                                .text_color(if is_error { theme.error } else { theme.muted })
                                .child(crate::locale::text(message)),
                        )
                    }),
            )
        })
    }

    pub(super) fn render_save_notice(&self, theme: ThemeTokens) -> impl IntoElement {
        if self.settings_error.is_some()
            || self.settings.as_ref().is_some_and(|draft| {
                matches!(
                    draft.status(),
                    super::DraftStatus::Failed
                        | super::DraftStatus::ExternalConflict
                        | super::DraftStatus::OutcomeUnknown
                )
            })
        {
            return div();
        }
        let message = self
            .settings_error
            .as_deref()
            .or(self.status.as_deref())
            .map(str::to_owned)
            .or_else(|| {
                self.settings_success_status
                    .map(|state| state.message(crate::locale::current_language()).to_owned())
            });
        div().when_some(message, |row, message| {
            let saving = self
                .settings
                .as_ref()
                .is_some_and(|draft| draft.status() == super::DraftStatus::Saving);
            let failed = self.settings_error.is_some()
                || self.status_is_error
                || !self.settings_input_errors.is_empty()
                || self.settings_issues.iter().any(|issue| issue.blocks_save())
                || self.settings.as_ref().is_some_and(|draft| {
                    matches!(
                        draft.status(),
                        super::DraftStatus::Failed
                            | super::DraftStatus::ExternalConflict
                            | super::DraftStatus::OutcomeUnknown
                    )
                });
            let is_saved_success = !failed
                && !saving
                && self.status.is_none()
                && self.settings_success_status == Some(super::panel::SettingsSuccessStatus::Saved);
            let tone = if failed {
                theme.error
            } else if is_saved_success {
                theme.success
            } else {
                theme.muted
            };
            row.rounded(theme.control_radius)
                .border_1()
                .border_color(tone.opacity(if failed || is_saved_success {
                    0.24
                } else {
                    0.2
                }))
                .bg(tone.opacity(if failed || is_saved_success {
                    0.08
                } else {
                    0.06
                }))
                .px_3()
                .py_2()
                .text_size(theme.text_xs)
                .text_color(if failed {
                    theme.error
                } else if is_saved_success {
                    theme.settings_saved_foreground()
                } else {
                    theme.muted
                })
                .flex()
                .items_center()
                .gap_2()
                .when(is_saved_success, |notice| {
                    notice.child(Icon::new(IconName::Check).size(theme.metrics.icon_size))
                })
                .child(crate::locale::text(message))
        })
    }

    fn render_close_confirmation(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        (self.close_confirmation
            && !self.profile_switch_confirmation
            && !self.profile_reload_confirmation
            && !self.profile_delete_confirmation
            && !self.quit_confirmation)
            .then(|| {
                div()
                    .id("preferences-close-confirmation-overlay")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme.metrics.panel_padding)
                    .bg(theme.dialog_scrim)
                    .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key.eq_ignore_ascii_case("escape")
                            && !event.keystroke.modifiers.modified()
                            && !event.is_held
                        {
                            panel.cancel_close(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(420.))
                            .p(theme.metrics.dialog_padding)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.border)
                            .rounded(theme.radius_dialog)
                            .child(crate::locale::text("Preferences contain unsaved changes"))
                            .child(
                                dialog_actions(theme)
                                    .child(
                                        Button::new("preferences-close-cancel")
                                            .track_focus(
                                                &self.close_confirmation_focus.keep_editing,
                                            )
                                            .compact()
                                            .icon(gpui_kit::assets::IconName::Pencil)
                                            .label(crate::locale::text("Keep editing"))
                                            .on_click(cx.listener(
                                                |panel, _: &ClickEvent, _, cx| {
                                                    panel.cancel_close(cx)
                                                },
                                            )),
                                    )
                                    .child(
                                        Button::new("preferences-close-discard")
                                            .track_focus(&self.close_confirmation_focus.discard)
                                            .compact()
                                            .icon(gpui_kit::assets::IconName::Undo2)
                                            .label(crate::locale::text("Discard and return"))
                                            .on_click(cx.listener(
                                                |panel, _: &ClickEvent, window, cx| {
                                                    panel.discard_and_close(window, cx)
                                                },
                                            )),
                                    ),
                            )
                            .focus_trap(
                                "preferences-close-confirmation-focus",
                                &self.close_confirmation_focus.container,
                            ),
                    )
            })
    }

    fn render_profile_switch_confirmation(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        (self.profile_switch_confirmation
            && !self.profile_reload_confirmation
            && !self.profile_delete_confirmation
            && !self.quit_confirmation)
            .then(|| {
                div()
                    .id("profile-switch-confirmation-overlay")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme.metrics.panel_padding)
                    .bg(theme.dialog_scrim)
                    .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key.eq_ignore_ascii_case("escape")
                            && !event.keystroke.modifiers.modified()
                            && !event.is_held
                        {
                            panel.cancel_profile_switch(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(420.))
                            .p(theme.metrics.dialog_padding)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.border)
                            .rounded(theme.radius_dialog)
                            .child(crate::locale::text("This profile has unsaved changes"))
                            .child(
                                dialog_actions(theme)
                                    .child(
                                        Button::new("profile-switch-cancel")
                                            .track_focus(
                                                &self
                                                    .profile_switch_confirmation_focus
                                                    .keep_editing,
                                            )
                                            .compact()
                                            .icon(gpui_kit::assets::IconName::Pencil)
                                            .label(crate::locale::text("Keep editing"))
                                            .on_click(cx.listener(
                                                |panel, _: &ClickEvent, _, cx| {
                                                    panel.cancel_profile_switch(cx);
                                                },
                                            )),
                                    )
                                    .child(
                                        Button::new("profile-switch-discard")
                                            .track_focus(
                                                &self.profile_switch_confirmation_focus.discard,
                                            )
                                            .compact()
                                            .icon(gpui_kit::assets::IconName::Undo2)
                                            .label(crate::locale::text("Discard and switch"))
                                            .on_click(cx.listener(
                                                |panel, _: &ClickEvent, window, cx| {
                                                    panel.confirm_profile_discard(window, cx)
                                                },
                                            )),
                                    ),
                            )
                            .focus_trap(
                                "profile-switch-confirmation-focus",
                                &self.profile_switch_confirmation_focus.container,
                            ),
                    )
            })
    }

    fn render_profile_reload_confirmation(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        (self.profile_reload_confirmation
            && !self.profile_delete_confirmation
            && !self.quit_confirmation)
            .then(|| {
                div()
                    .id("profile-reload-confirmation-overlay")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme.metrics.panel_padding)
                    .bg(theme.dialog_scrim)
                    .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key.eq_ignore_ascii_case("escape")
                            && !event.keystroke.modifiers.modified()
                            && !event.is_held
                        {
                            panel.cancel_profile_reload(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(420.))
                            .p(theme.metrics.dialog_padding)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.border)
                            .rounded(theme.radius_dialog)
                            .child(crate::locale::text(
                                "Reloading will discard this profile draft",
                            ))
                            .child(
                                dialog_actions(theme)
                                    .child(
                                        Button::new("profile-reload-cancel")
                                            .track_focus(
                                                &self
                                                    .profile_reload_confirmation_focus
                                                    .keep_editing,
                                            )
                                            .compact()
                                            .icon(gpui_kit::assets::IconName::Pencil)
                                            .label(crate::locale::text("Keep editing"))
                                            .on_click(cx.listener(
                                                |panel, _: &ClickEvent, _, cx| {
                                                    panel.cancel_profile_reload(cx)
                                                },
                                            )),
                                    )
                                    .child(
                                        Button::new("profile-reload-confirm")
                                            .track_focus(
                                                &self.profile_reload_confirmation_focus.discard,
                                            )
                                            .compact()
                                            .icon(gpui_kit::assets::IconName::Undo2)
                                            .label(crate::locale::text("Discard and reload"))
                                            .on_click(cx.listener(
                                                |panel, _: &ClickEvent, _, cx| {
                                                    panel.confirm_profile_reload(cx)
                                                },
                                            )),
                                    ),
                            )
                            .focus_trap(
                                "profile-reload-confirmation-focus",
                                &self.profile_reload_confirmation_focus.container,
                            ),
                    )
            })
    }

    fn render_profile_delete_confirmation(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        (self.profile_delete_confirmation && !self.quit_confirmation).then(|| {
            let name = self
                .pending_profile_delete
                .as_ref()
                .map(|pending| pending.name.as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("Profile");
            let title = crate::locale::text(format!("Delete profile ‘{name}’?"));
            div()
                .id("profile-delete-confirmation-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(theme.metrics.panel_padding)
                .bg(theme.dialog_scrim)
                .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key.eq_ignore_ascii_case("escape")
                        && !event.keystroke.modifiers.modified()
                        && !event.is_held
                    {
                        panel.cancel_delete_profile(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .w_full()
                        .max_w(px(420.))
                        .p(theme.metrics.dialog_padding)
                        .flex()
                        .flex_col()
                        .gap_3()
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.border)
                        .rounded(theme.radius_dialog)
                        .child(title)
                        .child(crate::locale::text(
                            "This cannot be undone from Preferences.",
                        ))
                        .child(
                            dialog_actions(theme)
                                .child(
                                    Button::new("profile-delete-cancel")
                                        .track_focus(
                                            &self.profile_delete_confirmation_focus.keep_editing,
                                        )
                                        .compact()
                                        .label(crate::locale::text("Cancel"))
                                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                            panel.cancel_delete_profile(cx)
                                        })),
                                )
                                .child(
                                    Button::new("profile-delete-confirm")
                                        .track_focus(
                                            &self.profile_delete_confirmation_focus.discard,
                                        )
                                        .compact()
                                        .danger()
                                        .label(crate::locale::text("Delete profile"))
                                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                            panel.confirm_delete_profile(cx)
                                        })),
                                ),
                        )
                        .focus_trap(
                            "profile-delete-confirmation-focus",
                            &self.profile_delete_confirmation_focus.container,
                        ),
                )
        })
    }

    fn render_quit_confirmation(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        self.quit_confirmation.then(|| {
            div()
                .id("preferences-quit-confirmation-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(theme.metrics.panel_padding)
                .bg(theme.dialog_scrim)
                .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key.eq_ignore_ascii_case("escape")
                        && !event.keystroke.modifiers.modified()
                        && !event.is_held
                    {
                        panel.cancel_quit(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .w_full()
                        .max_w(px(440.))
                        .p(theme.metrics.dialog_padding)
                        .flex()
                        .flex_col()
                        .gap_3()
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.border)
                        .rounded(theme.radius_dialog)
                        .child(crate::locale::text(
                            "Preferences contain unsaved changes",
                        ))
                        .child(crate::locale::text(
                            "Quitting will discard unsaved settings, profiles, keyword rules, and pending inputs.",
                        ))
                        .child(
                            dialog_actions(theme)
                                .child(
                                    Button::new("preferences-quit-cancel")
                                        .track_focus(&self.quit_confirmation_focus.keep_editing)
                                        .compact()
                                        .icon(gpui_kit::assets::IconName::Pencil)
                                        .label(crate::locale::text("Keep editing"))
                                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                            panel.cancel_quit(cx)
                                        })),
                                )
                                .child(
                                    Button::new("preferences-quit-confirm")
                                        .track_focus(&self.quit_confirmation_focus.discard)
                                        .compact()
                                        .icon(gpui_kit::assets::IconName::Undo2)
                                        .label(crate::locale::text(
                                            "Discard and quit",
                                        ))
                                        .on_click(cx.listener(
                                            |panel, _: &ClickEvent, window, cx| {
                                                panel.confirm_quit(window, cx)
                                            },
                                        )),
                                ),
                        )
                        .focus_trap("preferences-quit-confirmation-focus", &self.quit_confirmation_focus.container),
                )
        })
    }
}

fn matches_navigation_query(keywords: &str, query: &str) -> bool {
    let keywords = keywords.to_lowercase();
    query.is_empty() || query.split_whitespace().all(|term| keywords.contains(term))
}

#[cfg(test)]
#[path = "../../../tests/unit/preferences_navigation.rs"]
mod tests;

pub(super) fn recovery_banner(
    state: &ConfigurationRecoveryState,
    theme: ThemeTokens,
) -> Option<impl IntoElement> {
    if state.mode != ConfigurationMode::ReadOnlyRecovery {
        return None;
    }
    let rows = state.issues.iter().map(|issue| {
        let position = match (issue.line, issue.column) {
            (Some(line), Some(column)) => {
                crate::locale::text(format!("Line {line}, column {column}")).to_string()
            }
            (Some(line), None) => crate::locale::text(format!("Line {line}")).to_string(),
            _ => crate::locale::text("Location unknown").to_string(),
        };
        div()
            .w_full()
            .flex()
            .gap_2()
            .text_size(px(12.))
            .text_color(theme.error)
            .child(format!(
                "{} · {} · {}",
                issue.relative_path,
                recovery_issue_label(issue.kind),
                position
            ))
    });
    Some(
        div()
            .w_full()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_1()
            .bg(theme.content_surface())
            .child(crate::locale::text("Configuration is in read-only recovery mode. Back up and repair the listed files; defaults will not overwrite them."))
            .children(rows),
    )
}

pub(in crate::features::preferences) fn settings_error_banner(
    message: Option<&str>,
    theme: ThemeTokens,
) -> Option<impl IntoElement> {
    message.map(|message| {
        super::layout::settings_inline_notice(
            IconName::TriangleAlert,
            message.to_owned(),
            theme.error,
            theme,
        )
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/preferences_navigation_icons.rs"]
mod icon_tests;
