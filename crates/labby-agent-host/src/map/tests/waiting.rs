//! What a restarted Labby still has of the messages that wait in a chat.

use super::*;

const SESSION: &str = "ahp-session:/s1";

/// Another Labby on the same index, with no agent running yet.
async fn restarted(f: &Fixture) -> Fixture {
    let mut after = Fixture::build(f.store.clone()).await;
    after.find_chat().await;
    after
}

/// What Labby has written down of the messages that wait.
fn stored(f: &Fixture) -> String {
    let extras = f.store.1.lock().unwrap();
    let extras = extras.get(&f.session).cloned().unwrap_or_default();
    serde_json::to_string(&extras.waiting).unwrap()
}

/// The ids and texts of the queued messages, in order.
fn queued(f: &Fixture) -> Vec<(String, String)> {
    let queue = f.chat_state().queued_messages.unwrap_or_default();
    let steers = Some(ahp_types::state::PendingMessageKind::Steering);
    let queue = queue.into_iter().filter(|message| message.kind != steers);
    queue.map(|m| (m.id, m.message.text)).collect()
}

fn message(id: &str, text: &str) -> (String, String) {
    (id.to_owned(), text.to_owned())
}

/// The texts the agent was prompted with.
fn prompts(f: &Fixture) -> Vec<String> {
    let calls = f.adapter.calls("session/prompt");
    let text = |call: &Value| call["prompt"][0]["text"].as_str().unwrap().to_owned();
    calls.iter().map(text).collect()
}

fn says(id: &str, text: &str) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-19T00:00:00Z",
        "message": {"text": text, "origin": {"kind": "user"}}})
}

/// The end of the agent's work on the prompt it has.
async fn answered(f: &mut Fixture) {
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
}

/// A session with a running reply to "hi", a steering message the agent has not
/// answered, two queued messages and a draft.
async fn busy() -> Fixture {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.adapter.hold_steering();
    f.start_turn("t1").await;
    f.dispatch(pending("queued", "q1", "first")).await;
    f.dispatch(pending("queued", "q2", "second")).await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    let draft = json!({"text": "half a", "origin": {"kind": "user"}});
    f.dispatch(json!({"type": "chat/draftChanged", "draft": draft}))
        .await;
    f.eventually(|f| f.chat_state().draft.is_some()).await;
    f
}

#[tokio::test]
async fn a_restarted_labby_has_what_waited_and_sends_none_of_it() {
    for killed in [false, true] {
        let f = busy().await;
        if killed {
            f.eventually(|f| stored(f).contains("half a")).await;
        } else {
            f.host.dispatcher().end_sessions().await;
        }

        let mut f = restarted(&f).await;
        let waiting = [message("q1", "first"), message("q2", "second")];
        assert_eq!(queued(&f), waiting, "killed: {killed}");
        let chat = f.chat_state();
        assert_eq!(chat.steering_message.unwrap().id, "p1");
        assert_eq!(chat.draft.unwrap().text, "half a");
        // Opening the chat, or doing something else in it, sends nothing.
        f.dispatch(json!({"type": "chat/draftChanged"})).await;
        f.eventually(|f| f.chat_state().draft.is_none()).await;
        // As at the end of a turn that the agent opened, or of a cut.
        f.host.dispatcher().consume_queued(&f.chat);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(prompts(&f), Vec::<String>::new());
    }
}

/// Each goes out once, also when Labby stops again on the way.
#[tokio::test]
async fn what_waited_goes_out_once_after_a_client_went_on() {
    let f = busy().await;
    f.host.dispatcher().end_sessions().await;
    let mut f = restarted(&f).await;
    f.dispatch(json!({"type": "chat/pendingMessageRemoved", "kind": "steering", "id": "p1"}))
        .await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.adapter.hold_prompts();
    f.dispatch(says("t2", "go on")).await;
    f.eventually(|f| prompts(f).len() == 1).await;
    answered(&mut f).await;
    f.eventually(|f| prompts(f).len() == 2).await;
    assert_eq!(prompts(&f), ["go on", "first"]);
    f.eventually(|f| !stored(f).contains("first")).await;

    let mut f = restarted(&f).await;
    assert_eq!(queued(&f), [message("q2", "second")]);
    // One that is set again goes at once.
    f.dispatch(pending("queued", "q2", "second, edited")).await;
    f.eventually(|f| prompts(f).len() == 1).await;
    assert_eq!(prompts(&f), ["second, edited"]);
    f.eventually(|f| !stored(f).contains("second")).await;
    assert_eq!(queued(&restarted(&f).await), []);
}

