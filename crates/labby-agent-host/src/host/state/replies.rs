//! The replies a restarted Labby has to give back. An agent's replay shows one
//! that was cut off as finished, without the words the agent had not written
//! down: when Labby stopped, and with some agents also when the person did.

use ahp_types::state::{ChatState, MessageKind, ResponsePart, Turn, TurnState};
use serde_json::{Value, json};

use super::{Core, HOST_STOPPED, StateAction};
use crate::host::Job;
use crate::{KeptReply, ProviderKind};

/// What a reply says that a killed Labby cut off.
const LOST: &str = "Labby stopped before this reply was finished, and its last words are lost";
/// Most bytes kept of the text of a session's replies.
const MAX_WORDS: usize = 256 * 1024;
/// How much of a message's end tells whether a replayed reply answers it, in
/// characters.
const TAIL: usize = 64;

/// The end of a message.
fn tail_of(message: &str) -> String {
    let message = message.trim();
    let start = message.char_indices().rev().nth(TAIL - 1);
    message[start.map_or(0, |(at, _)| at)..].to_owned()
}

/// Whether `turn` can be the one of the `kept` reply, by the message it answers.
/// An agent's copy of that has what was attached below the text, and can have
/// the session's instructions above it.
fn answers(kept: &KeptReply, turn: &Turn) -> bool {
    let (message, asked) = (turn.message.text.trim(), kept.asked.as_str());
    turn.message.origin.kind == MessageKind::User
        && if asked.is_empty() {
            message.is_empty()
        } else if kept.attached {
            message.contains(asked)
        } else {
            message.ends_with(asked)
        }
}

/// Drop the oldest until the rest is small enough to keep.
fn trim(replies: &mut Vec<KeptReply>) {
    let size = |kept: &KeptReply| 256 + kept.words.iter().map(String::len).sum::<usize>();
    while replies.len() > 1 && replies.iter().map(size).sum::<usize>() > MAX_WORDS {
        replies.remove(0);
    }
}

/// Whether `part` is another piece of the text that a reply ends with, or
/// something shown beside it.
fn is_last(part: &ResponsePart) -> bool {
    use ResponsePart::{Error, Markdown, SystemNotification};
    // An error is where an earlier try of the reply ended.
    matches!(part, Markdown(_) | Error(_) | SystemNotification(_))
}

fn text_of(part: &ResponsePart) -> Option<&str> {
    match part {
        ResponsePart::Markdown(part) => Some(&part.content),
        _ => None,
    }
}

/// The texts a reply ends with, after its last tool call. An agent may not have
/// written those down.
fn last_words(parts: &[ResponsePart]) -> Vec<String> {
    let mut left = MAX_WORDS;
    let last = parts.iter().rev().take_while(|part| is_last(part));
    let mut words: Vec<String> = last
        .filter_map(text_of)
        .map(|text| {
            let text = &text[..text.floor_char_boundary(left)];
            left -= text.len();
            text.to_owned()
        })
        .filter(|text| !text.is_empty())
        .collect();
    words.reverse();
    words
}

