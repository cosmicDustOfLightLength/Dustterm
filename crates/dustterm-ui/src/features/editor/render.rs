//! Draws the file editor and its actions.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, Focusable as _, IntoElement, Render, ScrollHandle,
    StatefulInteractiveElement as _, Window,
    base::Selectable as _,
    component::{
        Disableable as _, IconName,
        button::{Button, ButtonVariants as _},
        input::{Editor, Input},
        menu::ContextMenuExt as _,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};
use dustterm_domain::files::FileEndpoint;
use dustterm_domain::files::editor::{EditorPhase, SaveResolution};

use crate::theme::ThemeTokens;
use crate::ui_button::icon_button;

use super::context_menu::{editor_context_menu, editor_tab_context_menu};
use super::search_model::EditorSearchOption;
use super::workspace::{FileEditorWorkspace, endpoint_title};
use crate::features::files::FileTargetNameState;

struct SaveToolbarState {
    label: String,
    can_save: bool,
    saving: bool,
    reading: bool,
    cancel_requested: bool,
    endpoint: Option<dustterm_domain::files::FileEndpoint>,
}

fn disambiguated_tab_titles_with_names(
    tabs: &[(&FileEndpoint, &str)],
    target_names: &FileTargetNameState,
) -> Vec<String> {
    let mut titles = tabs
        .iter()
        .map(|(_, title)| (*title).to_owned())
        .collect::<Vec<_>>();
    let mut groups = BTreeMap::<String, Vec<usize>>::new();
    let path_displays = tabs
        .iter()
        .map(|(endpoint, _)| endpoint_path_display(endpoint))
        .collect::<Vec<_>>();

    for (index, (endpoint, _)) in tabs.iter().enumerate() {
        groups
            .entry(endpoint_title(endpoint))
            .or_default()
            .push(index);
    }

    for (basename, indices) in groups.into_iter().filter(|(_, indices)| indices.len() > 1) {
        let maximum_depth = indices
            .iter()
            .map(|index| path_displays[*index].components.len())
            .max()
            .unwrap_or(1);
        let unique_suffixes = (2..=maximum_depth)
            .map(|depth| {
                indices
                    .iter()
                    .map(|index| path_displays[*index].tail(depth))
                    .collect::<Vec<_>>()
            })
            .find(|suffixes| suffixes.iter().collect::<BTreeSet<_>>().len() == suffixes.len())
            .unwrap_or_else(|| {
                indices
                    .iter()
                    .map(|index| {
                        format!(
                            "{} · {}",
                            path_displays[*index].full_path,
                            endpoint_source_identity(tabs[*index].0, target_names)
                        )
                    })
                    .collect()
            });

        for (index, suffix) in indices.into_iter().zip(unique_suffixes) {
            titles[index] = if tabs[index].1 == basename {
                suffix
            } else {
                format!("{} · {suffix}", titles[index])
            };
        }
    }

    titles
}

fn endpoint_path_display(endpoint: &FileEndpoint) -> EndpointPathDisplay {
    match endpoint {
        FileEndpoint::Local { path } => EndpointPathDisplay {
            components: path
                .iter()
                .map(|component| component.to_string_lossy().into_owned())
                .collect(),
            full_path: path.display().to_string(),
            separator: std::path::MAIN_SEPARATOR,
        },
        FileEndpoint::Remote { path, .. } | FileEndpoint::Container { path, .. } => {
            EndpointPathDisplay {
                components: path
                    .as_str()
                    .split('/')
                    .filter(|component| !component.is_empty())
                    .map(str::to_owned)
                    .collect(),
                full_path: path.as_str().to_owned(),
                separator: '/',
            }
        }
    }
}

struct EndpointPathDisplay {
    components: Vec<String>,
    full_path: String,
    separator: char,
}

impl EndpointPathDisplay {
    fn tail(&self, depth: usize) -> String {
        if self.components.is_empty() || depth >= self.components.len() {
            return self.full_path.clone();
        }

        self.components[self.components.len() - depth..].join(&self.separator.to_string())
    }
}

fn endpoint_target_label(endpoint: &FileEndpoint, target_names: &FileTargetNameState) -> String {
    target_names.endpoint_detail(endpoint)
}

