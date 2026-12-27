
use super::super::super::local_hosts::LocalHostEditorSection;
use super::*;
use gpui_kit::{FocusHandle, Focusable as _, ScrollHandle, px, size};

const VIEWPORT_SELECTOR: &str = "connections-editor-viewport";
const USERNAME_ROW_SELECTOR: &str = "connections-editor-username-row";
const PRESERVE_MTIME_ROW_SELECTOR: &str = "connections-editor-preserve-mtime-row";

fn activate_editor_window(visual: &mut VisualTestContext) {
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    assert!(visual.update(|window, _| window.is_window_active()));
}

fn editor_focus_targets(
    panel: &Entity<ConnectionsPanel>,
    visual: &mut VisualTestContext,
) -> (ScrollHandle, FocusHandle, FocusHandle) {
    visual.update(|_, app| {
        let editor = panel
            .read(app)
            .editor
            .as_ref()
            .unwrap();
        (
            editor.scroll_handle.clone(),
            editor.inputs.name.read(app).focus_handle(app),
            editor.inputs.username.read(app).focus_handle(app),
        )
    })
}

fn assert_row_fully_visible(visual: &mut VisualTestContext, row_selector: &'static str) {
    let viewport = visual
        .debug_bounds(VIEWPORT_SELECTOR)
        .unwrap();
    let row = visual
        .debug_bounds(row_selector)
        .unwrap();
    assert!(
        row.origin.y >= viewport.origin.y && row.bottom() <= viewport.bottom(),
    );
}

