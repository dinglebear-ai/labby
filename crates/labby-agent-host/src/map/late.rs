//! What tools still do after a client stopped their turn.
//!
//! The chat shows the turn as over at once, with its open tool calls as
//! cancelled. The agent can finish one all the same, or start another before it
//! hears of the stop. Once it has settled, the stopped turn shows what they did.

use std::sync::Arc;

use ahp::reducers::apply_action_to_chat;
use ahp_types::actions::StateAction;
use ahp_types::state::{ChatState, ResponsePart, Turn};
use serde_json::{Value, json};

use super::rewind::show_instead;
use super::turns::{iso, now_ms};
use super::{AcpMapper, scratch_chat};
use crate::SessionId;
use crate::host::{Dispatcher, tool_call_id_of};

/// The tool calls of a stopped turn that ended or began in spite of it, each as
/// the actions that show it from its start.
#[derive(Debug)]
pub(super) struct LateTurn {
    pub(super) id: String,
    pub(super) calls: Vec<Vec<Value>>,
}

/// The turn with the state its late calls have now. One it shows as cancelled
/// keeps its place and what the person was asked, and a new one goes last.
fn amended(turn: &Turn, late: &LateTurn) -> Turn {
    let mut chat = scratch_chat();
    let start = json!({
        "type": "chat/turnStarted",
        "turnId": turn.id,
        "startedAt": iso(now_ms()),
        "message": turn.message,
    });
    let stop = json!({"type": "chat/turnCancelled", "turnId": turn.id, "duration": 0});
    let shown = late.calls.iter().flatten().cloned();
    for raw in std::iter::once(start).chain(shown).chain([stop]) {
        if let Ok(action) = serde_json::from_value::<StateAction>(raw) {
            drop(apply_action_to_chat(&mut chat, &action));
        }
    }
    let id_of = |part: &ResponsePart| match part {
        ResponsePart::ToolCall(call) => tool_call_id_of(&call.tool_call).map(str::to_owned),
        _ => None,
    };
    let mut turn = turn.clone();
    for part in chat.turns.into_iter().flat_map(|turn| turn.response_parts) {
        let Some(id) = id_of(&part) else {
            continue;
        };
        let parts = &mut turn.response_parts;
        match parts
            .iter()
            .position(|old| id_of(old).as_ref() == Some(&id))
        {
            Some(at) => {
                if let Some(part) = in_place_of(&parts[at], &part) {
                    parts[at] = part;
                }
            }
            None => parts.push(part),
        }
    }
    turn
}

/// `call` where the turn shows `old`, unless that had ended before the turn did.
fn in_place_of(old: &ResponsePart, call: &ResponsePart) -> Option<ResponsePart> {
    let old = serde_json::to_value(old).ok()?;
    let mut call = serde_json::to_value(call).ok()?;
    let old = old.get("toolCall").filter(|old| {
        // With another reason, the person denied it.
        old["status"] == "cancelled" && old["reason"] == "skipped"
    })?;
    for key in ["invocationMessage", "selectedOption"] {
        // One that was not ready yet has no message.
        if let Some(asked) = old.get(key).filter(|asked| **asked != "") {
            call["toolCall"][key] = asked.clone();
        }
    }
    serde_json::from_value(call).ok()
}

/// The actions that show the late calls in the turns they belong to. AHP has
/// none that changes a turn that is over, so the turns are loaded again.
fn show(state: &ChatState, late: &[Arc<LateTurn>]) -> Vec<StateAction> {
    let mut turns = state.turns.clone();
    for late in late {
        if let Some(turn) = turns.iter_mut().find(|turn| turn.id == late.id) {
            *turn = amended(turn, late);
        }
    }
    if turns == state.turns {
        return Vec::new();
    }
    show_instead(state, &turns)
}

impl AcpMapper {
    /// Show what tools did after their turn was stopped, once the agent has
    /// settled and no turn runs in the chat: loading turns again drops one.
    pub(super) fn show_late(&self, dispatcher: &Dispatcher, session: &SessionId) {
        if dispatcher.unsent_turn("").is_none() { return; }
        // A refused one puts back the turns that a client cut.
        if dispatcher.is_rewinding(&dispatcher.session_uri(session)) {
            return;
        }
        let waiting: Vec<_> = self.with(session, |live| {
            if live.rewinding.is_some() {
                return Vec::new();
            }
            live.lanes()
                .filter_map(|(child, lane)| {
                    let late = lane.mapper.as_mut()?.late_turns();
                    (!late.is_empty()).then_some((child, late))
                })
                .collect()
        });
        for (child, late) in waiting {
            let Some(chat) = self.chat_at(dispatcher, session, child.as_deref()) else {
                continue;
            };
            let mut told = false;
            dispatcher.edit_chat(&chat, |state| {
                if state.active_turn.is_some() {
                    return Vec::new();
                }
                told = true;
                show(state, &late)
            });
            if told {
                self.with(session, |live| {
                    if let Some(lane) = live.lane(child.as_deref()) {
                        lane.mapper().forget_late(&late);
                    }
                });
            }
        }
    }
}
