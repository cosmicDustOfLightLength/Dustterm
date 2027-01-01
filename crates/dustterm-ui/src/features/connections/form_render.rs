//! Draws the form that creates and edits hosts.

use gpui_kit::{
    ClickEvent, Context, IntoElement, Window,
    assets::IconName as AssetIconName,
    component::{
        Disableable, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, InputContentType, Textarea},
        menu::{DropdownMenu as _, PopupMenuItem},
        popover::Popover,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement as _,
        select::Select,
        spinner::Spinner,
        switch::Switch,
    },
    div,
    prelude::*,
    px, rems,
};
use dustterm_application::connections::{
    management::HostAuthenticationMode,
    reachability::{AliveCheck, AliveCheckMethod},
};
use dustterm_domain::connections::{RemoteProtocol, SshHostKeyPolicy};

use crate::theme::ThemeTokens;
use gpui_kit::base::{FocusTrapElement as _, Selectable, TestTextExt as _};

use super::host_icon_select::HostIconSelect;
use super::{
    form::{HostEditor, HostEditorField, HostEditorSection, PrivateKeyInputMode},
    form_layout::{
        EditorField, EditorFieldScope, FORM_FIELD_LABEL_WIDTH_REM, compact_editor,
        form_field_row_max_width_rems,
    },
    host_icons::{editor_protocol_icon_name, local_host_icon_name},
    local_hosts::{LocalHostEditorMode, LocalHostEditorSection},
    panel::{ConnectionsEditorKind, ConnectionsPanel, HostFilePickerTarget},
};


const ENDPOINT_PORT_LABEL_RESERVE_PX: f32 = 92.0;
const FORM_FIELD_GAP_PX: f32 = 12.0;
const ENDPOINT_PORT_INPUT_MIN_WIDTH_PX: f32 = 80.0;
const NETWORK_FIELD_LABEL_WIDTH_PX: f32 = FORM_FIELD_LABEL_WIDTH_REM * 16.0;
const NETWORK_FIELD_CONTROL_MAX_WIDTH_PX: f32 = 192.0;
const EDITOR_ACTION_WIDTH_REM: f32 = 10.75;

fn editor_action_button(button: Button, theme: ThemeTokens) -> Button {
    button
        .compact()
        .w(rems(EDITOR_ACTION_WIDTH_REM))
        .h(theme.metrics.control_height)
        .flex_shrink_0()
}

fn editor_icon_button(id: impl Into<gpui_kit::ElementId>, theme: ThemeTokens) -> Button {
    Button::new(id)
        .compact()
        .size(theme.metrics.control_height)
        .outline()
}

fn editor_navigation_content(
    icon: AssetIconName,
    label: gpui_kit::SharedString,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .child(Icon::new(icon).size(theme.metrics.icon_size))
        .child(div().min_w_0().text_ellipsis().child(label))
}

fn editor_section_picker(
    id: &'static str,
    icon: AssetIconName,
    label: gpui_kit::SharedString,
    disabled: bool,
    theme: ThemeTokens,
) -> Button {
    Button::new(id)
        .debug_selector(move || id.to_owned())
        .w_full()
        .outline()
        .dropdown_caret(true)
        .accessibility_label(label.clone())
        .child(editor_navigation_content(icon, label, theme))
        .disabled(disabled)
}

pub(super) fn endpoint_port_column_min_width_px() -> f32 {
    ENDPOINT_PORT_LABEL_RESERVE_PX + FORM_FIELD_GAP_PX + ENDPOINT_PORT_INPUT_MIN_WIDTH_PX
}

pub(super) fn network_field_widths_px() -> (f32, f32) {
    (
        NETWORK_FIELD_LABEL_WIDTH_PX,
        NETWORK_FIELD_CONTROL_MAX_WIDTH_PX,
    )
}

pub(super) fn render_editor(
    panel: &mut ConnectionsPanel,
    theme: ThemeTokens,
    window: &Window,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let short = window.viewport_size().height < window.rem_size() * 30.0;
    let compact = compact_editor(window) || short;
    match panel.active_editor_kind {
        Some(ConnectionsEditorKind::Local) => {
            if panel.local_hosts.editor.is_some() {
                render_local_host_editor(panel, theme, compact, short, cx)
            } else if panel.local_hosts.editor_load_intent.is_some() {
                render_local_host_editor_load(panel, theme, compact, short, cx)
            } else if panel.editor.is_some() {
                render_remote_host_editor(panel, theme, compact, short, cx).into_any_element()
            } else {
                div().into_any_element()
            }
        }
        Some(ConnectionsEditorKind::Remote) => {
            if panel.editor.is_some() {
                render_remote_host_editor(panel, theme, compact, short, cx).into_any_element()
            } else if panel.local_hosts.editor.is_some() {
                render_local_host_editor(panel, theme, compact, short, cx)
            } else if panel.local_hosts.editor_load_intent.is_some() {
                render_local_host_editor_load(panel, theme, compact, short, cx)
            } else {
                div().into_any_element()
            }
        }
        None => {
            if panel.editor.is_some() {
                render_remote_host_editor(panel, theme, compact, short, cx).into_any_element()
            } else if panel.local_hosts.editor.is_some() {
                render_local_host_editor(panel, theme, compact, short, cx)
            } else if panel.local_hosts.editor_load_intent.is_some() {
                render_local_host_editor_load(panel, theme, compact, short, cx)
            } else {
                div().into_any_element()
            }
        }
    }
}

fn editor_scroll_viewport(
    page: impl IntoElement,
    scroll: &gpui_kit::ScrollHandle,
) -> impl IntoElement {
    div()
        .relative()
        .flex()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(page)
        .vertical_scrollbar(scroll)
}

fn render_remote_host_editor(
    panel: &mut ConnectionsPanel,
    theme: ThemeTokens,
    compact: bool,
    short: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let Some(editor) = panel.editor.as_ref() else {
        return div().into_any_element();
    };
    let readonly =
        panel.recovery.mode == dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery;
    let saving = panel.saving;
    let reloading = panel.conflicted_host_editor_reload_in_progress();
    let disabled = panel.host_editor_fields_disabled();
    let is_new = editor.original.is_none();
    let protocol = editor.protocol;
    let active_section = editor.section;
    let validation_summary = editor
        .validation_issue
        .as_ref()
        .filter(|issue| {
            issue.section != HostEditorSection::Properties && issue.section != active_section
        })
        .map(|issue| issue.message.clone());
    let footer_message = panel.status.clone().or(validation_summary);
    let show_probe_status = footer_message.is_none();
    let mut editor_content = div()
        .id("connections-remote-editor-content")
        .w_full()
        .h_full()
        .flex()
        .flex_1()
        .items_stretch()
        .when(compact, |content| content.flex_col())
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .child(render_editor_navigation(
            editor,
            active_section,
            disabled,
            theme,
            compact,
            cx,
        ));
    let mut page = div()
        .id("connections-remote-editor-page")
        .debug_selector(|| "connections-editor-viewport".into())
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_y_scroll()
        .track_scroll(&editor.scroll_handle)
        .flex()
        .flex_col()
        .gap_3();
    page = page.p_5();
    page = page.child(render_editor_section(
        panel,
        editor,
        active_section,
        disabled,
        theme,
        compact,
        cx,
    ));
    if let Some(readback) = render_host_save_readback_summary(panel, theme) {
        page = page.child(readback);
    }
    editor_content = editor_content.child(editor_scroll_viewport(page, &editor.scroll_handle));
    let content = div()
        .id("connections-editor-section-scroll")
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .flex()
        .justify_center()
        .items_stretch()
        .child(editor_content);

    let footer = crate::ui_surface::dialog_actions(theme)
        .w_full()
        .min_h(theme.metrics.toolbar_height)
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap / 2.)
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.panel)
        .child(
            div()
                .id("connections-editor-status-lane")
                .debug_selector(|| "connections-editor-status-lane".to_owned())
                .flex_1()
                .min_w(px(0.))
                .h(theme.metrics.control_height)
                .flex()
                .items_center()
                .children(render_editor_message_lane(
                    footer_message,
                    panel
                        .editor
                        .as_ref()
                        .is_some_and(|editor| editor.validation_issue.is_some()),
                    theme,
                ))
                .children(
                    show_probe_status
                        .then(|| render_probe_status(panel, theme))
                        .flatten(),
                ),
        )
        .child(
            editor_action_button(
                editor_cancel_button("connections-editor-footer-cancel", saving || reloading, cx),
                theme,
            )
            .outline()
            .label(crate::locale::text("Cancel")),
        )
        .when(panel.save_outcome_unknown, |footer| {
            footer
                .child(
                    Button::new("connections-editor-review-unknown-save")
                        .compact()
                        .icon(IconName::RefreshCw)
                        .label(if panel.unknown_host_save_review_in_progress() {
                            crate::locale::text("Reading back…")
                        } else {
                            crate::locale::text("Read back")
                        })
                        .disabled(saving || panel.unknown_host_save_review_in_progress())
                        .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                            panel.review_unknown_host_save(window, cx);
                        })),
                )
                .when(panel.unknown_host_save_readback_available(), |footer| {
                    footer.child(
                        Button::new("connections-editor-use-save-readback")
                            .compact()
                            .icon(IconName::Check)
                            .label(crate::locale::text("Use stored configuration"))
                            .disabled(saving || panel.unknown_host_save_review_in_progress())
                            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                panel.use_host_save_readback(window, cx);
                            })),
                    )
                })
        })
        .children(render_conflict_reload_action(panel, cx))
        .children(render_probe_action(
            panel,
            saving || reloading,
            readonly,
            theme,
            cx,
        ))
        .child(
            editor_action_button(Button::new("connections-editor-save"), theme)
                .debug_selector(|| "connections-editor-save".to_owned())
                .icon(AssetIconName::Save)
                .label(if saving {
                    crate::locale::text("Saving…")
                } else if panel.save_outcome_unknown {
                    crate::locale::text("Verify save result")
                } else if panel.is_sftp_host_creation_flow() {
                    crate::locale::text("Save and continue")
                } else {
                    crate::locale::text("Save")
                })
                .disabled(
                    readonly
                        || saving
                        || reloading
                        || panel.probe_running
                        || panel.save_outcome_unknown,
                )
                .when(
                    !readonly
                        && !saving
                        && !reloading
                        && !panel.probe_running
                        && !panel.save_outcome_unknown,
                    Button::primary,
                )
                .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                    panel.save_editor(window, cx);
                })),
        );

    let form = div()
        .id("connections-host-editor")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme.background)
        .text_color(theme.foreground)
        .child(editor_header(
            if is_new {
                crate::locale::text("New host")
            } else {
                crate::locale::text("Edit host")
            },
            saving || reloading,
            theme,
            short,
            cx,
        ))
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px_5()
                .py_1()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(theme.border)
                .child(protocol_picker(
                    panel,
                    Some(protocol),
                    disabled,
                    theme,
                    short,
                    cx,
                )),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .child(content),
        )
        .child(footer)
        .relative();
    if panel.pending_editor_discard {
        form.child(render_discard_confirmation(panel, theme, cx))
            .into_any_element()
    } else {
        form.into_any_element()
    }
}

