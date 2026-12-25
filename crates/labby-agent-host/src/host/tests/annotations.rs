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

fn range((line, at): (i64, i64), (last, end): (i64, i64)) -> Value {
    json!({"type": "annotations/updated", "annotationId": "n1", "range": {
        "start": {"line": line, "character": at}, "end": {"line": last, "character": end}}})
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
        (
            set({
                let mut resolved = note("n2", &["e1"]);
                resolved["resolved"] = json!(true);
                resolved
            }),
            "not resolved yet",
        ),
        (
            set({
                let mut elsewhere = note("n2", &["e1"]);
                elsewhere["origin"]["chat"] = json!("ahp-chat:/none");
                elsewhere
            }),
            "a chat this session does not have",
        ),
        (range((-1, 0), (2, 0)), "negative"),
        (range((1, 0), (2, -2)), "negative"),
        (range((3, 4), (3, 3)), "ends before it starts"),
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
    assert_eq!(act(&mut alice, 40, no_op).await, Value::Null);
    act(&mut alice, 41, set(note("n1", &["e1", "e2"]))).await;
    let one = json!({"type": "annotations/entryRemoved", "annotationId": "n1", "entryId": "e1"});
    assert_eq!(act(&mut alice, 42, one).await, Value::Null);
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
    let reason = act(&mut alice, 2, set(large.clone())).await;
    assert!(reason.as_str().unwrap().contains("1 MiB"), "{reason}");
    // One can be replaced by a shorter one, and changed near the limit.
    large["id"] = json!("n1");
    large["entries"][0]["text"] = json!("x".repeat(500 << 10));
    assert_eq!(act(&mut alice, 4, set(large.clone())).await, Value::Null);
    large["id"] = json!("n2");
    large["entries"][0]["text"] = json!("x".repeat((524 << 10) - 500));
    assert_eq!(act(&mut alice, 5, set(large)).await, Value::Null);
    assert_eq!(act(&mut alice, 6, range((0, 0), (1, 0))).await, Value::Null);
    let more = json!({"type": "annotations/entrySet", "annotationId": "n1",
        "entry": {"id": "e2", "text": "y".repeat(1000)}});
    let reason = act(&mut alice, 7, more).await;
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

#[tokio::test]
async fn a_comment_with_very_many_entries_is_checked_at_once() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let ids: Vec<String> = (0..15_000).map(|n| n.to_string()).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let started = std::time::Instant::now();
    assert_eq!(act(&mut alice, 1, set(note("n1", &ids))).await, Value::Null);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}");
}

#[tokio::test]
async fn comments_on_a_session_that_never_started_are_not_kept() {
    let (host, store, provider, _) = host(Limits::default());
    provider.fail_next_resume("gone");
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let mut create = json!({"channel": SESSION, "provider": "claude", "progressToken": "t",
        "workingDirectories": ["file:///tmp/work"]});
    create["_meta"] = json!({"acp": {"sessionId": "gone"}});
    alice.call("createSession", create).await;
    alice.wait(|m| m["params"]["total"] == 1).await;
    assert_eq!(
        act(&mut alice, 1, set(note("n1", &["e1"]))).await,
        Value::Null
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(store.1.lock().unwrap().is_empty());

    // Nor does a new session take over what an older Labby left there.
    let extras = SessionExtras {
        archived: true,
        ..SessionExtras::default()
    };
    store.1.lock().unwrap().insert(SessionId::new("s2"), extras);
    ready_session(&mut alice, "ahp-session:/s2").await;
    let left = store.1.lock().unwrap()[&SessionId::new("s2")].clone();
    assert!(!left.archived);
}

#[tokio::test]
async fn a_restored_session_counts_its_comments_from_the_start() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = alice(&host).await;
    // The second waits for its own write, not for one that was done.
    for (seq, id) in [(1, "n1"), (2, "n2")] {
        act(&mut alice, seq, set(note(id, &["e1"]))).await;
        let kept = |n| {
            store
                .1
                .lock()
                .unwrap()
                .values()
                .any(|e| e.annotations.len() == n)
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while !kept(usize::try_from(seq).unwrap()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the comment is stored");
    }
    let (limits, sink) = (Limits::default(), Recorder::default());
    let restarted = Host::new(limits, store.clone(), provider.clone(), Accounts, sink);
    let mut again = Client::new(&restarted, "alice");
    again.initialize("c2").await;
    let gone = json!({"type": "annotations/removed", "annotationId": "n1"});
    assert_eq!(act(&mut again, 1, gone).await, Value::Null);
    let told = |m: &Value| {
        m["method"] == "root/sessionSummaryChanged"
            && m["params"]["changes"]["annotations"]["annotationCount"] == 1
    };
    again.wait(told).await;
    let session = again.call("subscribe", json!({"channel": SESSION})).await;
    assert_eq!(
        session["result"]["snapshot"]["state"]["annotations"],
        json!({"resource": "ahp-annotations:/s1", "annotationCount": 1, "entryCount": 1})
    );
    // What could not be read is not written over.
    {
        let dispatcher = restarted.dispatcher();
        let mut core = dispatcher.lock();
        core.sessions.get_mut(SESSION).unwrap().extras_unread = true;
    }
    let reason = act(&mut again, 2, set(note("n3", &["e1"]))).await;
    assert!(reason.as_str().unwrap().contains("could not be read"));
}