/// End the replayed `turn` as the `kept` reply did. Returns whether the agent
/// lacked some of its words, or `None` for the turn of another reply.
fn restore(turn: &mut Turn, kept: &KeptReply) -> Option<bool> {
    let parts = &mut turn.response_parts;
    let has = |part: &ResponsePart, word: &str| text_of(part).is_some_and(|t| t.contains(word));
    let mut lacked = false;
    // The agent can have written down some of the words, or more than them.
    let end = parts.iter().rposition(|part| !is_last(part));
    let last = end.map_or(0, |at| at + 1);
    // Better no words than those of another reply. After a kill Labby does not
    // know them all.
    let mut texts = parts[last..].iter().filter_map(text_of).peekable();
    let alike = |text: &str| {
        let mut words = kept.words.iter();
        words.any(|word| text.contains(word) || word.contains(text))
    };
    if kept.duration.is_some() && texts.peek().is_some() && !texts.any(alike) {
        return None;
    }
    let last = parts.split_off(last);
    let (mut written, mut other): (Vec<_>, Vec<_>) = last
        .into_iter()
        .partition(|part| kept.words.iter().any(|word| has(part, word)));
    other.retain(|part| {
        !text_of(part).is_some_and(|text| kept.words.iter().any(|word| word.contains(text)))
    });
    parts.append(&mut other);
    for (at, word) in kept.words.iter().enumerate() {
        if parts.iter().any(|part| has(part, word)) {
            continue;
        }
        if let Some(at) = written.iter().position(|part| has(part, word)) {
            parts.push(written.remove(at));
            continue;
        }
        lacked = true;
        let id = format!("{}-kept-{at}", turn.id);
        parts.extend(part_of(
            json!({"kind": "markdown", "id": id, "content": word}),
        ));
    }
    parts.append(&mut written);
    if kept.stopped {
        turn.state = TurnState::Cancelled;
    } else {
        let (kind, stopped) = HOST_STOPPED;
        let message = kept.duration.map_or(LOST, |_| stopped);
        parts.extend(part_of(json!({
            "kind": "error",
            "error": {"errorType": kind, "message": message},
            "resumable": true,
        })));
        turn.state = TurnState::Error;
    }
    turn.started_at = Some(kept.started_at.clone());
    turn.duration = kept.duration;
    Some(lacked)
}

fn part_of(part: Value) -> Option<ResponsePart> {
    serde_json::from_value(part).ok()
}

fn shows(state: &ChatState, id: &str) -> bool {
    let open = state.active_turn.iter().map(|turn| &turn.id);
    let turns = state.turns.iter().map(|turn| &turn.id);
    turns.chain(open).any(|turn| turn == id)
}

/// Drop those of a part of the chat that was taken back.
fn drop_unshown(replies: &mut Vec<KeptReply>, state: &ChatState) {
    replies.retain(|kept| shows(state, &kept.turn_id));
}

impl Core {
    /// Keep what a restart needs of the replies in a session's own chat, which
    /// has just taken `action`.
    pub(super) fn keep_reply(&mut self, chat: &str, action: &StateAction) {
        let Some(uri) = self.session_of(chat) else {
            return;
        };
        let (Some(entry), Some(state)) = (
            self.sessions.get_mut(&uri),
            self.chats.get(chat).map(|chat| &chat.state),
        ) else {
            return;
        };
        if entry.extras_unread || entry.state.default_chat.as_deref() != Some(chat) {
            return;
        }
        let replies = &mut entry.extras.replies;
        let (turn_id, person) = match action {
            // Clients can still act after the stop, with no agent to answer.
            StateAction::ChatTurnStarted(_) | StateAction::ChatTurnResume(_) if !self.ending => {
                let resumed = matches!(action, StateAction::ChatTurnResume(_));
                let again = |kept: &&KeptReply| {
                    let open = state.active_turn.as_ref();
                    open.is_some_and(|turn| turn.id == kept.turn_id)
                };
                let before = replies.iter().find(again).map(|kept| kept.nth);
                // While the chat goes back, the agent can still refuse that.
                if !entry.partial && !entry.rewinding {
                    drop_unshown(replies, state);
                }
                if let Some(turn) = &state.active_turn
                    && turn.message.origin.kind == MessageKind::User
                {
                    let mut kept = KeptReply {
                        turn_id: turn.id.clone(),
                        asked: tail_of(&turn.message.text),
                        attached: turn.message.attachments.iter().flatten().next().is_some(),
                        resumed,
                        goes_on: resumed && before.is_some(),
                        started_at: turn.started_at.clone(),
                        // Of a reply that goes on after it was cut off.
                        words: last_words(&turn.response_parts),
                        ..KeptReply::default()
                    };
                    let earlier = state.turns.iter().filter(|turn| answers(&kept, turn));
                    kept.nth = earlier.count();
                    if resumed {
                        // The agent gets the message once more.
                        kept.nth = before.unwrap_or(kept.nth) + 1;
                    }
                    replies.retain(|other| other.turn_id != kept.turn_id);
                    replies.push(kept);
                }
                self.enqueue(&uri, Job::PersistExtras(None));
                return;
            }
            StateAction::ChatError(end) => (&end.turn_id, false),
            StateAction::ChatTurnCancelled(end) => (&end.turn_id, true),
            StateAction::ChatTurnComplete(end) => (&end.turn_id, false),
            _ => return,
        };
        let Some(at) = replies
            .iter()
            .position(|kept| kept.turn_id == *turn_id && kept.duration.is_none())
        else {
            return;
        };
        let turn = state.turns.iter().find(|turn| turn.id == *turn_id);
        let words = turn.map_or_else(Vec::new, |turn| last_words(&turn.response_parts));
        let keep = match action {
            StateAction::ChatError(end) => {
                // One that could not go on is still cut off where it was.
                end.part.error.error_type == HOST_STOPPED.0 || replies[at].goes_on
            }
            // Claude writes down what a stopped reply had, but not what it had
            // before it went on.
            StateAction::ChatTurnCancelled(_) => {
                let lacks = entry.provider != ProviderKind::Claude || replies[at].goes_on;
                lacks && !words.is_empty()
            }
            _ => false,
        };
        if keep {
            let kept = &mut replies[at];
            let ran = turn.and_then(|turn| turn.duration);
            kept.duration = Some(ran.unwrap_or_default());
            kept.stopped = person;
            kept.words = words;
            trim(replies);
        } else {
            replies.remove(at);
        }
        self.enqueue(&uri, Job::PersistExtras(None));
    }

