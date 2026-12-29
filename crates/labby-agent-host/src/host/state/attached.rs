//! Chats that a message attaches: which turn each is read up to, and what was
//! said there.
//!
//! Both are settled when the message is accepted. The text is kept beside it, as
//! it can wait a long time in the queue, also over a restart. Meanwhile the
//! other chat can go on, go back or be deleted, and a restarted host does not
//! know its turns by the same ids.

use ahp_types::actions::StateAction;
use ahp_types::state::{
    ChatInteractivity, Message, MessageAttachment, MessageChatAttachment, TurnState,
};
use serde_json::Value;

use super::{ConnId, Core, Kind, kind_of};
use crate::AttachedChat;

/// The most text of other chats that is kept for the messages of one chat.
const MOST_BYTES: usize = 8 << 20;

/// The chats `message` attaches.
fn chats_in(message: &Message) -> impl Iterator<Item = &MessageChatAttachment> {
    let attached = message.attachments.iter().flatten();
    attached.filter_map(|one| match one {
        MessageAttachment::Chat(chat) => Some(chat),
        _ => None,
    })
}

fn is_of(kept: &AttachedChat, resource: &str, end_turn: Option<&str>) -> bool {
    kept.resource == resource && kept.end_turn.as_deref() == end_turn
}

/// The message that a client's action sends, if it sends one.
pub(super) fn message_in(action: &mut StateAction) -> Option<&mut Message> {
    match action {
        StateAction::ChatTurnStarted(start) => Some(&mut start.message),
        StateAction::ChatPendingMessageSet(set) => Some(&mut set.message),
        _ => None,
    }
}

impl Core {
    /// Settle where each chat that `message` attaches ends, and return what was
    /// said there. `chat` is the one the message is for, unless that is new.
    pub(in crate::host) fn attach_chats(
        &self,
        conn: ConnId,
        chat: Option<&str>,
        message: &mut Message,
    ) -> Result<Vec<AttachedChat>, String> {
        let held = self.held_for(chat);
        let mut new: Vec<AttachedChat> = Vec::new();
        for attachment in message.attachments.iter_mut().flatten() {
            let MessageAttachment::Chat(attached) = attachment else {
                continue;
            };
            let end = attached.end_turn.as_deref();
            let known = |one: &AttachedChat| is_of(one, &attached.resource, end);
            // Set again as clients see it: what it names can be gone by now.
            if end.is_some() && (held.iter().any(known) || new.iter().any(known)) {
                continue;
            }
            let read = self.read_attached(conn, attached)?;
            attached.end_turn.clone_from(&read.end_turn);
            let known = |one: &AttachedChat| is_of(one, &read.resource, read.end_turn.as_deref());
            if !held.iter().any(known) && !new.iter().any(known) {
                new.push(read);
            }
        }
        let size = |kept: &[AttachedChat]| kept.iter().map(|one| one.text.len()).sum::<usize>();
        if !new.is_empty() && size(held) + size(&new) > MOST_BYTES {
            return Err(
                "the chats attached to the messages of this chat take no more than 8 MiB together; let some messages go out or remove them first"
                    .to_owned(),
            );
        }
        Ok(new)
    }

    fn read_attached(
        &self,
        conn: ConnId,
        attached: &MessageChatAttachment,
    ) -> Result<AttachedChat, String> {
        let uri = &attached.resource;
        let shown = kind_of(uri) == Some(Kind::Chat) && self.visible_inc(conn, uri).is_some();
        // Another person's chat is not there either.
        let chat = self.chats.get(uri).filter(|_| shown);
        let chat = chat.ok_or_else(|| format!("there is no chat {uri} to attach"))?;
        let entry = self.sessions.get(&chat.session);
        if let Some(entry) = entry.filter(|entry| entry.unread || entry.reading) {
            let label = &attached.label;
            return Err(if entry.reading {
                format!(
                    "the messages of the attached chat {label:?} are still being read; send this again in a moment"
                )
            } else {
                format!(
                    "Labby could not read the earlier messages of the attached chat {label:?}; open that chat to see why"
                )
            });
        }
        let state = &chat.state;
        if let Some(id) = &attached.end_turn
            && !state.turns.iter().any(|turn| turn.id == *id)
        {
            let runs = state
                .active_turn
                .as_ref()
                .is_some_and(|turn| turn.id == *id);
            return Err(if runs {
                format!("the turn {id} of the attached chat has not ended")
            } else {
                format!("the attached chat has no turn {id}")
            });
        }
        let last = || state.turns.last().map(|turn| turn.id.clone());
        let end_turn = attached.end_turn.clone().or_else(last);
        let said = end_turn
            .as_ref()
            .and_then(|id| crate::side_chat::said_until(state, id));
        let (text, cut) = said.unwrap_or_default();
        Ok(AttachedChat {
            resource: uri.clone(),
            end_turn,
            text,
            cut,
        })
    }

    fn held_for(&self, chat: Option<&str>) -> &[AttachedChat] {
        let entry = chat.and_then(|chat| self.sessions.get(&self.session_of(chat)?));
        entry.map_or(&[], |entry| &entry.extras.waiting.attached)
    }

    /// Keep what was said in the chats that a message in `chat` attaches.
    pub(super) fn keep_attached(&mut self, chat: &str, new: Vec<AttachedChat>) {
        let entry = self.session_of(chat);
        if let Some(entry) = entry.and_then(|uri| self.sessions.get_mut(&uri)) {
            entry.extras.waiting.attached.extend(new);
        }
    }

