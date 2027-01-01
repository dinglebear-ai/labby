use std::collections::BTreeSet;

use serde_json::json;

use super::{
    ListenerRelays, MAX_LISTENER_RELAYS, MAX_LISTENER_RELAYS_EACH, listen_field_for,
    passthrough_listen_fields,
};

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

#[test]
fn listening_clients_share_a_limited_number_of_connections() {
    let relays = std::sync::Arc::new(ListenerRelays::default());
    let mut held = Vec::new();
    for person in 0..MAX_LISTENER_RELAYS / MAX_LISTENER_RELAYS_EACH {
        for _ in 0..MAX_LISTENER_RELAYS_EACH {
            held.push(relays.take(&person.to_string()).unwrap());
        }
        assert!(relays.take(&person.to_string()).is_none());
    }
    assert_eq!(held.len(), MAX_LISTENER_RELAYS);
    assert!(relays.take("late").is_none());
    held.pop();
    assert!(relays.take("late").is_some());
    held.clear();
    assert!(relays.0.lock().unwrap().is_empty());
}
