//! What a session's agent reported, worked out once for every app.
//!
//! Agents report notices and usage in several places and count differently.
//! A session's `_meta.labby` has the answer: [`notices`] a person should see
//! and the [`usage`] of its own chat. What each agent said stays beside it.

pub(crate) mod notices;
pub(crate) mod usage;

use serde_json::{Map, Value, json};

/// The key in a session's `_meta` for the host's own answers.
pub(crate) const KEY: &str = "labby";

/// One answer in a session's `_meta`.
pub(crate) fn of<'a>(meta: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    meta.get(KEY)?.get(name)
}

/// Set or remove one answer, and leave the others.
pub(crate) fn set(meta: &mut Map<String, Value>, name: &str, value: Option<Value>) {
    let own = meta.entry(KEY).or_insert_with(|| json!({}));
    if !own.is_object() {
        *own = json!({});
    }
    let Some(fields) = own.as_object_mut() else {
        return;
    };
    match value {
        Some(value) => drop(fields.insert(name.to_owned(), value)),
        None => drop(fields.remove(name)),
    }
    if fields.is_empty() {
        meta.remove(KEY);
    }
}
