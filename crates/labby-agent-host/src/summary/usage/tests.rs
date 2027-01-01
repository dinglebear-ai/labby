//! Totals of made-up reports in the shapes that Claude's and Codex's adapters
//! send.

use ahp_types::state::ChatState;
use serde_json::{Map, Value, json};

use super::of;

/// Claude's counts leave out its cache. Its total says so.
fn claude() -> Value {
    json!({"inputTokens": 10, "outputTokens": 5, "cacheReadTokens": 100, "_meta": {
        "context": {"used": 135, "size": 1_000_000},
        "cost": {"amount": 0.25, "currency": "USD"},
        "acp": {"inputTokens": 10, "outputTokens": 5, "cachedReadTokens": 100,
            "cachedWriteTokens": 20, "totalTokens": 135}}})
}

/// Codex's input has in it what came from its cache.
fn codex() -> Value {
    json!({"inputTokens": 120, "outputTokens": 30, "cacheReadTokens": 100, "_meta": {
        "context": {"used": 150, "size": 400_000},
        "tokenUsage": [{"model": "made-up", "usage": {"inputTokens": 120, "outputTokens": 30,
            "cachedReadTokens": 100, "cachedWriteTokens": 0, "totalTokens": 150}}]}})
}

fn chat(turns: &[Value], active: Option<Value>) -> ChatState {
    let turn = |id: usize, usage: &Value| {
        json!({"id": format!("t{id}"), "startedAt": "2026-12-31T00:00:00Z",
            "message": {"text": "", "origin": {"kind": "user"}}, "responseParts": [],
            "state": "complete", "usage": usage})
    };
    let all: Vec<Value> = turns.iter().enumerate().map(|(i, u)| turn(i, u)).collect();
    let mut state = json!({"resource": "ahp-chat:/c", "title": "", "status": 1,
        "modifiedAt": "2026-12-31T00:00:00Z", "turns": all});
    if let Some(usage) = active {
        state["activeTurn"] = turn(99, &usage);
    }
    serde_json::from_value(state).unwrap()
}

fn total(turns: &[Value], active: Option<Value>, meta: &Value, cached_in_input: bool) -> Value {
    let meta = meta.as_object().unwrap();
    of(Some(&chat(turns, active)), meta, cached_in_input).unwrap_or(Value::Null)
}

#[test]
fn input_has_the_cached_part_whichever_way_the_agent_counts() {
    let none = json!({});
    let expected = json!({"input": 130, "cached": 100, "output": 5,
        "context": {"used": 135, "size": 1_000_000}, "cost": {"amount": 0.25, "currency": "USD"}});
    // The report's own total decides, and not which agent it is.
    for wrong in [false, true] {
        assert_eq!(total(&[claude()], None, &none, wrong), expected);
    }
    let expected = json!({"input": 240, "cached": 200, "output": 60,
        "context": {"used": 150, "size": 400_000}});
    for wrong in [false, true] {
        let used = total(&[codex(), Value::Null], Some(codex()), &none, wrong);
        assert_eq!(used, expected);
    }
}

/// What the host adds up by model itself has no total.
#[test]
fn counts_without_a_total_go_by_the_agent() {
    let counts = |input: u64| {
        json!({"inputTokens": input, "outputTokens": 5, "cacheReadTokens": 100,
            "_meta": {"tokenUsage": [{"model": "m", "usage": {"inputTokens": input,
                "outputTokens": 5, "cachedReadTokens": 100, "cachedWriteTokens": 20}}]}})
    };
    for (input, cached_in_input) in [(10, false), (130, true)] {
        let used = total(&[counts(input)], None, &json!({}), cached_in_input);
        assert_eq!(used, json!({"input": 130, "cached": 100, "output": 5}));
    }
}

