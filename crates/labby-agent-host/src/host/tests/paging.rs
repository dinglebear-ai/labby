//! Chats a client opens with only their newest turns, and `fetchTurns`.

use ahp::reducers::apply_action_to_chat;
use ahp_types::actions::StateAction;
use ahp_types::state::ChatState;
use serde_json::{Value, json};

use super::{Client, TestHost, host, ready_session};
use crate::host::Limits;

const SESSION: &str = "ahp-session:/s1";

fn past(from: usize, to: usize) -> Value {
    (from..=to)
        .map(|n| {
            json!({"id": format!("t{n}"), "startedAt": "2026-12-25T00:00:00Z",
                "message": {"text": "hi", "origin": {"kind": "user"}}, "state": "error",
                "responseParts": [{"kind": "error", "id": "e", "resumable": true,
                    "error": {"errorType": "x", "message": "x"}}]})
        })
        .collect()
}

fn apply(host: &TestHost, chat: &str, actions: &[Value]) {
    let actions = actions.iter().cloned();
    let actions = actions.map(|raw| serde_json::from_value::<StateAction>(raw).unwrap());
    host.dispatcher().edit_chat(chat, |_| actions.collect());
}

/// A client's own copy of a chat, kept with the official reducer.
struct Copy {
    client: Client,
    chat: String,
    state: ChatState,
    /// The last `serverSeq` it knows.
    seq: u64,
}

impl Copy {
    async fn open(host: &TestHost, id: &str, chat: &str, view: Value) -> Self {
        let mut client = Client::new(host, "alice");
        client.initialize(id).await;
        let mut wants = json!({"channel": chat});
        if !view.is_null() {
            wants["view"] = json!({"turns": view});
        }
        let answer = client.call("subscribe", wants).await;
        let snapshot = &answer["result"]["snapshot"];
        let (state, seq) = (snapshot["state"].clone(), &snapshot["fromSeq"]);
        client.seen.clear();
        Self {
            client,
            chat: chat.to_owned(),
            state: serde_json::from_value(state).unwrap(),
            seq: seq.as_u64().unwrap(),
        }
    }

    /// Ask for something, and take in what came before the answer.
    async fn call(&mut self, method: &str, mut params: Value) -> Value {
        params["channel"] = json!(self.chat);
        let answer = self.client.call(method, params).await;
        for message in self.client.seen.drain(..) {
            let params = &message["params"];
            if message["method"] == "action" && params["channel"] == self.chat {
                let seq = params["serverSeq"].as_u64().unwrap();
                assert!(seq > self.seq, "{message}");
                self.seq = seq;
                let action = serde_json::from_value(params["action"].clone()).unwrap();
                apply_action_to_chat(&mut self.state, &action);
            }
        }
        answer
    }

    /// What it shows, once it has everything the host sent.
    async fn shown(&mut self) -> Vec<String> {
        self.call("completions", json!({"text": "", "offset": 0, "kind": "x"}))
            .await;
        let turns = self.state.turns.iter();
        turns.map(|turn| turn.id.clone()).collect()
    }

    async fn fetch(&mut self) -> Vec<String> {
        let cursor = self.state.turns_next_cursor.clone().unwrap();
        let answer = self.call("fetchTurns", json!({"cursor": cursor})).await;
        assert_eq!(answer["result"], json!({}), "{answer}");
        self.shown().await
    }
}

fn ids(from: usize, to: usize) -> Vec<String> {
    (from..=to).map(|n| format!("t{n}")).collect()
}

pub(super) async fn chat_of(count: usize) -> (TestHost, String, Client) {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, SESSION).await;
    if count > 0 {
        let loaded = json!({"type": "chat/turnsLoaded", "turns": past(1, count)});
        apply(&host, &chat, &[loaded]);
    }
    (host, chat, alice)
}

