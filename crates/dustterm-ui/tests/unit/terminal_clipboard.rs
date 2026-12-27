
use std::path::PathBuf;

use gpui_kit::{ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths};
use dustterm_domain::connections::RemoteShellDialect;

use super::*;

#[test]
fn nonempty_text_takes_precedence_over_external_paths() {
    let item = ClipboardItem {
        entries: vec![
            ClipboardEntry::ExternalPaths(ExternalPaths(
                [PathBuf::from("/ignored/file")].into_iter().collect(),
            )),
            ClipboardEntry::String(ClipboardString::new("literal clipboard text".to_owned())),
        ],
    };

    assert!(!requires_shell_dialect(&item));
    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::Unknown),
        Ok(Some("literal clipboard text".to_owned()))
    );
}

#[test]
fn string_entries_keep_gpui_concatenation_order() {
    let item = ClipboardItem {
        entries: vec![
            ClipboardEntry::String(ClipboardString::new("first".to_owned())),
            ClipboardEntry::String(ClipboardString::new(" second".to_owned())),
        ],
    };

    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::Unknown),
        Ok(Some("first second".to_owned()))
    );
}

#[test]
fn empty_text_falls_back_to_external_paths() {
    let item = ClipboardItem {
        entries: vec![
            ClipboardEntry::String(ClipboardString::new(String::new())),
            ClipboardEntry::ExternalPaths(ExternalPaths(
                [PathBuf::from("/tmp/work file")].into_iter().collect(),
            )),
        ],
    };

    assert!(requires_shell_dialect(&item));
    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::Posix),
        Ok(Some("'/tmp/work file'".to_owned()))
    );
}

#[test]
fn multiple_paths_are_quoted_individually_and_space_separated() {
    let item = paths(&["/tmp/one file", "/tmp/two's file"]);

    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::Posix),
        Ok(Some("'/tmp/one file' '/tmp/two'\\''s file'".to_owned()))
    );
}

#[test]
fn shell_metacharacters_remain_literal_path_data() {
    let item = paths(&["/tmp/$(touch marker); $HOME"]);

    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::Posix),
        Ok(Some("'/tmp/$(touch marker); $HOME'".to_owned()))
    );
    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::PowerShell),
        Ok(Some("'/tmp/$(touch marker); $HOME'".to_owned()))
    );
}

#[test]
fn paths_use_the_explicit_fish_or_powershell_dialect() {
    let fish = paths(&[r"/tmp/a\b'c"]);
    let powershell = paths(&[r"C:\Users\O'Reilly\file.txt"]);

    assert_eq!(
        terminal_paste_text(&fish, RemoteShellDialect::Fish),
        Ok(Some(r"'/tmp/a\\b\'c'".to_owned()))
    );
    assert_eq!(
        terminal_paste_text(&powershell, RemoteShellDialect::PowerShell),
        Ok(Some("'C:\\Users\\O''Reilly\\file.txt'".to_owned()))
    );
}

#[test]
fn unknown_dialect_rejects_paths_but_not_plain_text() {
    let item = paths(&["/tmp/file"]);
    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::Unknown),
        Err(TerminalClipboardError::UnknownShellDialect)
    );

    let text = ClipboardItem::new_string("plain text".to_owned());
    assert_eq!(
        terminal_paste_text(&text, RemoteShellDialect::Unknown),
        Ok(Some("plain text".to_owned()))
    );
}

#[cfg(unix)]
#[test]
fn non_unicode_paths_are_rejected_without_lossy_conversion() {
    use std::os::unix::ffi::OsStringExt;

    let path = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/bad-\xff".to_vec()));
    let item = ClipboardItem {
        entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
            [path].into_iter().collect(),
        ))],
    };

    assert_eq!(
        terminal_paste_text(&item, RemoteShellDialect::Posix),
        Err(TerminalClipboardError::NonUnicodePath)
    );
}

#[test]
fn control_characters_in_path_reject_the_whole_paste() {
    for control in ['\0', '\t', '\n', '\x03', '\x1b', '\x7f'] {
        let invalid = format!("/tmp/bad{control}name");
        let item = paths(&["/tmp/good", &invalid]);
        assert_eq!(
            terminal_paste_text(&item, RemoteShellDialect::Posix),
            Err(TerminalClipboardError::ControlCharacterInPath),
            "control character {control:?} must reject every path"
        );
    }
}

#[test]
fn control_characters_in_plain_text_are_not_rejected_by_path_validation() {
    let text = ClipboardItem::new_string("line\n\x1b[201~\x03".to_owned());
    assert_eq!(
        terminal_paste_text(&text, RemoteShellDialect::Unknown),
        Ok(Some("line\n\x1b[201~\x03".to_owned()))
    );
}

#[test]
fn empty_or_non_text_items_produce_no_paste() {
    assert_eq!(
        terminal_paste_text(
            &ClipboardItem { entries: vec![] },
            RemoteShellDialect::Unknown
        ),
        Ok(None)
    );
}

fn paths(values: &[&str]) -> ClipboardItem {
    ClipboardItem {
        entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
            values.iter().map(PathBuf::from).collect(),
        ))],
    }
}
