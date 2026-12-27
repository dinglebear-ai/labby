//! The positions in a session that the agent can act at (ACP
//! `cursor_update`), listed in the session's `_meta` for clients.
//!
//! AHP has no cursor. Each entry keeps the agent's `cursorId`, `capabilities`
//! and `anchor`, and names the AHP chat it is in, with the turn that holds the
//! message or tool call the anchor names.

use std::cmp::Reverse;

use serde_json::{Map, Value, json};

use super::turns::{ChatMapper, Side, field, text};
use super::{AcpMapper, set_meta};
use crate::SessionId;
use crate::host::{Cuts, Dispatcher, takes};

/// The session `_meta` key that lists the usable cursors.
pub(crate) const CURSORS_KEY: &str = "acpCursors";

/// Most cursors kept for a session, newest last, and the largest one.
const MAX_CURSORS: usize = 1_024;
/// Most of them listed for clients, which get them again with every
/// `session/metaChanged`.
const MAX_LISTED: usize = 64;
const MAX_CURSOR_BYTES: usize = 2 * 1_024;

#[derive(Clone, Debug)]
struct Cursor {
    /// The subagent it is in, `None` for the session itself. An id means
    /// nothing in another conversation.
    child: Option<String>,
    id: String,
    /// Where it is, as the agent first said; it never moves.
    anchor: Value,
    /// The turn it is at, and where in it.
    place: Option<(String, Side)>,
    /// How far down that turn, when that was known as it was announced. An
    /// agent can announce positions in any order. First how often the turn went
    /// on since: what it got later is below, and counted anew.
    depth: Option<(Reverse<usize>, (usize, bool))>,
    /// The methods that take it now.
    capabilities: Map<String, Value>,
    /// It is from before the agent stopped last, and not announced again since.
    old: bool,
}

/// Whether some method takes a cursor with these capabilities.
fn is_usable(capabilities: &Map<String, Value>) -> bool {
    capabilities
        .iter()
        .any(|(method, taken)| method != "_meta" && taken.is_object())
}

/// A session's cursors in the order the agent announced them.
#[derive(Clone, Debug, Default)]
pub(super) struct Cursors(Vec<Cursor>);

impl Cursors {
    /// Take an update; returns `false` for one that says nothing usable.
    pub(super) fn update(
        &mut self,
        child: Option<&str>,
        place: Option<(String, Side)>,
        depth: Option<(usize, bool)>,
        update: &Value,
        session: &SessionId,
    ) -> bool {
        let Some(id) = text(update, "cursorId") else {
            return false;
        };
        if update.to_string().len() > MAX_CURSOR_BYTES {
            tracing::warn!(surface = "agent_host", %session, "a session cursor is too long");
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
                place: None,
                depth: None,
                capabilities: Map::new(),
                old: false,
            });
            self.0.len() - 1
        });
        let Some(cursor) = self.0.get_mut(at) else {
            return false;
        };
        let anchor = field(update, "anchor");
        // Another session of the agent can use an id again, for another point.
        let anew = cursor.anchor.is_null() || (cursor.old && place.is_some());
        if anew && anchor.is_object() {
            cursor.old = false;
            cursor.anchor = anchor.clone();
            cursor.place = place;
            cursor.depth = depth.map(|depth| (Reverse(0), depth));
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
                if let Some((turn_id, side)) = &cursor.place {
                    entry["turnId"] = json!(turn_id);
                    // The last turn a cut or a copy here keeps. The caller
                    // fills in the one above.
                    let kept = match side {
                        Side::Before => Some(json!({})),
                        Side::After => Some(json!({"turnId": turn_id})),
                        Side::Inside => None,
                    };
                    if let Some(kept) = kept.filter(|_| cursor.child.is_none()) {
                        if cursor.takes("fork") {
                            entry["fork"] = kept.clone();
                        }
                        if cursor.takes("rewind") || cursor.takes("fork") {
                            entry["truncate"] = kept;
                        }
                    }
                }
                entry
            })
            .collect()
    }

    /// The agent stopped. Its next session can name its positions anew.
    pub(super) fn age(&mut self) {
        for cursor in &mut self.0 {
            cursor.old = true;
        }
    }

    /// The session goes on in another one of its agent, which has only the
    /// cursors that it announced itself.
    pub(super) fn forget_old(&mut self) {
        self.0.retain(|cursor| !cursor.old);
    }

    /// Where a cursor of the session's own conversation is.
    pub(super) fn place(&self, id: &str) -> Option<(String, Side)> {
        self.0
            .iter()
            .find(|cursor| cursor.child.is_none() && cursor.id == id)?
            .place
            .clone()
    }

    /// Place what could not be told before: a turn has ended, or a message
    /// turned out to be a turn's own.
    pub(super) fn settle(&mut self, mapper: &ChatMapper) {
        for cursor in &mut self.0 {
            let open = cursor.child.is_none()
                && cursor
                    .place
                    .as_ref()
                    .is_none_or(|(_, side)| *side == Side::Inside);
            if open && let Some(place) = mapper.place_of(&cursor.anchor) {
                cursor.place = Some(place);
            }
        }
    }

    /// Name the turns the chat shows, which `mapper` knows, not those of a
    /// replay it leaves out.
    pub(super) fn place_again(&mut self, mapper: &ChatMapper) {
        for cursor in self.0.iter_mut().filter(|cursor| cursor.child.is_none()) {
            cursor.place = mapper.place_of(&cursor.anchor);
        }
    }

    /// The turn goes on, so what was after all of it no longer is.
    pub(super) fn reopen(&mut self, turn_id: &str) {
        for cursor in &mut self.0 {
            if let Some((turn, side)) = &mut cursor.place
                && turn == turn_id
            {
                if let Some((Reverse(went_on), _)) = &mut cursor.depth {
                    *went_on += 1;
                }
                if *side == Side::After {
                    *side = Side::Inside;
                }
            }
        }
    }

    /// The id the agent has now for the point a client chose as `id`. One that
    /// was started again since can have named its positions anew.
    pub(super) fn now(&self, id: &str, anchor: &Value) -> Option<String> {
        let mut usable = self
            .0
            .iter()
            .filter(|cursor| cursor.child.is_none() && cursor.takes("rewind"));
        usable
            .clone()
            .find(|cursor| cursor.id == id)
            .or_else(|| usable.find(|cursor| cursor.anchor.is_object() && cursor.anchor == *anchor))
            .map(|cursor| cursor.id.clone())
    }

    /// The agent went back to the cursor `id`, which took the turns `removed`:
    /// forget it, and those at what is gone. Where the chat cannot tell which
    /// of two comes first, what was announced later counts as gone.
    pub(super) fn remove(&mut self, child: Option<&str>, id: &str, removed: &[String]) {
        let of_child = |cursor: &Cursor| cursor.child.as_deref() == child;
        let point = self
            .0
            .iter()
            .position(|cursor| of_child(cursor) && cursor.id == id);
        let cut = point
            .and_then(|at| self.0[at].place.clone())
            .filter(|(_, side)| *side == Side::Inside);
        let depth = point.and_then(|at| self.0[at].depth);
        let mut at = 0;
        self.0.retain(|cursor| {
            let later = point.is_none_or(|point| at > point);
            let below = match (depth, cursor.depth) {
                (Some(point), Some(this)) => this > point,
                _ => later,
            };
            at += 1;
            if !of_child(cursor) {
                return true;
            }
            cursor.id != id
                && match &cursor.place {
                    None => !later,
                    Some((turn, _)) => {
                        !removed.contains(turn)
                            && !(below && cut.as_ref().is_some_and(|(cut, _)| cut == turn))
                    }
                }
        });
    }

    /// A replay names the turns it tells its own way. Where the chat goes on
    /// showing those of `before`, a cursor for the same position keeps its
    /// place there.
    pub(super) fn place_like(&mut self, before: &Self) {
        for cursor in &mut self.0 {
            let mut known = before
                .0
                .iter()
                .filter(|old| old.place.is_some() && old.child == cursor.child);
            // The same id can be another point in a copy, and one anchor can
            // have several cursors.
            let same = known
                .clone()
                .find(|old| old.id == cursor.id && old.anchor == cursor.anchor)
                .or_else(|| known.clone().find(|old| old.anchor == cursor.anchor))
                .or_else(|| known.find(|old| old.id == cursor.id));
            if let Some(same) = same {
                cursor.place.clone_from(&same.place);
                cursor.depth = same.depth;
            }
        }
    }
}

