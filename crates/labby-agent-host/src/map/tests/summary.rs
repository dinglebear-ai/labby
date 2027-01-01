//! The notices and usage a session has ready for every app.

use super::*;

impl Fixture {
    fn summary(&self) -> Value {
        let uri = self.host.dispatcher().session_uri(&self.session);
        let meta = self.host.dispatcher().session_state(&uri).unwrap().meta;
        meta.and_then(|meta| meta.get("labby").cloned())
            .unwrap_or_default()
    }

    fn notices(&self) -> Vec<String> {
        let all = self.summary()["notices"].as_array().cloned();
        let text = |one: Value| one["text"].as_str().unwrap().to_owned();
        all.unwrap_or_default().into_iter().map(text).collect()
    }
}

/// An answer as Claude's adapter gives it: the cache is beside the input.
fn answer() -> Value {
    json!({"stopReason": "end_turn", "usage": {"totalTokens": 135, "inputTokens": 10,
        "cachedReadTokens": 100, "cachedWriteTokens": 20, "outputTokens": 5}})
}

#[tokio::test]
async fn a_sessions_usage_adds_up_as_its_turns_go() {
    let mut f = Fixture::new().await;
    assert_eq!(f.summary(), Value::Null);
    f.update(json!({"sessionUpdate": "usage_update", "used": 7, "size": 100}))
        .await;
    assert_eq!(
        f.summary()["usage"],
        json!({"context": {"used": 7, "size": 100}})
    );
    for (turn, input) in [("t1", 130), ("t2", 260)] {
        f.adapter.answer("session/prompt", answer());
        f.start_turn(turn).await;
        f.update(
            json!({"sessionUpdate": "usage_update", "used": 50, "size": 100,
            "cost": {"amount": 0.5, "currency": "USD"}}),
        )
        .await;
        f.feed_answer(PROMPT_RESULT_METHOD).await;
        let used = f.summary()["usage"].clone();
        assert_eq!(used["input"], input, "{used}");
        assert_eq!(used["context"]["used"], 50);
        assert_eq!(used["cost"]["amount"], 0.5);
    }
    // What the agent said stays as it was.
    let turn = serde_json::to_value(&f.chat_state().turns[0].usage).unwrap();
    assert_eq!(turn["inputTokens"], 10);
    assert_eq!(f.summary().get("notices"), None);
}

#[tokio::test]
async fn a_sessions_notices_are_the_ones_worth_reading() {
    let f = Fixture::new().await;
    f.update(text_chunk("user_message_chunk", "hello")).await;
    f.notify("session/status", json!({"status": "saved"})).await;
    f.notify("made/up", json!({})).await;
    // The chat shows this one as a turn.
    f.update(json!({"sessionUpdate": "notice", "severity": "info", "title": "Idle"}))
        .await;
    assert_eq!(f.summary(), Value::Null);
    f.notify("session/status", json!({"status": "open"})).await;
    f.notify("made/up", json!({"message": "Words"})).await;
    f.notify("made/up", json!({"message": "Words"})).await;
    assert_eq!(
        f.notices(),
        [
            "Another program has this session open too.",
            "made/up: Words"
        ]
    );
    assert_eq!(f.acp_meta()["method"], "made/up");
    let first = f.summary()["notices"][0].clone();
    assert!(first["id"].is_string() && first["at"].is_string());
    assert_eq!(first["level"], "info");
}

#[tokio::test]
async fn a_login_that_ends_is_told_until_it_works_again() {
    let f = Fixture::new().await;
    // This session has asked for no login, so the process's is not its own.
    f.notify("auth/status_update", json!({"state": "unauthenticated"}))
        .await;
    assert_eq!(f.summary(), Value::Null);
    for (state, told) in [
        ("authenticated", 0),
        ("unauthenticated", 1),
        ("authenticated", 0),
    ] {
        f.notify("auth/status", json!({"state": state})).await;
        assert_eq!(f.notices().len(), told, "{state}");
    }
    // The process has sessions of another owner now.
    f.notify("auth/status", json!({"state": "unauthenticated"}))
        .await;
    f.notify("auth/status", Value::Null).await;
    assert_eq!(f.summary(), Value::Null);
    let quota = json!({"pools": [{"poolId": "plan", "meters": [
        {"meterId": "five_hour", "usedPercent": 12.5, "window": "PT5H"}]}]});
    f.notify("quota/status", quota).await;
    let limits = json!([{"window": "PT5H", "used_percent": 12.5}]);
    assert_eq!(f.summary()["usage"]["limits"], limits);
}

#[tokio::test]
async fn what_the_chat_shows_or_a_history_repeats_is_no_notice() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "compaction_update", "compactionId": "c",
        "status": "failed", "_meta": {"odd": 1}}),
    )
    .await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(f.notices(), [""; 0]);
    let picture = json!({"sessionUpdate": "agent_message_chunk",
        "content": {"type": "image", "data": "", "mimeType": "image/png"}});
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "hi")).await;
    f.update(picture.clone()).await;
    f.ask(
        7,
        "elicitation/create",
        json!({"sessionId": "acp-s1", "mode": "form",
        "message": "Which?", "requestedSchema": {"type": "object",
            "properties": {"a": {"type": "string"}}}}),
    )
    .await;
    assert_eq!(f.acp_meta()["method"], "elicitation/create");
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.notices(), [""; 0]);
    f.update(picture).await;
    assert_eq!(
        f.notices(),
        ["The agent sent a picture that this chat cannot show."]
    );
}

/// A chat cut back has the context of the turn it ends with.
#[tokio::test]
async fn a_chat_cut_back_forgets_the_context_of_what_is_gone() {
    let mut f = Fixture::new().await;
    for (turn, used) in [("t1", 20), ("t2", 60)] {
        f.adapter.answer("session/prompt", answer());
        f.start_turn(turn).await;
        f.update(json!({"sessionUpdate": "usage_update", "used": used, "size": 100}))
            .await;
        f.feed_answer(PROMPT_RESULT_METHOD).await;
    }
    f.update(json!({"sessionUpdate": "usage_update", "used": 70, "size": 100}))
        .await;
    assert_eq!(f.summary()["usage"]["context"]["used"], 70);
    let cut = json!({"type": "chat/truncated", "turnId": "t1"});
    f.host
        .dispatcher()
        .dispatch(&f.chat, serde_json::from_value(cut).unwrap())
        .unwrap();
    assert_eq!(f.chat_state().turns.len(), 1);
    let usage = f.summary()["usage"].clone();
    assert_eq!(usage["context"]["used"], 20, "{usage}");
    assert_eq!(usage["input"], 130, "{usage}");
}

/// Whatever the agent said since, a history that shows was read.
#[tokio::test]
async fn a_history_that_shows_takes_back_that_it_could_not_be_read() {
    let f = Fixture::new().await;
    let failed = json!({"method": "session/load", "error": "busy"});
    crate::map::pass_through(&f.host.dispatcher(), &f.session, failed);
    f.notify("made/up", json!({"message": "Words"})).await;
    assert_eq!(f.notices().len(), 2);
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "hi")).await;
    f.update(text_chunk("agent_message_chunk", "hello")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns.len(), 1);
    assert_eq!(f.notices(), ["made/up: Words"]);
}
