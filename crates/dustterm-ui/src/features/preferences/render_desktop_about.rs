//! Notifications, shortcuts and About pages.

use std::{
    rc::Rc,
    sync::{Arc, LazyLock},
};

use gpui_kit::{
    AnyElement, ClickEvent, Context, Div, Entity, FocusHandle, FontWeight, IntoElement, Keystroke,
    SharedString,
    assets::IconName,
    base::Selectable,
    component::{
        Disableable, Icon,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::InputState,
        switch::Switch,
    },
    div,
    prelude::*,
    px, relative, rems,
};
use dustterm_application::preferences::{KeybindingPreference, KeybindingScope, SettingsSnapshot};

use crate::{
    features::{
        about::{about_identity, about_repository_url},
        updates::UpdatePhase,
    },
    theme::ThemeTokens,
};

use super::{
    KeyboardPlatform,
    layout::{
        settings_block, settings_disclosure, settings_group, settings_group_inner_radius,
        settings_page_header, settings_scroll_page, settings_section_heading,
    },
    panel::{PreferencesEvent, PreferencesPanel, ShortcutBindingField, keyboard_platform},
    render_terminal::{PolicySwitchSpec, policy_switch},
    validate_settings,
    validation::{binding_for_platform, binding_is_customized, missing_default_keybindings},
};

#[derive(Clone, Copy)]
pub(super) struct MainShortcutPresentation {
    pub(super) action: &'static str,
    pub(super) label_en: &'static str,
    pub(super) description_en: &'static str,
}

pub(super) const MAIN_SHORTCUT_PRESENTATIONS: [MainShortcutPresentation; 15] = [
    MainShortcutPresentation {
        action: "settings.open",
        label_en: "Open settings",
        description_en: "Open Settings using the IntelliJ IDEA shortcut.",
    },
    MainShortcutPresentation {
        action: "settings.keybindings",
        label_en: "View shortcuts and actions",
        description_en: "Open the shortcut and action list directly.",
    },
    MainShortcutPresentation {
        action: "terminal.focus",
        label_en: "Return to terminal",
        description_en: "Show the terminal workspace and collapse the right pane.",
    },
    MainShortcutPresentation {
        action: "terminal.newTab",
        label_en: "New local terminal",
        description_en: "Open a new local terminal workspace tab.",
    },
    MainShortcutPresentation {
        action: "terminal.closeTab",
        label_en: "Close current terminal tab",
        description_en: "Close the current terminal workspace tab.",
    },
    MainShortcutPresentation {
        action: "terminal.closePane",
        label_en: "Close current pane",
        description_en: "Close the current split when multiple panes are open.",
    },
    MainShortcutPresentation {
        action: "terminal.splitHorizontal",
        label_en: "Split right",
        description_en: "Create a pane to the right of the current terminal.",
    },
    MainShortcutPresentation {
        action: "terminal.splitVertical",
        label_en: "Split below",
        description_en: "Create a pane below the current terminal.",
    },
    MainShortcutPresentation {
        action: "terminal.previousTab",
        label_en: "Previous terminal tab",
        description_en: "Switch to the terminal tab immediately to the left.",
    },
    MainShortcutPresentation {
        action: "terminal.nextTab",
        label_en: "Next terminal tab",
        description_en: "Switch to the terminal tab immediately to the right.",
    },
    MainShortcutPresentation {
        action: "tool.system",
        label_en: "Open system information",
        description_en: "Open the system information tool window.",
    },
    MainShortcutPresentation {
        action: "tool.sftp",
        label_en: "Open SFTP",
        description_en: "Open the SFTP tool window.",
    },
    MainShortcutPresentation {
        action: "tool.ports",
        label_en: "Open port forwarding",
        description_en: "Open the port forwarding tool window.",
    },
    MainShortcutPresentation {
        action: "tool.snippets",
        label_en: "Open snippets",
        description_en: "Open the snippets tool window.",
    },
    MainShortcutPresentation {
        action: "tool.logs",
        label_en: "Open command history",
        description_en: "Open the current terminal's command history.",
    },
];

