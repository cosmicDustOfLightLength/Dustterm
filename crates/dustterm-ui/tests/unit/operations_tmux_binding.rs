
#[path = "../support/operations_ports.rs"]
mod ports;

use std::sync::Arc;

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_application::{ApplicationTaskExecutor, operations::TmuxCapability};
use dustterm_domain::{
    identity::{HostId, PaneId, SessionId, TabId},
    operations::{TmuxPaneCapture, TmuxSession},
    sessions::SessionOwner,
};
use tokio_util::sync::CancellationToken;

use super::{
    OperationsSection, OperationsView, TmuxAttachTarget, TmuxAttachTerminalBinding,
    TmuxDetachIntent, TmuxDetailState, TmuxMutationIdentity, TmuxSnapshot, ToolRailOperationTarget,
    state::SectionPhase,
};

fn panel(app: &mut TestAppContext) -> (tokio::runtime::Runtime, Entity<OperationsView>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tmux binding test runtime");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let operations = ports::operations_service();
    let view =
        app.new(|_| OperationsView::new_panel(operations, executor, OperationsSection::Tmux));
    (runtime, view)
}

fn panel_with_commands(
    app: &mut TestAppContext,
    script: ports::TmuxCommandScript,
) -> (tokio::runtime::Runtime, Entity<OperationsView>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tmux command test runtime");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let operations = ports::operations_service_with_commands(Arc::new(script));
    let view =
        app.new(|_| OperationsView::new_panel(operations, executor, OperationsSection::Tmux));
    (runtime, view)
}

fn dashboard_with_commands(
    app: &mut TestAppContext,
    script: ports::TmuxCommandScript,
) -> (tokio::runtime::Runtime, Entity<OperationsView>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tmux dashboard test runtime");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let operations = ports::operations_service_with_commands(Arc::new(script));
    let view = app.new(|_| OperationsView::new(operations, executor));
    (runtime, view)
}

fn pump(app: &mut TestAppContext, runtime: &tokio::runtime::Runtime) {
    for _ in 0..12 {
        app.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
}

fn pump_until(
    app: &mut TestAppContext,
    runtime: &tokio::runtime::Runtime,
    view: &Entity<OperationsView>,
    mut done: impl FnMut(&OperationsView) -> bool,
) {
    for _ in 0..200 {
        app.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
        if view.update(app, |view, _| done(view)) {
            return;
        }
    }
    panic!("production tmux async receipt did not reach the expected state");
}

fn tmux_session_with_identity(
    id: &str,
    name: &str,
    target_ref: &str,
    created_at: u64,
) -> TmuxSession {
    TmuxSession {
        id: id.to_owned(),
        name: name.to_owned(),
        attached: false,
        clients: 0,
        windows: 1,
        current_path: None,
        created_at: Some(created_at),
        activity_at: Some(created_at),
        target_ref: target_ref.to_owned(),
    }
}

fn prepared_local_panel(
    app: &mut TestAppContext,
    script: ports::TmuxCommandScript,
    profile_id: Option<&str>,
) -> (
    tokio::runtime::Runtime,
    Entity<OperationsView>,
    TabId,
    TmuxAttachTerminalBinding,
) {
    prepared_local_panel_with_service(app, script, profile_id, None)
}

fn prepared_local_panel_with_service(
    app: &mut TestAppContext,
    script: ports::TmuxCommandScript,
    profile_id: Option<&str>,
    local_hosts: Option<Vec<ports::ManagedLocalHost>>,
) -> (
    tokio::runtime::Runtime,
    Entity<OperationsView>,
    TabId,
    TmuxAttachTerminalBinding,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tmux command test runtime");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let operations = match local_hosts {
        Some(hosts) => ports::operations_service_with_local_hosts(Arc::new(script), hosts),
        None => ports::operations_service_with_commands(Arc::new(script)),
    };
    let view =
        app.new(|_| OperationsView::new_panel(operations, executor, OperationsSection::Tmux));
    let tab_id = TabId::new();
    let attach = binding(&tab_id, None, profile_id, PaneId::new());
    view.update(app, |view, _| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Local);
        view.tmux_attach_binding = Some(attach.clone());
    });
    (runtime, view, tab_id, attach)
}

fn seed_kill_and_switch_pane(
    view: &mut OperationsView,
    target_ref: &str,
    next: &TmuxAttachTerminalBinding,
    cx: &mut gpui_kit::Context<OperationsView>,
) {
    let session = tmux_session_with_identity("$1", "work", target_ref, 100);
    let ready = view.tmux.begin(view.target_generation);
    assert!(view.tmux.complete(
        &ready,
        Ok(TmuxSnapshot {
            capability: TmuxCapability {
                target_ref: target_ref.to_owned(),
                available: true,
                version: Some("tmux 3.4".to_owned()),
                reason: None,
            },
            sessions: vec![session.clone()],
        }),
    ));
    view.tmux_details = TmuxDetailState {
        session_id: Some("$1".to_owned()),
        session_name: Some("work".to_owned()),
        windows: Some(Vec::new()),
        panes: Some(Vec::new()),
        capture: Some(TmuxPaneCapture {
            pane_id: "%1".to_owned(),
            text: "killed capture".to_owned(),
            captured_lines: 1,
            truncated: false,
        }),
        generation: 7,
        ..TmuxDetailState::default()
    };
    view.tmux_current_session_id = Some("$1".to_owned());
    view.tmux_current_session_name = Some("work".to_owned());
    let target = view.tmux_target();
    view.tmux_dialog_context = Some((target, view.tmux_view_generation));
    view.tmux_dialog_session = Some(session);
    view.tmux_pending_kill = Some("$1".to_owned());

    view.kill_tmux_session("$1".to_owned(), cx);
    assert!(view.busy, "kill must be accepted by production gate");
    view.set_tmux_attach_binding(Some(next.clone()), cx);
}

fn binding(
    tab_id: &TabId,
    host_id: Option<&HostId>,
    profile_id: Option<&str>,
    pane_id: PaneId,
) -> TmuxAttachTerminalBinding {
    TmuxAttachTerminalBinding {
        pane_id: pane_id.clone(),
        target: host_id.map_or_else(
            || TmuxAttachTarget::Local {
                profile_id: profile_id.map(str::to_owned),
            },
            |host_id| TmuxAttachTarget::Ssh {
                host_id: host_id.clone(),
            },
        ),
        binding: UiSessionBinding {
            session_id: SessionId::new(),
            owner: SessionOwner::Ui {
                tab_id: tab_id.clone(),
                pane_id,
            },
            session_generation: 4,
        },
        working_directory: None,
    }
}

fn tmux_session(id: &str, name: &str, target_ref: &str) -> TmuxSession {
    TmuxSession {
        id: id.to_owned(),
        name: name.to_owned(),
        attached: false,
        clients: 0,
        windows: 1,
        current_path: None,
        created_at: None,
        activity_at: None,
        target_ref: target_ref.to_owned(),
    }
}