fn editor_visible_context_label(endpoint: &FileEndpoint, compact_target_label: &str) -> String {
    let target = match endpoint {
        FileEndpoint::Remote { .. } => compact_target_label
            .strip_prefix("SSH · ")
            .filter(|name| !name.is_empty())
            .unwrap_or(compact_target_label),
        _ => compact_target_label,
    };
    let path_display = endpoint_path_display(endpoint);
    let basename = path_display
        .components
        .last()
        .cloned()
        .unwrap_or(path_display.full_path);

    if target.is_empty() {
        basename
    } else if basename.is_empty() {
        target.to_owned()
    } else {
        format!("{target} · {basename}")
    }
}

fn endpoint_source_identity(endpoint: &FileEndpoint, target_names: &FileTargetNameState) -> String {
    target_names.display(endpoint).detail
}

impl Render for FileEditorWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        self.update_search_decoration_theme(theme, cx);
        if !self.embedded_navigation {
            schedule_active_tab_reveal_probe(
                window,
                cx.entity().clone(),
                self.tabs_scroll_handle.clone(),
            );
        }
        let tab_inputs = self
            .tabs()
            .iter()
            .map(|tab| (&tab.endpoint, tab.title.as_str()))
            .collect::<Vec<_>>();
        let tab_titles = disambiguated_tab_titles_with_names(&tab_inputs, &self.target_names);
        let tabs = self
            .tabs()
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let endpoint = tab.endpoint.clone();
                let active = self.active_endpoint() == Some(&tab.endpoint);
                let close_endpoint = endpoint.clone();
                let action_endpoint = endpoint.clone();
                let load_generation = tab.load_generation;
                let tab_workspace = cx.entity().clone();
                let tab_title = tab_titles
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| tab.title.clone());
                let display_title = if tab.dirty {
                    format!("● {tab_title}")
                } else {
                    tab_title
                };
                let target_label = endpoint_target_label(&tab.endpoint, &self.target_names);
                let tooltip_title = format!("{display_title}\n{target_label}");
                let accessibility_label =
                    crate::locale::text(format!("Open file {}, {}", display_title, target_label));
                let close_label =
                    crate::locale::text(format!("Close file {}, {}", display_title, target_label));
                div()
                    .id(format!("file-editor-tab-{index}"))
                    .debug_selector(move || format!("rr-file-editor-tab-{index}"))
                    .h_full()
                    .max_w(px(240.))
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_t_md()
                    .bg(if active {
                        theme.background
                    } else {
                        theme.panel
                    })
                    .text_color(if active {
                        theme.foreground
                    } else {
                        theme.muted
                    })
                    .cursor_pointer()
                    .aria_label(accessibility_label)
                    .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                        workspace.activate(endpoint.clone(), cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        editor_tab_context_menu(
                            menu,
                            tab_workspace.clone(),
                            action_endpoint.clone(),
                            load_generation,
                        )
                    })
                    .child(
                        div()
                            .id(format!("file-editor-tab-title-{index}"))
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .tooltip(move |window, cx| {
                                Tooltip::new(tooltip_title.clone()).build(window, cx)
                            })
                            .child(display_title),
                    )
                    .child(
                        icon_button(
                            format!("file-editor-close-{index}"),
                            IconName::Close,
                            close_label.clone(),
                        )
                        .tooltip(close_label)
                        .on_click(cx.listener(
                            move |workspace, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                workspace.request_close(close_endpoint.clone(), cx);
                            },
                        )),
                    )
            })
            .collect::<Vec<_>>();

        let active = self.active_tab().map(|tab| {
            (
                tab.endpoint.clone(),
                tab.error.clone(),
                tab.session
                    .as_ref()
                    .map(|session| (session.phase(), session.is_truncated(), tab.is_readonly())),
                tab.loading,
                tab.dirty,
                tab.save_operation
                    .as_ref()
                    .is_some_and(|operation| operation.cancel_requested()),
            )
        });
        let mut content = div()
            .id("file-editor-workspace")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.materials.shell)
            .text_color(theme.foreground);
        if !self.embedded_navigation {
            content = content
                .child(self.render_toolbar(self.save_toolbar_state(), theme, cx))
                .child(
                    div()
                        .id("file-editor-tabs-scroll")
                        .h(px(38.))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .bg(theme.panel)
                        .overflow_x_scroll()
                        .track_scroll(&self.tabs_scroll_handle)
                        .children(tabs),
                );
        }

        if self.search_visible() && self.active_tab().is_some_and(|tab| tab.editor.is_some()) {
            content = content.child(self.render_search_bar(theme, cx));
        }

        if let Some((endpoint, error, session_state, _loading, _dirty, _cancel_requested)) = active
        {
            let has_recovery_banner = session_state.is_some_and(|(phase, _, _)| {
                matches!(phase, EditorPhase::Conflict | EditorPhase::OutcomeUnknown)
            });
            if let Some(message) = error.filter(|_| !has_recovery_banner) {
                content = content.child(self.render_error_banner(
                    endpoint.clone(),
                    message,
                    session_state.is_none(),
                    theme,
                    cx,
                ));
            }
            if let Some((phase, truncated, readonly)) = session_state {
                if truncated {
                    content = content.child(
                        div()
                            .w_full()
                            .px_3()
                            .py_2()
                            .bg(theme.panel)
                            .text_color(theme.muted)
                            .child(crate::locale::text(
                                "The file exceeds 10 MiB. This incomplete view is read-only; use a file tool to handle the full file.",
                            )),
                    );
                } else if readonly {
                    content = content.child(
                        div()
                            .w_full()
                            .px_3()
                            .py_2()
                            .bg(theme.panel)
                            .text_color(theme.muted)
                            .child(crate::locale::text(
                                "This file is open read-only. You can still select and copy its contents.",
                            )),
                    );
                }
                if phase == EditorPhase::Conflict {
                    content = content.child(self.render_conflict_banner(endpoint, theme, cx));
                } else if phase == EditorPhase::OutcomeUnknown {
                    content = content.child(self.render_unknown_result_banner(endpoint, theme, cx));
                }
            }
        }

        content = content.child(self.render_editor_body(theme, cx));
        if let Some(status) = self.status() {
            content = content.child(
                div()
                    .w_full()
                    .h(px(28.))
                    .px_3()
                    .flex()
                    .items_center()
                    .bg(theme.panel)
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(status.to_owned()),
            );
        }
        content
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/editor_tab_labels.rs"]
mod tab_label_tests;

