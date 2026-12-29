use super::*;
use serde_json::json;

#[test]
fn pages_cover_the_list_once_and_never_stall_on_a_large_entry() {
    let entries = [10, PAGE_BYTES + 1, 20, PAGE_BYTES / 2, PAGE_BYTES / 2, 5]
        .into_iter()
        .map(|size| json!("x".repeat(size)))
        .collect::<Vec<_>>();
    let mut offset = 0;
    let mut seen = Vec::new();
    for _ in 0..entries.len() {
        let (rows, next) = page(&entries, offset);
        assert!(!rows.is_empty(), "a page always moves on");
        seen.extend(rows);
        let Some(next) = next else { break };
        offset = next;
    }
    assert_eq!(seen, entries);
    assert_eq!(page(&[], 0), (Vec::new(), None));
}

#[test]
fn a_cursor_names_only_a_kept_list() {
    for cursor in ["", "nothing", "nothing:1", "nothing:x"] {
        assert_eq!(continue_list(cursor).unwrap_err().kind(), "invalid_param");
    }
}