const GPUI_SHORTCUT_PRESENTATIONS: [MainShortcutPresentation; 39] = [
    MainShortcutPresentation {
        action: "terminal.search",
        label_en: "Search terminal",
        description_en: "Search the current terminal.",
    },
    MainShortcutPresentation {
        action: "terminal.clearScrollback",
        label_en: "Clear terminal and scrollback",
        description_en: "Clear the current terminal screen and scrollback history.",
    },
    MainShortcutPresentation {
        action: "terminal.paste",
        label_en: "Paste into terminal",
        description_en: "Paste clipboard text into the current terminal.",
    },
    MainShortcutPresentation {
        action: "workspace.newWindow",
        label_en: "New window",
        description_en: "Open a new independent application window.",
    },
    MainShortcutPresentation {
        action: "terminal.detachTabToNewWindow",
        label_en: "Move terminal tab to another window",
        description_en: "Move the current terminal tab to another window.",
    },
    MainShortcutPresentation {
        action: "workspace.quickOpen",
        label_en: "Quick open",
        description_en: "Open quick navigation.",
    },
    MainShortcutPresentation {
        action: "workspace.commandPalette",
        label_en: "Command palette",
        description_en: "Open the command palette.",
    },
    MainShortcutPresentation {
        action: "terminal.jumpPreviousPrompt",
        label_en: "Jump to previous prompt",
        description_en: "Scroll up to the previous shell prompt.",
    },
    MainShortcutPresentation {
        action: "terminal.jumpNextPrompt",
        label_en: "Jump to next prompt",
        description_en: "Scroll down to the next shell prompt.",
    },
    MainShortcutPresentation {
        action: "terminal.duplicateTab",
        label_en: "Duplicate terminal tab",
        description_en: "Open a new terminal tab with the current target.",
    },
    MainShortcutPresentation {
        action: "terminal.copyLastCommandOutput",
        label_en: "Copy last command output",
        description_en: "Copy the output of the most recent completed command.",
    },
    MainShortcutPresentation {
        action: "terminal.toggleCopyMode",
        label_en: "Toggle Vi Copy Mode",
        description_en: "Enter or exit keyboard Vi-style terminal copy mode.",
    },
    MainShortcutPresentation {
        action: "terminal.quickSelect",
        label_en: "Quick Select terminal content",
        description_en: "Highlight visible paths, URLs, and tokens for quick copying.",
    },
    MainShortcutPresentation {
        action: "terminal.toggleSessionLog",
        label_en: "Toggle terminal recording",
        description_en: "Start or stop recording output from the current terminal.",
    },
    MainShortcutPresentation {
        action: "terminal.toggleBroadcast",
        label_en: "Toggle synchronized input",
        description_en: "Enable or disable synchronized keyboard input across panes.",
    },
    MainShortcutPresentation {
        action: "terminal.zoomIn",
        label_en: "Zoom terminal text in",
        description_en: "Temporarily increase terminal font size in this window.",
    },
    MainShortcutPresentation {
        action: "terminal.zoomOut",
        label_en: "Zoom terminal text out",
        description_en: "Temporarily decrease terminal font size in this window.",
    },
    MainShortcutPresentation {
        action: "terminal.zoomReset",
        label_en: "Reset terminal text size",
        description_en: "Restore the configured default terminal font size.",
    },
    MainShortcutPresentation {
        action: "terminal.focusPaneUp",
        label_en: "Focus pane above",
        description_en: "Move keyboard focus to the terminal pane above.",
    },
    MainShortcutPresentation {
        action: "terminal.focusPaneDown",
        label_en: "Focus pane below",
        description_en: "Move keyboard focus to the terminal pane below.",
    },
    MainShortcutPresentation {
        action: "terminal.focusPaneLeft",
        label_en: "Focus pane left",
        description_en: "Move keyboard focus to the terminal pane to the left.",
    },
    MainShortcutPresentation {
        action: "terminal.focusPaneRight",
        label_en: "Focus pane right",
        description_en: "Move keyboard focus to the terminal pane to the right.",
    },
    MainShortcutPresentation {
        action: "terminal.togglePaneZoom",
        label_en: "Toggle pane zoom",
        description_en: "Temporarily expand the current pane or restore the split layout.",
    },
    MainShortcutPresentation {
        action: "terminal.resizePaneUp",
        label_en: "Resize pane up",
        description_en: "Adjust the current pane split boundary upward.",
    },
    MainShortcutPresentation {
        action: "terminal.resizePaneDown",
        label_en: "Resize pane down",
        description_en: "Adjust the current pane split boundary downward.",
    },
    MainShortcutPresentation {
        action: "terminal.resizePaneLeft",
        label_en: "Resize pane left",
        description_en: "Adjust the current pane split boundary to the left.",
    },
    MainShortcutPresentation {
        action: "terminal.resizePaneRight",
        label_en: "Resize pane right",
        description_en: "Adjust the current pane split boundary to the right.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab1",
        label_en: "Select tab 1",
        description_en: "Switch to workspace tab 1.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab2",
        label_en: "Select tab 2",
        description_en: "Switch to workspace tab 2.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab3",
        label_en: "Select tab 3",
        description_en: "Switch to workspace tab 3.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab4",
        label_en: "Select tab 4",
        description_en: "Switch to workspace tab 4.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab5",
        label_en: "Select tab 5",
        description_en: "Switch to workspace tab 5.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab6",
        label_en: "Select tab 6",
        description_en: "Switch to workspace tab 6.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab7",
        label_en: "Select tab 7",
        description_en: "Switch to workspace tab 7.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab8",
        label_en: "Select tab 8",
        description_en: "Switch to workspace tab 8.",
    },
    MainShortcutPresentation {
        action: "terminal.selectTab9",
        label_en: "Select tab 9",
        description_en: "Switch to workspace tab 9.",
    },
    MainShortcutPresentation {
        action: "tool.tmux",
        label_en: "Open tmux",
        description_en: "Open the tmux session manager tool window.",
    },
    MainShortcutPresentation {
        action: "tool.containers",
        label_en: "Open containers",
        description_en: "Open the container management tool window.",
    },
    MainShortcutPresentation {
        action: "application.quit",
        label_en: "Quit Dustterm",
        description_en: "Quit the application.",
    },
];

pub(super) fn main_shortcut_order(action: &str) -> Option<usize> {
    MAIN_SHORTCUT_PRESENTATIONS
        .iter()
        .position(|presentation| presentation.action == action)
}

pub(super) fn main_settings_shortcut_visible(_action: &str) -> bool {
    true
}

pub(super) fn main_shortcut_presentation(
    action: &str,
) -> Option<&'static MainShortcutPresentation> {
    MAIN_SHORTCUT_PRESENTATIONS
        .iter()
        .chain(GPUI_SHORTCUT_PRESENTATIONS.iter())
        .find(|presentation| presentation.action == action)
}

pub(super) fn shortcut_display_scope(
    _action: &str,
    configured_scope: KeybindingScope,
) -> KeybindingScope {
    configured_scope
}

struct PolicyToggleConfig {
    id: SharedString,
    icon: IconName,
    label: SharedString,
    checked: bool,
    disabled: bool,
    divider: bool,
    first: bool,
    last: bool,
}

fn policy_toggle(
    config: PolicyToggleConfig,
    theme: ThemeTokens,
    cx: &mut Context<PreferencesPanel>,
    on_change: impl Fn(&mut PreferencesPanel, bool, &mut Context<PreferencesPanel>) + 'static,
) -> impl IntoElement {
    let PolicyToggleConfig {
        id,
        icon,
        label,
        checked,
        disabled,
        divider,
        first,
        last,
    } = config;
    let on_change = Rc::new(on_change);
    let switch_change = Rc::clone(&on_change);
    let row_change = Rc::clone(&on_change);
    let switch_accessible_label = label.clone();
    let row_id = format!("desktop-policy-row-{id}");
    let inner_radius = settings_group_inner_radius(theme);
    let mut row = div()
        .id(row_id)
        .w_full()
        .min_w(px(0.))
        .when(divider, |row| row.border_t_1().border_color(theme.border))
        .when(first, |row| row.rounded_t(inner_radius))
        .when(last, |row| row.rounded_b(inner_radius))
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap * 1.25)
        .min_h(theme.metrics.toolbar_height)
        .flex()
        .items_center()
        .gap(theme.metrics.gap)
        .child(
            Icon::new(icon)
                .size(theme.metrics.icon_size)
                .text_color(theme.muted)
                .flex_shrink_0(),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(theme.text_sm)
                .font_weight(theme.settings_medium_font_weight())
                .text_color(theme.foreground)
                .child(label),
        )
        .child(
            Switch::new(id)
                .checked(checked)
                .disabled(disabled)
                .accessibility_label(switch_accessible_label)
                .on_change(cx.listener(move |panel, enabled: &bool, _, cx| {
                    cx.stop_propagation();
                    switch_change(panel, *enabled, cx);
                })),
        );
    if !disabled {
        row = row
            .hover(move |style| style.bg(theme.surface_hover()))
            .on_click(
                cx.listener(move |panel, _: &ClickEvent, _, cx| row_change(panel, !checked, cx)),
            );
    }
    row
}

