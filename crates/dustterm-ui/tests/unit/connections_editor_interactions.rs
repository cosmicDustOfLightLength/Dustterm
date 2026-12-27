
use gpui_kit::Focusable as _;
use dustterm_domain::connections::SshAuthentication;

use super::super::super::local_hosts::LocalHostEditorSection;
use super::*;

#[gpui_kit::test]
fn host_editor_scroll_range_follows_the_visible_form(app: &mut TestAppContext) {
    use gpui_kit::{px, size};

    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    visual.simulate_resize(size(px(800.), px(600.)));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.create_host_with_protocol(RemoteProtocol::Serial, window, cx);
        panel.select_editor_section(HostEditorSection::Terminal, window, cx);
    });
    visual.update(|_, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert_eq!(editor.scroll_handle.max_offset().y, px(0.), "Serial");
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_remote_protocol(RemoteProtocol::Ssh, window, cx);
        panel.set_authentication_mode(HostAuthenticationMode::PrivateKey, window, cx);
    });
    visual.update(|_, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert!(editor.scroll_handle.max_offset().y > px(0.));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    visual.update(|_, app| {
        let editor = panel.read(app).local_hosts.editor.as_ref().unwrap();
        assert_eq!(editor.scroll_handle.max_offset().y, px(0.));
    });
}

#[gpui_kit::test]
fn endpoint_port_aligns_with_general_fields_in_wide_and_compact_editors(app: &mut TestAppContext) {
    use crate::features::connections::form::{HostEditorField, HostEditorValidationIssue};
    use gpui_kit::{ElementId, px, size};

    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    for width in [1360., 800., 520.] {
        visual.simulate_resize(size(px(width), px(800.)));
        for protocol in [
            RemoteProtocol::Ssh,
            RemoteProtocol::Sftp,
            RemoteProtocol::Telnet,
        ] {
            update_panel(&panel, visual, |panel, window, cx| {
                panel.create_host_with_protocol(protocol, window, cx);
            });
            let bounds = |visual: &mut VisualTestContext, identity: &'static str| {
                visual.update(|window, _| {
                    gpui_kit::base::test_support::find(window, &[], &ElementId::from(identity))
                        .unwrap()
                        .bounds()
                })
            };
            let name = bounds(visual, "connections-editor-name-input");
            let port = bounds(visual, "connections-editor-port-input");
            let group = visual
                .debug_bounds("connections-editor-create-group")
                .unwrap();
            assert_eq!(port.right(), name.right(), "{protocol:?} at {width}");
            assert_eq!(group.right(), name.right(), "{protocol:?} at {width}");
            assert_eq!(group.size.width, name.size.height);
            assert_eq!(group.size.height, name.size.height);
            if width == 800. {
                let page = visual.debug_bounds("connections-editor-viewport").unwrap();
                assert!(page.right() - name.right() <= px(72.), "{name:?} {page:?}");
            }

            update_panel(&panel, visual, |panel, _, cx| {
                panel.editor.as_mut().unwrap().validation_issue = Some(HostEditorValidationIssue {
                    field: HostEditorField::Port,
                    section: HostEditorSection::Properties,
                    message: "Test text".to_owned(),
                });
                cx.notify();
            });
            assert_eq!(bounds(visual, "connections-editor-port-input"), port);
        }
    }
}

#[gpui_kit::test]
fn private_key_inputs_share_the_general_field_right_edge(app: &mut TestAppContext) {
    use crate::features::connections::form::{
        HostEditorField, HostEditorValidationIssue, PrivateKeyInputMode,
    };
    use gpui_kit::{ElementId, px, size};

    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    for width in [1360., 800.] {
        visual.simulate_resize(size(px(width), px(900.)));
        update_panel(&panel, visual, |panel, window, cx| {
            panel.begin_create_host(window, cx);
            panel.set_authentication_mode(HostAuthenticationMode::PrivateKey, window, cx);
        });
        visual.update(|window, _| {
            let name = gpui_kit::base::test_support::find(
                window,
                &[],
                &ElementId::from("connections-editor-name-input"),
            )
            .unwrap();
            let picker = gpui_kit::base::test_support::find(
                window,
                &[],
                &ElementId::from("host-path-picker-PrivateKey"),
            )
            .unwrap();
            assert_eq!(picker.bounds().right(), name.bounds().right(), "{width}");
        });

        update_panel(&panel, visual, |panel, window, cx| {
            let editor = panel.editor.as_mut().unwrap();
            editor.select_private_key_input_mode(PrivateKeyInputMode::Paste, window, cx);
            editor.validation_issue = Some(HostEditorValidationIssue {
                field: HostEditorField::PrivateKey,
                section: HostEditorSection::Properties,
                message: "Test text 2".to_owned(),
            });
            cx.notify();
        });
        visual.update(|window, app| {
            let editor = panel.read(app).editor.as_ref().unwrap();
            let key_right = editor.inputs.private_key.read(app).input_bounds().right();
            assert_eq!(
                key_right,
                editor.inputs.name.read(app).input_bounds().right()
            );
            let details = gpui_kit::base::test_support::find(
                window,
                &[],
                &ElementId::from(format!(
                    "connections-validation-{}-details",
                    HostEditorField::PrivateKey as usize
                )),
            )
            .unwrap();
            assert!(details.bounds().left() >= key_right);
        });
    }
}