fn tmux_snapshot(session_id: &str, name: &str, target_ref: &str) -> TmuxSnapshot {
    TmuxSnapshot {
        capability: TmuxCapability {
            target_ref: target_ref.to_owned(),
            available: true,
            version: Some("3.4".to_owned()),
            reason: None,
        },
        sessions: vec![tmux_session(session_id, name, target_ref)],
    }
}

fn capture_text(view: &OperationsView) -> Option<&str> {
    view.tmux_details
        .capture
        .as_ref()
        .map(|capture| capture.text.as_str())
}

#[gpui_kit::test]
fn same_tab_pane_switch_on_same_host_preserves_tmux_reads(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let (_runtime, view) = panel(app);
    let tab_id = TabId::new();
    let host_id = HostId::new();
    let previous = binding(&tab_id, Some(&host_id), None, PaneId::new());
    let next = binding(&tab_id, Some(&host_id), None, PaneId::new());
    let target = previous.target.to_tmux_target();
    assert_eq!(target, next.target.to_tmux_target());
    assert_ne!(previous.pane_id, next.pane_id);

    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Ssh {
            host_id: host_id.clone(),
        });
        view.tmux_attach_binding = Some(previous.clone());

        let ready = view.tmux.begin(view.target_generation);
        assert!(
            view.tmux
                .complete(&ready, Ok(tmux_snapshot("$1", "work", "ssh-fixture:work")),)
        );
        let detail_cancellation = CancellationToken::new();
        view.tmux_details = TmuxDetailState {
            session_id: Some("$1".to_owned()),
            session_name: Some("work".to_owned()),
            windows: Some(Vec::new()),
            windows_loading: true,
            panes: Some(Vec::new()),
            panes_loading: true,
            capture: Some(TmuxPaneCapture {
                pane_id: "%1".to_owned(),
                text: "last capture".to_owned(),
                captured_lines: 1,
                truncated: false,
            }),
            generation: 7,
            cancellation: Some(detail_cancellation.clone()),
            ..TmuxDetailState::default()
        };
        view.tmux_detach_pending = Some(TmuxDetachIntent {
            target: target.clone(),
            terminal: previous.clone(),
        });
        view.tmux_dialog_context = Some((target.clone(), view.tmux_view_generation));
        view.tmux_dialog_session = Some(tmux_session("$1", "work", "ssh-fixture:work"));
        view.tmux_pending_kill = Some("$1".to_owned());
        view.tmux_rename_target = Some("$1".to_owned());
        view.tmux_create_form_open = true;
        view.tmux_create_cwd_snapshot = Some(Some("/tmp".to_owned()));
        view.status = Some("old status".to_owned());

        let target_generation = view.target_generation;
        let view_generation = view.tmux_view_generation;
        let details_generation = view.tmux_details.generation;
        let in_flight = view.tmux.begin(view.target_generation);
        let in_flight_cancellation = in_flight.cancellation.clone();
        assert_eq!(view.tmux.phase(), SectionPhase::Loading);
        assert!(view.tmux.is_current(&in_flight));
        assert!(!in_flight_cancellation.is_cancelled());

        view.set_tmux_attach_binding(Some(next.clone()), cx);

        assert_eq!(view.tmux_attach_binding.as_ref(), Some(&next));
        assert_eq!(view.target_generation, target_generation);
        assert_eq!(
            view.tmux_view_generation,
            view_generation.wrapping_add(1).max(1)
        );
        assert_eq!(view.tmux.phase(), SectionPhase::Loading);
        assert_eq!(
            view.tmux
                .data()
                .and_then(|snapshot| snapshot.sessions.first())
                .map(|session| session.id.as_str()),
            Some("$1")
        );
        assert_eq!(view.tmux_details.session_id.as_deref(), Some("$1"));
        assert_eq!(view.tmux_details.generation, details_generation);
        assert_eq!(capture_text(view), Some("last capture"));
        assert!(view.tmux_details.windows_loading);
        assert!(view.tmux_details.panes_loading);
        assert!(!detail_cancellation.is_cancelled());
        assert!(view.tmux_detach_pending.is_none());
        assert!(view.tmux_dialog_context.is_none());
        assert!(view.tmux_dialog_session.is_none());
        assert!(view.tmux_pending_kill.is_none());
        assert!(view.tmux_rename_target.is_none());
        assert!(!view.tmux_create_form_open);
        assert!(view.tmux_create_cwd_snapshot.is_none());
        assert!(view.status.is_none());
        assert!(view.tmux.is_current(&in_flight));
        assert!(!in_flight_cancellation.is_cancelled());

        assert!(view.tmux.complete(
            &in_flight,
            Ok(tmux_snapshot("$2", "next", "ssh-fixture:next")),
        ));
        assert_eq!(view.tmux.phase(), SectionPhase::Ready);
        assert_eq!(
            view.tmux
                .data()
                .and_then(|snapshot| snapshot.sessions.first())
                .map(|session| session.id.as_str()),
            Some("$2")
        );
    });
}

#[gpui_kit::test]
fn target_change_discards_old_tmux_values_and_rejects_stale_receipt(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let (_runtime, view) = panel(app);
    let tab_id = TabId::new();
    let previous = binding(&tab_id, None, Some("alpha"), PaneId::new());
    let next = binding(&tab_id, None, Some("beta"), PaneId::new());
    let previous_target = previous.target.to_tmux_target();
    let next_target = next.target.to_tmux_target();
    assert_ne!(previous_target, next_target);

    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Local);
        view.tmux_attach_binding = Some(previous.clone());

        let old = view.tmux.begin(view.target_generation);
        assert!(
            view.tmux
                .complete(&old, Ok(tmux_snapshot("$old", "old", "local:alpha")),)
        );
        let detail_cancellation = CancellationToken::new();
        view.tmux_details = TmuxDetailState {
            session_id: Some("$old".to_owned()),
            session_name: Some("old".to_owned()),
            windows: Some(Vec::new()),
            windows_loading: true,
            panes: Some(Vec::new()),
            panes_loading: true,
            capture: Some(TmuxPaneCapture {
                pane_id: "%old".to_owned(),
                text: "old capture".to_owned(),
                captured_lines: 1,
                truncated: false,
            }),
            generation: 9,
            cancellation: Some(detail_cancellation.clone()),
            ..TmuxDetailState::default()
        };
        view.tmux_detach_pending = Some(TmuxDetachIntent {
            target: previous_target.clone(),
            terminal: previous.clone(),
        });
        view.tmux_dialog_context = Some((previous_target.clone(), view.tmux_view_generation));
        view.tmux_dialog_session = Some(tmux_session("$old", "old", "local:alpha"));
        view.tmux_pending_kill = Some("$old".to_owned());
        view.tmux_rename_target = Some("$old".to_owned());
        view.tmux_create_form_open = true;
        view.tmux_create_cwd_snapshot = Some(Some("/old".to_owned()));
        view.status = Some("old status".to_owned());

        let old_in_flight = view.tmux.begin(view.target_generation);
        let old_in_flight_cancellation = old_in_flight.cancellation.clone();
        assert!(view.tmux.is_current(&old_in_flight));
        assert!(!old_in_flight_cancellation.is_cancelled());

        let target_generation = view.target_generation;
        let view_generation = view.tmux_view_generation;
        let details_generation = view.tmux_details.generation;

        view.set_tmux_attach_binding(Some(next.clone()), cx);

        assert_eq!(view.tmux_attach_binding.as_ref(), Some(&next));
        assert_eq!(
            view.target_generation,
            target_generation.wrapping_add(1).max(1)
        );
        assert_eq!(
            view.tmux_view_generation,
            view_generation.wrapping_add(1).max(1)
        );
        assert_eq!(view.tmux.phase(), SectionPhase::Loading);
        assert!(view.tmux.data().is_none());
        assert!(view.tmux_details.session_id.is_none());
        assert!(view.tmux_details.session_name.is_none());
        assert!(view.tmux_details.windows.is_none());
        assert!(view.tmux_details.panes.is_none());
        assert!(view.tmux_details.capture.is_none());
        assert_eq!(
            view.tmux_details.generation,
            details_generation.wrapping_add(2).max(1)
        );
        assert!(detail_cancellation.is_cancelled());
        assert!(view.tmux_detach_pending.is_none());
        assert!(view.tmux_dialog_context.is_none());
        assert!(view.tmux_dialog_session.is_none());
        assert!(view.tmux_pending_kill.is_none());
        assert!(view.tmux_rename_target.is_none());
        assert!(!view.tmux_create_form_open);
        assert!(view.tmux_create_cwd_snapshot.is_none());
        assert!(view.status.is_none());

        assert!(!view.tmux.is_current(&old_in_flight));
        assert!(old_in_flight_cancellation.is_cancelled());
        assert!(!view.tmux.complete(
            &old_in_flight,
            Ok(tmux_snapshot("$stale", "stale", "local:alpha")),
        ));
        assert!(view.tmux.data().is_none());
        assert_eq!(view.tmux.phase(), SectionPhase::Loading);
    });
}

