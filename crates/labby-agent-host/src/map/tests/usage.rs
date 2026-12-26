//! What the usage record hears of a chat's turns.

use super::*;
use crate::usage::{Dimension, Query, Report, Usage};

struct Recorded {
    f: Fixture,
    usage: Usage,
    _folder: tempfile::TempDir,
}

impl Recorded {
    async fn new() -> Self {
        let f = Fixture::new().await;
        let folder = tempfile::tempdir().unwrap();
        let usage = Usage::start(folder.path(), "here", None).await;
        f.host.set_usage(usage.clone());
        Self {
            f,
            usage,
            _folder: folder,
        }
    }

    async fn report(&self, by: Dimension) -> Report {
        let day = 24 * 60 * 60;
        let now = jiff::Timestamp::now().as_second();
        self.usage
            .report(Query {
                owner: None,
                since: jiff::Timestamp::from_second(now - day).unwrap(),
                until: jiff::Timestamp::from_second(now + day).unwrap(),
                by,
                only: Vec::new(),
                time_zone: jiff::tz::TimeZone::UTC,
                limit: 10,
            })
            .await
            .unwrap()
    }
}

fn claude_answer(stop: &str, input: u64, output: u64) -> Value {
    let count = json!({"totalTokens": input + output, "inputTokens": input,
        "cachedInputTokens": 0, "cachedWriteTokens": 0, "outputTokens": output});
    json!({"stopReason": stop,
        "usage": {"totalTokens": 3, "inputTokens": 1, "outputTokens": 2},
        "_meta": {"quota": {"token_count": count, "model_usage": [
            {"model": "claude-big", "token_count": count}]}}})
}

#[tokio::test]
async fn a_turn_is_recorded_for_its_person_account_agent_and_model() {
    let mut r = Recorded::new().await;
    r.f.adapter
        .answer("session/prompt", claude_answer("end_turn", 100, 20));
    r.f.start_turn("t1").await;
    r.f.update(
        json!({"sessionUpdate": "usage_update", "used": 7, "size": 100,
        "cost": {"amount": 0.5, "currency": "USD"}}),
    )
    .await;
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    for (by, key) in [
        (Dimension::Person, "alice"),
        (Dimension::Machine, "here"),
        (Dimension::Account, "default"),
        (Dimension::Agent, "claude"),
        (Dimension::Model, "claude-big"),
        (Dimension::Chat, "s1"),
    ] {
        let report = r.report(by).await;
        assert_eq!(report.groups.len(), 1, "{by:?}");
        assert_eq!(report.groups[0].key.as_deref(), Some(key));
        assert_eq!(report.groups[0].used.total_tokens, Some(120), "{by:?}");
    }
    let used = r.report(Dimension::Pool).await.totals;
    assert_eq!(
        (used.turns, used.turns_running, used.turns_unknown),
        (1, 0, 0)
    );
}

/// After a restart the agent reads the chat out again without its use, so a
/// row has to be found by something the agent gives again.
#[tokio::test]
async fn a_turn_can_be_found_by_the_agents_last_message() {
    let mut r = Recorded::new().await;
    r.f.adapter
        .answer("session/prompt", claude_answer("end_turn", 100, 20));
    r.f.start_turn("t1").await;
    for (kind, id) in [
        ("agent_message_chunk", "m1"),
        ("agent_message_chunk", "m2"),
        ("user_message_chunk", "u1"),
    ] {
        r.f.update(json!({"sessionUpdate": kind, "messageId": id,
            "content": {"type": "text", "text": "hello"}}))
            .await;
    }
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    r.usage.flush().await;
    let (alice, session) = (OwnerId::new("alice"), SessionId::new("s1"));
    let turns = r.usage.turns_of(&alice, &session, 10).await.unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].turn.as_deref(), Some("t1"));
    assert_eq!(turns[0].message.as_deref(), Some("m2"));
    let bobs = r.usage.turns_of(&OwnerId::new("bob"), &session, 10).await;
    assert_eq!(bobs.unwrap(), []);
}

#[tokio::test]
async fn a_turn_a_client_stops_is_counted_when_the_agent_answers() {
    let mut r = Recorded::new().await;
    r.f.adapter.hold_prompts();
    r.f.adapter
        .answer("session/prompt", claude_answer("cancelled", 100, 20));
    r.f.start_turn("t1").await;
    r.f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    r.f.eventually(|f| f.chat_state().active_turn.is_none())
        .await;
    r.f.adapter.release_prompt();
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    let used = r.report(Dimension::Chat).await.totals;
    assert_eq!((used.total_tokens, used.turns), (Some(120), 1));
    assert_eq!(used.turns_unknown, 0);
}

