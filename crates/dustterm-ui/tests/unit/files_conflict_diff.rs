use super::*;

fn text(content: &str) -> (String, LineEnding) {
    let ending = if content.contains("\r\n") {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    };
    (content.to_owned(), ending)
}

fn changes(old: &str, new: &str) -> (DiffFile, bool) {
    match compare("my file.sh", &text(old), &text(new)) {
        Comparison::Changes {
            patch,
            line_endings_differ,
        } => {
            let mut files = DiffFile::parse(&patch).expect("the library reads the patch");
            assert_eq!(files.len(), 1, "{patch}");
            (files.remove(0), line_endings_differ)
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn tells_apart_equal_files_and_other_line_endings() {
    let plain = text("one\ntwo\n");
    assert_eq!(compare("a", &plain, &plain), Comparison::Identical);
    assert_eq!(
        compare("a", &plain, &text("one\r\ntwo\r\n")),
        Comparison::OnlyLineEndings
    );
}

#[test]
fn counts_changed_lines_and_ignores_line_endings_between_them() {
    let (file, line_endings_differ) = changes("one\ntwo\nthree\n", "one\r\n2\r\nthree\r\nfour\r\n");
    assert_eq!((file.additions(), file.deletions()), (2, 1));
    assert!(line_endings_differ);
}

#[test]
fn reads_every_kind_of_content() {
    for (old, new) in [
        ("", "first\n"),
        ("last\n", ""),
        ("no end", "no end of line"),
        ("-- a\n++ b\n@@ -1 +1 @@\n", "--- a\n+++ b\ndiff --git a/x b/x\n"),
        ("a\rb\n", "a\rc\n"),
        ("\x1b[31mred\x1b[0m\n", "red\n"),
    ] {
        let (file, _) = changes(old, new);
        assert!(file.has_changes(), "{old:?} {new:?}");
    }
}

#[test]
fn shows_control_characters() {
    assert_eq!(visible("\x1b[0m\ta\x03\r\x7f\n"), "␛[0m\ta␃␍␡\n");
}

#[test]
fn keeps_only_a_plain_ending_of_the_name() {
    assert_eq!(patch_name("plik z odstępem.sh"), "file.sh");
    assert_eq!(patch_name("a.b\nc"), "file");
    assert_eq!(patch_name("passwd"), "file");
}