fn render_local_host_editor(
    panel: &mut ConnectionsPanel,
    theme: ThemeTokens,
    compact: bool,
    short: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> gpui_kit::AnyElement {
    let Some(editor) = panel.local_hosts.editor.as_ref() else {
        return render_local_host_editor_load(panel, theme, compact, short, cx);
    };
    let field_scope = EditorFieldScope::new(
        editor.scroll_handle.clone(),
        format!("local-{:?}-{:?}", editor.name.entity_id(), editor.section),
    );
    let readonly =
        panel.recovery.mode == dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery;
    let saving = panel.local_hosts.saving;
    let reloading = panel.conflicted_host_editor_reload_in_progress();
    let disabled = readonly || saving || reloading || panel.local_hosts.save_outcome_unknown;
    let can_save = !disabled
        && !panel.local_hosts.mutation_blocked()
        && panel.local_hosts.default_target_request.is_none();
    let title = match editor.mode {
        LocalHostEditorMode::Edit => crate::locale::text("Edit host"),
        LocalHostEditorMode::Create | LocalHostEditorMode::Duplicate => {
            crate::locale::text("New host")
        }
    };
    let mut page = div()
        .id("connections-local-editor-page")
        .debug_selector(|| "connections-local-editor-viewport".to_owned())
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .track_scroll(&editor.scroll_handle)
        .overflow_y_scroll()
        .p_5()
        .flex()
        .flex_col()
        .gap_3()
        .when(!compact, |page| {
            page.child(editor_section_heading(
                local_section_label(editor.section),
                theme,
            ))
        });
    let local_status = if panel.local_hosts.save_outcome_unknown {
        None
    } else if editor.external_conflict {
        Some(crate::locale::text(
            "This local host changed externally. Your draft is preserved; read it back and review before saving.",
        ).to_string())
    } else {
        panel
            .local_hosts
            .status
            .clone()
            .or_else(|| panel.status.clone())
            .or_else(|| editor.validation_issue.clone())
    };
    if panel.local_hosts.save_outcome_unknown {
        page = page.child(render_local_host_unknown_recovery(
            panel,
            &editor.profile_id,
            &field_scope,
            theme,
            cx,
        ));
    }
    let mut properties = div()
        .id("connections-local-editor-properties")
        .track_focus(&panel.editor_fields_focus)
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_3();
    if editor.section == LocalHostEditorSection::Properties {
        properties = properties
            .child(input_field(
                crate::locale::text("Name"),
                Input::new(&editor.name).disabled(disabled).w_full(),
                theme,
                &field_scope,
            ))
            .child(group_field(
                Select::new(&editor.group_select)
                    .w_full()
                    .h(theme.metrics.control_height)
                    .disabled(disabled)
                    .accessibility_label(crate::locale::text("Host group")),
                theme,
                disabled,
                &field_scope,
                cx,
            ))
            .child(icon_field(&editor.icon_select, disabled, theme, &field_scope))
            .child(field(
                "Profile",
                local_profile_picker(panel, disabled, theme, cx),
                theme,
                &field_scope,
            ))
            .child(path_field(
                crate::locale::text("Executable"),
                Input::new(&editor.shell).disabled(disabled).w_full(),
                HostFilePickerTarget::LocalShell,
                disabled,
                theme,
                &field_scope,
                cx,
            ))
            .child(render_local_shell_picker(
                panel,
                editor.shell.read(cx).value().to_string(),
                editor.args.read(cx).value().to_string(),
                &field_scope,
                disabled,
                theme,
                cx,
            ))
            .child(path_field(
                crate::locale::text("Working directory"),
                Input::new(&editor.cwd).disabled(disabled).w_full(),
                HostFilePickerTarget::LocalWorkingDirectory,
                disabled,
                theme,
                &field_scope,
                cx,
            ));
    } else {
        properties = properties
            .child(multiline_field(
                crate::locale::text("Arguments"),
                Textarea::new(&editor.args)
                    .h(rems(7.0))
                    .disabled(disabled)
                    .w_full(),
                theme,
                &field_scope,
            ))
            .child(multiline_field(
                crate::locale::text("Environment"),
                Textarea::new(&editor.env)
                    .h(rems(9.0))
                    .disabled(disabled)
                    .w_full(),
                theme,
                &field_scope,
            ))
            .child(authentication_note(
                crate::locale::text(
                    "Quote empty or multiline items; double quotes inside an item.",
                ),
                theme,
            ));
    }
    page = page.child(properties);

    let mut editor_content = div()
        .id("connections-local-editor-content")
        .w_full()
        .h_full()
        .flex()
        .flex_1()
        .items_stretch()
        .when(compact, |content| content.flex_col())
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .child(local_host_editor_navigation(
            editor.section,
            disabled,
            theme,
            compact,
            cx,
        ));
    editor_content = editor_content.child(editor_scroll_viewport(page, &editor.scroll_handle));
    let content = div()
        .id("connections-local-editor-scroll")
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .flex()
        .justify_center()
        .items_stretch()
        .child(editor_content);
    let footer = crate::ui_surface::dialog_actions(theme)
        .w_full()
        .min_h(theme.metrics.toolbar_height)
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap / 2.)
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.panel)
        .child(
            div()
                .id("connections-local-editor-status-lane")
                .debug_selector(|| "connections-local-editor-status-lane".to_owned())
                .flex_1()
                .min_w(px(0.))
                .h(theme.metrics.control_height)
                .flex()
                .items_center()
                .children(render_editor_message_lane(
                    local_status,
                    editor.validation_issue.is_some() || editor.external_conflict,
                    theme,
                )),
        )
        .child(
            editor_action_button(
                editor_cancel_button("connections-local-editor-cancel", saving || reloading, cx),
                theme,
            )
            .outline()
            .label(crate::locale::text("Cancel")),
        )
        .children(render_conflict_reload_action(panel, cx))
        .child(
            editor_action_button(Button::new("connections-local-editor-save"), theme)
                .debug_selector(|| "connections-local-editor-save".to_owned())
                .icon(AssetIconName::Save)
                .label(if saving {
                    crate::locale::text("Saving…")
                } else if panel.local_hosts.save_outcome_unknown {
                    crate::locale::text("Verify save result")
                } else {
                    crate::locale::text("Save")
                })
                .disabled(!can_save)
                .when(can_save, Button::primary)
                .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                    panel.save_local_host(window, cx);
                })),
        );
    let form = div()
        .id("connections-local-host-editor")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme.background)
        .text_color(theme.foreground)
        .child(editor_header(title, saving || reloading, theme, short, cx))
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px_5()
                .py_1()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(theme.border)
                .child(protocol_picker(panel, None, disabled, theme, short, cx)),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .child(content),
        )
        .child(footer)
        .relative();
    if panel.pending_editor_discard {
        form.child(render_discard_confirmation(panel, theme, cx))
            .into_any_element()
    } else {
        form.into_any_element()
    }
}

fn render_local_shell_picker(
    panel: &ConnectionsPanel,
    current_program: String,
    current_args: String,
    field_scope: &EditorFieldScope,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let candidates = panel.local_hosts.shell_candidates.clone();
    let loading = panel.local_hosts.shell_discovery_loading;
    let error = panel.local_hosts.shell_discovery_error.clone();
    let owner = cx.entity().clone();
    let candidate_options = candidates
        .iter()
        .map(|candidate| {
            (
                candidate.id().to_owned(),
                candidate.display_name().to_owned(),
                super::local_hosts::local_shell_candidate_matches(
                    candidate,
                    &current_program,
                    &current_args,
                ),
            )
        })
        .collect::<Vec<_>>();
    let selected_name = candidates
        .iter()
        .find(|candidate| {
            super::local_hosts::local_shell_candidate_matches(
                candidate,
                &current_program,
                &current_args,
            )
        })
        .map(|candidate| candidate.display_name().to_owned());
    let current_label = selected_name
        .map(gpui_kit::SharedString::from)
        .unwrap_or_else(|| crate::locale::text("Select detected shell"));
    let state_text = if let Some(error) = error {
        crate::locale::text(format!("Shell scan failed: {error}"))
    } else if panel.local_hosts.shell_discovery_loaded && candidates.is_empty() && !loading {
        crate::locale::text("No shells found; enter a program path manually.")
    } else {
        crate::locale::text("")
    };
    let state_color = if panel.local_hosts.shell_discovery_error.is_some() {
        theme.error
    } else {
        theme.muted
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(field(
            crate::locale::text("Detected shells"),
            div()
                .w_full()
                .flex()
                .min_w(px(0.))
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        Button::new("connections-local-shell-candidates")
                            .debug_selector(|| "connections-local-shell-candidates".to_owned())
                            .w_full()
                            .h(theme.metrics.control_height)
                            .compact()
                            .outline()
                            .dropdown_caret(true)
                            .label(current_label)
                            .disabled(disabled || candidates.is_empty())
                            .dropdown_menu(move |mut menu, _, _| {
                                for (id, label, selected) in &candidate_options {
                                    let id = id.clone();
                                    let label = label.clone();
                                    let owner = owner.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(label).checked(*selected).on_click(
                                            move |_, window, app| {
                                                owner.update(app, |panel, cx| {
                                                    panel.select_local_shell_candidate(
                                                        &id, window, cx,
                                                    );
                                                });
                                            },
                                        ),
                                    );
                                }
                                if candidates.is_empty() {
                                    menu = menu.item(
                                        PopupMenuItem::new(crate::locale::text("No candidates"))
                                            .disabled(true),
                                    );
                                }
                                menu
                            }),
                    ),
                )
                .child(
                    editor_icon_button("connections-local-shell-refresh", theme)
                        .debug_selector(|| "connections-local-shell-refresh".to_owned())
                        .icon(if loading {
                            IconName::LoaderCircle
                        } else {
                            IconName::RefreshCw
                        })
                        .accessibility_label(if loading {
                            crate::locale::text("Cancel shell scan")
                        } else {
                            crate::locale::text("Rescan shells")
                        })
                        .tooltip(if loading {
                            crate::locale::text("Cancel scan")
                        } else {
                            crate::locale::text("Rescan")
                        })
                        .disabled(disabled)
                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                            if panel.local_hosts.shell_discovery_loading {
                                panel.cancel_local_shell_discovery();
                                cx.notify();
                            } else {
                                panel.refresh_local_shell_candidates(cx);
                            }
                        })),
                ),
            theme,
            field_scope,
        ))
        .when(!state_text.is_empty(), |content| {
            content.child(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(state_color)
                    .child(state_text),
            )
        })
}

