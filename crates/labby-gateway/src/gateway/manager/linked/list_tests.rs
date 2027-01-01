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

#[test]
fn callers_with_the_same_list_share_its_pages() {
    let entries = || {
        (0..=PAGE_ENTRIES)
            .map(|index| json!(index))
            .collect::<Vec<_>>()
    };
    let result = |revision: &str| LinkedListResult {
        revision: revision.into(),
        ..LinkedListResult::default()
    };
    let cursor = |revision: &str| {
        first_page(result(revision), entries())
            .next_cursor
            .expect("a second page")
    };
    let first = cursor("shared-pages");
    // More callers than there are kept lists.
    for _ in 0..=KEPT_LISTS {
        assert_eq!(cursor("shared-pages"), first);
    }
    assert_ne!(cursor("other-pages"), first);
    assert_eq!(
        continue_list(&first).expect("still kept").entries,
        [json!(PAGE_ENTRIES)]
    );
}

#[test]
fn a_tool_of_an_untrusted_server_names_no_ui_to_a_linked_labby() {
    let mut tool: rmcp::model::Tool = serde_json::from_value(serde_json::json!({
        "name": "draw", "inputSchema": { "type": "object" },
        "_meta": {
            "org.a2ui/ui": { "resourceUri": "a2ui://cards/layout", "visibility": ["app"] },
            "ui": { "resourceUri": "ui://cards/widget" },
        },
    }))
    .unwrap();
    super::without_widgets(&mut tool);
    assert_eq!(
        serde_json::json!(tool.meta),
        serde_json::json!({ "org.a2ui/ui": { "visibility": ["app"] } })
    );
}
