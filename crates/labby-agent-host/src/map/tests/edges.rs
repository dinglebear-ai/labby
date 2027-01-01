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
async fn a_question_whose_chat_is_gone_is_answered() {
    let mut f = Fixture::new().await;
    let gone = f.call("disposeChat", json!({"channel": f.chat})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    ask_permission(&f, 7, "acp-s1", "c").await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("respond"),
        [json!({"id": 7, "outcome": {"outcome": {"outcome": "cancelled"}}})]
    );
    f.eventually(|f| f.acp_meta()["params"]["requestId"] == 7)
        .await;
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

fn start(id: &str) -> Value {
    json!({
        "type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}},
    })
}

#[tokio::test]
async fn a_question_asked_during_a_replay_leaves_the_clients_turn_alone() {
    let mut f = Fixture::restored().await;
    f.host
        .dispatcher()
        .dispatch(&f.chat, serde_json::from_value(start("t1")).unwrap())
        .unwrap();
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    ask_permission(&f, 7, "acp-s1", "c").await;
    assert_eq!(f.acp_meta()["requestId"], 7, "answerable at once");
    assert_eq!(active(&f.chat_state()), "t1");
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let turn = f.chat_state().active_turn.unwrap();
    assert_eq!(turn.id, "t1");
    assert_eq!(tool_states(&turn.response_parts).len(), 1);
    let chat = f.chat.clone();
    allow(&mut f, &chat, "t1", "c").await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
}

#[tokio::test]
async fn a_turn_that_fails_before_its_prompt_locks_nothing() {
    for stopped in [false, true] {
        let mut f = Fixture::started_with(agent_with_modes()).await;
        f.pump();
        f.dispatch_on(
            "ahp-session:/s1",
            json!({"type": "session/configChanged", "config": {"mode": "plan"}}),
        )
        .await;
        f.eventually(|f| {
            f.host
                .dispatcher()
                .kept_settings("ahp-session:/s1")
                .get("mode")
                == Some(&json!("plan"))
        })
        .await;
        f.mapper
            .events
            .send(ProviderEvent::Exited {
                session_id: f.session.clone(),
                reason: "crashed".into(),
            })
            .await
            .unwrap();
        f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
        f.adapter
            .answer("session/set_mode", json!({"refuse": "not on this plan"}));
        f.adapter.hold_config(true);
        f.dispatch(start("t1")).await;
        f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
            .await;
        f.update(says("waking up")).await;
        assert_eq!(active(&f.chat_state()), "t1");
        if stopped {
            f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
                .await;
            f.eventually(|f| f.chat_state().active_turn.is_none()).await;
        }
        f.adapter.release_config();
        f.eventually(|f| f.acp_meta()["configId"] == "mode").await;
        f.eventually(|f| f.chat_state().active_turn.is_none()).await;
        if stopped {
            f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
                .await;
        }
        assert_eq!(f.adapter.calls("session/prompt").len(), 0);
        // What the agent does next shows, and the next message goes out.
        f.adapter.hold_config(false);
        f.update(says("by myself")).await;
        let turn = f.chat_state().active_turn.expect("a turn of its own");
        assert_ne!(turn.id, "t1");
        assert_eq!(markdown(&turn.response_parts), "by myself");
        f.dispatch(json!({"type": "chat/turnCancelled", "turnId": turn.id, "duration": 1}))
            .await;
        if stopped {
            // Nobody has been told of the lost setting yet, so this one says it.
            f.dispatch(start("t2")).await;
            f.eventually(|f| f.chat_state().turns.iter().any(|turn| turn.id == "t2"))
                .await;
            let told = serde_json::to_string(&f.chat_state().turns).unwrap();
            assert!(told.contains("could not go back"), "{told}");
            assert_eq!(f.adapter.calls("session/prompt").len(), 0);
        }
        f.start_turn("t3").await;
    }
}

#[tokio::test]
async fn a_turn_that_waits_for_its_prompt_is_not_ended_for_being_quiet() {
    let mut f = Fixture::restored().await;
    f.mapper.quiet_after = Duration::from_millis(20);
    f.host
        .dispatcher()
        .dispatch(&f.chat, serde_json::from_value(start("t1")).unwrap())
        .unwrap();
    f.update(says("waking up")).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    f.notify(QUIET_METHOD, json!({})).await;
    assert_eq!(active(&f.chat_state()), "t1");
}

#[tokio::test]
async fn work_a_client_stopped_does_not_come_back_as_a_question_or_a_tool() {
    let mut f = Fixture::new().await;
    f.mapper.quiet_after = Duration::from_millis(20);
    f.update(says("on my own")).await;
    let turn = active(&f.chat_state());
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f.update(call("late", "in_progress")).await;
    ask_permission(&f, 7, "acp-s1", "late").await;
    assert!(f.chat_state().active_turn.is_none());
    assert_eq!(
        f.adapter.calls("respond")[0]["outcome"]["outcome"]["outcome"],
        "cancelled"
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    f.notify(QUIET_METHOD, json!({})).await;
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "late", "status": "completed"}),
    )
    .await;
    assert!(f.chat_state().active_turn.is_none());
    f.update(says("new work")).await;
    assert!(f.chat_state().active_turn.is_some());
}

