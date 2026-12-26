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
/// Most models one turn is split into. The rest are added up under no name.
pub(super) const MAX_MODELS: usize = 32;
/// Longest model name kept.
pub(super) const MAX_MODEL_NAME: usize = 128;

const TOTAL: &[&str] = &["totalTokens"];
const INPUT: &[&str] = &["inputTokens"];
const OUTPUT: &[&str] = &["outputTokens"];
const THOUGHT: &[&str] = &["thoughtTokens", "reasoningOutputTokens"];
const CACHE_READ: &[&str] = &["cachedReadTokens", "cachedInputTokens"];
const CACHE_WRITE: &[&str] = &["cachedWriteTokens", "cacheWriteInputTokens"];

/// Tokens of one model. A count the agent did not give is `None`, not zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counts {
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
    /// Nothing used, and known to be so.
    pub(super) const ZERO: Self = Self {
        input: Some(0),
        cache_read: Some(0),
        cache_write: Some(0),
        output: Some(0),
    };

    pub(super) fn all(self) -> [Option<u64>; 4] {
        [self.input, self.cache_read, self.cache_write, self.output]
    }

    /// Whether the agent gave any count.
    #[must_use]
    pub fn is_known(self) -> bool {
        self.all().iter().any(Option::is_some)
    }

    /// The known counts added up.
    #[must_use]
    pub fn total(self) -> Option<u64> {
        self.all().into_iter().fold(None, sum)
    }

    /// The least and the most uncached input these tokens can cost as much as.
    /// Reading the cache costs a twentieth to a tenth of input, by model.
    /// Writing it costs a quarter more than input, or twice as much for an
    /// hour, and the counts do not say which. Output costs five times as much.
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn weight(self) -> (f64, f64) {
        let [input, cache_read, cache_write, output] =
            self.all().map(|count| count.unwrap_or(0) as f64);
        let known = input + output * 5.0;
        (
            known + cache_read * 0.05 + cache_write * 1.25,
            known + cache_read * 0.1 + cache_write * 2.0,
        )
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

    pub(crate) fn add(&mut self, other: Self) {
        self.input = sum(self.input, other.input);
        self.cache_read = sum(self.cache_read, other.cache_read);
        self.cache_write = sum(self.cache_write, other.cache_write);
        self.output = sum(self.output, other.output);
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

/// What one model of a turn used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUse {
    /// The model, when the agent or the session's settings name it.
    pub model: Option<String>,
    /// Its tokens.
    #[serde(flatten)]
    pub counts: Counts,
}

/// Add `counts` to `model`'s entry in `models`.
pub(super) fn add_model(models: &mut Vec<ModelUse>, model: Option<&str>, counts: Counts) {
    let model = model.and_then(model_name);
    let known = models.iter().position(|entry| entry.model == model);
    let at = known.or_else(|| {
        (models.len() >= MAX_MODELS).then(|| {
            let unnamed = models.iter().position(|entry| entry.model.is_none());
            unnamed.unwrap_or(models.len() - 1)
        })
    });
    if let Some(at) = at {
        let entry = &mut models[at];
        if known.is_none() {
            entry.model = None;
        }
        entry.counts.add(counts);
    } else {
        models.push(ModelUse { model, counts });
    }
}

/// A model's name as it is kept, or `None` for one that is no name.
fn model_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && name.len() <= MAX_MODEL_NAME && !name.chars().any(char::is_control))
        .then(|| name.to_owned())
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