#[gpui_kit::test]
fn ssh_host_switch_then_binding_uses_production_order(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let (_runtime, view) = panel(app);
    let tab_id = TabId::new();
    let old_host = HostId::new();
    let new_host = HostId::new();
    let previous = binding(&tab_id, Some(&old_host), None, PaneId::new());
    let next = binding(&tab_id, Some(&new_host), None, PaneId::new());

    view.update(app, |view, cx| {
        view.active = false;
        view.initialized = false;
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: old_host.clone(),
            },
            cx,
        );
        view.tmux_attach_binding = Some(previous.clone());

        let old = view.tmux.begin(view.target_generation);
        assert!(
            view.tmux
                .complete(&old, Ok(tmux_snapshot("$old", "old", "ssh-old:old")),)
        );
        let detail_cancellation = CancellationToken::new();
        view.tmux_details = TmuxDetailState {
            session_id: Some("$old".to_owned()),
            session_name: Some("old".to_owned()),
            windows: Some(Vec::new()),
            windows_loading: true,
            panes: Some(Vec::new()),
            panes_loading: true,
            capture: Some(TmuxPaneCapture {
                pane_id: "%old".to_owned(),
                text: "old capture".to_owned(),
                captured_lines: 1,
                truncated: false,
            }),
            generation: 11,
            cancellation: Some(detail_cancellation.clone()),
            ..TmuxDetailState::default()
        };
        let previous_target = previous.target.to_tmux_target();
        view.tmux_detach_pending = Some(TmuxDetachIntent {
            target: previous_target.clone(),
            terminal: previous.clone(),
        });
        view.tmux_dialog_context = Some((previous_target, view.tmux_view_generation));
        view.tmux_dialog_session = Some(tmux_session("$old", "old", "ssh-old:old"));
        view.tmux_pending_kill = Some("$old".to_owned());
        view.tmux_rename_target = Some("$old".to_owned());
        view.tmux_create_form_open = true;
        view.tmux_create_cwd_snapshot = Some(Some("/old".to_owned()));
        view.status = Some("old status".to_owned());
        let old_in_flight = view.tmux.begin(view.target_generation);
        let old_in_flight_cancellation = old_in_flight.cancellation.clone();
        assert!(view.tmux.is_current(&old_in_flight));
        assert!(!old_in_flight_cancellation.is_cancelled());

        view.active = true;
        view.initialized = true;
        let target_generation = view.target_generation;
        let view_generation = view.tmux_view_generation;
        let details_generation = view.tmux_details.generation;

        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: new_host.clone(),
            },
            cx,
        );

        assert_eq!(
            view.tool_rail_target,
            Some(ToolRailOperationTarget::Ssh {
                host_id: new_host.clone(),
            })
        );
        assert_eq!(
            view.target_generation,
            target_generation.wrapping_add(1).max(1)
        );
        assert_eq!(
            view.tmux_view_generation,
            view_generation.wrapping_add(1).max(1)
        );
        assert_eq!(view.tmux.phase(), SectionPhase::Loading);
        assert!(view.tmux.data().is_none());
        assert!(view.tmux_details.session_id.is_none());
        assert!(view.tmux_details.capture.is_none());
        assert_eq!(
            view.tmux_details.generation,
            details_generation.wrapping_add(2).max(1)
        );
        assert!(detail_cancellation.is_cancelled());
        assert!(view.tmux_detach_pending.is_none());
        assert!(view.tmux_dialog_context.is_none());
        assert!(view.status.is_none());
        assert!(!view.tmux.is_current(&old_in_flight));
        assert!(old_in_flight_cancellation.is_cancelled());
        assert!(!view.tmux.complete(
            &old_in_flight,
            Ok(tmux_snapshot("$old", "old", "ssh-old:old")),
        ));
        assert!(view.tmux.data().is_none());
        let in_flight_request_id = view.tmux.acceptance_request_id();

        let target_generation = view.target_generation;
        let view_generation = view.tmux_view_generation;
        let details_generation = view.tmux_details.generation;

        view.set_tmux_attach_binding(Some(next.clone()), cx);

        assert_eq!(view.tmux_attach_binding.as_ref(), Some(&next));
        assert_eq!(view.target_generation, target_generation);
        assert_eq!(
            view.tmux_view_generation,
            view_generation.wrapping_add(1).max(1)
        );
        assert_eq!(view.tmux.phase(), SectionPhase::Loading);
        assert!(view.tmux.data().is_none());
        assert!(view.tmux_details.session_id.is_none());
        assert!(view.tmux_details.capture.is_none());
        assert_eq!(view.tmux_details.generation, details_generation);
        assert!(view.tmux_detach_pending.is_none());
        assert!(view.tmux_dialog_context.is_none());
        assert!(view.status.is_none());
        assert_eq!(view.tmux.acceptance_request_id(), in_flight_request_id);
    });
}