fn render_local_host_unknown_recovery(
    panel: &ConnectionsPanel,
    profile_id: &str,
    scope: &EditorFieldScope,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> gpui_kit::AnyElement {
    let in_flight = panel.local_hosts.readback_in_progress
        || panel.local_hosts.saving
        || panel.local_hosts.delete_checking;
    let readback = panel
        .local_hosts
        .unknown_readback
        .as_ref()
        .filter(|snapshot| snapshot.profile.id == profile_id)
        .map(|snapshot| snapshot.profile.name.clone());
    let missing = panel.local_hosts.unknown_target_missing;
    let message: gpui_kit::SharedString = if in_flight {
        crate::locale::text(
            "Reading the current local host state; the save outcome is still unresolved.",
        )
    } else if let Some(name) = readback.as_ref() {
        crate::locale::text(format!(
            "The target host “{name}” was read back. This is not proof the previous save succeeded; choose the current version or keep the draft for a fresh compare."
        ))
    } else if missing {
        crate::locale::text(
            "The target was not found in the readback list. The outcome remains unknown; you may explicitly keep the draft for a separate save, but the original request will not be replayed.",
        )
    } else {
        let readback_status = panel.local_hosts.status.clone();
        readback_status.map_or_else(
            || {
                crate::locale::text(
                    "The save outcome is still unknown. Read back the current host state before deciding what to do with the draft.",
                )
            },
            |status| {
                crate::locale::text(
                    format!("The save outcome remains unknown; readback is not confirmed: {status}"),
                )
            },
        )
    };

    let mut recovery = div()
        .id("connections-local-save-recovery")
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(status_strip(message.to_string(), theme, true));
    let mut actions = div().w_full().flex().flex_wrap().items_center().gap_2();
    if readback.is_some() {
        actions = actions
            .child(
                scope.wrap(
                    "unknown-use-readback",
                    Button::new("connections-local-use-save-readback")
                        .compact()
                        .icon(IconName::Check)
                        .label(crate::locale::text("Use current version"))
                        .disabled(in_flight)
                        .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                            panel.use_local_host_readback(window, cx);
                        })),
                ),
            )
            .child(
                scope.wrap(
                    "unknown-keep-save-draft",
                    Button::new("connections-local-keep-save-draft")
                        .compact()
                        .icon(gpui_kit::assets::IconName::Pencil)
                        .label(crate::locale::text("Keep draft and continue"))
                        .disabled(
                            in_flight
                                || panel.recovery.mode
                                    == dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery,
                        )
                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                            panel.continue_local_host_with_draft(cx);
                        })),
                ),
            );
        recovery = recovery.child(actions);
    } else if missing {
        actions = actions.child(
            scope.wrap(
                "unknown-keep-missing-save-draft",
                Button::new("connections-local-keep-missing-save-draft")
                    .compact()
                    .icon(gpui_kit::assets::IconName::Pencil)
                    .label(crate::locale::text(
                        "Keep draft for a fresh save",
                    ))
                    .disabled(
                        in_flight
                            || panel.recovery.mode
                                == dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery,
                    )
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                        panel.continue_local_host_with_draft(cx);
                    })),
            ),
        );
        recovery = recovery.child(actions);
    } else {
        actions = actions.child(
            scope.wrap(
                "unknown-review-save-result",
                Button::new("connections-local-review-save-result")
                    .compact()
                    .icon(IconName::RefreshCw)
                    .label(if in_flight {
                        crate::locale::text("Checking…")
                    } else {
                        crate::locale::text("Refresh and verify")
                    })
                    .disabled(in_flight)
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                        panel.review_local_host_unknown(cx);
                    })),
            ),
        );
        recovery = recovery.child(actions);
    }
    recovery.into_any_element()
}

fn render_local_host_editor_load(
    panel: &mut ConnectionsPanel,
    theme: ThemeTokens,
    compact: bool,
    short: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> gpui_kit::AnyElement {
    let Some(intent) = panel.local_hosts.editor_load_intent.as_ref() else {
        return div().into_any_element();
    };
    let pending = panel.local_hosts.editor_load_pending;
    let disabled = pending || panel.local_hosts.save_outcome_unknown;
    let title = if intent.mode == LocalHostEditorMode::Edit {
        crate::locale::text("Edit host")
    } else {
        crate::locale::text("New host")
    };
    let message = if pending {
        crate::locale::text("Loading host configuration…").to_string()
    } else {
        panel
            .local_hosts
            .editor_load_error
            .clone()
            .unwrap_or_else(|| {
                crate::locale::text(
                    "The host configuration could not be loaded; no action was applied.",
                )
                .to_string()
            })
    };
    let mut page = div()
        .id("connections-local-editor-load-page")
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_y_scrollbar()
        .p_5()
        .flex()
        .flex_col()
        .gap_3()
        .child(status_strip(message, theme, !pending));
    if !pending {
        page = page.child(
            Button::new("connections-local-editor-retry-load")
                .compact()
                .icon(IconName::RefreshCw)
                .label(crate::locale::text("Retry loading"))
                .disabled(disabled)
                .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                    panel.retry_local_host_editor_load(window, cx);
                })),
        );
    }
    let content = div()
        .id("connections-local-editor-load-content")
        .w_full()
        .h_full()
        .flex()
        .flex_1()
        .items_stretch()
        .when(compact, |content| content.flex_col())
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .child(local_host_editor_navigation(
            LocalHostEditorSection::Properties,
            true,
            theme,
            compact,
            cx,
        ))
        .child(page);
    let footer = crate::ui_surface::dialog_actions(theme)
        .w_full()
        .min_h(theme.metrics.toolbar_height)
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap / 2.)
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.panel)
        .child(
            editor_cancel_button("connections-local-editor-load-cancel", false, cx)
                .w(rems(10.0))
                .h(theme.metrics.control_height)
                .label(crate::locale::text("Cancel")),
        );
    div()
        .id("connections-local-editor-load")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme.background)
        .text_color(theme.foreground)
        .child(editor_header(title, false, theme, short, cx))
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px_5()
                .py_1()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(theme.border)
                .child(protocol_picker(panel, None, disabled, theme, short, cx)),
        )
        .child(content)
        .child(footer)
        .into_any_element()
}

fn local_host_editor_navigation(
    selected: LocalHostEditorSection,
    disabled: bool,
    theme: ThemeTokens,
    compact: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> gpui_kit::AnyElement {
    let sections = [
        LocalHostEditorSection::Properties,
        LocalHostEditorSection::Terminal,
    ];
    if compact {
        let panel_entity = cx.entity().clone();
        return div()
            .debug_selector(|| "connections-editor-section-heading".to_owned())
            .px_4()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                editor_section_picker(
                    "connections-local-editor-section-picker",
                    local_section_icon(selected),
                    local_section_label(selected),
                    disabled,
                    theme,
                )
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = crate::ui_popup::dropdown_menu(menu);
                    for section in sections {
                        let panel_entity = panel_entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new(local_section_label(section))
                                .icon(local_section_icon(section))
                                .checked(section == selected)
                                .on_click(move |_, window, app| {
                                    panel_entity.update(app, |panel, cx| {
                                        panel.select_local_host_section(section, window, cx)
                                    });
                                }),
                        );
                    }
                    menu
                }),
            )
            .into_any_element();
    }
    div()
        .id("connections-local-editor-navigation")
        .w(rems(10.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .border_r_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .children(sections.into_iter().map(|section| {
            let label = local_section_label(section);
            Button::new(format!("connections-local-editor-section-{section:?}"))
                .debug_selector(move || format!("connections-local-editor-section-{section:?}"))
                .w_full()
                .h(rems(2.5))
                .compact()
                .accessibility_label(label.clone())
                .child(editor_navigation_content(
                    local_section_icon(section),
                    label,
                    theme,
                ))
                .disabled(disabled)
                .ghost()
                .when(section == selected, |button| {
                    button
                        .secondary()
                        .selected(true)
                        .bg(theme.selected)
                        .text_color(theme.selected_foreground)
                })
                .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                    panel.select_local_host_section(section, window, cx)
                }))
        }))
        .into_any_element()
}

fn local_section_label(section: LocalHostEditorSection) -> gpui_kit::SharedString {
    match section {
        LocalHostEditorSection::Properties => crate::locale::text("General"),
        LocalHostEditorSection::Terminal => crate::locale::text("Terminal"),
    }
}

fn local_section_icon(section: LocalHostEditorSection) -> AssetIconName {
    match section {
        LocalHostEditorSection::Properties => AssetIconName::Settings2,
        LocalHostEditorSection::Terminal => local_host_icon_name(),
    }
}

fn group_field(
    select: impl IntoElement,
    theme: ThemeTokens,
    disabled: bool,
    scope: &EditorFieldScope,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    field(
        crate::locale::text("Group"),
        div()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(select))
            .child(
                editor_icon_button("connections-editor-create-group", theme)
                    .debug_selector(|| "connections-editor-create-group".to_owned())
                    .icon(IconName::Plus)
                    .tooltip(crate::locale::text("New group…"))
                    .accessibility_label(crate::locale::text("New group"))
                    .disabled(disabled)
                    .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                        panel.begin_create_group_for_editor(window, cx);
                    })),
            ),
        theme,
        scope,
    )
}

fn icon_field(
    select: &gpui_kit::Entity<HostIconSelect>,
    disabled: bool,
    theme: ThemeTokens,
    scope: &EditorFieldScope,
) -> impl IntoElement {
    let label = crate::locale::text("Icon");
    field(
        label.clone(),
        Select::new(select)
            .w_full()
            .h(theme.metrics.control_height)
            .disabled(disabled)
            .accessibility_label(label)
            .search_placeholder(crate::locale::text("Search, for example router, ssh or phone"))
            .placeholder(crate::locale::text("Default for the connection type")),
        theme,
        scope,
    )
}

fn path_field(
    label: impl Into<gpui_kit::SharedString>,
    input: Input,
    target: HostFilePickerTarget,
    disabled: bool,
    theme: ThemeTokens,
    scope: &EditorFieldScope,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    field(
        label,
        div()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(input.h(theme.metrics.control_height)),
            )
            .child(
                editor_icon_button(format!("host-path-picker-{target:?}"), theme)
                    .icon(IconName::FolderOpen)
                    .tooltip(crate::locale::text("Choose path…"))
                    .accessibility_label(crate::locale::text("Choose path"))
                    .disabled(disabled)
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel.request_host_file_picker(target, cx);
                    })),
            ),
        theme,
        scope,
    )
}

