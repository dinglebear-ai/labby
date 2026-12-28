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
async fn a_final_model_name_never_relabels_streamed_model_overflow() {
    let mut f = Fixture::new().await;
    f.adapter.answer("session/prompt",
        json!({"stopReason": "end_turn", "_meta": {"quota": {"model_usage": [{"model": "final-model"}]}}}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    for i in 0..17 {
        f.update(tokens(Some(&format!("model-{i}")), 1, 2)).await;
    }
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let usage = serde_json::to_value(&f.chat_state().turns[0].usage).unwrap();
    assert_eq!(usage["inputTokens"], 17);
    assert_eq!(usage["outputTokens"], 34);
    assert_eq!(usage["cacheReadTokens"], 17);
    let rows = usage["_meta"]["tokenUsage"].as_array().unwrap();
    assert_eq!(rows.len(), 16);
    for (i, row) in rows[..15].iter().enumerate() {
        assert_eq!(row["model"], json!(format!("model-{i}")));
        assert_eq!(row["usage"]["inputTokens"], 1);
    }
    assert_eq!(rows[15]["model"], Value::Null);
    assert_eq!(rows[15]["usage"]["inputTokens"], 2);
    assert_eq!(rows[15]["usage"]["outputTokens"], 4);
    assert_eq!(rows[15]["usage"]["cachedReadTokens"], 2);
}

#[tokio::test]
async fn a_final_model_name_does_not_guess_the_unnamed_part_of_mixed_usage() {
    let mut f = Fixture::new().await;
    f.adapter.answer("session/prompt",
        json!({"stopReason": "end_turn", "_meta": {"quota": {"model_usage": [{"model": "final-model"}]}}}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(tokens(None, 10, 5)).await;
    f.update(tokens(Some("known"), 3, 2)).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let usage = serde_json::to_value(&f.chat_state().turns[0].usage).unwrap();
    assert_eq!(usage["inputTokens"], 13);
    assert_eq!(usage["outputTokens"], 7);
    let rows = usage["_meta"]["tokenUsage"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["model"], Value::Null);
    assert_eq!(rows[0]["usage"]["inputTokens"], 10);
    assert_eq!(rows[1]["model"], "known");
    assert_eq!(rows[1]["usage"]["inputTokens"], 3);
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

/// `createChat` forks at a turn, so a cursor says which one a copy ends at.
#[tokio::test]
async fn a_cursor_names_the_last_turn_of_a_copy_made_there() {
    let f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for (asked, answered) in [("u1", "m1"), ("u2", "m2")] {
        let mut user = message(asked, "hello");
        user["sessionUpdate"] = json!("user_message_chunk");
        f.update(user).await;
        f.update(message(answered, "hi")).await;
    }
    let mut before = cursor("before", "u2");
    before["anchor"] = json!({"type": "user_message", "messageId": "u2", "position": "before"});
    f.update(before).await;
    f.update(cursor("after", "m2")).await;
    let mut other = cursor("other", "m2");
    other["capabilities"] = json!({"later": {}});
    f.update(other).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let turns = f.chat_state().turns;
    let listed = session_meta(&f, "acpCursors");
    assert_eq!(
        listed[0]["fork"],
        json!({"turnId": turns[0].id}),
        "{listed}"
    );
    assert_eq!(
        listed[1]["fork"],
        json!({"turnId": turns[1].id}),
        "{listed}"
    );
    assert!(listed[2].get("fork").is_none(), "{listed}");
}

/// The agent's own record has what the host put ahead of a side chat's first
/// message; the person did not write that.
#[tokio::test]
async fn a_replayed_side_chat_shows_what_the_person_wrote() {
    let f = Fixture::restored().await;
    let source = f.chat_state();
    let mut source = serde_json::to_value(source).unwrap();
    source["turns"] = json!([{"id": "t1", "state": "complete",
        "message": {"text": "secret plan", "origin": {"kind": "user"}},
        "responseParts": []}]);
    let source = serde_json::from_value(source).unwrap();
    let context = crate::side_chat::context(&source, "t1", None).unwrap();
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for text in [context.as_str(), "    what is it?"] {
        let mut chunk = message("u1", text);
        chunk["sessionUpdate"] = json!("user_message_chunk");
        f.update(chunk).await;
    }
    f.update(message("m1", "A plan.")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns[0].message.text, "    what is it?");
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

#[tokio::test]
async fn a_resumed_turn_keeps_the_tokens_it_used_before() {
    for by_call in [true, false] {
        let mut f = Fixture::new().await;
        f.adapter.hold_prompts();
        f.start_turn("t1").await;
        f.update(tokens(Some("big"), 1000, 100)).await;
        let failed = json!({
            "type": "chat/error", "turnId": "t1", "duration": 1,
            "part": {"kind": "error", "error": {"errorType": "providerExited", "message": "gone"}, "resumable": true},
        });
        f.host
            .dispatcher()
            .dispatch(&f.chat, serde_json::from_value(failed).unwrap())
            .unwrap();
        f.feed(ProviderEvent::Exited {
            session_id: f.session.clone(),
            reason: "gone".into(),
        })
        .await;
        f.adapter.answer(
            "session/prompt",
            json!({"stopReason": "end_turn", "usage": {"totalTokens": 6, "inputTokens": 5, "outputTokens": 1}}),
        );
        f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
            .await;
        f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
            .await;
        if by_call {
            f.update(tokens(Some("big"), 5, 1)).await;
        }
        f.adapter.release_prompt();
        f.adapter.release_prompt();
        while f
            .feed_answer(PROMPT_RESULT_METHOD)
            .await
            .get("result")
            .is_none()
        {}
        f.eventually(|f| f.chat_state().active_turn.is_none()).await;
        let usage = serde_json::to_value(&f.chat_state().turns[0].usage).unwrap();
        assert_eq!(usage["inputTokens"], 1005, "{usage}");
        assert_eq!(usage["outputTokens"], 101);
        let split = &usage["_meta"]["tokenUsage"][0]["usage"]["inputTokens"];
        assert_eq!(*split, if by_call { 1005 } else { 1000 });
    }
}

#[tokio::test]
async fn a_steered_prompts_total_is_not_added_to_its_calls() {
    let mut f = Fixture::new().await;
    f.adapter.answer(
        "session/prompt",
        json!({"stopReason": "end_turn", "usage": {"totalTokens": 999, "inputTokens": 900, "outputTokens": 99}}),
    );
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(tokens(Some("big"), 10, 5)).await;
    f.dispatch(pending("steering", "p1", "also this")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert_eq!(chat.turns.len(), 2);
    let usage = serde_json::to_value(&chat.turns[1].usage).unwrap();
    assert!(usage.get("inputTokens").is_none(), "{usage}");
}

#[tokio::test]
async fn totals_sent_between_turns_reach_clients() {
    let f = Fixture::new().await;
    f.update(
        json!({"sessionUpdate": "usage_update", "used": 7, "size": 100,
        "cumulativeUsage": {"totalTokens": 40}}),
    )
    .await;
    assert!(f.chat_state().active_turn.is_none());
    assert_eq!(
        f.acp_meta()["params"]["update"]["cumulativeUsage"]["totalTokens"],
        40
    );
}

#[tokio::test]
async fn clearing_old_cursors_leaves_the_usable_ones() {
    let f = Fixture::new().await;
    for n in 1..=100 {
        f.update(cursor(&format!("c{n}"), "m")).await;
    }
    for n in (1..=36).chain(80..=93) {
        f.update(json!({"sessionUpdate": "cursor_update", "cursorId": format!("c{n}"), "capabilities": null}))
            .await;
    }
    let listed = session_meta(&f, "acpCursors");
    assert_eq!(listed.as_array().unwrap().len(), 50);
    assert_eq!(listed[0]["cursorId"], "c37");
    // New ones take the place of the cleared, not of older usable ones.
    for n in 101..=114 {
        f.update(cursor(&format!("c{n}"), "m")).await;
    }
    let listed = session_meta(&f, "acpCursors");
    assert_eq!(listed.as_array().unwrap().len(), 64);
    assert_eq!(listed[0]["cursorId"], "c37");
}

#[tokio::test]
async fn cursors_outlive_the_agent_process() {
    let f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    from_child(&f, "sub-1", cursor("c1", "m1")).await;
    let chat = worker(&f).resource;
    let exit = || ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "gone".into(),
    };
    f.feed(exit()).await;
    // This one stops in the middle of naming them again.
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.feed(exit()).await;
    f.update(cursor("c2", "m2")).await;
    let listed = session_meta(&f, "acpCursors");
    assert_eq!(listed.as_array().unwrap().len(), 2, "{listed}");
    assert_eq!(listed[0]["chat"], json!(chat));
}

#[tokio::test]
async fn a_replayed_message_can_quote_the_side_chat_tags() {
    let f = Fixture::restored().await;
    let text = "<labby-source-chat>example</labby-source-chat> what does this mean?";
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    let mut chunk = message("u1", text);
    chunk["sessionUpdate"] = json!("user_message_chunk");
    f.update(chunk).await;
    f.update(message("m1", "It is an example.")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns[0].message.text, text);
}
