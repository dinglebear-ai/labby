//! Windowed delivery over a connection.

use super::*;
use crate::host::window::size;

/// The largest frame these clients take, and the window they offer.
const LIMITS: (u64, u64) = (4096, 1024);

fn offer((window, frame): (u64, u64)) -> Value {
    json!({"receive": {"windowBytes": window, "maxFrameBytes": frame}})
}

/// What a client keeps for one windowed subscription, and the checks every
/// message on it must pass.
struct Window {
    channel: String,
    limits: (u64, u64),
    received: u64,
    consumed: u64,
    joined: String,
}

impl Window {
    async fn open(client: &mut Client, channel: &str, limits: (u64, u64)) -> Self {
        let params = json!({"channel": channel, "flowControl": offer(limits)});
        let answer = client.call("subscribe", params).await;
        let result = &answer["result"];
        assert!(result.get("snapshot").is_none(), "{answer}");
        let receive = &result["flowControl"]["clientReceive"];
        assert_eq!(receive["windowBytes"], limits.0, "{answer}");
        assert_eq!(receive["maxFrameBytes"], limits.1);
        Self::new(channel, limits)
    }

    fn new(channel: &str, limits: (u64, u64)) -> Self {
        Self {
            channel: channel.to_owned(),
            limits,
            received: 0,
            consumed: 0,
            joined: String::new(),
        }
    }

    /// Count a message; returns it when it is whole and for this channel.
    fn take(&mut self, text: &str) -> Option<Value> {
        let message: Value = serde_json::from_str(text).unwrap();
        if message.get("id").is_some() || message["params"]["channel"] != *self.channel {
            return None;
        }
        assert!(
            self.received - self.consumed < self.limits.0,
            "sent into a full window"
        );
        assert!(size(text) <= self.limits.1, "too large: {}", size(text));
        self.received += size(text);
        if message["method"] != "channel/frame" {
            assert!(self.joined.is_empty(), "a message between frames");
            return Some(message);
        }
        self.joined
            .push_str(message["params"]["data"].as_str().unwrap());
        (message["params"]["final"] == true)
            .then(|| serde_json::from_str(&std::mem::take(&mut self.joined)).unwrap())
    }

    async fn release(&mut self, client: &Client) {
        self.consumed = self.received;
        client
            .send(json!({
                "jsonrpc": "2.0",
                "method": "channel/credit",
                "params": {"channel": self.channel, "consumedBytes": self.consumed},
            }))
            .await;
    }

    /// The next whole message, with credit for all that came.
    async fn next(&mut self, client: &mut Client) -> Value {
        loop {
            let text = raw(client).await.expect("message in time");
            let message = self.take(&text);
            self.release(client).await;
            if let Some(message) = message {
                return message;
            }
        }
    }
}

/// The next message as it came; `None` when none comes for a while.
async fn raw(client: &mut Client) -> Option<String> {
    let wait = Duration::from_millis(500);
    let text = tokio::time::timeout(wait, client.conn.outbound.recv()).await;
    text.ok().map(|text| text.expect("connection open"))
}

fn delta(turn: &str, content: &str) -> StateAction {
    serde_json::from_value(json!({
        "type": "chat/delta", "turnId": turn, "partId": "p", "content": content,
    }))
    .unwrap()
}

/// Start a turn that stays open, with one part to add text to.
fn open_turn(host: &TestHost, chat: &str) {
    for action in [
        turn("long"),
        json!({"type": "chat/responsePart", "turnId": "long",
            "part": {"kind": "markdown", "id": "p", "content": ""}}),
    ] {
        let action = serde_json::from_value(action).unwrap();
        host.dispatcher().dispatch(chat, action).unwrap();
    }
}

