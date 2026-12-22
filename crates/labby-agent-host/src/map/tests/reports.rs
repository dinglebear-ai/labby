//! Token usage and session cursors.

use super::*;

fn tokens(model: Option<&str>, input: u64, output: u64) -> Value {
    let mut update = json!({"sessionUpdate": "token_usage", "usage": {
        "totalTokens": input + output, "inputTokens": input, "outputTokens": output,
        "cachedReadTokens": 1, "thoughtTokens": 2,
    }});
    if let Some(model) = model {
        update["model"] = json!(model);
    }
    update
}

fn session_meta(f: &Fixture, key: &str) -> Value {
    f.host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .and_then(|state| state.meta)
        .and_then(|meta| meta.get(key).cloned())
        .unwrap_or_default()
}

#[tokio::test]
async fn each_model_calls_tokens_add_up_once() {
    let mut f = Fixture::new().await;
    f.adapter.answer(
        "session/prompt",
        json!({"stopReason": "end_turn", "usage": {"totalTokens": 999, "inputTokens": 900, "outputTokens": 99}}),
    );
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(tokens(Some("big"), 10, 5)).await;
    f.update(
        json!({"sessionUpdate": "usage_update", "used": 7, "size": 100,
        "cumulativeUsage": {"totalTokens": 40}}),
    )
    .await;
    f.update(tokens(Some("small"), 3, 2)).await;
    f.update(tokens(Some("big"), 1, 1)).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let usage = serde_json::to_value(&f.chat_state().turns[0].usage).unwrap();
    assert_eq!(usage["inputTokens"], 14, "{usage}");
    assert_eq!(usage["outputTokens"], 8);
    assert_eq!(usage["cacheReadTokens"], 3);
    assert_eq!(usage["model"], "big");
    assert_eq!(usage["_meta"]["context"], json!({"used": 7, "size": 100}));
    assert_eq!(
        usage["_meta"]["cumulativeUsage"],
        json!({"totalTokens": 40})
    );
    assert_eq!(
        usage["_meta"]["tokenUsage"],
        json!([
            {"model": "big", "usage": {"totalTokens": 17, "inputTokens": 11, "outputTokens": 6, "cachedReadTokens": 2, "thoughtTokens": 4}},
            {"model": "small", "usage": {"totalTokens": 5, "inputTokens": 3, "outputTokens": 2, "cachedReadTokens": 1, "thoughtTokens": 2}},
        ])
    );
}

#[tokio::test]
async fn a_subagents_tokens_count_in_its_own_chat() {
    let f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    from_child(&f, "sub-1", says("busy")).await;
    from_child(&f, "sub-1", tokens(None, 10, 5)).await;
    announce(
        &f,
        "sub-1",
        json!({"state": {"state": "idle", "usage": {"totalTokens": 99, "inputTokens": 90, "outputTokens": 9}}}),
    )
    .await;
    let usage = serde_json::to_value(&worker(&f).turns[0].usage).unwrap();
    assert_eq!(usage["inputTokens"], 10, "{usage}");
    assert!(usage.get("model").is_none());
    assert!(f.chat_state().active_turn.is_none());
}

#[tokio::test]
async fn tokens_used_between_turns_open_none_and_still_reach_clients() {
    let f = Fixture::new().await;
    f.update(tokens(Some("big"), 10, 5)).await;
    assert!(f.chat_state().active_turn.is_none());
    assert_eq!(
        f.acp_meta()["params"]["update"]["sessionUpdate"],
        "token_usage"
    );
}

fn cursor(id: &str, message: &str) -> Value {
    json!({"sessionUpdate": "cursor_update", "cursorId": id, "capabilities": {"fork": {}},
        "anchor": {"type": "agent_message", "messageId": message, "position": "after"}})
}

fn message(id: &str, body: &str) -> Value {
    let mut chunk = says(body);
    chunk["messageId"] = json!(id);
    chunk
}

#[tokio::test]
async fn the_positions_an_agent_can_act_at_are_listed_with_their_turns() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(message("m1", "one")).await;
    f.update(cursor("c1", "m1")).await;
    f.update(cursor("c2", "elsewhere")).await;
    assert_eq!(
        session_meta(&f, "acpCursors"),
        json!([
            {"cursorId": "c1", "chat": f.chat, "turnId": "t1", "capabilities": {"fork": {}},
                "anchor": {"type": "agent_message", "messageId": "m1", "position": "after"}},
            {"cursorId": "c2", "chat": f.chat, "capabilities": {"fork": {}},
                "anchor": {"type": "agent_message", "messageId": "elsewhere", "position": "after"}},
        ])
    );
    // The anchor stays, and a cursor nothing takes is not listed.
    let mut moved = cursor("c1", "m9");
    moved["capabilities"] = json!({"fork": {}, "later": {}});
    f.update(moved).await;
    f.update(json!({"sessionUpdate": "cursor_update", "cursorId": "c2", "capabilities": null}))
        .await;
    let listed = session_meta(&f, "acpCursors");
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["anchor"]["messageId"], "m1");
    assert_eq!(listed[0]["capabilities"], json!({"fork": {}, "later": {}}));
    // A subagent's cursor of the same id is another one.
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    from_child(&f, "sub-1", message("m1", "two")).await;
    from_child(&f, "sub-1", cursor("c1", "m1")).await;
    let listed = session_meta(&f, "acpCursors");
    let child = worker(&f);
    assert_eq!(listed[1]["chat"], json!(child.resource));
    assert_eq!(listed[1]["turnId"], json!(child.active_turn.unwrap().id));
}

#[tokio::test]
async fn a_replay_names_the_cursors_anew_and_a_failed_one_keeps_them() {
    let f = Fixture::restored().await;
    f.update(cursor("old", "m0")).await;
    for (failed, left) in [(true, "old"), (false, "new")] {
        f.notify(HISTORY_STARTED_METHOD, json!({})).await;
        f.update(
            json!({"sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": {"type": "text", "text": "hello"}}),
        )
        .await;
        f.update(message("m1", "one")).await;
        let mut new = cursor("new", "u1");
        new["anchor"]["type"] = json!("user_message");
        f.update(new).await;
        assert_eq!(session_meta(&f, "acpCursors")[0]["cursorId"], "old");
        f.notify(
            HISTORY_LOADED_METHOD,
            if failed {
                json!({"failed": true})
            } else {
                json!({})
            },
        )
        .await;
        let listed = session_meta(&f, "acpCursors");
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
        assert_eq!(listed[0]["cursorId"], left);
    }
    let turn = f.chat_state().turns[0].id.clone();
    assert_eq!(session_meta(&f, "acpCursors")[0]["turnId"], json!(turn));
}

#[tokio::test]
async fn a_blank_suggestion_is_left_out_and_metadata_on_the_list_is_kept() {
    let f = Fixture::new().await;
    f.update(json!({"sessionUpdate": "prompt_suggestions_update", "_meta": {"vendor": 1}, "suggestions": [
        {"prompt": [{"type": "text", "text": " \n"}]},
        {"prompt": [{"type": "text", "text": "Go on"}]},
    ]}))
    .await;
    let shown = session_meta(&f, "acpSuggestions");
    assert_eq!(shown.as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(f.acp_meta()["params"]["update"]["_meta"]["vendor"], 1);
}
