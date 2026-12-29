//! What a session list says a chat does now.

use super::*;

const S1: &str = "ahp-session:/s1";

fn says(message: &Value, kind: &str, line: Option<&str>) -> bool {
    action_of(message, kind) && message["params"]["action"]["activity"].as_str() == line
}

fn action(value: Value) -> StateAction {
    serde_json::from_value(value).unwrap()
}

/// Alice watches the chat of a session, whose turn `t1` runs.
async fn busy(host: &TestHost) -> (Client, String, [Value; 2]) {
    let mut alice = Client::new(host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, S1).await;
    let mut snapshots = [Value::Null, Value::Null];
    for (at, uri) in [&chat, S1].into_iter().enumerate() {
        let answer = alice.call("subscribe", json!({"channel": uri})).await;
        snapshots[at] = answer["result"]["snapshot"].clone();
        assert!(snapshots[at]["state"].get("activity").is_none());
    }
    let mut start = turn("t1");
    start["message"]["text"] = json!("hold");
    alice.dispatch(&chat, 1, start).await;
    alice
        .wait(|m| says(m, "session/activityChanged", Some("Thinking")))
        .await;
    (alice, chat, snapshots)
}

fn run_tool(host: &TestHost, chat: &str, id: &str, title: &str) {
    for news in [
        json!({"type": "chat/toolCallStart", "turnId": "t1", "toolCallId": id, "toolName": "Bash",
            "displayName": title, "_meta": {"toolKind": "terminal"}}),
        json!({"type": "chat/toolCallReady", "turnId": "t1", "toolCallId": id,
            "invocationMessage": title, "confirmed": "not-needed",
            "_meta": {"toolKind": "terminal"}}),
    ] {
        host.dispatcher().dispatch(chat, action(news)).unwrap();
    }
}

#[tokio::test]
async fn a_chat_and_its_session_say_what_runs_until_the_turn_ends() {
    let (host, ..) = host(Limits::default());
    let (mut alice, chat, [of_chat, of_session]) = busy(&host).await;
    assert!(
        alice
            .seen
            .iter()
            .any(|m| says(m, "chat/activityChanged", Some("Thinking")))
    );
    let listed = |m: &Value, line: &str| {
        m["method"] == "root/sessionSummaryChanged" && m["params"]["changes"]["activity"] == line
    };
    alice.wait(|m| listed(m, "Thinking")).await;
    run_tool(&host, &chat, "one", "cargo test");
    let running = Some("Running cargo test");
    alice
        .wait(|m| says(m, "session/activityChanged", running))
        .await;
    let list = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(list["result"]["items"][0]["activity"], "Running cargo test");

    let at = alice.seen.len();
    let done = json!({"type": "chat/turnComplete", "turnId": "t1", "duration": 1});
    host.dispatcher().dispatch(&chat, action(done)).unwrap();
    alice.wait(|m| listed(m, "")).await;
    let news = &alice.seen[at..];
    let gone = |kind| news.iter().any(|m| says(m, kind, None));
    assert!(gone("chat/activityChanged") && gone("session/activityChanged"));
    in_step(&mut alice, 0, &chat, &of_chat).await;
    in_step(&mut alice, 0, S1, &of_session).await;
    // Nothing that waited comes after it.
    let at = alice.seen.len();
    tokio::time::sleep(Duration::from_millis(700)).await;
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    let late = |m: &Value| m.to_string().contains("activityChanged");
    assert!(!alice.seen[at..].iter().any(late));
    let now = host.dispatcher().session_state(S1).unwrap();
    assert_eq!(now.activity, None);
    assert_eq!(now.chats[0].activity, None);
}

