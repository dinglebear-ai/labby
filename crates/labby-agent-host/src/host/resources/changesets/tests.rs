//! What the error says of a file that could not be put back.

use super::left_as;

#[test]
fn a_failed_discard_says_what_is_there_now() {
    assert_eq!(left_as(Some("a"), Some("a")), "the file is as it was");
    assert_eq!(left_as(None, None), "the file is as it was");
    // One that could not be written to is removed first.
    assert!(left_as(Some("a"), None).contains("deleted"));
    assert!(left_as(Some("a"), Some("b")).contains("neither"));
    assert!(left_as(None, Some("b")).contains("neither"));
}
