//! Comments on files, over a connection.

use super::*;

const SESSION: &str = "ahp-session:/s1";
const NOTES: &str = "ahp-annotations:/s1";

fn note(id: &str, entries: &[&str]) -> Value {
    let entries: Vec<Value> = entries
        .iter()
        .map(|entry| json!({"id": entry, "text": format!("says {entry}")}))
        .collect();
    json!({
        "id": id,
        "origin": {"session": SESSION},
        "resource": "file:///tmp/work/a.rs",
        "resolved": false,
        "entries": entries,
    })
}

fn set(note: Value) -> Value {
    json!({"type": "annotations/set", "annotation": note})
}

/// Dispatch on the annotations channel and return why it was rejected, or
/// null.
async fn act(client: &mut Client, seq: i64, action: Value) -> Value {
    client.dispatch(NOTES, seq, action).await;
    let echo = client
        .wait(|m| m["method"] == "action" && m["params"]["origin"]["clientSeq"] == seq)
        .await;
    assert_eq!(echo["params"]["channel"], NOTES);
    echo["params"]["rejectionReason"].clone()
}

async fn notes(client: &mut Client) -> Value {
    let answer = client.call("subscribe", json!({"channel": NOTES})).await;
    answer["result"]["snapshot"]["state"]["annotations"].clone()
}

async fn alice(host: &TestHost) -> Client {
    let mut alice = Client::new(host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, SESSION).await;
    alice
}

#[tokio::test]
async fn comments_reach_every_client_and_count_in_the_summary() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let listed = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let none = json!({"resource": NOTES, "annotationCount": 0, "entryCount": 0});
    assert_eq!(
        listed["result"]["items"][0]["annotations"], none,
        "{listed}"
    );

    let mut phone = Client::new(&host, "alice");
    phone.initialize("c2").await;
    assert_eq!(notes(&mut phone).await, json!([]));
    assert_eq!(notes(&mut alice).await, json!([]));
    let accepted = act(&mut alice, 1, set(note("n1", &["e1"]))).await;
    assert_eq!(accepted, Value::Null);
    let seen = phone.wait(|m| action_of(m, "annotations/set")).await;
    assert_eq!(seen["params"]["action"]["annotation"], note("n1", &["e1"]));
    phone
        .wait(|m| {
            m["method"] == "root/sessionSummaryChanged"
                && m["params"]["changes"]["annotations"]["annotationCount"] == 1
        })
        .await;

    let entry = json!({"type": "annotations/entrySet", "annotationId": "n1",
        "entry": {"id": "e2", "text": {"markdown": "**more**"}}});
    assert_eq!(act(&mut alice, 2, entry).await, Value::Null);
    let resolve = json!({"type": "annotations/updated", "annotationId": "n1", "resolved": true});
    assert_eq!(act(&mut alice, 3, resolve).await, Value::Null);
    let kept = notes(&mut phone).await;
    assert_eq!(kept[0]["entries"].as_array().unwrap().len(), 2);
    assert_eq!(kept[0]["resolved"], true);
    let listed = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let counts = json!({"resource": NOTES, "annotationCount": 1, "entryCount": 2});
    assert_eq!(listed["result"]["items"][0]["annotations"], counts);
    let gone = json!({"type": "annotations/removed", "annotationId": "n1"});
    assert_eq!(act(&mut alice, 4, gone).await, Value::Null);
    assert_eq!(notes(&mut phone).await, json!([]));
}

#[tokio::test]
async fn a_comment_that_breaks_a_rule_is_rejected_with_the_reason() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    notes(&mut alice).await;
    let mut foreign = note("n1", &["e1"]);
    foreign["origin"]["session"] = json!("ahp-session:/s2");
    act(&mut alice, 1, set(note("n1", &["e1"]))).await;
    let bad = [
        (set(note("n2", &[])), "at least one entry"),
        (set(note("n2", &["e", "e"])), "the same id"),
        (set(foreign), "another session"),
        (
            json!({"type": "annotations/updated", "annotationId": "n1",
                "origin": {"session": "ahp-session:/s2"}}),
            "another session",
        ),
        (
            json!({"type": "annotations/entryRemoved", "annotationId": "n1", "entryId": "e1"}),
            "remove the annotation instead",
        ),
        (turn("t1"), "does not apply"),
    ];
    for (at, (action, why)) in bad.into_iter().enumerate() {
        let reason = act(&mut alice, 10 + i64::try_from(at).unwrap(), action).await;
        assert!(
            reason.as_str().unwrap_or_default().contains(why),
            "{reason}"
        );
    }
    assert_eq!(notes(&mut alice).await, json!([note("n1", &["e1"])]));
    // What the protocol calls a no-op is taken, and one of two entries can go.
    let no_op = json!({"type": "annotations/entryRemoved", "annotationId": "n1", "entryId": "no"});
    assert_eq!(act(&mut alice, 20, no_op).await, Value::Null);
    act(&mut alice, 21, set(note("n1", &["e1", "e2"]))).await;
    let one = json!({"type": "annotations/entryRemoved", "annotationId": "n1", "entryId": "e1"});
    assert_eq!(act(&mut alice, 22, one).await, Value::Null);
    assert_eq!(notes(&mut alice).await, json!([note("n1", &["e2"])]));
}