fn local_profile_picker(
    panel: &ConnectionsPanel,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let profiles = panel
        .local_hosts
        .templates
        .iter()
        .map(|row| (row.profile.id.clone(), row.profile.name.clone()))
        .collect::<Vec<_>>();
    let selected_profile = panel.selected_local_profile_id(cx);
    let selected_label = profiles
        .iter()
        .find(|(id, _)| Some(id.as_str()) == selected_profile.as_deref())
        .map(|(_, name)| gpui_kit::SharedString::from(name.clone()))
        .unwrap_or_else(|| {
            if profiles.is_empty() {
                crate::locale::text("No saved profiles")
            } else {
                crate::locale::text("Select profile")
            }
        });
    let has_profiles = !profiles.is_empty();
    let resolving = panel.local_hosts.default_target_request.is_some();
    let panel_entity = cx.entity().clone();
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div().flex_1().min_w_0().child(
                Button::new("connections-local-profile-picker")
                    .w_full()
                    .h(theme.metrics.control_height)
                    .outline()
                    .dropdown_caret(true)
                    .label(selected_label)
                    .when(resolving, |button| button.child(Spinner::new().small()))
                    .disabled(disabled || !has_profiles)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (id, name) in &profiles {
                            let panel_entity = panel_entity.clone();
                            let id = id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(name.clone())
                                    .checked(Some(id.as_str()) == selected_profile.as_deref())
                                    .on_click(move |_, _, app| {
                                        panel_entity.update(app, |panel, cx| {
                                            panel.use_local_profile(id.clone(), cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            ),
        )
        .child(
            editor_icon_button("connections-local-profile-edit", theme)
                .icon(gpui_kit::assets::IconName::Pencil)
                .accessibility_label(crate::locale::text("Edit profiles"))
                .tooltip(crate::locale::text("Edit profiles"))
                .disabled(disabled)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(super::panel::ConnectionsEvent::OpenProfileSettings);
                })),
        )
}

fn multiline_field(
    label: impl Into<gpui_kit::SharedString>,
    input: impl IntoElement,
    theme: ThemeTokens,
    scope: &EditorFieldScope,
) -> impl IntoElement {
    let label = label.into();
    EditorField::new(label.clone(), input, theme, true)
        .reveal_in(scope.scroll(), scope.identity(label.as_ref()))
}

fn editor_header(
    title: impl Into<gpui_kit::SharedString>,
    saving: bool,
    theme: ThemeTokens,
    short: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let header = crate::ui_surface::panel_header(theme)
        .w_full()
        .min_h(if short {
            theme.metrics.toolbar_height
        } else {
            theme.metrics.toolbar_height + theme.metrics.gap
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .text_size(theme.text_body)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(title.into()),
        );
    header.child(
        editor_cancel_button("connections-editor-close", saving, cx)
            .size(theme.metrics.control_height)
            .flex_shrink_0()
            .ghost()
            .icon(IconName::Close)
            .accessibility_label(crate::locale::text("Close connection editor"))
            .tooltip(crate::locale::text("Close connection editor")),
    )
}

fn editor_cancel_button(
    id: &'static str,
    saving: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> Button {
    Button::new(id)
        .debug_selector(move || id.to_owned())
        .compact()
        .icon(AssetIconName::X)
        .disabled(saving)
        .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
            panel.cancel_editor(window, cx);
        }))
}

fn render_probe_action(
    panel: &ConnectionsPanel,
    saving: bool,
    readonly: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> Option<Button> {
    panel.probe_service.as_ref()?;
    let running = panel.probe_running;
    Some(
        editor_action_button(Button::new("connections-editor-probe"), theme)
            .debug_selector(|| "connections-editor-probe".to_owned())
            .outline()
            .when(running, |button| {
                button.child(Spinner::new().with_size(px(14.)).color(theme.muted))
            })
            .when(!running, |button| button.icon(AssetIconName::PlugZap))
            .label(if running {
                crate::locale::text("Cancel test")
            } else {
                crate::locale::text("Test connection")
            })
            .disabled(
                !running && (saving || readonly || panel.save_outcome_unknown),
            )
            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                if panel.probe_running {
                    panel.cancel_connection_probe(cx);
                } else {
                    panel.test_connection(window, cx);
                }
            })),
    )
}

fn render_editor_section(
    panel: &ConnectionsPanel,
    editor: &HostEditor,
    section: HostEditorSection,
    disabled: bool,
    theme: ThemeTokens,
    compact: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> gpui_kit::AnyElement {
    let content = match section {
        HostEditorSection::Properties | HostEditorSection::Authentication => {
            render_properties(panel, editor, disabled, theme, cx).into_any_element()
        }
        HostEditorSection::Terminal => {
            if editor.protocol == RemoteProtocol::Serial {
                with_validation_issue(
                    render_serial_line_options(editor, disabled, theme),
                    editor,
                    HostEditorField::SerialBaud,
                    theme,
                )
            } else {
                with_validation_issue(
                    render_ssh_terminal(editor, disabled, theme, cx),
                    editor,
                    HostEditorField::Terminal,
                    theme,
                )
            }
        }
        HostEditorSection::Network => with_validation_issue(
            render_network_options(editor, disabled, theme, cx),
            editor,
            HostEditorField::Network,
            theme,
        ),
        HostEditorSection::Transfer => with_validation_issue(
            render_transfer_options(editor, disabled, theme, cx),
            editor,
            HostEditorField::Transfer,
            theme,
        ),
    };
    div()
        .id("connections-editor-selected-section")
        .track_focus(&panel.editor_fields_focus)
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_3()
        .when(
            !compact || editor.protocol == RemoteProtocol::Telnet,
            |section_content| {
                section_content.child(editor_section_heading(
                    protocol_section_label(editor.protocol, section),
                    theme,
                ))
            },
        )
        .child(content)
        .into_any_element()
}

fn render_editor_navigation(
    editor: &HostEditor,
    selected: HostEditorSection,
    disabled: bool,
    theme: ThemeTokens,
    compact: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> gpui_kit::AnyElement {
    let protocol = editor.protocol;
    let sections = HostEditorSection::for_protocol(editor.protocol)
        .iter()
        .copied()
        .filter(|section| *section != HostEditorSection::Authentication)
        .collect::<Vec<_>>();
    if compact {
        if protocol == RemoteProtocol::Telnet {
            return div().into_any_element();
        }
        let panel_entity = cx.entity().clone();
        return div()
            .debug_selector(|| "connections-editor-section-heading".to_owned())
            .px_4()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                editor_section_picker(
                    "connections-editor-section-picker",
                    editor_section_icon(editor.protocol, selected),
                    protocol_section_label(editor.protocol, selected),
                    disabled,
                    theme,
                )
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = crate::ui_popup::dropdown_menu(menu);
                    for section in sections.iter().copied() {
                        let panel_entity = panel_entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new(protocol_section_label(protocol, section))
                                .icon(editor_section_icon(protocol, section))
                                .checked(section == selected)
                                .on_click(move |_, window, app| {
                                    panel_entity.update(app, |panel, cx| {
                                        panel.select_editor_section(section, window, cx);
                                    });
                                }),
                        );
                    }
                    menu
                }),
            )
            .into_any_element();
    }
    div()
        .id("connections-editor-navigation")
        .w(rems(10.0))
        .max_h_full()
        .overflow_y_scrollbar()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .border_r_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .children(sections.into_iter().map(|section| {
            let label = protocol_section_label(protocol, section);
            let detail = if protocol == RemoteProtocol::Serial
                && section == HostEditorSection::Terminal
            {
                crate::locale::text("Data bits, stop bits, parity and flow control")
            } else {
                editor_section_label(section).1
            };
            let button = Button::new(format!("connections-editor-section-{section:?}"))
                .debug_selector(move || format!("connections-editor-section-{section:?}"))
                .w_full()
                .h(rems(2.5))
                .compact()
                .accessibility_label(label.clone())
                .child(editor_navigation_content(
                    editor_section_icon(protocol, section),
                    label,
                    theme,
                ))
                .tooltip(detail)
                .disabled(disabled);
            let button = if section == selected {
                button
                    .secondary()
                    .selected(true)
                    .bg(theme.selected)
                    .text_color(theme.selected_foreground)
            } else {
                button.ghost()
            };
            button.on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                panel.select_editor_section(section, window, cx);
            }))
        }))
        .into_any_element()
}

fn protocol_section_label(
    protocol: RemoteProtocol,
    section: HostEditorSection,
) -> gpui_kit::SharedString {
    if section == HostEditorSection::Properties {
        crate::locale::text("General")
    } else if protocol == RemoteProtocol::Serial && section == HostEditorSection::Terminal {
        crate::locale::text("Transmission")
    } else {
        editor_section_label(section).0
    }
}

pub(super) fn editor_section_icon(
    protocol: RemoteProtocol,
    section: HostEditorSection,
) -> AssetIconName {
    match section {
        HostEditorSection::Properties | HostEditorSection::Authentication => {
            AssetIconName::Settings2
        }
        HostEditorSection::Terminal if protocol == RemoteProtocol::Serial => AssetIconName::Cable,
        HostEditorSection::Terminal => AssetIconName::SquareTerminal,
        HostEditorSection::Network => AssetIconName::Network,
        HostEditorSection::Transfer => AssetIconName::FolderOpen,
    }
}

fn render_properties(
    panel: &ConnectionsPanel,
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "properties");
    let mut fields = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(with_validation_issue(
            input_field(
                crate::locale::text("Name"),
                Input::new(&editor.inputs.name)
                    .id("connections-editor-name-input")
                    .disabled(disabled)
                    .w_full(),
                theme,
                &field_scope,
            ),
            editor,
            HostEditorField::Name,
            theme,
        ))
        .child(with_validation_issue(
            group_field(
                Select::new(&editor.group_select)
                    .w_full()
                    .h(theme.metrics.control_height)
                    .disabled(disabled)
                    .accessibility_label(crate::locale::text("Host group")),
                theme,
                disabled,
                &field_scope,
                cx,
            ),
            editor,
            HostEditorField::Group,
            theme,
        ))
        .child(icon_field(&editor.icon_select, disabled, theme, &field_scope))
        .child(render_endpoint(editor, disabled, theme));
    match editor.protocol {
        RemoteProtocol::Ssh | RemoteProtocol::Sftp => {
            fields = fields.child(render_ssh_auth(editor, disabled, theme, cx));
        }
        RemoteProtocol::Telnet | RemoteProtocol::Serial => {}
    }
    if editor.protocol == RemoteProtocol::Serial {
        fields = fields.child(render_serial_connection(panel, editor, disabled, theme, cx));
    } else {
        fields = fields.child(render_alive_check(editor, disabled, theme, cx));
    }
    fields = fields.child(with_validation_issue(
        input_field(
            crate::locale::text("Tags"),
            Input::new(&editor.inputs.tags).disabled(disabled).w_full(),
            theme,
            &field_scope,
        ),
        editor,
        HostEditorField::Tags,
        theme,
    ));
    if matches!(
        editor.protocol,
        RemoteProtocol::Ssh
            | RemoteProtocol::Sftp
            | RemoteProtocol::Telnet
            | RemoteProtocol::Serial
    ) {
        fields = fields.child(with_validation_issue(
            multiline_field(
                crate::locale::text("Notes"),
                Textarea::new(&editor.inputs.note)
                    .h(rems(7.0))
                    .disabled(disabled)
                    .w_full(),
                theme,
                &field_scope,
            ),
            editor,
            HostEditorField::Note,
            theme,
        ));
    }
    if editor.protocol == RemoteProtocol::Telnet {
        fields = fields.child(note_card(
            crate::locale::text(
                "Telnet login is interactive in the terminal; this editor does not save a username or password.",
            ),
            theme,
        ));
    }
    fields
}