#[gpui_kit::test]
fn compact_section_pickers_support_pointer_and_keyboard(app: &mut TestAppContext) {
    let (runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(800.), gpui_kit::px(600.)));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.create_host_with_protocol(RemoteProtocol::Serial, window, cx);
    });
    let remote_picker = visual
        .debug_bounds("connections-editor-section-picker")
        .unwrap();
    visual.simulate_click(remote_picker.center(), Default::default());
    draw(visual);
    // The menu opens on the current section, so one step reaches the next one.
    visual.simulate_keystrokes("down enter");
    draw(visual);
    visual.update(|_, app| {
        assert_eq!(
            panel.read(app).editor.as_ref().unwrap().section,
            HostEditorSection::Terminal
        );
    });

    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    pump_runtime(&runtime, visual);
    let local_picker = visual
        .debug_bounds("connections-local-editor-section-picker")
        .unwrap();
    assert_eq!(local_picker, remote_picker);
    visual.simulate_click(local_picker.center(), Default::default());
    draw(visual);
    visual.simulate_keystrokes("down enter");
    draw(visual);
    visual.update(|window, app| {
        let local = panel.read(app).local_hosts.editor.as_ref().unwrap();
        assert_eq!(local.section, LocalHostEditorSection::Terminal);
        assert!(local.args.read(app).focus_handle(app).is_focused(window));
    });

    update_panel(&panel, visual, |panel, window, cx| {
        panel.create_host_with_protocol(RemoteProtocol::Telnet, window, cx);
    });
    assert!(
        visual
            .debug_bounds("connections-editor-section-heading")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("connections-editor-section-picker")
            .is_none()
    );
}

#[gpui_kit::test]
fn new_credential_placeholders_remain_accurate_when_switching_protocols(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        for protocol in [
            RemoteProtocol::Ssh,
            RemoteProtocol::Sftp,
            RemoteProtocol::Ssh,
        ] {
            panel.set_protocol(protocol, window, cx);
            let editor = panel.editor.as_ref().unwrap();
            editor.refresh_locale(window, cx);
            assert!(editor.inputs.secret.read(cx).value().is_empty());
            assert_eq!(
                editor.inputs.secret.read(cx).presentation().placeholder(),
                &crate::locale::text("Enter password")
            );
        }
    });
}

#[gpui_kit::test]
fn local_and_remote_share_section_heading_and_footer_geometry(app: &mut TestAppContext) {
    let (runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1360.), gpui_kit::px(900.)));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    let heading = "connections-editor-section-heading";
    let remote_heading = visual.debug_bounds(heading).unwrap();
    let remote_save = visual.debug_bounds("connections-editor-save").unwrap();
    let remote_cancel = visual
        .debug_bounds("connections-editor-footer-cancel")
        .unwrap();
    assert_eq!(remote_cancel.size, remote_save.size);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    pump_runtime(&runtime, visual);
    let local_save = visual
        .debug_bounds("connections-local-editor-save")
        .unwrap();
    let local_cancel = visual
        .debug_bounds("connections-local-editor-cancel")
        .unwrap();
    assert_eq!(local_save, remote_save);
    assert_eq!(local_cancel.size, remote_cancel.size);
    assert_eq!(visual.debug_bounds(heading), Some(remote_heading));

    let terminal = visual
        .debug_bounds("connections-local-editor-section-Terminal")
        .unwrap();
    visual.simulate_click(terminal.center(), Default::default());
    draw(visual);
    visual.update(|_, app| {
        assert_eq!(
            panel.read(app).local_hosts.editor.as_ref().unwrap().section,
            LocalHostEditorSection::Terminal
        );
    });
    assert_eq!(visual.debug_bounds(heading), Some(remote_heading));
    assert_eq!(
        visual.debug_bounds("connections-local-editor-save"),
        Some(local_save)
    );
}

