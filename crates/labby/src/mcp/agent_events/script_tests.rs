use super::*;

fn notification(method: &'static str, params: Value) -> CustomNotification {
    CustomNotification::new(format!("notifications/events/{method}"), Some(params))
}

fn batch(limit: usize) -> Batch {
    Batch::new(
        limit,
        json!({"cursor": "start"}).as_object().unwrap(),
        CancellationToken::new(),
    )
}

#[test]
fn a_batch_keeps_the_newest_cursor_and_stops_when_full() {
    let quiet = batch(2);
    quiet.take(notification(
        "active",
        json!({"cursor": null, "truncated": true}),
    ));
    quiet.take(notification("heartbeat", json!({"cursor": "later"})));
    assert_eq!(
        quiet.finish(Ok(())).unwrap(),
        json!({"events": [], "cursor": "later", "truncated": true, "hasMore": false})
    );

    let full = batch(2);
    full.take(notification("active", json!({})));
    full.take(notification(
        "event",
        json!({"eventId": "1", "cursor": "c1"}),
    ));
    assert!(!full.full.is_cancelled());
    full.take(notification(
        "event",
        json!({"eventId": "2", "cursor": null}),
    ));
    assert!(full.full.is_cancelled());
    let answer = full.finish(Ok(())).unwrap();
    assert_eq!(
        answer["cursor"],
        Value::Null,
        "an event that cannot be replayed"
    );
    assert_eq!(answer["hasMore"], true);
}

#[test]
fn an_event_past_the_byte_limit_is_left_for_the_next_read() {
    let large = "x".repeat(MAX_PUSHED_BYTES);
    let batch = batch(9);
    for cursor in ["c1", "c2"] {
        batch.take(notification(
            "event",
            json!({"cursor": cursor, "data": large}),
        ));
    }
    assert!(batch.full.is_cancelled());
    let answer = batch.finish(Ok(())).unwrap();
    assert_eq!(answer["events"].as_array().unwrap().len(), 1);
    assert_eq!(answer["cursor"], "c1");
    assert_eq!(answer["hasMore"], true);
}

#[test]
fn a_stream_that_failed_is_an_error_only_when_it_brought_nothing() {
    let ended = || {
        notification(
            "terminated",
            json!({"error": {"code": -32024, "message": "gone"}}),
        )
    };
    let empty = batch(9);
    empty.take(notification("active", json!({"cursor": "c1"})));
    empty.take(ended());
    let error = empty.finish(Ok(())).unwrap_err();
    assert_eq!(error.kind(), "forbidden");
    assert!(error.to_string().contains("`c1`"), "{error}");

    let some = batch(9);
    some.take(notification("event", json!({"cursor": "c2"})));
    some.take(ended());
    assert_eq!(some.finish(Ok(())).unwrap()["cursor"], "c2");

    assert_eq!(batch(9).finish(Ok(())).unwrap_err().kind(), "timeout");
}

#[test]
fn event_errors_get_the_kinds_of_other_script_errors() {
    for (code, data, kind) in [
        (-32_602, None, "invalid_param"),
        (-32_023, Some(json!({"kind": "event"})), "not_found"),
        (-32_024, None, "forbidden"),
        (-32_025, None, "rate_limited"),
        (-32_026, None, "invalid_param"),
        (
            -32_603,
            Some(json!({"kind": "rate_limited"})),
            "rate_limited",
        ),
        (-32_603, Some(json!({"kind": "unavailable"})), "unavailable"),
        (-32_603, None, "upstream_error"),
    ] {
        let error = ErrorData::new(ErrorCode(code), "refused", data);
        assert_eq!(script_error(&error, None).kind(), kind, "{code}");
    }
}

#[test]
fn only_an_upstream_event_falls_back_to_its_stream() {
    let refused =
        |code, value: &str| ErrorData::new(ErrorCode(code), "no", Some(json!({"value": value})));
    assert!(only_pushed(&refused(-32_026, "poll"), "ci/alarm"));
    assert!(only_pushed(&refused(-32_601, ""), "ci/alarm"));
    assert!(!only_pushed(&refused(-32_026, "push"), "ci/alarm"));
    assert!(!only_pushed(&refused(-32_023, "poll"), "ci/alarm"));
    assert!(!only_pushed(&refused(-32_026, "poll"), "labby.own"));
}
