//! Reading the schemes of a label envelope.

use serde_json::{Map, Value};

use super::{
    ACTION_METADATA_KEY, BASIC_SCHEME, DATA_CLASS_SCHEME, FIDES_SCHEME, MAX_SCHEMES, UNDO_SCHEME,
};

const MAX_SCHEME_ID_BYTES: usize = 128;

/// Whether a label on a tool says that its calls cannot be undone.
#[must_use]
pub fn says_impossible(scheme: &str, value: &Value) -> bool {
    match scheme {
        ACTION_METADATA_KEY => value.get("outcome").and_then(Value::as_str) == Some("irreversible"),
        UNDO_SCHEME => value.get("undo").and_then(Value::as_str) == Some("impossible"),
        _ => false,
    }
}

/// Whether ID is a scheme identifier the specification allows.
#[must_use]
pub fn is_scheme_id(id: &str) -> bool {
    id.len() <= MAX_SCHEME_ID_BYTES
        && id.starts_with(|first: char| first.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || matches!(char, '.' | '_' | '-' | '/'))
}

pub(super) fn schemes_of<'a>(
    meta: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    meta.get(key)
        .and_then(|envelope| envelope.get("schemes"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(id, _)| is_scheme_id(id))
        .map(|(id, value)| (id.as_str(), value))
}

/// The `schemes` of the KEY envelope in META, skipping malformed names. Those
/// Labby acts on come first, so padding cannot push them out.
pub fn envelope_schemes<'a>(
    meta: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    let known = |scheme: &str| {
        [BASIC_SCHEME, DATA_CLASS_SCHEME, FIDES_SCHEME, UNDO_SCHEME].contains(&scheme)
    };
    schemes_of(meta, key)
        .filter(move |(scheme, _)| known(scheme))
        .chain(schemes_of(meta, key).filter(move |(scheme, _)| !known(scheme)))
        .take(MAX_SCHEMES)
}