#[gpui_kit::test]
fn rename_preserves_tags_with_commas_in_all_remote_protocols(app: &mut TestAppContext) {
    use dustterm_domain::sessions::SerialSessionTarget;
    for protocol in [
        RemoteProtocol::Ssh,
        RemoteProtocol::Sftp,
        RemoteProtocol::Telnet,
        RemoteProtocol::Serial,
    ] {
        let mut host = existing_host();
        host.protocol = protocol;
        host.tags = vec![
            "ops,prod".to_owned(),
            "\"quoted\"".to_owned(),
            String::new(),
        ];
        host.authentication_mode = HostAuthenticationMode::Agent;
        host.authentication = None;
        if protocol == RemoteProtocol::Serial {
            host.endpoint.host = "COM1".to_owned();
            host.endpoint.port = 0;
            host.endpoint.username.clear();
            host.serial = Some(SerialSessionTarget::new("COM1".into()));
        }
        let id = host.id.clone();
        let tags = host.tags.clone();
        let (_runtime, panel, visual) = fixture(app, vec![host], Vec::new());
        update_panel(&panel, visual, |panel, window, cx| {
            panel.edit_host(&id, window, cx);
            let editor = panel.editor.as_ref().unwrap();
            editor
                .inputs
                .name
                .update(cx, |input, cx| input.replace_all("renamed", window, cx));
            assert_eq!(editor.to_draft(&panel.groups, cx).unwrap().tags, tags);
            editor.inputs.tags.update(cx, |input, cx| {
                input.replace_all("\"unfinished", window, cx)
            });
            panel.save_editor(window, cx);
            assert!(!panel.saving);
            assert_eq!(
                panel
                    .editor
                    .as_ref()
                    .unwrap()
                    .validation_issue
                    .as_ref()
                    .unwrap()
                    .field,
                super::super::super::form::HostEditorField::Tags
            );
        });
    }
}

#[gpui_kit::test]
fn private_key_source_radios_keep_one_input_and_transfer_focus(app: &mut TestAppContext) {
    use crate::features::connections::form::PrivateKeyInputMode;

    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        panel.set_authentication_mode(HostAuthenticationMode::PrivateKey, window, cx);
        panel
            .editor
            .as_ref()
            .unwrap()
            .inputs
            .key_path
            .update(cx, |input, cx| {
                input.replace_all("fixture-key", window, cx);
            });
    });
    for (label, mode) in [
        (
            crate::locale::text("Pasted key"),
            PrivateKeyInputMode::Paste,
        ),
        (crate::locale::text("File"), PrivateKeyInputMode::File),
    ] {
        let bounds = visual.update(|window, _| {
            gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .find(|item| item.label() == Some(label.as_ref()))
                .unwrap()
                .bounds()
        });
        visual.simulate_click(bounds.center(), Default::default());
        draw(visual);
        visual.update(|window, app| {
            let editor = panel.read(app).editor.as_ref().unwrap();
            assert_eq!(editor.private_key_input_mode, mode);
            assert!(editor.private_key_focus_handle(app).is_focused(window));
            assert!(editor.inputs.key_path.read(app).value().is_empty());
            assert!(editor.inputs.private_key.read(app).value().is_empty());
        });
        if mode == PrivateKeyInputMode::Paste {
            update_panel(&panel, visual, |panel, window, cx| {
                panel
                    .editor
                    .as_ref()
                    .unwrap()
                    .inputs
                    .private_key
                    .update(cx, |input, cx| {
                        input.set_value("fixture private key body", window, cx);
                    });
                panel.set_authentication_mode(HostAuthenticationMode::Password, window, cx);
                panel.set_authentication_mode(HostAuthenticationMode::PrivateKey, window, cx);
                assert!(
                    panel
                        .editor
                        .as_ref()
                        .unwrap()
                        .private_key_focus_handle(cx)
                        .is_focused(window),
                );
            });
        }
    }
}

