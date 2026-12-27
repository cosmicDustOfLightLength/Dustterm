
use dustterm_application::sessions::logging::redact_terminal_text;

#[test]
fn redacts_legacy_terminal_secret_shapes() {
    let input = "password=fixture-secret bearer fixture-token-1234567890 sk-abcdefghij123456";

    let (redacted, changed) = redact_terminal_text(input);

    assert!(changed);
    assert!(!redacted.contains("fixture-secret"));
    assert!(!redacted.contains("fixture-token-1234567890"));
    assert!(!redacted.contains("sk-abcdefghij123456"));
    assert!(redacted.contains("password=[redacted]"));
    assert!(redacted.contains("bearer [redacted]"));
    assert!(redacted.contains("[redacted:api-key]"));
}

#[test]
fn leaves_unmatched_terminal_text_unchanged() {
    let input = "ordinary terminal output and tokenized command";

    let (redacted, changed) = redact_terminal_text(input);

    assert!(!changed);
    assert_eq!(redacted.as_str(), input);
}