#[tokio::test]
async fn a_client_gets_old_turns_a_page_at_a_time() {
    let (host, chat, _alice) = chat_of(7).await;
    let mut whole = Copy::open(&host, "c2", &chat, Value::Null).await;
    assert_eq!(whole.shown().await, ids(1, 7));
    assert_eq!(whole.state.turns_next_cursor, None);
    let mut paged = Copy::open(&host, "c3", &chat, json!(3)).await;
    assert_eq!(paged.shown().await, ids(5, 7));
    let first = paged.state.turns_next_cursor.clone().unwrap();
    for cursor in ["nonsense", "t7"] {
        let refused = paged.call("fetchTurns", json!({"cursor": cursor})).await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
    }
    assert_eq!(paged.fetch().await, ids(2, 7));
    let used = paged.call("fetchTurns", json!({"cursor": first})).await;
    assert_eq!(used["error"]["code"], -32602, "{used}");
    assert_eq!(paged.fetch().await, ids(1, 7));
    assert_eq!(paged.state.turns_next_cursor, None);
    // Without a cursor it asks for what there is, if anything.
    for copy in [&mut paged, &mut whole] {
        let nothing = copy.call("fetchTurns", json!({})).await;
        assert_eq!(nothing["result"], json!({}));
        assert_eq!(copy.shown().await, ids(1, 7));
        let refused = copy.call("fetchTurns", json!({"cursor": "t1"})).await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
    }
    let mut none = Copy::open(&host, "c4", &chat, json!(0)).await;
    assert_eq!(none.shown().await, ids(1, 0));
    none.call("fetchTurns", json!({})).await;
    assert_eq!(none.shown().await, ids(1, 7));
}

#[tokio::test]
async fn a_history_read_later_comes_in_pages_too() {
    let (host, chat, _alice) = chat_of(0).await;
    let mut paged = Copy::open(&host, "c2", &chat, json!(3)).await;
    let mut whole = Copy::open(&host, "c3", &chat, Value::Null).await;
    let loaded = json!({"type": "chat/turnsLoaded", "turns": past(1, 7)});
    apply(&host, &chat, &[loaded.clone()]);
    assert_eq!(paged.shown().await, ids(5, 7));
    assert_eq!(whole.shown().await, ids(1, 7));
    assert_eq!(paged.fetch().await, ids(2, 7));
    // As when an agent did not go back.
    apply(&host, &chat, &[json!({"type": "chat/truncated"}), loaded]);
    assert_eq!(paged.shown().await, ids(5, 7));
    assert_eq!(whole.shown().await, ids(1, 7));
    assert_eq!(paged.fetch().await, ids(2, 7));
    assert_eq!(paged.fetch().await, ids(1, 7));
}

/// Turns can start and leave the window before the history above them is read.
#[tokio::test]
async fn a_history_read_above_hidden_turns_leaves_no_hole() {
    let (host, chat, _alice) = chat_of(0).await;
    let since = json!({"type": "chat/turnsLoaded", "turns": past(6, 7)});
    apply(&host, &chat, &[since]);
    let mut paged = Copy::open(&host, "c2", &chat, json!(1)).await;
    let loaded = json!({"type": "chat/turnsLoaded", "turns": past(1, 5)});
    apply(&host, &chat, &[loaded]);
    assert_eq!(paged.shown().await, ids(7, 7));
    for from in (1..=6).rev() {
        assert_eq!(paged.fetch().await, ids(from, 7));
    }
    assert_eq!(paged.state.turns_next_cursor, None);
}

