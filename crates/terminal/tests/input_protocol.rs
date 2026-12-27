//! Keyboard protocol contract tests kept outside terminal production sources.

use dustterm_terminal::{
    TerminalModes,
    input::{
        InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyAlternates,
        TerminalKeyEvent, TerminalMouseAction, TerminalMouseButton, TerminalMouseEvent, WheelInput,
        encode_input,
    },
    snapshot::MouseTrackingMode,
};

fn modes(flags: u8) -> TerminalModes {
    TerminalModes {
        kitty_keyboard_flags: flags,
        ..TerminalModes::default()
    }
}

fn key(key: TerminalKey, modifiers: InputModifiers, phase: KeyPhase) -> TerminalInputEvent {
    TerminalInputEvent::Key(TerminalKeyEvent {
        key,
        modifiers,
        phase,
    })
}

#[test]
fn disambiguation_keeps_canonical_navigation_and_function_sequences() {
    assert_eq!(
        encode_input(
            &key(TerminalKey::Up, InputModifiers::default(), KeyPhase::Press),
            modes(1)
        ),
        Some(b"\x1b[A".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Function(1),
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(1)
        ),
        Some(b"\x1b[P".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Insert,
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(1)
        ),
        Some(b"\x1b[2~".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Character('i'),
                InputModifiers {
                    shift: true,
                    control: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Press,
            ),
            modes(1),
        ),
        Some(b"\x1b[105;6u".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Escape,
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(1)
        ),
        Some(b"\x1b[27u".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Function(21),
                InputModifiers::default(),
                KeyPhase::Press
            ),
            TerminalModes::default()
        ),
        Some(b"\x1b[57384u".to_vec())
    );
}

#[test]
fn event_types_are_reported_for_navigation_and_modified_text_keys() {
    let event_flags = 0b0001 | 0b0010;
    assert_eq!(
        encode_input(
            &key(TerminalKey::Up, InputModifiers::default(), KeyPhase::Press),
            modes(event_flags)
        ),
        Some(b"\x1b[A".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Escape,
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(0b0010)
        ),
        Some(b"\x1b[27;1:1u".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(TerminalKey::Up, InputModifiers::default(), KeyPhase::Repeat),
            modes(event_flags)
        ),
        Some(b"\x1b[1;1:2A".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Up,
                InputModifiers::default(),
                KeyPhase::Release
            ),
            modes(event_flags)
        ),
        Some(b"\x1b[1;1:3A".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Character('c'),
                InputModifiers {
                    control: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Release,
            ),
            modes(event_flags),
        ),
        Some(b"\x1b[99;5:3u".to_vec())
    );
}

#[test]
fn kitty_navigation_keeps_dedicated_sequences_across_enhancements() {
    for (terminal_key, press, release) in [
        (TerminalKey::Left, "D", "1;5:3D"),
        (TerminalKey::Right, "C", "1;5:3C"),
        (TerminalKey::Up, "A", "1;5:3A"),
        (TerminalKey::Down, "B", "1;5:3B"),
        (TerminalKey::Home, "H", "1;5:3H"),
        (TerminalKey::End, "F", "1;5:3F"),
        (TerminalKey::Insert, "2~", "2;5:3~"),
        (TerminalKey::Delete, "3~", "3;5:3~"),
        (TerminalKey::PageUp, "5~", "5;5:3~"),
        (TerminalKey::PageDown, "6~", "6;5:3~"),
    ] {
        let pressed = key(terminal_key, InputModifiers::default(), KeyPhase::Press);
        for flags in [0b00001, 0b00010, 0b01000, 0b01010] {
            let modes = TerminalModes {
                application_cursor: true,
                ..modes(flags)
            };
            assert_eq!(
                encode_input(&pressed, modes),
                Some(format!("\x1b[{press}").into_bytes()),
                "{terminal_key:?}, flags {flags:05b}"
            );
        }
        let released = key(
            terminal_key,
            InputModifiers {
                control: true,
                ..InputModifiers::default()
            },
            KeyPhase::Release,
        );
        assert_eq!(encode_input(&released, modes(0b01000)), None);
        assert_eq!(
            encode_input(&released, modes(0b01010)),
            Some(format!("\x1b[{release}").into_bytes())
        );
    }
}