    /// Forget the kept replies that a session's own chat no longer shows.
    pub(super) fn forget_replies(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        let chat = entry.state.default_chat.as_ref();
        let chat = chat.and_then(|chat| self.chats.get(chat));
        let replies = &mut entry.extras.replies;
        let before = replies.len();
        match chat {
            Some(chat) if !entry.partial => drop_unshown(replies, &chat.state),
            Some(_) => {}
            None => replies.clear(),
        }
        if replies.len() != before {
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    /// Give a session's replayed turns the words that its agent does not have.
    pub(in crate::host) fn restore_replies(&mut self, uri: &str, turns: &mut [Turn]) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        if !entry.partial || entry.extras.replies.is_empty() {
            return;
        }
        let chat = entry.state.default_chat.as_ref();
        let chat = chat.and_then(|chat| self.chats.get(chat));
        entry.extras.replies.retain_mut(|kept| {
            let found: Vec<usize> = (0..turns.len())
                .filter(|at| answers(kept, &turns[*at]))
                .collect();
            if chat.is_some_and(|chat| shows(&chat.state, &kept.turn_id)) {
                // Sent before the history was read, and below it.
                kept.nth += found.len();
                return true;
            }
            // The agent may not have got it a second time.
            let nth = if kept.resumed {
                kept.nth.min(found.len().saturating_sub(1))
            } else {
                kept.nth
            };
            // Else it never got the message.
            let Some(turn) = found.get(nth).map(|at| &mut turns[*at]) else {
                return false;
            };
            kept.turn_id.clone_from(&turn.id);
            kept.nth = nth;
            kept.resumed = false;
            restore(turn, kept).is_some_and(|lacked| lacked || !kept.stopped)
        });
        self.enqueue(uri, Job::PersistExtras(None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_known_by_the_message_it_answers() {
        let mark = |asked: &str, attached| KeptReply {
            asked: tail_of(asked),
            attached,
            ..KeptReply::default()
        };
        let long = "ä".repeat(200);
        for (asked, attached, message, same) in [
            ("hi", false, "hi\n", true),
            ("hi", false, "something", false),
            ("", true, "something", false),
            ("hi", false, "Be brief.hi", true),
            ("hi", false, "something", false),
            ("look", true, "lookFile notes.md: text", true),
            ("", false, "hi", false),
            (long.as_str(), false, long.as_str(), true),
        ] {
            let mut turn = turn_of(&[]);
            message.clone_into(&mut turn.message.text);
            let found = answers(&mark(asked, attached), &turn);
            assert_eq!(found, same, "{asked:?} in {message:?}");
        }
    }

    #[test]
    fn only_so_much_of_a_long_reply_is_kept() {
        let part = json!({"kind": "markdown", "id": "p", "content": "ä".repeat(MAX_WORDS)});
        let words = last_words(&[part_of(part.clone()).unwrap(), part_of(part).unwrap()]);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].len(), MAX_WORDS);
    }

    #[test]
    fn the_oldest_words_go_first() {
        let kept = |id: &str, size: usize| KeptReply {
            turn_id: id.into(),
            words: vec!["a".repeat(size)],
            ..KeptReply::default()
        };
        let mut replies = vec![kept("t1", 10), kept("t2", 10), kept("t3", MAX_WORDS)];
        trim(&mut replies);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].turn_id, "t3");
        let mut replies = vec![kept("t1", 10), kept("t2", 10)];
        trim(&mut replies);
        assert_eq!(replies.len(), 2);
    }