#[tokio::test]
async fn an_answer_counts_as_a_sign_of_life() {
    let mut f = Fixture::new().await;
    f.mapper.quiet_after = Duration::from_millis(200);
    f.mapper.stuck_after = Duration::from_millis(200);
    ask_permission(&f, 7, "acp-s1", "c").await;
    let turn = active(&f.chat_state());
    tokio::time::sleep(Duration::from_millis(220)).await;
    let chat = f.chat.clone();
    allow(&mut f, &chat, &turn, "c").await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    f.feed_answer(QUIET_METHOD).await;
    assert!(f.chat_state().active_turn.is_some(), "it only just went on");
}

/// What an ACP v2 agent says of its own work, as the provider passes it on.
async fn agent_is(f: &Fixture, state: &str) {
    f.notify(
        crate::provider::AGENT_STATE_METHOD,
        json!({"sessionId": "acp-s1", "state": state}),
    )
    .await;
}

#[tokio::test]
async fn an_idle_agent_does_not_end_a_turn_that_waits_for_its_prompt() {
    let f = Fixture::restored().await;
    f.host
        .dispatcher()
        .dispatch(&f.chat, serde_json::from_value(start("t1")).unwrap())
        .unwrap();
    agent_is(&f, "running").await;
    f.update(says("waking up")).await;
    agent_is(&f, "idle").await;
    assert_eq!(active(&f.chat_state()), "t1");
}

#[tokio::test]
async fn work_stopped_on_an_agent_that_says_when_it_ends_stays_silent_until_then() {
    let mut f = Fixture::new().await;
    f.mapper.quiet_after = Duration::from_millis(10);
    agent_is(&f, "running").await;
    f.update(says("on my own")).await;
    let turn = active(&f.chat_state());
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    // Quiet is not the end of it: the agent says when it stops.
    tokio::time::sleep(Duration::from_millis(30)).await;
    f.notify(QUIET_METHOD, json!({})).await;
    f.update(says("trailing")).await;
    agent_is(&f, "running").await;
    assert!(f.chat_state().active_turn.is_none());
    agent_is(&f, "idle").await;
    assert!(f.chat_state().active_turn.is_none());
    agent_is(&f, "running").await;
    f.update(says("something new")).await;
    let turn = f.chat_state().active_turn.unwrap();
    assert_eq!(markdown(&turn.response_parts), "something new");
}

#[tokio::test]
async fn a_question_withdrawn_during_a_replay_is_not_asked_after_it() {
    let f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    ask_permission(&f, 7, "acp-s1", "c").await;
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 7, "withdrawn": true}),
    )
    .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert!(f.chat_state().active_turn.is_none());
}

#[tokio::test]
async fn work_an_idle_agent_starts_after_a_stop_shows() {
    let mut f = Fixture::new().await;
    agent_is(&f, "running").await;
    agent_is(&f, "idle").await;
    f.update(says("one more thing")).await;
    let turn = active(&f.chat_state());
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    agent_is(&f, "running").await;
    f.update(says("something new")).await;
    let turn = f.chat_state().active_turn.expect("the new work's turn");
    assert_eq!(markdown(&turn.response_parts), "something new");
}

