//! `moveChat`: a chat changes place or session as a whole, its agent runs on,
//! and a refused move changes nothing.

use super::*;

const S1: &str = "ahp-session:/s1";
const S2: &str = "ahp-session:/s2";
const TWO: &str = "ahp-chat:/two";

async fn state(client: &mut Client, uri: &str) -> Value {
    let answer = client.call("subscribe", json!({"channel": uri})).await;
    assert!(answer.get("error").is_none(), "{answer}");
    answer["result"]["snapshot"]["state"].clone()
}

async fn catalog(client: &mut Client, session: &str) -> Vec<String> {
    state(client, session).await["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| chat["resource"].as_str().unwrap().to_owned())
        .collect()
}

async fn add(client: &mut Client, session: &str, chat: &str, more: Value) {
    let mut params = json!({"channel": session, "chat": chat});
    for (key, value) in more.as_object().unwrap() {
        params[key] = value.clone();
    }
    let answer = client.call("createChat", params).await;
    assert!(answer.get("error").is_none(), "{answer}");
}

async fn go(client: &mut Client, chat: &str, destination: Value) -> Value {
    client
        .call(
            "moveChat",
            json!({"channel": chat, "destination": destination}),
        )
        .await
}

fn into(session: &str) -> Value {
    json!({"kind": "session", "session": session})
}

fn behind(session: &str, after: &str) -> Value {
    json!({"kind": "session", "session": session, "after": after})
}

/// The types of the actions seen on CHANNEL since AT.
fn actions(client: &Client, at: usize, channel: &str) -> Vec<String> {
    client.seen[at..]
        .iter()
        .filter(|m| m["method"] == "action" && m["params"]["channel"] == channel)
        .map(|m| m["params"]["action"]["type"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_chat_changes_its_place() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let first = ready_session(&mut alice, S1).await;
    add(&mut alice, S1, TWO, json!({})).await;
    add(&mut alice, S1, "ahp-chat:/three", json!({})).await;
    let at = alice.seen.len();
    let moved = go(&mut alice, TWO, into(S1)).await;
    assert_eq!(moved["result"], json!({"session": S1}), "{moved}");
    assert_eq!(actions(&alice, at, S1), ["session/chatsReordered"]);
    assert_eq!(
        catalog(&mut alice, S1).await,
        [TWO, first.as_str(), "ahp-chat:/three"]
    );
    go(&mut alice, TWO, behind(S1, "ahp-chat:/three")).await;
    assert_eq!(
        catalog(&mut alice, S1).await,
        [first.as_str(), "ahp-chat:/three", TWO]
    );
    // Where it is already: nothing to tell.
    let at = alice.seen.len();
    let same = go(&mut alice, TWO, behind(S1, "ahp-chat:/three")).await;
    assert_eq!(same["result"]["session"], S1);
    assert_eq!(actions(&alice, at, S1).len(), 0);
}

#[tokio::test]
async fn a_chat_goes_on_in_another_session() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    let other = ready_session(&mut alice, S2).await;
    add(&mut alice, S1, TWO, json!({"title": "Second"})).await;
    state(&mut alice, TWO).await;
    let mut working = turn("t1");
    working["message"]["text"] = json!("keep going");
    alice.dispatch(TWO, 1, working).await;
    alice.wait(|m| action_of(m, "chat/turnStarted")).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let before = provider.calls();
    let at = alice.seen.len();

    let moved = go(&mut alice, TWO, behind(S2, &other)).await;
    assert_eq!(moved["result"], json!({"session": S2}), "{moved}");
    // Everything is told before the answer.
    assert!(actions(&alice, at, S1).contains(&"session/chatRemoved".to_owned()));
    assert!(actions(&alice, at, S2).contains(&"session/chatAdded".to_owned()));
    let told = alice.seen[at..]
        .iter()
        .find(|m| action_of(m, "chat/moved"))
        .unwrap();
    assert_eq!(told["params"]["channel"], TWO);
    assert_eq!(told["params"]["action"]["session"], S2);
    assert_eq!(catalog(&mut alice, S1).await.len(), 1);
    assert_eq!(catalog(&mut alice, S2).await, [other.as_str(), TWO]);
    let chat = state(&mut alice, TWO).await;
    assert_eq!(chat["activeTurn"]["id"], "t1");
    assert_eq!(chat["title"], "Second");
    assert_eq!(chat["origin"], json!({"kind": "user"}));
    assert_eq!(chat["movable"], true);
    // The agent never noticed.
    assert_eq!(provider.calls(), before);

    // It no longer goes with the session it was in.
    alice.call("disposeSession", json!({"channel": S1})).await;
    provider_saw(&provider, "close s1").await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    state(&mut alice, TWO).await;
    let again = Host::new(
        Limits::default(),
        store,
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut later = Client::new(&again, "alice");
    later.initialize("c1").await;
    assert_eq!(catalog(&mut later, S2).await, [other.as_str(), TWO]);
}

#[tokio::test]
async fn a_chat_becomes_a_session_of_its_own() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    let more = json!({"title": "Second", "provider": "codex"});
    add(&mut alice, S1, TWO, more).await;
    state(&mut alice, TWO).await;
    let at = alice.seen.len();
    let moved = go(&mut alice, TWO, json!({"kind": "newSession"})).await;
    let new = moved["result"]["session"].as_str().unwrap().to_owned();
    assert_ne!(new, S1);
    let added = alice.seen[at..]
        .iter()
        .find(|m| m["method"] == "root/sessionAdded")
        .unwrap();
    assert_eq!(added["params"]["summary"]["resource"], new);
    assert_eq!(added["params"]["summary"]["defaultChat"], TWO);
    assert!(actions(&alice, at, TWO).contains(&"chat/movableChanged".to_owned()));
    let session = state(&mut alice, &new).await;
    assert_eq!(session["title"], "Second");
    assert_eq!(session["provider"], "codex");
    assert_eq!(session["lifecycle"], "ready");
    let chat = state(&mut alice, TWO).await;
    assert_eq!(chat["movable"], false);
    // The same agent as its session now.
    assert!(chat.get("provider").is_none(), "{chat}");
    assert_eq!(catalog(&mut alice, S1).await.len(), 1);
    // The first chat of a session stays with it.
    let refused = go(&mut alice, TWO, into(S1)).await;
    assert!(refused.get("error").is_some(), "{refused}");
    // It is a session like any other.
    alice.dispatch(TWO, 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    alice.call("disposeSession", json!({"channel": S1})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let again = Host::new(
        Limits::default(),
        store,
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut later = Client::new(&again, "alice");
    later.initialize("c1").await;
    assert_eq!(state(&mut later, &new).await["defaultChat"], TWO);
    assert!(state(&mut later, TWO).await["movable"] != true);
}

#[tokio::test]
async fn a_refused_move_changes_nothing() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let first = ready_session(&mut alice, S1).await;
    let other = ready_session(&mut alice, S2).await;
    let elsewhere = json!({"channel": "ahp-session:/s3", "provider": "claude",
        "workingDirectories": ["file:///srv/other"]});
    alice.call("createSession", elsewhere).await;
    while state(&mut alice, "ahp-session:/s3").await["lifecycle"] != "ready" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    ready_session(&mut bob, "ahp-session:/bobs").await;
    add(&mut alice, S1, TWO, json!({})).await;
    let before = catalog(&mut alice, S1).await;
    let at = alice.seen.len();
    for (chat, destination) in [
        (first.as_str(), into(S2)),
        (first.as_str(), json!({"kind": "newSession"})),
        ("ahp-chat:/none", into(S2)),
        (TWO, into("ahp-session:/none")),
        (TWO, into("ahp-session:/bobs")),
        (TWO, into("ahp-session:/s3")),
        (TWO, behind(S1, TWO)),
        (TWO, behind(S1, &other)),
        (TWO, behind(S2, &first)),
        (TWO, json!({"kind": "odd"})),
    ] {
        let answer = go(&mut alice, chat, destination.clone()).await;
        assert!(answer["error"]["message"].is_string(), "{destination}");
    }
    let stolen = go(&mut bob, TWO, into("ahp-session:/bobs")).await;
    assert!(stolen.get("error").is_some(), "{stolen}");
    assert_eq!(actions(&alice, at, S1).len(), 0);
    assert_eq!(catalog(&mut alice, S1).await, before);
}