#[gpui_kit::test]
fn async_probe_only_unavailable_keeps_dirty_until_real_list(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Unavailable);
    let (runtime, view, _tab, _attach) = prepared_local_panel(app, script.clone(), None);
    view.update(app, |view, cx| {
        let dirty_target = view.tmux_target();
        view.dirty_targets.mark_tmux_dirty(dirty_target);
        view.load_tmux(cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });

    assert_eq!(script.probe_calls(), 1);
    assert_eq!(script.list_calls(), 0);
    view.update(app, |view, _| {
        assert!(
            !view
                .tmux
                .data()
                .expect("probe snapshot")
                .capability
                .available
        );
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_probe_transport_error_keeps_dirty(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Error);
    let (runtime, view, _tab, _attach) = prepared_local_panel(app, script.clone(), None);
    view.update(app, |view, cx| {
        let dirty_target = view.tmux_target();
        view.dirty_targets.mark_tmux_dirty(dirty_target);
        view.load_tmux(cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });

    assert_eq!(script.probe_calls(), 1);
    assert_eq!(script.list_calls(), 0);
    view.update(app, |view, _| {
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_real_empty_list_clears_dirty_but_cancel_keeps_it(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success]);
    let (runtime, view, _tab, _attach) = prepared_local_panel(app, script.clone(), None);
    view.update(app, |view, cx| {
        let dirty_target = view.tmux_target();
        view.dirty_targets.mark_tmux_dirty(dirty_target);
        view.load_tmux(cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert!(
            view.tmux
                .data()
                .expect("empty list snapshot")
                .sessions
                .is_empty()
        );
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });

    view.update(app, |view, cx| {
        let dirty_target = view.tmux_target();
        view.dirty_targets.mark_tmux_dirty(dirty_target);
        view.load_tmux(cx);
        view.tmux.cancel_pending();
        assert_eq!(view.tmux.phase(), SectionPhase::Cancelled);
    });
    pump(app, &runtime);
    view.update(app, |view, _| {
        assert_eq!(view.tmux.phase(), SectionPhase::Cancelled);
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_probe_only_unavailable_keeps_selected_details_until_real_list_confirms_absence(
    app: &mut TestAppContext,
) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_probe_replies([
            ports::TmuxProbeReply::Available,
            ports::TmuxProbeReply::Unavailable,
        ])
        .with_list_replies([ports::TmuxListReply::Success, ports::TmuxListReply::Success]);
    let (runtime, view, _tab, _attach) = prepared_local_panel(app, script.clone(), None);

    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux
            .data()
            .is_some_and(|snapshot| snapshot.capability.available)
    });
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, cx| {
        view.tmux_details = TmuxDetailState {
            session_id: Some("$1".to_owned()),
            session_name: Some("work".to_owned()),
            windows: Some(Vec::new()),
            panes: Some(Vec::new()),
            capture: Some(TmuxPaneCapture {
                pane_id: "%1".to_owned(),
                text: "surviving capture".to_owned(),
                captured_lines: 1,
                truncated: false,
            }),
            generation: 7,
            ..TmuxDetailState::default()
        };
        view.tmux_dialog_session = Some(tmux_session_with_identity("$1", "work", "local", 100));
        view.arm_fixed_data_entrance(OperationsSection::Tmux, true, cx);
    });

    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux
            .data()
            .is_some_and(|snapshot| !snapshot.capability.available)
    });
    assert_eq!(script.probe_calls(), 2);
    assert_eq!(
        script.list_calls(),
        1,
        "probe-only must not read the session list"
    );
    view.update(app, |view, _| {
        assert_eq!(view.tmux_details.session_id.as_deref(), Some("$1"));
        assert_eq!(capture_text(view), Some("surviving capture"));
        assert_eq!(view.tmux_details.generation, 7);
        assert!(view.tmux_data_entrance.awaiting_result());
        assert!(view.tmux_dialog_session.is_none());
        assert!(view.status.as_deref().is_some_and(|status| {
            status.contains("could not be verified")
        }));
    });

    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux
            .data()
            .is_some_and(|snapshot| snapshot.capability.available)
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert!(view.tmux_details.session_id.is_none());
        assert!(view.tmux_details.capture.is_none());
        assert!(!view.tmux_data_entrance.awaiting_result());
    });
}

