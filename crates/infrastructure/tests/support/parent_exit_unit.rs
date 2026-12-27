
use super::{filetime_parts_to_u64, parent_pid_was_reused};

#[test]
fn filetime_parts_combine_without_truncation() {
    assert_eq!(
        filetime_parts_to_u64(0x89ab_cdef, 0x0123_4567),
        0x0123_4567_89ab_cdef
    );
    assert_eq!(filetime_parts_to_u64(0, 0), 0);
    assert_eq!(filetime_parts_to_u64(u32::MAX, u32::MAX), u64::MAX);
}

#[test]
fn parent_pid_reuse_is_detected_when_parent_is_newer() {
    assert!(!parent_pid_was_reused(100, 200));
    assert!(!parent_pid_was_reused(200, 200));
    assert!(parent_pid_was_reused(201, 200));
}