#[tokio::test]
async fn a_failed_load_of_a_working_agent_leaves_no_turn_open() {
    let f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    agent_is(&f, "running").await;
    f.notify(HISTORY_LOADED_METHOD, json!({"failed": true}))
        .await;
    assert!(f.chat_state().active_turn.is_none());
}

/// End work with a token count over and over while sessions start: a starting
/// one takes the mapper's lock while it holds the host's.
fn ends_beside_starting_sessions(subagent: bool) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let f = Fixture::new().await;
            let (dispatcher, sessions) = (f.host.dispatcher(), f.mapper.sessions.clone());
            let starts = std::thread::spawn(move || {
                for _ in 0..20_000 {
                    dispatcher
                        .update_meta("ahp-session:/s1", |_| drop(sessions.lock()))
                        .ok();
                }
            });
            let mut idle = json!({"state": "idle", "usage": {"inputTokens": 1}});
            while !starts.is_finished() {
                if subagent {
                    announce(&f, "sub-1", running()).await;
                    from_child(&f, "sub-1", says("busy")).await;
                    announce(&f, "sub-1", json!({"state": idle})).await;
                } else {
                    agent_is(&f, "running").await;
                    idle["sessionId"] = json!("acp-s1");
                    f.notify(crate::provider::AGENT_STATE_METHOD, idle.clone())
                        .await;
                }
            }
            starts.join().unwrap();
        });
        done.send(()).unwrap();
    });
    assert_eq!(finished.recv_timeout(Duration::from_secs(30)), Ok(()));
}

#[test]
fn an_agents_own_work_ends_beside_starting_sessions() {
    ends_beside_starting_sessions(false);
}

#[test]
fn a_subagents_work_ends_beside_starting_sessions() {
    ends_beside_starting_sessions(true);
}

/// What a resumed turn gets is counted anew, below all it had.
#[test]
fn cursors_of_a_resumed_turn_go_by_their_place() {
    use crate::map::{cursors::Cursors, turns::Side};
    let mut cursors = Cursors::default();
    let tell = |cursors: &mut Cursors, id: &str, side, depth| {
        let update = json!({"cursorId": id, "capabilities": {"fork": {}},
            "anchor": {"type": "agent_message", "messageId": id, "position": "before"}});
        assert!(cursors.update(
            None,
            Some(("t1".into(), side)),
            Some((depth, false)),
            &update,
            &SessionId::new("s1"),
        ));
    };
    tell(&mut cursors, "early", Side::Before, 0);
    tell(&mut cursors, "deep", Side::Inside, 5);
    tell(&mut cursors, "middle", Side::Inside, 3);
    cursors.reopen("t1");
    tell(&mut cursors, "point", Side::Inside, 1);
    tell(&mut cursors, "late", Side::Inside, 2);
    cursors.remove(None, "point", &[]);
    assert!(cursors.place("early").is_some() && cursors.place("deep").is_some());
    assert!(cursors.place("point").is_none() && cursors.place("late").is_none());
    cursors.remove(None, "deep", &[]);
    assert!(cursors.place("middle").is_some());
}

/// An agent with one setting, `model`, that has the value `now`.
pub(super) fn with_model(now: &str, choices: &[&str]) -> Value {
    json!({"configOptions": [select("model", now, choices)]})
}

pub(super) const MODELS: &[&str] = &["big", "small", "tiny"];

/// A session whose client set `model` to "big" with a message right behind it,
/// on an agent that has "small" and holds its answers.
async fn message_behind_a_model_change(choices: &[&str]) -> Fixture {
    let mut f = Fixture::started_with(with_model("small", choices)).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "big"})))
        .await;
    asked(&f, 1).await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f
}

/// Wait until the agent was asked for `count` settings.
async fn asked(f: &Fixture, count: usize) {
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == count)
        .await;
}

fn answer_next(f: &Fixture, answer: Value) {
    f.adapter.answer("session/set_config_option", answer);
    f.adapter.release_config();
}

#[tokio::test]
async fn a_message_behind_one_change_the_agent_does_not_keep_is_not_sent() {
    let f = message_behind_a_model_change(MODELS).await;
    answer_next(&f, with_model("small", MODELS));
    asked(&f, 2).await;
    // Until its second answer the change is still on its way.
    assert_eq!(f.setting("model"), "big");
    answer_next(&f, with_model("small", MODELS));
    let why = "model (the agent set it to \\\"small\\\" instead)";
    f.eventually(|f| ended_with(f, why)).await;
    assert_eq!(f.setting("model"), "small");
    assert_eq!(f.acp_meta()["configId"], "model");
    assert_eq!(
        f.acp_meta()["error"],
        "the agent set it to \"small\" instead"
    );
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
    assert_eq!(f.adapter.calls("session/set_config_option").len(), 2);
}