#[gpui_kit::test]
fn no_auth_picker_renders_hint_and_produces_no_credential_changes(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(1400.)));
    visual.update(|window, _| window.activate_window());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    let password_bounds = visual.update(|window, app| {
        assert_eq!(
            panel
                .read(app)
                .editor
                .as_ref()
                .expect("editor remains open")
                .authentication_mode,
            HostAuthenticationMode::Password,
            "new SSH drafts keep password as the default"
        );
        let picker_label = crate::locale::text("Authentication method");
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .find(|item| item.label() == Some(picker_label.as_ref()))
            .expect("authentication picker is rendered")
            .bounds()
    });
    visual.simulate_click(password_bounds.center(), Default::default());
    draw(visual);
    let no_auth_bounds = visual.update(|window, _| {
        let no_auth_label = crate::locale::text("No Auth");
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .find(|item| item.label() == Some(no_auth_label.as_ref()))
            .expect("no-auth option is present in authentication picker")
            .bounds()
    });
    visual.simulate_click(no_auth_bounds.center(), Default::default());
    draw(visual);
    update_panel(&panel, visual, |panel, window, cx| {
        let editor = panel.editor.as_mut().expect("editor remains open");
        assert_eq!(editor.authentication_mode, HostAuthenticationMode::NoAuth);
        assert!(panel.editor_fields_focus.is_focused(window));
        let draft = editor.to_draft(&[], cx).expect("no-auth draft is valid");
        assert_eq!(draft.authentication_mode, HostAuthenticationMode::NoAuth);
        assert_eq!(draft.authentication, Some(SshAuthentication::NoAuth));
        assert!(editor.credential_changes(cx).is_empty());
    });
    visual.update(|window, _| {
        let hint = crate::locale::text(
            "Tries authentication without credentials first, then falls back to an empty password once if the server accepts password auth.",
        );
        let texts = gpui_kit::base::test_support::texts(window);
        assert!(
            texts
                .iter()
                .any(|snapshot| snapshot.text() == hint.as_ref() && snapshot.visible()),
            "no-auth hint must be visible in the credential area"
        );
        let secret_placeholder = crate::locale::text("Enter password");
        assert!(
            gpui_kit::base::test_support::snapshots(window)
                .iter()
                .all(|snapshot| snapshot.placeholder() != Some(secret_placeholder.as_ref())),
            "secret input is hidden in no-auth mode"
        );
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.set_authentication_mode(HostAuthenticationMode::Password, window, cx);
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn no_auth_saved_host_copy_without_credential_changes(app: &mut TestAppContext) {
    let mut host = existing_host();
    host.authentication_mode = HostAuthenticationMode::NoAuth;
    host.authentication = Some(SshAuthentication::NoAuth);
    let id = host.id.clone();
    let (_runtime, panel, visual) = fixture(app, vec![host], Vec::new());
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(1400.)));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.edit_host(&id, window, cx);
        panel.select_editor_section(HostEditorSection::Properties, window, cx);
    });
    update_panel(&panel, visual, |panel, _, cx| {
        let editor = panel.editor.as_mut().expect("saved host editor");
        assert_eq!(editor.authentication_mode, HostAuthenticationMode::NoAuth);
        assert!(!editor.is_dirty(cx));
        let draft = editor.to_draft(&[], cx).expect("no-auth saved draft");
        assert_eq!(draft.authentication_mode, HostAuthenticationMode::NoAuth);
        assert_eq!(draft.authentication, Some(SshAuthentication::NoAuth));
        assert!(editor.credential_changes(cx).is_empty());
    });
    visual.update(|window, _| {
        let hint = crate::locale::text(
            "Tries authentication without credentials first, then falls back to an empty password once if the server accepts password auth.",
        );
        let texts = gpui_kit::base::test_support::texts(window);
        assert!(
            texts
                .iter()
                .any(|snapshot| snapshot.text() == hint.as_ref() && snapshot.visible()),
            "no-auth mode shows the hint"
        );
    });
    close_clean_editor(&panel, visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.duplicate_saved_host(&id, window, cx);
    });
    update_panel(&panel, visual, |panel, _, cx| {
        let editor = panel.editor.as_mut().expect("copy editor");
        assert!(editor.original.is_none());
        assert_eq!(editor.authentication_mode, HostAuthenticationMode::NoAuth);
        let draft = editor.to_draft(&[], cx).expect("copied no-auth draft");
        assert_eq!(draft.authentication, Some(SshAuthentication::NoAuth));
        assert!(editor.credential_changes(cx).is_empty());
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn saved_private_key_source_matches_vault_priority(app: &mut TestAppContext) {
    use crate::features::connections::form::PrivateKeyInputMode;
    use dustterm_domain::connections::{CredentialRef, SshAuthentication};

    let mut host = existing_host();
    host.authentication_mode = HostAuthenticationMode::PrivateKey;
    host.authentication = Some(SshAuthentication::PrivateKey {
        path: Some("historical-key".into()),
        secret: Some(CredentialRef::new("saved-private-key").unwrap()),
        passphrase: None,
    });
    let id = host.id.clone();
    let (_runtime, panel, visual) = fixture(app, vec![host], Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.edit_host(&id, window, cx);
        let editor = panel.editor.as_mut().unwrap();
        assert_eq!(editor.private_key_input_mode, PrivateKeyInputMode::Paste);
        assert!(!editor.is_dirty(cx));
        assert!(editor.credential_changes(cx).is_empty());
        editor.select_private_key_input_mode(PrivateKeyInputMode::File, window, cx);
        assert!(editor.private_key_file_source);
        assert!(editor.is_dirty(cx));
    });
}

#[gpui_kit::test]
fn host_editor_header_renders_close_without_favorite(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    let labels = visual.update(|window, _| {
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .filter_map(|item| item.label().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    let close_label = crate::locale::text("Close connection editor");
    assert!(
        labels.iter().any(|label| label == close_label.as_ref()),
    );
    assert!(
        !labels
            .iter()
            .any(|label| label.contains("favorite")),
    );
}

#[gpui_kit::test]
fn host_editor_feedback_preserves_field_and_action_positions(app: &mut TestAppContext) {
    for local in [false, true] {
        let (runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
        visual.simulate_resize(gpui_kit::size(gpui_kit::px(1000.), gpui_kit::px(700.)));
        update_panel(&panel, visual, |panel, window, cx| {
            if local {
                panel.begin_create_local_host(None, window, cx);
            } else {
                panel.begin_create_host(window, cx);
            }
        });
        pump_runtime(&runtime, visual);
        update_panel(&panel, visual, |panel, _, cx| {
            panel.status = None;
            panel.local_hosts.status = None;
            cx.notify();
        });
        let (field, save) = if local {
            (
                "connections-local-editor-viewport",
                "connections-local-editor-save",
            )
        } else {
            ("connections-editor-username-row", "connections-editor-save")
        };
        let field_before = visual.debug_bounds(field).unwrap();
        let save_before = visual.debug_bounds(save).unwrap();
        let viewport = if local {
            "connections-local-editor-viewport"
        } else {
            "connections-editor-viewport"
        };
        let viewport_before = visual.debug_bounds(viewport).unwrap();
        update_panel(&panel, visual, |panel, _, cx| {
            if local {
                panel.local_hosts.status = Some("Test text 3".repeat(12));
            } else {
                panel.status = Some("Test text 4".repeat(12));
            }
            cx.notify();
        });
        assert!(visual.debug_bounds("connections-editor-feedback").is_none());
        assert_eq!(
            visual.debug_bounds(field).unwrap(),
            field_before
        );
        assert_eq!(
            visual.debug_bounds(save).unwrap(),
            save_before
        );
        assert_eq!(visual.debug_bounds(viewport), Some(viewport_before));
        update_panel(&panel, visual, |panel, _, cx| {
            if local {
                panel.local_hosts.status = None;
            } else {
                panel.status = None;
            }
            cx.notify();
        });
        assert!(visual.debug_bounds("connections-editor-feedback").is_none());
        assert_eq!(visual.debug_bounds(viewport), Some(viewport_before));
        assert_eq!(visual.debug_bounds(save), Some(save_before));
    }
}

#[gpui_kit::test]
fn field_error_keeps_row_and_viewport_geometry(app: &mut TestAppContext) {
    use crate::features::connections::form::{HostEditorField, HostEditorValidationIssue};

    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1000.), gpui_kit::px(700.)));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    let row = visual
        .debug_bounds("connections-editor-username-row")
        .unwrap();
    let viewport = visual.debug_bounds("connections-editor-viewport").unwrap();
    let save = visual.debug_bounds("connections-editor-save").unwrap();
    update_panel(&panel, visual, |panel, _, cx| {
        panel.editor.as_mut().unwrap().validation_issue = Some(HostEditorValidationIssue {
            field: HostEditorField::Username,
            section: HostEditorSection::Properties,
            message: "Test text 5".repeat(40),
        });
        cx.notify();
    });
    assert_eq!(
        visual.debug_bounds("connections-editor-username-row"),
        Some(row)
    );
    assert_eq!(
        visual.debug_bounds("connections-editor-viewport"),
        Some(viewport)
    );
    assert_eq!(visual.debug_bounds("connections-editor-save"), Some(save));
}

#[gpui_kit::test]
fn metadata_edits_clear_their_error_without_invalidating_probe(app: &mut TestAppContext) {
    use crate::features::connections::form::{HostEditorField, HostEditorValidationIssue};
    use dustterm_application::connections::probe::{
        ConnectionProbeOutcome, ProbeVerificationLevel,
    };

    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx)
    });
    for field in [HostEditorField::Name, HostEditorField::Tags] {
        update_panel(&panel, visual, |panel, window, cx| {
            let editor = panel.editor.as_mut().unwrap();
            editor.validation_issue = Some(HostEditorValidationIssue {
                field,
                section: HostEditorSection::Properties,
                message: "Test text 6".into(),
            });
            panel.status = Some("Test text 6".into());
            panel.probe_outcome = Some(ConnectionProbeOutcome::Verified(
                ProbeVerificationLevel::SshAuthenticated,
            ));
            let input = match field {
                HostEditorField::Name => editor.inputs.name.clone(),
                _ => editor.inputs.tags.clone(),
            };
            input.update(cx, |input, cx| input.replace_all("Fixed", window, cx));
        });
        visual.update(|_, app| {
            let panel = panel.read(app);
            assert!(panel.editor.as_ref().unwrap().validation_issue.is_none());
            assert!(panel.status.is_none());
            assert!(panel.probe_outcome.is_some());
        });
    }
}

