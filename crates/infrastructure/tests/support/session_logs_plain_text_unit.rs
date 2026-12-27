use std::time::Duration;

use super::PlainTextLog;

const TIME_LENGTH: usize = "[2026-12-28 10:52:36.123] ".len();

fn lines(chunks: &[&str]) -> Vec<String> {
    let mut log = PlainTextLog::new();
    let mut text = String::new();
    for chunk in chunks {
        text.push_str(&log.push(Duration::ZERO, chunk));
    }
    text.push_str(&log.finish());
    text.lines()
        .map(|line| line.get(TIME_LENGTH..).unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn a_windows_command_line_is_readable() {
    assert_eq!(
        lines(&[
            "C:\\Users\\Adam>",
            "ls\r\n",
            "\x1b]9001;CmdNotFound;ls\x07\x1b[?25l'ls' is not recognized as an internal or external command,\r\noperable program or batch file.\x1b[12;1HC:\\Users\\Adam>\x1b[?25h",
        ]),
        [
            "C:\\Users\\Adam>ls",
            "'ls' is not recognized as an internal or external command,",
            "operable program or batch file.",
            "C:\\Users\\Adam>",
        ]
    );
}

#[test]
fn every_line_carries_the_moment_it_ended() {
    let mut log = PlainTextLog::new();
    let first = log.push(Duration::from_secs(1), "one\r\n").to_string();
    let second = log.push(Duration::from_millis(3_500), "two\r\n").to_string();
    let time = |line: &str| {
        chrono::NaiveDateTime::parse_from_str(&line[1..24], "%Y-%m-%d %H:%M:%S%.3f").unwrap()
    };
    assert_eq!((time(&second) - time(&first)).num_milliseconds(), 2_500);
    assert_eq!(log.push(Duration::ZERO, "\r\n").as_str(), "\n");
}

#[test]
fn corrections_and_progress_leave_only_the_result() {
    assert_eq!(lines(&["$ lss\x08\x1b[K -la\r\n"]), ["$ ls -la"]);
    assert_eq!(lines(&["10%\r50%\r100%\r\n"]), ["100%"]);
    assert_eq!(lines(&["\x1b[31mred\x1b[0m text\r\n"]), ["red text"]);
    assert_eq!(lines(&["\x1b[5;1H$ a\x1b[5;4Hb\r\n"]), ["$ ab"]);
    assert_eq!(lines(&["a\tb\r\n"]), ["a       b"]);
    assert_eq!(lines(&["za\u{17c}\u{f3}\u{142}\u{107}\r\n"]), ["za\u{17c}\u{f3}\u{142}\u{107}"]);
}

#[test]
fn full_screen_programs_are_only_mentioned() {
    let lines = lines(&["$ vim\r\n\x1b[?1049h\x1b[Hsecret screen\x1b[?1049l$ \r\n"]);
    assert_eq!(lines.len(), 4);
    assert!(!lines.iter().any(|line| line.contains("secret screen")));
    assert_eq!(lines[3], "$");
}

#[test]
fn colours_do_not_hide_a_password() {
    let lines = lines(&["password=\x1b[1mhunter2\x1b[0m\r\n"]);
    assert_eq!(lines, ["password=[redacted]"]);
}