#[tokio::test]
async fn calls_count_for_the_turn_and_the_answer_does_not_count_them_again() {
    let mut r = Recorded::new().await;
    r.f.adapter
        .answer("session/prompt", claude_answer("end_turn", 30, 10));
    r.f.start_turn("t1").await;
    for _ in 0..2 {
        r.f.update(json!({"sessionUpdate": "token_usage", "usage": {
            "totalTokens": 20, "inputTokens": 15, "cachedReadTokens": 10, "outputTokens": 5}}))
            .await;
    }
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    let used = r.report(Dimension::Chat).await.totals;
    assert_eq!(used.total_tokens, Some(40));
    assert_eq!(
        (used.input_tokens, used.cache_read_tokens),
        (Some(10), Some(20))
    );
    // The calls did not say their model, and the answer does.
    let models = r.report(Dimension::Model).await.groups;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].key.as_deref(), Some("claude-big"));
}

#[tokio::test]
async fn a_history_the_agent_replays_counts_nothing() {
    let r = Recorded::new().await;
    r.f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    r.f.update(json!({"sessionUpdate": "user_message_chunk",
        "content": {"type": "text", "text": "hi"}}))
        .await;
    r.f.update(json!({"sessionUpdate": "token_usage", "usage": {
        "totalTokens": 20, "inputTokens": 15, "outputTokens": 5}}))
        .await;
    let used = r.report(Dimension::Chat).await.totals;
    assert_eq!((used.total_tokens, used.turns), (None, 0));
}

#[tokio::test]
async fn a_notice_and_a_turn_that_never_ran_are_no_turns() {
    let mut r = Recorded::new().await;
    r.f.update(json!({"sessionUpdate": "notice", "level": "info", "message": "hello"}))
        .await;
    r.f.adapter
        .answer("session/prompt", json!({"refuse": "not signed in"}));
    r.f.start_turn("t1").await;
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    let used = r.report(Dimension::Chat).await.totals;
    assert_eq!((used.turns, used.turns_unknown), (0, 0));
}

/// The agent reads its chat out without what the turns used.
#[tokio::test]
async fn old_turns_show_what_they_used_again_after_a_restart() {
    let mut r = Recorded::new().await;
    let say = |kind: &str, id: &str| json!({"sessionUpdate": kind, "messageId": id, "content": {"type": "text", "text": id}});
    // What the chat cost before the first report is not known.
    for (at, cost) in [(0, 0.5), (1, 0.75)] {
        r.f.adapter
            .answer("session/prompt", claude_answer("end_turn", 100, 20));
        r.f.start_turn(&format!("t{at}")).await;
        r.f.update(say("agent_message_chunk", &format!("a{at}")))
            .await;
        r.f.update(
            json!({"sessionUpdate": "usage_update", "used": 7, "size": 100,
            "cost": {"amount": cost, "currency": "USD"}}),
        )
        .await;
        r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    }
    // This one's use is not known.
    r.f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    r.f.start_turn("t2").await;
    r.f.update(say("agent_message_chunk", "a2")).await;
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    r.usage.flush().await;

    let mut after = Fixture::build(r.f.store.clone()).await;
    after.host.set_usage(r.usage.clone());
    after.watch().await;
    after
        .eventually(|f| !f.adapter.calls("start").is_empty())
        .await;
    after.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for (kind, id) in [
        ("user_message_chunk", "u0"),
        ("agent_message_chunk", "a0"),
        ("user_message_chunk", "u1"),
        ("agent_message_chunk", "a1"),
        ("user_message_chunk", "u2"),
        ("agent_message_chunk", "a2"),
        ("user_message_chunk", "u3"),
        ("agent_message_chunk", "never-seen"),
    ] {
        after.update(say(kind, id)).await;
    }
    after.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let turns = after.chat_state().turns;
    assert_ne!(turns[0].id, "t0");
    let quarter = json!({"amount": 0.25, "currency": "USD"});
    for (turn, cost) in [(&turns[0], Value::Null), (&turns[1], quarter)] {
        let used = serde_json::to_value(&turn.usage).unwrap();
        assert_eq!(used["inputTokens"], 100, "{used}");
        assert_eq!(used["outputTokens"], 20);
        assert_eq!(used["model"], "claude-big");
        assert_eq!(used["_meta"]["turnCost"], cost);
    }
    assert_eq!((&turns[2].usage, &turns[3].usage), (&None, &None));
    // Showing it is not using it.
    let total = r.report(Dimension::Chat).await.totals;
    assert_eq!((total.total_tokens, total.turns), (Some(240), 3));
}