/// A message that names the model `id`.
fn turn_with_model(turn_id: &str, id: &str) -> Value {
    let mut turn = turn(turn_id);
    turn["message"]["model"] = json!({"id": id});
    turn
}

/// The person changes the model while a message that names another waits for it.
#[tokio::test]
async fn a_message_does_not_go_to_a_model_that_was_chosen_meanwhile() {
    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch(turn_with_model("t1", "big")).await;
    asked(&f, 1).await;
    assert_eq!(f.setting("model"), "big");
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "tiny"})))
        .await;
    f.eventually(|f| f.setting("model") == "tiny").await;
    f.eventually(|f| !f.mapper.lock()[&f.session].changes.is_empty())
        .await;
    answer_next(&f, with_model("big", MODELS));
    asked(&f, 2).await;
    answer_next(&f, with_model("tiny", MODELS));
    f.eventually(|f| ended_with(f, "it is for model \\\"big\\\""))
        .await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
    assert_eq!(f.setting("model"), "tiny");
}

/// The agent is gone before it said whether it has the model.
#[tokio::test]
async fn a_message_whose_agent_leaves_before_it_has_the_model_is_not_sent() {
    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.adapter.hold_config(true);
    f.dispatch(turn_with_model("t1", "big")).await;
    asked(&f, 1).await;
    let gone = json!({"type": "chat/error", "turnId": "t1", "duration": 1,
        "part": {"kind": "error", "error": {"errorType": "providerExited", "message": "gone"}, "resumable": true}});
    let chat = f.chat.clone();
    let gone = serde_json::from_value(gone).unwrap();
    f.host.dispatcher().dispatch(&chat, gone).unwrap();
    f.feed(ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "gone".into(),
    })
    .await;
    assert_eq!(f.setting("model"), "small");
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);

    // Resumed, it asks for its model again.
    f.adapter.hold_config(false);
    f.adapter
        .answer("session/set_config_option", with_model("big", MODELS));
    f.pump();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.setting("model"), "big");
}

/// The agent was slow to take a model, so clients see the one before. It can
/// still take it, so a message for that one has the agent set back first.
#[tokio::test]
async fn a_message_goes_out_behind_a_model_change_that_was_given_up() {
    for named in [Some("small"), None] {
        let mut f = Fixture::started_with(with_model("small", MODELS)).await;
        f.mapper.config_timeout = Duration::from_millis(50);
        f.pump();
        f.adapter.hold_config(true);
        let context = MapContext {
            provider: &f.adapter,
            dispatcher: &f.host.dispatcher(),
            session: &f.session,
        };
        let big = serde_json::Map::from_iter([("model".to_owned(), json!("big"))]);
        f.mapper.change_config(&context, &big).await;
        f.eventually(|f| !f.mapper.lock()[&f.session].overdue.is_empty())
            .await;
        assert_eq!(f.setting("model"), "small");
        let mut f = f;
        f.mapper.config_timeout = Duration::from_secs(60);
        let start = named.map_or_else(|| turn("t1"), |id| turn_with_model("t1", id));
        let start = f.answer_in_chat(&start);
        f.hear(&start).await;
        asked(&f, 2).await;
        assert_eq!(
            f.adapter.calls("session/set_config_option")[1]["value"],
            "small"
        );
        assert_eq!(f.adapter.calls("session/prompt").len(), 0, "{named:?}");
        answer_next(&f, with_model("big", MODELS));
        f.eventually(|f| f.mapper.lock()[&f.session].overdue.is_empty())
            .await;
        answer_next(&f, with_model("small", MODELS));
        f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
            .await;
        assert_eq!(f.setting("model"), "small");
    }
}

