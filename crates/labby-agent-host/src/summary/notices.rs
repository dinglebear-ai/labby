//! The notices a person should see of what an agent host passes on under a
//! session's `_meta.acp`. Most of that is bookkeeping, which is dropped here so
//! that no app has to know the list.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::provider::{
    AGENT_STATE_METHOD, INSTRUCTIONS_IN_PROMPT_METHOD, STDERR_METHOD, STRAY_RESPONSE_METHOD,
    redact_text,
};

/// Most notices a session keeps; the oldest goes first.
const MAX_NOTICES: usize = 16;
/// Longest text of one, in characters.
const MAX_CHARS: usize = 2_000;

const SIGNED_OUT: &str =
    "The agent is signed out. Sign it in again on the computer that Labby runs on.";

/// How a notice starts that the chat's history could not be read.
const UNREAD: &str = "Labby could not read the earlier messages: ";
const STEERING: &str = "_session/steering";

/// Messages that tell a person nothing, or something the chat or the session
/// shows already: by the kind of a `session/update`, or else by method.
const UNSAID: [&str; 20] = [
    "user_message_chunk",
    "state_update",
    "plan_removed",
    "available_commands_update",
    "session_info_update",
    "usage_update",
    "config_option_update",
    "current_mode_update",
    "tool_call",
    "tool_call_update",
    "subagent_update",
    "session_message",
    "compaction_summary_chunk",
    "session/prompt",
    "createSession",
    "quota/status_update",
    "_auth/status_update",
    // What a program prints for its developers.
    STDERR_METHOD,
    STRAY_RESPONSE_METHOD,
    crate::provider::OUTPUT_METHOD,
];

/// A state that says something went wrong, or that the agent cannot go on.
static TROUBLE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        "(?i)fail|error|block|denied|refus|reject|timed|expir|interrupt|abort|cancel|disconnect\
         |unauth|limit|exceed|exhaust|unavail|unreachable|invalid|crash|overload|missing\
         |not.?found|offline|lost|killed|^stopped$",
    )
    .ok()
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    pub level: Level,
    pub text: String,
}

fn notice(level: Level, text: impl Into<String>) -> Option<Notice> {
    let text = text.into();
    Some(Notice { level, text })
}

/// One that the host has to tell itself.
pub(crate) fn warning(text: String) -> Notice {
    let level = Level::Warning;
    Notice { level, text }
}

/// The notice in a message passed on as `_meta.acp`, if it has one.
///
/// An agent's own titled notice is none here: the chat shows it as a part. Only
/// a subagent's has no such place, for which there is [`titled`].
pub(crate) fn of(acp: &Value) -> Option<Notice> {
    let method = acp["method"].as_str().unwrap_or_default();
    if method == INSTRUCTIONS_IN_PROMPT_METHOD {
        return notice(
            Level::Info,
            "This agent takes no separate instructions, so they went at the start of the first message.",
        );
    }
    let error = if method == STEERING {
        steering_error(acp)
    } else {
        Some(&acp["error"])
            .filter(|error| truthy(error))
            .map(error_text)
    };
    if let Some(why) = error {
        let what = match (acp["configId"].as_str(), method) {
            (Some(setting), _) => format!("Labby could not apply the {setting} setting: "),
            (None, STEERING) => {
                "The agent did not take a message sent while it worked: ".to_owned()
            }
            (None, "session/load") => UNREAD.to_owned(),
            (None, "") => "Labby could not apply a request: ".to_owned(),
            (None, method) => format!("Labby could not apply {method}: "),
        };
        return notice(Level::Warning, format!("{what}{why}"));
    }
    let params = &acp["params"];
    match (method, params["status"].as_str()) {
        // The login of a process whose sessions bring their own says nothing
        // of them. What does is the session's own `acpAuth`.
        ("auth/status_update", _) => return None,
        ("session/status", Some("saved")) => return None,
        ("session/status", Some("open")) => {
            return notice(Level::Info, "Another program has this session open too.");
        }
        _ => {}
    }
    let update = params.get("update").filter(|update| update.is_object());
    let kind = update.and_then(|update| update["sessionUpdate"].as_str());
    if UNSAID.contains(&kind.unwrap_or(method)) {
        return None;
    }
    if let Some(update) = update {
        if kind == Some("agent_message_chunk") {
            let what = match update["content"]["type"].as_str() {
                Some("text") => return None,
                Some("image") => "a picture",
                _ => "something",
            };
            return notice(
                Level::Info,
                format!("The agent sent {what} that this chat cannot show."),
            );
        }
        if kind == Some("notice") && titled(update).is_some() {
            return None;
        }
    }
    // One with words, or that failed, shows. One that is only a name does not.
    let record = update.unwrap_or(params);
    let trouble = trouble(record);
    let said = words(record).or_else(|| trouble.clone())?;
    let method = match method {
        AGENT_STATE_METHOD => "agent",
        "" => "agent message",
        other => other,
    };
    let name: Vec<&str> = std::iter::once(method).chain(kind).collect();
    let name = name.join(" ").replace(['-', '_'], " ");
    let first = said.lines().next().unwrap_or_default();
    let level = if trouble.is_some() {
        Level::Warning
    } else {
        Level::Info
    };
    notice(level, format!("{}: {first}", name.trim()))
}

