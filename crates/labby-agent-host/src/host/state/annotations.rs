//! Comments on files: a session's `ahp-annotations:` channel.
//!
//! They are kept with the session's extras, so they outlive a restart.

use std::collections::HashSet;

use ahp::reducers::{ReduceOutcome, apply_action_to_annotations};
use ahp_types::actions::StateAction;
use ahp_types::state::{Annotation, AnnotationsState, TextPosition};
use serde_json::{Value, json};

use super::{Core, SessionEntry, to_value};
use crate::host::dispatchable::{annotations_uri, session_of_annotations};

/// The most a session's annotations can take, encoded.
const MOST_BYTES: usize = 1 << 20;

fn encoded(value: &impl serde::Serialize) -> usize {
    serde_json::to_string(value).map_or(0, |text| text.len())
}

/// Why the host does not take a client's action, if it does not. `chat_of`
/// tells which session a chat belongs to.
pub(super) fn refusal(
    uri: &str,
    entry: &SessionEntry,
    action: &StateAction,
    chat_of: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let kept = &entry.extras.annotations;
    if entry.extras_unread {
        return Some(
            "this session's saved annotations could not be read; restart Labby to read them again"
                .to_owned(),
        );
    }
    // First, so that nothing below looks at more than this.
    if encoded(action) > MOST_BYTES || grows_too_large(kept, action) {
        return Some("this session's annotations take no more than 1 MiB together; shorten this one or remove others".to_owned());
    }
    let (origin, range) = match action {
        StateAction::AnnotationsSet(set) => {
            let entries = &set.annotation.entries;
            if entries.is_empty() {
                return Some("an annotation needs at least one entry".to_owned());
            }
            let mut ids = HashSet::new();
            if !entries.iter().all(|entry| ids.insert(&entry.id)) {
                return Some(
                    "two entries of the annotation have the same id; give each its own".to_owned(),
                );
            }
            if set.annotation.resolved && !kept.iter().any(|a| a.id == set.annotation.id) {
                return Some(
                    "a new annotation is not resolved yet; set it first, then resolve it"
                        .to_owned(),
                );
            }
            (Some(&set.annotation.origin), set.annotation.range.as_ref())
        }
        StateAction::AnnotationsUpdated(update) => (update.origin.as_ref(), update.range.as_ref()),
        StateAction::AnnotationsEntryRemoved(removed) => {
            let last = kept
                .iter()
                .find(|annotation| annotation.id == removed.annotation_id)
                .is_some_and(|annotation| {
                    annotation.entries.len() == 1 && annotation.entries[0].id == removed.entry_id
                });
            if last {
                let why = "an annotation keeps at least one entry; remove the annotation instead";
                return Some(why.to_owned());
            }
            (None, None)
        }
        _ => (None, None),
    };
    // One that is kept stays right when its chat goes or moves.
    if let Some(origin) = origin.filter(|origin| !kept.iter().any(|a| a.origin == **origin)) {
        if origin.session != uri {
            return Some("the annotation's origin is another session; set it on that session's annotations channel".to_owned());
        }
        let chat = origin.chat.as_deref();
        if chat.is_some_and(|chat| chat_of(chat).as_deref() != Some(uri)) {
            return Some("the annotation's origin is a chat this session does not have".to_owned());
        }
    }
    range
        .filter(|range| {
            let place = |at: &TextPosition| (at.line, at.character);
            let (start, end) = (place(&range.start), place(&range.end));
            start.0 < 0 || start.1 < 0 || end.1 < 0 || end < start
        })
        .map(|_| "the annotation's range is negative or ends before it starts".to_owned())
}

/// Whether an action adds to what is kept and takes it over the limit.
fn grows_too_large(kept: &[Annotation], action: &StateAction) -> bool {
    let before = encoded(&kept);
    if before + encoded(action) <= MOST_BYTES {
        return false;
    }
    let mut state = AnnotationsState {
        annotations: kept.to_vec(),
    };
    apply_action_to_annotations(&mut state, action);
    let after = encoded(&state.annotations);
    after > MOST_BYTES && after > before
}

pub(super) fn apply(entry: &mut SessionEntry, action: &StateAction) -> ReduceOutcome {
    let mut state = AnnotationsState {
        annotations: std::mem::take(&mut entry.extras.annotations),
    };
    let outcome = apply_action_to_annotations(&mut state, action);
    entry.extras.annotations = state.annotations;
    outcome
}

pub(super) fn snapshot(entry: &SessionEntry) -> Value {
    json!({"annotations": to_value(&entry.extras.annotations)})
}

/// The counts a session's summary shows.
pub(super) fn summary(uri: &str, entry: &SessionEntry) -> Value {
    let kept = &entry.extras.annotations;
    let entries: usize = kept.iter().map(|annotation| annotation.entries.len()).sum();
    json!({
        "resource": annotations_uri(uri),
        "annotationCount": kept.len(),
        "entryCount": entries,
    })
}

impl Core {
    /// The session whose annotations channel `uri` is.
    pub(super) fn annotated(&self, uri: &str) -> Option<&SessionEntry> {
        self.sessions
            .get(&session_of_annotations(uri)?)
            .filter(|entry| entry.parent.is_none())
    }

    pub(super) fn annotated_mut(&mut self, uri: &str) -> Option<&mut SessionEntry> {
        self.sessions.get_mut(&session_of_annotations(uri)?)
    }

    /// A session's annotations, for its agents.
    pub(in crate::host) fn annotations(&self, session: &str) -> Vec<Annotation> {
        self.sessions
            .get(session)
            .map(|entry| entry.extras.annotations.clone())
            .unwrap_or_default()
    }
}