#[test]
fn report_all_uses_dedicated_key_formats_without_leaking_raw_text() {
    let all_with_types = 0b01000 | 0b00010;
    assert_eq!(
        encode_input(
            &key(TerminalKey::Up, InputModifiers::default(), KeyPhase::Press),
            modes(all_with_types)
        ),
        Some(b"\x1b[A".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Function(1),
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(all_with_types)
        ),
        Some(b"\x1b[P".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Enter,
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(all_with_types)
        ),
        Some(b"\x1b[13;1:1u".to_vec())
    );
    assert_eq!(
        encode_input(&TerminalInputEvent::Text("A".into()), modes(0b01000)),
        None
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Character('a'),
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(0b01000)
        ),
        Some(b"\x1b[97u".to_vec())
    );
}

#[test]
fn key_with_text_reports_codepoints_and_available_shifted_key() {
    let event = TerminalInputEvent::KeyWithText {
        event: TerminalKeyEvent {
            key: TerminalKey::Character('a'),
            phase: KeyPhase::Press,
            modifiers: InputModifiers {
                shift: true,
                ..InputModifiers::default()
            },
        },
        text: "A🙂".into(),
        alternates: TerminalKeyAlternates {
            shifted: Some('A'),
            base_layout: None,
        },
    };
    assert_eq!(
        encode_input(&event, modes(0b01000 | 0b10000 | 0b00100 | 0b00010)),
        Some(b"\x1b[97:65;2:1;65:128578u".to_vec())
    );
    let release = TerminalInputEvent::KeyWithText {
        event: TerminalKeyEvent {
            key: TerminalKey::Character('a'),
            phase: KeyPhase::Release,
            modifiers: InputModifiers::default(),
        },
        text: "a".into(),
        alternates: TerminalKeyAlternates::default(),
    };
    assert_eq!(
        encode_input(&release, modes(0b01000 | 0b10000 | 0b00010)),
        Some(b"\x1b[97;1:3u".to_vec())
    );
}

#[test]
fn text_only_and_associated_text_respect_kitty_codepoint_rules() {
    assert_eq!(
        encode_input(
            &TerminalInputEvent::Text("\u{6c49}\u{5b57}".into()),
            modes(0b01000 | 0b10000)
        ),
        Some(b"\x1b[0;;27721:23383u".to_vec())
    );
    let event = TerminalInputEvent::KeyWithText {
        event: TerminalKeyEvent {
            key: TerminalKey::Character('a'),
            phase: KeyPhase::Press,
            modifiers: InputModifiers::default(),
        },
        text: "a\nb".into(),
        alternates: TerminalKeyAlternates::default(),
    };
    assert_eq!(
        encode_input(&event, modes(0b01000 | 0b10000)),
        Some(b"\x1b[97;1;97:98u".to_vec())
    );
    assert_eq!(
        encode_input(&TerminalInputEvent::Text("IME".into()), modes(0b10000)),
        Some(b"IME".to_vec())
    );
}

