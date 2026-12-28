
use gpui_kit::{KeyDownEvent, Keystroke, Modifiers};
use dustterm_terminal::input::InputModifiers;

#[cfg(not(target_os = "macos"))]
use super::ctrl_insert_override_wins;
use super::{
    KeyPhase, TerminalClipboardAction, TerminalInputEvent, TerminalKey, TerminalKeyEvent,
    TerminalModes, TerminalViewportScroll, belongs_to_program, consumed_terminal_shortcut_repeat, encode_input,
    platform_preferred_terminal_text, resolve_ctrl_insert_override, resolve_terminal_shortcut,
    terminal_clipboard_action_for_platform, terminal_clipboard_shortcut, terminal_key,
    terminal_key_down_event, terminal_key_input, terminal_key_release_input,
    viewport_scroll_action, viewport_scroll_action_for_keys,
};

#[test]
fn configured_paste_replaces_the_previous_terminal_shortcut() {
    let mut settings = dustterm_application::preferences::SettingsSnapshot::default();
    let paste = settings
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.paste")
        .unwrap();
    let old = if cfg!(target_os = "macos") {
        paste.mac_binding = "Cmd+Shift+F12".to_owned();
        "cmd-v"
    } else if cfg!(target_os = "windows") {
        paste.windows_binding = "Ctrl+Shift+F12".to_owned();
        "ctrl-v"
    } else {
        paste.linux_binding = Some("Ctrl+Shift+F12".to_owned());
        "ctrl-shift-v"
    };
    let new = if cfg!(target_os = "macos") {
        "cmd-shift-f12"
    } else {
        "ctrl-shift-f12"
    };
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.update(&settings.keybindings);
    let event = |text| KeyDownEvent {
        keystroke: Keystroke::parse(text).unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event(old), false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event(new), false),
        super::keybindings::KeybindingDispatch::Action(
            crate::keybindings::KeybindingAction::TerminalPaste
        )
    );
}

#[test]
fn character_preference_keeps_altgr_in_the_terminal_input_path() {
    let mut settings = dustterm_application::preferences::SettingsSnapshot::default();
    let binding = settings
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.search")
        .unwrap();
    binding.windows_binding = "Ctrl+Alt+E".to_owned();
    binding.mac_binding = "Ctrl+Alt+E".to_owned();
    binding.linux_binding = Some("Ctrl+Alt+E".to_owned());
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.update(&settings.keybindings);
    let mut event = KeyDownEvent {
        keystroke: Keystroke::parse("ctrl-alt-e").unwrap(),
        is_held: false,
        prefer_character_input: true,
    };
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event, false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
    event.keystroke.key_char = Some("@".into());
    assert_eq!(platform_preferred_terminal_text(&event), Some("@"));
    event.keystroke.key_char = Some("\u{11}".into());
    assert_eq!(platform_preferred_terminal_text(&event), None);
    event.keystroke.key_char = Some("@".into());
    event.prefer_character_input = false;
    assert_eq!(platform_preferred_terminal_text(&event), None);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event, false),
        super::keybindings::KeybindingDispatch::Action(
            crate::keybindings::KeybindingAction::TerminalSearch
        )
    );
}

#[test]
fn consumed_terminal_shortcut_repeats_are_swallowed_until_key_release() {
    let mut settings = dustterm_application::preferences::SettingsSnapshot::default();
    let paste = settings
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.paste")
        .unwrap();
    paste.windows_binding = "Ctrl+K Ctrl+V".to_owned();
    paste.mac_binding = "Ctrl+K Ctrl+V".to_owned();
    paste.linux_binding = Some("Ctrl+K Ctrl+V".to_owned());
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.update(&settings.keybindings);
    let event = |key: &'static str, is_held| KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held,
        prefer_character_input: false,
    };
    let first = event("ctrl-k", false);
    let last = event("ctrl-v", false);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &first, false),
        super::keybindings::KeybindingDispatch::Pending
    );
    runtime.remember_terminal_shortcut_key(&first.keystroke);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event("ctrl-k", true), false),
        super::keybindings::KeybindingDispatch::Pending
    );
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &last, false),
        super::keybindings::KeybindingDispatch::Action(
            crate::keybindings::KeybindingAction::TerminalPaste
        )
    );
    runtime.remember_terminal_shortcut_key(&last.keystroke);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event("v", true), false),
        super::keybindings::KeybindingDispatch::Pending
    );
    assert!(runtime.release_terminal_shortcut_key(&Keystroke::parse("v").unwrap()));
    assert!(!runtime.release_terminal_shortcut_key(&Keystroke::parse("v").unwrap()));
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event("v", true), false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event("ctrl-x", true), false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
}

