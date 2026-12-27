
use super::is_binary_preview;

#[test]
fn incomplete_truncated_utf8_tail_is_not_binary() {
    assert!(!is_binary_preview(&[0xe4, 0xb8], true));
}

#[test]
fn invalid_utf8_or_nul_is_binary() {
    assert!(is_binary_preview(&[0xe4, 0xb8], false));
    assert!(is_binary_preview(&[b'a', 0xff], true));
    assert!(is_binary_preview(b"text\0tail", true));
}