fn text_of(state: &Value) -> String {
    state["activeTurn"]["responseParts"][0]["content"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn a_windowed_client_ends_with_the_state_of_the_host() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    open_turn(&host, &chat);
    host.dispatcher()
        .dispatch(&chat, delta("long", &"\"start\" 😀 ".repeat(500)))
        .unwrap();

    let mut window = Window::open(&mut alice, &chat, LIMITS).await;
    let first = window.next(&mut alice).await;
    assert_eq!(first["method"], "channel/snapshot");
    let snapshot = &first["params"]["snapshot"];
    assert_eq!(snapshot["resource"], *chat);
    let mut state: ahp_types::state::ChatState =
        serde_json::from_value(snapshot["state"].clone()).unwrap();
    let mut seq = snapshot["fromSeq"].as_u64().unwrap();

    for piece in 0..300 {
        host.dispatcher()
            .dispatch(&chat, delta("long", &format!("piece {piece} \"é\"\n")))
            .unwrap();
    }
    let done = json!({"type": "chat/turnComplete", "turnId": "long", "duration": 1});
    host.dispatcher()
        .dispatch(&chat, serde_json::from_value(done).unwrap())
        .unwrap();
    let mut messages = 0;
    loop {
        let message = window.next(&mut alice).await;
        messages += 1;
        assert_eq!(message["method"], "action");
        let next = message["params"]["serverSeq"].as_u64().unwrap();
        assert!(next > seq);
        seq = next;
        let action = serde_json::from_value(message["params"]["action"].clone()).unwrap();
        ahp::reducers::apply_action_to_chat(&mut state, &action);
        // The last one: with the turn goes what it was doing.
        if action_of(&message, "chat/activityChanged") && state.activity.is_none() {
            break;
        }
    }
    assert!(state.active_turn.is_none());
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        serde_json::to_value(host.dispatcher().chat_state(&chat).unwrap()).unwrap()
    );
    // Text that waited for credit came together.
    assert!(messages < 300, "{messages}");
}

#[tokio::test]
async fn a_full_window_stops_only_its_own_channel() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    let mut bob = Client::new(&host, "alice");
    alice.initialize("c1").await;
    bob.initialize("c2").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    bob.call("subscribe", json!({"channel": chat})).await;
    open_turn(&host, &chat);
    let mut window = Window::open(&mut alice, &chat, LIMITS).await;
    for _ in 0..200 {
        host.dispatcher()
            .dispatch(&chat, delta("long", &"x".repeat(100)))
            .unwrap();
        bob.next().await;
    }
    // No credit: the chat stops, and the connection does not.
    while let Some(text) = raw(&mut alice).await {
        window.take(&text);
    }
    assert!(window.received >= LIMITS.0);
    assert!(window.received < LIMITS.0 + LIMITS.1);
    let pong = alice.call("ping", json!({"channel": "ahp-root://"})).await;
    assert!(pong.get("error").is_none());
    let list = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(list["result"]["items"].as_array().unwrap().len(), 1);
    // With credit the rest follows, and nothing of it is lost.
    window.release(&alice).await;
    let mut text = 0;
    while text < 200 * 100 {
        let message = window.next(&mut alice).await;
        let params = &message["params"];
        text += match message["method"].as_str() {
            Some("channel/snapshot") => text_of(&params["snapshot"]["state"]).len(),
            _ => params["action"]["content"].as_str().map_or(0, str::len),
        };
    }
    assert_eq!(text, 200 * 100);
}

#[tokio::test]
async fn a_client_that_lets_too_much_wait_is_dropped() {
    let (host, ..) = host(Limits {
        replay_bytes: 20_000,
        ..Limits::default()
    });
    let mut alice = Client::new(&host, "alice");
    let mut bob = Client::new(&host, "alice");
    alice.initialize("c1").await;
    bob.initialize("c2").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    bob.call("subscribe", json!({"channel": chat})).await;
    open_turn(&host, &chat);
    Window::open(&mut alice, &chat, LIMITS).await;
    for _ in 0..300 {
        host.dispatcher()
            .dispatch(&chat, delta("long", &"x".repeat(100)))
            .unwrap();
    }
    let end = async { while alice.conn.outbound.recv().await.is_some() {} };
    tokio::time::timeout(Duration::from_secs(5), end)
        .await
        .expect("the host ends the connection");
    // The other client got it all.
    let mut pieces = 0;
    while pieces < 300 {
        pieces += usize::from(action_of(&bob.next().await, "chat/delta"));
    }
}

#[tokio::test]
async fn an_offer_the_host_cannot_take_is_refused_or_declined() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    for limits in [(0, 1024), (4096, 1023)] {
        let params = json!({"channel": "ahp-root://", "flowControl": offer(limits)});
        let answer = alice.call("subscribe", params).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
    }
    let gone = json!({"channel": "ahp-session:/none", "flowControl": offer(LIMITS)});
    let answer = alice.call("subscribe", gone).await;
    assert_eq!(answer["error"]["code"], -32008, "{answer}");
    // Too long a name for its frames: ordinary delivery, as the protocol says.
    let long = format!("ahp-session:/{}", "s".repeat(480));
    ready_session(&mut alice, &long).await;
    let params = json!({"channel": long, "flowControl": offer(LIMITS)});
    let answer = alice.call("subscribe", params).await;
    assert!(answer["result"].get("flowControl").is_none(), "{answer}");
    assert_eq!(answer["result"]["snapshot"]["resource"], long);
}

