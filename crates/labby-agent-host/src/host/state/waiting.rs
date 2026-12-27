//! What clients wrote in a session's own chat that its agent does not have yet:
//! queued and steering messages, the draft, and a message whose agent still
//! starts. It is kept with the session's extras, so it outlives a restart. A
//! restarted host shows it and waits for a client to go on.

use ahp_types::state::{
    ChatState, Message, MessageKind, PendingMessage, PendingMessageKind, Turn, TurnState,
};

use super::{ACTIVITY_MASK, Core, HOST_STOPPED, STATUS_ERROR, Source, StateAction, replies};
use crate::host::Job;
use crate::host::dispatchable::pending;

/// The most that a chat's queued and steering messages can take, encoded. More
/// than the largest message the route takes, so one alone always fits.
const MOST_BYTES: usize = 8 << 20;

/// The most queued and steering messages that wait in a chat. Small ones take
/// far more memory, and time to write down, than their text.
const MOST: usize = 1_000;

/// Why the chat does not take a waiting message, if it does not. One with the
/// id of another replaces that, which adds none. It can always get smaller, as
/// a chat can hold more than this from an earlier Labby or an automation's run.
pub(super) fn refusal(chat: &ChatState, action: &StateAction) -> Option<String> {
    let StateAction::ChatPendingMessageSet(set) = action else {
        return None;
    };
    let size =
        |id: &str, message| id.len() + serde_json::to_string(message).map_or(0, |text| text.len());
    let (mut count, mut others, mut old) = (0, 0, None);
    // Steering messages are among them.
    for waits in chat.queued_messages.iter().flatten() {
        let size = size(&waits.id, &waits.message);
        if waits.id == set.id {
            old = Some(size);
        } else {
            count += 1;
            others += size;
        }
    }
    if old.is_none() && count >= MOST {
        return Some(format!(
            "{count} messages wait in this chat, the limit is {MOST}; let some go out or remove them first"
        ));
    }
    let new = size(&set.id, &set.message);
    let grows = old.is_none_or(|old| new > old);
    (grows && others > 0 && others + new > MOST_BYTES).then(|| {
        "the messages that wait in this chat take no more than 8 MiB together; let some go out or remove them first".to_owned()
    })
}

impl Core {
    /// Show again what waited in the chat of the session `uri` when an earlier
    /// Labby stopped.
    pub(super) fn restore_waiting(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        let (kept, replies) = (&mut entry.extras.waiting, &mut entry.extras.replies);
        let Some(chat) = entry.state.default_chat.clone() else {
            return;
        };
        let Some(shown) = self.chats.get_mut(&chat) else {
            return;
        };
        let state = &mut shown.state;
        state.queued_messages = (!kept.pending.is_empty()).then(|| kept.pending.clone());
        state.steering_message.clone_from(&kept.steering);
        state.draft.clone_from(&kept.draft);
        // Steering messages are among them.
        shown.held = state.queued_messages.is_some();
        if let Some(turn) = &mut kept.started {
            if turn.response_parts.is_empty() {
                replies::end_unsent(replies, turn);
            }
            // The history that a client has read goes above it.
            state.turns.push(turn.clone());
            state.status = (state.status & !ACTIVITY_MASK) | STATUS_ERROR;
            self.sync_chat(&chat);
        }
    }

    /// Whether the chat of the session `uri` shows nothing that its agent has.
    pub(in crate::host) fn shows_no_history(&self, uri: &str) -> bool {
        let entry = self.sessions.get(uri);
        let chat = entry.and_then(|entry| self.chats.get(entry.state.default_chat.as_ref()?));
        let unsent = entry.and_then(|entry| entry.extras.waiting.started.as_ref());
        let unsent = |turn: &Turn| unsent.is_some_and(|unsent| unsent.id == turn.id);
        chat.is_some_and(|chat| chat.state.turns.iter().all(unsent))
    }

    #[cfg(test)]
    pub(in crate::host) fn unsent_turn(&self, uri: &str) -> Option<String> {
        let started = self.sessions.get(uri)?.extras.waiting.started.as_ref();
        started.map(|turn| turn.id.clone())
    }

