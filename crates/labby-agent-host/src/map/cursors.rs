//! The positions in a session that the agent can act at (ACP
//! `cursor_update`), listed in the session's `_meta` for clients.
//!
//! AHP has no cursor. Each entry keeps the agent's `cursorId`, `capabilities`
//! and `anchor`, and names the AHP chat it is in, with the turn that holds the
//! message or tool call the anchor names.

use serde_json::{Map, Value, json};

use super::turns::{field, text};
use super::{AcpMapper, set_meta};
use crate::SessionId;
use crate::host::Dispatcher;

/// The session `_meta` key that lists the usable cursors.
pub(crate) const CURSORS_KEY: &str = "acpCursors";

/// Most cursors kept for a session, newest last, and the largest one. Clients
/// get them again with every `session/metaChanged`.
const MAX_CURSORS: usize = 64;
const MAX_CURSOR_BYTES: usize = 2 * 1_024;

#[derive(Debug)]
struct Cursor {
    /// The subagent it is in, `None` for the session itself. An id means
    /// nothing in another conversation.
    child: Option<String>,
    id: String,
    /// Where it is, as the agent first said; it never moves.
    anchor: Value,
    turn_id: Option<String>,
    /// The methods that take it now.
    capabilities: Map<String, Value>,
}

/// Whether some method takes a cursor with these capabilities.
fn is_usable(capabilities: &Map<String, Value>) -> bool {
    capabilities
        .iter()
        .any(|(method, taken)| method != "_meta" && taken.is_object())
}

/// A session's cursors in the order the agent announced them.
#[derive(Debug, Default)]
pub(super) struct Cursors(Vec<Cursor>);

impl Cursors {
    /// Take an update; returns `false` for one that says nothing usable.
    pub(super) fn update(
        &mut self,
        child: Option<&str>,
        turn_id: Option<String>,
        update: &Value,
    ) -> bool {
        let Some(id) = text(update, "cursorId") else {
            return false;
        };
        if update.to_string().len() > MAX_CURSOR_BYTES {
            tracing::warn!(surface = "agent_host", "a session cursor is too long");
            return false;
        }
        let known = self
            .0
            .iter()
            .position(|cursor| cursor.id == id && cursor.child.as_deref() == child);
        let full = self.0.len() >= MAX_CURSORS;
        let usable = update
            .get("capabilities")
            .and_then(Value::as_object)
            .is_some_and(is_usable);
        if known.is_none() && !usable && (full || !field(update, "anchor").is_object()) {
            // One dropped here long ago, or with nothing to do or to place.
            return true;
        }
        let at = known.unwrap_or_else(|| {
            if full {
                let cleared = self.0.iter().position(|old| !is_usable(&old.capabilities));
                self.0.remove(cleared.unwrap_or(0));
            }
            self.0.push(Cursor {
                child: child.map(str::to_owned),
                id: id.to_owned(),
                anchor: Value::Null,
                turn_id: None,
                capabilities: Map::new(),
            });
            self.0.len() - 1
        });
        let Some(cursor) = self.0.get_mut(at) else {
            return false;
        };
        let anchor = field(update, "anchor");
        if cursor.anchor.is_null() && anchor.is_object() {
            cursor.anchor = anchor.clone();
            cursor.turn_id = turn_id;
        }
        if let Some(capabilities) = update.get("capabilities") {
            cursor.capabilities = capabilities.as_object().cloned().unwrap_or_default();
        }
        true
    }

    /// The cursors some method takes now.
    fn listed(&self, chat_of: impl Fn(Option<&str>) -> Option<String>) -> Vec<Value> {
        self.0
            .iter()
            .filter(|cursor| is_usable(&cursor.capabilities))
            .map(|cursor| {
                let mut entry = json!({
                    "cursorId": cursor.id,
                    "chat": chat_of(cursor.child.as_deref()),
                    "capabilities": cursor.capabilities,
                });
                // One with no anchor cannot be placed, and must not be guessed.
                if cursor.anchor.is_object() {
                    entry["anchor"] = cursor.anchor.clone();
                }
                if let Some(turn_id) = &cursor.turn_id {
                    entry["turnId"] = json!(turn_id);
                }
                entry
            })
            .collect()
    }
}

impl AcpMapper {
    /// The agent named a position in a conversation, or changed what can be
    /// done there. Returns `false` when the update says nothing usable.
    pub(super) fn cursor_update(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        update: &Value,
    ) -> bool {
        let anchor = field(update, "anchor");
        let taken = self.with(session, |live| {
            let turn_id = live.lane(child).and_then(|lane| {
                let mapper = match &lane.history {
                    Some(history) => &history.mapper,
                    None => lane.mapper(),
                };
                mapper.turn_of(anchor)
            });
            live.cursors.update(child, turn_id, update)
        });
        if taken {
            self.show_cursors(dispatcher, session);
        }
        taken
    }

    /// Bring the session's list of cursors up to date, unless a replay is
    /// still building it.
    pub(super) fn show_cursors(&self, dispatcher: &Dispatcher, session: &SessionId) {
        let root = self.chat_of(dispatcher, session);
        let listed = self.with(session, |live| {
            live.root.history.is_none().then(|| {
                live.cursors.listed(|child| match child {
                    None => root.clone(),
                    Some(id) => live.children.chat(id),
                })
            })
        });
        let Some(mut listed) = listed else {
            return;
        };
        for entry in &mut listed {
            // History that was on screen already keeps the turns it had.
            let shown = text(entry, "chat")
                .and_then(|chat| dispatcher.chat_state(chat))
                .is_some_and(|chat| {
                    let turn = text(entry, "turnId");
                    chat.active_turn
                        .iter()
                        .map(|turn| turn.id.as_str())
                        .chain(chat.turns.iter().map(|turn| turn.id.as_str()))
                        .any(|id| Some(id) == turn)
                });
            if !shown && let Some(entry) = entry.as_object_mut() {
                entry.remove("turnId");
            }
        }
        let listed = (!listed.is_empty()).then_some(Value::Array(listed));
        set_meta(dispatcher, session, CURSORS_KEY, listed);
    }
}