#[tokio::test]
async fn comments_have_a_limit_and_can_still_be_removed_at_it() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    notes(&mut alice).await;
    let mut large = note("n1", &["e1"]);
    large["entries"][0]["text"] = json!("x".repeat(600 << 10));
    assert_eq!(act(&mut alice, 1, set(large.clone())).await, Value::Null);
    large["id"] = json!("n2");
    let reason = act(&mut alice, 2, set(large)).await;
    assert!(reason.as_str().unwrap().contains("1 MiB"), "{reason}");
    let gone = json!({"type": "annotations/removed", "annotationId": "n1"});
    assert_eq!(act(&mut alice, 3, gone).await, Value::Null);
}

#[tokio::test]
async fn another_owners_comments_do_not_exist() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    act(&mut alice, 1, set(note("n1", &["e1"]))).await;
    let mut mallory = Client::new(&host, "mallory");
    mallory.initialize("c1").await;
    for channel in [NOTES, "ahp-annotations:/none"] {
        let answer = mallory.call("subscribe", json!({"channel": channel})).await;
        assert_eq!(answer["error"]["code"], -32008, "{answer}");
        mallory.dispatch(channel, 1, set(note("n2", &["e1"]))).await;
    }
    mallory
        .call("ping", json!({"channel": "ahp-root://"}))
        .await;
    assert!(mallory.seen.iter().all(|m| m["method"] != "action"));
    assert_eq!(notes(&mut alice).await, json!([note("n1", &["e1"])]));
}

#[tokio::test]
async fn comments_outlive_a_restart_and_go_with_their_session() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = alice(&host).await;
    act(&mut alice, 1, set(note("n1", &["e1"]))).await;
    let kept = || {
        let extras = store.1.lock().unwrap();
        extras
            .get(&SessionId::new("s1"))
            .map_or(0, |extras| extras.annotations.len())
    };
    for _ in 0..100 {
        if kept() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let restarted = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut again = Client::new(&restarted, "alice");
    again.initialize("c2").await;
    assert_eq!(notes(&mut again).await, json!([note("n1", &["e1"])]));

    again
        .call("disposeSession", json!({"channel": SESSION}))
        .await;
    let answer = again.call("subscribe", json!({"channel": NOTES})).await;
    assert_eq!(answer["error"]["code"], -32008, "{answer}");
    // A new session with the same id starts without a subscriber or a comment.
    again.seen.clear();
    ready_session(&mut again, SESSION).await;
    let mut other = Client::new(&restarted, "alice");
    other.initialize("c3").await;
    assert_eq!(notes(&mut other).await, json!([]));
    act(&mut other, 1, set(note("n2", &["e1"]))).await;
    again.call("ping", json!({"channel": "ahp-root://"})).await;
    assert!(!again.seen.iter().any(|m| action_of(m, "annotations/set")));
}

#[tokio::test]
async fn a_client_catches_up_on_comments_when_it_reconnects() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    notes(&mut alice).await;
    act(&mut alice, 1, set(note("n1", &["e1"]))).await;
    let seen = alice
        .seen
        .iter()
        .rev()
        .find(|m| action_of(m, "annotations/set"));
    let last = seen.unwrap()["params"]["serverSeq"].clone();
    let mut phone = Client::new(&host, "alice");
    phone.initialize("c2").await;
    drop(alice);
    act(&mut phone, 1, set(note("n2", &["e1"]))).await;
    let mut again = Client::new(&host, "alice");
    let answer = again
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": last,
                "subscriptions": [NOTES]}),
        )
        .await;
    let missed = &answer["result"]["actions"];
    assert_eq!(missed.as_array().unwrap().len(), 1, "{answer}");
    assert_eq!(missed[0]["action"]["annotation"]["id"], "n2");
}
