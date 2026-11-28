//! opaque_id_tests store tests.

use super::*;

use super::is_safe_opaque_id;
#[test]
fn accepts_uuid_and_safe_tokens() {
    assert!(is_safe_opaque_id("550e8400-e29b-41d4-a716-446655440000"));
    assert!(is_safe_opaque_id("01HXYZABCDEF0123456789"));
    assert!(is_safe_opaque_id("abc-123_def"));
}
#[test]
fn rejects_traversal_and_separators() {
    assert!(!is_safe_opaque_id(".."));
    assert!(!is_safe_opaque_id("../etc"));
    assert!(!is_safe_opaque_id("a/b"));
    assert!(!is_safe_opaque_id("a\\b"));
    assert!(!is_safe_opaque_id("a.b"));
    assert!(!is_safe_opaque_id(""));
    assert!(!is_safe_opaque_id("has space"));
    assert!(!is_safe_opaque_id(&"x".repeat(65)));
}