    /// Keep what waits in a session's own chat, which has just taken `action`.
    pub(super) fn keep_waiting(&mut self, chat: &str, action: &StateAction, source: Source) {
        let Some(uri) = self.session_of(chat) else {
            return;
        };
        let (Some(entry), Some(shown)) = (self.sessions.get_mut(&uri), self.chats.get_mut(chat))
        else {
            return;
        };
        // A subagent's chat goes with its agent.
        if entry.state.default_chat.as_deref() != Some(chat) {
            return;
        }
        let started = &mut entry.extras.waiting.started;
        match action {
            // The turns come back at once, a message that waits among them.
            StateAction::ChatTruncated(_) if self.reloading => return,
            // What the mapper starts, the agent has.
            StateAction::ChatTurnStarted(_) if source == Source::Mapper => {}
            StateAction::ChatTurnStarted(start) => {
                *started = Some(Turn {
                    id: start.turn_id.clone(),
                    started_at: Some(start.started_at.clone()),
                    duration: None,
                    message: start.message.clone(),
                    response_parts: Vec::new(),
                    usage: None,
                    state: TurnState::Error,
                });
            }
            // Whoever goes on with it sends it.
            StateAction::ChatError(end) => {
                let Some(turn) = started.as_mut().filter(|turn| turn.id == end.turn_id) else {
                    return;
                };
                let mut turns = shown.state.turns.iter();
                if end.part.error.error_type != HOST_STOPPED.0
                    && let Some(ended) = turns.rfind(|ended| ended.id == turn.id)
                {
                    turn.clone_from(ended);
                }
            }
            StateAction::ChatTurnComplete(_)
            | StateAction::ChatTurnCancelled(_)
            | StateAction::ChatTruncated(_) => {
                if started.take().is_none() {
                    return;
                }
            }
            StateAction::ChatPendingMessageSet(set) => {
                // The agent took another text.
                shown.taken.retain(|id| *id != set.id);
            }
            StateAction::ChatPendingMessageRemoved(_)
            | StateAction::ChatQueuedMessagesReordered(_) => {}
            StateAction::ChatDraftChanged(_) => {
                let extras = &mut entry.extras;
                extras.waiting.draft.clone_from(&shown.state.draft);
                extras.chat = Some(chat.to_owned());
                if !std::mem::replace(&mut entry.draft_unsaved, true) {
                    self.enqueue(&uri, Job::PersistDraft);
                }
                return;
            }
            _ => return,
        }
        self.write_waiting(&uri, chat);
    }

    /// The draft has changed for long enough: write down how far it is.
    pub(in crate::host) fn write_draft(&mut self, uri: &str) {
        let unsaved = |entry: &super::SessionEntry| entry.draft_unsaved;
        if self.sessions.get(uri).is_some_and(unsaved) {
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    fn write_waiting(&mut self, uri: &str, chat: &str) {
        let (Some(entry), Some(shown)) = (self.sessions.get_mut(uri), self.chats.get(chat)) else {
            return;
        };
        // A run that Labby stopped under has failed, and is not taken up again.
        let own = |message: &Message| message.origin.kind != MessageKind::Automation;
        let kept = &mut entry.extras.waiting;
        kept.started.take_if(|turn| !own(&turn.message));
        let waits = |message: &&PendingMessage| {
            own(&message.message)
                && (message.kind != Some(PendingMessageKind::Steering)
                    || !shown.taken.contains(&message.id))
        };
        let state = &shown.state;
        kept.steering = state.steering_message.as_ref().filter(waits).cloned();
        let pending = state.queued_messages.iter().flatten();
        kept.pending = pending.filter(waits).cloned().collect();
        kept.draft.clone_from(&shown.state.draft);
        // A client that comes back after a restart asks for the chat it had.
        entry.extras.chat = Some(chat.to_owned());
        self.enqueue(uri, Job::PersistExtras(None));
    }

    /// The message of the turn `turn_id` goes to the session's agent now.
    pub(in crate::host) fn message_sent(&mut self, uri: &str, turn_id: &str) {
        if let Some(entry) = self.sessions.get_mut(uri)
            // A client can have started the next one by now.
            && let started = &mut entry.extras.waiting.started
            && started.take_if(|turn| turn.id == turn_id).is_some()
        {
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    /// The steering message for the turn that just started in `chat`, and whether
    /// the agent has it already, because the turn that it was to open never did
    /// start. None while it waits for a client to go on.
    pub(in crate::host) fn waiting_steer(&self, chat: &str) -> Option<(PendingMessage, bool)> {
        let shown = self.chats.get(chat).filter(|shown| !shown.held)?;
        let steering = shown.state.steering_message.clone()?;
        let taken = shown.taken.contains(&steering.id);
        Some((steering, taken))
    }

    /// The agent has the steering message `id`, which the chat can show as
    /// waiting until the turn it opens starts.
    pub(in crate::host) fn steer_taken(&mut self, chat: &str, id: &str) {
        let uri = self.session_of(chat);
        if let (Some(uri), Some(shown)) = (uri, self.chats.get_mut(chat)) {
            // One that has its turn by now is not pending any more.
            let state = &shown.state;
            shown.taken.retain(|id| pending(state, id, None).is_some());
            shown.taken.push(id.to_owned());
            self.write_waiting(&uri, chat);
        }
    }
}