#[test]
fn terminal_shortcut_repeat_tracking_is_reset_by_focus_and_configuration() {
    let settings = dustterm_application::preferences::SettingsSnapshot::default();
    let key = Keystroke::parse("ctrl-shift-v").unwrap();
    let event = KeyDownEvent {
        keystroke: key.clone(),
        is_held: true,
        prefer_character_input: false,
    };
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.remember_terminal_shortcut_key(&key);
    runtime.clear_terminal_shortcut_keys();
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event, false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
    runtime.remember_terminal_shortcut_key(&key);
    runtime.update(&settings.keybindings);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event, false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
    runtime.remember_terminal_shortcut_key(&key);
    let mut altgr = event.clone();
    altgr.prefer_character_input = true;
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &altgr, false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
    assert!(!runtime.release_terminal_shortcut_key(&key));
}

fn key(key: TerminalKey, modifiers: InputModifiers) -> TerminalKeyEvent {
    TerminalKeyEvent {
        key,
        phase: KeyPhase::Press,
        modifiers,
    }
}

#[test]
fn legacy_printable_keys_remain_available_to_platform_text() {
    for character in ['e', 'f', '0', ' ', '.', '/', '_'] {
        assert!(
            terminal_key_input(
                key(TerminalKey::Character(character), InputModifiers::default()),
                TerminalModes::default(),
                Some(&character.to_string()),
            )
            .is_none(),
            "ordinary character must not suppress the platform text callback"
        );
    }
    assert!(
        terminal_key_input(
            key(
                TerminalKey::Character('a'),
                InputModifiers {
                    shift: true,
                    ..InputModifiers::default()
                },
            ),
            TerminalModes::default(),
            Some("A"),
        )
        .is_none()
    );
}

#[test]
fn encoded_control_and_navigation_keys_remain_terminal_owned() {
    let modes = TerminalModes::default();
    for (event, expected) in [
        (
            key(TerminalKey::Tab, InputModifiers::default()),
            b"\t".as_slice(),
        ),
        (
            key(
                TerminalKey::Tab,
                InputModifiers {
                    shift: true,
                    ..InputModifiers::default()
                },
            ),
            b"\x1b[Z".as_slice(),
        ),
        (
            key(TerminalKey::Enter, InputModifiers::default()),
            b"\r".as_slice(),
        ),
        (
            key(TerminalKey::Up, InputModifiers::default()),
            b"\x1b[A".as_slice(),
        ),
        (
            key(
                TerminalKey::Character('c'),
                InputModifiers {
                    control: true,
                    ..InputModifiers::default()
                },
            ),
            b"\x03".as_slice(),
        ),
    ] {
        let input =
            terminal_key_input(event, modes, None).expect("encoded key stays terminal-owned");
        assert_eq!(encode_input(&input, modes).as_deref(), Some(expected));
    }
}

#[test]
fn kitty_report_all_retains_one_bound_key_with_associated_text() {
    let modes = TerminalModes {
        kitty_keyboard_flags: 0b1_1000,
        ..TerminalModes::default()
    };
    let input = terminal_key_input(
        key(TerminalKey::Character('a'), InputModifiers::default()),
        modes,
        Some("A"),
    )
    .expect("Kitty report-all must not fall through to raw text");
    assert!(matches!(&input, TerminalInputEvent::KeyWithText { text, .. } if text == "A"));
    assert!(encode_input(&input, modes).is_some());
}

#[test]
fn legacy_key_then_plain_commit_produces_text_once() {
    let modes = TerminalModes::default();
    let mut bytes = Vec::new();
    if let Some(input) = terminal_key_input(
        key(TerminalKey::Character('e'), InputModifiers::default()),
        modes,
        Some("e"),
    ) {
        bytes.extend(encode_input(&input, modes).expect("returned input encodes"));
    } else {
        bytes.extend(encode_input(&TerminalInputEvent::Text("e".to_owned()), modes).unwrap());
    }
    assert_eq!(bytes, b"e");
}

