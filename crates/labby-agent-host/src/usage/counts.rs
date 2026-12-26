//! What an agent says a turn used, as four counts that do not overlap.
//!
//! Agents disagree on what `inputTokens` holds. Claude leaves cached tokens
//! out of it, Codex counts them in it. Which one a report means shows in its
//! own `totalTokens`, so the numbers decide and not the agent's name. A report
//! that fits neither is refused: an unknown count is better than a wrong one.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// More tokens than any turn can use, so a count above it is an error.
pub(super) const MAX_COUNT: u64 = 1_000_000_000_000;
const TOTAL: &[&str] = &["totalTokens"];
const INPUT: &[&str] = &["inputTokens"];
const OUTPUT: &[&str] = &["outputTokens"];
const THOUGHT: &[&str] = &["thoughtTokens", "reasoningOutputTokens"];
const CACHE_READ: &[&str] = &["cachedReadTokens", "cachedInputTokens"];
const CACHE_WRITE: &[&str] = &["cachedWriteTokens", "cacheWriteInputTokens"];

/// Tokens of one model. A count the agent did not give is `None`, not zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Counts {
    /// Input that was not read from or written to a cache.
    pub input: Option<u64>,
    /// Input read from the provider's cache.
    pub cache_read: Option<u64>,
    /// Input written to the provider's cache.
    pub cache_write: Option<u64>,
    /// Output, reasoning included.
    pub output: Option<u64>,
}

/// `a + b`, where one that is not known does not hide the other.
pub(super) fn sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (one, other) => one.or(other),
    }
}

impl Counts {
    pub(super) fn all(self) -> [Option<u64>; 4] {
        [self.input, self.cache_read, self.cache_write, self.output]
    }

    /// The known counts added up.
    #[must_use]
    pub(crate) fn total(self) -> Option<u64> {
        self.all().into_iter().fold(None, sum)
    }

    /// These counts under ACP's names, as the agent itself gives them. With
    /// `cached_in_input` it counts cached input as input too.
    pub(crate) fn as_acp(self, cached_in_input: bool) -> Map<String, Value> {
        let cached = self.cache_read.unwrap_or(0) + self.cache_write.unwrap_or(0);
        let input = self
            .input
            .map(|input| input + if cached_in_input { cached } else { 0 });
        [
            ("inputTokens", input),
            ("outputTokens", self.output),
            ("cachedReadTokens", self.cache_read),
            ("cachedWriteTokens", self.cache_write),
        ]
        .into_iter()
        .filter_map(|(name, count)| Some((name.to_owned(), json!(count?))))
        .collect()
    }

    /// Read a `Usage` object of ACP, or one entry of an adapter's quota.
    pub(super) fn read(usage: &Value) -> Result<Self, &'static str> {
        let total = count(usage, TOTAL)?;
        let input = count(usage, INPUT)?;
        let output = count(usage, OUTPUT)?;
        let thought = count(usage, THOUGHT)?.unwrap_or(0);
        let cache_read = count(usage, CACHE_READ)?;
        let cache_write = count(usage, CACHE_WRITE)?;
        if input.is_none() && output.is_none() {
            return Err("it has no input or output count");
        }
        let cached = cache_read.unwrap_or(0) + cache_write.unwrap_or(0);
        let sent = input.unwrap_or(0);
        let written = output.unwrap_or(0);
        let (cache_in_input, thought_apart) = match total {
            None => (false, false),
            Some(total) if total == sent + written => (true, false),
            Some(total) if total == sent + cached + written => (false, false),
            Some(total) if total == sent + written + thought => (true, true),
            Some(total) if total == sent + cached + written + thought => (false, true),
            Some(_) => return Err("its counts do not add up to its total"),
        };
        let input = if cache_in_input {
            match input {
                Some(input) => Some(
                    input
                        .checked_sub(cached)
                        .ok_or("it has more cached input than input")?,
                ),
                None => None,
            }
        } else {
            input
        };
        Ok(Self {
            input,
            cache_read,
            cache_write,
            output: if thought_apart {
                Some(written + thought)
            } else {
                output
            },
        })
    }
}

/// The first of `names` that `usage` has. `null` is a count not given.
fn count(usage: &Value, names: &[&str]) -> Result<Option<u64>, &'static str> {
    let Some(value) = names
        .iter()
        .find_map(|name| usage.get(name).filter(|value| !value.is_null()))
    else {
        return Ok(None);
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = value.as_u64().or_else(|| {
        // Some agents write whole numbers as `12.0`.
        value
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (0.0..=1e12).contains(n))
            .map(|n| n as u64)
    });
    count
        .filter(|count| *count <= MAX_COUNT)
        .map(Some)
        .ok_or("one of its counts is not a whole number of tokens")
}

/// What the answer to a prompt says the turn used, by model.
///
/// `_meta.quota` comes first: it splits the turn by model and, with Claude,
/// also holds what the turn's subagents used, which `usage` does not.
pub(crate) fn of_prompt(
    result: &Value,
    model: Option<&str>,
) -> Result<Vec<(Option<String>, Counts)>, &'static str> {
    let quota = result.pointer("/_meta/quota");
    let by_model = quota
        .and_then(|quota| quota.get("model_usage"))
        .and_then(Value::as_array)
        .filter(|models| !models.is_empty());
    if let Some(models) = by_model {
        return models
            .iter()
            .map(|entry| {
                let counts = entry.get("token_count").unwrap_or(entry);
                let model = entry.get("model").and_then(Value::as_str);
                Ok((model.map(str::to_owned), Counts::read(counts)?))
            })
            .collect();
    }
    let usage = result
        .get("usage")
        .filter(|usage| usage.is_object())
        .or_else(|| quota.and_then(|quota| quota.get("token_count")))
        .filter(|usage| usage.is_object())
        .ok_or("the agent did not say what it used")?;
    Ok(vec![(model.map(str::to_owned), Counts::read(usage)?)])
}

/// Whether an answer says that nothing was used. From a turn that was stopped
/// it only means that the agent had not counted yet.
pub(crate) fn all_zero(models: &[(Option<String>, Counts)]) -> bool {
    models
        .iter()
        .all(|(_, counts)| counts.total().unwrap_or(0) == 0)
}