#[test]
fn legacy_modifiers_follow_vt_and_kitty_mappings() {
    for (character, expected) in [
        ('3', 0x1b),
        ('4', 0x1c),
        ('5', 0x1d),
        ('6', 0x1e),
        ('7', 0x1f),
        ('8', 0x7f),
        ('?', 0x7f),
    ] {
        assert_eq!(
            encode_input(
                &key(
                    TerminalKey::Character(character),
                    InputModifiers {
                        control: true,
                        ..InputModifiers::default()
                    },
                    KeyPhase::Press,
                ),
                TerminalModes::default(),
            ),
            Some(vec![expected])
        );
    }
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Character('i'),
                InputModifiers {
                    shift: true,
                    control: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Press,
            ),
            TerminalModes::default(),
        ),
        Some(b"\x1b[105;6u".to_vec())
    );
    let alt_shift = TerminalInputEvent::KeyWithText {
        event: TerminalKeyEvent {
            key: TerminalKey::Character('a'),
            phase: KeyPhase::Press,
            modifiers: InputModifiers {
                shift: true,
                alt: true,
                ..InputModifiers::default()
            },
        },
        text: "A".into(),
        alternates: TerminalKeyAlternates::default(),
    };
    assert_eq!(
        encode_input(&alt_shift, TerminalModes::default()),
        Some(b"\x1bA".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Tab,
                InputModifiers {
                    shift: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Press
            ),
            TerminalModes::default()
        ),
        Some(b"\x1b[Z".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Tab,
                InputModifiers {
                    shift: true,
                    control: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Press
            ),
            TerminalModes::default()
        ),
        Some(b"\x1b[9;6u".to_vec())
    );
}

/// Legacy modifier disambiguation encodes Unicode scalar values, never the printable glyph itself.
#[test]
fn legacy_kitty_compatible_character_keys_use_unicode_codepoints() {
    for (character, modifiers, expected) in [
        (
            'i',
            InputModifiers {
                shift: true,
                control: true,
                ..InputModifiers::default()
            },
            b"\x1b[105;6u".to_vec(),
        ),
        (
            'I',
            InputModifiers {
                super_key: true,
                ..InputModifiers::default()
            },
            b"\x1b[73;9u".to_vec(),
        ),
        (
            '\u{6c49}',
            InputModifiers {
                shift: true,
                control: true,
                ..InputModifiers::default()
            },
            b"\x1b[27721;6u".to_vec(),
        ),
        (
            '🙂',
            InputModifiers {
                super_key: true,
                ..InputModifiers::default()
            },
            b"\x1b[128578;9u".to_vec(),
        ),
    ] {
        assert_eq!(
            encode_input(
                &key(
                    TerminalKey::Character(character),
                    modifiers,
                    KeyPhase::Press
                ),
                TerminalModes::default(),
            ),
            Some(expected),
            "character {character:?} must be encoded as its Unicode codepoint"
        );
    }
}

#[test]
fn paste_keeps_bracketed_paste_framing_in_kitty_modes() {
    let event = TerminalInputEvent::Paste("one\n\u{4e8c}".into());
    assert_eq!(
        encode_input(
            &event,
            TerminalModes {
                bracketed_paste: true,
                kitty_keyboard_flags: 0b11000,
                ..TerminalModes::default()
            },
        ),
        Some("\x1b[200~one\n\u{4e8c}\x1b[201~".as_bytes().to_vec())
    );
}

#[test]
fn ordinary_paste_normalizes_line_endings_without_duplicate_carriage_returns() {
    let event = TerminalInputEvent::Paste("\u{524d}\r\n\u{4e2d}\n\u{540e}\r\u{5355}\r".into());
    assert_eq!(
        encode_input(&event, TerminalModes::default()),
        Some("\u{524d}\r\u{4e2d}\r\u{540e}\r\u{5355}\r".as_bytes().to_vec())
    );
}

#[test]
fn bracketed_paste_preserves_unicode_and_line_endings() {
    let event = TerminalInputEvent::Paste("\u{6c49}\r\n\u{5b57}\n🙂\r\u{5c3e}".into());
    assert_eq!(
        encode_input(
            &event,
            TerminalModes {
                bracketed_paste: true,
                ..TerminalModes::default()
            }
        ),
        Some("\x1b[200~\u{6c49}\r\n\u{5b57}\n🙂\r\u{5c3e}\x1b[201~".as_bytes().to_vec())
    );
}

