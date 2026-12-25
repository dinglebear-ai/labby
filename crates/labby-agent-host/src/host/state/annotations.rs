//! Comments on files: a session's `ahp-annotations:` channel.
//!
//! They are kept with the session's extras, so they outlive a restart.

use ahp::reducers::{ReduceOutcome, apply_action_to_annotations};
use ahp_types::actions::StateAction;
use ahp_types::state::{Annotation, AnnotationsState};
use serde_json::{Value, json};

use super::{Core, SessionEntry, to_value};
use crate::host::dispatchable::{annotations_uri, session_of_annotations};

/// The most a session's annotations can take, encoded.
const MOST_BYTES: usize = 1 << 20;

fn encoded(value: &impl serde::Serialize) -> usize {
    serde_json::to_string(value).map_or(0, |text| text.len())
}

/// Why the host does not take a client's action, if it does not.
pub(super) fn refusal(uri: &str, entry: &SessionEntry, action: &StateAction) -> Option<String> {
    let kept = &entry.extras.annotations;
    if entry.extras_unread {
        return Some("this session's saved annotations could not be read".to_owned());
    }
    let origin = match action {
        StateAction::AnnotationsSet(set) => {
            let entries = &set.annotation.entries;
            if entries.is_empty() {
                return Some("an annotation needs at least one entry".to_owned());
            }
            let twice = |at: usize| entries[..at].iter().any(|e| e.id == entries[at].id);
            if (0..entries.len()).any(twice) {
                return Some("two entries of the annotation have the same id".to_owned());
            }
            Some(&set.annotation.origin)
        }
        StateAction::AnnotationsUpdated(update) => update.origin.as_ref(),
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
            None
        }
        _ => None,
    };
    if origin.is_some_and(|origin| origin.session != uri) {
        return Some("the annotation's origin is another session".to_owned());
    }
    let adds = !matches!(
        action,
        StateAction::AnnotationsRemoved(_) | StateAction::AnnotationsEntryRemoved(_)
    );
    (adds && encoded(kept) + encoded(action) > MOST_BYTES)
        .then(|| "this session's annotations take no more than 1 MiB together".to_owned())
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
        self.sessions.get(&session_of_annotations(uri)?)
    }

    pub(super) fn annotated_mut(&mut self, uri: &str) -> Option<&mut SessionEntry> {
        self.sessions.get_mut(&session_of_annotations(uri)?)
    }

    /// A session's annotations, for its agent.
    pub(in crate::host) fn annotations(&self, session: &str) -> Vec<Annotation> {
        self.sessions
            .get(session)
            .map(|entry| entry.extras.annotations.clone())
            .unwrap_or_default()
    }
}