    /// Forget what no message in `chat` needs any more: one that waits, that of
    /// the running turn, or that of the last one if a client can resume it.
    pub(super) fn drop_attached(&mut self, uri: &str, chat: &str) {
        let (Some(entry), Some(shown)) = (self.sessions.get_mut(uri), self.chats.get(chat)) else {
            return;
        };
        let waiting = &mut entry.extras.waiting;
        if waiting.attached.is_empty() {
            return;
        }
        let state = &shown.state;
        let waits = state.steering_message.iter();
        let waits = waits.chain(state.queued_messages.iter().flatten());
        let turn = match &state.active_turn {
            Some(turn) => Some(&turn.message),
            None => (state.turns.last())
                .filter(|turn| turn.state == TurnState::Error)
                .map(|turn| &turn.message),
        };
        let started = waiting.started.iter().map(|turn| &turn.message);
        let messages: Vec<&Message> = waits
            .map(|waits| &waits.message)
            .chain(turn)
            .chain(started)
            .collect();
        waiting.attached.retain(|kept| {
            let mut named = messages.iter().flat_map(|message| chats_in(message));
            named.any(|one| is_of(kept, &one.resource, one.end_turn.as_deref()))
        });
    }

    /// What was said in the chats that a message in `chat` attaches. One that is
    /// not kept any more is read again, if its turn is still there.
    pub(in crate::host) fn attached_chats(
        &self,
        chat: &str,
        message: &Message,
    ) -> Vec<AttachedChat> {
        let held = self.held_for(Some(chat));
        let read = |one: &MessageChatAttachment| {
            let end = one.end_turn.as_deref();
            if let Some(kept) = held.iter().find(|kept| is_of(kept, &one.resource, end)) {
                return Some(kept.clone());
            }
            let state = &self.chats.get(&one.resource)?.state;
            if self.channel_owner(&one.resource) != self.channel_owner(chat) {
                return None;
            }
            let (text, cut) = match end {
                Some(end) => crate::side_chat::said_until(state, end)?,
                None => Default::default(),
            };
            Some(AttachedChat {
                resource: one.resource.clone(),
                end_turn: one.end_turn.clone(),
                text,
                cut,
            })
        };
        chats_in(message).filter_map(read).collect()
    }

    /// The chats that a client's `action` attaches and may see, whose history is
    /// still only at their agents.
    fn unread_in(&self, conn: ConnId, action: &Value) -> Vec<String> {
        let sends = ["chat/turnStarted", "chat/pendingMessageSet"];
        if !sends.iter().any(|kind| action["type"] == *kind) {
            return Vec::new();
        }
        let attached = action["message"]["attachments"].as_array();
        let attached = attached.into_iter().flatten();
        attached
            .filter(|one| one["type"] == "chat")
            .filter_map(|one| one["resource"].as_str())
            .filter(|uri| kind_of(uri) == Some(Kind::Chat) && self.visible_inc(conn, uri).is_some())
            .filter(|uri| {
                let entry = self.session_of(uri);
                let entry = entry.and_then(|uri| self.sessions.get(&uri));
                // An agent that runs to read it out has not told it all yet.
                entry.is_some_and(|entry| entry.unread || entry.reading)
            })
            .map(str::to_owned)
            .collect()
    }

    /// Have the history read of the chats that a client's action attaches.
    /// Returns whether there is any to wait for.
    pub(in crate::host) fn read_for(&mut self, conn: ConnId, action: &Value) -> bool {
        let unread = self.unread_in(conn, action);
        for chat in &unread {
            self.read_unread(chat);
        }
        !unread.is_empty()
    }

    /// Whether that is still being read.
    pub(in crate::host) fn is_reading_for(&self, conn: ConnId, action: &Value) -> bool {
        self.unread_in(conn, action).iter().any(|chat| {
            let entry = self.session_of(chat);
            let entry = entry.and_then(|uri| self.sessions.get(&uri));
            entry.is_some_and(|entry| entry.reading)
        })
    }

    /// The other chats that `conn` may see whose titles have `typed`, in lower
    /// case, with those titles: the ones that start with it before the rest, and
    /// each time the newest first. `channel` is the chat a client writes in, or
    /// its session. Without a finished turn a chat has nothing to attach, but
    /// that shows only once its history is read.
    pub(in crate::host) fn chats_titled(
        &self,
        conn: ConnId,
        channel: &str,
        typed: &str,
        most: usize,
    ) -> Vec<(String, String)> {
        let own = match kind_of(channel) {
            Some(Kind::Session) => self.default_chat(channel),
            _ => Some(channel.to_owned()),
        };
        let mut found = Vec::new();
        for (uri, chat) in &self.chats {
            if own.as_ref() == Some(uri)
                || chat.state.interactivity == Some(ChatInteractivity::ReadOnly)
                || self.visible_inc(conn, uri).is_none()
            {
                continue;
            }
            let entry = self.sessions.get(&chat.session);
            let is_read = entry.is_none_or(|entry| !entry.unread && !entry.reading);
            if is_read && chat.state.turns.is_empty() {
                continue;
            }
            let session = entry.map_or("", |entry| entry.state.title.as_str());
            let title = Some(chat.state.title.as_str()).filter(|title| !title.is_empty());
            let title = title.unwrap_or(session);
            let place = title.to_lowercase().find(typed);
            if let Some(place) = place.filter(|_| !title.is_empty()) {
                let changed = chat.changed.as_ref().unwrap_or(&chat.state.modified_at);
                found.push((place > 0, std::cmp::Reverse(changed), uri, title));
            }
        }
        found.sort();
        let found = found.into_iter().take(most);
        found
            .map(|(.., uri, title)| (uri.clone(), title.to_owned()))
            .collect()
    }
}