impl Cursor {
    fn takes(&self, method: &str) -> bool {
        self.capabilities.get(method).is_some_and(Value::is_object)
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
                Some(match &lane.history {
                    Some(history) => (
                        history.mapper.place_of(anchor)?,
                        history.mapper.depth_of(anchor),
                    ),
                    None => {
                        let mapper = lane.mapper();
                        (mapper.place_now(anchor)?, mapper.depth_of(anchor))
                    }
                })
            });
            let (place, depth) = place.unzip();
            live.cursors
                .update(child, place, depth.flatten(), update, session)
        });
        if taken {
            self.show_cursors(dispatcher, session);
        }
        taken
    }

    /// Place the cursors that a change to the session's turns tells more about.
    pub(super) fn settle_cursors(&self, dispatcher: &Dispatcher, session: &SessionId) {
        self.with(session, |live| live.cursors.settle(live.root.mapper()));
        self.show_cursors(dispatcher, session);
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
                    entry.remove("fork");
                }
                // `truncate` is the `chat/truncated` that goes back there,
                // without its type, and `fork` says which turn a copy ends at.
                Some(Some(above)) => {
                    for key in ["truncate", "fork"] {
                        if entry.get(key) == Some(&json!({})) {
                            entry.insert(key.to_owned(), json!({"turnId": above}));
                        }
                    }
                }
                Some(None) => {}
            }
        }
        let mut cuts = Cuts::new();
        for cursor in &listed {
            let Some(cut) = cursor.get("truncate") else {
                continue;
            };
            // The first one leaves the least behind it: a prompt stopped before
            // the agent said anything shows only as a later cursor at the same
            // place. An agent that can go back needs no copy.
            let kept = text(cut, "turnId").map(str::to_owned);
            let better = cuts
                .get(&kept)
                .is_none_or(|known| !takes(known, "rewind") && takes(cursor, "rewind"));
            if better {
                cuts.insert(kept, cursor.clone());
            }
        }
        dispatcher.set_cuts(&dispatcher.session_uri(session), cuts);
        drop(listed.drain(..listed.len().saturating_sub(MAX_LISTED)));
        let listed = (!listed.is_empty()).then_some(Value::Array(listed));
        set_meta(dispatcher, session, CURSORS_KEY, listed);
    }
}