#[test]
fn what_is_not_known_is_left_out_and_is_not_zero() {
    let none = json!({});
    assert_eq!(total(&[], None, &none, false), Value::Null);
    assert_eq!(of(None, &Map::new(), false), None);
    assert_eq!(total(&[json!({})], None, &none, false), Value::Null);
    assert_eq!(
        total(&[json!({"outputTokens": 7})], None, &none, false),
        json!({"output": 7})
    );
    // A known 0 stays.
    assert_eq!(
        total(&[json!({"inputTokens": 0})], None, &none, false),
        json!({"input": 0})
    );
    for broken in [
        json!({"context": {"used": 5}}),
        json!({"context": {"used": 5, "size": 0}}),
        json!({"cost": {"amount": 1, "currency": "not a currency"}}),
        json!({"cost": {"amount": null, "currency": "USD"}}),
    ] {
        let used = total(&[json!({"_meta": broken})], None, &none, false);
        assert_eq!(used, Value::Null, "{broken}");
    }
}

#[test]
fn the_context_is_the_running_turns_then_the_sessions_then_the_last_turns() {
    let used = |turns: &[Value], active, meta: Value| {
        total(turns, active, &meta, false)["context"]["used"].clone()
    };
    let kept = json!({"acpContext": {"used": 70, "size": 200_000}});
    assert_eq!(used(&[codex()], Some(claude()), kept.clone()), 135);
    assert_eq!(used(&[codex()], None, kept.clone()), 70);
    // A running turn that has not said it yet.
    assert_eq!(used(&[codex()], Some(json!({})), kept), 70);
    assert_eq!(used(&[claude(), codex(), json!({})], None, json!({})), 150);
}

#[test]
fn the_newest_cost_is_the_sessions_so_far() {
    let later = json!({"_meta": {"cost": {"amount": 0.75, "currency": "USD"}}});
    let used = total(&[claude()], Some(later), &json!({}), false);
    assert_eq!(used["cost"], json!({"amount": 0.75, "currency": "USD"}));
    assert_eq!(used["input"], 130);
}

#[test]
fn the_limits_are_the_plans_own_and_not_one_models() {
    let plan = json!({"acpQuota": {"pools": [
        {"poolId": "seven_day_opus", "meters": [{"usedPercent": 77, "window": "P7D"}]},
        {"poolId": "plan", "meters": [
            {"usedPercent": 40, "window": "P7D"},
            {"usedPercent": 99, "window": "P7D"},
            {"usedPercent": 12.5, "window": "PT5H", "resetsAt": "2100-01-01T05:00:00.000Z"}]}]}});
    assert_eq!(
        total(&[], None, &plan, false),
        json!({"limits": [
            {"window": "PT5H", "used_percent": 12.5, "resets_at": "2100-01-01T05:00:00.000Z"},
            {"window": "P7D", "used_percent": 40}]})
    );
    let codex = json!({"acpQuota": {"pools": [{"poolId": "codex", "meters": [
        {"window": "P7D", "resetsAt": "soon"}, {"usedPercent": 1, "window": "P30D"}]}]}});
    assert_eq!(
        total(&[], None, &codex, true),
        json!({"limits": [{"window": "P7D"}]})
    );
    for none in [
        json!({}),
        json!({"pools": []}),
        json!({"pools": [{"poolId": "plan"}]}),
    ] {
        assert_eq!(
            total(&[], None, &json!({"acpQuota": none}), false),
            Value::Null
        );
    }
}

#[test]
fn counts_too_large_to_add_do_not_stop_the_chat() {
    let usage = json!({"inputTokens": i64::MAX, "outputTokens": 1, "cacheReadTokens": i64::MAX,
        "_meta": {"acp": {"inputTokens": u64::MAX, "outputTokens": u64::MAX, "thoughtTokens": 1,
            "cachedReadTokens": u64::MAX, "cachedWriteTokens": u64::MAX, "totalTokens": 7}}});
    let used = total(&[usage], None, &json!({}), false);
    assert_eq!(used["input"], json!(u64::MAX));
}