/// How the chat shows the turn `id`: its state, and the type and text of the
/// error it ends with.
fn ended(f: &Fixture, id: &str) -> (TurnState, String, String) {
    let turns = f.chat_state().turns;
    let turn = turns.into_iter().find(|turn| turn.id == id).unwrap();
    let Some(ResponsePart::Error(part)) = turn.response_parts.last() else {
        return (turn.state, String::new(), String::new());
    };
    assert_eq!(part.resumable, Some(true));
    let error = &part.error;
    (turn.state, error.error_type.clone(), error.message.clone())
}

/// A session that answered "hi", with "do it" waiting for the agent to take a
/// setting and "and that" queued behind it.
async fn on_its_way() -> Fixture {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t0").await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.adapter.hold_config(true);
    let plan = json!({"type": "session/configChanged", "config": {"mode": "plan"}});
    f.dispatch_on(SESSION, plan).await;
    f.dispatch(says("t1", "do it")).await;
    f.dispatch(pending("queued", "q1", "and that")).await;
    f.eventually(|f| !queued(f).is_empty()).await;
    assert_eq!(prompts(&f), ["hi"]);
    f
}

/// The agent's history: "hi" and its answer.
async fn replay_hi(f: &Fixture) {
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for kind in ["user_message_chunk", "agent_message_chunk"] {
        let text = if kind.starts_with("user") {
            "hi"
        } else {
            "hello"
        };
        f.update(json!({"sessionUpdate": kind, "messageId": kind,
            "content": {"type": "text", "text": text}}))
            .await;
    }
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
}

/// Labby can stop while a message still waits for its agent.
#[tokio::test]
async fn a_message_the_agent_never_got_is_shown_as_not_sent() {
    for killed in [false, true] {
        let f = on_its_way().await;
        if killed {
            f.eventually(|f| stored(f).contains("and that")).await;
        } else {
            f.host.dispatcher().end_sessions().await;
        }

        // Also after another restart, before anybody did something with it.
        let f = restarted(&f).await;
        let mut f = restarted(&f).await;
        replay_hi(&f).await;
        let turns = f.chat_state().turns;
        let texts: Vec<_> = turns.iter().map(|turn| &turn.message.text).collect();
        assert_eq!(texts, ["hi", "do it"], "killed: {killed}");
        let (state, kind, why) = ended(&f, "t1");
        assert_eq!((state, &*kind), (TurnState::Error, "providerUnavailable"));
        assert!(why.starts_with("Labby stopped before"), "{why}");
        assert_eq!(queued(&f), [message("q1", "and that")]);
        assert_eq!(prompts(&f), Vec::<String>::new());

        // Resuming it sends it, and what was queued behind it goes on.
        f.adapter
            .answer("session/prompt", json!({"stopReason": "end_turn"}));
        f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
            .await;
        f.eventually(|f| prompts(f).len() == 1).await;
        f.eventually(|f| !stored(f).contains("do it")).await;
        f.feed_answer(PROMPT_RESULT_METHOD).await;
        f.eventually(|f| prompts(f).len() == 2).await;
        assert_eq!(prompts(&f), ["do it", "and that"]);
    }
}

/// Its agent can take minutes to start, and Labby can be gone before it has.
#[tokio::test]
async fn a_message_is_written_down_before_its_agent_starts() {
    let mut f = Fixture::restored().await;
    let hold = std::sync::atomic::Ordering::SeqCst;
    f.adapter.holding_start.store(true, hold);
    f.dispatch(says("t1", "do it")).await;
    f.eventually(|f| !f.adapter.calls("start").is_empty()).await;
    assert!(stored(&f).contains("do it"));
    assert_eq!(ended(&restarted(&f).await, "t1").1, "providerUnavailable");
}

