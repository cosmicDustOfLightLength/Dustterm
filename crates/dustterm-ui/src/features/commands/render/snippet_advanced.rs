//! Editor for extra snippet data and context.

use gpui_kit::{
    ClickEvent, Context, IntoElement,
    assets::IconName,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        input::Input,
        menu::{DropdownMenu as _, PopupMenuItem},
        select::Select,
    },
    div,
    prelude::*,
    px,
};
use dustterm_domain::commands::{
    SnippetContextBindingKind, SnippetDefaultAction, SnippetRisk, SnippetScope,
};

use crate::theme::ThemeTokens;

use super::super::CommandsView;
use super::snippets::compact_snippet_field;

impl CommandsView {
    pub(super) fn render_snippet_scope_control(
        &mut self,
        theme: ThemeTokens,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let scope = self.snippet_scope;
        let scope_label = scope_label(scope);
        let disabled = !writable || self.snippet_saving;
        if self.compact_layout {
            return compact_snippet_field(
                Select::new(&self.snippet_scope_select)
                    .id("snippet-scope-select")
                    .w_full()
                    .placeholder(crate::locale::text("Choose scope"))
                    .accessibility_label(crate::locale::text("Scope"))
                    .disabled(disabled),
                theme,
            )
            .into_any_element();
        }
        let scope_view = cx.entity().clone();
        Button::new("snippet-scope-cycle")
            .compact()
            .ghost()
            .dropdown_caret(true)
            .label(crate::locale::text(format!("Scope · {scope_label}")))
            .disabled(disabled)
            .dropdown_menu(move |mut menu, _, _| {
                for (candidate, label) in [
                    (SnippetScope::Any, crate::locale::text("Any")),
                    (SnippetScope::Local, crate::locale::text("Local")),
                    (SnippetScope::Ssh, crate::locale::text("SSH")),
                ] {
                    let target = scope_view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(candidate == scope)
                            .on_click(move |_, window, app| {
                                target.update(app, |view, cx| {
                                    view.set_snippet_scope(candidate, cx);
                                    view.sync_snippet_editor_selects(window, cx);
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    pub(super) fn render_snippet_editor_metadata(
        &mut self,
        theme: ThemeTokens,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let saving = self.snippet_saving;
        if self.compact_layout {
            let disabled = !writable || saving;
            let context_bindings = self.render_snippet_context_bindings(theme, writable, true, cx);
            div()
                .id("snippet-editor-metadata")
                .w_full()
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_3()
                        .child(compact_field_label(
                            crate::locale::text("Category"),
                            compact_snippet_field(
                                Input::new(&self.snippet_category)
                                    .disabled(disabled)
                                    .w_full(),
                                theme,
                            ),
                            theme,
                        ))
                        .child(compact_field_label(
                            crate::locale::text("Risk"),
                            compact_snippet_field(
                                Select::new(&self.snippet_risk_select)
                                    .id("snippet-risk-select")
                                    .w_full()
                                    .placeholder(crate::locale::text("Choose risk"))
                                    .accessibility_label(crate::locale::text("Risk"))
                                    .disabled(disabled),
                                theme,
                            ),
                            theme,
                        ))
                        .child(compact_field_label(
                            crate::locale::text("Default action"),
                            compact_snippet_field(
                                Select::new(&self.snippet_default_action_select)
                                    .id("snippet-default-action-select")
                                    .w_full()
                                    .placeholder(crate::locale::text("Choose default action"))
                                    .accessibility_label(crate::locale::text("Default action"))
                                    .disabled(disabled),
                                theme,
                            ),
                            theme,
                        ))
                        .child(compact_field_label(
                            crate::locale::text("Sort order"),
                            compact_snippet_field(
                                Input::new(&self.snippet_sort_order)
                                    .disabled(disabled)
                                    .w_full(),
                                theme,
                            ),
                            theme,
                        )),
                )
                .child(context_bindings)
                .into_any_element()
        } else {
            div()
                .id("snippet-editor-metadata")
                .w_full()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_3()
                        .child(field_label(
                            crate::locale::text("Category"),
                            Input::new(&self.snippet_category)
                                .disabled(!writable || saving)
                                .w_full(),
                            theme,
                            false,
                        ))
                        .child(self.render_snippet_policy_controls(theme, writable, cx))
                        .child(field_label(
                            crate::locale::text("Sort order"),
                            Input::new(&self.snippet_sort_order)
                                .disabled(!writable || saving)
                                .w_full(),
                            theme,
                            false,
                        )),
                )
                .child(self.render_snippet_context_bindings(theme, writable, false, cx))
                .into_any_element()
        }
    }

    pub(super) fn render_snippet_editor_text_details(
        &self,
        theme: ThemeTokens,
        writable: bool,
    ) -> gpui_kit::AnyElement {
        let saving = self.snippet_saving;
        let compact_layout = self.compact_layout;
        let tags_label = if self.compact_layout {
            crate::locale::text("Tags")
        } else {
            crate::locale::text("Tags (comma separated)")
        };
        div()
            .id("snippet-editor-text-details")
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(field_label(
                crate::locale::text("Description"),
                Input::new(&self.snippet_description)
                    .disabled(!writable || saving)
                    .w_full()
                    .when(compact_layout, |input| compact_snippet_field(input, theme)),
                theme,
                compact_layout,
            ))
            .child(field_label(
                tags_label,
                Input::new(&self.snippet_tags)
                    .disabled(!writable || saving)
                    .w_full()
                    .when(compact_layout, |input| compact_snippet_field(input, theme)),
                theme,
                compact_layout,
            ))
            .into_any_element()
    }

    fn render_snippet_policy_controls(
        &mut self,
        theme: ThemeTokens,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let risk = self.snippet_risk;
        let action = self.snippet_default_action;
        let risk_label = risk_label(risk);
        let action_label = default_action_label(action);
        let disabled = !writable || self.snippet_saving;
        let risk_view = cx.entity().clone();
        let action_view = cx.entity().clone();
        div()
            .id("snippet-policy-controls")
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_color(theme.foreground)
            .child(
                Button::new("snippet-risk-cycle")
                    .compact()
                    .ghost()
                    .dropdown_caret(true)
                    .label(crate::locale::text(format!("Risk · {risk_label}")))
                    .disabled(disabled)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (candidate, label) in [
                            (SnippetRisk::Inspect, crate::locale::text("Inspect")),
                            (SnippetRisk::Change, crate::locale::text("Change")),
                            (SnippetRisk::Destructive, crate::locale::text("Destructive")),
                            (SnippetRisk::Unknown, crate::locale::text("Unknown")),
                        ] {
                            let target = risk_view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(candidate == risk)
                                    .on_click(move |_, window, app| {
                                        target.update(app, |view, cx| {
                                            view.set_snippet_risk(candidate, cx);
                                            view.sync_snippet_editor_selects(window, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("snippet-default-action-cycle")
                    .compact()
                    .ghost()
                    .dropdown_caret(true)
                    .label(crate::locale::text(format!(
                        "Default action · {action_label}"
                    )))
                    .disabled(disabled)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (candidate, label) in [
                            (
                                SnippetDefaultAction::Insert,
                                crate::locale::text("Insert into draft"),
                            ),
                            (SnippetDefaultAction::Run, crate::locale::text("Run")),
                        ] {
                            let target = action_view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(candidate == action)
                                    .on_click(move |_, window, app| {
                                        target.update(app, |view, cx| {
                                            view.set_snippet_default_action(candidate, cx);
                                            view.sync_snippet_editor_selects(window, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
    }

    fn render_snippet_context_bindings(
        &mut self,
        theme: ThemeTokens,
        writable: bool,
        compact_layout: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        if compact_layout {
            let kind = self
                .snippet_context_bindings
                .first()
                .map_or(SnippetContextBindingKind::Global, |binding| {
                    binding.binding.kind
                });
            let target = self
                .snippet_context_bindings
                .first()
                .filter(|_| kind != SnippetContextBindingKind::Global)
                .map(|binding| {
                    compact_field_label(
                        crate::locale::text("Binding target ID"),
                        compact_snippet_field(
                            Input::new(&binding.target_id)
                                .disabled(!writable || self.snippet_saving)
                                .w_full(),
                            theme,
                        ),
                        theme,
                    )
                    .into_any_element()
                });
            return div()
                .id("snippet-context-bindings")
                .w_full()
                .flex()
                .flex_wrap()
                .gap_3()
                .child(compact_field_label(
                    crate::locale::text("Context binding"),
                    compact_snippet_field(
                        Select::new(&self.snippet_context_select)
                            .id("snippet-context-binding-kind")
                            .w_full()
                            .placeholder(binding_kind_label(kind))
                            .accessibility_label(crate::locale::text("Context binding"))
                            .disabled(!writable || self.snippet_saving),
                        theme,
                    ),
                    theme,
                ))
                .when_some(target, |row, target| row.child(target))
                .into_any_element();
        }

        let bindings = self
            .snippet_context_bindings
            .iter()
            .enumerate()
            .map(|(index, binding)| {
                let kind = binding.binding.kind;
                let target_required = kind != SnippetContextBindingKind::Global;
                div()
                    .id(format!("snippet-context-binding-{index}"))
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(format!("snippet-context-binding-kind-{index}"))
                            .compact()
                            .label(binding_kind_label(kind))
                            .disabled(!writable || self.snippet_saving)
                            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                                view.cycle_snippet_context_binding(index, window, cx);
                            })),
                    )
                    .when(target_required, |row| {
                        row.child(
                            Input::new(&binding.target_id)
                                .disabled(!writable || self.snippet_saving)
                                .w_full(),
                        )
                    })
                    .child(
                        Button::new(format!("snippet-context-binding-remove-{index}"))
                            .compact()
                            .ghost()
                            .icon(IconName::Trash)
                            .label(crate::locale::text("Remove"))
                            .disabled(!writable || self.snippet_saving)
                            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                                view.remove_snippet_context_binding(index, window, cx);
                            })),
                    )
            })
            .collect::<Vec<_>>();
        let can_add = writable && !self.snippet_saving;

        div()
            .id("snippet-context-bindings")
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(theme.text_sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(crate::locale::text("Context bindings")),
                    )
                    .child(
                        Button::new("snippet-context-binding-add")
                            .compact()
                            .icon(IconName::Plus)
                            .label(crate::locale::text("Add binding"))
                            .disabled(!can_add)
                            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                                view.add_snippet_context_binding(window, cx);
                            })),
                    ),
            )
            .children(bindings)
            .when(
                bindings_is_empty(&self.snippet_context_bindings),
                |section| {
                    section.child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(crate::locale::text(
                                "Without bindings, the catalog default scope applies.",
                            )),
                    )
                },
            )
            .into_any_element()
    }
}

fn field_label(
    label: gpui_kit::SharedString,
    input: impl IntoElement,
    theme: ThemeTokens,
    compact_layout: bool,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(180.))
        .flex()
        .flex_col()
        .gap(theme.metrics.gap / 2.)
        .child(
            div()
                .text_size(theme.text_xs)
                .when(compact_layout, |label| {
                    label.font_weight(gpui_kit::FontWeight::NORMAL)
                })
                .text_color(theme.field_label)
                .child(label),
        )
        .child(input)
}

fn compact_field_label(
    label: gpui_kit::SharedString,
    input: impl IntoElement,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(250.))
        .max_w(px(310.))
        .flex()
        .flex_col()
        .gap(theme.metrics.gap / 2.)
        .child(
            div()
                .text_size(theme.text_xs)
                .font_weight(gpui_kit::FontWeight::NORMAL)
                .text_color(theme.field_label)
                .child(label),
        )
        .child(input)
}

fn binding_kind_label(kind: SnippetContextBindingKind) -> gpui_kit::SharedString {
    match kind {
        SnippetContextBindingKind::Global => crate::locale::text("Global"),
        SnippetContextBindingKind::Workspace => crate::locale::text("Workspace"),
        SnippetContextBindingKind::Host => crate::locale::text("Host"),
        SnippetContextBindingKind::HostGroup => crate::locale::text("Host group"),
    }
}

fn scope_label(scope: SnippetScope) -> gpui_kit::SharedString {
    match scope {
        SnippetScope::Any => crate::locale::text("Any"),
        SnippetScope::Local => crate::locale::text("Local"),
        SnippetScope::Ssh => crate::locale::text("SSH"),
    }
}

fn risk_label(risk: SnippetRisk) -> gpui_kit::SharedString {
    match risk {
        SnippetRisk::Inspect => crate::locale::text("Inspect"),
        SnippetRisk::Change => crate::locale::text("Change"),
        SnippetRisk::Destructive => crate::locale::text("Destructive"),
        SnippetRisk::Unknown => crate::locale::text("Unknown"),
    }
}

fn default_action_label(action: SnippetDefaultAction) -> gpui_kit::SharedString {
    match action {
        SnippetDefaultAction::Insert => crate::locale::text("Insert"),
        SnippetDefaultAction::Run => crate::locale::text("Run"),
    }
}

fn bindings_is_empty(bindings: &[super::super::SnippetContextBindingInput]) -> bool {
    bindings.is_empty()
}
