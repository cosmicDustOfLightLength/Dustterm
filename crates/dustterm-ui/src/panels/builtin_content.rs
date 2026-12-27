//! Creates the built-in pages; their resources stay in the workspaces.

use gpui_kit::{AnyElement, Hsla, IntoElement, div, prelude::*, px};
use dustterm_application::{AppError, AppResult};

pub(crate) enum BuiltinContentInput {
    Terminal {
        view: AnyElement,
        broadcast: Option<AnyElement>,
        inset: f32,
        inset_background: Hsla,
    },
    Files {
        view: AnyElement,
    },
    WorkspaceFile {
        view: AnyElement,
    },
    Commands {
        view: AnyElement,
    },
    Connections {
        view: AnyElement,
    },
    Preferences {
        view: AnyElement,
    },
}

type BuiltinContentFactory = fn(BuiltinContentInput) -> AppResult<AnyElement>;

const FACTORIES: &[(&str, BuiltinContentFactory)] = &[
    ("terminal", render_terminal),
    ("files", render_files),
    ("sftpTransfer", render_files),
    ("editor", render_workspace_file),
    (
        "workspaceFile",
        render_workspace_file,
    ),
    ("commands", render_commands),
    (
        "connections",
        render_connections,
    ),
    (
        "preferences",
        render_preferences,
    ),
];

pub(crate) fn render(id: &str, input: BuiltinContentInput) -> AppResult<AnyElement> {
    let factory = FACTORIES
        .iter()
        .find_map(|(registered, factory)| (*registered == id).then_some(factory))
        .ok_or_else(|| AppError::not_found("The built-in content factory is unavailable"))?;
    factory(input)
}

fn render_terminal(input: BuiltinContentInput) -> AppResult<AnyElement> {
    let BuiltinContentInput::Terminal {
        view,
        broadcast,
        inset,
        inset_background,
    } = input
    else {
        return Err(AppError::invalid("The built-in terminal content input does not match"));
    };
    let has_broadcast = broadcast.is_some();
    Ok(div()
        .id("active-terminal-workspace")
        .size_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .flex_col()
        .when(has_broadcast && inset > 0.0, |container| {
            container.child(
                div()
                    .w_full()
                    .h(px(inset))
                    .flex_shrink_0()
                    .bg(inset_background),
            )
        })
        .children(broadcast)
        .child(
            div()
                .id("terminal-pane-region")
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .flex()
                .flex_col()
                .overflow_hidden()
                .when(inset > 0.0, |region| {
                    region.child(
                        div()
                            .w_full()
                            .h(px(inset))
                            .flex_shrink_0()
                            .bg(inset_background),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .min_h(px(0.))
                        .overflow_hidden()
                        .child(view),
                )
                .when(inset > 0.0, |region| {
                    region.child(
                        div()
                            .w_full()
                            .h(px(inset))
                            .flex_shrink_0()
                            .bg(inset_background),
                    )
                }),
        )
        .into_any_element())
}

fn render_files(input: BuiltinContentInput) -> AppResult<AnyElement> {
    let BuiltinContentInput::Files { view } = input else {
        return Err(AppError::invalid("The built-in file content input does not match"));
    };
    Ok(div()
        .id("files-workspace")
        .size_full()
        .child(view)
        .into_any_element())
}

fn render_workspace_file(input: BuiltinContentInput) -> AppResult<AnyElement> {
    let BuiltinContentInput::WorkspaceFile { view } = input else {
        return Err(AppError::invalid("The built-in workspace file input does not match"));
    };
    Ok(div()
        .id("editor-workspace")
        .size_full()
        .child(view)
        .into_any_element())
}

fn render_commands(input: BuiltinContentInput) -> AppResult<AnyElement> {
    let BuiltinContentInput::Commands { view } = input else {
        return Err(AppError::invalid("The built-in command page input does not match"));
    };
    Ok(div()
        .id("commands-workspace")
        .size_full()
        .child(view)
        .into_any_element())
}

fn render_connections(input: BuiltinContentInput) -> AppResult<AnyElement> {
    let BuiltinContentInput::Connections { view } = input else {
        return Err(AppError::invalid("The built-in connection page input does not match"));
    };
    Ok(div()
        .id("connections-workspace")
        .size_full()
        .child(view)
        .into_any_element())
}

fn render_preferences(input: BuiltinContentInput) -> AppResult<AnyElement> {
    let BuiltinContentInput::Preferences { view } = input else {
        return Err(AppError::invalid("The built-in settings page input does not match"));
    };
    Ok(view)
}

#[cfg(test)]
#[path = "../../tests/unit/builtin_content.rs"]
mod tests;