#[tokio::test]
async fn a_client_that_subscribes_again_without_a_view_gets_everything() {
    let (host, chat, _alice) = chat_of(7).await;
    let mut copy = Copy::open(&host, "c2", &chat, json!(2)).await;
    let answer = copy.call("subscribe", json!({})).await;
    let snapshot = &answer["result"]["snapshot"];
    copy.state = serde_json::from_value(snapshot["state"].clone()).unwrap();
    assert_eq!(copy.shown().await, ids(1, 7));
    let cut = json!({"type": "chat/truncated", "turnId": "t3"});
    let loaded = json!({"type": "chat/turnsLoaded", "turns": past(1, 7)});
    apply(&host, &chat, &[cut]);
    assert_eq!(copy.shown().await, ids(1, 3));
    apply(&host, &chat, &[json!({"type": "chat/truncated"}), loaded]);
    assert_eq!(copy.shown().await, ids(1, 7));
    assert_eq!(copy.state.turns_next_cursor, None);
}

/// Only a chat has turns, so a view of anything else changes nothing.
#[tokio::test]
async fn a_view_of_a_session_does_not_stop_the_replay() {
    let (host, _chat, _alice) = chat_of(0).await;
    let mut client = Client::new(&host, "alice");
    client.initialize("c2").await;
    let wants = json!({"channel": SESSION, "view": {"turns": 3}});
    let seen = client.call("subscribe", wants).await["result"]["snapshot"]["fromSeq"].clone();
    drop(client);
    let mut again = Client::new(&host, "alice");
    let answer = again
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c2", "lastSeenServerSeq": seen,
                "subscriptions": [SESSION]}),
        )
        .await;
    assert_eq!(answer["result"]["type"], "replay", "{answer}");
}

/// A client that does not have the turn could not follow, and would go on with
/// another history than the host.
#[tokio::test]
async fn a_turn_that_an_action_names_is_sent_first() {
    let resume = json!({"type": "chat/turnResume", "turnId": "t7"});
    let cases = [
        (
            json!({"type": "chat/truncated", "turnId": "t3"}),
            2,
            ids(3, 3),
        ),
        (
            json!({"type": "chat/truncated", "turnId": "t6"}),
            2,
            ids(6, 6),
        ),
        (json!({"type": "chat/truncated"}), 2, ids(1, 0)),
        (resume, 0, ids(1, 0)),
    ];
    for (named, view, left) in cases {
        let (host, chat, _alice) = chat_of(7).await;
        let mut paged = Copy::open(&host, "c2", &chat, json!(view)).await;
        apply(&host, &chat, &[named.clone()]);
        assert_eq!(paged.shown().await, left, "{named}");
        let now = host.dispatcher().chat_state(&chat).unwrap();
        assert_eq!(paged.state.active_turn, now.active_turn, "{named}");
        while paged.state.turns_next_cursor.is_some() {
            paged.fetch().await;
        }
        assert_eq!(paged.state.turns, now.turns, "{named}");
    }
}

#[tokio::test]
async fn a_client_that_reconnects_keeps_its_view() {
    let (host, chat, _alice) = chat_of(7).await;
    let mut paged = Client::new(&host, "alice");
    paged.initialize("c2").await;
    let wants = json!({"channel": chat, "view": {"turns": 3}});
    let seen = paged.call("subscribe", wants).await["result"]["snapshot"]["fromSeq"].clone();
    drop(paged);
    let mut again = Client::new(&host, "alice");
    let answer = again
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c2", "lastSeenServerSeq": seen,
                "subscriptions": [chat]}),
        )
        .await;
    assert_eq!(answer["result"]["type"], "snapshot", "{answer}");
    let state = &answer["result"]["snapshots"][0]["state"];
    assert_eq!(state["turns"].as_array().unwrap().len(), 3);
    assert_eq!(state["turnsNextCursor"], "t4");
    let params = json!({"channel": chat, "cursor": "t4"});
    assert_eq!(again.call("fetchTurns", params).await["result"], json!({}));
}

#[tokio::test]
async fn another_owner_cannot_page_a_chat() {
    let (host, chat, _alice) = chat_of(7).await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c9").await;
    let answer = bob.call("fetchTurns", json!({"channel": chat})).await;
    assert!(answer["error"].is_object(), "{answer}");
}