#[tokio::test]
async fn a_subscription_changes_its_window_and_goes_back_to_ordinary() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let mut window = Window::open(&mut alice, &chat, LIMITS).await;
    window.next(&mut alice).await;
    // The counters go on, so the old total is still what credit adds to.
    let wider = (8192, 2048);
    let changed = Window::open(&mut alice, &chat, wider).await;
    window.limits = changed.limits;
    let again = window.next(&mut alice).await;
    assert_eq!(again["method"], "channel/snapshot");
    open_turn(&host, &chat);
    window.next(&mut alice).await;

    // Snapshots nobody releases do not pile up.
    let mut answers = Vec::new();
    for _ in 0..40 {
        let params = json!({"channel": chat, "flowControl": offer(wider)});
        answers.push(alice.call("subscribe", params).await);
    }
    let last = answers.last().unwrap();
    assert_eq!(last["error"]["code"], -32600, "{last}");

    // What waits cannot pass the window, so the window stays until it is out.
    let answer = alice.call("subscribe", json!({"channel": chat})).await;
    let why = answer["error"]["message"].as_str().unwrap_or_default();
    assert!(why.contains("waits for credit"), "{answer}");
    let mut late = 0;
    loop {
        let got = after_credit(&mut alice, &chat).await;
        if got.is_empty() {
            break;
        }
        late += got.len();
    }
    assert!(late > 0);

    // A framed action the client began before it knew is still taken.
    let action = json!({"jsonrpc": "2.0", "method": "dispatchAction", "params": {
        "channel": chat, "clientSeq": 9,
        "action": {"type": "chat/delta", "turnId": "long", "partId": "p", "content": "n".repeat(200_000)}}});
    let action = action.to_string();
    let frame = |data: &str, last: bool| {
        json!({"jsonrpc": "2.0", "method": "channel/frame",
            "params": {"channel": chat, "data": data, "final": last}})
    };
    alice.send(frame(&action[..40], false)).await;
    let answer = alice.call("subscribe", json!({"channel": chat})).await;
    assert_eq!(answer["result"]["snapshot"]["resource"], *chat);
    // Enough of it that a window would get credit.
    let (rest, last) = action[40..].split_at(180_000);
    for part in rest.as_bytes().chunks(45_000) {
        alice
            .send(frame(std::str::from_utf8(part).unwrap(), false))
            .await;
    }
    alice.send(frame(last, true)).await;
    let echo = alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 9)
        .await;
    assert!(echo["params"]["rejectionReason"].is_string(), "{echo}");
    // Outside a window the frame limit is over, and nothing gets credit.
    let mut large = turn("t9");
    large["message"]["text"] = json!("z".repeat(400 << 10));
    alice.dispatch(&chat, 10, large).await;
    alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 10)
        .await;
    assert!(!alice.seen.iter().any(|m| m["method"] == "channel/credit"));
    // A later window counts from zero.
    let params = json!({"channel": chat, "flowControl": offer((1 << 20, 1024))});
    alice.call("subscribe", params).await;
    let mut sent = 0;
    for seq in 11..14 {
        let mut action = turn("t9");
        action["message"]["text"] = json!("z".repeat(50_000));
        let message = json!({"jsonrpc": "2.0", "method": "dispatchAction",
            "params": {"channel": chat, "clientSeq": seq, "action": action}});
        sent += size(&message.to_string());
        alice.send(message).await;
    }
    let credit = alice.wait(|m| m["method"] == "channel/credit").await;
    assert_eq!(credit["params"]["consumedBytes"], sent);
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    // Everything on the window has to be out to end it again.
    while !after_credit(&mut alice, &chat).await.is_empty() {}
    alice.call("subscribe", json!({"channel": chat})).await;
    host.dispatcher()
        .dispatch(&chat, delta("long", &"y".repeat(5000)))
        .unwrap();
    let text = raw(&mut alice).await.unwrap();
    let message: Value = serde_json::from_str(&text).unwrap();
    assert!(action_of(&message, "chat/delta"), "{message}");
    assert!(size(&text) > wider.1, "it needs no frames now");
    // The host cannot tell whether the client saw the window's end, so a
    // reconnect starts over.
    drop(alice);
    let mut again = Client::new(&host, "alice");
    let answer = again
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1",
                "lastSeenServerSeq": message["params"]["serverSeq"], "subscriptions": [chat]}),
        )
        .await;
    assert_eq!(answer["result"]["type"], "snapshot", "{answer}");
}