#[gpui_kit::test]
fn async_stale_target_receipt_cannot_clear_new_target_dirty(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let host_a = HostId::new();
    let host_b = HostId::new();
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_host_list_reply(host_a.clone(), ports::TmuxListReply::Success)
        .with_host_list_reply(host_b.clone(), ports::TmuxListReply::Error);
    script.hold_next_list();
    let (runtime, view) = panel_with_commands(app, script.clone());
    let tab_id = TabId::new();
    let previous = binding(&tab_id, Some(&host_a), None, PaneId::new());
    view.update(app, |view, _| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Ssh {
            host_id: host_a.clone(),
        });
        view.tmux_attach_binding = Some(previous.clone());
    });
    view.update(app, |view, cx| view.load_tmux(cx));
    pump(app, &runtime);
    assert!(script.list_waiting(), "old target list must be in flight");

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_b.clone(),
            },
            cx,
        );
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });
    assert_eq!(script.list_calls(), 2);

    script.release_list();
    pump(app, &runtime);
    view.update(app, |view, _| {
        assert_eq!(view.tmux.phase(), SectionPhase::Failed);
        assert!(view.tmux.data().is_none());
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_stale_same_target_ticket_cannot_clear_dirty(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success, ports::TmuxListReply::Error]);
    script.hold_next_list();
    let (runtime, view, _tab, _attach) = prepared_local_panel(app, script.clone(), None);
    view.update(app, |view, cx| {
        let dirty_target = view.tmux_target();
        view.dirty_targets.mark_tmux_dirty(dirty_target);
        view.load_tmux(cx);
    });
    pump(app, &runtime);
    assert!(script.list_waiting(), "old ticket list must be in flight");

    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });
    assert_eq!(script.list_calls(), 2);

    script.release_list();
    pump(app, &runtime);
    view.update(app, |view, _| {
        assert_eq!(view.tmux.phase(), SectionPhase::Failed);
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_fixed_round_trip_rearms_bounded_dirty_and_data_entrance(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let host_a = HostId::new();
    let host_b = HostId::new();
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_host_list_sequence(
            host_a.clone(),
            [
                ports::TmuxListReply::Success,
                ports::TmuxListReply::Error,
                ports::TmuxListReply::Success,
            ],
        )
        .with_host_list_reply(host_b.clone(), ports::TmuxListReply::Error);
    let (runtime, view) = panel_with_commands(app, script.clone());
    let tab_id = TabId::new();
    let attach_a = binding(&tab_id, Some(&host_a), None, PaneId::new());
    let attach_b = binding(&tab_id, Some(&host_b), None, PaneId::new());

    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_a.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(Some(attach_a.clone()), cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(!view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| {
        let epoch = view.tmux_data_entrance.epoch();
        view.set_tmux_attach_binding(
            Some(binding(&tab_id, Some(&host_a), None, PaneId::new())),
            cx,
        );
        assert_eq!(view.tmux_data_entrance.epoch(), epoch);
    });
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(!view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_b.clone(),
            },
            cx,
        );
        let epoch = view.tmux_data_entrance.epoch();
        assert!(view.tmux_data_entrance.awaiting_result());
        view.set_tmux_attach_binding(Some(attach_b), cx);
        assert_eq!(view.tmux_data_entrance.epoch(), epoch);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_a.clone(),
            },
            cx,
        );
        let epoch = view.tmux_data_entrance.epoch();
        assert!(view.tmux_data_entrance.awaiting_result());
        view.set_tmux_attach_binding(Some(attach_a), cx);
        assert_eq!(view.tmux_data_entrance.epoch(), epoch);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });
    assert_eq!(script.list_calls(), 3);
    view.update(app, |view, _| {
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| view.set_active(false, cx));
    view.update(app, |view, cx| view.set_active(true, cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 4);
    view.update(app, |view, _| {
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(!view.tmux_data_entrance.awaiting_result());
    });
}

#[gpui_kit::test]
fn async_local_availability_recovery_arms_once_for_same_default_target(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success, ports::TmuxListReply::Success]);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script.clone(), None);

    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert!(!view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| view.set_tmux_attach_binding(None, cx));
    view.update(app, |view, _| {
        assert!(!view.tmux_target_available());
        assert!(!view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| {
        view.set_tmux_attach_binding(Some(binding(&tab_id, None, None, PaneId::new())), cx);
        assert!(view.tmux_data_entrance.awaiting_result());
        let epoch = view.tmux_data_entrance.epoch();
        view.set_tmux_attach_binding(Some(binding(&tab_id, None, None, PaneId::new())), cx);
        assert_eq!(view.tmux_data_entrance.epoch(), epoch);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready && !view.tmux_data_entrance.awaiting_result()
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert!(!view.tmux_data_entrance.awaiting_result());
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_local_profile_switch_requires_current_target_success(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_probe_replies([
            ports::TmuxProbeReply::Available,
            ports::TmuxProbeReply::Available,
            ports::TmuxProbeReply::Unavailable,
            ports::TmuxProbeReply::Available,
        ])
        .with_list_replies([
            ports::TmuxListReply::Success,
            ports::TmuxListReply::Error,
            ports::TmuxListReply::Success,
        ]);
    let alpha = ports::local_host_fixture("pwsh", Some("C:/alpha"));
    let beta = ports::local_host_fixture("pwsh", Some("C:/beta"));
    let alpha_id = alpha.id.as_str().to_owned();
    let beta_id = beta.id.as_str().to_owned();
    assert_ne!(alpha_id, beta_id, "profiles must be distinct local hosts");
    let (runtime, view, tab_id, _attach) = prepared_local_panel_with_service(
        app,
        script.clone(),
        Some(alpha_id.as_str()),
        Some(vec![alpha, beta]),
    );

    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        view.tmux_details = TmuxDetailState {
            session_id: Some("$alpha".to_owned()),
            session_name: Some("alpha work".to_owned()),
            capture: Some(TmuxPaneCapture {
                pane_id: "%alpha".to_owned(),
                text: "alpha capture".to_owned(),
                captured_lines: 1,
                truncated: false,
            }),
            generation: 5,
            ..TmuxDetailState::default()
        };
    });

    view.update(app, |view, cx| {
        view.set_tmux_attach_binding(
            Some(binding(
                &tab_id,
                None,
                Some(beta_id.as_str()),
                PaneId::new(),
            )),
            cx,
        );
        assert_eq!(
            view.tmux_target().profile_id.as_deref(),
            Some(beta_id.as_str())
        );
        assert!(view.tmux_details.session_id.is_none());
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(view.tmux_data_entrance.awaiting_result());
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| view.set_active(false, cx));
    view.update(app, |view, cx| view.set_active(true, cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux
            .data()
            .is_some_and(|snapshot| !snapshot.capability.available)
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| view.set_active(false, cx));
    view.update(app, |view, cx| view.set_active(true, cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux
            .data()
            .is_some_and(|snapshot| snapshot.capability.available)
            && !view.tmux_data_entrance.awaiting_result()
    });
    assert_eq!(script.list_calls(), 3);
    view.update(app, |view, _| {
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert_eq!(
            view.tmux_target().profile_id.as_deref(),
            Some(beta_id.as_str())
        );
    });
}

#[gpui_kit::test]
fn async_round_trip_unavailable_keeps_bounded_dirty_until_recovery(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let host_a = HostId::new();
    let host_b = HostId::new();
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_probe_replies([
            ports::TmuxProbeReply::Available,
            ports::TmuxProbeReply::Available,
            ports::TmuxProbeReply::Unavailable,
            ports::TmuxProbeReply::Available,
        ])
        .with_host_list_sequence(
            host_a.clone(),
            [ports::TmuxListReply::Success, ports::TmuxListReply::Success],
        )
        .with_host_list_reply(host_b.clone(), ports::TmuxListReply::Success);
    let (runtime, view) = panel_with_commands(app, script.clone());
    let tab_id = TabId::new();
    let attach_a = binding(&tab_id, Some(&host_a), None, PaneId::new());
    let attach_b = binding(&tab_id, Some(&host_b), None, PaneId::new());

    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_a.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(Some(attach_a.clone()), cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 1);

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_b.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(Some(attach_b), cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 2);

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_a.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(Some(attach_a), cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert!(
            !view
                .tmux
                .data()
                .expect("unavailable probe snapshot")
                .capability
                .available
        );
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(view.tmux_data_entrance.awaiting_result());
    });

    view.update(app, |view, cx| view.set_active(false, cx));
    view.update(app, |view, cx| view.set_active(true, cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 3);
    view.update(app, |view, _| {
        assert!(
            view.tmux
                .data()
                .expect("recovered snapshot")
                .capability
                .available
        );
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(!view.tmux_data_entrance.awaiting_result());
    });
}

#[gpui_kit::test]
fn async_dashboard_target_resets_scope_dirty_to_current_snapshot(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let host_a = HostId::new();
    let host_b = HostId::new();
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_host_list_sequence(
            host_a.clone(),
            [ports::TmuxListReply::Success, ports::TmuxListReply::Success],
        )
        .with_host_list_reply(host_b.clone(), ports::TmuxListReply::Error);
    let (runtime, view) = dashboard_with_commands(app, script.clone());

    view.update(app, |view, cx| {
        view.active = false;
        view.initialized = true;
        view.set_host_target(Some(host_a.clone()), cx);
    });
    view.update(app, |view, _| {
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });

    view.update(app, |view, cx| {
        view.set_host_target(Some(host_b), cx);
    });
    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });

    view.update(app, |view, cx| {
        view.set_host_target(Some(host_a), cx);
    });
    view.update(app, |view, cx| view.load_tmux(cx));
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.list_calls(), 3);
    view.update(app, |view, _| {
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_confirmed_kill_after_pane_switch_clears_only_old_details(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Error]);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script.clone(), None);
    let next = binding(&tab_id, None, None, PaneId::new());

    view.update(app, |view, cx| {
        seed_kill_and_switch_pane(view, "local", &next, cx);
        assert_eq!(view.tmux_details.session_id.as_deref(), Some("$1"));
        assert_eq!(capture_text(view), Some("killed capture"));
    });
    pump_until(app, &runtime, &view, |view| {
        !view.busy && view.tmux.phase() == SectionPhase::Failed
    });

    assert_eq!(script.kill_calls(), 1);
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert!(view.tmux_details.session_id.is_none());
        assert!(view.tmux_details.capture.is_none());
        assert!(
            view.status
                .as_deref()
                .is_some_and(|status| status.contains("Ended") || status.contains("session ended"))
        );
        assert_eq!(view.tmux_current_session_id.as_deref(), Some("$1"));
        assert_eq!(view.tmux_current_session_name.as_deref(), Some("work"));
    });
}