#[gpui_kit::test]
fn interrupted_local_defaults_resume_without_overwriting_edits(app: &mut TestAppContext) {
    let (profiles, release) = delayed_profiles();
    let (runtime, panel, visual) =
        fixture_with_profiles(app, Vec::new(), Vec::new(), Some(profiles));
    for (manual_shell, manual_args) in [("", ""), ("", "--manual"), ("cmd.exe", "")] {
        let command_edited = !manual_shell.is_empty() || !manual_args.is_empty();
        update_panel(&panel, visual, |panel, window, cx| {
            panel.begin_create_local_host(None, window, cx);
        });
        pump_runtime(&runtime, visual);
        update_panel(&panel, visual, |panel, window, cx| {
            panel.activate_remote_protocol(RemoteProtocol::Ssh, window, cx);
        });
        release.add_permits(1);
        pump_runtime(&runtime, visual);
        visual.update(|_, app| {
            let editor = panel.read(app).local_hosts.editor.as_ref().unwrap();
            assert!(editor.shell.read(app).value().is_empty());
        });
        update_panel(&panel, visual, |panel, window, cx| {
            panel.activate_local_host_editor(window, cx);
            if !manual_args.is_empty() {
                panel
                    .local_hosts
                    .editor
                    .as_ref()
                    .unwrap()
                    .args
                    .update(cx, |input, cx| input.replace_all(manual_args, window, cx));
            }
            if !manual_shell.is_empty() {
                panel
                    .local_hosts
                    .editor
                    .as_ref()
                    .unwrap()
                    .shell
                    .update(cx, |input, cx| input.replace_all(manual_shell, window, cx));
            }
        });
        release.add_permits(1);
        pump_runtime(&runtime, visual);
        visual.update(|_, app| {
            let panel = panel.read(app);
            let editor = panel.local_hosts.editor.as_ref().unwrap();
            assert_eq!(
                editor.shell.read(app).value().as_str(),
                if command_edited {
                    manual_shell.to_owned()
                } else {
                    default_profile().shell
                }
            );
            assert_eq!(editor.cwd.read(app).value().as_str(), "C:\\fixture");
            assert_eq!(
                editor.args.read(app).value().as_str(),
                if command_edited {
                    manual_args
                } else {
                    "-NoLogo"
                }
            );
            assert_eq!(panel.local_host_is_dirty(app), command_edited);
        });
        if command_edited {
            update_panel(&panel, visual, |panel, window, cx| {
                panel.cancel_editor(window, cx)
            });
            visual.update(|_, app| assert!(panel.read(app).pending_editor_discard));
            update_panel(&panel, visual, |panel, window, cx| {
                panel.confirm_discard_editor(window, cx)
            });
        } else {
            close_clean_editor(&panel, visual);
        }
    }
}