/// An agent that takes no settings at all does not hold up every message.
#[tokio::test]
async fn an_agent_that_never_answers_a_change_gets_the_message_after_next() {
    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.mapper.config_timeout = Duration::from_millis(50);
    f.pump();
    f.adapter.hold_config(true);
    let context = MapContext {
        provider: &f.adapter,
        dispatcher: &f.host.dispatcher(),
        session: &f.session,
    };
    let big = serde_json::Map::from_iter([("model".to_owned(), json!("big"))]);
    f.mapper.change_config(&context, &big).await;
    f.eventually(|f| !f.mapper.lock()[&f.session].overdue.is_empty())
        .await;
    let start = f.answer_in_chat(&turn("t1"));
    f.hear(&start).await;
    asked(&f, 2).await;
    f.eventually(|f| ended_with(f, "a settings change before it failed"))
        .await;
    let start = f.answer_in_chat(&turn("t2"));
    f.hear(&start).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    asked(&f, 2).await;
}

/// Change `model` as a client does, without waiting for it.
pub(super) async fn change_model(f: &Fixture, id: &str) {
    let context = MapContext {
        provider: &f.adapter,
        dispatcher: &f.host.dispatcher(),
        session: &f.session,
    };
    let change = serde_json::Map::from_iter([("model".to_owned(), json!(id))]);
    f.mapper.change_config(&context, &change).await;
}

/// The agent runs `big` as `big-2026`, which is not one of its choices, and was
/// too slow for a change after that. It is asked for `big` again.
#[tokio::test]
async fn a_model_with_an_own_name_is_set_again_by_the_name_the_agent_offers() {
    for answers in [true, false] {
        let mut f = Fixture::started_with(with_model("small", MODELS)).await;
        f.pump();
        f.adapter
            .answer("session/set_config_option", with_model("big-2026", MODELS));
        change_model(&f, "big").await;
        f.eventually(|f| f.setting("model") == "big-2026").await;
        f.mapper.config_timeout = Duration::from_millis(50);
        f.adapter.hold_config(true);
        change_model(&f, "tiny").await;
        f.eventually(|f| !f.mapper.lock()[&f.session].overdue.is_empty())
            .await;
        if answers {
            f.mapper.config_timeout = Duration::from_secs(60);
        }
        let start = f.answer_in_chat(&turn("t1"));
        f.hear(&start).await;
        asked(&f, 3).await;
        assert_eq!(
            f.adapter.calls("session/set_config_option")[2]["value"],
            "big"
        );
        if answers {
            // The late one first.
            answer_next(&f, with_model("tiny", MODELS));
            f.eventually(|f| f.mapper.lock()[&f.session].overdue.is_empty())
                .await;
            answer_next(&f, with_model("big-2026", MODELS));
        } else {
            f.eventually(|f| ended_with(f, "a settings change before it failed"))
                .await;
            // It has both to take, so the next one does not wait for it.
            let start = f.answer_in_chat(&turn("t2"));
            f.hear(&start).await;
        }
        f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
            .await;
        assert_eq!(f.setting("model"), "big-2026");
        asked(&f, 3).await;
    }
}

/// Nor does a change from before the last one it answered hold up messages.
#[tokio::test]
async fn an_agent_that_answered_a_newer_change_is_not_asked_again() {
    for now in ["tiny", "preview"] {
        let mut f = Fixture::started_with(with_model("small", MODELS)).await;
        f.mapper.config_timeout = Duration::from_millis(50);
        f.pump();
        f.adapter.hold_config(true);
        change_model(&f, "big").await;
        f.eventually(|f| !f.mapper.lock()[&f.session].overdue.is_empty())
            .await;
        f.adapter.hold_config(false);
        f.adapter
            .answer("session/set_config_option", with_model(now, MODELS));
        change_model(&f, "tiny").await;
        f.eventually(|f| f.setting("model") == now).await;
        let start = f.answer_in_chat(&turn("t1"));
        f.hear(&start).await;
        f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
            .await;
        assert_eq!(f.adapter.calls("session/set_config_option").len(), 2);
    }
}