#[gpui_kit::test]
fn tab_and_shift_tab_reveal_fields_in_a_narrow_editor(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    activate_editor_window(visual);
    visual.simulate_resize(size(px(560.), px(420.)));
    draw(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    let (scroll, name_focus, username_focus) = editor_focus_targets(&panel, visual);
    let viewport = visual
        .debug_bounds(VIEWPORT_SELECTOR)
        .unwrap();
    let username = visual
        .debug_bounds(USERNAME_ROW_SELECTOR)
        .unwrap();
    assert!(
        username.origin.y < viewport.origin.y || username.bottom() > viewport.bottom(),
    );

    visual.update(|window, app| window.focus(&name_focus, app));
    draw(visual);
    let mut reached_username = false;
    for _ in 0..16 {
        if visual.update(|window, _| username_focus.is_focused(window)) {
            reached_username = true;
            break;
        }
        visual.simulate_keystrokes("tab");
        draw(visual);
    }
    assert!(reached_username);
    assert!(
        scroll.offset().y < px(0.),
    );
    assert_row_fully_visible(visual, USERNAME_ROW_SELECTOR);

    let offset_at_username = scroll.offset().y;
    let mut returned_to_name = false;
    for _ in 0..16 {
        visual.simulate_keystrokes("shift-tab");
        draw(visual);
        if visual.update(|window, _| name_focus.is_focused(window)) {
            returned_to_name = true;
            break;
        }
    }
    assert!(returned_to_name);
    assert!(
        scroll.offset().y > offset_at_username,
    );
}

#[gpui_kit::test]
fn focusing_an_already_visible_field_preserves_scroll_position(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    activate_editor_window(visual);
    visual.simulate_resize(size(px(560.), px(420.)));
    draw(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    let (scroll, name_focus, username_focus) = editor_focus_targets(&panel, visual);
    visual.update(|window, app| window.focus(&name_focus, app));
    draw(visual);

    let mut reached_username = false;
    for _ in 0..16 {
        if visual.update(|window, _| username_focus.is_focused(window)) {
            reached_username = true;
            break;
        }
        visual.simulate_keystrokes("tab");
        draw(visual);
    }
    assert!(reached_username);
    assert_row_fully_visible(visual, USERNAME_ROW_SELECTOR);
    let visible_offset = scroll.offset();
    assert!(visible_offset.y < px(0.));

    visual.update(|window, app| {
        window.blur(app);
        window.focus(&username_focus, app);
        window.draw(app).clear(app);
    });
    draw(visual);

    assert!(visual.update(|window, _| username_focus.is_focused(window)));
    assert_eq!(
        scroll.offset(),
        visible_offset,
    );
    assert_row_fully_visible(visual, USERNAME_ROW_SELECTOR);
}

#[gpui_kit::test]
fn tab_to_preserve_mtime_toggle_reveals_the_whole_non_text_row(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    activate_editor_window(visual);
    visual.simulate_resize(size(px(560.), px(420.)));
    draw(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        panel.select_editor_section(HostEditorSection::Transfer, window, cx);
    });
    draw(visual);

    let (scroll, concurrency_focus) = visual.update(|_, app| {
        let editor = panel
            .read(app)
            .editor
            .as_ref()
            .unwrap();
        let concurrency_focus = editor.inputs.sftp_concurrency.read(app).focus_handle(app);
        (editor.scroll_handle.clone(), concurrency_focus)
    });

    let viewport = visual
        .debug_bounds(VIEWPORT_SELECTOR)
        .unwrap();
    let preserve_mtime = visual
        .debug_bounds(PRESERVE_MTIME_ROW_SELECTOR)
        .unwrap();
    assert!(
        preserve_mtime.origin.y < viewport.origin.y || preserve_mtime.bottom() > viewport.bottom(),
    );

    visual.update(|window, app| window.focus(&concurrency_focus, app));
    draw(visual);
    assert!(
        visual.update(|window, _| concurrency_focus.is_focused(window)),
    );
    let viewport = visual
        .debug_bounds(VIEWPORT_SELECTOR)
        .unwrap();
    let preserve_mtime = visual
        .debug_bounds(PRESERVE_MTIME_ROW_SELECTOR)
        .unwrap();
    assert!(
        preserve_mtime.origin.y < viewport.origin.y || preserve_mtime.bottom() > viewport.bottom(),
    );
    let offset_before_toggle = scroll.offset();

    visual.simulate_keystrokes("tab");
    draw(visual);
    assert!(
        !visual.update(|window, _| concurrency_focus.is_focused(window)),
    );
    assert!(
        scroll.offset().y < offset_before_toggle.y,
    );
    assert_row_fully_visible(visual, PRESERVE_MTIME_ROW_SELECTOR);
}

#[gpui_kit::test]
fn local_terminal_tab_reveals_environment_with_the_owned_scroll_handle(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    activate_editor_window(visual);
    visual.simulate_resize(size(px(640.), px(420.)));
    draw(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.select_local_host_section(LocalHostEditorSection::Terminal, window, cx);
    });

    let (scroll, args_focus, env_focus) = visual.update(|_, app| {
        let editor = panel
            .read(app)
            .local_hosts
            .editor
            .as_ref()
            .unwrap();
        (
            editor.scroll_handle.clone(),
            editor.args.read(app).focus_handle(app),
            editor.env.read(app).focus_handle(app),
        )
    });
    assert!(
        scroll.bounds().size.height > px(0.) && scroll.max_offset().y > px(0.),
    );

    visual.update(|window, app| window.focus(&args_focus, app));
    draw(visual);
    assert!(visual.update(|window, _| args_focus.is_focused(window)));
    let env_bounds = visual.update(|_, app| {
        panel
            .read(app)
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .env
            .read(app)
            .input_bounds()
    });
    let initial_viewport = scroll.bounds();
    assert!(
        env_bounds.origin.y < initial_viewport.origin.y
            || env_bounds.bottom() > initial_viewport.bottom(),
    );
    let offset_before_env = scroll.offset();

    visual.simulate_keystrokes("tab");
    draw(visual);
    assert!(visual.update(|window, _| env_focus.is_focused(window)));
    assert!(
        scroll.offset().y < offset_before_env.y,
    );
    let env_bounds = visual.update(|_, app| {
        panel
            .read(app)
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .env
            .read(app)
            .input_bounds()
    });
    let viewport = scroll.bounds();
    assert!(
        env_bounds.origin.y >= viewport.origin.y && env_bounds.bottom() <= viewport.bottom(),
    );
}