#[gpui_kit::test]
fn interrupted_profile_selection_retains_request_snapshot(app: &mut TestAppContext) {
    let release_default = Arc::new(Semaphore::new(0));
    let release_selected = Arc::new(Semaphore::new(0));
    let profile = default_profile();
    let profile_id = profile.id.clone();
    let row = Arc::new(Mutex::new(VersionedProfile {
        profile,
        revision: ConfigRevision::from_sha256("stored-revision".into()),
    }));
    let profiles = ProfileService::new(
        Arc::new(DelayedProfileDirectory {
            release_default: release_default.clone(),
            selected: Some((row, release_selected.clone())),
        }),
        Arc::new(NoPlatformShellFallback),
    );
    let (runtime, panel, visual) =
        fixture_with_profiles(app, Vec::new(), Vec::new(), Some(profiles));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx)
    });
    release_default.add_permits(1);
    pump_runtime(&runtime, visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .args
            .update(cx, |input, cx| {
                input.replace_all("--before-request", window, cx)
            });
        panel.use_local_profile(profile_id, cx);
    });
    pump_runtime(&runtime, visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_remote_protocol(RemoteProtocol::Ssh, window, cx)
    });
    release_selected.add_permits(1);
    pump_runtime(&runtime, visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
        panel
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .env
            .update(cx, |input, cx| {
                input.replace_all("KEEP=after-request", window, cx)
            });
    });
    release_selected.add_permits(1);
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        let panel = panel.read(app);
        let editor = panel.local_hosts.editor.as_ref().unwrap();
        assert_eq!(editor.args.read(app).value().as_str(), "-NoLogo");
        assert_eq!(editor.env.read(app).value().as_str(), "KEEP=after-request");
        assert!(panel.local_host_is_dirty(app));
    });
}

