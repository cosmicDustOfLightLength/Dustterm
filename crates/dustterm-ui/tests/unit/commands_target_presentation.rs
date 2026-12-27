
use super::CommandsTargetPresentation;
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};

fn binding(
    session_id: SessionId,
    tab_id: TabId,
    pane_id: PaneId,
    generation: u64,
) -> UiSessionBinding {
    UiSessionBinding {
        session_id,
        owner: SessionOwner::Ui { tab_id, pane_id },
        session_generation: generation,
    }
}

#[test]
fn label_is_available_only_for_its_exact_binding_generation() {
    let captured = binding(SessionId::new(), TabId::new(), PaneId::new(), 4);
    let presentation = CommandsTargetPresentation {
        binding: captured.clone(),
        label: "Workspace · PowerShell".to_owned(),
    };

    assert_eq!(
        presentation.label_for_binding(Some(&captured)),
        Some("Workspace · PowerShell")
    );

    let SessionOwner::Ui { tab_id, pane_id } = &captured.owner else {
        unreachable!("fixture uses UI ownership");
    };
    let reconnected = binding(
        captured.session_id.clone(),
        tab_id.clone(),
        pane_id.clone(),
        5,
    );
    assert!(
        presentation.label_for_binding(Some(&reconnected)).is_none(),
        "a new handler generation must not inherit the old target label"
    );
    assert!(presentation.label_for_binding(None).is_none());
}