fn editor_section_label(
    section: HostEditorSection,
) -> (gpui_kit::SharedString, gpui_kit::SharedString) {
    match section {
        HostEditorSection::Properties => (
            crate::locale::text("General"),
            crate::locale::text("Connection details and common settings"),
        ),
        HostEditorSection::Authentication => (
            crate::locale::text("Authentication"),
            crate::locale::text("Authentication mode and credential refs"),
        ),
        HostEditorSection::Terminal => (
            crate::locale::text("Terminal"),
            crate::locale::text("Terminal startup and protocol options"),
        ),
        HostEditorSection::Network => (
            crate::locale::text("Network"),
            crate::locale::text("Connection timeout and keepalive"),
        ),
        HostEditorSection::Transfer => (
            crate::locale::text("File transfer"),
            crate::locale::text("Initial directories and transfer policy"),
        ),
    }
}

fn render_probe_status(
    panel: &ConnectionsPanel,
    theme: ThemeTokens,
) -> Option<gpui_kit::AnyElement> {
    let outcome = panel.probe_outcome.as_ref();
    let error = panel.probe_error.as_ref();
    let cancelled = panel.probe_cancelled;
    if outcome.is_none() && error.is_none() && !cancelled {
        return None;
    }
    let (message, warning) = if cancelled {
        (crate::locale::text("Test cancelled."), false)
    } else {
        outcome.map_or_else(
            || {
                (
                    crate::locale::text("The connection test did not complete."),
                    true,
                )
            },
            probe_outcome_message,
        )
    };
    let summary = if cancelled {
        crate::locale::text("Test cancelled")
    } else if error.is_some() {
        crate::locale::text("Connection test failed")
    } else {
        message.clone()
    };
    let detail: gpui_kit::SharedString = error
        .cloned()
        .map(Into::into)
        .unwrap_or_else(|| message.clone());
    let detail_color = if warning && !cancelled {
        theme.warning
    } else {
        theme.foreground
    };
    let popover = Popover::new("connections-editor-probe-details-popover")
        .trigger(
            Button::new("connections-editor-probe-details")
                .compact()
                .size(theme.metrics.control_height)
                .ghost()
                .icon(IconName::Info)
                .accessibility_label(crate::locale::text("View connection test details"))
                .tooltip(crate::locale::text("View details")),
        )
        .content(move |_, _, _| {
            div()
                .w(rems(26.0))
                .max_w(rems(26.0))
                .max_h(rems(14.0))
                .overflow_y_scrollbar()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .text_size(theme.text_xs)
                .text_color(detail_color)
                .child(detail.clone())
        });
    Some(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(theme.text_xs)
                    .text_color(if warning && !cancelled {
                        theme.warning
                    } else {
                        theme.muted
                    })
                    .child(summary),
            )
            .child(popover)
            .into_any_element(),
    )
}

fn probe_outcome_message(
    outcome: &dustterm_application::connections::probe::ConnectionProbeOutcome,
) -> (gpui_kit::SharedString, bool) {
    use dustterm_application::connections::probe::{
        ConnectionProbeOutcome, ProbeVerificationLevel, SftpProbeStatus,
    };
    match outcome {
        ConnectionProbeOutcome::InvalidInput { field, .. } => {
            use dustterm_application::connections::probe::ProbeField;
            let (message, warning) = match field {
                ProbeField::SerialDevice => {
                    (crate::locale::text("Serial device path is invalid."), true)
                }
                ProbeField::SerialBaud => {
                    (crate::locale::text("Serial baud rate is invalid."), true)
                }
            };
            (message, warning)
        }
        ConnectionProbeOutcome::SshAuthenticated { sftp } => match sftp {
            SftpProbeStatus::Available => (
                crate::locale::text(
                    "SSH authentication succeeded; the SFTP subsystem is available.",
                ),
                false,
            ),
            SftpProbeStatus::Failed { message, .. } => (
                crate::locale::text(format!(
                    "SSH authentication succeeded; SFTP is unavailable: {message}"
                )),
                true,
            ),
        },
        ConnectionProbeOutcome::Verified(level) => (
            match level {
                ProbeVerificationLevel::SshAuthenticated => {
                    crate::locale::text("SSH authentication succeeded.")
                }
                ProbeVerificationLevel::SftpSubsystemReady => {
                    crate::locale::text("SFTP subsystem is ready.")
                }
                ProbeVerificationLevel::SftpDirectoryAccessible => {
                    crate::locale::text("The SFTP subsystem and initial directory are accessible.")
                }
                ProbeVerificationLevel::TelnetTransportConnected => crate::locale::text(
                    "Telnet transport connected; interactive login has not occurred.",
                ),
                ProbeVerificationLevel::SerialDeviceOpened => {
                    crate::locale::text("The serial device opened successfully and was released.")
                }
            },
            false,
        ),
    }
}

fn render_conflict_reload_action(
    panel: &ConnectionsPanel,
    cx: &mut Context<ConnectionsPanel>,
) -> Option<impl IntoElement> {
    let loading = panel.conflicted_host_editor_reload_in_progress();
    let available = panel.can_reload_conflicted_host_editor();
    if !loading && !available {
        return None;
    }
    Some(
        Button::new("connections-editor-reload-conflict")
            .compact()
            .icon(IconName::RefreshCw)
            .label(if loading {
                crate::locale::text("Reading…")
            } else {
                crate::locale::text("Reload")
            })
            .disabled(!available)
            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                panel.reload_conflicted_host_editor(window, cx);
            })),
    )
}

fn render_host_save_readback_summary(
    panel: &ConnectionsPanel,
    theme: ThemeTokens,
) -> Option<impl IntoElement> {
    let snapshot = panel.unknown_host_save_readback_summary()?;
    let mut card = div()
        .id("connections-host-save-readback-summary")
        .w_full()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .border_1()
        .border_color(theme.warning)
        .rounded_md()
        .bg(theme.panel)
        .text_size(theme.text_xs)
        .text_color(theme.foreground)
        .child(crate::locale::text("Current stored configuration"));
    if snapshot.exists {
        let protocol = match snapshot.protocol {
            Some(RemoteProtocol::Ssh) => "SSH",
            Some(RemoteProtocol::Sftp) => "SFTP",
            Some(RemoteProtocol::Telnet) => "Telnet",
            Some(RemoteProtocol::Serial) => "Serial port",
            None => "",
        };
        let protocol = crate::locale::text(protocol);
        card = card
            .child(format!(
                "{} · {protocol}",
                snapshot.name.unwrap_or_default()
            ))
            .child(format!(
                "{}: {}    {}: {}",
                crate::locale::text("Address"),
                snapshot.host.unwrap_or_default(),
                crate::locale::text("Port"),
                snapshot
                    .port
                    .map(|port| port.to_string())
                    .unwrap_or_default(),
            ));
        if let Some(username) = snapshot.username.filter(|value| !value.is_empty()) {
            card = card.child(format!("{}: {username}", crate::locale::text("Username"),));
        }
        if let Some(note) = snapshot.note.filter(|value| !value.is_empty()) {
            card = card.child(format!("{}: {note}", crate::locale::text("Note"),));
        }
        card = card.child(crate::locale::text(
            "Using this configuration closes the current draft. Reopen the stored host to edit it.",
        ));
    } else {
        card = card.child(crate::locale::text(
            "This host no longer exists. Using this result closes the current draft.",
        ));
    }
    Some(card)
}

fn status_strip(message: String, theme: ThemeTokens, error: bool) -> impl IntoElement {
    div()
        .w_full()
        .p_2()
        .rounded_sm()
        .bg(theme.panel)
        .text_size(theme.text_xs)
        .text_color(if error { theme.error } else { theme.muted })
        .child(crate::locale::text(message))
}

fn render_editor_message_lane(
    message: Option<String>,
    error: bool,
    theme: ThemeTokens,
) -> Option<gpui_kit::AnyElement> {
    let message = message?;
    let detail = message.clone();
    let color = if error { theme.error } else { theme.muted };
    let details = Popover::new("connections-editor-message-details-popover")
        .trigger(
            Button::new("connections-editor-message-details")
                .compact()
                .size(theme.metrics.control_height)
                .ghost()
                .icon(IconName::Info)
                .accessibility_label(crate::locale::text("View status details"))
                .tooltip(crate::locale::text("View details")),
        )
        .content(move |_, _, _| {
            div()
                .w(rems(26.0))
                .max_w(rems(26.0))
                .max_h(rems(14.0))
                .overflow_y_scrollbar()
                .p_3()
                .text_size(theme.text_xs)
                .text_color(color)
                .child(detail.clone())
        });
    Some(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(theme.text_xs)
                    .text_color(color)
                    .child(crate::locale::text(message)),
            )
            .child(details)
            .into_any_element(),
    )
}

fn render_discard_confirmation(
    panel: &ConnectionsPanel,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let local_editor_active = panel.active_editor_kind == Some(ConnectionsEditorKind::Local);
    let local_outcome_unknown = local_editor_active && panel.local_hosts.save_outcome_unknown;
    let remote_outcome_unknown = !local_editor_active && panel.save_outcome_unknown;
    let outcome_unknown = local_outcome_unknown || remote_outcome_unknown;
    let title = if outcome_unknown {
        crate::locale::text("Save outcome is not confirmed")
    } else {
        crate::locale::text("Discard unsaved changes?")
    };
    let message = if local_outcome_unknown {
        crate::locale::text(
            "The local host save outcome is unresolved. Return to the readback controls; closing or discarding the draft cannot clear the write guard.",
        )
    } else if remote_outcome_unknown {
        crate::locale::text(
            "Closing will not retry the save. Refresh the host list and verify configuration and credentials before retrying.",
        )
    } else if local_editor_active {
        crate::locale::text("This local host draft has not been saved.")
    } else {
        crate::locale::text("This host draft has not been saved.")
    };
    div()
        .id("connections-editor-discard-overlay")
        .absolute()
        .inset_0()
        .occlude()
        .p(theme.metrics.panel_padding)
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.dialog_scrim)
        .child(
            div()
                .id("connections-editor-discard-card")
                .w_full()
                .max_w(rems(25.0))
                .max_h_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(theme.metrics.section_gap)
                .p(theme.metrics.dialog_padding)
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.panel)
                .text_color(theme.foreground)
                .child(section_title(title, theme))
                .child(crate::locale::text(message))
                .child({
                    let mut actions = crate::ui_surface::dialog_actions(theme).w_full().child(
                        Button::new("connections-editor-keep-editing")
                            .compact()
                            .icon(AssetIconName::Pencil)
                            .label(if local_outcome_unknown {
                                crate::locale::text("Return to verification")
                            } else {
                                crate::locale::text("Keep editing")
                            })
                            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                panel.keep_editor_open(window, cx);
                            })),
                    );
                    if !local_outcome_unknown {
                        actions = actions.child(
                            Button::new("connections-editor-discard")
                                .compact()
                                .icon(AssetIconName::Undo2)
                                .label(if outcome_unknown {
                                    crate::locale::text("Close and keep verification notice")
                                } else {
                                    crate::locale::text("Discard changes")
                                })
                                .danger()
                                .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                    panel.confirm_discard_editor(window, cx);
                                })),
                        );
                    }
                    actions
                })
                .focus_trap("connections-editor-discard-focus", &panel.discard_focus),
        )
}