fn pending_local_profile_fixture(
    app: &mut TestAppContext,
) -> (
    Runtime,
    Entity<ConnectionsPanel>,
    &mut VisualTestContext,
    Arc<Semaphore>,
) {
    let release_default = Arc::new(Semaphore::new(0));
    let release_selected = Arc::new(Semaphore::new(0));
    let mut selected = default_profile();
    selected.id = "fixture-selected".into();
    selected.name = "Selected Profile".into();
    selected.is_default = false;
    selected.shell = "C:\\selected\\pwsh.exe".into();
    selected.args = vec!["--selected".into()];
    selected.cwd = Some("C:\\selected".into());
    selected.env = BTreeMap::from([("SELECTED".into(), "profile".into())]);
    let profiles = ProfileService::new(
        Arc::new(DelayedProfileDirectory {
            release_default: release_default.clone(),
            selected: Some((
                Arc::new(Mutex::new(VersionedProfile {
                    profile: selected,
                    revision: ConfigRevision::from_sha256("selected-revision".into()),
                })),
                release_selected.clone(),
            )),
        }),
        Arc::new(NoPlatformShellFallback),
    );
    let (runtime, panel, visual) =
        fixture_with_profiles(app, Vec::new(), Vec::new(), Some(profiles));
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(800.), gpui_kit::px(600.)));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx)
    });
    release_default.add_permits(1);
    pump_runtime(&runtime, visual);
    update_panel(&panel, visual, |panel, _, cx| {
        panel.use_local_profile("fixture-selected".into(), cx)
    });
    pump_runtime(&runtime, visual);
    (runtime, panel, visual, release_selected)
}

#[gpui_kit::test]
fn pending_local_profile_blocks_save_until_projection_finishes(app: &mut TestAppContext) {
    let (runtime, panel, visual, release) = pending_local_profile_fixture(app);
    let before = visual
        .debug_bounds("connections-local-editor-viewport")
        .unwrap();
    let (save_bounds, profile_bounds, clickable) = visual.update(|window, _| {
        let button = gpui_kit::base::test_support::find(
            window,
            &[],
            &gpui_kit::ElementId::from("connections-local-editor-save"),
        )
        .unwrap();
        let profile = gpui_kit::base::test_support::find(
            window,
            &[],
            &gpui_kit::ElementId::from("connections-local-profile-picker"),
        )
        .unwrap();
        (button.bounds(), profile.bounds(), button.disabled() != Some(true))
    });
    assert!(!clickable);
    visual.simulate_click(profile_bounds.center(), Default::default());
    draw(visual);
    visual.update(|window, _| {
        assert!(
            gpui_kit::base::test_support::snapshots(window)
                .iter()
                .any(|node| node.visible()
                    && node.role() == Some(gpui_kit::Role::MenuItem)
                    && node.label() == Some("Selected Profile")),
        );
    });
    visual.simulate_keystrokes("escape");
    draw(visual);
    visual.simulate_click(save_bounds.center(), Default::default());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.save_local_host(window, cx);
        assert!(!panel.local_hosts.saving);
        assert!(panel.local_hosts.default_target_request.is_some());
    });
    release.add_permits(1);
    pump_runtime(&runtime, visual);
    visual.update(|window, app| {
        let panel = panel.read(app);
        let editor = panel.local_hosts.editor.as_ref().unwrap();
        assert_eq!(
            editor.shell.read(app).value().as_str(),
            "C:\\selected\\pwsh.exe"
        );
        assert_eq!(editor.args.read(app).value().as_str(), "--selected");
        assert!(panel.local_hosts.default_target_request.is_none());
        let button = gpui_kit::base::test_support::find(
            window,
            &[],
            &gpui_kit::ElementId::from("connections-local-editor-save"),
        )
        .unwrap();
        assert!(button.disabled() != Some(true));
        assert_eq!(button.bounds(), save_bounds);
        let profile = gpui_kit::base::test_support::find(
            window,
            &[],
            &gpui_kit::ElementId::from("connections-local-profile-picker"),
        )
        .unwrap();
        assert_eq!(profile.bounds(), profile_bounds);
    });
    assert_eq!(
        visual.debug_bounds("connections-local-editor-viewport"),
        Some(before),
    );
}

