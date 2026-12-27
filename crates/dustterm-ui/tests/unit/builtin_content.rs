
use super::{BuiltinContentInput, render};
use gpui_kit::{IntoElement, div};

#[test]
fn registered_factories_render_only_their_matching_workspace() {
    for id in ["files", "sftpTransfer"] {
        assert!(
            render(
                id,
                BuiltinContentInput::Files {
                    view: div().into_any_element()
                }
            )
            .is_ok()
        );
    }
    for id in ["editor", "workspaceFile"] {
        assert!(
            render(
                id,
                BuiltinContentInput::WorkspaceFile {
                    view: div().into_any_element()
                }
            )
            .is_ok()
        );
    }
    assert!(
        render(
            "terminal",
            BuiltinContentInput::Terminal {
                view: div().into_any_element(),
                broadcast: None,
                inset: 4.0,
                inset_background: gpui_kit::transparent_black(),
            }
        )
        .is_ok()
    );
    for (id, input) in [
        (
            "commands",
            BuiltinContentInput::Commands {
                view: div().into_any_element(),
            },
        ),
        (
            "connections",
            BuiltinContentInput::Connections {
                view: div().into_any_element(),
            },
        ),
        (
            "preferences",
            BuiltinContentInput::Preferences {
                view: div().into_any_element(),
            },
        ),
    ] {
        assert!(render(id, input).is_ok());
    }
    assert!(
        render(
            "terminal",
            BuiltinContentInput::Files {
                view: div().into_any_element()
            }
        )
        .is_err()
    );
    assert!(
        render(
            "unknown",
            BuiltinContentInput::Files {
                view: div().into_any_element()
            }
        )
        .is_err()
    );
    assert!(
        render(
            "commands",
            BuiltinContentInput::Connections {
                view: div().into_any_element()
            },
        )
        .is_err()
    );
}

