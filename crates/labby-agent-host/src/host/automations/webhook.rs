//! Webhook triggers: whether a request is genuine, whether its event is one
//! the trigger asks for, and which conversation it belongs to.
//!
//! Everything here is a pure function of the request. A sender writes the body,
//! so nothing in it is quoted in a reason or a log line.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit as _, Mac as _};
use jiff::Timestamp;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// The `type` of the event trigger.
pub(crate) const WEBHOOK: &str = "webhook";

/// How far a signed time may be from now, as Standard Webhooks advises.
const TOLERANCE_SECONDS: u64 = 300;
/// Most signatures looked at in one header. A sender that changes its key
/// sends two.
const MAX_SIGNATURES: usize = 10;
const MAX_ID: usize = 200;
const MAX_FIELDS: usize = 20;
/// Most memory one compiled pattern takes, in bytes.
const MAX_PATTERN: usize = 256 << 10;

/// How a sender proves that a request is its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Scheme {
    /// Standard Webhooks: Roam and others.
    Standard,
    /// `X-Hub-Signature-256`. It signs no time and no id.
    Github,
}

/// A field that can stand in one of several places, the first there is.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum Field {
    At(String),
    FirstOf(Vec<String>),
}

impl Field {
    fn pointers(&self) -> &[String] {
        match self {
            Self::At(pointer) => std::slice::from_ref(pointer),
            Self::FirstOf(pointers) => pointers,
        }
    }

    fn of<'a>(&self, event: &'a Value) -> Option<&'a Value> {
        let mut found = self.pointers().iter().map(|at| event.pointer(at));
        found.find_map(|value| value.filter(|value| !value.is_null()))
    }
}

/// A trigger's `config`. Fields are named by JSON pointer.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Config {
    signature: Scheme,
    /// Each field must have one of its values.
    #[serde(default)]
    only: BTreeMap<String, Vec<Value>>,
    /// No field may have one of its values.
    #[serde(default)]
    never: BTreeMap<String, Vec<Value>>,
    /// Each field must be a text its pattern is found in: a free check for
    /// messages that ask nothing, before an agent starts.
    #[serde(default, deserialize_with = "patterns")]
    matches: BTreeMap<String, Regex>,
    /// Events that agree in all of these go to one session. With none, each
    /// event gets its own.
    #[serde(default)]
    conversation: Vec<Field>,
    /// What tells one event from another, when that is not the request's id.
    #[serde(default)]
    event_id: Option<String>,
}

/// Patterns run in time linear in the text, and small ones only, so neither
/// the owner nor a sender can make one that holds up the host.
fn patterns<'de, D: Deserializer<'de>>(raw: D) -> Result<BTreeMap<String, Regex>, D::Error> {
    let raw = BTreeMap::<String, String>::deserialize(raw)?;
    raw.into_iter()
        .map(|(at, pattern)| {
            let built = RegexBuilder::new(&pattern).size_limit(MAX_PATTERN).build();
            Ok((at, built.map_err(serde::de::Error::custom)?))
        })
        .collect()
}

impl Config {
    pub(crate) fn parse(config: Option<&serde_json::Map<String, Value>>) -> Result<Self, String> {
        let config = Value::Object(config.cloned().unwrap_or_default());
        let config: Self = serde_json::from_value(config).map_err(|error| error.to_string())?;
        let mut pointers: Vec<&String> = config.only.keys().chain(config.never.keys()).collect();
        pointers.extend(config.matches.keys());
        pointers.extend(config.conversation.iter().flat_map(Field::pointers));
        pointers.extend(&config.event_id);
        if pointers.len() > MAX_FIELDS {
            return Err(format!("it names more than {MAX_FIELDS} fields"));
        }
        if let Some(pointer) = pointers.iter().find(|pointer| !pointer.starts_with('/')) {
            return Err(format!(
                "{pointer:?} is not a JSON pointer such as \"/data/chatId\""
            ));
        }
        if config.only.is_empty() {
            // Else everybody who can make the sender send could start agents.
            return Err(
                "`only` must name at least one field and its values, such as who may start a run"
                    .to_owned(),
            );
        }
        Ok(config)
    }
}

