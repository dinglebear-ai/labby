use super::*;

fn call(id: &str, status: &str) -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": id, "status": status})
}

fn becomes(id: &str, status: &str) -> Value {
    json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status,
        "content": [{"type": "content", "content": {"type": "text", "text": format!("{id} {status}")}}]})
}

/// `t1` runs with two tools open and is stopped, and the agent has not answered.
async fn stopped() -> Fixture {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(call("edit", "in_progress")).await;
    f.update(call("build", "in_progress")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 7}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f
}

/// Each tool call of the first turn, with its state.
fn tools(f: &Fixture) -> Vec<(String, String)> {
    let turn = &f.chat_state().turns[0];
    assert_eq!((turn.id.as_str(), turn.state), ("t1", TurnState::Cancelled));
    let of = |call: &ToolCallState| {
        let call = serde_json::to_value(call).unwrap();
        let field = |key: &str| call[key].as_str().unwrap().to_owned();
        (field("toolCallId"), field("status"))
    };
    tool_states(&turn.response_parts)
        .into_iter()
        .map(of)
        .collect()
}

fn states(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = |(id, state): &(&str, &str)| ((*id).to_owned(), (*state).to_owned());
    expected.iter().map(owned).collect()
}

#[tokio::test]
async fn a_stopped_turn_shows_what_its_tools_still_did() {
    let mut f = stopped().await;
    f.update(call("test", "in_progress")).await;
    f.update(call("never", "pending")).await;
    f.update(call("refused", "pending")).await;
    f.update(becomes("refused", "failed")).await;
    f.update(call("broken", "in_progress")).await;
    f.update(becomes("broken", "failed")).await;
    f.update(call("open", "in_progress")).await;
    f.update(becomes("edit", "completed")).await;
    // The stop ended this one.
    f.update(becomes("build", "failed")).await;
    f.update(becomes("test", "completed")).await;
    f.update(text_chunk("agent_message_chunk", "trailing"))
        .await;
    let cancelled = [("edit", "cancelled"), ("build", "cancelled")];
    assert_eq!(tools(&f), states(&cancelled), "the agent has not settled");
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(
        tools(&f),
        states(&[
            ("edit", "completed"),
            ("build", "cancelled"),
            ("test", "completed"),
            ("broken", "completed"),
            ("open", "cancelled"),
        ])
    );
    let chat = f.chat_state();
    let turn = serde_json::to_string(&chat.turns[0]).unwrap();
    assert!(turn.contains("edit completed"), "{turn}");
    assert!(!turn.contains("trailing"), "{turn}");
    assert_eq!(chat.turns[0].duration, Some(7));
    assert!(chat.active_turn.is_none());
}

#[tokio::test]
async fn a_stop_that_ended_every_tool_changes_nothing() {
    let mut f = stopped().await;
    f.update(becomes("edit", "failed")).await;
    f.update(becomes("build", "failed")).await;
    let before = f.chat_state().turns;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(f.chat_state().turns, before);
}

#[tokio::test]
async fn a_stopped_turn_is_shown_again_after_the_turn_that_follows_it() {
    let mut f = stopped().await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-19T00:00:01Z",
        "message": {"text": "again", "origin": {"kind": "user"}},
    }))
    .await;
    f.eventually(|f| f.chat_state().active_turn.is_some()).await;
    f.update(becomes("edit", "completed")).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    f.update(text_chunk("agent_message_chunk", "fresh")).await;
    let cancelled = [("edit", "cancelled"), ("build", "cancelled")];
    assert_eq!(tools(&f), states(&cancelled), "a turn runs");
    assert_eq!(f.chat_state().active_turn.unwrap().id, "t2");
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(
        tools(&f),
        states(&[("edit", "completed"), ("build", "cancelled")])
    );
    let ids: Vec<_> = f.chat_state().turns.into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["t1", "t2"]);
}

#[tokio::test]
async fn a_tool_that_was_done_before_the_stop_stays_as_it_was() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(call("edit", "in_progress")).await;
    f.update(becomes("edit", "completed")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 7}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    let before = f.chat_state().turns;
    f.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "edit", "title": "x"}))
        .await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(tools(&f), states(&[("edit", "completed")]));
    assert_eq!(f.chat_state().turns, before);
}

#[tokio::test]
async fn a_late_tool_keeps_what_the_person_was_asked() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.ask(
        5,
        "session/request_permission",
        json!({"toolCall": {"toolCallId": "edit", "title": "edit", "content": [
                {"type": "content", "content": {"type": "text", "text": "why it is needed"}}]},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
    )
    .await;
    f.dispatch(
        json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "edit",
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
    )
    .await;
    f.update(becomes("edit", "in_progress")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 7}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    let shown = |f: &Fixture| {
        serde_json::to_value(&f.chat_state().turns[0].response_parts[0]).unwrap()["toolCall"]
            .clone()
    };
    let before = shown(&f);
    f.update(becomes("edit", "completed")).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let after = shown(&f);
    assert_eq!(before["status"], "cancelled");
    assert_eq!(after["status"], "completed");
    assert_eq!(after["confirmed"], "user-action");
    let asked = after["invocationMessage"].to_string();
    assert!(asked.contains("why it is needed"), "{asked}");
    assert_eq!(after["invocationMessage"], before["invocationMessage"]);
}

#[tokio::test]
async fn a_message_that_waited_for_the_stopped_turn_outlives_the_agent() {
    let mut f = stopped().await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-19T00:00:01Z",
        "message": {"text": "again", "origin": {"kind": "user"}},
    }))
    .await;
    f.eventually(|f| f.chat_state().active_turn.is_some()).await;
    f.update(becomes("edit", "completed")).await;
    f.pump();
    f.mapper.events.send(exited(&f)).await.unwrap();
    let expected = states(&[("edit", "completed"), ("build", "cancelled")]);
    f.eventually(|f| tools(f) == expected).await;
    let chat = f.chat_state();
    assert_eq!(chat.turns[1].id, "t2");
    assert_eq!(chat.turns[1].state, TurnState::Error);
    assert_eq!(chat.status & 31, 2, "the chat still says that it failed");
    let kept = f.host.dispatcher().unsent_turn("ahp-session:/s1");
    assert_eq!(kept.as_deref(), Some("t2"));
}

#[tokio::test]
async fn the_plan_of_a_stopped_turn_stays_as_it_was() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({"sessionUpdate": "plan", "entries": [
        {"content": "first", "priority": "medium", "status": "in_progress"}]}))
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 7}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    let before = f.chat_state().turns;
    assert_eq!(tools(&f).len(), 1);
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(f.chat_state().turns, before);
}

#[tokio::test]
async fn a_stopped_turn_of_the_agents_own_shows_its_tools_once_the_agent_is_idle() {
    let mut f = Fixture::new().await;
    let state = crate::provider::AGENT_STATE_METHOD;
    f.notify(state, json!({"state": "running"})).await;
    f.update(call("edit", "pending")).await;
    let id = f.chat_state().active_turn.unwrap().id;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": id, "duration": 7}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f.update(becomes("edit", "completed")).await;
    let shown = |f: &Fixture| {
        serde_json::to_value(&f.chat_state().turns[0].response_parts[0]).unwrap()["toolCall"]
            .clone()
    };
    assert_eq!(shown(&f)["status"], "cancelled");
    f.notify(state, json!({"state": "idle", "stopReason": "cancelled"}))
        .await;
    assert_eq!(shown(&f)["status"], "completed");
    assert_eq!(shown(&f)["invocationMessage"], "edit");
}