#[gpui_kit::test]
fn async_successful_kill_does_not_clear_newly_selected_session(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Error]);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script.clone(), None);
    let next = binding(&tab_id, None, None, PaneId::new());

    view.update(app, |view, cx| {
        seed_kill_and_switch_pane(view, "local", &next, cx);
        view.select_tmux_session("$2".to_owned(), "other".to_owned(), cx);
        assert_eq!(view.tmux_details.session_id.as_deref(), Some("$2"));
    });
    pump_until(app, &runtime, &view, |view| {
        !view.busy
            && view.tmux.phase() == SectionPhase::Failed
            && view.tmux_details.windows_error.is_some()
    });

    assert_eq!(script.kill_calls(), 1);
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert_eq!(view.tmux_details.session_id.as_deref(), Some("$2"));
        assert_eq!(view.tmux_details.session_name.as_deref(), Some("other"));
        assert!(view.tmux_details.windows.is_none());
        assert!(view.tmux_details.capture.is_none());
        assert!(
            view.status
                .as_deref()
                .is_some_and(|status| status.contains("Ended") || status.contains("session ended"))
        );
    });
}

#[gpui_kit::test]
fn async_late_kill_does_not_cache_old_target_but_return_marks_dirty(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let host_a = HostId::new();
    let host_b = HostId::new();
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_host_list_reply(host_b.clone(), ports::TmuxListReply::Success);
    let (runtime, view) = panel_with_commands(app, script.clone());
    let tab_id = TabId::new();
    let previous = binding(&tab_id, Some(&host_a), None, PaneId::new());
    let old_target = previous.target.to_tmux_target();
    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Ssh {
            host_id: host_a.clone(),
        });
        view.tmux_attach_binding = Some(previous.clone());
        let session = tmux_session_with_identity("$1", "work", "ssh-a", 100);
        let ready = view.tmux.begin(view.target_generation);
        assert!(view.tmux.complete(
            &ready,
            Ok(TmuxSnapshot {
                capability: TmuxCapability {
                    target_ref: "ssh-a".to_owned(),
                    available: true,
                    version: Some("tmux 3.4".to_owned()),
                    reason: None,
                },
                sessions: vec![session.clone()],
            }),
        ));
        view.tmux_dialog_context = Some((view.tmux_target(), view.tmux_view_generation));
        view.tmux_dialog_session = Some(session);
        view.tmux_pending_kill = Some("$1".to_owned());

        view.kill_tmux_session("$1".to_owned(), cx);
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_b.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(
            Some(binding(&tab_id, Some(&host_b), None, PaneId::new())),
            cx,
        );
    });
    pump_until(app, &runtime, &view, |view| {
        !view.busy && view.tmux.phase() == SectionPhase::Ready
    });

    assert_eq!(script.kill_calls(), 1);
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert_eq!(
            view.tmux_target().host_id.as_ref(),
            Some(&host_b),
            "current query must stay on the new host"
        );
        assert!(!view.dirty_targets.tmux_is_dirty(&old_target));
        assert!(!view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
        assert!(
            view.tmux
                .data()
                .expect("new host snapshot")
                .sessions
                .is_empty()
        );
    });

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_a.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(Some(previous.clone()), cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Failed
    });
    assert_eq!(script.list_calls(), 2);
    view.update(app, |view, _| {
        assert_eq!(view.tmux_target().host_id.as_ref(), Some(&host_a));
        assert!(view.dirty_targets.tmux_is_dirty(&view.tmux_target()));
    });
}

#[gpui_kit::test]
fn async_failed_kill_keeps_old_details_for_retry(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Error])
        .with_kill_reply(ports::TmuxKillReply::Error);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script.clone(), None);
    let next = binding(&tab_id, None, None, PaneId::new());

    view.update(app, |view, cx| {
        seed_kill_and_switch_pane(view, "local", &next, cx);
    });
    pump_until(app, &runtime, &view, |view| {
        !view.busy && view.tmux.phase() == SectionPhase::Failed
    });

    assert_eq!(script.kill_calls(), 1);
    assert_eq!(script.list_calls(), 1);
    view.update(app, |view, _| {
        assert_eq!(view.tmux_details.session_id.as_deref(), Some("$1"));
        assert_eq!(capture_text(view), Some("killed capture"));
        assert!(
            view.status
                .as_deref()
                .is_some_and(|status| status.contains("fixture tmux kill failed"))
        );
    });
}

#[gpui_kit::test]
fn async_detach_failure_after_pane_switch_is_visible_immediately(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success])
        .with_detach_reply(ports::TmuxKillReply::Error);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script.clone(), None);

    view.update(app, |view, cx| {
        view.detach_tmux_session("$1".to_owned(), cx);
        assert!(view.busy);
        view.set_tmux_attach_binding(Some(binding(&tab_id, None, None, PaneId::new())), cx);
    });
    pump_until(app, &runtime, &view, |view| !view.busy);
    assert_eq!(script.detach_calls(), 1);
    view.update(app, |view, _| {
        assert!(
            view.status
                .as_deref()
                .is_some_and(|status| status.contains("fixture tmux detach failed"))
        );
    });
}