/// A run that Labby stopped under has failed, so its message must not go out
/// behind what a person says in the session later.
#[tokio::test]
async fn the_message_of_a_run_does_not_wait_for_a_client() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let mut run = pending("queued", "q1", "nightly");
    run["message"]["origin"] = json!({"kind": "automation"});
    f.dispatch(run).await;
    f.dispatch(pending("queued", "q2", "mine")).await;
    f.eventually(|f| stored(f).contains("mine")).await;
    assert_eq!(queued(&restarted(&f).await), [message("q2", "mine")]);
}

/// Why it was not sent stays with it.
#[tokio::test]
async fn a_message_whose_agent_did_not_start_is_still_there_after_a_restart() {
    let mut f = Fixture::restored().await;
    f.adapter
        .answer("start", json!({"refuse": "not signed in"}));
    f.send_turn("t1").await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    let before = ended(&f, "t1");
    assert!(before.2.contains("not signed in"), "{before:?}");
    f.eventually(|f| stored(f).contains("not signed in")).await;
    let mut f = restarted(&f).await;
    assert_eq!(ended(&f, "t1"), before);
    // The next message leaves it behind.
    f.start_turn("t2").await;
    f.eventually(|f| !stored(f).contains("not signed in")).await;
}

/// The agent can have a steering message long before its turn can start.
#[tokio::test]
async fn a_steering_message_that_the_agent_took_does_not_wait_again() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Run",
        "kind": "execute", "status": "in_progress"}),
    )
    .await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    f.eventually(|f| stored(f).contains("stop at 3")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    assert_eq!(f.chat_state().steering_message.unwrap().id, "p1");
    f.eventually(|f| !stored(f).contains("stop at 3")).await;
    // Another text under the same id is one the agent does not have.
    f.dispatch(pending("steering", "p1", "stop at 4")).await;
    f.eventually(|f| stored(f).contains("stop at 4")).await;
}

#[tokio::test]
async fn a_client_comes_back_to_the_chat_it_had() {
    let mut f = Fixture::new().await;
    let chat = f.chat.clone();
    f.start_turn("t1").await;
    let kept = |f: &Fixture| f.store.1.lock().unwrap()[&f.session].chat.clone();
    f.eventually(|f| kept(f).as_ref() == Some(&chat)).await;
    assert_eq!(restarted(&f).await.chat, chat);
}

#[tokio::test]
async fn waiting_messages_take_no_more_than_so_much_together() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let long = "a".repeat(3 << 20);
    for id in ["q1", "q2", "q3"] {
        f.dispatch(pending("queued", id, &long)).await;
    }
    // One in place of another, and a short one beside them, still fit.
    let edited = "b".repeat(3 << 20);
    f.dispatch(pending("queued", "q2", &edited)).await;
    f.dispatch(pending("queued", "q4", "last")).await;
    f.eventually(|f| queued(f).iter().any(|(id, _)| id == "q4"))
        .await;
    assert!(queued(&f)[1].1.starts_with('b'));
    let ids: Vec<_> = queued(&f).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["q1", "q2", "q4"]);
}

#[tokio::test]
async fn a_closed_chat_leaves_nothing_that_waited() {
    let mut f = busy().await;
    f.eventually(|f| stored(f).contains("half a")).await;
    let gone = f.call("disposeChat", json!({"channel": f.chat})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    f.eventually(|f| !stored(f).contains("half a")).await;
}

/// A running tool, so that a steering message has to wait for its place in the
/// chat.
async fn uses_a_tool(f: &Fixture) {
    f.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Run",
        "kind": "execute", "status": "in_progress"}),
    )
    .await;
}

/// The host hears of it as it does from a running agent.
async fn exits(f: &mut Fixture) {
    let (tx, events) = mpsc::channel(1);
    tx.send(exited(f)).await.unwrap();
    f.host.run_provider_events(events);
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
}