#[tokio::test]
async fn a_client_sends_large_actions_in_frames() {
    let (host, _, _, recorder) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let mut window = Window::open(&mut alice, &chat, (1 << 20, 128 << 10)).await;
    window.next(&mut alice).await;
    let mut start = turn("t1");
    let words = "large \"message\" 😀 ".repeat(40_000);
    start["message"]["text"] = json!(words);
    let action = json!({
        "jsonrpc": "2.0",
        "method": "dispatchAction",
        "params": {"channel": chat, "clientSeq": 1, "action": start},
    })
    .to_string();
    let chars: Vec<char> = action.chars().collect();
    let pieces: Vec<String> = chars.chunks(20_000).map(|c| c.iter().collect()).collect();
    let (mut sent, mut credit, last) = (0, 0, pieces.len() - 1);
    for (n, piece) in pieces.into_iter().enumerate() {
        let mut params = json!({"channel": chat, "data": piece});
        if n == last {
            params["final"] = json!(true);
        }
        let frame = json!({"jsonrpc": "2.0", "method": "channel/frame", "params": params});
        while sent - credit >= 1 << 20 {
            let text = raw(&mut alice).await.expect("credit");
            let message: Value = serde_json::from_str(&text).unwrap();
            if message["method"] == "root/sessionSummaryChanged" {
                continue; // the session's project, found meanwhile
            }
            assert_eq!(message["method"], "channel/credit", "{message}");
            credit = message["params"]["consumedBytes"].as_u64().unwrap();
            assert!(credit <= sent);
        }
        sent += size(&frame.to_string());
        alice.send(frame).await;
    }
    assert!(sent > 1 << 20, "the test fills the window");
    let state = loop {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let state = host.dispatcher().chat_state(&chat).unwrap();
        if !state.turns.is_empty() {
            break state;
        }
    };
    assert_eq!(state.turns[0].message.text, words);
    assert!(
        recorder
            .0
            .lock()
            .unwrap()
            .contains(&"chat/turnStarted".to_owned())
    );
}

#[tokio::test]
async fn breaking_the_rules_ends_the_connection() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    Window::open(&mut alice, &chat, LIMITS).await;
    let mut start = turn("t1");
    start["message"]["text"] = json!("x".repeat(100_000));
    alice.dispatch(&chat, 1, start).await;
    let end = async { while alice.conn.outbound.recv().await.is_some() {} };
    tokio::time::timeout(Duration::from_secs(5), end)
        .await
        .expect("the host ends the connection");
    let state = host.dispatcher().chat_state(&chat).unwrap();
    assert!(state.turns.is_empty() && state.active_turn.is_none());
}

/// Reconnect as `client_id`, offering windows for `items`.
async fn reconnect(
    host: &TestHost,
    owner: &str,
    client_id: &str,
    subscriptions: Value,
    items: Value,
) -> (Client, Value) {
    let mut client = Client::new(host, owner);
    let params = json!({
        "channel": "ahp-root://",
        "clientId": client_id,
        "lastSeenServerSeq": 0,
        "subscriptions": subscriptions,
        "windows": {"items": items},
    });
    let answer = client.call("reconnect", params).await;
    (client, answer)
}