pub(super) fn protocol_options() -> [(Option<RemoteProtocol>, &'static str); 5] {
    [
        (Some(RemoteProtocol::Ssh), "SSH"),
        (Some(RemoteProtocol::Sftp), "SFTP"),
        (None, "Local host"),
        (Some(RemoteProtocol::Telnet), "Telnet"),
        (Some(RemoteProtocol::Serial), "Serial port"),
    ]
}

fn protocol_picker(
    panel: &ConnectionsPanel,
    selected: Option<RemoteProtocol>,
    disabled: bool,
    theme: ThemeTokens,
    short: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> gpui_kit::AnyElement {
    let options = protocol_options();
    if short {
        let owner = cx.entity().clone();
        let selected_icon = editor_protocol_icon_name(selected);
        let label: gpui_kit::SharedString = match selected {
            Some(RemoteProtocol::Ssh) => "SSH".into(),
            Some(RemoteProtocol::Sftp) => "SFTP".into(),
            Some(RemoteProtocol::Telnet) => "Telnet".into(),
            Some(RemoteProtocol::Serial) => crate::locale::text("Serial port"),
            None => crate::locale::text("Local host"),
        };
        return Button::new("connections-compact-protocol")
            .debug_selector(|| "connections-compact-protocol".to_owned())
            .compact()
            .w_full()
            .secondary()
            .dropdown_caret(true)
            .accessibility_label(label.clone())
            .child(editor_navigation_content(selected_icon, label, theme))
            .disabled(disabled || panel.editor_protocol_locked())
            .dropdown_menu(move |menu, _, _| {
                let mut menu = crate::ui_popup::dropdown_menu(menu);
                for (protocol, title) in &options {
                    let protocol = *protocol;
                    let title = crate::locale::text(*title);
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(title)
                            .icon(editor_protocol_icon_name(protocol))
                            .checked(protocol == selected)
                            .disabled(disabled)
                            .on_click(move |_, window, app| {
                                owner.update(app, |panel, cx| match protocol {
                                    Some(protocol) => {
                                        panel.activate_remote_protocol(protocol, window, cx)
                                    }
                                    None => panel.activate_local_host_editor(window, cx),
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element();
    }
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap_1()
        .p_1()
        .children(options.iter().cloned().map(|(protocol, title)| {
            let is_local = protocol.is_none();
            let selected_item = if is_local {
                panel.active_editor_kind == Some(ConnectionsEditorKind::Local)
            } else {
                panel.active_editor_kind == Some(ConnectionsEditorKind::Remote)
                    && selected == protocol
            };
            choice_button(
                format!("connections-protocol-{protocol:?}"),
                crate::locale::text(title),
                selected_item,
                disabled || panel.editor_protocol_locked(),
                theme,
            )
            .debug_selector(move || format!("connections-protocol-{protocol:?}"))
            .icon(editor_protocol_icon_name(protocol))
            .h(rems(2.5))
            .flex_shrink_0()
            .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                if is_local {
                    panel.activate_local_host_editor(window, cx);
                } else if let Some(protocol) = protocol {
                    panel.activate_remote_protocol(protocol, window, cx);
                }
            }))
        }))
        .into_any_element()
}

fn choice_button(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<gpui_kit::SharedString>,
    selected: bool,
    disabled: bool,
    theme: ThemeTokens,
) -> Button {
    let button = Button::new(id)
        .compact()
        .text_size(theme.text_body)
        .label(label)
        .disabled(disabled);
    if selected {
        button
            .secondary()
            .selected(true)
            .bg(theme.selected)
            .text_color(theme.selected_foreground)
            .border_1()
            .border_color(theme.accent)
    } else {
        button.ghost()
    }
}

fn render_endpoint(editor: &HostEditor, disabled: bool, theme: ThemeTokens) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "endpoint");
    let mut fields = div().w_full().flex().flex_col().gap_2().min_w(px(0.));
    if editor.protocol != RemoteProtocol::Serial {
        let issue_field = if editor
            .validation_issue
            .as_ref()
            .is_some_and(|issue| issue.field == HostEditorField::Port)
        {
            HostEditorField::Port
        } else {
            HostEditorField::Host
        };
        fields = fields.child(with_validation_issue(
            field(
                crate::locale::text("Host address"),
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Input::new(&editor.inputs.host)
                                .h(theme.metrics.control_height)
                                .disabled(disabled)
                                .w_full(),
                        ),
                    )
                    .child(
                        div()
                            .w(rems(endpoint_port_column_min_width_px() / 16.0))
                            .min_w(rems(4.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted)
                                            .child(crate::locale::text("Port")),
                                    )
                                    .child(
                                        Input::new(&editor.inputs.port)
                                            .id("connections-editor-port-input")
                                            .h(theme.metrics.control_height)
                                            .disabled(disabled)
                                            .w_full()
                                            .aria_label(crate::locale::text("Port")),
                                    ),
                            ),
                    ),
                theme,
                &field_scope,
            ),
            editor,
            issue_field,
            theme,
        ));
        if editor.protocol != RemoteProtocol::Telnet {
            fields = fields.child(with_validation_issue(
                input_field(
                    crate::locale::text("Username"),
                    Input::new(&editor.inputs.username)
                        .disabled(disabled)
                        .w_full(),
                    theme,
                    &field_scope,
                ),
                editor,
                HostEditorField::Username,
                theme,
            ));
        }
    }
    fields
}

fn render_ssh_auth(
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "authentication");
    let mode = editor.authentication_mode;
    let panel_entity = cx.entity().clone();
    let options = [
        (
            HostAuthenticationMode::Agent,
            crate::locale::text("SSH Agent"),
        ),
        (
            HostAuthenticationMode::Password,
            crate::locale::text("Password"),
        ),
        (
            HostAuthenticationMode::PrivateKey,
            crate::locale::text("Private key"),
        ),
        (
            HostAuthenticationMode::NoAuth,
            crate::locale::text("No Auth"),
        ),
    ];
    let selected_label = options
        .iter()
        .find(|(candidate, _)| *candidate == mode)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| crate::locale::text("SSH Agent"));
    let mode_picker = Button::new("connections-auth-mode")
        .w_full()
        .h(theme.metrics.control_height)
        .compact()
        .outline()
        .dropdown_caret(true)
        .label(selected_label)
        .accessibility_label(crate::locale::text("Authentication method"))
        .disabled(disabled)
        .dropdown_menu(move |mut menu, _, _| {
            for (candidate, label) in options.iter().cloned() {
                let panel_entity = panel_entity.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(candidate == mode)
                        .on_click(move |_, window, app| {
                            panel_entity.update(app, |panel, cx| {
                                panel.set_authentication_mode(candidate, window, cx)
                            });
                        }),
                );
            }
            menu
        });
    let mode_field = field(
        crate::locale::text("Authentication"),
        mode_picker,
        theme,
        &field_scope,
    );
    let mut section = div().w_full().flex().flex_col().gap_2();
    match mode {
        HostAuthenticationMode::Agent => {
            section = section.child(with_validation_issue(
                mode_field,
                editor,
                HostEditorField::Authentication,
                theme,
            ));
        }
        HostAuthenticationMode::NoAuth => {
            section = section
                .child(with_validation_issue(
                    mode_field,
                    editor,
                    HostEditorField::Authentication,
                    theme,
                ))
                .child(no_auth_hint(theme));
        }
        HostAuthenticationMode::Password => {
            let password_section = div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(mode_field)
                .child(input_field(
                    crate::locale::text("Password"),
                    password_input(Input::new(&editor.inputs.secret))
                        .disabled(disabled)
                        .w_full(),
                    theme,
                    &field_scope,
                ));
            section = section.child(with_validation_issue(
                password_section,
                editor,
                HostEditorField::Authentication,
                theme,
            ));
        }
        HostAuthenticationMode::PrivateKey => {
            let source = RadioGroup::horizontal("host-private-key-source")
                .w_full()
                .disabled(disabled)
                .selected_index(Some(usize::from(
                    editor.private_key_input_mode == PrivateKeyInputMode::Paste,
                )))
                .children([
                    Radio::new("file").label(crate::locale::text("File")),
                    Radio::new("paste").label(crate::locale::text("Pasted key")),
                ])
                .on_change(cx.listener(|panel, index: &usize, window, cx| {
                    if let Some(editor) = panel.editor.as_mut() {
                        editor.select_private_key_input_mode(
                            if *index == 0 {
                                PrivateKeyInputMode::File
                            } else {
                                PrivateKeyInputMode::Paste
                            },
                            window,
                            cx,
                        );
                    }
                    panel.reset_connection_probe();
                    cx.notify();
                }));
            section = section.child(with_validation_issue(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(mode_field)
                    .child(field(
                        crate::locale::text("Key source"),
                        source,
                        theme,
                        &field_scope,
                    )),
                editor,
                HostEditorField::Authentication,
                theme,
            ));
            section = section.child(match editor.private_key_input_mode {
                PrivateKeyInputMode::File => with_validation_issue(
                    path_field(
                        crate::locale::text("Private key file"),
                        Input::new(&editor.inputs.key_path)
                            .disabled(disabled)
                            .w_full(),
                        HostFilePickerTarget::PrivateKey,
                        disabled,
                        theme,
                        &field_scope,
                        cx,
                    ),
                    editor,
                    HostEditorField::PrivateKey,
                    theme,
                ),
                PrivateKeyInputMode::Paste => with_validation_issue(
                    multiline_field(
                        crate::locale::text("Private key"),
                        Textarea::new(&editor.inputs.private_key)
                            .h(rems(7.0))
                            .disabled(disabled)
                            .w_full(),
                        theme,
                        &field_scope,
                    ),
                    editor,
                    HostEditorField::PrivateKey,
                    theme,
                ),
            });
            let key_tail = div().w_full().flex().flex_col().gap_2().child(input_field(
                crate::locale::text("Key passphrase"),
                password_input(Input::new(&editor.inputs.passphrase))
                    .disabled(disabled)
                    .w_full(),
                theme,
                &field_scope,
            ));
            section = section.child(with_validation_issue(key_tail, editor, None, theme));
        }
    }
    section.into_any_element()
}

