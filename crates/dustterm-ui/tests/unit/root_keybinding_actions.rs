
use super::super::workspace_close::workspace_tab_activation_accepted;
use super::{adjacent_workspace_tab_id, clear_scrollback_error_status};
use crate::features::{
    workspace_controller::WorkspaceControllerEffect,
    workspace_tabs::{
        WorkspaceTabEvent, WorkspaceTabKind, WorkspaceTabProjection,
        append_shared_sftp_workbench_projection,
    },
};
use gpui_kit::SharedString;
use dustterm_application::PublicErrorCode;
use dustterm_domain::identity::TabId;

fn projection(id: &str, kind: WorkspaceTabKind, group_id: Option<&str>) -> WorkspaceTabProjection {
    WorkspaceTabProjection {
        id: TabId::parse(id).expect("valid tab id"),
        title: SharedString::from(id.to_owned()),
        group_id: group_id.map(str::to_owned),
        active: false,
        kind,
        layout: None,
        icon: None,
        host: None,
    }
}

#[test]
fn adjacent_tab_cycle_uses_all_projected_kinds_and_wraps() {
    let tabs = vec![
        projection("terminal", WorkspaceTabKind::Terminal, None),
        projection("file", WorkspaceTabKind::WorkspaceFile, None),
        projection("transfer", WorkspaceTabKind::SftpTransfer, None),
        projection(
            "future",
            WorkspaceTabKind::Unsupported(SharedString::from("future")),
            None,
        ),
        projection("workbench", WorkspaceTabKind::SftpWorkbench, None),
    ];
    let ids = tabs.iter().map(|tab| tab.id.clone()).collect::<Vec<_>>();

    for index in 0..ids.len() {
        assert_eq!(
            adjacent_workspace_tab_id(&tabs, Some(&ids[index]), false),
            Some(ids[(index + 1) % ids.len()].clone())
        );
        assert_eq!(
            adjacent_workspace_tab_id(&tabs, Some(&ids[index]), true),
            Some(ids[(index + ids.len() - 1) % ids.len()].clone())
        );
    }
}

#[test]
fn adjacent_tab_cycle_starts_at_projection_edge_without_active_id() {
    let tabs = vec![
        projection("first", WorkspaceTabKind::WorkspaceFile, None),
        projection("last", WorkspaceTabKind::Terminal, None),
    ];

    assert_eq!(
        adjacent_workspace_tab_id(&tabs, None, false),
        Some(TabId::parse("first").unwrap())
    );
    assert_eq!(
        adjacent_workspace_tab_id(&tabs, None, true),
        Some(TabId::parse("last").unwrap())
    );
}

#[test]
fn adjacent_tab_cycle_tracks_visible_workbench_selection() {
    let workbench_id = TabId::parse("workbench").unwrap();
    let mut persistent_active = vec![projection("terminal", WorkspaceTabKind::Terminal, None)];
    persistent_active[0].active = true;
    assert!(append_shared_sftp_workbench_projection(
        &mut persistent_active,
        &workbench_id,
        false,
    ));
    assert_eq!(
        adjacent_workspace_tab_id(
            &persistent_active,
            Some(&TabId::parse("terminal").unwrap()),
            false,
        ),
        Some(workbench_id.clone())
    );
    assert!(!persistent_active[1].active);

    let mut workbench_active = vec![projection("terminal", WorkspaceTabKind::Terminal, None)];
    workbench_active[0].active = true;
    assert!(append_shared_sftp_workbench_projection(
        &mut workbench_active,
        &workbench_id,
        true,
    ));
    assert!(!workbench_active[0].active);
    assert!(workbench_active[1].active);
    assert_eq!(
        adjacent_workspace_tab_id(&workbench_active, Some(&workbench_id), false),
        Some(TabId::parse("terminal").unwrap())
    );
}

#[test]
fn adjacent_tab_cycle_keeps_collapsed_group_members_in_projection_order() {
    let tabs = vec![
        projection("before", WorkspaceTabKind::Terminal, None),
        projection(
            "hidden-member",
            WorkspaceTabKind::WorkspaceFile,
            Some("collapsed"),
        ),
        projection("after", WorkspaceTabKind::SftpTransfer, None),
    ];

    assert_eq!(
        adjacent_workspace_tab_id(&tabs, Some(&TabId::parse("hidden-member").unwrap()), false,),
        Some(TabId::parse("after").unwrap())
    );
}

#[test]
fn adjacent_tab_cycle_handles_empty_and_single_projection() {
    assert_eq!(adjacent_workspace_tab_id(&[], None, false), None);

    let tabs = vec![projection("only", WorkspaceTabKind::SftpWorkbench, None)];
    let only = TabId::parse("only").unwrap();
    assert_eq!(
        adjacent_workspace_tab_id(&tabs, Some(&only), false),
        Some(only.clone())
    );
    assert_eq!(adjacent_workspace_tab_id(&tabs, None, true), Some(only));
}

#[test]
fn rejected_activation_does_not_authorize_root_navigation() {
    let event = WorkspaceTabEvent::Activate(TabId::parse("target").unwrap());
    let rejected = Err::<WorkspaceControllerEffect, ()>(());

    assert!(!workspace_tab_activation_accepted(&event, Some(&rejected)));
    assert!(!workspace_tab_activation_accepted::<()>(&event, None));
}

#[test]
fn accepted_activation_authorizes_root_navigation_for_unchanged_and_changed() {
    let event = WorkspaceTabEvent::Activate(TabId::parse("target").unwrap());
    let unchanged = Ok::<WorkspaceControllerEffect, ()>(WorkspaceControllerEffect::Unchanged);
    let changed =
        Ok::<WorkspaceControllerEffect, ()>(WorkspaceControllerEffect::Changed { generation: 1 });

    assert!(workspace_tab_activation_accepted(&event, Some(&unchanged)));
    assert!(workspace_tab_activation_accepted(&event, Some(&changed)));
}

#[test]
fn clear_scrollback_error_status_maps_public_error_codes_to_localized_copy() {
    for code in [
        PublicErrorCode::Cancelled,
        PublicErrorCode::Conflict,
        PublicErrorCode::NotFound,
        PublicErrorCode::Unsupported,
        PublicErrorCode::Infrastructure,
    ] {
        let message = clear_scrollback_error_status(code);
        assert!(!message.trim().is_empty(), "{code:?} must have status copy");
        assert!(
            !message.contains("clear_scrollback_cancelled"),
            "{code:?} must not leak internal reason tokens"
        );
    }
}
