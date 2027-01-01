use serde_json::json;

use super::*;
use crate::execute::MAX_CAPABILITY_IDENTIFIER_BYTES as LIMIT;

#[test]
fn a_completion_query_keeps_what_was_given() {
    let query = CompletionQuery::parse(&json!({
        "target": "lab://upstream/ci/repo://{owner}/{name}", "argument": "name",
        "value": "lab", "arguments": {"owner": "jo"},
    }))
    .unwrap();
    assert_eq!(query.argument, "name");
    assert_eq!(query.value, "lab");
    assert_eq!(query.arguments["owner"], "jo");
    let bare = CompletionQuery::parse(&json!({"target": "ci/greet", "argument": "who"})).unwrap();
    assert_eq!(bare.value, "");
    assert!(bare.arguments.is_empty());
}

#[test]
fn a_completion_query_refuses_what_mcp_does_not_take() {
    let long = "x".repeat(LIMIT + 1);
    for (change, param) in [
        (json!({"target": ""}), "target"),
        (json!({"target": 1}), "target"),
        (json!({"target": long}), "target"),
        (json!({"argument": null}), "argument"),
        (json!({"value": 3}), "value"),
        (json!({"value": long}), "value"),
        (json!({"arguments": []}), "arguments"),
        (json!({"arguments": {"owner": 1}}), "arguments"),
        (json!({"arguments": {"owner": long}}), "arguments"),
    ] {
        let mut params = json!({"target": "ci/greet", "argument": "who"});
        for (name, value) in change.as_object().unwrap() {
            params[name] = value.clone();
        }
        let error = CompletionQuery::parse(&params).unwrap_err();
        assert!(
            matches!(
                &error,
                ToolError::InvalidParam { param: named, .. }
                | ToolError::MissingParam { param: named, .. } if named == param
            ),
            "{param}: {error:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_event_poll_passes_on_only_the_poll_fields() {
    let poll = EventPoll::parse(&json!({
        "name": "ci/build", "arguments": {"branch": "main"}, "cursor": "c1",
        "maxEvents": 5, "maxAgeMs": 1000, "waitMs": 2500, "delivery": {"mode": "webhook"},
    }))
    .unwrap();
    assert_eq!(poll.name, "ci/build");
    let after = |wait| Some(Instant::now() + wait);
    assert_eq!(poll.wait_until, after(Duration::from_millis(2500)));
    assert_eq!(
        Value::Object(poll.params),
        json!({"arguments": {"branch": "main"}, "cursor": "c1", "maxEvents": 5, "maxAgeMs": 1000})
    );
    let once = EventPoll::parse(&json!({"name": "ci/build", "cursor": null})).unwrap();
    assert!(once.wait_until.is_none() && once.params.is_empty());
    let long = EventPoll::parse(&json!({"name": "ci/build", "waitMs": u64::MAX})).unwrap();
    assert_eq!(long.wait_until, after(MAX_EVENT_WAIT));
}

#[test]
fn an_event_poll_refuses_malformed_fields() {
    for field in [
        json!({"cursor": 1}),
        json!({"arguments": "main"}),
        json!({"maxEvents": -1}),
        json!({"maxAgeMs": 1.5}),
        json!({"waitMs": "1000"}),
    ] {
        let mut params = json!({"name": "ci/build"});
        for (name, value) in field.as_object().unwrap() {
            params[name] = value.clone();
        }
        assert_eq!(
            EventPoll::parse(&params).unwrap_err().kind(),
            "invalid_param",
            "{field}"
        );
    }
}

#[test]
fn a_wait_is_shortened_to_the_time_the_run_has_left() {
    let fitted = |id: &str, wait: Value| {
        let mut params = json!({"name": "ci/build", "waitMs": wait});
        assert!(fit_wait(id, &mut params, Duration::from_secs(20)));
        params["waitMs"].clone()
    };
    let poll = "__lab_internal::poll_events";
    assert_eq!(fitted(poll, json!(60_000)), 15_000);
    assert_eq!(fitted(poll, json!(1_000)), 1_000);
    assert_eq!(fitted(poll, json!("long")), "long");
    assert_eq!(fitted("ci::poll_events", json!(60_000)), 60_000);
    let mut params = json!({"waitMs": 60_000});
    assert!(!fit_wait(poll, &mut params, Duration::from_secs(1)));
    assert!(fit_wait(poll, &mut json!({}), Duration::from_secs(1)));
}