fn schedule_active_tab_reveal_probe(
    window: &mut Window,
    workspace_entity: Entity<FileEditorWorkspace>,
    scroll_handle: ScrollHandle,
) {
    window.on_next_frame(move |window, app| {
        let viewport_width = scroll_handle.bounds().size.width.as_f32();
        if viewport_width <= 0.0 {
            return;
        }

        let mut width_changed = false;
        workspace_entity.update(app, |workspace, cx| {
            let previous_width = workspace.last_tabs_viewport_width;
            let width_shrank = previous_width.is_some_and(|previous| viewport_width < previous);
            let viewport_changed =
                previous_width.is_some_and(|previous| (viewport_width - previous).abs() > 0.25);
            if previous_width.is_none() || viewport_changed {
                workspace.last_tabs_viewport_width = Some(viewport_width);
            }

            let active_endpoint = workspace.active_endpoint.clone();
            let active_index = active_endpoint.as_ref().and_then(|endpoint| {
                workspace
                    .tabs
                    .iter()
                    .position(|tab| &tab.endpoint == endpoint)
            });
            let active = active_endpoint.zip(active_index);
            let Some((endpoint, index)) = active else {
                workspace.last_tabs_auto_revealed = None;
                width_changed = viewport_changed;
                return;
            };

            let active_changed = workspace.last_tabs_auto_revealed.as_ref().is_none_or(
                |(previous_endpoint, previous_index)| {
                    previous_endpoint != &endpoint || *previous_index != index
                },
            );
            if (active_changed || width_shrank) && !tab_is_fully_visible(&scroll_handle, index) {
                scroll_handle.scroll_to_item(index);
                cx.notify();
            }
            workspace.last_tabs_auto_revealed = Some((endpoint, index));
            width_changed = viewport_changed;
        });

        if width_changed {
            schedule_active_tab_reveal_probe(window, workspace_entity, scroll_handle);
        }
    });
}

fn tab_is_fully_visible(scroll_handle: &ScrollHandle, index: usize) -> bool {
    let viewport = scroll_handle.bounds();
    let offset = scroll_handle.offset().x;
    scroll_handle.bounds_for_item(index).is_some_and(|tab| {
        tab.left() + offset >= viewport.left() && tab.right() + offset <= viewport.right()
    })
}