#[test]
fn key_consumption_follows_encoder_across_all_kitty_flags() {
    for flags in 0..32 {
        let modes = TerminalModes {
            kitty_keyboard_flags: flags,
            ..TerminalModes::default()
        };
        for mut event in [
            key(TerminalKey::Character('a'), InputModifiers::default()),
            key(TerminalKey::Enter, InputModifiers::default()),
            key(
                TerminalKey::Character('a'),
                InputModifiers {
                    control: true,
                    alt: true,
                    ..InputModifiers::default()
                },
            ),
        ] {
            for phase in [KeyPhase::Press, KeyPhase::Repeat, KeyPhase::Release] {
                event.phase = phase;
                let expected = encode_input(&TerminalInputEvent::Key(event), modes);
                let routed = terminal_key_input(event, modes, None);
                assert_eq!(routed.is_some(), expected.is_some());
                assert_eq!(
                    routed.and_then(|input| encode_input(&input, modes)),
                    expected
                );
            }
        }
    }
}

#[test]
fn key_release_is_routed_only_when_the_terminal_protocol_encodes_it() {
    let modifiers = InputModifiers::default();
    assert!(
        terminal_key_release_input(TerminalKey::Up, modifiers, TerminalModes::default(),).is_none()
    );

    let kitty_modes = TerminalModes {
        kitty_keyboard_flags: 0b00010,
        ..TerminalModes::default()
    };
    let release = terminal_key_release_input(TerminalKey::Up, modifiers, kitty_modes)
        .expect("REPORT_EVENT_TYPES encodes a functional key release");
    assert!(encode_input(&release, kitty_modes).is_some());
}

#[test]
fn clipboard_shortcuts_route_selection_and_interrupt_without_selection() {
    let control = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    assert_eq!(
        terminal_clipboard_action_for_platform(TerminalKey::Character('c'), control, false, false),
        Some(TerminalClipboardAction::Interrupt)
    );
    assert_eq!(
        terminal_clipboard_action_for_platform(TerminalKey::Character('c'), control, true, false),
        Some(TerminalClipboardAction::CopySelection)
    );
    let control_shift = Modifiers {
        control: true,
        shift: true,
        ..Modifiers::default()
    };
    assert_eq!(
        terminal_clipboard_action_for_platform(
            TerminalKey::Character('C'),
            control_shift,
            false,
            false,
        ),
        Some(TerminalClipboardAction::CopySelection)
    );
    assert_eq!(
        terminal_clipboard_action_for_platform(
            TerminalKey::Character('v'),
            control_shift,
            false,
            false,
        ),
        None
    );
    assert_eq!(
        terminal_clipboard_action_for_platform(
            TerminalKey::Character('c'),
            Modifiers {
                control: true,
                alt: true,
                ..Modifiers::default()
            },
            true,
            false,
        ),
        None
    );
}

fn key_down(text: &str) -> KeyDownEvent {
    let os = crate::keybindings::KeybindingPlatform::current().operating_system();
    KeyDownEvent {
        keystroke: Keystroke::parse_with_os(text, os).unwrap(),
        is_held: false,
        prefer_character_input: false,
    }
}

#[test]
fn letter_f_keeps_its_keyboard_identity_in_all_phases() {
    let modes = TerminalModes {
        kitty_keyboard_flags: 0b01010,
        ..TerminalModes::default()
    };
    let modifiers = InputModifiers::default();
    let mut event = key_down("f");
    for (held, expected) in [(false, b"\x1b[102;1:1u"), (true, b"\x1b[102;1:2u")] {
        event.is_held = held;
        let key = terminal_key_down_event(&event, modifiers).unwrap();
        let input = terminal_key_input(key, modes, None).unwrap();
        assert_eq!(
            encode_input(&input, modes).as_deref(),
            Some(expected.as_slice())
        );
    }
    let key = terminal_key(&event.keystroke.key).unwrap();
    let release = terminal_key_release_input(key, modifiers, modes).unwrap();
    assert_eq!(
        encode_input(&release, modes).as_deref(),
        Some(b"\x1b[102;1:3u".as_slice())
    );
    assert_eq!(terminal_key("f1"), Some(TerminalKey::Function(1)));
    assert_eq!(terminal_key("F35"), Some(TerminalKey::Function(35)));
    for unsupported in ["f0", "f36", "f256", "fn"] {
        assert_eq!(terminal_key(unsupported), None, "{unsupported}");
    }
}