#[gpui_kit::test]
fn async_deferred_kill_feedback_is_scoped_to_original_target_once(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let host_a = HostId::new();
    let host_b = HostId::new();
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_host_list_reply(host_a.clone(), ports::TmuxListReply::Success)
        .with_host_list_reply(host_b.clone(), ports::TmuxListReply::Success)
        .with_kill_reply(ports::TmuxKillReply::Error);
    let (runtime, view) = panel_with_commands(app, script.clone());
    let tab_id = TabId::new();
    let attach_a = binding(&tab_id, Some(&host_a), None, PaneId::new());
    let attach_b = binding(&tab_id, Some(&host_b), None, PaneId::new());

    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Ssh {
            host_id: host_a.clone(),
        });
        view.tmux_attach_binding = Some(attach_a.clone());
        let session = tmux_session_with_identity("$1", "work", "ssh-a", 100);
        let ready = view.tmux.begin(view.target_generation);
        assert!(view.tmux.complete(
            &ready,
            Ok(TmuxSnapshot {
                capability: TmuxCapability {
                    target_ref: "ssh-a".to_owned(),
                    available: true,
                    version: Some("tmux 3.4".to_owned()),
                    reason: None,
                },
                sessions: vec![session.clone()],
            }),
        ));
        view.tmux_dialog_context = Some((view.tmux_target(), view.tmux_view_generation));
        view.tmux_dialog_session = Some(session);
        view.tmux_pending_kill = Some("$1".to_owned());
        view.kill_tmux_session("$1".to_owned(), cx);
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_b.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(Some(attach_b.clone()), cx);
    });
    pump_until(app, &runtime, &view, |view| !view.busy);
    assert_eq!(script.kill_calls(), 1);
    view.update(app, |view, _| {
        assert_eq!(view.tmux_target().host_id.as_ref(), Some(&host_b));
        assert!(view.status.is_none());
        assert_eq!(view.deferred_tmux_feedback.len(), 1);
    });

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_a.clone(),
            },
            cx,
        );
        view.set_tmux_attach_binding(Some(attach_a), cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    view.update(app, |view, _| {
        assert_eq!(view.tmux_target().host_id.as_ref(), Some(&host_a));
        assert!(
            view.status
                .as_deref()
                .is_some_and(|status| status.contains("fixture tmux kill failed"))
        );
        assert!(view.deferred_tmux_feedback.is_empty());
    });

    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_b.clone(),
            },
            cx,
        );
    });
    view.update(app, |view, cx| {
        view.set_tool_rail_target(
            ToolRailOperationTarget::Ssh {
                host_id: host_a.clone(),
            },
            cx,
        );
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    assert_eq!(script.kill_calls(), 1);
    view.update(app, |view, _| {
        assert!(view.status.is_none());
        assert!(view.deferred_tmux_feedback.is_empty());
    });
}

#[gpui_kit::test]
fn async_hidden_detach_feedback_survives_until_visible(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success])
        .with_detach_reply(ports::TmuxKillReply::Error);
    let (runtime, view, _tab, _attach) = prepared_local_panel(app, script.clone(), None);

    view.update(app, |view, cx| {
        view.detach_tmux_session("$1".to_owned(), cx);
        view.set_active(false, cx);
    });
    pump_until(app, &runtime, &view, |view| !view.busy);
    assert_eq!(script.detach_calls(), 1);
    view.update(app, |view, _| {
        assert_eq!(view.deferred_tmux_feedback.len(), 1);
    });

    view.update(app, |view, cx| view.set_active(true, cx));
    view.update(app, |view, _| {
        assert!(
            view.status
                .as_deref()
                .is_some_and(|status| status.contains("fixture tmux detach failed"))
        );
        assert!(view.deferred_tmux_feedback.is_empty());
    });
}

#[gpui_kit::test]
fn async_compact_success_clears_cancel_wait_status(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success]);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script.clone(), None);

    view.update(app, |view, cx| {
        view.set_compact_layout(true, cx);
        view.detach_tmux_session("$1".to_owned(), cx);
    });
    app.run_until_parked();
    runtime.block_on(tokio::task::yield_now());
    assert_eq!(script.detach_calls(), 1);
    view.update(app, |view, cx| {
        view.cancel_operation_mutation(cx);
        assert!(
            view.status
                .as_deref()
                .is_some_and(|status| status.contains("Cancellation requested")),
            "cancel wait status must be present before the receipt arrives"
        );
    });
    pump_until(app, &runtime, &view, |view| !view.busy);
    assert_eq!(script.detach_calls(), 1);
    view.update(app, |view, _| {
        assert!(view.status.is_none());
    });

    view.update(app, |view, cx| {
        view.set_tmux_attach_binding(Some(binding(&tab_id, None, None, PaneId::new())), cx);
        assert!(view.status.is_none());
        assert!(view.deferred_tmux_feedback.is_empty());
    });
}

#[gpui_kit::test]
fn async_overflow_loss_is_reported_explicitly_once(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success]);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script.clone(), None);

    view.update(app, |view, cx| {
        view.detach_tmux_session("$1".to_owned(), cx);
        view.set_active(false, cx);
    });
    pump_until(app, &runtime, &view, |view| !view.busy);
    assert_eq!(script.detach_calls(), 1);
    view.update(app, |view, _| {
        let frozen_target = view.tmux_target();
        assert_eq!(view.deferred_tmux_feedback.len(), 1);
        let baseline = view
            .deferred_tmux_feedback
            .front()
            .expect("real detach receipt is queued");
        assert_eq!(baseline.target, frozen_target);
        assert_eq!(
            baseline.identity,
            TmuxMutationIdentity::Detach {
                session_id: "$1".to_owned(),
            }
        );
        assert_eq!(view.deferred_tmux_feedback_losses, 0);

        for index in 0..8 {
            view.apply_tmux_mutation_feedback(
                &frozen_target,
                TmuxMutationIdentity::Detach {
                    session_id: "$1".to_owned(),
                },
                format!("hidden {index}"),
            );
            assert!(
                view.deferred_tmux_feedback.len() <= 8,
                "deferred feedback stays bounded"
            );
        }
        assert_eq!(view.deferred_tmux_feedback.len(), 1);
        assert_eq!(view.deferred_tmux_feedback_losses, 8);
        let latest = view
            .deferred_tmux_feedback
            .front()
            .expect("latest same-identity receipt is kept");
        assert_eq!(latest.message, "hidden 7");
        assert_eq!(latest.target, frozen_target);

        let other_target = dustterm_domain::operations::TmuxTarget {
            host_id: Some(dustterm_domain::identity::HostId::new()),
            ..dustterm_domain::operations::TmuxTarget::default()
        };
        for index in 0..8 {
            view.apply_tmux_mutation_feedback(
                &other_target,
                TmuxMutationIdentity::Kill {
                    session_id: format!("${index}"),
                },
                format!("overflow {index}"),
            );
            assert!(
                view.deferred_tmux_feedback.len() <= 8,
                "cross-target feedback cannot grow the backlog past capacity"
            );
        }
        assert_eq!(view.deferred_tmux_feedback.len(), 8);
        assert_eq!(view.deferred_tmux_feedback_losses, 9);
        assert!(
            view.deferred_tmux_feedback
                .iter()
                .all(|entry| entry.target == other_target),
            "the local entry is the FIFO victim, never a silently kept duplicate"
        );

        view.apply_tmux_mutation_feedback(
            &frozen_target,
            TmuxMutationIdentity::Detach {
                session_id: "$1".to_owned(),
            },
            "hidden 8".to_owned(),
        );
        assert_eq!(view.deferred_tmux_feedback.len(), 8);
        assert_eq!(view.deferred_tmux_feedback_losses, 10);
        let newest = view
            .deferred_tmux_feedback
            .back()
            .expect("newest local receipt is queued");
        assert_eq!(newest.message, "hidden 8");
        assert_eq!(newest.target, frozen_target);
    });

    view.update(app, |view, cx| view.set_active(true, cx));
    view.update(app, |view, _| {
        let status = view.status.clone().expect("visible loss notice");
        assert!(status.contains("hidden 8"), "latest receipt is shown");
        assert!(
            !status.contains("hidden 7"),
            "the replaced and evicted receipts are not replayed: {status}"
        );
        assert!(
            status.contains("were not shown"),
            "loss notice must be explicit: {status}"
        );
        assert!(
            status.contains("10"),
            "loss notice must report the exact dropped count: {status}"
        );
        assert_eq!(view.deferred_tmux_feedback_losses, 0);
        assert_eq!(
            view.deferred_tmux_feedback.len(),
            7,
            "only the other-target entries stay queued"
        );
        assert!(
            view.deferred_tmux_feedback
                .iter()
                .all(|entry| entry.message != "hidden 8"),
            "consumed local receipt is removed"
        );
        assert!(!status.contains("overflow"));
    });

    view.update(app, |view, cx| {
        view.set_active(false, cx);
        view.set_active(true, cx);
    });
    view.update(app, |view, _| {
        let status = view.status.as_deref().unwrap_or_default();
        let notice_markers = ["Not shown", "were not shown"];
        let notices = notice_markers
            .iter()
            .map(|marker| status.matches(*marker).count())
            .max()
            .unwrap_or(0);
        assert_eq!(notices, 1, "loss notice is not replayed on re-show");
        assert_eq!(script.detach_calls(), 1, "no write is replayed");
        assert_eq!(view.deferred_tmux_feedback_losses, 0);
        assert_eq!(view.deferred_tmux_feedback.len(), 7);
    });
    view.update(app, |view, cx| {
        view.set_tmux_attach_binding(Some(binding(&tab_id, None, None, PaneId::new())), cx);
    });
    view.update(app, |view, _| {
        assert!(view.status.is_none());
        assert_eq!(view.deferred_tmux_feedback_losses, 0);
        assert_eq!(view.deferred_tmux_feedback.len(), 7);
        assert_eq!(script.detach_calls(), 1);
    });
}