#[test]
fn bracketed_paste_filters_escape_and_interrupt_bytes_from_payload() {
    let event = TerminalInputEvent::Paste("\u{524d}\x1b[201~\u{4e2d}\x03\u{540e}\x1b[200~".into());
    let encoded = encode_input(
        &event,
        TerminalModes {
            bracketed_paste: true,
            ..TerminalModes::default()
        },
    )
    .unwrap();

    assert_eq!(encoded, "\x1b[200~\u{524d}[201~\u{4e2d}\u{540e}[200~\x1b[201~".as_bytes());
    assert_eq!(
        encoded
            .windows(b"\x1b[201~".len())
            .filter(|window| window.starts_with(b"\x1b[201~"))
            .count(),
        1
    );
}

#[test]
fn empty_paste_keeps_existing_mode_dependent_encoding() {
    assert_eq!(
        encode_input(
            &TerminalInputEvent::Paste(String::new()),
            TerminalModes::default()
        ),
        Some(Vec::new())
    );
    assert_eq!(
        encode_input(
            &TerminalInputEvent::Paste(String::new()),
            TerminalModes {
                bracketed_paste: true,
                ..TerminalModes::default()
            }
        ),
        Some(b"\x1b[200~\x1b[201~".to_vec())
    );
}

#[test]
fn text_input_keeps_raw_bytes_independent_of_bracketed_paste_mode() {
    let text = "\u{6c49}\r\n\u{5b57}\n\x1b[201~\x03";
    assert_eq!(
        encode_input(
            &TerminalInputEvent::Text(text.to_owned()),
            TerminalModes {
                bracketed_paste: true,
                ..TerminalModes::default()
            }
        ),
        Some(text.as_bytes().to_vec())
    );
}

#[test]
fn legacy_ctrl_brackets_map_to_vt_control_bytes() {
    for (character, expected) in [
        ('[', 0x1b),
        ('\\', 0x1c),
        (']', 0x1d),
        ('^', 0x1e),
        ('_', 0x1f),
        ('/', 0x1f),
        ('4', 0x1c),
        ('5', 0x1d),
    ] {
        assert_eq!(
            encode_input(
                &key(
                    TerminalKey::Character(character),
                    InputModifiers {
                        control: true,
                        ..InputModifiers::default()
                    },
                    KeyPhase::Press,
                ),
                TerminalModes::default(),
            ),
            Some(vec![expected]),
            "Ctrl+{character:?} must use the VT control byte"
        );
    }
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Character('['),
                InputModifiers {
                    shift: true,
                    control: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Press,
            ),
            TerminalModes::default(),
        ),
        Some(b"\x1b[91;6u".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Character(']'),
                InputModifiers {
                    alt: true,
                    control: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Press,
            ),
            TerminalModes::default(),
        ),
        Some(vec![0x1b, 0x1d])
    );
}

#[test]
fn application_cursor_home_end_use_ss3_only_without_modifiers() {
    let application = TerminalModes {
        application_cursor: true,
        ..TerminalModes::default()
    };
    let plain = |terminal_key| key(terminal_key, InputModifiers::default(), KeyPhase::Press);

    assert_eq!(
        encode_input(&plain(TerminalKey::Home), TerminalModes::default()),
        Some(b"\x1b[H".to_vec())
    );
    assert_eq!(
        encode_input(&plain(TerminalKey::End), TerminalModes::default()),
        Some(b"\x1b[F".to_vec())
    );
    assert_eq!(
        encode_input(&plain(TerminalKey::Home), application),
        Some(b"\x1bOH".to_vec())
    );
    assert_eq!(
        encode_input(&plain(TerminalKey::End), application),
        Some(b"\x1bOF".to_vec())
    );

    let shift = InputModifiers {
        shift: true,
        ..InputModifiers::default()
    };
    let control = InputModifiers {
        control: true,
        ..InputModifiers::default()
    };
    assert_eq!(
        encode_input(&key(TerminalKey::Home, shift, KeyPhase::Press), application),
        Some(b"\x1b[1;2H".to_vec())
    );
    assert_eq!(
        encode_input(&key(TerminalKey::End, shift, KeyPhase::Press), application),
        Some(b"\x1b[1;2F".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(TerminalKey::Home, control, KeyPhase::Press),
            application
        ),
        Some(b"\x1b[1;5H".to_vec())
    );

    assert_eq!(
        encode_input(&plain(TerminalKey::Up), application),
        Some(b"\x1bOA".to_vec())
    );
    assert_eq!(
        encode_input(&plain(TerminalKey::Insert), application),
        Some(b"\x1b[2~".to_vec())
    );
    assert_eq!(
        encode_input(&plain(TerminalKey::PageUp), application),
        Some(b"\x1b[5~".to_vec())
    );
}