/// Claude's `usage` is only the main model's, and its helper's is beside it.
#[tokio::test]
async fn a_turn_shows_every_models_use_and_the_same_after_a_restart() {
    let count = |input: u64, read: u64, wrote: u64, output: u64| {
        json!({"totalTokens": input + read + wrote + output, "inputTokens": input,
            "cachedInputTokens": read, "cachedWriteTokens": wrote, "outputTokens": output})
    };
    let answer = |stop: &str, models: Value| {
        json!({"stopReason": stop,
            "usage": {"totalTokens": 18, "inputTokens": 2, "cachedReadTokens": 7,
                "cachedWriteTokens": 3, "outputTokens": 6},
            "_meta": {"quota": {"token_count": count(2, 7, 3, 6), "model_usage": models}}})
    };
    let mut r = Recorded::new().await;
    let say = |kind: &str, id: &str| json!({"sessionUpdate": kind, "messageId": id, "content": {"type": "text", "text": id}});
    let big = json!({"model": "claude-big", "token_count": count(2, 7, 3, 6)});
    let small = json!({"model": "claude-small", "token_count": count(1210, 0, 0, 16)});
    let none = json!({"model": "claude-big", "token_count": count(0, 0, 0, 0)});
    let answers = [
        answer("end_turn", json!([big, small])),
        answer("end_turn", json!([big])),
        json!({"stopReason": "end_turn", "usage": {"totalTokens": 18, "inputTokens": 12,
            "cachedReadTokens": 7, "outputTokens": 6}}),
        // It was stopped before anything was counted.
        json!({"stopReason": "cancelled", "usage": count(0, 0, 0, 0),
            "_meta": {"quota": {"model_usage": [none]}}}),
    ];
    for (at, answer) in answers.into_iter().enumerate() {
        r.f.adapter.answer("session/prompt", answer);
        r.f.start_turn(&format!("t{at}")).await;
        r.f.update(say("agent_message_chunk", &format!("a{at}")))
            .await;
        r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    }
    r.usage.flush().await;
    let live = r.f.chat_state().turns;

    let mut after = Fixture::build(r.f.store.clone()).await;
    after.host.set_usage(r.usage.clone());
    after.watch().await;
    after
        .eventually(|f| !f.adapter.calls("start").is_empty())
        .await;
    after.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for at in 0..live.len() {
        after
            .update(say("user_message_chunk", &format!("u{at}")))
            .await;
        after
            .update(say("agent_message_chunk", &format!("a{at}")))
            .await;
    }
    after.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let restored = after.chat_state().turns;

    let shown = |turn: &ahp_types::state::Turn| {
        let used = serde_json::to_value(&turn.usage).unwrap();
        let sums = ["inputTokens", "outputTokens", "cacheReadTokens"].map(|key| used[key].clone());
        (sums, used["_meta"]["tokenUsage"].clone())
    };
    assert_eq!(live.len(), 4);
    assert_eq!(restored.len(), 4);
    for (live, restored) in live.iter().zip(&restored) {
        assert_eq!(shown(live).0, shown(restored).0);
    }
    for at in [0, 1] {
        assert_eq!(shown(&live[at]).1, shown(&restored[at]).1);
    }
    assert_eq!(shown(&live[0]).0, [json!(1212), json!(22), json!(7)]);
    let model = |at: usize| live[at].usage.as_ref().unwrap().model.as_deref();
    assert_eq!((model(0), model(1)), (None, Some("claude-big")));
    assert_eq!(shown(&live[2]).0, [json!(5), json!(6), json!(7)]);
    assert_eq!(shown(&live[3]).0, [Value::Null, Value::Null, Value::Null]);
}

/// Claude saves its total when it stops, so one that crashed starts from zero.
#[tokio::test]
async fn the_turn_after_a_crash_keeps_its_cost() {
    let mut r = Recorded::new().await;
    r.f.pump();
    r.f.adapter.hold_prompts();
    r.usage.fresh("s1");
    for (at, input, output, cost) in [(0, 100, 20, 0.5), (1, 100, 20, 0.75), (2, 300, 60, 0.75)] {
        if at == 2 {
            let exited = ProviderEvent::Exited {
                session_id: r.f.session.clone(),
                reason: "crashed".into(),
            };
            r.f.mapper.events.send(exited).await.unwrap();
            r.f.eventually(|f| f.acp_meta()["exited"] == "crashed")
                .await;
        }
        r.f.adapter
            .answer("session/prompt", claude_answer("end_turn", input, output));
        r.f.start_turn(&format!("t{at}")).await;
        r.f.update(
            json!({"sessionUpdate": "usage_update", "used": 7, "size": 100,
            "cost": {"amount": cost, "currency": "USD"}}),
        )
        .await;
        r.f.adapter.release_prompt();
        r.f.eventually(|f| f.chat_state().active_turn.is_none())
            .await;
    }
    let used = r.report(Dimension::Chat).await.totals;
    assert_eq!((used.cost_usd, used.turns_without_cost), (Some(1.5), 0));
}