/// The program Dustterm is based on; the GPL asks to keep this notice.
const ORIGINAL_REPOSITORY: &str = "https://github.com/kongweiguang/Kerminal";
const LICENSE_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";

/// The same picture as in the taskbar.
fn program_icon() -> Arc<gpui_kit::Image> {
    static ICON: LazyLock<Arc<gpui_kit::Image>> = LazyLock::new(|| {
        Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Png,
            include_bytes!("../../../../../resources/icons/128x128@2x.png").to_vec(),
        ))
    });
    ICON.clone()
}

impl PreferencesPanel {
    pub(super) fn reveal_desktop_advanced(&mut self, cx: &mut Context<Self>) {
        if !self.desktop_about.advanced_expanded {
            self.desktop_about.advanced_expanded = true;
            cx.notify();
        }
    }

    pub(super) fn render_desktop_settings(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return self.render_settings_loading(theme);
        };
        let notifications = settings.desktop_notifications;
        let advanced_expanded = self.desktop_about.advanced_expanded;
        let controls_locked = self.settings_controls_locked();
        let summary_seconds = notifications.min_duration_ms.saturating_add(500) / 1000;
        let min_duration_error = self
            .settings_input_errors
            .get("notification_min_duration")
            .map(String::as_str);
        let throttle_error = self
            .settings_input_errors
            .get("notification_throttle")
            .map(String::as_str);
        let issue_rows = self
            .settings_issues
            .iter()
            .map(|issue| super::render_settings::settings_issue_row(issue, theme))
            .collect::<Vec<_>>();
        let remaining_input_errors = self
            .settings_input_errors
            .iter()
            .filter(|&(&key, _)| {
                !advanced_expanded
                    || !matches!(key, "notification_min_duration" | "notification_throttle")
            })
            .map(|(_, message)| super::render_settings::issue_row(message, theme))
            .collect::<Vec<_>>();
        let has_issues = !issue_rows.is_empty() || !remaining_input_errors.is_empty();

        let notification_card = settings_group(theme)
            .id("settings-desktop-notifications")
            .overflow_hidden()
            .child(policy_toggle(
                PolicyToggleConfig {
                    id: "desktop-notifications-enabled".into(),
                    icon: IconName::Bell,
                    label: crate::locale::text("Enable desktop notifications"),
                    checked: notifications.enabled,
                    disabled: controls_locked,
                    divider: false,
                    first: true,
                    last: false,
                },
                theme,
                cx,
                |panel, value, cx| {
                    panel.edit_settings(
                        |settings| settings.desktop_notifications.enabled = value,
                        cx,
                    )
                },
            ))
            .child(policy_toggle(
                PolicyToggleConfig {
                    id: "desktop-notifications-background-only".into(),
                    icon: IconName::Clock,
                    label: crate::locale::text("Notify only in the background"),
                    checked: notifications.background_only,
                    disabled: controls_locked,
                    divider: true,
                    first: false,
                    last: false,
                },
                theme,
                cx,
                |panel, value, cx| {
                    panel.edit_settings(
                        |settings| settings.desktop_notifications.background_only = value,
                        cx,
                    )
                },
            ))
            .child(policy_toggle(
                PolicyToggleConfig {
                    id: "desktop-notifications-important-only".into(),
                    icon: IconName::ShieldAlert,
                    label: crate::locale::text("Notify important events only"),
                    checked: notifications.important_only,
                    disabled: controls_locked,
                    divider: true,
                    first: false,
                    last: true,
                },
                theme,
                cx,
                |panel, value, cx| {
                    panel.edit_settings(
                        |settings| settings.desktop_notifications.important_only = value,
                        cx,
                    )
                },
            ));

        let advanced_body = div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(theme.metrics.gap * 1.5)
            .child(notification_number_field(NotificationNumberFieldConfig {
                id: "desktop-duration-threshold",
                label: crate::locale::text("Duration threshold"),
                help: crate::locale::text("Foreground tasks below this duration do not notify."),
                input: &self.settings_inputs.notification_min_duration,
                range: crate::locale::text("1–120"),
                error: min_duration_error,
                disabled: controls_locked,
                theme,
            }))
            .child(notification_number_field(NotificationNumberFieldConfig {
                id: "desktop-event-throttle",
                label: crate::locale::text("Same-event throttling"),
                help: crate::locale::text(
                    "Send each event type at most once during this interval.",
                ),
                input: &self.settings_inputs.notification_throttle,
                range: crate::locale::text("0–600"),
                error: throttle_error,
                disabled: controls_locked,
                theme,
            }));

        let advanced = settings_disclosure(
            super::layout::SettingsDisclosureSpec {
                button_id: "desktop-notifications-advanced-toggle".into(),
                title: crate::locale::text("Advanced notification settings"),
                summary: Some(crate::locale::text(format!("{summary_seconds} sec"))),
                expanded: advanced_expanded,
                disabled: false,
            },
            cx.listener(|panel, _: &ClickEvent, _, cx| {
                panel.desktop_about.advanced_expanded = !panel.desktop_about.advanced_expanded;
                cx.notify();
            }),
            Some(advanced_body.into_any_element()),
            theme,
            cx,
        )
        .id("desktop-notifications-advanced")
        .overflow_hidden();