#[test]
fn kitty_f3_avoids_cursor_position_report_in_progressive_modes() {
    let f3 = |modifiers: InputModifiers, phase| key(TerminalKey::Function(3), modifiers, phase);
    let control = InputModifiers {
        control: true,
        ..InputModifiers::default()
    };
    let shift = InputModifiers {
        shift: true,
        ..InputModifiers::default()
    };

    assert_eq!(
        encode_input(
            &f3(InputModifiers::default(), KeyPhase::Press),
            TerminalModes::default()
        ),
        Some(b"\x1bOR".to_vec())
    );
    assert_eq!(
        encode_input(
            &f3(InputModifiers::default(), KeyPhase::Release),
            TerminalModes::default()
        ),
        None
    );

    assert_eq!(
        encode_input(
            &f3(InputModifiers::default(), KeyPhase::Press),
            modes(0b0001)
        ),
        Some(b"\x1b[13~".to_vec())
    );
    assert_eq!(
        encode_input(&f3(shift, KeyPhase::Press), modes(0b0001)),
        Some(b"\x1b[13;2~".to_vec())
    );

    assert_eq!(
        encode_input(
            &f3(InputModifiers::default(), KeyPhase::Press),
            modes(0b0010)
        ),
        Some(b"\x1b[13~".to_vec())
    );
    assert_eq!(
        encode_input(
            &f3(InputModifiers::default(), KeyPhase::Repeat),
            modes(0b0010)
        ),
        Some(b"\x1b[13;1:2~".to_vec())
    );
    assert_eq!(
        encode_input(
            &f3(InputModifiers::default(), KeyPhase::Release),
            modes(0b0010)
        ),
        Some(b"\x1b[13;1:3~".to_vec())
    );
    assert_eq!(
        encode_input(&f3(control, KeyPhase::Press), modes(0b0011)),
        Some(b"\x1b[13;5~".to_vec())
    );
    assert_eq!(
        encode_input(&f3(control, KeyPhase::Release), modes(0b0011)),
        Some(b"\x1b[13;5:3~".to_vec())
    );

    for (number, final_byte) in [(1u8, b'P'), (2, b'Q'), (4, b'S')] {
        assert_eq!(
            encode_input(
                &key(
                    TerminalKey::Function(number),
                    InputModifiers::default(),
                    KeyPhase::Press
                ),
                modes(0b0010)
            ),
            Some(format!("\x1b[{}", char::from(final_byte)).into_bytes())
        );
    }

    assert_eq!(
        encode_input(
            &f3(InputModifiers::default(), KeyPhase::Press),
            modes(0b01000)
        ),
        Some(b"\x1b[13~".to_vec())
    );
    assert_eq!(
        encode_input(&f3(control, KeyPhase::Release), modes(0b01010)),
        Some(b"\x1b[13;5:3~".to_vec())
    );
}