impl FileEditorWorkspace {
    fn save_toolbar_state(&self) -> SaveToolbarState {
        let active = self.active_tab().map(|tab| {
            (
                tab.session
                    .as_ref()
                    .map(|session| (session.phase(), session.is_truncated(), tab.is_readonly())),
                tab.loading,
                tab.dirty,
                tab.save_operation
                    .as_ref()
                    .is_some_and(|operation| operation.cancel_requested()),
            )
        });
        let can_save = active.as_ref().is_some_and(|(session, loading, dirty, _)| {
            *dirty
                && !*loading
                && session.is_some_and(|(phase, _, readonly)| {
                    !readonly
                        && phase != EditorPhase::Saving
                        && phase != EditorPhase::Conflict
                        && phase != EditorPhase::OutcomeUnknown
                })
        });
        let save_label = active
            .as_ref()
            .and_then(|(session, _, _, _)| *session)
            .map(|(phase, _, _)| match phase {
                EditorPhase::Saving => crate::locale::text("Saving…").to_string(),
                EditorPhase::Conflict => crate::locale::text("Save conflict").to_string(),
                EditorPhase::OutcomeUnknown => crate::locale::text("Result unknown").to_string(),
                EditorPhase::Failed => crate::locale::text("Retry save").to_string(),
                EditorPhase::Ready => crate::locale::text("Save").to_string(),
            })
            .unwrap_or_else(|| crate::locale::text("Save").to_string());
        let saving = active
            .as_ref()
            .and_then(|(session, _, _, _)| *session)
            .is_some_and(|(phase, _, _)| phase == EditorPhase::Saving);
        let reading = active.as_ref().is_some_and(|(_, loading, _, _)| *loading);
        let cancel_requested = active
            .as_ref()
            .is_some_and(|(_, _, _, requested)| *requested);
        let endpoint = self.active_tab().map(|tab| tab.endpoint.clone());

        SaveToolbarState {
            label: save_label,
            can_save,
            saving,
            reading,
            cancel_requested,
            endpoint,
        }
    }

