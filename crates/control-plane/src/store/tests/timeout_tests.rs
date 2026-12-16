//! Task lifetime is configurable, not a hardcoded 3600 s in the create path.

use super::*;

#[test]
fn task_timeout_uses_request_or_configured_default() {
    // The old code had `unwrap_or(3600)` in both insert paths; an operator
    // could not shorten or lengthen agent runs without a code change.
    assert_eq!(resolved_timeout(None, 600), 600);
    assert_eq!(resolved_timeout(Some(30), 600), 30);
    assert_eq!(resolved_timeout(None, 14_400), 14_400);
}