/// The agent can have a steering message whose turn never starts. The next
/// message must not take it to the agent once more.
#[tokio::test]
async fn a_steering_message_that_the_agent_took_goes_out_once() {
    for end in ["exit", "resume", "stop", "late"] {
        let mut f = Fixture::new().await;
        f.adapter
            .answer("_session/steering", json!({"outcome": "injected"}));
        f.adapter
            .answer("session/prompt", json!({"stopReason": "end_turn"}));
        f.adapter.hold_prompts();
        f.adapter.hold_steering();
        f.start_turn("t1").await;
        if end != "late" {
            uses_a_tool(&f).await;
        }
        f.dispatch(pending("steering", "p1", "stop at 3")).await;
        f.eventually(|f| f.adapter.calls("_session/steering").len() == 1)
            .await;
        if end == "late" {
            answered(&mut f).await;
        }
        f.adapter.release_steering();
        f.feed_answer(STEER_RESULT_METHOD).await;
        match end {
            "exit" | "resume" => exits(&mut f).await,
            "stop" => {
                let stop = json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1});
                f.dispatch(stop).await;
                f.eventually(|f| !f.adapter.calls("session/cancel").is_empty())
                    .await;
                answered(&mut f).await;
            }
            _ => {}
        }
        if end == "resume" {
            f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
                .await;
        } else {
            f.dispatch(says("t2", "go on")).await;
        }
        f.eventually(|f| prompts(f).len() == 2).await;
        f.eventually(|f| f.chat_state().steering_message.is_none())
            .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let sent = f.adapter.calls("_session/steering");
        assert_eq!(sent.len(), 1, "{end}: {sent:?}");
        // Its text stays in the chat.
        let turn = f.chat_state().active_turn.unwrap();
        let parts = serde_json::to_string(&turn.response_parts).unwrap();
        assert!(parts.contains("stop at 3"), "{end}: {parts}");
    }
}

/// What a person left waiting is not for a run that goes on in the session.
#[tokio::test]
async fn a_run_in_a_restored_session_sends_only_its_own_message() {
    let f = busy().await;
    f.host.dispatcher().end_sessions().await;
    let mut f = restarted(&f).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.host
        .dispatcher()
        .continue_run_for_test(SESSION, "the event");
    f.eventually(|f| prompts(f).len() == 1).await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(prompts(&f), ["the event"]);
    assert_eq!(f.adapter.calls("_session/steering").len(), 0);
    let waiting = [message("q1", "first"), message("q2", "second")];
    assert_eq!(queued(&f), waiting);
    assert_eq!(f.chat_state().steering_message.unwrap().id, "p1");
    // A person who goes on takes them along.
    f.adapter.hold_prompts();
    f.dispatch(says("t2", "go on")).await;
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 1)
        .await;
}

