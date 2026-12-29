use super::NoticeKind::{self, *};

#[test]
fn messages_get_the_kind_that_fits_them_in_both_languages() {
    for (text, kind) in [
        ("Starting terminal session…", Progress),
        ("Connecting the terminal…", Progress),
        ("Opening the serial device failed", Error),
        ("Resolving the credential failed", Error),
        ("The operation timed out", Error),
        ("Terminal recording is unavailable.", Error),
        ("A serial port can be open in one pane only, so it cannot be split.", Warning),
        ("The serial device was disconnected", Warning),
        ("This system or this security key cannot protect the vault", Error),
        ("There is no terminal selection to copy.", Warning),
        ("The workspace is not ready. Try again shortly.", Warning),
        ("Terminal content copied to the clipboard.", Success),
        ("Queued 3 upload tasks.", Success),
        ("The terminal was kept; the close action was abandoned.", Info),
        ("Resolving the credential was cancelled", Info),
    ] {
        assert_eq!(NoticeKind::of(text), kind, "{text}");
        let polish = crate::locale::polish(text);
        assert_ne!(polish, text, "missing translation");
        let source = crate::locale::source_of_polish(&polish).expect("known text");
        assert_eq!(NoticeKind::of_english(&source), kind, "{polish}");
    }
}
