//! What an update costs in a chat that holds a lot.

use std::time::{Duration, Instant};

use ahp_types::actions::StateAction;
use serde_json::{Value, json};

use super::{Client, host, ready_session};
use crate::host::Limits;

/// The shortest of a few tries, since another program can slow any of them.
fn fastest(tries: usize, mut work: impl FnMut()) -> Duration {
    let times = (0..tries).map(|_| {
        let start = Instant::now();
        work();
        start.elapsed()
    });
    times.min().unwrap()
}

/// Each update holds the host's lock, so one that read the whole chat would
/// hold up every session, longer with every message.
#[tokio::test]
async fn an_update_does_not_read_the_whole_chat() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let dispatcher = host.dispatcher();
    let send = |raw: Value| {
        let action: StateAction = serde_json::from_value(raw).unwrap();
        dispatcher.dispatch(&chat, action).unwrap();
    };
    let much = "a line of text\n".repeat(1000);
    let turns: Vec<Value> = (0..300)
        .map(|n| {
            json!({"id": format!("t{n}"), "startedAt": "2026-12-25T00:00:00Z",
                "message": {"text": "hi", "origin": {"kind": "user"}}, "state": "complete",
                "responseParts": [{"kind": "markdown", "id": "p", "content": much}]})
        })
        .collect();
    send(json!({"type": "chat/turnsLoaded", "turns": turns}));
    send(
        json!({"type": "chat/turnStarted", "turnId": "now", "startedAt": "2026-12-25T01:00:00Z",
        "message": {"text": "go on", "origin": {"kind": "agent"}}}),
    );
    // A call that is over, with as much output again.
    send(
        json!({"type": "chat/toolCallStart", "turnId": "now", "toolCallId": "c",
        "toolName": "run", "displayName": "Run"}),
    );
    send(
        json!({"type": "chat/toolCallReady", "turnId": "now", "toolCallId": "c",
        "invocationMessage": "Run", "confirmed": "not-needed"}),
    );
    send(
        json!({"type": "chat/toolCallComplete", "turnId": "now", "toolCallId": "c",
        "result": {"success": true, "pastTenseMessage": "Ran",
            "content": [{"type": "text", "text": much.repeat(300)}]}}),
    );
    send(json!({"type": "chat/responsePart", "turnId": "now",
        "part": {"kind": "markdown", "id": "m", "content": ""}}));

    let state = dispatcher.chat_state(&chat).unwrap();
    assert_eq!(state.turns.len(), 300);
    let whole = fastest(5, || drop(serde_json::to_value(&state).unwrap()));
    let update = fastest(50, || {
        send(json!({"type": "chat/delta", "turnId": "now", "partId": "m", "content": "word "}));
    });
    assert!(
        update * 4 < whole,
        "an update took {update:?}, and to read the whole chat takes {whole:?}"
    );
}