/// The agent can get what steered a turn when the message of the next one
/// already waits behind it.
#[tokio::test]
async fn a_steering_message_does_not_pass_for_the_message_behind_it() {
    let f = on_its_way().await;
    let dispatcher = f.host.dispatcher();
    dispatcher.prompted(SESSION);
    dispatcher.message_sent(SESSION, "t0");
    f.eventually(|f| stored(f).contains("and that")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let f = restarted(&f).await;
    assert_eq!(ended(&f, "t1").1, "providerUnavailable");
}

/// Everything that waits is written with it, which can be megabytes.
#[tokio::test]
async fn a_draft_is_not_written_for_each_letter() {
    let mut f = Fixture::restored().await;
    let written = |f: &Fixture| f.store.3.load(std::sync::atomic::Ordering::Relaxed);
    let typed = |n: usize| {
        json!({"type": "chat/draftChanged",
            "draft": {"text": "a".repeat(n), "origin": {"kind": "user"}}})
    };
    let before = written(&f);
    for n in 1..=20 {
        f.dispatch(typed(n)).await;
        f.eventually(|f| {
            f.chat_state()
                .draft
                .is_some_and(|draft| draft.text.len() == n)
        })
        .await;
    }
    f.eventually(|f| stored(f).contains(&"a".repeat(20))).await;
    let writes = written(&f) - before;
    assert!(writes <= 3, "{writes}");
    // Labby does not stop before the last words are written, also with no agent.
    f.dispatch(typed(21)).await;
    f.eventually(|f| {
        f.chat_state()
            .draft
            .is_some_and(|draft| draft.text.len() == 21)
    })
    .await;
    f.host.dispatcher().end_sessions().await;
    assert!(stored(&f).contains(&"a".repeat(21)));
}

/// A message that a client took back before it went out stays away.
#[tokio::test]
async fn a_message_stopped_before_it_went_out_does_not_come_back() {
    let mut f = on_its_way().await;
    f.eventually(|f| stored(f).contains("do it")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| !stored(f).contains("do it")).await;
    assert_eq!(restarted(&f).await.chat_state().turns, []);
}

/// The agent has what it says by itself.
#[tokio::test]
async fn the_agents_own_turn_is_not_one_that_was_not_sent() {
    let mut f = Fixture::new().await;
    f.update(text_chunk("agent_message_chunk", "By the way"))
        .await;
    assert!(f.chat_state().active_turn.is_some());
    f.dispatch(pending("queued", "q1", "first")).await;
    f.eventually(|f| stored(f).contains("first")).await;
    assert_eq!(restarted(&f).await.chat_state().turns, []);
}

/// A subagent's chat goes with its agent, and says nothing of the session's.
#[tokio::test]
async fn what_a_subagent_does_leaves_what_waits_alone() {
    let f = on_its_way().await;
    let running = json!({"title": "Look", "state": {"state": "running"}});
    announce(&f, "sub-1", running).await;
    from_child(&f, "sub-1", super::says("found it")).await;
    announce(&f, "sub-1", json!({"state": {"state": "idle"}})).await;
    assert_eq!(worker(&f).turns.len(), 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let f = restarted(&f).await;
    assert_eq!(ended(&f, "t1").1, "providerUnavailable");
    assert_eq!(queued(&f), [message("q1", "and that")]);
}

/// Only the turn that shows is Labby's own, and a client is told so.
#[tokio::test]
async fn an_unsent_message_does_not_pass_for_the_history() {
    let f = on_its_way().await;
    f.host.dispatcher().end_sessions().await;
    let mut f = restarted(&f).await;
    f.pump();
    f.watch().await;
    let told = |f: &Fixture| f.acp_meta()["error"] == "the agent gave no earlier messages";
    f.eventually(told).await;
}

/// It does not count as one of the messages that the agent tells again.
#[tokio::test]
async fn an_unsent_message_leaves_the_words_of_an_equal_one_in_place() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t0").await;
    f.update(text_chunk("agent_message_chunk", "hello, wor"))
        .await;
    f.host.dispatcher().end_sessions().await;
    let mut f = restarted(&f).await;
    let hold = std::sync::atomic::Ordering::SeqCst;
    f.adapter.holding_start.store(true, hold);
    f.dispatch(says("t1", "hi")).await;
    f.eventually(|f| !f.adapter.calls("start").is_empty()).await;

    let f = restarted(&f).await;
    replay_hi(&f).await;
    let turns = serde_json::to_value(f.chat_state().turns).unwrap();
    assert_eq!(turns.as_array().unwrap().len(), 2, "{turns}");
    let words = turns[0]["responseParts"].to_string();
    assert!(words.contains("hello, wor"), "{turns}");
    assert_eq!(ended(&f, "t1").1, "providerUnavailable");
    // Nor is there a reply of it to look for.
    let replies = |f: &Fixture| f.store.1.lock().unwrap()[&f.session].replies.clone();
    f.eventually(|f| !replies(f).iter().any(|kept| kept.turn_id == "t1"))
        .await;
}

/// The last change is written, also when no agent runs.
#[tokio::test]
async fn labby_does_not_stop_before_a_change_is_written() {
    let f = Fixture::restored().await;
    f.answer_in_chat(&pending("queued", "q1", "first"));
    f.host.dispatcher().end_sessions().await;
    assert!(stored(&f).contains("first"));
}