#[tokio::test]
async fn windowed_subscriptions_recover_by_themselves() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let mut window = Window::open(&mut alice, &chat, LIMITS).await;
    let snapshot = window.next(&mut alice).await;
    let from = snapshot["params"]["snapshot"]["fromSeq"].as_u64().unwrap();
    open_turn(&host, &chat);
    let applied = window.next(&mut alice).await["params"]["serverSeq"].clone();
    assert!(applied.as_u64().unwrap() > from);
    drop(alice);
    for piece in ["one ", "two"] {
        host.dispatcher()
            .dispatch(&chat, delta("long", piece))
            .unwrap();
    }

    let item = |channel: &str, applied: Value| {
        let mut item = json!({"channel": channel, "flowControl": offer(LIMITS)});
        if !applied.is_null() {
            item["lastAppliedServerSeq"] = applied;
        }
        item
    };
    let subs = json!([chat, "ahp-chat:/gone"]);
    let items = json!([
        item(&chat, applied.clone()),
        item("ahp-chat:/gone", json!(0))
    ]);
    let (mut again, answer) = reconnect(&host, "alice", "c1", subs, items).await;
    let result = &answer["result"];
    assert_eq!(result["type"], "replay", "{answer}");
    assert_eq!(result["actions"], json!([]));
    assert_eq!(result["missing"], json!(["ahp-chat:/gone"]));
    let kept = result["windows"]["items"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{answer}");
    assert_eq!(kept[0]["channel"], *chat);
    assert_eq!(kept[0]["recovery"], "replay");
    let mut window = Window::new(&chat, LIMITS);
    let mut got = Vec::new();
    while got.last() != Some(&json!("two")) {
        let message = window.next(&mut again).await;
        assert_eq!(message["method"], "action");
        got.push(message["params"]["action"]["content"].clone());
    }
    assert_eq!(got[got.len() - 2..], [json!("one "), json!("two")]);
    drop(again);

    // Without what it applied, or with a position from before its snapshot, it
    // starts over.
    for applied in [Value::Null, json!(from - 1), json!(1_000_000)] {
        let items = json!([item(&chat, applied)]);
        let (mut again, answer) = reconnect(&host, "alice", "c1", json!([chat]), items).await;
        let kept = &answer["result"]["windows"]["items"][0];
        assert_eq!(kept["recovery"], "snapshot", "{answer}");
        assert!(
            answer["result"]["snapshots"]
                .as_array()
                .is_none_or(Vec::is_empty)
        );
        let first = Window::new(&chat, LIMITS).next(&mut again).await;
        assert_eq!(first["method"], "channel/snapshot");
        assert_eq!(text_of(&first["params"]["snapshot"]["state"]), "one two");
    }
}

#[tokio::test]
async fn a_reconnect_gives_no_window_on_anothers_chat_or_a_bad_request() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let item = json!({"channel": chat, "flowControl": offer(LIMITS), "lastAppliedServerSeq": 0});
    let (_, answer) = reconnect(&host, "mallory", "c1", json!([chat]), json!([item.clone()])).await;
    assert_eq!(answer["result"]["windows"]["items"], json!([]), "{answer}");

    let twice = json!([item.clone(), item.clone()]);
    for (subs, items) in [(json!([chat]), twice), (json!([]), json!([item]))] {
        let (mut bad, answer) = reconnect(&host, "alice", "c9", subs, items).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
        // Nothing changed, so the client can still start.
        assert!(bad.initialize("c9").await.get("error").is_none());
    }
}

#[tokio::test]
async fn a_disposed_session_takes_its_windows_along() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let uri = "ahp-session:/s1";
    let chat = ready_session(&mut alice, uri).await;
    Window::open(&mut alice, &chat, LIMITS).await;
    Window::open(&mut alice, uri, LIMITS).await;
    let gone = alice.call("disposeSession", json!({"channel": uri})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    // Late credit and actions for it are nothing to end the connection over.
    let mut late = Window::new(&chat, LIMITS);
    late.received = 5000;
    late.release(&alice).await;
    alice.dispatch(&chat, 1, turn("t1")).await;
    let pong = alice.call("ping", json!({"channel": "ahp-root://"})).await;
    assert!(pong.get("error").is_none());
}

/// Everything that still comes for a channel once the client gives credit.
async fn after_credit(client: &mut Client, channel: &str) -> Vec<String> {
    let mut late = Window::new(channel, LIMITS);
    late.received = 1 << 20;
    late.release(client).await;
    let mut got = Vec::new();
    // Not only names it, as a session's channel does with its chats.
    let on_it = format!("\"channel\":\"{channel}\"");
    while let Some(text) = raw(client).await {
        if text.contains(&on_it) && !text.contains("root/") {
            got.push(text);
        }
    }
    got
}

#[tokio::test]
async fn nothing_comes_for_a_channel_that_was_left_or_disposed() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let uri = "ahp-session:/s1";
    let chat = ready_session(&mut alice, uri).await;
    let start = format!("{{\"text\":\"{}\"", "long ".repeat(2000));
    open_turn(&host, &chat);
    host.dispatcher()
        .dispatch(&chat, delta("long", &start))
        .unwrap();
    // The window holds a part of the snapshot, so the rest waits for credit.
    Window::open(&mut alice, &chat, (1024, 1024)).await;
    while raw(&mut alice).await.is_some() {}
    alice
        .send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": chat}}))
        .await;
    assert_eq!(after_credit(&mut alice, &chat).await, [""; 0]);

    Window::open(&mut alice, &chat, (1024, 1024)).await;
    while raw(&mut alice).await.is_some() {}
    alice.call("disposeSession", json!({"channel": uri})).await;
    assert_eq!(after_credit(&mut alice, &chat).await, [""; 0]);
}