        settings_scroll_page("settings-desktop-page", &self.content_scroll, theme)
            .child(settings_block().child(settings_page_header(
                crate::locale::text("Notifications"),
                Some(crate::locale::text(
                    "Control system desktop notifications for background tasks and terminal events.",
                )),
                None,
                theme,
            )))
            .child(settings_block().child(notification_card))
            .child(settings_block().child(advanced))
            .when(has_issues, |page| {
                page.child(
                    settings_block()
                        .gap(theme.metrics.gap / 2.)
                        .children(issue_rows)
                        .children(remaining_input_errors),
                )
            })
            .child(settings_block().child(self.render_save_notice(theme)))
    }

    pub(super) fn render_about_settings(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (version, license) = about_identity();
        let github_url = about_repository_url();
        let github_label = github_url
            .map(display_repository_url)
            .unwrap_or_else(|| crate::locale::text("Repository URL unavailable").to_string());
        let github = Button::new("settings-about-github")
            .compact()
            .outline()
            .disabled(github_url.is_none())
            .label(crate::locale::text("Open"))
            .child(Icon::new(IconName::ExternalLink).size(px(14.)))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                if let Some(url) = github_url {
                    cx.open_url(url);
                }
            }));

        let link = |id: &'static str, url: &'static str| {
            Button::new(id)
                .compact()
                .outline()
                .label(crate::locale::text("Open"))
                .child(Icon::new(IconName::ExternalLink).size(px(14.)))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.open_url(url)))
        };

        let identity_header = div()
            .w_full()
            .px(theme.metrics.panel_padding)
            .py(theme.metrics.panel_padding * 1.1)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(theme.metrics.gap)
            .child(
                div()
                    .flex_1()
                    .min_w(rems(12.))
                    .flex()
                    .items_center()
                    .gap(theme.metrics.gap * 1.25)
                    .child(
                        gpui_kit::img(program_icon())
                            .size(rems(3.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(theme.text_heading)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child("Dustterm"),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py(px(2.))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.muted_surface())
                                            .font_family("monospace")
                                            .text_size(theme.text_xs)
                                            .text_color(theme.muted)
                                            .child(version.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(theme.text_xs)
                                    .text_color(theme.muted)
                                    .child(crate::locale::text(
                                        "Native desktop terminal and remote workbench",
                                    )),
                            ),
                    ),
            );

        let about_card = settings_group(theme)
            .id("settings-about-card")
            .overflow_hidden()
            .child(identity_header)
            .child(
                div()
                    .id("settings-about-list")
                    .w_full()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(about_row(
                        IconName::Hash,
                        crate::locale::text("Version"),
                        version,
                        None,
                        None,
                        false,
                        theme,
                    ))
                    .child(about_row(
                        IconName::Scale,
                        crate::locale::text("License"),
                        license,
                        None,
                        Some(link("settings-about-license", LICENSE_URL).into_any_element()),
                        true,
                        theme,
                    ))
                    .child(about_row(
                        IconName::GitFork,
                        crate::locale::text("Based on Kerminal"),
                        crate::locale::text(
                            "The original program is by kongweiguang. Dustterm is a changed version of it, first changed on December 27, 2026.",
                        ),
                        None,
                        Some(
                            link("settings-about-original", ORIGINAL_REPOSITORY)
                                .into_any_element(),
                        ),
                        true,
                        theme,
                    ))
                    .child(about_row(
                        IconName::Copyright,
                        crate::locale::text("Copyright and warranty"),
                        crate::locale::text(
                            "© kongweiguang and Kerminal contributors; changes © 2026 cosmicDustOfLightLength. Free software: you may share and change it under the license above. It comes with no warranty.",
                        ),
                        None,
                        None,
                        true,
                        theme,
                    ))
                    .child(about_row(
                        IconName::GitBranch,
                        crate::locale::text("Source code"),
                        github_label,
                        None,
                        Some(github.into_any_element()),
                        true,
                        theme,
                    )),
            );

        settings_scroll_page("settings-about-page", &self.content_scroll, theme)
            .child(settings_block().child(settings_page_header(
                crate::locale::text("About"),
                Some(crate::locale::text("Application version and license.")),
                None,
                theme,
            )))
            .children(self.render_updates(theme, cx).map(|updates| settings_block().child(updates)))
            .child(settings_block().child(self.render_program_files(theme, cx)))
            .child(settings_block().child(about_card))
            .child(settings_block().child(self.render_save_notice(theme)))
    }

    fn render_updates(&self, theme: ThemeTokens, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let entity = self.updates.clone()?;
        let updates = entity.read(cx);
        let found = updates.found.clone();
        let page = updates.release_page();
        let phase = updates.phase.clone();
        let version = found.as_ref().map(|update| update.version.clone()).unwrap_or_default();
        let detail = match &phase {
            UpdatePhase::Checking => crate::locale::text("Checking…"),
            UpdatePhase::UpToDate => crate::locale::text("You have the newest version."),
            UpdatePhase::Downloading(progress) => crate::locale::text(format!(
                "Downloading version {version}: {} MB",
                progress.bytes() / 1_000_000
            )),
            UpdatePhase::Downloaded => crate::locale::text(
                "Downloaded and checked. Installing closes all terminals, then Dustterm opens again.",
            ),
            UpdatePhase::Installing => {
                crate::locale::text("The update will be installed when Dustterm closes.")
            }
            &UpdatePhase::Failed(message) => crate::locale::text(message),
            UpdatePhase::Idle => match &found {
                Some(update) if update.can_install => {
                    crate::locale::text(format!("Version {version} is available"))
                }
                Some(_) => crate::locale::text(format!(
                    "Version {version} is available. Download it from GitHub; it cannot be installed from here."
                )),
                None => crate::locale::text("New versions come from the releases on GitHub."),
            },
        };
        let button = |id: &'static str, label: &'static str| {
            Button::new(id).compact().label(crate::locale::text(label))
        };
        let mut actions = div().flex().flex_wrap().justify_end().gap_2();
        let can_install = found.as_ref().is_some_and(|update| update.can_install);
        match phase {
            UpdatePhase::Checking | UpdatePhase::Downloading(_) => {}
            UpdatePhase::Downloaded | UpdatePhase::Installing => {
                let updates = entity.clone();
                actions = actions.child(
                    button("settings-update-install", "Install and restart")
                        .primary()
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            if updates.update(cx, |updates, cx| updates.install(cx)) {
                                cx.emit(PreferencesEvent::InstallUpdateRequested);
                            }
                        })),
                );
            }
            UpdatePhase::Idle | UpdatePhase::UpToDate | UpdatePhase::Failed(_) => {
                let updates = entity.clone();
                actions = actions.child(
                    button("settings-update-check", "Check now")
                        .outline()
                        .icon(IconName::RefreshCw)
                        .on_click(move |_: &ClickEvent, _, cx| {
                            updates.update(cx, |updates, cx| updates.check_now(cx));
                        }),
                );
                if can_install {
                    let updates = entity.clone();
                    actions = actions.child(
                        button("settings-update-download", "Download the update")
                            .primary()
                            .on_click(move |_: &ClickEvent, _, cx| {
                                updates.update(cx, |updates, cx| updates.download(cx));
                            }),
                    );
                }
            }
        }
        if found.is_some() {
            actions = actions.child(
                button("settings-update-page", "Open on GitHub")
                    .outline()
                    .child(Icon::new(IconName::ExternalLink).size(px(14.)))
                    .on_click(move |_: &ClickEvent, _, cx| cx.open_url(page)),
            );
        }
        let notes = found
            .map(|update| update.notes)
            .filter(|notes| !notes.is_empty())
            .map(|notes| {
                div()
                    .id("settings-update-notes")
                    .max_h(rems(14.))
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(theme.border)
                    .px(theme.metrics.panel_padding)
                    .py(theme.metrics.gap * 1.25)
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .children(notes.lines().map(|line| div().min_h(rems(1.)).child(line.to_owned())))
            });
        let automatic = self
            .settings
            .as_ref()
            .map(|draft| draft.value().updates.check_automatically);
        let locked = self.settings_controls_locked();
        Some(
            settings_group(theme)
                .id("settings-updates")
                .overflow_hidden()
                .child(about_row(
                    IconName::Download,
                    crate::locale::text("Updates"),
                    detail,
                    None,
                    Some(actions.into_any_element()),
                    false,
                    theme,
                ))
                .children(notes)
                .children(automatic.map(|checked| {
                    policy_switch(
                        PolicySwitchSpec {
                            id: "settings-update-automatic",
                            label: crate::locale::text("Look for new versions"),
                            description: Some(crate::locale::text(
                                "Asks GitHub once a day. GitHub sees your IP address, nothing else is sent. Nothing is downloaded without your click.",
                            )),
                            checked,
                            disabled: locked,
                            divider: true,
                        },
                        theme,
                        cx.listener(|panel, enabled: &bool, _, cx| {
                            panel.edit_settings(
                                |settings| settings.updates.check_automatically = *enabled,
                                cx,
                            );
                        }),
                    )
                })),
        )
    }

    pub(super) fn render_keybindings_settings(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return self.render_settings_loading(theme);
        };
        let platform = self.shortcut_platform;
        let disabled = self.settings_controls_locked();
        let platform_issues = if platform == keyboard_platform() {
            self.settings_issues.clone()
        } else {
            validate_settings(&settings, platform)
        };
        let defaults = SettingsSnapshot::default().keybindings;
        let missing_shortcut_count = missing_default_keybindings(&settings.keybindings).len();
        let groups = [
            KeybindingScope::Global,
            KeybindingScope::Terminal,
            KeybindingScope::Workspace,
        ];
        let visible_bindings = settings
            .keybindings
            .iter()
            .enumerate()
            .filter(|(_, binding)| main_settings_shortcut_visible(&binding.action))
            .collect::<Vec<_>>();

        let platform_picker = div()
            .id("settings-shortcut-platform")
            .flex()
            .items_center()
            .gap_1()
            .p(px(2.))
            .rounded(theme.control_radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted_surface())
            .flex_shrink_0()
            .child(platform_button(
                KeyboardPlatform::Windows,
                platform,
                disabled,
                theme,
                cx,
            ))
            .child(platform_button(
                KeyboardPlatform::Linux,
                platform,
                disabled,
                theme,
                cx,
            ))
            .child(platform_button(
                KeyboardPlatform::Mac,
                platform,
                disabled,
                theme,
                cx,
            ));

        let mut body = settings_scroll_page("settings-shortcuts-page", &self.content_scroll, theme)
            .child(
                settings_block()
                    .id("settings-shortcut-header")
                    .child(settings_page_header(
                        crate::locale::text("Keyboard shortcuts"),
                        Some(crate::locale::text(
                            "View and record shortcuts by platform. Click the pencil to record, or press Escape to cancel.",
                        )),
                        Some(platform_picker.into_any_element()),
                        theme,
                    )),
            );

        for scope in groups {
            let mut bindings = visible_bindings
                .iter()
                .filter(|(_, binding)| {
                    shortcut_display_scope(&binding.action, binding.scope) == scope
                })
                .copied()
                .collect::<Vec<_>>();
            bindings.sort_by_key(|(source_index, binding)| {
                (
                    main_shortcut_order(&binding.action).unwrap_or(usize::MAX),
                    *source_index,
                )
            });
            if bindings.is_empty() {
                continue;
            }
            let mut rows = settings_group(theme).overflow_hidden();
            for (row_index, (_, binding)) in bindings.iter().enumerate() {
                let binding = *binding;
                let capture = self
                    .shortcut_capture
                    .as_ref()
                    .filter(|capture| capture.action == binding.action)
                    .map(|capture| ShortcutCaptureProjection {
                        field: capture.field,
                        focus: capture.focus.clone(),
                        strokes: capture.strokes.clone(),
                        recording: capture.recording,
                        error: capture.error.clone(),
                    });
                let field = ShortcutBindingField::from_editor_platform(platform);
                let default_binding = defaults
                    .iter()
                    .find(|candidate| candidate.action == binding.action);
                let customized = default_binding
                    .is_some_and(|default| binding_is_customized(binding, default, platform));
                let mut issues = platform_issues
                    .iter()
                    .filter(|issue| issue.actions.iter().any(|action| action == &binding.action))
                    .map(|issue| issue.message.clone())
                    .collect::<Vec<_>>();
                if let Some(message) =
                    self.shortcut_field_errors
                        .get(&format!("{}:{}", binding.action, field.key()))
                {
                    issues.push(message.clone());
                }
                let (label, description, display_scope) =
                    main_shortcut_presentation(&binding.action)
                        .map(|presentation| {
                            (
                                crate::locale::text(presentation.label_en),
                                if binding.description.is_empty() {
                                    crate::locale::text(presentation.description_en)
                                } else {
                                    binding.description.clone().into()
                                },
                                shortcut_display_scope(&binding.action, binding.scope),
                            )
                        })
                        .unwrap_or_else(|| {
                            (
                                binding.label.clone().into(),
                                binding.description.clone().into(),
                                binding.scope,
                            )
                        });
                rows = rows.child(shortcut_row(
                    ShortcutRowConfig {
                        binding,
                        label,
                        description,
                        scope: display_scope,
                        capture,
                        platform,
                        customized,
                        disabled,
                        divider: row_index > 0,
                        theme,
                        issues,
                    },
                    cx,
                ));
            }
            let group = settings_block()
                .id(format!("settings-shortcut-group-{}", scope_key(scope)))
                .gap(theme.metrics.gap)
                .child(settings_section_heading(
                    scope_heading(scope),
                    Some(count_badge(bindings.len(), theme).into_any_element()),
                    theme,
                ))
                .child(rows);
            body = body.child(group);
        }

        let footer_hint = if missing_shortcut_count > 0 {
            crate::locale::text(
                "Pick a platform, then use the pencil to record. Restore affects only that platform. New default shortcuts are already active at runtime; click \"Restore missing actions\" to write them into settings for viewing or customization.",
            )
        } else {
            crate::locale::text(
                "Pick a platform, then use the pencil to record. Restore affects only that platform.",
            )
        };
        body.child(
            settings_block().child(
                div()
                    .w_full()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt(theme.metrics.gap * 1.25)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(theme.metrics.gap)
                    .child(
                        div()
                            .flex_1()
                            .min_w(rems(12.))
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(footer_hint),
                    )
                    .when(missing_shortcut_count > 0, |footer| {
                        footer.child(
                            Button::new("settings-shortcut-restore-missing")
                                .compact()
                                .outline()
                                .icon(IconName::RotateCcw)
                                .label(crate::locale::text(
                                    "Restore missing actions",
                                ))
                                .tooltip(crate::locale::text(
                                    "New default shortcuts are already active at runtime; click to write missing actions into settings while keeping existing rows.",
                                ))
                                .accessibility_label(crate::locale::text(
                                    "Restore missing actions",
                                ))
                                .disabled(disabled)
                                .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                    panel.restore_missing_shortcuts(cx)
                                })),
                        )
                    }),
            ),
        )
        .child(settings_block().child(self.render_save_notice(theme)))
    }
}