#[gpui_kit::test]
fn section_and_protocol_changes_reset_only_when_the_target_changes(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    activate_editor_window(visual);
    visual.simulate_resize(size(px(640.), px(420.)));
    draw(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    let scroll = visual.update(|_, app| {
        panel
            .read(app)
            .editor
            .as_ref()
            .unwrap()
            .scroll_handle
            .clone()
    });

    scroll.scroll_to_bottom();
    draw(visual);
    assert!(scroll.offset().y < px(0.));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.select_editor_section(HostEditorSection::Network, window, cx);
    });
    assert_eq!(scroll.offset().y, px(0.));

    scroll.scroll_to_bottom();
    draw(visual);
    let network_offset = scroll.offset();
    assert!(network_offset.y < px(0.));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.select_editor_section(HostEditorSection::Network, window, cx);
    });
    assert_eq!(
        scroll.offset(),
        network_offset,
    );

    scroll.scroll_to_bottom();
    draw(visual);
    assert!(scroll.offset().y < px(0.));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_remote_protocol(RemoteProtocol::Sftp, window, cx);
    });
    assert_eq!(scroll.offset().y, px(0.));

    scroll.scroll_to_bottom();
    draw(visual);
    assert!(scroll.offset().y < px(0.));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.select_local_host_section(LocalHostEditorSection::Terminal, window, cx);
    });
    let local_scroll = visual.update(|_, app| {
        panel
            .read(app)
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .scroll_handle
            .clone()
    });
    local_scroll.scroll_to_bottom();
    draw(visual);
    let local_offset = local_scroll.offset();
    assert!(local_offset.y < px(0.));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    assert_eq!(local_scroll.offset(), local_offset);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_remote_protocol(RemoteProtocol::Sftp, window, cx);
    });
    assert_eq!(scroll.offset().y, px(0.));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    assert_eq!(
        local_scroll.offset().y,
        px(0.),
    );
}

#[gpui_kit::test]
fn protocol_and_section_changes_handoff_focus_to_visible_fields(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    activate_editor_window(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        panel.focus_editor_primary_input(window, cx);
        panel.activate_remote_protocol(RemoteProtocol::Serial, window, cx);
    });
    visual.update(|window, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert!(
            editor
                .inputs
                .host
                .read(app)
                .focus_handle(app)
                .is_focused(window)
        );
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.select_editor_section(HostEditorSection::Terminal, window, cx);
    });
    visual.update(|window, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert!(
            editor
                .serial_data_bits_select
                .read(app)
                .focus_handle(app)
                .is_focused(window)
        );
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    visual.update(|window, app| {
        let editor = panel.read(app).local_hosts.editor.as_ref().unwrap();
        assert!(editor.name.read(app).focus_handle(app).is_focused(window));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.select_local_host_section(LocalHostEditorSection::Terminal, window, cx);
    });
    visual.update(|window, app| {
        let editor = panel.read(app).local_hosts.editor.as_ref().unwrap();
        assert!(editor.args.read(app).focus_handle(app).is_focused(window));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_remote_protocol(RemoteProtocol::Serial, window, cx);
    });
    visual.update(|window, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert!(
            editor
                .serial_data_bits_select
                .read(app)
                .focus_handle(app)
                .is_focused(window)
        );
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    visual.update(|window, app| {
        let editor = panel.read(app).local_hosts.editor.as_ref().unwrap();
        assert!(editor.args.read(app).focus_handle(app).is_focused(window));
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn authentication_change_handoff_unmounted_focus(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    activate_editor_window(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        let input = &panel.editor.as_ref().unwrap().inputs.secret;
        window.focus(&input.read(cx).focus_handle(cx), cx);
        panel.set_authentication_mode(HostAuthenticationMode::Agent, window, cx);
    });
    visual.update(|window, app| {
        assert!(panel.read(app).editor_fields_focus.is_focused(window));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.set_authentication_mode(HostAuthenticationMode::NoAuth, window, cx);
    });
    visual.update(|window, app| {
        assert!(panel.read(app).editor_fields_focus.is_focused(window));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.set_authentication_mode(HostAuthenticationMode::PrivateKey, window, cx);
    });
    visual.update(|window, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert!(
            editor
                .inputs
                .key_path
                .read(app)
                .focus_handle(app)
                .is_focused(window)
        );
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.set_authentication_mode(HostAuthenticationMode::Password, window, cx);
    });
    close_clean_editor(&panel, visual);
}