#[tokio::test]
async fn a_new_client_gets_the_windowed_snapshot_once() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let items = json!([{"channel": chat, "flowControl": offer(LIMITS)}]);
    let subs = json!(["ahp-root://", chat]);
    let (_, answer) = reconnect(&host, "alice", "new", subs, items).await;
    let result = &answer["result"];
    assert_eq!(result["type"], "snapshot", "{answer}");
    assert_eq!(result["snapshots"].as_array().unwrap().len(), 1, "{answer}");
    assert_eq!(result["snapshots"][0]["resource"], "ahp-root://");
    assert_eq!(result["windows"]["items"][0]["channel"], *chat);
}

#[tokio::test]
async fn a_window_starts_over_when_the_host_forgot_what_it_missed() {
    let (host, ..) = host(Limits {
        replay_actions: 2,
        ..Limits::default()
    });
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let mut window = Window::open(&mut alice, &chat, LIMITS).await;
    let snapshot = window.next(&mut alice).await;
    let applied = snapshot["params"]["snapshot"]["fromSeq"].clone();
    drop(alice);
    open_turn(&host, &chat);
    for _ in 0..3 {
        host.dispatcher()
            .dispatch(&chat, delta("long", "x"))
            .unwrap();
    }
    let items = json!([
        {"channel": chat, "flowControl": offer(LIMITS), "lastAppliedServerSeq": applied}
    ]);
    let (_, answer) = reconnect(&host, "alice", "c1", json!([chat]), items).await;
    let kept = &answer["result"]["windows"]["items"][0];
    assert_eq!(kept["recovery"], "snapshot", "{answer}");
}

/// What the host sends after the client's window is full, and what it says to
/// a client that then comes back without one.
#[tokio::test]
async fn a_client_that_gives_up_its_window_starts_over() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let session = "ahp-session:/s1";
    let chat = ready_session(&mut alice, session).await;
    Window::open(&mut alice, &chat, (1, 1024)).await;
    open_turn(&host, &chat);
    host.dispatcher()
        .dispatch(&chat, delta("long", "waits"))
        .unwrap();
    let rename = json!({"type": "session/titleChanged", "title": "later"});
    let rename = serde_json::from_value(rename).unwrap();
    host.dispatcher().dispatch(session, rename).unwrap();
    let last = alice.wait(|m| action_of(m, "session/titleChanged")).await;
    let last = last["params"]["serverSeq"].clone();
    drop(alice);
    let mut again = Client::new(&host, "alice");
    let answer = again
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": last,
                "subscriptions": [session, chat]}),
        )
        .await;
    let snapshots = answer["result"]["snapshots"].as_array().unwrap();
    let chat = snapshots.iter().find(|s| s["resource"] == *chat).unwrap();
    assert_eq!(text_of(&chat["state"]), "waits");
}

#[tokio::test]
async fn a_client_that_applied_nothing_gets_a_snapshot() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let root = "ahp-root://";
    Window::open(&mut alice, root, LIMITS).await;
    drop(alice);
    let items = json!([{"channel": root, "flowControl": offer(LIMITS), "lastAppliedServerSeq": 0}]);
    let (mut again, answer) = reconnect(&host, "alice", "c1", json!([root]), items).await;
    let kept = &answer["result"]["windows"]["items"][0];
    assert_eq!(kept["recovery"], "snapshot", "{answer}");
    // What is only for the root channel counts in its window too.
    let mut window = Window::new(root, LIMITS);
    let first = window.next(&mut again).await;
    assert_eq!(first["method"], "channel/snapshot");
    let mut other = Client::new(&host, "alice");
    other.initialize("c2").await;
    ready_session(&mut other, "ahp-session:/s1").await;
    let added = window.next(&mut again).await;
    assert_eq!(added["method"], "root/sessionAdded");
    while raw(&mut again).await.is_some() {}
}