/// While the agent still has an earlier change to take, what it says it has can
/// be that one: it is no name for the one asked for.
#[tokio::test]
async fn a_change_that_was_given_up_teaches_no_wrong_name() {
    let mut f = Fixture::started_with(with_model("tiny", MODELS)).await;
    f.mapper.config_timeout = Duration::from_millis(50);
    f.pump();
    f.adapter.hold_config(true);
    change_model(&f, "big").await;
    f.eventually(|f| !f.mapper.lock()[&f.session].overdue.is_empty())
        .await;
    f.adapter.hold_config(false);
    f.adapter
        .answer("session/set_config_option", with_model("big-2026", MODELS));
    let start = f.answer_in_chat(&turn_with_model("t1", "small"));
    f.hear(&start).await;
    f.eventually(|f| ended_with(f, "the agent set it to \\\"big-2026\\\" instead"))
        .await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
    let names = f.mapper.lock()[&f.session].names.clone();
    assert!(!names.same("model", &json!("small"), Some(&json!("big-2026"))));
}

/// An own name goes once the agent has the model as it was asked for.
#[tokio::test]
async fn an_own_name_the_agent_no_longer_uses_is_forgotten() {
    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.pump();
    for (asks, now) in [("big", "big-2026"), ("small", "small"), ("big", "big")] {
        f.adapter
            .answer("session/set_config_option", with_model(now, MODELS));
        change_model(&f, asks).await;
        f.eventually(|f| f.setting("model") == now).await;
        let named = f.mapper.lock()[&f.session].names.same(
            "model",
            &json!("big"),
            Some(&json!("big-2026")),
        );
        assert_eq!(named, (asks, now) != ("big", "big"), "{asks} {now}");
    }
}

/// A change that only a message asked for goes with that message: clients see
/// the model before it, and a later message runs on that one.
#[tokio::test]
async fn a_message_s_model_does_not_come_back_with_the_next_agent() {
    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "tiny"})))
        .await;
    asked(&f, 1).await;
    f.dispatch(turn_with_model("t1", "big")).await;
    f.eventually(|f| !f.mapper.lock()[&f.session].changes.is_empty())
        .await;
    f.mapper.stop(&f.host.dispatcher(), &f.session);
    assert_eq!(f.setting("model"), "small");
    // What the person changed is still theirs.
    let owed = f.mapper.lock()[&f.session].lost.clone();
    assert_eq!(Value::Object(owed), json!({"model": "tiny"}));

    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch(turn_with_model("t1", "big")).await;
    asked(&f, 1).await;
    f.mapper.stop(&f.host.dispatcher(), &f.session);
    assert_eq!(f.setting("model"), "small");
    assert_eq!(f.mapper.lock()[&f.session].lost, serde_json::Map::new());
}

/// A turn that names no model says which it began with. Resumed, it goes to the
/// one the person has chosen since.
#[tokio::test]
async fn a_resumed_message_that_named_no_model_goes_to_the_one_chosen_since() {
    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.start_turn("t1").await;
    let named = |f: &Fixture| {
        f.chat_state().turns[0]
            .message
            .model
            .as_ref()
            .unwrap()
            .id
            .clone()
    };
    let failed = json!({"type": "chat/error", "turnId": "t1", "duration": 1,
        "part": {"kind": "error", "error": {"errorType": "limit", "message": "no more"}, "resumable": true}});
    let chat = f.chat.clone();
    let failed = serde_json::from_value(failed).unwrap();
    f.host.dispatcher().dispatch(&chat, failed).unwrap();
    f.feed(ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "gone".into(),
    })
    .await;
    assert_eq!(named(&f), "small");
    f.adapter
        .answer("session/set_config_option", with_model("big", MODELS));
    f.pump();
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "big"})))
        .await;
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    assert_eq!(f.setting("model"), "big");
    assert_eq!(f.adapter.calls("session/set_config_option").len(), 1);
    // And says so.
    let chat = f.chat_state();
    let turn = match chat.active_turn {
        Some(turn) => turn.message,
        None => chat.turns[0].message.clone(),
    };
    assert_eq!(turn.model.as_ref().unwrap().id, "big");
    assert!(crate::map::models::is_recorded(&turn));
}