#[test]
fn modified_named_keys_do_not_fall_back_to_their_first_character() {
    for key in ["ctrl-menu", "alt-back", "ctrl-alt-forward"] {
        let event = key_down(key);
        let modifiers = super::super::input_modifiers(event.keystroke.modifiers);
        assert_eq!(terminal_key_down_event(&event, modifiers), None, "{key}");
    }
    let event = key_down("ctrl-f");
    let modifiers = super::super::input_modifiers(event.keystroke.modifiers);
    let input = TerminalInputEvent::Key(terminal_key_down_event(&event, modifiers).unwrap());
    assert_eq!(
        encode_input(&input, TerminalModes::default()),
        Some(vec![0x06])
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_ctrl_shift_v_is_an_exact_paste_fallback() {
    use super::keybindings::{KeybindingDispatch, RootKeybindingRuntime};
    use crate::keybindings::KeybindingAction;

    let mut runtime = RootKeybindingRuntime::default();
    let event = key_down("ctrl-shift-v");
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event, false),
        KeybindingDispatch::Action(KeybindingAction::TerminalPaste)
    );
    let mut held = event.clone();
    held.is_held = true;
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &held, false),
        KeybindingDispatch::Unhandled
    );
    for key in ["ctrl-v", "shift-v", "ctrl-alt-shift-v", "cmd-ctrl-shift-v"] {
        assert_eq!(
            resolve_terminal_shortcut(&mut runtime, &key_down(key), false),
            KeybindingDispatch::Unhandled,
            "{key}"
        );
    }

    let mut settings = dustterm_application::preferences::SettingsSnapshot::default();
    let search = settings
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.search")
        .unwrap();
    search.windows_binding = "Ctrl+Shift+V Ctrl+K".to_owned();
    runtime.update(&settings.keybindings);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event, false),
        KeybindingDispatch::Pending
    );
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &key_down("ctrl-k"), false),
        KeybindingDispatch::Action(KeybindingAction::TerminalSearch)
    );
}

#[test]
fn shift_insert_pastes_alongside_the_configured_default() {
    use super::keybindings::{KeybindingDispatch, RootKeybindingRuntime};
    use crate::keybindings::KeybindingAction;

    let settings = dustterm_application::preferences::SettingsSnapshot::default();
    let mut runtime = RootKeybindingRuntime::default();
    runtime.update(&settings.keybindings);
    let default_paste = if cfg!(target_os = "macos") {
        "cmd-v"
    } else if cfg!(target_os = "windows") {
        "ctrl-v"
    } else {
        "ctrl-shift-v"
    };
    let paste = KeybindingDispatch::Action(KeybindingAction::TerminalPaste);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &key_down(default_paste), false),
        paste
    );
    let shift_insert = key_down("shift-insert");
    let expected = if cfg!(any(target_os = "windows", target_os = "linux")) {
        paste
    } else {
        KeybindingDispatch::Unhandled
    };
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &shift_insert, false),
        expected
    );
    runtime.update(&[]);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &shift_insert, false),
        expected
    );
}

#[test]
fn shift_insert_paste_requires_an_exact_initial_stroke() {
    use super::keybindings::{KeybindingDispatch, RootKeybindingRuntime};

    let mut runtime = RootKeybindingRuntime::default();
    for key in ["insert", "ctrl-shift-insert", "alt-shift-insert"] {
        assert_eq!(
            resolve_terminal_shortcut(&mut runtime, &key_down(key), false),
            KeybindingDispatch::Unhandled,
            "{key} must retain its terminal routing"
        );
    }
    let event = key_down("shift-insert");
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &event, true),
        KeybindingDispatch::Unhandled
    );
    for modifiers in [
        Modifiers {
            platform: true,
            ..event.keystroke.modifiers
        },
        Modifiers {
            function: true,
            ..event.keystroke.modifiers
        },
    ] {
        let mut changed = event.clone();
        changed.keystroke.modifiers = modifiers;
        assert_eq!(
            resolve_terminal_shortcut(&mut runtime, &changed, false),
            KeybindingDispatch::Unhandled
        );
    }
    let mut preferred = event.clone();
    preferred.prefer_character_input = true;
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &preferred, false),
        KeybindingDispatch::Unhandled
    );
    let mut held = event;
    held.is_held = true;
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &held, false),
        KeybindingDispatch::Unhandled
    );
}