#[gpui_kit::test]
fn late_local_profile_preserves_frozen_save_draft_and_status(app: &mut TestAppContext) {
    for unknown in [false, true] {
        let (runtime, panel, visual, release) = pending_local_profile_fixture(app);
        update_panel(&panel, visual, |panel, _, cx| {
            panel.local_hosts.saving = !unknown;
            panel.local_hosts.save_outcome_unknown = unknown;
            panel.status = Some("Test text 7".into());
            panel.local_hosts.status = panel.status.clone();
            cx.notify();
        });
        release.add_permits(1);
        pump_runtime(&runtime, visual);
        visual.update(|_, app| {
            let panel = panel.read(app);
            let editor = panel.local_hosts.editor.as_ref().unwrap();
            let original = default_profile();
            assert_eq!(editor.shell.read(app).value().as_str(), original.shell);
            assert_eq!(editor.args.read(app).value().as_str(), "-NoLogo");
            assert_eq!(editor.cwd.read(app).value().as_str(), "C:\\fixture");
            assert_eq!(editor.env.read(app).value().as_str(), "FIXTURE=profile");
            assert_eq!(panel.status.as_deref(), Some("Test text 7"));
            assert_eq!(panel.local_hosts.status, panel.status);
            assert_eq!(panel.local_hosts.saving, !unknown);
            assert_eq!(panel.local_hosts.save_outcome_unknown, unknown);
            assert!(panel.local_hosts.default_target_request.is_none());
        });
    }
}

#[gpui_kit::test]
fn keep_editing_restores_visible_remote_and_local_input_focus(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        panel.select_editor_section(HostEditorSection::Network, window, cx);
        panel
            .editor
            .as_ref()
            .unwrap()
            .inputs
            .keepalive
            .update(cx, |input, cx| input.replace_all("45", window, cx));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        let focus = panel
            .editor
            .as_ref()
            .unwrap()
            .inputs
            .keepalive
            .read(cx)
            .focus_handle(cx);
        window.focus(&focus, cx);
        panel.cancel_editor(window, cx);
    });
    visual.update(|window, app| {
        let panel = panel.read(app);
        assert!(panel.pending_editor_discard);
        assert!(panel.discard_focus.contains_focused(window, app));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.keep_editor_open(window, cx)
    });
    visual.update(|window, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert_eq!(editor.section, HostEditorSection::Network);
        assert!(
            editor
                .inputs
                .keepalive
                .read(app)
                .focus_handle(app)
                .is_focused(window)
        );
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.cancel_editor(window, cx);
        panel.confirm_discard_editor(window, cx);
        panel.begin_create_local_host(None, window, cx);
        panel.select_local_host_section(LocalHostEditorSection::Terminal, window, cx);
        panel
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .env
            .update(cx, |input, cx| input.replace_all("KEEP=focus", window, cx));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        let focus = panel
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .env
            .read(cx)
            .focus_handle(cx);
        window.focus(&focus, cx);
        panel.cancel_editor(window, cx);
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.keep_editor_open(window, cx)
    });
    visual.update(|window, app| {
        let editor = panel.read(app).local_hosts.editor.as_ref().unwrap();
        assert_eq!(editor.section, LocalHostEditorSection::Terminal);
        assert!(editor.env.read(app).focus_handle(app).is_focused(window));
    });
}

#[gpui_kit::test]
fn keep_editing_falls_back_to_current_section_after_focus_unmount(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        panel.select_editor_section(HostEditorSection::Network, window, cx);
        panel
            .editor
            .as_ref()
            .unwrap()
            .inputs
            .keepalive
            .update(cx, |input, cx| input.replace_all("45", window, cx));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        let focus = panel
            .editor
            .as_ref()
            .unwrap()
            .inputs
            .keepalive
            .read(cx)
            .focus_handle(cx);
        window.focus(&focus, cx);
        panel.cancel_editor(window, cx);
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.select_editor_section(HostEditorSection::Terminal, window, cx)
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.keep_editor_open(window, cx)
    });
    visual.update(|window, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        assert_eq!(editor.section, HostEditorSection::Terminal);
        assert!(
            editor
                .inputs
                .term
                .read(app)
                .focus_handle(app)
                .is_focused(window)
        );
    });
}