/// An ACP notice with a title, as the agent worded it.
pub(crate) fn titled(update: &Value) -> Option<Notice> {
    let part = crate::map::notice_part(update)?;
    let level = match update["severity"].as_str() {
        Some("info") => Level::Info,
        Some("error") => Level::Error,
        _ => Level::Warning,
    };
    notice(level, part["content"].as_str()?)
}

/// What a login that no longer works is told as.
pub(crate) fn signed_out(auth: &Value) -> Option<Notice> {
    (auth["state"] == "unauthenticated")
        .then(|| notice(Level::Warning, SIGNED_OUT))
        .flatten()
}

/// Add `notice` to a session's `_meta`. One said again while the same turn
/// runs is no news. With no turn running it replaces the one before, so that
/// an agent that starts again and again does not fill the list.
pub(crate) fn add(meta: &mut Map<String, Value>, notice: &Notice, turn: Option<&str>, at: &str) {
    let text = redact_text(notice.text.trim());
    let text: String = text.chars().take(MAX_CHARS).collect();
    if text.is_empty() {
        return;
    }
    let mut kept = list(meta);
    let same = |one: &Value| one["text"] == text.as_str() && one["turn"].as_str() == turn;
    if turn.is_some() && kept.iter().any(same) {
        return;
    }
    kept.retain(|one| !same(one));
    let mut entry = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "level": notice.level.name(),
        "text": text,
        "at": at,
    });
    if let Some(turn) = turn {
        entry["turn"] = json!(turn);
    }
    kept.push(entry);
    kept.drain(..kept.len().saturating_sub(MAX_NOTICES));
    super::set(meta, "notices", Some(Value::Array(kept)));
}

/// Take back that the agent is signed out.
pub(crate) fn signed_in(meta: &mut Map<String, Value>) {
    take_back(meta, SIGNED_OUT);
}

/// Whether the history is said to be unreadable.
pub(crate) fn unread(meta: &Map<String, Value>) -> bool {
    list(meta).iter().any(|one| starts(one, UNREAD))
}

/// Take back that the history could not be read, as it is read again or shows.
pub(crate) fn reading(meta: &mut Map<String, Value>) {
    take_back(meta, UNREAD);
}

fn take_back(meta: &mut Map<String, Value>, start: &str) {
    let mut kept = list(meta);
    kept.retain(|one| !starts(one, start));
    super::set(
        meta,
        "notices",
        (!kept.is_empty()).then_some(Value::Array(kept)),
    );
}

fn starts(notice: &Value, start: &str) -> bool {
    notice["text"]
        .as_str()
        .is_some_and(|text| text.starts_with(start))
}

fn list(meta: &Map<String, Value>) -> Vec<Value> {
    super::of(meta, "notices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false)) && *value != ""
}

/// Why the agent did not take a message into its running turn.
fn steering_error(acp: &Value) -> Option<String> {
    let answer = &acp["answer"];
    if let Some(error) = [&acp["error"], &answer["error"]]
        .into_iter()
        .find(|error| truthy(error))
    {
        return Some(error_text(error));
    }
    let outcome = answer["result"]["outcome"].as_str()?;
    (!matches!(outcome, "injected" | "startedNewTurn")).then(|| spaced(outcome))
}

fn error_text(error: &Value) -> String {
    error
        .as_str()
        .or_else(|| error["message"].as_str())
        .map_or_else(|| error.to_string(), str::to_owned)
}

/// A record, and the run it reports on.
fn records(record: &Value) -> [&Value; 2] {
    [record, &record["run"]]
}

fn worded(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// What a record says to a person, under whichever name it does.
fn words(record: &Value) -> Option<String> {
    const MAYBE_NESTED: [&str; 7] = [
        "message", "summary", "error", "reason", "details", "content", "text",
    ];
    const PLAIN: [&str; 6] = [
        "description",
        "statusMessage",
        "errorMessage",
        "error_message",
        "warning",
        "title",
    ];
    records(record).into_iter().find_map(|one| {
        let nested = MAYBE_NESTED.iter().find_map(|name| {
            let value = &one[name];
            worded(value)
                .or_else(|| worded(&value["message"]))
                .or_else(|| worded(&value["error"]["message"]))
        });
        nested
            .or_else(|| PLAIN.iter().find_map(|name| worded(&one[name])))
            .map(str::to_owned)
    })
}

/// What went wrong by a record's own state, in lower case.
fn trouble(record: &Value) -> Option<String> {
    records(record).into_iter().find_map(|one| {
        let state = ["status", "outcome", "state"].iter().find_map(|name| {
            let state = &one[name];
            let word = state["type"].as_str().or_else(|| state.as_str())?;
            is_trouble(word).then(|| spaced(word))
        });
        let failed = truthy(&one["error"])
            || one["is_error"] == true
            || one["isError"] == true
            || one["ok"] == false;
        state.or_else(|| failed.then(|| "failed".to_owned()))
    })
}

fn is_trouble(word: &str) -> bool {
    // "unlimited" is no limit reached.
    let word = word.to_lowercase().replace("unlimit", "");
    TROUBLE
        .as_ref()
        .is_some_and(|trouble| trouble.is_match(&word))
}

/// `rateLimited` and `rate_limited` as `rate limited`.
fn spaced(word: &str) -> String {
    let mut out = String::new();
    let mut low = false;
    for ch in word.chars() {
        if matches!(ch, '_' | '/' | '-') {
            out.push(' ');
        } else {
            if low && ch.is_ascii_uppercase() {
                out.push(' ');
            }
            out.extend(ch.to_lowercase());
        }
        low = ch.is_ascii_lowercase();
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests;