/// The number of sessions is not kept for replay.
#[tokio::test]
async fn a_window_on_the_root_starts_over_when_the_number_of_sessions_changed() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let root = "ahp-root://";
    // So that nothing comes in frames.
    let wide = (65_536, 65_536);
    // Position zero would always mean a new snapshot.
    ready_session(&mut alice, "ahp-session:/s0").await;
    let mut window = Window::open(&mut alice, root, wide).await;
    let snapshot = window.next(&mut alice).await;
    let applied = snapshot["params"]["snapshot"]["fromSeq"].clone();
    ready_session(&mut alice, "ahp-session:/s1").await;
    drop(alice);
    let items =
        json!([{"channel": root, "flowControl": offer(wide), "lastAppliedServerSeq": applied}]);
    let (mut again, answer) = reconnect(&host, "alice", "c1", json!([root]), items).await;
    let kept = &answer["result"]["windows"]["items"][0];
    assert_eq!(kept["recovery"], "snapshot", "{answer}");
    let snapshot = Window::new(root, wide).next(&mut again).await;
    let state = &snapshot["params"]["snapshot"]["state"];
    assert_eq!(state["activeSessions"], 2, "{snapshot}");
}

#[tokio::test]
async fn a_replay_that_leaves_no_room_becomes_a_snapshot() {
    let (host, ..) = host(Limits {
        replay_bytes: 60_000,
        ..Limits::default()
    });
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let mut window = Window::open(&mut alice, &chat, LIMITS).await;
    let snapshot = window.next(&mut alice).await;
    let applied = snapshot["params"]["snapshot"]["fromSeq"].clone();
    drop(alice);
    open_turn(&host, &chat);
    let say = |count: usize| {
        for _ in 0..count {
            let more = delta("long", &"x".repeat(800));
            host.dispatcher().dispatch(&chat, more).unwrap();
        }
    };
    for (count, recovery) in [(20, "replay"), (25, "snapshot")] {
        say(count);
        let items = json!([
            {"channel": chat, "flowControl": offer(LIMITS), "lastAppliedServerSeq": applied}
        ]);
        let (mut again, answer) = reconnect(&host, "alice", "c1", json!([chat]), items).await;
        let kept = &answer["result"]["windows"]["items"][0];
        assert_eq!(kept["recovery"], recovery, "{answer}");
        // The next action does not end the connection.
        say(1);
        again.call("ping", json!({"channel": "ahp-root://"})).await;
    }
}

/// Counters start at zero again, and a name with no room for frames is not
/// kept.
#[tokio::test]
async fn a_subscription_that_ended_starts_from_nothing() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    for _ in 0..3 {
        let mut window = Window::open(&mut alice, &chat, (1024, 1024)).await;
        while window.next(&mut alice).await["method"] != "channel/snapshot" {}
        alice
            .send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": chat}}))
            .await;
    }
    let long = format!("ahp-session:/{}", "s".repeat(480));
    ready_session(&mut alice, &long).await;
    let items = json!([{"channel": long, "flowControl": offer(LIMITS)}]);
    let (_, answer) = reconnect(&host, "alice", "c1", json!([long]), items).await;
    assert_eq!(answer["result"]["missing"], json!([long]), "{answer}");
    assert_eq!(answer["result"]["windows"]["items"], json!([]));
}