    fn turn_of(parts: &[ResponsePart]) -> Turn {
        serde_json::from_value(json!({
            "id": "t",
            "message": {"text": "hi", "origin": {"kind": "user"}},
            "responseParts": parts,
            "state": "complete",
        }))
        .unwrap()
    }

    #[test]
    fn the_reply_of_another_message_is_left_alone() {
        let text =
            |text: &str| part_of(json!({"kind": "markdown", "id": text, "content": text})).unwrap();
        let mut kept = KeptReply {
            duration: Some(5),
            stopped: true,
            words: vec!["one".into()],
            ..KeptReply::default()
        };
        let mut turn = turn_of(&[text("bye")]);
        let before = turn.clone();
        assert_eq!(restore(&mut turn, &kept), None);
        assert_eq!(turn, before);
        // What was cut off after a tool call went on after all.
        kept.stopped = false;
        kept.words.clear();
        assert_eq!(restore(&mut turn, &kept), None);
        assert_eq!(turn, before);
        // Killed: the agent has more than Labby knows.
        kept.duration = None;
        assert_eq!(restore(&mut turn, &kept), Some(false));
        assert_eq!(turn.state, TurnState::Error);
    }

    #[test]
    fn words_come_back_once_and_in_order() {
        let text =
            |text: &str| part_of(json!({"kind": "markdown", "id": text, "content": text})).unwrap();
        let notice = || part_of(json!({"kind": "systemNotification", "content": "note"})).unwrap();
        // What Labby showed, what the agent wrote down, what shows then, and
        // whether the agent lacked some of it.
        for (shown, has, shows, lacked) in [
            (
                vec![text("one"), notice(), text("tw")],
                vec![],
                vec!["one", "tw"],
                true,
            ),
            (
                vec![text("one"), text("tw")],
                vec![text("two")],
                vec!["one", "two"],
                true,
            ),
            (
                vec![text("one"), text("tw")],
                vec![text("on")],
                vec!["one", "tw"],
                true,
            ),
            (
                vec![text("tw")],
                vec![text("one"), text("two")],
                vec!["one", "two"],
                false,
            ),
            (
                vec![text("one"), notice()],
                vec![text("one")],
                vec!["one"],
                false,
            ),
        ] {
            let mark = KeptReply {
                words: last_words(&shown),
                ..KeptReply::default()
            };
            let mut turn = turn_of(&has);
            assert_eq!(restore(&mut turn, &mark), Some(lacked));
            let texts: Vec<_> = turn.response_parts.iter().filter_map(text_of).collect();
            assert_eq!(texts, shows);
        }
    }
}