#[test]
fn tab_enter_and_backspace_release_require_report_all_keys_flag() {
    for (terminal_key, code) in [(TerminalKey::Enter, 13), (TerminalKey::Backspace, 127)] {
        let release = key(terminal_key, InputModifiers::default(), KeyPhase::Release);
        assert_eq!(encode_input(&release, modes(0b0010)), None);
        assert_eq!(
            encode_input(&release, modes(0b1010)),
            Some(format!("\x1b[{code};1:3u").into_bytes())
        );
    }
    let ctrl = InputModifiers {
        control: true,
        ..InputModifiers::default()
    };
    let super_key = InputModifiers {
        super_key: true,
        ..InputModifiers::default()
    };

    assert_eq!(
        encode_input(&key(TerminalKey::Tab, ctrl, KeyPhase::Press), modes(0b0010)),
        Some(b"\x1b[9;5:1u".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(TerminalKey::Tab, ctrl, KeyPhase::Release),
            modes(0b0010)
        ),
        None
    );
    assert_eq!(
        encode_input(
            &key(TerminalKey::Tab, super_key, KeyPhase::Release),
            modes(0b0010)
        ),
        None
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::BackTab,
                InputModifiers {
                    shift: true,
                    control: true,
                    ..InputModifiers::default()
                },
                KeyPhase::Release,
            ),
            modes(0b0010)
        ),
        None
    );
    assert_eq!(
        encode_input(
            &key(TerminalKey::Tab, InputModifiers::default(), KeyPhase::Press),
            modes(0b0010)
        ),
        Some(b"\t".to_vec())
    );

    assert_eq!(
        encode_input(
            &key(TerminalKey::Tab, ctrl, KeyPhase::Release),
            modes(0b1010)
        ),
        Some(b"\x1b[9;5:3u".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Tab,
                InputModifiers::default(),
                KeyPhase::Release
            ),
            modes(0b1010)
        ),
        Some(b"\x1b[9;1:3u".to_vec())
    );
}

#[test]
fn disambiguation_promotes_f13_and_above_to_kitty_pua_codes() {
    let shift = InputModifiers {
        shift: true,
        ..InputModifiers::default()
    };

    for (number, legacy, pua) in [
        (13u8, b"\x1b[25~".as_slice(), 57376u32),
        (20, b"\x1b[34~".as_slice(), 57383),
        (21, b"\x1b[57384u".as_slice(), 57384),
    ] {
        let press = key(
            TerminalKey::Function(number),
            InputModifiers::default(),
            KeyPhase::Press,
        );
        assert_eq!(
            encode_input(&press, TerminalModes::default()),
            Some(legacy.to_vec())
        );
        for flags in [0b00001, 0b00010, 0b01000, 0b01010] {
            assert_eq!(
                encode_input(&press, modes(flags)),
                Some(format!("\x1b[{pua}u").into_bytes())
            );
        }
    }

    assert_eq!(
        encode_input(
            &key(TerminalKey::Function(13), shift, KeyPhase::Press),
            modes(0b0001)
        ),
        Some(b"\x1b[57376;2u".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Function(12),
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(0b0001)
        ),
        Some(b"\x1b[24~".to_vec())
    );
    assert_eq!(
        encode_input(
            &key(
                TerminalKey::Function(12),
                InputModifiers::default(),
                KeyPhase::Press
            ),
            modes(0b0010)
        ),
        Some(b"\x1b[24~".to_vec())
    );
}

