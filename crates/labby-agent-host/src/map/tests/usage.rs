//! Live AHP token projection, without a persistent report.

use super::*;

#[tokio::test]
async fn a_turn_shows_every_models_live_use() {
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
    let mut f = Fixture::new().await;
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
        f.adapter.answer("session/prompt", answer);
        f.start_turn(&format!("t{at}")).await;
        f.update(say("agent_message_chunk", &format!("a{at}")))
            .await;
        f.feed_answer(PROMPT_RESULT_METHOD).await;
    }
    let live = f.chat_state().turns;
    let shown = |turn: &ahp_types::state::Turn| {
        let used = serde_json::to_value(&turn.usage).unwrap();
        let sums = ["inputTokens", "outputTokens", "cacheReadTokens"].map(|key| used[key].clone());
        (sums, used["_meta"]["tokenUsage"].clone())
    };
    assert_eq!(live.len(), 4);
    assert_eq!(shown(&live[0]).0, [json!(1212), json!(22), json!(7)]);
    assert_eq!(
        shown(&live[0]).1,
        json!([
            {"model": "claude-big", "usage": {"inputTokens": 2, "outputTokens": 6, "cachedReadTokens": 7, "cachedWriteTokens": 3}},
            {"model": "claude-small", "usage": {"inputTokens": 1210, "outputTokens": 16, "cachedReadTokens": 0, "cachedWriteTokens": 0}}
        ])
    );
    let model = |at: usize| live[at].usage.as_ref().unwrap().model.as_deref();
    assert_eq!((model(0), model(1)), (None, Some("claude-big")));
    assert_eq!(shown(&live[2]).0, [json!(5), json!(6), json!(7)]);
    assert_eq!(shown(&live[3]).0, [Value::Null, Value::Null, Value::Null]);
}
