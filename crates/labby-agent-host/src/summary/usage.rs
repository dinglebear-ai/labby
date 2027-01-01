//! What a chat used, in one shape for every agent: the tokens of all its
//! turns, and the newest context, cost and plan limits. A number that is not
//! known is left out, and is never 0.

use ahp_types::state::{ChatState, UsageInfo};
use serde_json::{Map, Value, json};

/// The windows of a plan that are shown, as ACP's quota meters name them.
const WINDOWS: [&str; 2] = ["PT5H", "P7D"];

/// The usage of `chat` in a session with this `_meta`, or `None` when nothing
/// is known. `cached_in_input` says how the agent counts cached input in a
/// report that does not show it.
pub(crate) fn of(
    chat: Option<&ChatState>,
    meta: &Map<String, Value>,
    cached_in_input: bool,
) -> Option<Value> {
    let turns = chat.map(|chat| chat.turns.as_slice()).unwrap_or_default();
    let active = chat.and_then(|chat| chat.active_turn.as_ref()?.usage.as_ref());
    // Oldest first. A turn keeps its usage whole, so nothing counts twice.
    let used: Vec<&UsageInfo> = turns
        .iter()
        .filter_map(|turn| turn.usage.as_ref())
        .chain(active)
        .collect();

    let mut totals = [None; 3];
    for usage in &used {
        for (total, count) in totals.iter_mut().zip(tokens(usage, cached_in_input)) {
            *total = crate::usage::sum(*total, count);
        }
    }
    let mut out = Map::new();
    for (name, total) in ["input", "cached", "output"].into_iter().zip(totals) {
        if let Some(total) = total {
            out.insert(name.to_owned(), json!(total));
        }
    }

    let newest = |read: fn(&Value) -> Option<Value>, name: &str| {
        let all = used.iter().rev();
        all.filter_map(|usage| usage.meta.as_ref()?.get(name))
            .find_map(read)
    };
    // What the session says between turns is newer than any ended turn's.
    let context = active
        .and_then(|usage| context(usage.meta.as_ref()?.get("context")?))
        .or_else(|| context(meta.get(crate::map::CONTEXT_KEY)?))
        .or_else(|| newest(context, "context"));
    let limits = meta.get(crate::map::QUOTA_KEY).and_then(limits);
    for (name, value) in [
        ("context", context),
        // It is the whole session's so far, so it is not added up.
        ("cost", newest(cost, "cost")),
        ("limits", limits),
    ] {
        if let Some(value) = value {
            out.insert(name.to_owned(), value);
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn count(value: Option<i64>) -> Option<u64> {
    value.and_then(|value| u64::try_from(value).ok())
}

/// A turn's input with all that was cached, the part read from the cache, and
/// its output.
fn tokens(usage: &UsageInfo, cached_in_input: bool) -> [Option<u64>; 3] {
    let input = count(usage.input_tokens);
    let read = count(usage.cache_read_tokens);
    let output = count(usage.output_tokens);
    let meta = usage.meta.as_ref();
    let calls: Vec<&Value> = match meta.and_then(|meta| meta.get("tokenUsage")?.as_array()) {
        Some(models) => models.iter().map(|model| &model["usage"]).collect(),
        None => meta.and_then(|meta| meta.get("acp")).into_iter().collect(),
    };
    let of = |call: &Value, name: &str| call[name].as_u64().unwrap_or(0);
    // The counts are the agent's own, and may be too large to add.
    let add = |counts: &[u64]| counts.iter().fold(0_u64, |sum, it| sum.saturating_add(*it));
    // A report's own total shows whether its input has the cached part in it.
    let shown = calls.iter().find_map(|call| {
        let cached = add(&[of(call, "cachedReadTokens"), of(call, "cachedWriteTokens")]);
        let total = call["totalTokens"].as_u64().filter(|_| cached > 0)?;
        let sent = add(&[of(call, "inputTokens"), of(call, "outputTokens")]);
        let thought = of(call, "thoughtTokens");
        if total == sent || total == add(&[sent, thought]) {
            Some(true)
        } else {
            (total == add(&[sent, cached]) || total == add(&[sent, cached, thought]))
                .then_some(false)
        }
    });
    let input = if shown.unwrap_or(cached_in_input) {
        input
    } else {
        let wrote: Vec<u64> = calls.iter().map(|it| of(it, "cachedWriteTokens")).collect();
        input.map(|input| add(&[input, read.unwrap_or(0), add(&wrote)]))
    };
    [input, read, output]
}

fn context(context: &Value) -> Option<Value> {
    let used = context["used"].as_u64()?;
    let size = context["size"].as_u64().filter(|size| *size > 0)?;
    Some(json!({"used": used, "size": size}))
}

fn cost(cost: &Value) -> Option<Value> {
    let amount = cost["amount"].as_f64()?;
    let currency = cost["currency"].as_str()?;
    let is_code = currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_uppercase());
    (amount >= 0.0 && is_code).then(|| json!({"amount": cost["amount"], "currency": currency}))
}

/// The limits of the agent's own plan. Its other pools are one model's, or
/// credits, and a pool can have more meters for one window: the first counts.
fn limits(quota: &Value) -> Option<Value> {
    let pools = quota["pools"].as_array()?;
    let plan = pools
        .iter()
        .find(|pool| pool["poolId"] == "plan" || pool["poolId"] == "codex")?;
    let meters = plan["meters"].as_array()?;
    let limits: Vec<Value> = WINDOWS
        .iter()
        .filter_map(|window| {
            let meter = meters.iter().find(|meter| meter["window"] == *window)?;
            let mut limit = json!({"window": window});
            if meter["usedPercent"].is_number() {
                limit["used_percent"] = meter["usedPercent"].clone();
            }
            if let Some(at) = meter["resetsAt"].as_str()
                && at.parse::<jiff::Timestamp>().is_ok()
            {
                limit["resets_at"] = json!(at);
            }
            Some(limit)
        })
        .collect();
    (!limits.is_empty()).then_some(Value::Array(limits))
}

#[cfg(test)]
mod tests;