#[test]
fn configured_shortcuts_take_priority_over_shift_insert_paste() {
    use super::keybindings::{KeybindingDispatch, RootKeybindingRuntime};
    use crate::keybindings::KeybindingAction;

    let mut settings = dustterm_application::preferences::SettingsSnapshot::default();
    let shift_insert = key_down("shift-insert");
    let ctrl_k = key_down("ctrl-k");
    let mut runtime = RootKeybindingRuntime::default();
    for sequence in ["Shift+Insert", "Shift+Insert Ctrl+K", "Ctrl+K Shift+Insert"] {
        let search = settings
            .keybindings
            .iter_mut()
            .find(|binding| binding.action == "terminal.search")
            .unwrap();
        search.windows_binding = sequence.to_owned();
        search.mac_binding = sequence.to_owned();
        search.linux_binding = Some(sequence.to_owned());
        runtime.update(&settings.keybindings);
        let last = match sequence {
            "Shift+Insert Ctrl+K" => {
                assert_eq!(
                    resolve_terminal_shortcut(&mut runtime, &shift_insert, false),
                    KeybindingDispatch::Pending
                );
                &ctrl_k
            }
            "Ctrl+K Shift+Insert" => {
                assert_eq!(
                    resolve_terminal_shortcut(&mut runtime, &ctrl_k, false),
                    KeybindingDispatch::Pending
                );
                &shift_insert
            }
            _ => &shift_insert,
        };
        assert_eq!(
            resolve_terminal_shortcut(&mut runtime, last, false),
            KeybindingDispatch::Action(KeybindingAction::TerminalSearch)
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn settings_with_terminal_paste(
    sequence: &str,
) -> dustterm_application::preferences::SettingsSnapshot {
    let mut settings = dustterm_application::preferences::SettingsSnapshot::default();
    let paste = settings
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.paste")
        .unwrap();
    paste.windows_binding = sequence.to_owned();
    paste.mac_binding = sequence.to_owned();
    paste.linux_binding = Some(sequence.to_owned());
    settings
}

#[cfg(not(target_os = "macos"))]
#[test]
fn configured_ctrl_insert_precedes_the_default_copy_gesture() {
    let event = key_down("ctrl-insert");
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.update(&dustterm_application::preferences::SettingsSnapshot::default().keybindings);
    let unconfigured =
        resolve_ctrl_insert_override(&mut runtime, TerminalKey::Insert, &event, false);
    assert_eq!(
        unconfigured,
        Some(super::keybindings::KeybindingDispatch::Unhandled)
    );
    assert!(!ctrl_insert_override_wins(unconfigured.as_ref()));
    assert_eq!(
        terminal_clipboard_shortcut(TerminalKey::Insert, &event, true, false),
        Some(TerminalClipboardAction::CopySelection)
    );

    let settings = settings_with_terminal_paste("Ctrl+Insert");
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.update(&settings.keybindings);
    let configured = resolve_ctrl_insert_override(&mut runtime, TerminalKey::Insert, &event, false);
    assert_eq!(
        configured,
        Some(super::keybindings::KeybindingDispatch::Action(
            crate::keybindings::KeybindingAction::TerminalPaste
        ))
    );
    assert!(ctrl_insert_override_wins(configured.as_ref()));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_insert_keeps_configured_sequence_priority_over_local_copy() {
    let settings = settings_with_terminal_paste("Ctrl+K Ctrl+Insert");
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.update(&settings.keybindings);
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &key_down("ctrl-k"), false),
        super::keybindings::KeybindingDispatch::Pending
    );
    let second = resolve_ctrl_insert_override(
        &mut runtime,
        TerminalKey::Insert,
        &key_down("ctrl-insert"),
        false,
    );
    assert_eq!(
        second,
        Some(super::keybindings::KeybindingDispatch::Action(
            crate::keybindings::KeybindingAction::TerminalPaste
        ))
    );
    assert!(ctrl_insert_override_wins(second.as_ref()));

    let settings = settings_with_terminal_paste("Ctrl+Insert Ctrl+V");
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    runtime.update(&settings.keybindings);
    let prefix = resolve_ctrl_insert_override(
        &mut runtime,
        TerminalKey::Insert,
        &key_down("ctrl-insert"),
        false,
    );
    assert_eq!(
        prefix,
        Some(super::keybindings::KeybindingDispatch::Pending)
    );
    assert!(ctrl_insert_override_wins(prefix.as_ref()));
}

#[test]
fn ctrl_insert_override_only_accepts_exact_physical_shortcut() {
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    let event = key_down("ctrl-insert");
    for modifiers in [
        Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        },
        Modifiers {
            control: true,
            alt: true,
            ..Modifiers::default()
        },
        Modifiers {
            control: true,
            platform: true,
            ..Modifiers::default()
        },
        Modifiers {
            control: true,
            function: true,
            ..Modifiers::default()
        },
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    ] {
        let mut mixed = event.clone();
        mixed.keystroke.modifiers = modifiers;
        assert_eq!(
            resolve_ctrl_insert_override(&mut runtime, TerminalKey::Insert, &mixed, false),
            None,
            "mixed modifiers must keep their original routing"
        );
    }

    let mut altgr = event.clone();
    altgr.prefer_character_input = true;
    assert_eq!(
        resolve_ctrl_insert_override(&mut runtime, TerminalKey::Insert, &altgr, false),
        None
    );
    assert_eq!(
        resolve_ctrl_insert_override(&mut runtime, TerminalKey::Insert, &event, true),
        None
    );
    assert_eq!(
        resolve_ctrl_insert_override(&mut runtime, TerminalKey::Character('c'), &event, false),
        None
    );
    if cfg!(target_os = "macos") {
        assert_eq!(
            resolve_ctrl_insert_override(&mut runtime, TerminalKey::Insert, &event, false),
            None
        );
    }
}

#[test]
fn ctrl_insert_is_a_windows_linux_copy_shortcut_only() {
    let control = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    assert_eq!(
        terminal_clipboard_action_for_platform(TerminalKey::Insert, control, false, false),
        Some(TerminalClipboardAction::CopySelection)
    );
    assert_eq!(
        terminal_clipboard_action_for_platform(TerminalKey::Insert, control, true, false),
        Some(TerminalClipboardAction::CopySelection)
    );
    assert_eq!(
        terminal_clipboard_action_for_platform(TerminalKey::Insert, control, true, true),
        None
    );
    for modifiers in [
        Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        },
        Modifiers {
            control: true,
            platform: true,
            ..Modifiers::default()
        },
        Modifiers {
            control: true,
            function: true,
            ..Modifiers::default()
        },
        Modifiers {
            control: true,
            alt: true,
            ..Modifiers::default()
        },
        Modifiers::default(),
    ] {
        assert_eq!(
            terminal_clipboard_action_for_platform(TerminalKey::Insert, modifiers, true, false),
            None,
            "mixed modifiers must not trigger the local copy shortcut"
        );
    }
}