struct NotificationNumberFieldConfig<'a> {
    id: &'static str,
    label: SharedString,
    help: SharedString,
    input: &'a Entity<InputState>,
    range: SharedString,
    error: Option<&'a str>,
    disabled: bool,
    theme: ThemeTokens,
}

fn notification_number_field(config: NotificationNumberFieldConfig<'_>) -> impl IntoElement {
    let NotificationNumberFieldConfig {
        id,
        label,
        help,
        input,
        range,
        error,
        disabled,
        theme,
    } = config;
    let error_text = error.map(str::to_owned);
    div()
        .id(id)
        .flex_1()
        .min_w(rems(13.))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(theme.text_xs)
                .font_weight(theme.settings_medium_font_weight())
                .text_color(theme.field_label)
                .child(label),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    super::render_settings::settings_input(input, theme)
                        .disabled(disabled)
                        .when(error_text.is_some(), |field| {
                            field.border_color(theme.error)
                        })
                        .w(rems(7.5)),
                )
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(crate::locale::text("sec")),
                )
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(range),
                ),
        )
        .child(
            div()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(help),
        )
        .when_some(error_text, |col, message| {
            col.child(
                div()
                    .id(format!("{id}-error"))
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(crate::locale::text(message)),
            )
        })
}

fn about_row(
    icon: IconName,
    label: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    status: Option<Div>,
    actions: Option<AnyElement>,
    divider: bool,
    theme: ThemeTokens,
) -> Div {
    let icon_size = theme.metrics.icon_size;
    let gap = theme.metrics.gap;
    div()
        .w_full()
        .min_w(px(0.))
        .when(divider, |row| row.border_t_1().border_color(theme.border))
        .px(theme.metrics.panel_padding)
        .py(gap * 1.25)
        .flex()
        .flex_wrap()
        .items_center()
        .gap(gap)
        .child(
            div()
                .flex_1()
                .min_w(relative(0.5))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(gap)
                        .child(
                            div()
                                .flex_shrink_0()
                                .child(Icon::new(icon).size(icon_size).text_color(theme.muted)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .min_w(px(0.))
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(theme.text_sm)
                                        .font_weight(theme.settings_medium_font_weight())
                                        .text_color(theme.foreground)
                                        .child(label.into()),
                                )
                                .children(status),
                        ),
                )
                .child(
                    div()
                        .ml(icon_size + gap)
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(detail.into()),
                ),
        )
        .children(
            actions.map(|actions| div().ml_auto().max_w_full().flex_shrink_0().child(actions)),
        )
}

