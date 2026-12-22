use super::*;

fn running() -> Value {
    json!({"state": {"state": "running"}})
}

fn call(id: &str, status: &str) -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "Run", "status": status})
}

async fn ask_permission(f: &Fixture, id: i64, session: &str, call: &str) {
    f.ask(
        id,
        "session/request_permission",
        json!({"sessionId": session, "toolCall": {"toolCallId": call, "title": "Run"},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
    )
    .await;
}

async fn allow(f: &mut Fixture, chat: &str, turn: &str, call: &str) {
    f.dispatch_on(
        chat,
        json!({"type": "chat/toolCallConfirmed", "turnId": turn, "toolCallId": call,
            "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
    )
    .await;
}

fn active(chat: &ChatState) -> String {
    chat.active_turn.as_ref().unwrap().id.clone()
}

/// Feed quiet checks until `done`, at most a few.
async fn quiet_until(f: &mut Fixture, done: impl Fn(&Fixture) -> bool) {
    for _ in 0..8 {
        if done(f) {
            return;
        }
        f.feed_answer(QUIET_METHOD).await;
    }
    assert!(done(f), "still not so after several quiet checks");
}

#[tokio::test]
async fn a_message_to_a_subagent_waits_for_its_open_question() {
    let mut f = Fixture::new().await;
    announce(&f, "sub-1", running()).await;
    from_child(&f, "sub-1", told("m1", "First")).await;
    from_child(&f, "sub-1", says("ok")).await;
    ask_permission(&f, 7, "sub-1", "c").await;
    let chat = worker(&f);
    let first = active(&chat);
    from_child(&f, "sub-1", told("m2", "Second")).await;
    from_child(&f, "sub-1", says("still on it")).await;
    assert_eq!(active(&worker(&f)), first, "the question stays in reach");

    allow(&mut f, &chat.resource, &first, "c").await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    from_child(&f, "sub-1", call("c", "completed")).await;
    let chat = worker(&f);
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].state, TurnState::Complete);
    assert_eq!(chat.active_turn.unwrap().message.text, "Second");
}

#[tokio::test]
async fn a_message_held_for_a_question_still_shows_when_the_subagent_is_stopped() {
    let mut f = Fixture::new().await;
    announce(
        &f,
        "sub-1",
        json!({"capabilities": {"cancel": {}}, "state": {"state": "running"}}),
    )
    .await;
    from_child(&f, "sub-1", call("c", "in_progress")).await;
    from_child(&f, "sub-1", told("m2", "Second")).await;
    from_child(&f, "sub-1", says("busy")).await;
    let chat = worker(&f);
    f.dispatch_on(
        &chat.resource,
        json!({"type": "chat/turnCancelled", "turnId": active(&chat), "duration": 1}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    from_child(&f, "sub-1", says("late")).await;
    let chat = worker(&f);
    assert!(chat.active_turn.is_none());
    let told: Vec<&str> = chat
        .turns
        .iter()
        .map(|turn| turn.message.text.as_str())
        .collect();
    assert_eq!(told, ["", "Second"]);
}

#[tokio::test]
async fn a_question_a_subagent_asks_during_a_replay_shows_once_it_is_over() {
    let mut f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    announce(&f, "sub-1", json!({"title": "Old"})).await;
    from_child(&f, "sub-1", told("m1", "First")).await;
    ask_permission(&f, 7, "sub-1", "c").await;
    ask_permission(&f, 8, "sub-1", "d").await;
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 8}),
    )
    .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let chat = worker(&f);
    assert_eq!(chat.turns.len(), 1, "the history shows first");
    let turn = chat.active_turn.clone().expect("the question's turn");
    assert_eq!(tool_states(&turn.response_parts).len(), 1);
    allow(&mut f, &chat.resource, &turn.id, "c").await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
}

#[tokio::test]
async fn a_client_cannot_dispose_of_a_subagents_chat() {
    let mut f = Fixture::new().await;
    announce(&f, "sub-1", running()).await;
    from_child(&f, "sub-1", says("busy")).await;
    let chat = worker(&f).resource;
    let refused = f.call("disposeChat", json!({"channel": chat})).await;
    assert!(refused.get("error").is_some(), "{refused}");
    ask_permission(&f, 7, "sub-1", "c").await;
    let turn = worker(&f).active_turn.unwrap();
    assert_eq!(tool_states(&turn.response_parts).len(), 1);
    assert_eq!(f.adapter.calls("session/cancel").len(), 0);
}

#[tokio::test]
async fn a_question_whose_chat_is_gone_is_passed_through() {
    let mut f = Fixture::new().await;
    let gone = f.call("disposeChat", json!({"channel": f.chat})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    ask_permission(&f, 7, "acp-s1", "c").await;
    assert_eq!(f.acp_meta()["requestId"], 7);
}

#[tokio::test]
async fn output_before_a_waiting_turns_prompt_lands_in_that_turn() {
    let mut f = Fixture::started_with(json!({"configOptions": [{
        "id": "model", "name": "Model", "type": "select", "currentValue": "a",
        "options": [{"value": "a", "name": "A"}, {"value": "b", "name": "B"}],
    }]}))
    .await;
    f.adapter.hold_config(true);
    f.adapter.hold_prompts();
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "config": {"model": "b"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-19T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}},
    }))
    .await;
    f.call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    f.update(says("left over ")).await;
    ask_permission(&f, 7, "acp-s1", "c").await;
    let turn = f.chat_state().active_turn.unwrap();
    assert_eq!(turn.id, "t1", "the waiting turn is not replaced");
    assert_eq!(tool_states(&turn.response_parts).len(), 1);
    let chat = f.chat.clone();
    allow(&mut f, &chat, "t1", "c").await;
    f.update(call("c", "completed")).await;

    f.adapter.release_config();
    f.feed_answer(CONFIG_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    f.update(says("answer")).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert!(chat.active_turn.is_none());
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].id, "t1");
    assert_eq!(chat.turns[0].state, TurnState::Complete);
    assert_eq!(markdown(&chat.turns[0].response_parts), "left over answer");
}

