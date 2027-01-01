use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::json;

use super::{
    Known, LEARN_RETRY, LEARN_RETRY_MAX, ListenerRelays, MAX_LISTENER_RELAYS,
    MAX_LISTENER_RELAYS_EACH, SUBJECT_CONN_MAX_ENTRIES, UpstreamExtensionDeclaration, UpstreamPool,
    listen_field_for, passthrough_listen_fields,
};
use labby_runtime::gateway_config::UpstreamConfig;
use tokio::time::Instant;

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

fn config(name: &str) -> UpstreamConfig {
    serde_json::from_value(json!({"name": name, "url": format!("https://{name}.example/mcp")}))
        .unwrap()
}

/// Labby asks a server on its own initiative, so one that fails is asked less
/// and less often, and at once again after the person's sign-in changed.
#[tokio::test(start_paused = true)]
async fn a_server_that_fails_is_left_alone_for_a_while() {
    let pool = UpstreamPool::new();
    let configs = [config("signed")];
    let key = ("signed".to_owned(), "alice".to_owned());
    let asks = |subject: &str| {
        pool.subject_extension_declarations(&configs, subject)
            .1
            .len()
    };
    let mut wait = LEARN_RETRY;
    for _ in 0..8 {
        assert_eq!(asks("alice"), 1);
        pool.subject_extensions.record_failure(key.clone());
        assert_eq!(asks("alice"), 0);
        assert_eq!(asks("bob"), 1, "another person's sign-in may work");
        let since = Instant::now();
        tokio::time::advance(wait).await;
        assert!(since.elapsed() <= LEARN_RETRY_MAX);
        wait = (wait * 2).min(LEARN_RETRY_MAX);
    }
    pool.subject_extensions.record_failure(key);
    assert_eq!(asks("alice"), 0);
    pool.invalidate_oauth_subject_sessions("signed", "alice", "test")
        .await;
    assert_eq!(asks("alice"), 1);
}

/// Revoking a server's sign-ins for everybody drops what each of them was
/// offered there, and nothing else.
#[tokio::test]
async fn a_bulk_revocation_forgets_everybodys_extensions() {
    let pool = UpstreamPool::new();
    for (upstream, subject) in [("signed", "alice"), ("signed", "bob"), ("other", "alice")] {
        let declared = UpstreamExtensionDeclaration {
            upstream: upstream.to_owned(),
            extensions: [("com.example/foo".to_owned(), Default::default())].into(),
            experimental: Default::default(),
        };
        pool.subject_extensions.insert(
            (upstream.to_owned(), subject.to_owned()),
            Known::Declared(Some(declared)),
            |_| false,
        );
        assert!(pool.knows_subject_extensions(upstream, subject));
    }
    pool.invalidate_oauth_upstream_sessions(&["signed".to_owned()], "test")
        .await;
    assert!(!pool.knows_subject_extensions("signed", "alice"));
    assert!(!pool.knows_subject_extensions("signed", "bob"));
    assert!(pool.knows_subject_extensions("other", "alice"));
}

/// Nobody asked for these connects, so they need a sign-in that is there.
#[tokio::test]
async fn nothing_is_connected_without_a_sign_in() {
    let pool = UpstreamPool::new();
    let configs = [config("signed")];
    assert!(
        pool.learn_subject_extensions(&configs[0], "alice")
            .await
            .is_none()
    );
    // Not a failure either: the person may sign in at any moment.
    assert_eq!(
        pool.subject_extension_declarations(&configs, "alice")
            .1
            .len(),
        1
    );
}

/// With too many people, the one whose entry has been of no use for longest is
/// forgotten, and not one who is listening.
#[tokio::test(start_paused = true)]
async fn the_entry_unused_for_longest_makes_room() {
    let pool = UpstreamPool::new();
    let add = |subject: String| {
        let declared = UpstreamExtensionDeclaration {
            upstream: "signed".to_owned(),
            extensions: Default::default(),
            experimental: Default::default(),
        };
        pool.subject_extensions.insert(
            ("signed".to_owned(), subject),
            Known::Declared(Some(declared)),
            |_| false,
        );
    };
    for person in 0..SUBJECT_CONN_MAX_ENTRIES {
        add(person.to_string());
        tokio::time::advance(Duration::from_millis(1)).await;
    }
    assert!(pool.knows_subject_extensions("signed", "0"));
    tokio::time::advance(Duration::from_millis(1)).await;
    add("new".to_owned());
    assert!(pool.knows_subject_extensions("signed", "0"), "just used");
    assert!(pool.knows_subject_extensions("signed", "new"));
    assert!(!pool.knows_subject_extensions("signed", "1"));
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