#[test]
fn conpty_recovery_encodes_only_vertical_wheel_in_alternate_screen() {
    let hidden = TerminalModes {
        conpty_mouse_recovery: true,
        alternate_screen: true,
        alternate_scroll: true,
        mouse_tracking: MouseTrackingMode::None,
        ..TerminalModes::default()
    };
    let wheel = |button, column, row, modifiers| {
        TerminalInputEvent::Mouse(TerminalMouseEvent {
            button,
            action: TerminalMouseAction::Scroll,
            button_down: false,
            column,
            row,
            modifiers,
        })
    };
    let up = wheel(
        TerminalMouseButton::WheelUp,
        9,
        4,
        InputModifiers::default(),
    );
    let down = wheel(
        TerminalMouseButton::WheelDown,
        9,
        4,
        InputModifiers {
            alt: true,
            ..InputModifiers::default()
        },
    );
    assert_eq!(encode_input(&up, hidden), Some(b"\x1b[<64;10;5M".to_vec()));
    assert_eq!(
        encode_input(&down, hidden),
        Some(b"\x1b[<73;10;5M".to_vec())
    );
    assert_eq!(
        encode_input(
            &wheel(
                TerminalMouseButton::WheelLeft,
                9,
                4,
                InputModifiers::default()
            ),
            hidden
        ),
        None
    );
    assert_eq!(
        encode_input(
            &TerminalInputEvent::Mouse(TerminalMouseEvent {
                button: TerminalMouseButton::Left,
                action: TerminalMouseAction::Press,
                button_down: true,
                column: 9,
                row: 4,
                modifiers: InputModifiers::default(),
            }),
            hidden
        ),
        None
    );
    assert_eq!(
        encode_input(
            &up,
            TerminalModes {
                conpty_mouse_recovery: true,
                mouse_tracking: MouseTrackingMode::None,
                ..TerminalModes::default()
            }
        ),
        None
    );
    assert_eq!(
        encode_input(
            &up,
            TerminalModes {
                alternate_screen: true,
                alternate_scroll: true,
                conpty_mouse_recovery: false,
                ..TerminalModes::default()
            }
        ),
        None
    );
    assert_eq!(
        encode_input(
            &up,
            TerminalModes {
                alternate_scroll: false,
                ..hidden
            }
        ),
        None
    );
    assert_eq!(
        encode_input(
            &up,
            TerminalModes {
                alternate_screen: true,
                alternate_scroll: false,
                mouse_tracking: MouseTrackingMode::AnyMotion,
                sgr_mouse: true,
                ..TerminalModes::default()
            }
        ),
        Some(b"\x1b[<64;10;5M".to_vec())
    );
}

#[test]
fn queued_wheel_is_discarded_when_input_modes_change() {
    let expected = TerminalModes {
        alternate_screen: true,
        alternate_scroll: true,
        ..TerminalModes::default()
    };
    let arrow = key(TerminalKey::Up, InputModifiers::default(), KeyPhase::Press);
    let wheel = TerminalInputEvent::Wheel {
        event: WheelInput::Alternate(TerminalKey::Up),
        modes: expected,
    };
    assert_eq!(
        encode_input(&wheel, expected),
        encode_input(&arrow, expected)
    );
    for current in [
        TerminalModes {
            screen_epoch: expected.screen_epoch.wrapping_add(1),
            ..expected
        },
        TerminalModes {
            alternate_screen: false,
            ..expected
        },
        TerminalModes {
            alternate_scroll: false,
            ..expected
        },
        TerminalModes {
            conpty_mouse_recovery: true,
            ..expected
        },
        TerminalModes {
            mouse_tracking: MouseTrackingMode::Click,
            ..expected
        },
        TerminalModes {
            application_cursor: true,
            ..expected
        },
        TerminalModes {
            kitty_keyboard_flags: 1,
            ..expected
        },
    ] {
        assert_eq!(encode_input(&wheel, current), None);
        assert!(encode_input(&arrow, current).is_some());
    }
    let mouse_modes = TerminalModes {
        mouse_tracking: MouseTrackingMode::Click,
        sgr_mouse: true,
        ..expected
    };
    let mouse = TerminalInputEvent::Mouse(TerminalMouseEvent {
        button: TerminalMouseButton::WheelUp,
        action: TerminalMouseAction::Scroll,
        button_down: false,
        column: 3,
        row: 4,
        modifiers: InputModifiers::default(),
    });
    let wheel = TerminalInputEvent::Wheel {
        event: match &mouse {
            TerminalInputEvent::Mouse(event) => WheelInput::Mouse(*event),
            _ => unreachable!(),
        },
        modes: mouse_modes,
    };
    assert_eq!(
        encode_input(&wheel, mouse_modes),
        encode_input(&mouse, mouse_modes)
    );
    assert_eq!(
        encode_input(
            &wheel,
            TerminalModes {
                sgr_mouse: false,
                ..mouse_modes
            }
        ),
        None
    );
    assert_eq!(
        encode_input(
            &wheel,
            TerminalModes {
                mouse_tracking: MouseTrackingMode::None,
                ..mouse_modes
            }
        ),
        None
    );
    assert!(
        encode_input(
            &wheel,
            TerminalModes {
                bracketed_paste: true,
                ..mouse_modes
            }
        )
        .is_some()
    );
}
