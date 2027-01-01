//! Turns from clients whose clock is wrong. A turn keeps the time its client
//! gave it; what the host puts in order or measures goes by its own clock.

use super::*;

const AHEAD: &str = "2090-01-01T00:00:00Z";
const BEHIND: &str = "1990-01-01T00:00:00Z";
const BOTH: [&str; 2] = ["ahp-session:/modes-ahead", "ahp-session:/modes-behind"];

fn turn_at(id: &str, at: &str, text: &str) -> Value {
    let mut start = turn(id);
    start["startedAt"] = json!(at);
    start["message"]["text"] = json!(text);
    start
}

fn dispatch(host: &TestHost, chat: &str, action: Value) {
    let action = serde_json::from_value(action).unwrap();
    host.dispatcher().dispatch(chat, action).unwrap();
}

/// The owner's sessions as listed, with when each last changed.
async fn listed(client: &mut Client) -> Vec<(String, jiff::Timestamp)> {
    let list = json!({"channel": "ahp-root://"});
    let list = client.call("listSessions", list).await;
    let items = list["result"]["items"].as_array().unwrap().iter();
    items
        .map(|item| {
            let uri = item["resource"].as_str().unwrap().to_owned();
            (uri, item["modifiedAt"].as_str().unwrap().parse().unwrap())
        })
        .collect()
}

/// Whether the list has these sessions in this order, all changed since `from`.
async fn lists(client: &mut Client, order: [&str; 2], from: jiff::Timestamp) {
    let items = listed(client).await;
    let uris: Vec<&str> = items.iter().map(|(uri, _)| uri.as_str()).collect();
    assert_eq!(uris, order, "{items:?}");
    let now = jiff::Timestamp::now();
    assert!(
        items.iter().all(|(_, at)| (from..=now).contains(at)),
        "{items:?}"
    );
}

#[tokio::test]
async fn sessions_are_listed_by_the_hosts_clock() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let mut chats = Vec::new();
    for uri in BOTH {
        let chat = ready_session(&mut alice, uri).await;
        alice.call("subscribe", json!({"channel": chat})).await;
        chats.push(chat);
    }
    let [ahead, behind] = BOTH;
    {
        // Each session's agent offers other settings.
        let dispatcher = host.dispatcher();
        let mut core = dispatcher.lock();
        for uri in BOTH {
            let config = &mut core.sessions.get_mut(uri).unwrap().state.config;
            let properties = &mut config.as_mut().unwrap().schema.properties;
            let mode = properties["mode"].clone();
            properties.insert(uri.to_owned(), mode);
        }
    }
    let offers = |uri: &str| {
        let dispatcher = host.dispatcher();
        let core = dispatcher.lock();
        core.offered_settings(&OwnerId::new("alice"), ProviderKind::Claude, None)
            .contains_key(uri)
    };

    // While the turns run, and once they ended.
    let from = jiff::Timestamp::now();
    alice
        .dispatch(&chats[0], 1, turn_at("a1", AHEAD, "hold\n"))
        .await;
    alice
        .dispatch(&chats[1], 2, turn_at("b1", BEHIND, "hold\n"))
        .await;
    let started = |id: &'static str| {
        move |m: &Value| action_of(m, "chat/turnStarted") && m["params"]["action"]["turnId"] == id
    };
    let echoed = alice.wait(started("a1")).await;
    assert_eq!(echoed["params"]["action"]["startedAt"], AHEAD);
    alice.wait(started("b1")).await;
    lists(&mut alice, [behind, ahead], from).await;
    assert!(offers(behind));

    let from = jiff::Timestamp::now();
    let done = |id: &str| json!({"type": "chat/turnCancelled", "turnId": id, "duration": 5});
    dispatch(&host, &chats[1], done("b1"));
    dispatch(&host, &chats[0], done("a1"));
    lists(&mut alice, [ahead, behind], from).await;
    assert!(offers(ahead));

    // So says the session's catalog. The chat itself has what every client
    // makes of its turns.
    let session = alice.call("subscribe", json!({"channel": ahead})).await;
    let chat = alice.call("subscribe", json!({"channel": chats[0]})).await;
    let chat = &chat["result"]["snapshot"]["state"];
    let session = &session["result"]["snapshot"]["state"];
    let at = session["chats"][0]["modifiedAt"].as_str().unwrap();
    assert!(at.parse::<jiff::Timestamp>().unwrap() >= from, "{at}");
    assert_eq!(chat["turns"][0]["startedAt"], AHEAD);
}

#[tokio::test]
async fn a_resumed_turn_changes_its_session_when_it_ends() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let ahead = ready_session(&mut alice, BOTH[0]).await;
    alice.call("subscribe", json!({"channel": ahead})).await;
    alice
        .dispatch(&ahead, 1, turn_at("a1", AHEAD, "fail"))
        .await;
    alice.wait(|m| action_of(m, "chat/error")).await;
    let resume = json!({"type": "chat/turnResume", "turnId": "a1"});
    alice.dispatch(&ahead, 2, resume).await;
    alice.wait(|m| action_of(m, "chat/turnResume")).await;
    let from = jiff::Timestamp::now();
    let done = json!({"type": "chat/turnComplete", "turnId": "a1", "duration": 5});
    dispatch(&host, &ahead, done);
    ready_session(&mut alice, BOTH[1]).await;
    lists(&mut alice, [BOTH[1], BOTH[0]], from).await;
}

#[tokio::test]
async fn a_turn_the_host_ends_lasted_since_it_arrived() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    for (uri, at) in BOTH.into_iter().zip([AHEAD, BEHIND]) {
        let chat = ready_session(&mut alice, uri).await;
        alice.call("subscribe", json!({"channel": chat})).await;
        alice.dispatch(&chat, 1, turn_at("t1", at, "hold\n")).await;
        let of = |m: &Value, kind| action_of(m, kind) && m["params"]["channel"] == chat;
        alice.wait(|m| of(m, "chat/turnStarted")).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        host.dispatcher().lock().exited(uri, "gone");
        let ended = alice.wait(|m| of(m, "chat/error")).await;
        let took = ended["params"]["action"]["duration"].as_i64().unwrap();
        assert!((30..60_000).contains(&took), "{at}: {took}");
    }
}