fn render_ssh_terminal(
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "terminal");
    let shell_start = RadioGroup::horizontal("host-shell-start")
        .disabled(disabled)
        .selected_index(Some(usize::from(!editor.plain_shell)))
        .children([
            Radio::new("plain").label(crate::locale::text("By the server")),
            Radio::new("integration").label(crate::locale::text("With extras of Dustterm")),
        ])
        .on_change(cx.listener(|panel, index: &usize, _, cx| {
            if let Some(editor) = panel.editor.as_mut() {
                editor.plain_shell = *index == 0;
            }
            cx.notify();
        }));
    div().w_full().flex().flex_col().gap_3()
        .child(field(crate::locale::text("Start of the shell"), shell_start, theme, &field_scope))
        .child(note_card(crate::locale::text(if editor.plain_shell {
            "The usual login: the server shows its message and the last login. Dustterm sees plain text only, so jumping between commands, copying the last output and suggestions for the current directory do not work."
        } else {
            "Dustterm knows where a command starts and ends and which directory you are in. Works with bash, zsh, fish and PowerShell; other shells are started by the server."
        }), theme))
        .child(input_field("TERM", Input::new(&editor.inputs.term).disabled(disabled).w_full(), theme, &field_scope))
        .child(input_field(crate::locale::text("Initial directory (optional)"), Input::new(&editor.inputs.working_directory).disabled(disabled || editor.plain_shell).w_full(), theme, &field_scope))
        .child(note_card(crate::locale::text(if editor.plain_shell {
            "A shell started by the server always opens in the home directory. The settings on this page apply to new terminals only."
        } else {
            "Applies to new terminals only; restored or explicitly selected directories take precedence."
        }), theme))
}

const ALIVE_CHECK_METHODS: [(Option<AliveCheckMethod>, &str); 4] = [
    (None, "Off"),
    (Some(AliveCheckMethod::Ping), "Ping"),
    (Some(AliveCheckMethod::Port), "Port"),
    (Some(AliveCheckMethod::PingOrPort), "Ping + port"),
];

const ALIVE_CHECK_INTERVALS: [(u32, &str); 6] = [
    (10, "10 s"),
    (30, "30 s"),
    (60, "1 min"),
    (300, "5 min"),
    (900, "15 min"),
    (3600, "1 h"),
];

fn render_alive_check(
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "alive-check");
    let check = editor.alive_check;
    let method = check.map(|check| check.method);
    let methods = RadioGroup::horizontal("host-alive-check")
        .disabled(disabled)
        .selected_index(ALIVE_CHECK_METHODS.iter().position(|item| item.0 == method))
        .children(
            ALIVE_CHECK_METHODS
                .map(|(_, label)| Radio::new(label).label(crate::locale::text(label))),
        )
        .on_change(cx.listener(|panel, index: &usize, _, cx| {
            if let Some(editor) = panel.editor.as_mut() {
                let before = editor.alive_check;
                editor.alive_check = ALIVE_CHECK_METHODS[*index].0.map(|method| AliveCheck {
                    method,
                    ..before.unwrap_or(AliveCheck::new(method))
                });
            }
            cx.notify();
        }));
    let mut section = div().w_full().flex().flex_col().gap_3().child(field(
        crate::locale::text("Check whether the host is alive"),
        methods,
        theme,
        &field_scope,
    ));
    let Some(check) = check else {
        return section;
    };
    let intervals = RadioGroup::horizontal("host-alive-check-interval")
        .disabled(disabled)
        .selected_index(
            ALIVE_CHECK_INTERVALS
                .iter()
                .position(|item| item.0 == check.interval_seconds),
        )
        .children(
            ALIVE_CHECK_INTERVALS
                .map(|(_, label)| Radio::new(label).label(crate::locale::text(label))),
        )
        .on_change(cx.listener(|panel, index: &usize, _, cx| {
            if let Some(check) = panel
                .editor
                .as_mut()
                .and_then(|editor| editor.alive_check.as_mut())
            {
                check.interval_seconds = ALIVE_CHECK_INTERVALS[*index].0;
            }
            cx.notify();
        }));
    section = section
        .child(field(
            crate::locale::text("Check every"),
            intervals,
            theme,
            &field_scope,
        ))
        .child(note_card(
            crate::locale::text(match check.method {
                AliveCheckMethod::Ping => {
                    "The host is alive when it answers a ping. Some hosts ignore pings."
                }
                AliveCheckMethod::Port => {
                    "The host is alive when its port accepts a connection. Dustterm does not sign in, but each check may leave a line in the log of the server."
                }
                AliveCheckMethod::PingOrPort => {
                    "Ping first; the port is tried only when the ping gets no answer. Trying the port may leave a line in the log of the server."
                }
            }),
            theme,
        ));
    section
}

fn render_network_options(
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "network");
    let mut section = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(network_option_input_field(
            crate::locale::text("Connect timeout"),
            crate::locale::text("Seconds · 1–600"),
            Input::new(&editor.inputs.connect_timeout)
                .disabled(disabled)
                .w_full(),
            theme,
            &field_scope,
        ))
        .child(network_option_input_field(
            crate::locale::text("Keepalive interval"),
            crate::locale::text("Seconds · 0 disables"),
            Input::new(&editor.inputs.keepalive)
                .disabled(disabled)
                .w_full(),
            theme,
            &field_scope,
        ));
    if matches!(editor.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
        let policy = RadioGroup::horizontal("host-key-policy")
            .disabled(disabled)
            .selected_index(Some(usize::from(
                editor.host_key_policy == SshHostKeyPolicy::Strict,
            )))
            .children([
                Radio::new("auto").label(crate::locale::text("Remember on first connection")),
                Radio::new("strict").label(crate::locale::text("Strict verification")),
            ])
            .on_change(cx.listener(|panel, index: &usize, _, cx| {
                if let Some(editor) = panel.editor.as_mut() {
                    editor.host_key_policy = if *index == 0 {
                        SshHostKeyPolicy::AutoTrust
                    } else {
                        SshHostKeyPolicy::Strict
                    };
                }
                panel.reset_connection_probe();
                cx.notify();
            }));
        section = section
            .child(field(
                crate::locale::text("Host key verification"),
                policy,
                theme,
                &field_scope,
            ))
            .child(note_card(crate::locale::text(
                "The server key is remembered on the first connection; strict verification asks first. If the key changes later, both ask before any password is sent.",
            ), theme));
    }
    if editor.protocol == RemoteProtocol::Ssh {
        section = section
            .child(field_scope.wrap("host-forward-agent", Switch::new("host-forward-agent")
                .label(crate::locale::text("Forward local SSH agent"))
                .checked(editor.forward_agent)
                .disabled(disabled)
                .on_change(cx.listener(|panel, enabled: &bool, _, cx| {
                    if let Some(editor) = panel.editor.as_mut() {
                        editor.forward_agent = *enabled;
                    }
                    panel.reset_connection_probe();
                    cx.notify();
                }))))
            .child(note_card(crate::locale::text(
                "The remote host can use the forwarded agent for authentication; enable only for trusted hosts.",
            ), theme));
    }
    section
}

#[derive(Clone, Copy)]
enum HostOptionToggle {
    SftpEnabled,
    PreserveMtime,
    FollowSourceSymlinks,
}

fn host_option_toggle(
    id: &'static str,
    label: gpui_kit::SharedString,
    selected: bool,
    disabled: bool,
    option: HostOptionToggle,
    scope: &EditorFieldScope,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let checkbox = Checkbox::new(id)
        .w_full()
        .label(label)
        .disabled(disabled)
        .checked(selected)
        .on_change(cx.listener(move |panel, value: &bool, _, cx| {
            if let Some(editor) = panel.editor.as_mut() {
                match option {
                    HostOptionToggle::SftpEnabled => editor.sftp_enabled = *value,
                    HostOptionToggle::PreserveMtime => editor.preserve_mtime = *value,
                    HostOptionToggle::FollowSourceSymlinks => {
                        editor.follow_source_symlinks = *value
                    }
                }
            }
            panel.reset_connection_probe();
            cx.notify();
        }));
    let checkbox = if matches!(option, HostOptionToggle::FollowSourceSymlinks) {
        checkbox.tooltip(crate::locale::text(
            "When this is off, links inside a folder are left out. At the target a file is always written to the place its link leads to, and deleting removes only the link.",
        ))
    } else {
        checkbox
    };
    let row = scope.wrap(id, checkbox);
    if matches!(option, HostOptionToggle::PreserveMtime) {
        row.debug_selector("connections-editor-preserve-mtime-row")
    } else {
        row
    }
}

fn render_transfer_options(
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "transfer");
    let mut section = div().w_full().flex().flex_col().gap_3();
    if editor.protocol == RemoteProtocol::Ssh {
        section = section.child(host_option_toggle(
            "host-sftp-enabled",
            crate::locale::text("Enable SFTP file transfer"),
            editor.sftp_enabled,
            disabled,
            HostOptionToggle::SftpEnabled,
            &field_scope,
            cx,
        ));
    }
    section
        .child(path_field(
            crate::locale::text("Local start directory"),
            Input::new(&editor.inputs.sftp_local_directory)
                .disabled(disabled)
                .w_full(),
            HostFilePickerTarget::SftpLocalDirectory,
            disabled,
            theme,
            &field_scope,
            cx,
        ))
        .child(with_validation_issue(
            input_field(
                crate::locale::text("Remote start directory"),
                Input::new(&editor.inputs.sftp_remote_directory)
                    .disabled(disabled)
                    .w_full(),
                theme,
                &field_scope,
            ),
            editor,
            HostEditorField::SftpRemoteDirectory,
            theme,
        ))
        .child(network_option_input_field(
            crate::locale::text("Concurrency"),
            crate::locale::text("1–8; leave empty to inherit the global setting"),
            Input::new(&editor.inputs.sftp_concurrency)
                .disabled(disabled)
                .w_full(),
            theme,
            &field_scope,
        ))
        .child(host_option_toggle(
            "host-sftp-mtime",
            crate::locale::text("Preserve modification time"),
            editor.preserve_mtime,
            disabled,
            HostOptionToggle::PreserveMtime,
            &field_scope,
            cx,
        ))
        .child(host_option_toggle(
            "host-sftp-follow",
            crate::locale::text("Follow source symbolic links"),
            editor.follow_source_symlinks,
            disabled,
            HostOptionToggle::FollowSourceSymlinks,
            &field_scope,
            cx,
        ))
}