fn platform_button(
    platform: KeyboardPlatform,
    selected: KeyboardPlatform,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<PreferencesPanel>,
) -> impl IntoElement {
    let mut button = Button::new(format!(
        "settings-shortcut-platform-{}",
        platform_key(platform)
    ))
    .compact()
    .label(platform_label(platform))
    .selected(platform == selected)
    .disabled(disabled);
    if platform == selected {
        button = button.custom(
            ButtonCustomVariant::new(cx)
                .color(super::render_settings::settings_choice_variant_fill(
                    theme.surface_selected(),
                ))
                .foreground(theme.settings_choice_foreground(true))
                .hover(theme.surface_selected())
                .active(theme.surface_selected()),
        );
    } else {
        button = button.custom(super::render_settings::settings_ghost_variant(theme, cx));
    }
    button.on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
        panel.cancel_shortcut_capture(cx);
        panel.shortcut_platform = platform;
        cx.notify();
    }))
}

struct ShortcutCaptureProjection {
    field: ShortcutBindingField,
    focus: FocusHandle,
    strokes: Vec<String>,
    recording: bool,
    error: Option<String>,
}

struct ShortcutControlConfig<'a> {
    action: &'a str,
    field: ShortcutBindingField,
    value: String,
    editable: bool,
    capture: Option<&'a ShortcutCaptureProjection>,
    theme: ThemeTokens,
}