/// What a request claims, from its headers.
#[derive(Debug, Default)]
pub struct Signed<'a> {
    /// `webhook-id`
    pub id: Option<&'a str>,
    /// `webhook-timestamp`
    pub timestamp: Option<&'a str>,
    /// `webhook-signature`, or `x-hub-signature-256`
    pub signature: Option<&'a str>,
}

/// Whether `key` signed this request, not long ago. Returns the id by which a
/// repeated one is known, which the signature covers.
fn verify(
    scheme: Scheme,
    key: &[u8],
    signed: &Signed<'_>,
    body: &[u8],
    now: Timestamp,
) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    let signature = signed.signature?;
    match scheme {
        Scheme::Standard => {
            let id = signed
                .id
                .filter(|id| !id.is_empty() && id.len() <= MAX_ID)?;
            let timestamp = signed.timestamp?;
            let at: i64 = timestamp.parse().ok()?;
            if at.abs_diff(now.as_second()) > TOLERANCE_SECONDS {
                return None;
            }
            mac.update(format!("{id}.{timestamp}.").as_bytes());
            mac.update(body);
            signature
                .split(' ')
                .take(MAX_SIGNATURES)
                .filter_map(|part| STANDARD.decode(part.strip_prefix("v1,")?).ok())
                .any(|tag| mac.clone().verify_slice(&tag).is_ok())
                .then(|| id.to_owned())
        }
        Scheme::Github => {
            let tag = unhex(signature.strip_prefix("sha256=")?)?;
            mac.update(body);
            mac.verify_slice(&tag).ok()?;
            // `X-GitHub-Delivery` is not signed, so who caught a request could
            // send it again under another.
            Some(hash([body]))
        }
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

/// One name for several parts, which no other parts can have.
fn hash<const N: usize>(parts: [&[u8]; N]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    let bytes = digest.finalize();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An event to start or continue a session for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Event {
    /// The same for a repeated delivery.
    pub(crate) id: String,
    /// The same for events of one conversation.
    pub(crate) conversation: Option<String>,
    pub(crate) body: Value,
}

/// What became of a request.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Verdict {
    Run(Event),
    /// Genuine, and not what the trigger asks for: why.
    Skip(&'static str),
    /// Not signed by the trigger's key, or too old.
    Forged,
    /// Signed, but not an event the trigger can read: why.
    Unreadable(&'static str),
}

/// Judge a request to a trigger.
pub(crate) fn judge(
    config: &Config,
    key: &[u8],
    signed: &Signed<'_>,
    body: &[u8],
    now: Timestamp,
) -> Verdict {
    let Some(id) = verify(config.signature, key, signed, body, now) else {
        return Verdict::Forged;
    };
    let Ok(event) = serde_json::from_slice::<Value>(body) else {
        return Verdict::Unreadable("the body is not JSON");
    };
    let has = |(at, values): (&String, &Vec<Value>)| {
        event
            .pointer(at)
            .is_some_and(|value| values.contains(value))
    };
    if !config.only.iter().all(has) {
        return Verdict::Skip("a field does not have a value the trigger's `only` asks for");
    }
    if config.never.iter().any(has) {
        return Verdict::Skip("a field has a value the trigger's `never` excludes");
    }
    let found = |(at, pattern): (&String, &Regex)| {
        let text = event.pointer(at).and_then(Value::as_str);
        text.is_some_and(|text| pattern.is_match(text))
    };
    if !config.matches.iter().all(found) {
        return Verdict::Skip("a text does not match the trigger's `matches`");
    }
    let id = match &config.event_id {
        None => id,
        Some(at) => match event.pointer(at) {
            Some(Value::String(own)) if !own.is_empty() && own.len() <= MAX_ID => own.clone(),
            Some(Value::Number(own)) => own.to_string(),
            _ => return Verdict::Unreadable("the trigger's `eventId` field is not there"),
        },
    };
    let conversation = if config.conversation.is_empty() {
        None
    } else {
        let parts: Option<Vec<&Value>> = config
            .conversation
            .iter()
            .map(|field| field.of(&event))
            .collect();
        let Some(parts) = parts else {
            return Verdict::Unreadable("a field of the trigger's `conversation` is not there");
        };
        let parts = serde_json::to_vec(&parts).unwrap_or_default();
        Some(hash([&parts]))
    };
    Verdict::Run(Event {
        id,
        conversation,
        body: event,
    })
}

#[cfg(test)]
mod tests;