fn render_serial_connection(
    panel: &ConnectionsPanel,
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "serial");
    let selected_device = editor.inputs.host.read(cx).value().trim().to_owned();
    let ports = panel.serial_ports.clone();
    let owner = cx.entity().clone();
    let state = serial_port_list_state(
        panel.serial_port_service.is_some(),
        panel.serial_ports_loading,
        panel.serial_ports_loaded,
        panel.serial_ports_issue,
        panel.serial_ports.len(),
    );
    let state_text = match state {
        SerialPortListState::ServiceUnavailable => {
            crate::locale::text("Device list unavailable; enter a path manually.")
        }
        SerialPortListState::Loading => crate::locale::text("Refreshing devices…"),
        SerialPortListState::Cancelled => crate::locale::text("Refresh cancelled."),
        SerialPortListState::Failed => crate::locale::text(
            "Could not read devices. Check the connection and access permissions.",
        ),
        SerialPortListState::NotEnumerated => {
            crate::locale::text("Select a device or enter a path.")
        }
        SerialPortListState::Empty => {
            crate::locale::text("No devices found. Connect one and refresh, or enter a path.")
        }
        SerialPortListState::Available => crate::locale::text(""),
    };
    let menu_status_text = state_text.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(with_validation_issue(
            field(
                crate::locale::text("Device path"),
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(Input::new(&editor.inputs.host).disabled(disabled).w_full()),
                    )
                    .child(
                        editor_icon_button("connections-serial-device-picker", theme)
                            .icon(IconName::ChevronDown)
                            .tooltip(if state_text.is_empty() {
                                crate::locale::text("Select a device or enter a path")
                            } else {
                                state_text.clone()
                            })
                            .accessibility_label(crate::locale::text("Serial device"))
                            .disabled(disabled)
                            .dropdown_menu(move |mut menu, _, _| {
                                if ports.is_empty() {
                                    return menu.item(
                                        PopupMenuItem::new(if menu_status_text.is_empty() {
                                            crate::locale::text("No devices available")
                                        } else {
                                            menu_status_text.clone()
                                        })
                                        .disabled(true),
                                    );
                                }
                                for port in &ports {
                                    let name = port.name.clone();
                                    let details =
                                        [port.manufacturer.as_deref(), port.product.as_deref()]
                                            .into_iter()
                                            .flatten()
                                            .filter(|value| !value.trim().is_empty())
                                            .collect::<Vec<_>>()
                                            .join(" · ");
                                    let label = if details.is_empty() {
                                        name.clone()
                                    } else {
                                        format!("{name} · {details}")
                                    };
                                    let owner = owner.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(label)
                                            .checked(name.as_str() == selected_device.as_str())
                                            .on_click(move |_, window, app| {
                                                let name = name.clone();
                                                owner.update(app, |panel, cx| {
                                                    panel.select_serial_port(name, window, cx);
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        field_scope.wrap(
                            "serial-refresh",
                            editor_icon_button("connections-serial-refresh", theme)
                                .icon(if panel.serial_ports_loading {
                                    IconName::LoaderCircle
                                } else if matches!(
                                    state,
                                    SerialPortListState::Failed
                                        | SerialPortListState::ServiceUnavailable
                                ) {
                                    IconName::CircleAlert
                                } else {
                                    IconName::RefreshCw
                                })
                                .accessibility_label(crate::locale::text("Refresh serial devices"))
                                .tooltip(if state_text.is_empty() {
                                    crate::locale::text("Refresh devices")
                                } else {
                                    state_text.clone()
                                })
                                .disabled(
                                    disabled
                                        || panel.serial_ports_loading
                                        || panel.serial_port_service.is_none(),
                                )
                                .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                    panel.refresh_serial_ports(cx);
                                })),
                        ),
                    ),
                theme,
                &field_scope,
            ),
            editor,
            HostEditorField::Host,
            theme,
        ))
        .child(with_validation_issue(
            input_field(
                crate::locale::text("Baud rate"),
                Input::new(&editor.inputs.serial_baud)
                    .disabled(disabled)
                    .w_full(),
                theme,
                &field_scope,
            ),
            editor,
            HostEditorField::SerialBaud,
            theme,
        ))
        .child(authentication_note(
            crate::locale::text("300–4,000,000 · device dependent"),
            theme,
        ))
}

fn render_serial_line_options(
    editor: &HostEditor,
    disabled: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    let field_scope = host_editor_scope(editor, "serial-line");
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(field(
            crate::locale::text("Data bits"),
            Select::new(&editor.serial_data_bits_select)
                .w_full()
                .h(theme.metrics.control_height)
                .disabled(disabled)
                .accessibility_label(crate::locale::text("Data bits")),
            theme,
            &field_scope,
        ))
        .child(field(
            crate::locale::text("Stop bits"),
            Select::new(&editor.serial_stop_bits_select)
                .w_full()
                .h(theme.metrics.control_height)
                .disabled(disabled)
                .accessibility_label(crate::locale::text("Stop bits")),
            theme,
            &field_scope,
        ))
        .child(field(
            crate::locale::text("Parity"),
            Select::new(&editor.serial_parity_select)
                .w_full()
                .h(theme.metrics.control_height)
                .disabled(disabled)
                .accessibility_label(crate::locale::text("Parity")),
            theme,
            &field_scope,
        ))
        .child(field(
            crate::locale::text("Flow control"),
            Select::new(&editor.serial_flow_select)
                .w_full()
                .h(theme.metrics.control_height)
                .disabled(disabled)
                .accessibility_label(crate::locale::text("Flow control")),
            theme,
            &field_scope,
        ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SerialPortListState {
    ServiceUnavailable,
    Loading,
    Cancelled,
    Failed,
    NotEnumerated,
    Empty,
    Available,
}

fn serial_port_list_state(
    service_available: bool,
    loading: bool,
    loaded: bool,
    issue: Option<super::panel::SerialPortScanIssue>,
    port_count: usize,
) -> SerialPortListState {
    if !service_available || issue == Some(super::panel::SerialPortScanIssue::ServiceUnavailable) {
        return SerialPortListState::ServiceUnavailable;
    }
    if loading {
        return SerialPortListState::Loading;
    }
    match issue {
        Some(super::panel::SerialPortScanIssue::Cancelled) => SerialPortListState::Cancelled,
        Some(super::panel::SerialPortScanIssue::EnumerationFailed) => SerialPortListState::Failed,
        Some(super::panel::SerialPortScanIssue::ServiceUnavailable) => {
            SerialPortListState::ServiceUnavailable
        }
        None if !loaded => SerialPortListState::NotEnumerated,
        None if port_count == 0 => SerialPortListState::Empty,
        None => SerialPortListState::Available,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/connections_serial.rs"]
mod connections_serial_tests;

fn with_validation_issue(
    content: impl IntoElement,
    editor: &HostEditor,
    field: impl Into<Option<HostEditorField>>,
    theme: ThemeTokens,
) -> gpui_kit::AnyElement {
    let field = field.into();
    let issue = editor
        .validation_issue
        .as_ref()
        .filter(|issue| Some(issue.field) == field);
    let row =
        div()
            .w_full()
            .flex()
            .items_start()
            .gap_1()
            .when(field == Some(HostEditorField::Username), |row| {
                row.debug_selector(|| "connections-editor-username-row".into())
            })
            .child(div().flex_1().min_w_0().relative().child(content).when(
                issue.is_some(),
                |field| {
                    field.child(
                        div()
                            .absolute()
                            .inset_0()
                            .border_1()
                            .rounded_sm()
                            .border_color(theme.error),
                    )
                },
            ));
    let mut detail_slot = div()
        .w(theme.metrics.control_height)
        .h(theme.metrics.control_height)
        .flex_shrink_0();
    let Some(field) = field else {
        return row.child(detail_slot).into_any_element();
    };
    let mut row = row.id(("connections-validation-field", field as usize));
    if let Some(issue) = issue {
        let detail = issue.message.clone();
        let id = field as usize;
        let details = Popover::new(format!("connections-validation-{id}-details-popover"))
            .trigger(
                Button::new(format!("connections-validation-{id}-details"))
                    .compact()
                    .size(theme.metrics.control_height)
                    .ghost()
                    .icon(IconName::CircleAlert)
                    .accessibility_label(crate::locale::text("View field error details"))
                    .tooltip(crate::locale::text("View error details")),
            )
            .content(move |_, _, _| {
                div()
                    .w(rems(26.0))
                    .max_w(rems(26.0))
                    .max_h(rems(14.0))
                    .overflow_y_scrollbar()
                    .p_3()
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(detail.clone())
            });
        row = row.anchor_scroll(Some(editor.validation_anchor.clone()));
        detail_slot = detail_slot.child(details);
    }
    row.child(detail_slot).into_any_element()
}

fn field(
    label: impl Into<gpui_kit::SharedString>,
    input: impl IntoElement,
    theme: ThemeTokens,
    scope: &EditorFieldScope,
) -> impl IntoElement {
    let label = label.into();
    EditorField::new(label.clone(), input, theme, false)
        .reveal_in(scope.scroll(), scope.identity(label.as_ref()))
}

fn host_editor_scope(editor: &HostEditor, section: &str) -> EditorFieldScope {
    EditorFieldScope::new(
        editor.scroll_handle.clone(),
        format!(
            "host-{:?}-{:?}-{section}",
            editor.inputs.name.entity_id(),
            editor.protocol
        ),
    )
}

fn authentication_note(
    message: impl Into<gpui_kit::SharedString>,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .w_full()
        .text_size(theme.text_xs)
        .text_color(theme.muted)
        .child(message.into())
}

fn password_input(input: Input) -> Input {
    input.mask_toggle().content_type(InputContentType::Password)
}

fn input_field(
    label: impl Into<gpui_kit::SharedString>,
    input: Input,
    theme: ThemeTokens,
    scope: &EditorFieldScope,
) -> impl IntoElement {
    let input = gpui_kit::Styled::h(input, theme.metrics.control_height);
    let input = gpui_kit::Styled::text_sm(input);
    field(label, input, theme, scope)
}

fn network_option_input_field(
    label: impl Into<gpui_kit::SharedString>,
    hint: impl Into<gpui_kit::SharedString>,
    input: Input,
    theme: ThemeTokens,
    scope: &EditorFieldScope,
) -> impl IntoElement {
    let (_, control_max_width) = network_field_widths_px();
    let hint: gpui_kit::SharedString = hint.into();
    multiline_field(
        label,
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .max_w(rems(control_max_width / 16.0))
                    .child(input.h(theme.metrics.control_height)),
            )
            .when(!hint.is_empty(), |content| {
                content.child(authentication_note(hint, theme))
            }),
        theme,
        scope,
    )
}

fn editor_section_heading(
    label: impl Into<gpui_kit::SharedString>,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .debug_selector(|| "connections-editor-section-heading".to_owned())
        .w_full()
        .max_w(rems(form_field_row_max_width_rems()))
        .pb_3()
        .border_b_1()
        .border_color(theme.border)
        .child(section_title(label, theme))
}

fn section_title(
    label: impl Into<gpui_kit::SharedString>,
    _theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .text_sm()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(label.into())
}

fn no_auth_hint(theme: ThemeTokens) -> impl IntoElement {
    note_card(
        crate::locale::text(
            "Tries authentication without credentials first, then falls back to an empty password once if the server accepts password auth.",
        ),
        theme,
    )
}

fn note_card(message: impl Into<gpui_kit::SharedString>, theme: ThemeTokens) -> impl IntoElement {
    let message = message.into();
    div()
        .w_full()
        .max_w(rems(form_field_row_max_width_rems()))
        .text_xs()
        .text_color(theme.muted)
        .test_text(message.clone())
        .child(crate::locale::text(message))
}