#[tokio::test]
async fn a_message_behind_one_change_that_removes_its_setting_is_not_sent() {
    let f = message_behind_a_model_change(MODELS).await;
    let none = json!({"configOptions": [select("effort", "low", &["low"])]});
    answer_next(&f, none.clone());
    asked(&f, 2).await;
    answer_next(&f, none);
    f.eventually(|f| ended_with(f, "the agent has no such setting"))
        .await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

#[tokio::test]
async fn an_agent_that_reports_the_new_value_after_its_answer_took_the_change() {
    let f = message_behind_a_model_change(MODELS).await;
    answer_next(&f, with_model("small", MODELS));
    asked(&f, 2).await;
    let mut update = with_model("big", MODELS);
    update["sessionUpdate"] = json!("config_option_update");
    let update = ProviderEvent::Notification {
        session_id: f.session.clone(),
        method: "session/update".into(),
        params: json!({"sessionId": "acp-s1", "update": update}),
    };
    f.mapper.events.send(update).await.unwrap();
    answer_next(&f, with_model("big", MODELS));
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.setting("model"), "big");
}

#[tokio::test]
async fn a_message_goes_behind_a_change_the_agent_took_by_its_answer() {
    for (choices, answer, shown) in [
        // It says nothing of its settings, or gives this one no value.
        (MODELS, json!({}), "big"),
        (
            MODELS,
            json!({"configOptions": [{"id": "model", "type": "select", "options": []}]}),
            "big",
        ),
        // It settles on another one, or has its own name for the one asked for.
        (MODELS, with_model("tiny", MODELS), "tiny"),
        (&[], with_model("big-2026", &[]), "big-2026"),
    ] {
        let f = message_behind_a_model_change(choices).await;
        answer_next(&f, answer);
        f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
            .await;
        assert_eq!(f.setting("model"), shown);
        assert_eq!(f.adapter.calls("session/set_config_option").len(), 1);
    }
}

/// The newer change is the one that counts, also while the older one is asked
/// for again.
#[tokio::test]
async fn a_newer_change_replaces_one_the_agent_did_not_keep() {
    let mut f = Fixture::started_with(with_model("small", MODELS)).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "big"})))
        .await;
    asked(&f, 1).await;
    answer_next(&f, with_model("small", MODELS));
    asked(&f, 2).await;
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "tiny"})))
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    answer_next(&f, with_model("small", MODELS));
    asked(&f, 3).await;
    answer_next(&f, with_model("tiny", MODELS));
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.setting("model"), "tiny");
}

/// A later change can reset an earlier one the agent took: that is the agent's
/// to say, and the message goes.
#[tokio::test]
async fn a_change_that_resets_one_made_before_it_holds_no_message() {
    let both = |effort: &str, model: &str| {
        json!({"configOptions": [
            select("effort", effort, &["low", "high"]), select("model", model, MODELS),
        ]})
    };
    let mut f = Fixture::started_with(both("low", "small")).await;
    f.pump();
    f.adapter.hold_config(true);
    for change in [json!({"effort": "high"}), json!({"model": "big"})] {
        f.dispatch_on("ahp-session:/s1", changed(change)).await;
    }
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    asked(&f, 1).await;
    answer_next(&f, both("high", "small"));
    asked(&f, 2).await;
    answer_next(&f, both("low", "big"));
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.setting("effort"), "low");
}

/// An answer after the time limit says what the agent has, not that it took it.
#[tokio::test]
async fn a_late_answer_with_the_old_value_does_not_send_the_waiting_message() {
    let f = {
        let mut f = Fixture::started_with(agent_with_modes()).await;
        f.adapter.hold_config(true);
        for change in [json!({"model": "sonnet"}), json!({"mode": "plan"})] {
            f.dispatch_on("ahp-session:/s1", changed(change)).await;
        }
        f.dispatch(turn("t1")).await;
        f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
            .await;
        f
    };
    let changing = |f: &Fixture| {
        f.mapper.with(&f.session, |live| {
            live.changing.as_ref().unwrap().id.clone()
        })
    };
    let model = changing(&f);
    let method = "session/set_config_option";
    for answer in [
        json!({"id": model, "method": method, "timedOut": true, "error": "the agent did not answer in time"}),
        json!({"id": model, "method": method, "late": true,
            "result": {"configOptions": agent_with_modes()["configOptions"]}}),
    ] {
        f.notify(CONFIG_RESULT_METHOD, answer).await;
    }
    let mode = changing(&f);
    f.notify(
        CONFIG_RESULT_METHOD,
        json!({"id": mode, "method": "session/set_mode", "result": {}}),
    )
    .await;
    f.eventually(|f| ended_with(f, "was not sent")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}