#[gpui_kit::test]
fn unattached_terminal_blocks_tmux_detach_intent(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let (_runtime, view) = panel(app);
    let tab_id = TabId::new();
    let attach = binding(&tab_id, None, None, PaneId::new());

    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Local);
        view.tmux_attach_binding = Some(attach.clone());

        assert!(!view.tmux_detach_ready());
        assert!(view.current_tmux_attach_intent().is_none());
        view.request_tmux_detach_current(cx);
        assert!(view.tmux_detach_pending.is_none());

        view.set_tmux_current_session_id(Some("$1".to_owned()), cx);
        assert!(view.tmux_detach_ready());
        assert!(view.current_tmux_attach_intent().is_some());
        view.request_tmux_detach_current(cx);
        assert!(view.tmux_detach_pending.is_some());

        view.set_tmux_current_session_id(None, cx);
        assert!(!view.tmux_detach_request_is_current(&view.tmux_target(), &attach));
    });
}

#[gpui_kit::test]
fn tmux_attach_uses_transient_ticket_without_list_windows_rpc(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let (_runtime, view) = panel(app);
    let tab_id = TabId::new();
    let attach = binding(&tab_id, None, None, PaneId::new());

    view.update(app, |view, cx| {
        view.active = true;
        view.initialized = true;
        view.tool_rail_target = Some(ToolRailOperationTarget::Local);
        view.tmux_attach_binding = Some(attach.clone());
        let ready = view.tmux.begin(view.target_generation);
        assert!(
            view.tmux
                .complete(&ready, Ok(tmux_snapshot("$1", "work", "local")))
        );
        view.status = Some("stale warning".to_owned());

        view.request_tmux_attach("$1".to_owned(), "work".to_owned(), cx);

        assert!(!view.tmux_details.windows_loading);
        assert!(view.tmux_details.session_id.is_none());
        assert!(view.tmux_pending_attach.is_some());

        let target = view.tmux_target();
        view.report_tmux_attach_queued(&target, "$1", "work", &attach, cx);
        assert!(view.tmux_pending_attach.is_none());
        assert!(view.status.is_none());

        view.request_tmux_attach("$1".to_owned(), "work".to_owned(), cx);
        assert!(view.tmux_pending_attach.is_some());
        view.report_tmux_action_rejected(&target, "shell dialect unknown".to_owned(), cx);
        assert!(view.tmux_pending_attach.is_none());
        assert_eq!(view.status.as_deref(), Some("shell dialect unknown"));
    });
}

#[gpui_kit::test]
fn tmux_expanded_sessions_clear_on_target_switch_and_prune_on_refresh(app: &mut TestAppContext) {
    app.update(gpui_kit::init);
    let script = ports::TmuxCommandScript::new(ports::TmuxProbeReply::Available)
        .with_list_replies([ports::TmuxListReply::Success]);
    let (runtime, view, tab_id, _attach) = prepared_local_panel(app, script, None);

    view.update(app, |view, cx| {
        assert!(view.tmux_panel.toggle_session_details("$1"));
        assert!(view.tmux_panel.toggle_session_details("$2"));

        view.load_tmux(cx);
    });
    pump_until(app, &runtime, &view, |view| {
        view.tmux.phase() == SectionPhase::Ready
    });
    view.update(app, |view, cx| {
        assert!(
            view.tmux_panel.toggle_session_details("$1"),
            "$1 should have been pruned by the empty authoritative refresh"
        );
        let next = binding(&tab_id, None, Some("other-profile"), PaneId::new());
        view.set_tmux_attach_binding(Some(next), cx);
        assert!(
            view.tmux_panel.toggle_session_details("$1"),
            "$1 should have been cleared on target switch"
        );
    });
}

#[gpui_kit::test]
fn deferred_container_feedback_unblocks_window_transfer_on_reactivate_and_reconcile(
    app: &mut TestAppContext,
) {
    app.update(gpui_kit::init);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("container feedback test runtime");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let operations = ports::operations_service();
    let host_id = HostId::new();
    let context = super::ContainerPanelContext::WorkspaceHost {
        tab_id: TabId::new(),
        host_id: host_id.clone(),
    };
    let view = app.new(|_| {
        OperationsView::new_panel(operations, executor, OperationsSection::Containers)
            .with_initial_container_panel_context(context.clone())
    });

    view.update(app, |view, cx| {
        view.remember_container_feedback(
            Some(host_id.clone()),
            dustterm_domain::operations::ContainerRuntime::Docker,
            "deferred container notice".to_owned(),
        );
        assert!(view.window_transfer_blocked(cx));

        view.set_active(true, cx);
        assert_eq!(view.status.as_deref(), Some("deferred container notice"));
        assert!(view.deferred_container_feedback.is_empty());
        assert!(!view.window_transfer_blocked(cx));

        view.remember_container_feedback(
            Some(host_id.clone()),
            dustterm_domain::operations::ContainerRuntime::Docker,
            "stale notice".to_owned(),
        );
        assert!(view.window_transfer_blocked(cx));
        view.clear_deferred_container_feedback(
            &Some(host_id),
            dustterm_domain::operations::ContainerRuntime::Docker,
        );
        assert!(view.deferred_container_feedback.is_empty());
        assert!(!view.window_transfer_blocked(cx));
    });
}
