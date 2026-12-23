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
use crate::provider::MARK;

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
    /// It is right before that turn, which its anchor's message opened.
    opens: bool,
    /// It came from an agent whose protocol has `session/rewind`.
    v2: bool,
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
        place: Option<(String, bool)>,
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
                opens: false,
                v2: update.get(MARK).is_some(),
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
            if let Some((turn_id, opens)) = place {
                cursor.turn_id = Some(turn_id);
                cursor.opens = opens;
            }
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
                    // Where in the chat a cut would be, for the caller.
                    if cursor.opens && cursor.v2 && cursor.child.is_none() && cursor.rewinds() {
                        entry["truncate"] = json!({});
                    }
                }
                entry
            })
            .collect()
    }

    /// The turn a cursor of the session's own conversation is in, and whether
    /// it is right before that turn.
    pub(super) fn place(&self, id: &str) -> Option<(String, bool)> {
        let cursor = self
            .0
            .iter()
            .find(|cursor| cursor.child.is_none() && cursor.id == id)?;
        Some((cursor.turn_id.clone()?, cursor.opens))
    }

    /// Forget the cursor `id`, and those in the turns `removed`.
    pub(super) fn remove(&mut self, child: Option<&str>, id: &str, removed: &[String]) {
        self.0.retain(|cursor| {
            cursor.child.as_deref() != child
                || (cursor.id != id
                    && cursor
                        .turn_id
                        .as_ref()
                        .is_none_or(|turn| !removed.contains(turn)))
        });
    }

    /// A replay names the turns it tells its own way. Where the chat goes on
    /// showing those of `before`, a cursor for the same position keeps its
    /// place there.
    pub(super) fn place_like(&mut self, before: &Self) {
        for cursor in &mut self.0 {
            let same = before.0.iter().find(|old| {
                old.turn_id.is_some()
                    && old.child == cursor.child
                    && (old.id == cursor.id || old.anchor == cursor.anchor)
            });
            if let Some(same) = same {
                cursor.turn_id.clone_from(&same.turn_id);
                cursor.opens = same.opens;
            }
        }
    }
}

impl Cursor {
    fn rewinds(&self) -> bool {
        self.capabilities
            .get("rewind")
            .is_some_and(Value::is_object)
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
            let place = live.lane(child).and_then(|lane| {
                let mapper = match &lane.history {
                    Some(history) => &history.mapper,
                    None => lane.mapper(),
                };
                mapper.place_of(anchor)
            });
            live.cursors.update(child, place, update)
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
            let above = text(entry, "chat")
                .zip(text(entry, "turnId"))
                .and_then(|(chat, turn)| dispatcher.turn_before(chat, turn));
            let Some(entry) = entry.as_object_mut() else {
                continue;
            };
            match above {
                None => {
                    entry.remove("turnId");
                    entry.remove("truncate");
                }
                // The `chat/truncated` that goes back there, without its type.
                Some(Some(above)) if entry.contains_key("truncate") => {
                    entry.insert("truncate".to_owned(), json!({"turnId": above}));
                }
                Some(_) => {}
            }
        }
        let listed = (!listed.is_empty()).then_some(Value::Array(listed));
        set_meta(dispatcher, session, CURSORS_KEY, listed);
    }
}