#[tokio::test]
async fn stopping_work_the_agent_started_silences_it_only_until_it_is_quiet() {
    let mut f = Fixture::new().await;
    f.mapper.quiet_after = Duration::from_millis(50);
    f.update(says("on my own")).await;
    let turn = active(&f.chat_state());
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f.update(says("trailing")).await;
    assert!(f.chat_state().active_turn.is_none());
    // The checks of the turn and of the silence.
    tokio::time::sleep(Duration::from_millis(60)).await;
    f.feed_answer(QUIET_METHOD).await;
    f.update(says("something new")).await;
    if f.chat_state().active_turn.is_none() {
        f.feed_answer(QUIET_METHOD).await;
        f.update(says("something new")).await;
    }
    let turn = f.chat_state().active_turn.unwrap();
    assert_eq!(markdown(&turn.response_parts), "something new");
}

#[tokio::test]
async fn a_stopped_subagent_that_works_again_is_heard_again() {
    for between in ["unknown", "requires_action_later"] {
        let mut f = Fixture::new().await;
        announce(
            &f,
            "sub-1",
            json!({"capabilities": {"cancel": {}}, "state": {"state": "running"}}),
        )
        .await;
        from_child(&f, "sub-1", says("busy")).await;
        let chat = worker(&f);
        f.dispatch_on(
            &chat.resource,
            json!({"type": "chat/turnCancelled", "turnId": active(&chat), "duration": 1}),
        )
        .await;
        f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
            .await;
        announce(&f, "sub-1", json!({"state": {"state": between}})).await;
        announce(&f, "sub-1", running()).await;
        ask_permission(&f, 7, "sub-1", "c").await;
        assert_eq!(f.adapter.calls("respond").len(), 0, "not refused for it");
        let turn = worker(&f).active_turn.expect("a turn for the question");
        assert_eq!(tool_states(&turn.response_parts).len(), 1);
    }
}

#[tokio::test]
async fn a_lost_subagents_turn_ends_after_its_last_answer() {
    let mut f = Fixture::new().await;
    f.mapper.quiet_after = Duration::from_millis(20);
    announce(&f, "sub-1", running()).await;
    from_child(&f, "sub-1", call("other", "in_progress")).await;
    ask_permission(&f, 7, "sub-1", "c").await;
    announce(&f, "sub-1", json!({"state": {"state": "unknown"}})).await;
    let chat = worker(&f);
    let turn = active(&chat);
    f.feed_answer(QUIET_METHOD).await;
    assert!(worker(&f).active_turn.is_some(), "the question is open");
    allow(&mut f, &chat.resource, &turn, "c").await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    quiet_until(&mut f, |f| worker(f).active_turn.is_none()).await;
    let turn = serde_json::to_value(&worker(&f).turns[0]).unwrap();
    assert!(turn.to_string().contains("lost track"), "{turn}");
}

#[tokio::test]
async fn a_late_update_to_an_ended_turns_call_opens_no_turn() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(call("c", "in_progress")).await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let late = |fields: Value| {
        let mut update = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c"});
        update
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        update
    };
    f.update(late(json!({"title": "Still running"}))).await;
    assert!(f.chat_state().active_turn.is_none());
    assert_eq!(f.acp_meta()["params"]["update"]["title"], "Still running");
    f.adapter.hold_prompts();
    f.start_turn("t2").await;
    f.update(late(json!({"status": "in_progress"}))).await;
    let turn = f.chat_state().active_turn.unwrap();
    assert_eq!(tool_states(&turn.response_parts).len(), 0);
}

#[tokio::test]
async fn a_tool_that_never_ends_does_not_hold_the_agents_own_turn_forever() {
    let mut f = Fixture::new().await;
    f.mapper.quiet_after = Duration::from_millis(20);
    f.mapper.stuck_after = Duration::from_millis(100);
    f.update(call("c", "in_progress")).await;
    f.feed_answer(QUIET_METHOD).await;
    assert!(f.chat_state().active_turn.is_some(), "it may still run");
    quiet_until(&mut f, |f| f.chat_state().active_turn.is_none()).await;
}

#[tokio::test]
async fn a_failed_load_drops_a_question_asked_during_it() {
    let f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    announce(&f, "sub-1", json!({})).await;
    ask_permission(&f, 7, "sub-1", "c").await;
    f.notify(HISTORY_LOADED_METHOD, json!({"failed": true}))
        .await;
    assert!(f.chat_state().active_turn.is_none());
}
