use serde_json::json;

use super::*;

fn at(second: i64) -> Timestamp {
    Timestamp::from_second(second).unwrap()
}

#[test]
fn a_document_keeps_its_date_until_it_says_something_else() {
    let history = DocumentHistory::default();
    let viewer = [1; 32];
    assert_eq!(history.observe(viewer, [1; 32], at(10)).since, at(10));
    assert_eq!(history.observe(viewer, [1; 32], at(20)).since, at(10));
    assert_eq!(history.observe(viewer, [2; 32], at(30)).since, at(30));
    // What it said before is news again.
    assert_eq!(history.observe(viewer, [1; 32], at(40)).since, at(40));
    // Someone who sees another document has another date.
    assert_eq!(history.observe([2; 32], [1; 32], at(50)).since, at(50));
    assert_eq!(history.observe(viewer, [1; 32], at(60)).since, at(40));
}

#[test]
fn the_document_nobody_looked_at_for_longest_is_forgotten_first() {
    let history = DocumentHistory::default();
    let viewer = |number: usize| -> [u8; 32] { Sha256::digest(number.to_string()).into() };
    for number in 0..MAX_REMEMBERED {
        history.observe(viewer(number), [0; 32], at(1));
    }
    history.observe(viewer(0), [0; 32], at(2));
    history.observe(viewer(MAX_REMEMBERED), [0; 32], at(3));
    assert_eq!(history.0.lock().unwrap().len(), MAX_REMEMBERED);
    assert_eq!(history.observe(viewer(0), [0; 32], at(4)).since, at(1));
    assert_eq!(history.observe(viewer(1), [0; 32], at(5)).since, at(5));
}

#[test]
fn counters_are_no_change_and_health_is() {
    let row = |mismatches: u64, connected: bool| {
        without_counters(&json!([{
            "name": "alpha",
            "connected": connected,
            "header_recovery": {"mismatch_detected": mismatches},
        }]))
    };
    assert_eq!(row(1, true), row(2, true));
    assert_ne!(row(1, true), row(1, false));
}

#[test]
fn counts_that_only_grew_old_are_no_change() {
    let row = |state: &str, discovered: u64| {
        without_counters(&json!([{
            "name": "alpha",
            "capability_observation": {
                "scope": "global",
                "tools": {"state": state, "discovered": discovered},
            },
        }]))
    };
    assert_eq!(row("known", 3), row("stale", 3));
    assert_ne!(row("known", 3), row("stale", 4));
    assert_ne!(row("known", 3), row("failed", 3));
}

#[test]
fn every_live_document_is_listed_with_its_hints() {
    for resource in &OPERATOR_RESOURCES {
        assert!(is_live_document(resource.uri));
        let listed = serde_json::to_value(listed(resource.uri, Some(at(0)))).unwrap();
        assert_eq!(
            listed["annotations"]["audience"],
            json!(["user", "assistant"])
        );
        assert_eq!(
            listed["annotations"]["lastModified"],
            "1970-01-01T00:00:00Z"
        );
        assert!(listed["annotations"]["priority"].is_number());
        assert_eq!(listed["_meta"][SUBSCRIBABLE_META_KEY], true);
    }
    assert!(!is_live_document("lab://catalog"));
}
