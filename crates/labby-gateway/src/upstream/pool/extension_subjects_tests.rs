use std::collections::BTreeSet;

use serde_json::json;

use super::{listen_field_for, passthrough_listen_fields};

#[test]
fn only_enabled_fields_that_labby_does_not_own_are_passed_on() {
    let requested = json!({
        "fooListChanged": true,
        "off": false,
        "odd": ["x"],
        "taskIds": true,
        "eventsListChanged": true,
        "k".repeat(300): true,
    });
    assert_eq!(
        passthrough_listen_fields(requested.as_object().unwrap()),
        BTreeSet::from(["fooListChanged".to_owned()])
    );
    let many = (0..100)
        .map(|index| (format!("field{index}"), json!(true)))
        .collect();
    assert_eq!(passthrough_listen_fields(&many).len(), 32);
}

#[test]
fn a_notice_matches_the_field_named_after_it() {
    let fields = ["barListChanged", "com.example/foo", "fooListChanged"].map(str::to_owned);
    let field = |method| listen_field_for(method, &fields);
    assert_eq!(
        field("notifications/bar/list_changed"),
        Some("barListChanged")
    );
    // A field may also be named like the whole extension.
    assert_eq!(field("notifications/foo/ping"), Some("com.example/foo"));
    assert_eq!(field("notifications/baz/list_changed"), None);
    assert_eq!(field("foo/list_changed"), None);
}