    pub(crate) fn render_context_toolbar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = ThemeTokens::current(window, cx);
        self.render_toolbar(self.save_toolbar_state(), theme, cx)
            .into_any_element()
    }

    pub(crate) fn render_directory_context(
        &self,
        endpoint: &FileEndpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = ThemeTokens::current(window, cx);
        let target = self.target_names.display(endpoint);
        let path_label = editor_visible_context_label(endpoint, &target.compact);
        let tooltip_label = endpoint_target_label(endpoint, &self.target_names);
        div()
            .id("file-editor-directory-context")
            .debug_selector(|| "host-file-directory-context".into())
            .w_full()
            .h(theme.metrics.toolbar_height)
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(theme.materials.chrome)
            .child(
                div()
                    .id("file-editor-directory-path-label")
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .aria_label(tooltip_label.clone())
                    .tooltip(move |window, cx| {
                        Tooltip::new(tooltip_label.clone()).build(window, cx)
                    })
                    .child(path_label),
            )
            .into_any_element()
    }

    fn render_toolbar(
        &mut self,
        save: SaveToolbarState,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let SaveToolbarState {
            label: save_label,
            can_save,
            saving,
            reading,
            cancel_requested,
            endpoint: save_endpoint,
        } = save;
        let save_button = if saving {
            if let Some(endpoint) = save_endpoint {
                Button::new("file-editor-cancel-save")
                    .compact()
                    .flex_shrink_0()
                    .icon(gpui_kit::assets::IconName::X)
                    .label(if cancel_requested {
                        crate::locale::text("Waiting for save result…")
                    } else {
                        crate::locale::text("Cancel save")
                    })
                    .disabled(cancel_requested)
                    .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                        workspace.request_save_cancellation(&endpoint, cx);
                    }))
            } else {
                Button::new("file-editor-save")
                    .compact()
                    .primary()
                    .flex_shrink_0()
                    .icon(gpui_kit::assets::IconName::Save)
                    .label(save_label)
                    .disabled(true)
            }
        } else if reading {
            Button::new("file-editor-cancel-load")
                .debug_selector(|| "file-editor-cancel-load".into())
                .compact()
                .flex_shrink_0()
                .icon(IconName::Close)
                .label(crate::locale::text("Cancel read"))
                .disabled(save_endpoint.is_none())
                .tooltip(crate::locale::text(
                    "Reading the file. Cancelling keeps the current contents.",
                ))
                .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                    if let Some(endpoint) = save_endpoint.as_ref() {
                        workspace.cancel_load(endpoint.clone(), cx);
                    }
                }))
        } else {
            Button::new("file-editor-save")
                .debug_selector(|| "rr-file-editor-save".to_owned())
                .compact()
                .primary()
                .flex_shrink_0()
                .icon(gpui_kit::assets::IconName::Save)
                .label(save_label)
                .disabled(!can_save)
                .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                    workspace.save_active(SaveResolution::CompareRevision, false, false, cx);
                }))
        };
        let (path_label, target_accessibility_label) = self
            .active_tab()
            .map(|tab| {
                let compact_target_label = self.target_names.display(&tab.endpoint).compact;
                (
                    editor_visible_context_label(&tab.endpoint, &compact_target_label),
                    endpoint_target_label(&tab.endpoint, &self.target_names),
                )
            })
            .unwrap_or_else(|| {
                let placeholder = crate::locale::text("Open a file to start editing").to_string();
                (placeholder.clone(), placeholder)
            });
        let tooltip_label = target_accessibility_label.clone();
        div()
            .w_full()
            .h(theme.metrics.toolbar_height)
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(theme.materials.chrome)
            .child(
                div()
                    .id("file-editor-path-label")
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .aria_label(target_accessibility_label)
                    .tooltip(move |window, cx| Tooltip::new(tooltip_label.clone()).build(window, cx))
                    .child(path_label),
            )
            .child(save_button)
            .when(saving && cancel_requested, |toolbar| {
                toolbar.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.muted)
                        .child(crate::locale::text(
                            "Cancellation was requested; the app is waiting for the file operation's actual result.",
                        )),
                )
            })
    }

    fn render_search_bar(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let replace_disabled = !self.can_replace_match();
        let match_count = self
            .search_results
            .as_ref()
            .map_or(0, |results| results.total_matches());
        let has_matches = match_count > 0;
        let search_busy = self.search_activity != super::search::SearchActivity::Idle;
        let options = self.search_options;
        let replace_visible = self.replace_visible();
        let has_query = !self.search_query.is_empty();
        let search_has_error = self.search_error.is_some();
        let search_feedback_accessible_label = if self.search_activity
            == super::search::SearchActivity::Idle
            && has_query
            && has_matches
            && !search_has_error
        {
            let current = self.search_match_index.map_or(0, |index| index + 1);
            Some(crate::locale::text(format!(
                "Match {current} of {match_count}"
            )))
        } else {
            None
        };
        let search_feedback = match self.search_activity {
            super::search::SearchActivity::Scanning => Some(crate::locale::text("Searching…")),
            super::search::SearchActivity::Locating => Some(crate::locale::text("Locating match…")),
            super::search::SearchActivity::Replacing => {
                Some(crate::locale::text("Preparing replacement…"))
            }
            super::search::SearchActivity::Idle => {
                if let Some(error) = self.search_error.as_deref() {
                    Some(crate::locale::text(format!(
                        "Invalid regular expression: {error}"
                    )))
                } else if has_query && !has_matches {
                    Some(crate::locale::text("No matches"))
                } else if has_query {
                    let current = self.search_match_index.map_or(0, |index| index + 1);
                    Some(crate::locale::text(format!("{current}/{match_count}")))
                } else {
                    None
                }
            }
        };
        let replace_row = if replace_visible {
            Some(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(Input::new(self.replace_input()).flex_1().min_w(px(96.)))
                    .child(
                        Button::new("file-editor-replace-current")
                            .compact()
                            .flex_shrink_0()
                            .icon(gpui_kit::assets::IconName::Replace)
                            .label(crate::locale::text("Replace"))
                            .accessibility_label(crate::locale::text("Replace current match"))
                            .tooltip(crate::locale::text("Replace the current match"))
                            .disabled(replace_disabled)
                            .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| {
                                let replacement = workspace
                                    .replace_input()
                                    .update(cx, |state, _| state.value().to_string());
                                workspace.replace_current(replacement, window, cx);
                            })),
                    )
                    .child(
                        Button::new("file-editor-replace-all")
                            .compact()
                            .flex_shrink_0()
                            .icon(gpui_kit::assets::IconName::ReplaceAll)
                            .label(crate::locale::text("Replace all"))
                            .accessibility_label(crate::locale::text("Replace all matches"))
                            .tooltip(crate::locale::text("Replace every match"))
                            .disabled(replace_disabled)
                            .on_click(cx.listener(|workspace, _: &ClickEvent, window, cx| {
                                let replacement = workspace
                                    .replace_input()
                                    .update(cx, |state, _| state.value().to_string());
                                workspace.replace_all(replacement, window, cx);
                            })),
                    ),
            )
        } else {
            None
        };
        div()
            .w_full()
            .px_3()
            .py_1()
            .flex()
            .flex_col()
            .gap_1()
            .bg(theme.materials.chrome)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(Input::new(self.find_input()).flex_1().min_w(px(96.)))
                    .child(
                        icon_button(
                            "file-editor-previous-match",
                            IconName::ArrowUp,
                            crate::locale::text("Previous match"),
                        )
                        .tooltip(crate::locale::text("Previous match"))
                        .disabled(!has_matches || search_busy)
                        .on_click(cx.listener(
                            |workspace, _: &ClickEvent, _, cx| {
                                workspace.move_search(false, cx);
                            },
                        )),
                    )
                    .child(
                        icon_button(
                            "file-editor-next-match",
                            IconName::ArrowDown,
                            crate::locale::text("Next match"),
                        )
                        .tooltip(crate::locale::text("Next match"))
                        .disabled(!has_matches || search_busy)
                        .on_click(cx.listener(
                            |workspace, _: &ClickEvent, _, cx| {
                                workspace.move_search(true, cx);
                            },
                        )),
                    )
                    .child(
                        icon_button(
                            "file-editor-close-search",
                            IconName::Close,
                            crate::locale::text("Close find"),
                        )
                        .tooltip(crate::locale::text("Close find"))
                        .on_click(cx.listener(
                            |workspace, _: &ClickEvent, _, cx| {
                                workspace.close_search(cx);
                            },
                        )),
                    )
                    .child(
                        Button::new("file-editor-search-match-case")
                            .compact()
                            .flex_shrink_0()
                            .label(crate::locale::text("Aa"))
                            .accessibility_label(crate::locale::text("Match case"))
                            .selected(options.match_case)
                            .tooltip(crate::locale::text("Match case"))
                            .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                                workspace.toggle_search_option(EditorSearchOption::MatchCase, cx);
                            })),
                    )
                    .child(
                        Button::new("file-editor-search-whole-word")
                            .compact()
                            .flex_shrink_0()
                            .label(crate::locale::text("Word"))
                            .accessibility_label(crate::locale::text("Match whole word"))
                            .selected(options.whole_word)
                            .tooltip(crate::locale::text("Match whole word"))
                            .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                                workspace.toggle_search_option(EditorSearchOption::WholeWord, cx);
                            })),
                    )
                    .child(
                        Button::new("file-editor-search-regex")
                            .compact()
                            .flex_shrink_0()
                            .label(".*")
                            .accessibility_label(crate::locale::text("Use regular expressions"))
                            .selected(options.regex)
                            .tooltip(crate::locale::text("Use regular expressions"))
                            .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
                                workspace.toggle_search_option(EditorSearchOption::Regex, cx);
                            })),
                    )
                    .when_some(search_feedback, |row, feedback| {
                        row.child(
                            div()
                                .id("file-editor-search-feedback")
                                .role(gpui_kit::Role::Status)
                                .when_some(search_feedback_accessible_label, |status, label| {
                                    status.aria_label(label)
                                })
                                .px_1()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(if search_has_error {
                                    theme.error
                                } else {
                                    theme.muted
                                })
                                .child(feedback),
                        )
                    }),
            )
            .when_some(replace_row, |panel, row| panel.child(row))
            .on_key_down(cx.listener(|workspace, event, window, cx| {
                workspace.handle_key_down(event, window, cx);
            }))
    }

    fn render_error_banner(
        &mut self,
        endpoint: FileEndpoint,
        message: String,
        can_retry: bool,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let retry_endpoint = endpoint.clone();
        div()
            .w_full()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .items_start()
            .flex_shrink_0()
            .gap_2()
            .bg(theme.panel)
            .text_color(theme.error)
            .child(div().w_full().min_w(px(0.)).child(crate::locale::text(message)))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(can_retry, |actions| {
                        actions.child(
                            Button::new("file-editor-retry-open")
                                .compact()
                                .flex_shrink_0()
                                .icon(gpui_kit::assets::IconName::RefreshCw)
                                .label(crate::locale::text("Retry"))
                                .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                    workspace.open_file(retry_endpoint.clone(), cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("file-editor-close-failed")
                            .compact()
                            .flex_shrink_0()
                            .icon(gpui_kit::assets::IconName::X)
                            .label(crate::locale::text("Close file"))
                            .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                workspace.request_close(endpoint.clone(), cx);
                            })),
                    ),
            )
    }

    fn render_conflict_banner(
        &mut self,
        endpoint: FileEndpoint,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let reload_endpoint = endpoint.clone();
        div()
            .w_full()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .items_start()
            .flex_shrink_0()
            .gap_2()
            .bg(theme.panel)
            .text_color(theme.error)
            .child(div().w_full().min_w(px(0.)).child(crate::locale::text(
                "The remote file changed. Reload the latest version or explicitly confirm an overwrite.",
            )))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("file-editor-reload-conflict")
                            .debug_selector(|| "rr-file-editor-reload-conflict".to_owned())
                            .compact()
                            .flex_shrink_0()
                            .icon(gpui_kit::assets::IconName::RefreshCw)
                            .label(crate::locale::text("Reload remote"))
                            .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                workspace.request_reload(reload_endpoint.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new("file-editor-overwrite-conflict")
                            .compact()
                            .flex_shrink_0()
                            .icon(gpui_kit::assets::IconName::Save)
                            .label(crate::locale::text("Confirm overwrite…"))
                            .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                workspace.request_overwrite(endpoint.clone(), cx);
                            })),
                    ),
            )
    }

    fn render_unknown_result_banner(
        &mut self,
        endpoint: FileEndpoint,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .w_full()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .items_start()
            .flex_shrink_0()
            .gap_2()
            .bg(theme.panel)
            .text_color(theme.error)
            .child(div().w_full().min_w(px(0.)).child(crate::locale::text(
                "The save result is unconfirmed. Reload the file to check its current contents; saving will not be retried automatically.",
            )))
            .child(
                Button::new("file-editor-readback-unknown-save")
                    .compact()
                    .flex_shrink_0()
                    .icon(gpui_kit::assets::IconName::RefreshCw)
                    .label(crate::locale::text("Reload file…"))
                    .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                        workspace.request_reload(endpoint.clone(), cx);
                    })),
            )
    }

    fn render_editor_body(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.active_tab() else {
            return div()
                .id("file-editor-empty")
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted)
                .child(crate::locale::text("Open a text file from the file panel."))
                .into_any_element();
        };
        if let Some(editor) = &tab.editor {
            let readonly = self.confirmation().is_some() || tab.loading || tab.is_readonly();
            let endpoint = tab.endpoint.clone();
            let endpoint_for_key = endpoint.clone();
            let editor_focus = editor.read(cx).focus_handle(cx);
            let can_edit = !readonly
                && tab.session.as_ref().is_some_and(|session| {
                    !matches!(
                        session.phase(),
                        EditorPhase::Conflict | EditorPhase::OutcomeUnknown
                    )
                });
            let can_save = can_edit
                && tab.dirty
                && tab.session.as_ref().is_some_and(|session| {
                    matches!(session.phase(), EditorPhase::Ready | EditorPhase::Failed)
                });
            let workspace = cx.entity().clone();
            let pane = div()
                .id("file-editor-pane")
                .debug_selector(|| "file-editor-document".into())
                .flex_1()
                .w_full()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .bg(theme.code_surface())
                .on_key_down(cx.listener(move |workspace, event, window, cx| {
                    workspace.handle_key_down(event, window, cx);
                }))
                .child(
                    Editor::new(editor)
                        .h_full()
                        .w_full()
                        .text_size(theme.text_body)
                        .appearance(false)
                        .bordered(false)
                        .readonly(readonly)
                        .aria_label(crate::locale::text(format!(
                            "Edit file {}",
                            endpoint_title(&endpoint_for_key)
                        ))),
                );
            return pane
                .context_menu(move |menu, _, _| {
                    editor_context_menu(
                        menu,
                        editor_focus.clone(),
                        workspace.clone(),
                        can_edit,
                        can_save,
                    )
                })
                .into_any_element();
        }

        let message = if tab.loading {
            crate::locale::text("Reading file…").to_string()
        } else {
            crate::locale::text("Could not open file").to_string()
        };
        div()
            .id("file-editor-loading")
            .flex_1()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.muted)
            .child(crate::locale::text(message))
            .into_any_element()
    }
}