/// The messages on `window` until `done`.
#[cfg(unix)]
async fn on_window(
    client: &mut Client,
    window: &mut Window,
    done: impl Fn(&Value) -> bool,
) -> Vec<Value> {
    let mut got = Vec::new();
    loop {
        let message = window.next(client).await;
        let last = done(&message);
        got.push(message);
        if last {
            return got;
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_terminal_waits_for_the_credit_of_its_window() {
    const T1: &str = "ahp-terminal:/t1";
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let mut root = Window::open(&mut alice, "ahp-root://", (8192, 4096)).await;
    root.next(&mut alice).await;
    // Another client of the owner has not even taken the snapshot of its window.
    let mut full = Client::new(&host, "alice");
    full.initialize("c3").await;
    Window::open(&mut full, "ahp-root://", (1024, 1024)).await;
    let waiting = |host: &TestHost| host.dispatcher().lock().waiting_on_windows();
    let unread = waiting(&host);
    let claim = json!({"kind": "client", "clientId": "c1"});
    let params = json!({"channel": T1, "claim": claim, "cwd": "file:///tmp"});
    alice
        .send(json!({"jsonrpc": "2.0", "id": 900, "method": "createTerminal", "params": params}))
        .await;
    // The owner's list of terminals comes through the root channel's window.
    let listed = root.next(&mut alice).await;
    assert_eq!(listed["params"]["action"]["type"], "root/terminalsChanged");
    let list = &listed["params"]["action"]["terminals"];
    assert_eq!(list[0]["resource"], T1);
    assert!(waiting(&host) > unread);
    drop(full);

    let mut window = Window::open(&mut alice, T1, (4096, 1024)).await;
    let input = |keys: &str| json!({"type": "terminal/input", "data": keys});
    let data = |m: &Value| {
        m["params"]["action"]["data"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    alice
        .dispatch(T1, 1, input("seq 200000; echo do''ne\r"))
        .await;
    on_window(&mut alice, &mut window, |m| data(m).contains("\n9")).await;
    // Without credit the program stops, and little waits for the client.
    while let Some(text) = raw(&mut alice).await {
        window.take(&text);
    }
    let before = waiting(&host);
    assert!(before < 512 * 1024, "{before} bytes wait");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(waiting(&host), before);
    // With credit all of it comes.
    window.release(&alice).await;
    on_window(&mut alice, &mut window, |m| data(m).contains("done\r\n")).await;

    // What a reconnect missed comes as a snapshot, for it and for the list.
    let other = json!({"type": "terminal/titleChanged", "title": "renamed"});
    let seq = host.dispatcher().lock().seq_for_test();
    drop(alice);
    let mut bob = Client::new(&host, "alice");
    bob.initialize("c2").await;
    bob.call("subscribe", json!({"channel": T1})).await;
    bob.dispatch(T1, 1, other).await;
    bob.wait(|m| action_of(m, "terminal/titleChanged")).await;
    let items = json!([
        {"channel": T1, "flowControl": offer((65536, 65536)), "lastAppliedServerSeq": seq},
        {"channel": "ahp-root://", "flowControl": offer((65536, 65536)),
            "lastAppliedServerSeq": seq},
    ]);
    let subs = json!(["ahp-root://", T1]);
    let (mut alice, answer) = reconnect(&host, "alice", "c1", subs, items).await;
    for item in answer["result"]["windows"]["items"].as_array().unwrap() {
        assert_eq!(item["recovery"], "snapshot", "{answer}");
    }
    // Once it is closed, what waited on its window is gone with it.
    while raw(&mut alice).await.is_some() {}
    bob.call("disposeTerminal", json!({"channel": T1})).await;
    assert_eq!(after_credit(&mut alice, T1).await, [""; 0]);
}

#[tokio::test]
async fn a_chat_on_a_window_can_come_in_pages() {
    let (host, chat, _alice) = paging::chat_of(7).await;
    let limits = (65536, 65536);
    let mut paged = Client::new(&host, "alice");
    paged.initialize("c2").await;
    let wants = json!({"channel": chat, "view": {"turns": 3}, "flowControl": offer(limits)});
    let answer = paged.call("subscribe", wants).await;
    assert!(answer["result"]["flowControl"].is_object(), "{answer}");
    let mut window = Window::new(&chat, limits);
    let newest = |message: &Value| {
        let snapshot = &message["params"]["snapshot"];
        assert_eq!(snapshot["state"]["turns"].as_array().unwrap().len(), 3);
        assert_eq!(snapshot["state"]["turnsNextCursor"], "t4");
        snapshot["fromSeq"].clone()
    };
    newest(&window.next(&mut paged).await);
    let more = json!({"channel": chat, "cursor": "t4"});
    paged
        .send(json!({"jsonrpc": "2.0", "id": 900, "method": "fetchTurns", "params": more}))
        .await;
    let loaded = window.next(&mut paged).await["params"].clone();
    assert_eq!(loaded["action"]["type"], "chat/turnsLoaded", "{loaded}");
    drop(paged);
    // Pages are not replayed, so it starts again with the newest turns.
    let items = json!([{"channel": chat, "flowControl": offer(limits),
        "lastAppliedServerSeq": loaded["serverSeq"]}]);
    let (mut again, answer) = reconnect(&host, "alice", "c2", json!([chat]), items).await;
    let item = &answer["result"]["windows"]["items"][0];
    assert_eq!(item["recovery"], "snapshot", "{answer}");
    newest(&Window::new(&chat, limits).next(&mut again).await);

    // A page does not pass the snapshot that still waits for credit.
    let mut slow = Client::new(&host, "alice");
    slow.initialize("c3").await;
    let small = json!({"receive": {"windowBytes": 1, "maxFrameBytes": 1024}});
    let wants = json!({"channel": chat, "view": {"turns": 3}, "flowControl": small});
    slow.call("subscribe", wants).await;
    let more = json!({"channel": chat, "cursor": "t4"});
    slow.call("fetchTurns", more).await;
    while let Some(text) = raw(&mut slow).await {
        assert!(!text.contains("chat/turnsLoaded"), "{text}");
    }
    assert!(!slow.seen.iter().any(|m| action_of(m, "chat/turnsLoaded")));
}