#[test]
fn clipboard_uses_raw_physical_modifiers_without_mixed_shortcuts() {
    let command = Modifiers {
        platform: true,
        ..Modifiers::default()
    };
    assert_eq!(
        terminal_clipboard_action_for_platform(TerminalKey::Character('c'), command, false, true,),
        Some(TerminalClipboardAction::CopySelection)
    );
    assert_eq!(
        terminal_clipboard_action_for_platform(TerminalKey::Character('c'), command, false, false,),
        None,
        "Win+C is a system shortcut, not a terminal copy"
    );
    for modifiers in [
        Modifiers {
            platform: true,
            alt: true,
            ..Modifiers::default()
        },
        Modifiers {
            platform: true,
            control: true,
            ..Modifiers::default()
        },
        Modifiers {
            platform: true,
            shift: true,
            ..Modifiers::default()
        },
        Modifiers {
            platform: true,
            function: true,
            ..Modifiers::default()
        },
    ] {
        assert_eq!(
            terminal_clipboard_action_for_platform(
                TerminalKey::Character('c'),
                modifiers,
                true,
                true,
            ),
            None,
            "macOS copy must use exact raw Cmd+C modifiers"
        );
    }
}

#[test]
fn clipboard_shortcut_honors_character_input_and_ime_gate() {
    let ctrl_insert = KeyDownEvent {
        keystroke: Keystroke::parse("ctrl-insert").unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    assert_eq!(
        terminal_clipboard_shortcut(TerminalKey::Insert, &ctrl_insert, true, false),
        terminal_clipboard_action_for_platform(
            TerminalKey::Insert,
            ctrl_insert.keystroke.modifiers,
            true,
            cfg!(target_os = "macos"),
        )
    );
    let mut gated = ctrl_insert.clone();
    gated.prefer_character_input = true;
    assert_eq!(
        terminal_clipboard_shortcut(TerminalKey::Insert, &gated, true, false),
        None
    );
    assert_eq!(
        terminal_clipboard_shortcut(TerminalKey::Insert, &ctrl_insert, true, true),
        None
    );

    let ctrl_c = KeyDownEvent {
        keystroke: Keystroke::parse("ctrl-c").unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    assert_eq!(
        terminal_clipboard_shortcut(TerminalKey::Character('c'), &ctrl_c, false, false),
        Some(TerminalClipboardAction::Interrupt)
    );
}

#[test]
fn local_copy_repeat_tracking_survives_modifier_release() {
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    let press = KeyDownEvent {
        keystroke: Keystroke::parse("ctrl-insert").unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    runtime.remember_terminal_shortcut_key(&press.keystroke);
    let repeat_without_control = KeyDownEvent {
        keystroke: Keystroke::parse("insert").unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &repeat_without_control, false),
        super::keybindings::KeybindingDispatch::Pending
    );
    assert!(runtime.release_terminal_shortcut_key(&repeat_without_control.keystroke));
    assert_eq!(
        resolve_terminal_shortcut(&mut runtime, &repeat_without_control, false),
        super::keybindings::KeybindingDispatch::Unhandled
    );
}

#[test]
fn consumed_copy_and_paste_repeats_cannot_recompute_into_other_actions() {
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    let copy_press = Keystroke::parse("ctrl-c").unwrap();
    runtime.remember_terminal_shortcut_key(&copy_press);
    let copy_repeat = KeyDownEvent {
        keystroke: copy_press,
        is_held: true,
        prefer_character_input: false,
    };
    assert_eq!(
        terminal_clipboard_action_for_platform(
            TerminalKey::Character('c'),
            copy_repeat.keystroke.modifiers,
            false,
            false,
        ),
        Some(TerminalClipboardAction::Interrupt)
    );
    assert!(consumed_terminal_shortcut_repeat(&runtime, &copy_repeat));

    let mut paste_runtime = super::keybindings::RootKeybindingRuntime::default();
    paste_runtime.remember_terminal_shortcut_key(&Keystroke::parse("shift-insert").unwrap());
    let paste_repeat = KeyDownEvent {
        keystroke: Keystroke::parse("insert").unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    assert!(consumed_terminal_shortcut_repeat(
        &paste_runtime,
        &paste_repeat
    ));
    assert_eq!(
        terminal_clipboard_action_for_platform(
            TerminalKey::Insert,
            paste_repeat.keystroke.modifiers,
            true,
            false,
        ),
        None
    );

    let untracked_repeat = KeyDownEvent {
        keystroke: Keystroke::parse("ctrl-c").unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    assert!(!consumed_terminal_shortcut_repeat(
        &super::keybindings::RootKeybindingRuntime::default(),
        &untracked_repeat,
    ));
    let mut prefer_character_input = copy_repeat.clone();
    prefer_character_input.prefer_character_input = true;
    assert!(!consumed_terminal_shortcut_repeat(
        &runtime,
        &prefer_character_input
    ));
}

#[test]
fn tracked_scroll_repeats_keep_scrolling_and_swallow_orphans() {
    let mut runtime = super::keybindings::RootKeybindingRuntime::default();
    let press = Keystroke::parse("shift-pageup").unwrap();
    runtime.remember_terminal_shortcut_key(&press);
    let repeat = KeyDownEvent {
        keystroke: press.clone(),
        is_held: true,
        prefer_character_input: false,
    };
    let shift = InputModifiers {
        shift: true,
        ..InputModifiers::default()
    };
    assert!(consumed_terminal_shortcut_repeat(&runtime, &repeat));
    assert!(!runtime.is_terminal_scroll_key(&press));
    runtime.remember_terminal_scroll_key(&press);
    assert!(runtime.is_terminal_scroll_key(&press));
    assert_eq!(
        viewport_scroll_action(TerminalKey::PageUp, shift, TerminalModes::default(), 24),
        Some(TerminalViewportScroll::Relative(24))
    );
    assert_eq!(
        viewport_scroll_action(
            TerminalKey::PageUp,
            shift,
            TerminalModes {
                kitty_keyboard_flags: 1,
                ..TerminalModes::default()
            },
            24,
        ),
        None
    );
    assert!(runtime.release_terminal_shortcut_key(&press));
    assert!(!consumed_terminal_shortcut_repeat(&runtime, &repeat));
}

#[test]
fn viewport_shortcuts_page_and_jump_only_on_primary_screen() {
    let shift = InputModifiers {
        shift: true,
        ..InputModifiers::default()
    };
    assert_eq!(
        viewport_scroll_action(TerminalKey::PageUp, shift, TerminalModes::default(), 24),
        Some(TerminalViewportScroll::Relative(24))
    );
    assert_eq!(
        viewport_scroll_action(TerminalKey::PageDown, shift, TerminalModes::default(), 24),
        Some(TerminalViewportScroll::Relative(-24))
    );
    for key in [
        TerminalKey::Up,
        TerminalKey::Down,
        TerminalKey::Home,
        TerminalKey::End,
    ] {
        assert_eq!(
            viewport_scroll_action(key, shift, TerminalModes::default(), 24),
            None
        );
    }
    let control_shift = InputModifiers {
        control: true,
        shift: true,
        ..InputModifiers::default()
    };
    assert_eq!(
        viewport_scroll_action(
            TerminalKey::Home,
            control_shift,
            TerminalModes::default(),
            24,
        ),
        Some(TerminalViewportScroll::Absolute(usize::MAX))
    );
    assert_eq!(
        viewport_scroll_action(
            TerminalKey::End,
            control_shift,
            TerminalModes::default(),
            24,
        ),
        Some(TerminalViewportScroll::Absolute(0))
    );
    assert_eq!(
        viewport_scroll_action(
            TerminalKey::PageUp,
            shift,
            TerminalModes {
                alternate_screen: true,
                ..TerminalModes::default()
            },
            24,
        ),
        None
    );
    assert_eq!(
        viewport_scroll_action(
            TerminalKey::PageUp,
            shift,
            TerminalModes {
                kitty_keyboard_flags: 1,
                ..TerminalModes::default()
            },
            24,
        ),
        None
    );
}

#[test]
fn history_viewport_shortcuts_ignore_retired_tui_modes() {
    let shift = InputModifiers {
        shift: true,
        ..InputModifiers::default()
    };
    let control_shift = InputModifiers {
        control: true,
        shift: true,
        ..InputModifiers::default()
    };

    assert_eq!(
        viewport_scroll_action_for_keys(TerminalKey::PageUp, shift, 24),
        Some(TerminalViewportScroll::Relative(24))
    );
    assert_eq!(
        viewport_scroll_action_for_keys(TerminalKey::PageDown, shift, 24),
        Some(TerminalViewportScroll::Relative(-24))
    );
    assert_eq!(
        viewport_scroll_action_for_keys(TerminalKey::Home, control_shift, 24),
        Some(TerminalViewportScroll::Absolute(usize::MAX))
    );
    assert_eq!(
        viewport_scroll_action_for_keys(TerminalKey::End, control_shift, 24),
        Some(TerminalViewportScroll::Absolute(0))
    );
    assert_eq!(
        viewport_scroll_action_for_keys(TerminalKey::PageUp, InputModifiers::default(), 24),
        None
    );
}

#[test]
fn transient_disconnect_status_matcher_only_clears_disconnect_notices() {
    assert!(super::is_silent_write_disconnect_race(
        "The terminal session cannot be written to right now"
    ));
    assert!(super::is_silent_write_disconnect_race(
        "The visible terminal input target or generation expired"
    ));
    assert!(!super::is_silent_write_disconnect_race("Writing the terminal input timed out"));
    assert!(super::is_transient_disconnect_status(
        "The terminal session cannot be written to right now"
    ));
    assert!(super::is_transient_disconnect_status(
        "The visible terminal input target or generation expired"
    ));
    assert!(super::is_transient_disconnect_status("Writing the terminal input timed out"));
    assert!(super::is_transient_disconnect_status("Flushing the terminal input timed out"));
    assert!(!super::is_transient_disconnect_status(
        "SSH authentication failed"
    ));
    assert!(!super::is_transient_disconnect_status(
        "There is no terminal selection to copy."
    ));
}

#[test]
fn backtab_key_name_maps_to_terminal_backtab() {
    assert_eq!(super::terminal_key("backtab"), Some(TerminalKey::BackTab));
    assert_eq!(super::terminal_key("BackTab"), Some(TerminalKey::BackTab));
}

#[test]
fn a_full_screen_program_gets_ctrl_x_but_not_a_combined_shortcut() {
    let press = |keys: &'static str| KeyDownEvent {
        keystroke: Keystroke::parse(keys).unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    let clear = super::keybindings::KeybindingDispatch::Action(
        crate::keybindings::KeybindingAction::TerminalClearScrollback,
    );
    let search = super::keybindings::KeybindingDispatch::Action(
        crate::keybindings::KeybindingAction::TerminalSearch,
    );
    assert!(belongs_to_program(&clear, &press("ctrl-x")));
    assert!(!belongs_to_program(&clear, &press("ctrl-shift-k")));
    assert!(!belongs_to_program(&clear, &press("ctrl-f9")));
    assert!(!belongs_to_program(&search, &press("ctrl-f")));
}