fn shortcut_control(
    config: ShortcutControlConfig<'_>,
    cx: &mut Context<PreferencesPanel>,
) -> gpui_kit::AnyElement {
    let ShortcutControlConfig {
        action,
        field,
        value,
        editable,
        capture,
        theme,
    } = config;
    let suffix = format!("{action}-{}", field.key());
    let platform = field.editor_platform();
    if let Some(capture) = capture {
        let recorded = capture
            .strokes
            .iter()
            .map(|stroke| display_shortcut(stroke, platform))
            .collect::<Vec<_>>()
            .join(" ");
        let preview = if capture.recording {
            if recorded.is_empty() {
                crate::locale::text("Press a shortcut").to_string()
            } else {
                format!("{recorded} …")
            }
        } else {
            recorded
        };
        let mut control = div()
            .id(format!("shortcut-capture-{suffix}"))
            .track_focus(&capture.focus)
            .aria_label(crate::locale::text("Shortcut recording"))
            .w_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_1()
            .rounded(theme.radius_sm)
            .border_1()
            .border_color(theme.accent)
            .px_2()
            .py_1()
            .child(
                div()
                    .min_w(px(0.))
                    .text_size(theme.text_xs)
                    .font_family("monospace")
                    .child(preview),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(format!("shortcut-add-stroke-{suffix}"))
                            .compact()
                            .custom(super::render_settings::settings_ghost_variant(theme, cx))
                            .icon(IconName::Plus)
                            .tooltip(crate::locale::text("Add next stroke"))
                            .accessibility_label(crate::locale::text("Add next stroke"))
                            .disabled(capture.recording || capture.strokes.is_empty())
                            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                panel.add_shortcut_stroke(window, cx)
                            })),
                    )
                    .child(
                        Button::new(format!("shortcut-confirm-{suffix}"))
                            .compact()
                            .custom(super::render_settings::settings_ghost_variant(theme, cx))
                            .icon(IconName::Check)
                            .tooltip(crate::locale::text("Confirm shortcut"))
                            .accessibility_label(crate::locale::text("Confirm shortcut"))
                            .disabled(capture.recording || capture.strokes.is_empty())
                            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                panel.confirm_shortcut_capture(window, cx)
                            })),
                    )
                    .child(
                        Button::new(format!("shortcut-cancel-{suffix}"))
                            .compact()
                            .custom(super::render_settings::settings_ghost_variant(theme, cx))
                            .icon(IconName::X)
                            .tooltip(crate::locale::text("Cancel recording"))
                            .accessibility_label(crate::locale::text("Cancel recording"))
                            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                panel.finish_shortcut_capture(window, cx)
                            })),
                    ),
            );
        if let Some(error) = &capture.error {
            control = control.child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(crate::locale::text(error.clone())),
            );
        }
        return control.into_any_element();
    }

    let action_for_capture = action.to_owned();
    let unassigned = value.is_empty();
    let display_value = if unassigned {
        crate::locale::text("Unassigned").to_string()
    } else {
        display_shortcut(&value, platform)
    };
    let tooltip_value = display_value.clone();
    div()
        .id(format!("shortcut-value-{suffix}"))
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .id(format!("shortcut-value-text-{suffix}"))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tooltip_value.clone())
                        .build(window, cx)
                })
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .px_2()
                .py_1()
                .rounded(theme.control_radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.field_surface())
                .text_size(theme.text_xs)
                .text_color(if unassigned {
                    theme.muted
                } else {
                    theme.foreground
                })
                .font_family("monospace")
                .child(display_value),
        )
        .child(
            Button::new(format!("shortcut-record-{suffix}"))
                .compact()
                .custom(super::render_settings::settings_ghost_variant(theme, cx))
                .icon(IconName::Pencil)
                .tooltip(crate::locale::text("Record shortcut"))
                .accessibility_label(crate::locale::text("Record shortcut"))
                .disabled(!editable)
                .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                    panel.start_shortcut_capture(action_for_capture.clone(), field, window, cx);
                })),
        )
        .into_any_element()
}

pub(super) fn display_shortcut(binding: &str, platform: KeyboardPlatform) -> String {
    binding
        .split_whitespace()
        .map(|stroke| display_shortcut_stroke(stroke, platform))
        .collect::<Vec<_>>()
        .join(" ")
}

fn display_shortcut_stroke(stroke: &str, platform: KeyboardPlatform) -> String {
    let normalized = crate::keybindings::normalize_legacy_binding(stroke);
    let os = match platform {
        KeyboardPlatform::Windows => gpui_kit::OperatingSystem::Windows,
        KeyboardPlatform::Linux => gpui_kit::OperatingSystem::Linux,
        KeyboardPlatform::Mac => gpui_kit::OperatingSystem::Mac,
    };
    let Ok(keystroke) = Keystroke::parse_with_os(&normalized, os) else {
        return stroke.to_owned();
    };
    let modifiers = keystroke.modifiers;
    let mut parts = Vec::with_capacity(5);
    if modifiers.function {
        parts.push("Fn".to_owned());
    }
    if modifiers.control {
        parts.push("Ctrl".to_owned());
    }
    if modifiers.alt {
        parts.push(
            if platform == KeyboardPlatform::Mac {
                "Option"
            } else {
                "Alt"
            }
            .to_owned(),
        );
    }
    if modifiers.platform {
        parts.push(
            match platform {
                KeyboardPlatform::Mac => "Cmd",
                KeyboardPlatform::Windows => "Win",
                KeyboardPlatform::Linux => "Super",
            }
            .to_owned(),
        );
    }
    if modifiers.shift {
        parts.push("Shift".to_owned());
    }
    parts.push(display_shortcut_key(&keystroke.key));
    parts.join("+")
}