#[tokio::test]
async fn no_end_of_a_turn_leaves_a_line_behind() {
    let failed = json!({"type": "chat/error", "turnId": "t1", "duration": 1,
        "part": {"kind": "error", "resumable": true,
            "error": {"errorType": "providerError", "message": "out of credit"}}});
    for how in ["cancelled", "failed", "exited", "stopped"] {
        let (host, ..) = host(Limits::default());
        let (mut alice, chat, _) = busy(&host).await;
        run_tool(&host, &chat, "one", "cargo test");
        match how {
            "cancelled" => {
                let stop = json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1});
                alice.dispatch(&chat, 2, stop).await;
            }
            "failed" => {
                let failed = action(failed.clone());
                host.dispatcher().dispatch(&chat, failed).unwrap();
            }
            "exited" => host.dispatcher().lock().exited(S1, "it crashed"),
            _ => host.dispatcher().end_sessions().await,
        }
        alice
            .wait(|m| says(m, "session/activityChanged", None))
            .await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let state = host.dispatcher().chat_state(&chat).unwrap();
        assert_eq!(state.activity, None, "{how}");
        let state = host.dispatcher().session_state(S1).unwrap();
        assert_eq!(state.activity, None, "{how}");
    }
}

/// Many tools in a second neither flood clients nor push other actions out of
/// what a client that reconnects can catch up with.
#[tokio::test]
async fn a_busy_chat_says_little() {
    let (host, ..) = host(Limits::default());
    let (mut alice, chat, _) = busy(&host).await;
    let at = alice.seen.len();
    let start = Instant::now();
    for n in 0..300 {
        let id = format!("n{n}");
        run_tool(&host, &chat, &id, &format!("step {n}"));
        let done = json!({"type": "chat/toolCallComplete", "turnId": "t1", "toolCallId": id,
            "result": {"success": true, "pastTenseMessage": "done"}});
        host.dispatcher().dispatch(&chat, action(done)).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    run_tool(&host, &chat, "last", "the last");
    alice
        .wait(|m| says(m, "session/activityChanged", Some("Running the last")))
        .await;
    let most = 2 + start.elapsed().as_millis() / 500;
    for kind in ["chat/activityChanged", "session/activityChanged"] {
        let sent = alice.seen[at..].iter().filter(|m| action_of(m, kind));
        assert!(sent.count() as u128 <= most, "{kind}: more than {most}");
    }
    let core = host.dispatcher();
    let core = core.lock();
    let kept = |uri: &str| {
        let kept = core.committed_since(uri, 0);
        let lines = kept.iter().filter(|one| {
            let one = one["action"].to_string();
            one.contains("activityChanged") || one.contains(r#""changes":{"activity""#)
        });
        lines.count()
    };
    assert_eq!(kept(&chat), 1);
    assert_eq!(kept(S1), 2);
}

#[tokio::test]
async fn a_further_chats_line_is_its_own() {
    let (host, ..) = host(Limits::default());
    let (mut alice, _, _) = busy(&host).await;
    let two = "ahp-chat:/two";
    let made = alice
        .call("createChat", json!({"channel": S1, "chat": two}))
        .await;
    assert!(made.get("error").is_none(), "{made}");
    let mut start = turn("t2");
    start["message"]["text"] = json!("hold");
    alice.dispatch(two, 2, start).await;
    alice
        .wait(|m| {
            action_of(m, "session/chatUpdated")
                && m["params"]["action"]["chat"] == two
                && m["params"]["action"]["changes"]["activity"] == "Thinking"
        })
        .await;
    let done = json!({"type": "chat/turnComplete", "turnId": "t2", "duration": 1});
    host.dispatcher().dispatch(two, action(done)).unwrap();
    // The first chat goes on, and the session follows it.
    let state = host.dispatcher().session_state(S1).unwrap();
    let of = |uri: &str| {
        let chat = state.chats.iter().find(|chat| chat.resource == uri);
        chat.unwrap().activity.clone()
    };
    assert_eq!(of(two), None);
    assert_eq!(state.activity.as_deref(), Some("Thinking"));
    let list = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let chats = &list["result"]["items"][0]["chats"];
    assert_eq!(chats[1]["origin"]["kind"], "user", "{chats}");
    assert!(chats[1]["status"].is_number());
}