fn display_shortcut_key(key: &str) -> String {
    let key = key.to_ascii_lowercase();
    let named = match key.as_str() {
        "left" => Some("Left"),
        "right" => Some("Right"),
        "up" => Some("Up"),
        "down" => Some("Down"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "tab" => Some("Tab"),
        "enter" => Some("Enter"),
        "escape" | "esc" => Some("Esc"),
        "space" => Some("Space"),
        "backspace" => Some("Backspace"),
        "delete" => Some("Delete"),
        "insert" => Some("Insert"),
        _ => None,
    };
    if let Some(name) = named {
        return name.to_owned();
    }
    if key.len() == 1 {
        return key.to_ascii_uppercase();
    }
    if key
        .strip_prefix('f')
        .is_some_and(|digits| digits.chars().all(|digit| digit.is_ascii_digit()))
        && key.len() > 1
    {
        return key.to_ascii_uppercase();
    }
    key
}

struct ShortcutRowConfig<'a> {
    binding: &'a KeybindingPreference,
    label: SharedString,
    description: SharedString,
    scope: KeybindingScope,
    capture: Option<ShortcutCaptureProjection>,
    platform: KeyboardPlatform,
    customized: bool,
    disabled: bool,
    divider: bool,
    theme: ThemeTokens,
    issues: Vec<String>,
}

fn shortcut_row(
    config: ShortcutRowConfig<'_>,
    cx: &mut Context<PreferencesPanel>,
) -> impl IntoElement {
    let ShortcutRowConfig {
        binding,
        label,
        description,
        scope,
        capture,
        platform,
        customized,
        disabled,
        divider,
        theme,
        issues,
    } = config;
    let action = binding.action.clone();
    let editable = binding.editable
        && !disabled
        && crate::keybindings::KeybindingAction::from_id(&binding.action).is_some();
    let reset = Button::new(format!("shortcut-reset-{}", binding.action))
        .compact()
        .custom(super::render_settings::settings_ghost_variant(theme, cx))
        .icon(IconName::RotateCcw)
        .disabled(!editable || !customized)
        .tooltip(crate::locale::text("Restore default"))
        .accessibility_label(crate::locale::text("Restore default"))
        .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
            panel.finish_shortcut_capture(window, cx);
            panel.reset_shortcut(&action, platform, cx);
        }));
    let field = ShortcutBindingField::from_editor_platform(platform);
    let binding_control = shortcut_control(
        ShortcutControlConfig {
            action: &binding.action,
            field,
            value: binding_for_platform(binding, platform),
            editable,
            capture: capture.as_ref().filter(|capture| capture.field == field),
            theme,
        },
        cx,
    );
    let mut row = div()
        .id(format!("shortcut-row-{}", binding.action))
        .w_full()
        .min_w(px(0.))
        .when(divider, |row| row.border_t_1().border_color(theme.border))
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap * 1.25)
        .flex()
        .flex_wrap()
        .items_start()
        .gap(theme.metrics.gap)
        .child(
            div()
                .flex_1()
                .min_w(rems(14.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(theme.text_sm)
                        .font_weight(theme.settings_medium_font_weight())
                        .text_color(theme.foreground)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(description),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(shortcut_metadata_badge(scope_label(scope), false, theme))
                        .child(shortcut_metadata_badge(binding.action.clone(), true, theme)),
                )
                .children(issues.into_iter().map(|message| {
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.error)
                        .child(crate::locale::text(message))
                })),
        )
        .child(
            div()
                .w(rems(13.))
                .max_w(rems(20.))
                .min_w(rems(10.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .font_weight(theme.settings_medium_font_weight())
                        .text_color(theme.muted)
                        .child(platform_label(platform)),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w(px(0.)).child(binding_control))
                        .child(reset),
                ),
        );
    if !binding.editable {
        row = row.text_color(theme.muted);
    }
    row
}

pub(super) fn display_repository_url(url: &str) -> String {
    url.strip_suffix(".git").unwrap_or(url).to_owned()
}

fn scope_label(scope: KeybindingScope) -> SharedString {
    crate::locale::text(match scope {
        KeybindingScope::Global => "Global",
        KeybindingScope::Terminal => "Terminal",
        KeybindingScope::Workspace => "Workspace",
    })
}

/// Section title remains separate from its count badge as in main's grouped list.
fn scope_heading(scope: KeybindingScope) -> SharedString {
    crate::locale::text(match scope {
        KeybindingScope::Global => "Global shortcuts",
        KeybindingScope::Terminal => "Terminal shortcuts",
        KeybindingScope::Workspace => "Workspace shortcuts",
    })
}

fn count_badge(count: usize, theme: ThemeTokens) -> impl IntoElement {
    div()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .text_size(theme.text_xs)
        .text_color(theme.muted)
        .child(crate::locale::text(format!("{count} items")))
}

fn shortcut_metadata_badge(
    label: impl Into<SharedString>,
    monospace: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    let mut badge = div()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted_surface())
        .text_size(theme.text_xs)
        .text_color(theme.muted);
    if monospace {
        badge = badge.font_family("monospace");
    }
    badge.child(label.into())
}

/// Group IDs remain stable across localization for tests, disclosure search, and UI identities.
fn scope_key(scope: KeybindingScope) -> &'static str {
    match scope {
        KeybindingScope::Global => "global",
        KeybindingScope::Terminal => "terminal",
        KeybindingScope::Workspace => "workspace",
    }
}

fn platform_key(platform: KeyboardPlatform) -> &'static str {
    match platform {
        KeyboardPlatform::Windows => "windows",
        KeyboardPlatform::Mac => "macos",
        KeyboardPlatform::Linux => "linux",
    }
}

fn platform_label(platform: KeyboardPlatform) -> SharedString {
    match platform {
        KeyboardPlatform::Windows => crate::locale::text("Windows"),
        KeyboardPlatform::Mac => crate::locale::text("macOS"),
        KeyboardPlatform::Linux => crate::locale::text("Linux"),
    }
}
