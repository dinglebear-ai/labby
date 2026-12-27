//! The replies a restarted Labby has to give back. An agent's replay shows one
//! that was cut off as finished, without the words the agent had not written
//! down: when Labby stopped, and with some agents also when the person did.

use ahp_types::state::{
    ChatState, Message, MessageKind, ResponsePart, ToolCallState, Turn, TurnState,
};
use serde_json::{Value, json};

use super::{Core, HOST_STOPPED, StateAction};
use crate::host::Job;
use crate::host::server::{PROVIDER_UNAVAILABLE, SETTINGS_LOST};
use crate::{KeptReply, ProviderKind};

/// What a reply says that a killed Labby cut off.
const LOST: &str = "Labby stopped before this reply was finished, and its last words are lost";
/// What a turn says whose message a stopped Labby still had.
const UNSENT: &str =
    "Labby stopped before this message went to the agent. Send it again if you still want it done.";
/// Most bytes kept of the text of a session's replies.
const MAX_WORDS: usize = 256 * 1024;
/// What a reply says that may have finished without Labby noting it.
const MAY_BE_WHOLE: &str = "Labby stopped before it noted that this reply was finished. It may be whole, or cut off here: ask the agent before you have it done again.";
/// How much of a message's end tells whether a replayed reply answers it, in
/// characters.
const TAIL: usize = 64;

/// The end of a message.
fn tail_of(message: &str) -> String {
    let message = message.trim();
    let start = message.char_indices().rev().nth(TAIL - 1);
    message[start.map_or(0, |(at, _)| at)..].to_owned()
}

/// Whether `message` can be the one that the `kept` reply answers.
/// An agent's copy of that has what was attached below the text, and can have
/// the session's instructions above it.
fn answers(kept: &KeptReply, message: &Message) -> bool {
    let (text, asked) = (message.text.trim(), kept.asked.as_str());
    message.origin.kind == MessageKind::User
        && if asked.is_empty() {
            text.is_empty()
        } else if kept.attached {
            text.contains(asked)
        } else {
            text.ends_with(asked)
        }
}

/// Drop the oldest until the rest is small enough to keep.
fn trim(replies: &mut Vec<KeptReply>) {
    let size = |kept: &KeptReply| {
        let texts = kept.words.iter().chain(&kept.above);
        256 + texts.map(String::len).sum::<usize>()
    };
    while replies.len() > 1 && replies.iter().map(size).sum::<usize>() > MAX_WORDS {
        replies.remove(0);
    }
}

/// Whether `part` is another piece of the text that a reply ends with, or
/// something shown beside it.
fn is_last(part: &ResponsePart) -> bool {
    use ResponsePart::{Error, Markdown, Reasoning, SystemNotification};
    // An error is where an earlier try of the reply ended.
    // A replay can lack the thoughts.
    matches!(
        part,
        Markdown(_) | Error(_) | Reasoning(_) | SystemNotification(_)
    )
}

/// Whether `part` is a tool call that did its work.
fn is_done(part: &ResponsePart) -> bool {
    match part {
        ResponsePart::ToolCall(part) => {
            matches!(&part.tool_call, ToolCallState::Completed(call) if call.success)
        }
        _ => false,
    }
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

/// The ends of the texts above those, to know the reply by when the agent did
/// not write down the tool call between them.
fn above(parts: &[ResponsePart]) -> Vec<String> {
    let end = parts.iter().rposition(|part| !is_last(part)).unwrap_or(0);
    let texts = parts[..end].iter().rev().filter_map(text_of);
    let ends = texts.map(tail_of).filter(|text| !text.is_empty());
    ends.take(TAIL).collect()
}

/// End the replayed `turn` as the `kept` reply did. Returns whether the agent
/// lacked some of its words, or `None` for the turn of another reply. Unless
/// the place of the turn is `sure`, its text has to say that it is the one.
fn restore(turn: &mut Turn, kept: &KeptReply, sure: bool) -> Option<bool> {
    let parts = &mut turn.response_parts;
    let has = |part: &ResponsePart, word: &str| text_of(part).is_some_and(|t| t.contains(word));
    let mut lacked = false;
    // The agent can have written down some of the words, or more than them.
    let end = parts.iter().rposition(|part| !is_last(part));
    let last = end.map_or(0, |at| at + 1);
    // Better no words than those of another reply. After a kill Labby does not
    // know them all.
    let mut texts = parts[last..].iter().filter_map(text_of);
    let text = texts.rfind(|text| !text.is_empty());
    let alike = text.is_some_and(|text| {
        let own = |word: &String| text.contains(word) || word.contains(text);
        kept.words.iter().any(own) || kept.above.iter().any(|end| text.contains(end))
    });
    let killed = kept.duration.is_none();
    if !alike && !(sure && (killed || text.is_none())) {
        return None;
    }
    // It went on after Labby noted what there was of it.
    let more = text.is_some_and(|text| {
        let text = text.trim();
        let whole = |word: &String| word.contains(text) || text.ends_with(word.trim());
        !kept.words.iter().any(whole) && !kept.above.iter().any(|end| text.ends_with(end))
    });
    let done = end.is_some_and(|at| is_done(&parts[at])) && text.is_none();
    let text = text.is_some();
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
    } else if more || (killed && text) || (done && !lacked) {
        // It may have finished just as Labby stopped. Going on with it could do
        // its work twice.
        parts.extend(part_of(
            json!({"kind": "systemNotification", "content": MAY_BE_WHOLE}),
        ));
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

/// Errors of a message that ended before it got to its agent.
const NOT_SENT: [&str; 2] = [SETTINGS_LOST, PROVIDER_UNAVAILABLE];

/// How many of the chat's messages could be taken for that of the `kept` reply,
/// without those that the agent never got: in all, or only `below` that one.
fn alike_in(state: &ChatState, kept: &KeptReply, below: bool) -> usize {
    let unsent = |turn: &&Turn| {
        let failed = |part: &ResponsePart| matches!(part, ResponsePart::Error(part) if NOT_SENT.contains(&part.error.error_type.as_str()));
        !turn.response_parts.is_empty() && turn.response_parts.iter().all(failed)
    };
    let own = state.turns.iter().position(|turn| turn.id == kept.turn_id);
    let from = own.filter(|_| below).map_or(0, |at| at + 1);
    let sent = state.turns[from..].iter().filter(|turn| !unsent(turn));
    let open = state.active_turn.iter();
    let mut open = open.filter(|turn| turn.id != kept.turn_id || !below);
    let sent = sent.filter(|turn| answers(kept, &turn.message)).count();
    sent + usize::from(open.any(|turn| answers(kept, &turn.message)))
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

/// Its agent never got the message of `turn`, which was counted as one more.
fn not_sent(replies: &mut [KeptReply], turn: &Turn) {
    for other in replies.iter_mut().filter(|other| other.turn_id != turn.id) {
        let counted = usize::from(answers(other, &turn.message));
        other.later = other.later.saturating_sub(counted);
    }
}

/// End the `turn` that a stopped Labby had not sent to its agent yet.
pub(super) fn end_unsent(replies: &mut Vec<KeptReply>, turn: &mut Turn) {
    not_sent(replies, turn);
    replies.retain(|kept| kept.turn_id != turn.id);
    turn.response_parts.extend(part_of(json!({
        "kind": "error",
        "error": {"errorType": PROVIDER_UNAVAILABLE, "message": UNSENT},
        "resumable": true,
    })));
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
                let goes_on = resumed && replies.iter().any(|kept| again(&kept));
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
                        goes_on,
                        started_at: turn.started_at.clone(),
                        // Of a reply that goes on after it was cut off.
                        words: last_words(&turn.response_parts),
                        above: above(&turn.response_parts),
                        ..KeptReply::default()
                    };
                    // Without this one.
                    kept.nth = alike_in(state, &kept, false).saturating_sub(1);
                    replies.retain(|other| other.turn_id != kept.turn_id);
                    // Also when it is one that the agent gets once more.
                    for other in replies.iter_mut() {
                        other.later += usize::from(answers(other, &turn.message));
                    }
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
        let turn = state.turns.iter().find(|turn| turn.id == *turn_id);
        if let StateAction::ChatError(end) = action
            && NOT_SENT.contains(&end.part.error.error_type.as_str())
            && let Some(turn) = turn
        {
            not_sent(replies, turn);
        }
        let Some(at) = replies
            .iter()
            .position(|kept| kept.turn_id == *turn_id && kept.duration.is_none())
        else {
            return;
        };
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
            kept.above = turn.map_or_else(Vec::new, |turn| above(&turn.response_parts));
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
        if replies.is_empty() {
            return;
        }
        match chat {
            Some(chat) if !entry.partial => {
                drop_unshown(replies, &chat.state);
                for kept in replies.iter_mut() {
                    kept.later = kept.later.min(alike_in(&chat.state, kept, true));
                }
            }
            Some(_) => {}
            None => replies.clear(),
        }
        self.enqueue(uri, Job::PersistExtras(None));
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
                .filter(|at| answers(kept, &turns[*at].message))
                .collect();
            // Sent before the history was read, and below it.
            if chat.is_some_and(|chat| shows(&chat.state, &kept.turn_id)) {
                kept.nth += found.len();
                return true;
            }
            // Counted from the end, as an agent forgets the oldest first, and
            // what was attached to an earlier message can look like this one.
            let below = chat.map_or(0, |chat| alike_in(&chat.state, kept, false));
            let at = (found.len() + below).checked_sub(1 + kept.later);
            let turn = at.and_then(|at| found.get(at)).map(|at| &mut turns[*at]);
            let lacked = turn.zip(at).and_then(|(turn, at)| {
                // With fewer above it than there were, it can be another one.
                let lacked = restore(turn, kept, at >= kept.nth)?;
                kept.turn_id.clone_from(&turn.id);
                kept.nth = at;
                Some(lacked)
            });
            let Some(lacked) = lacked else {
                tracing::warn!(
                    surface = "agent_host",
                    session = uri,
                    earlier = kept.nth,
                    later = kept.later,
                    found = found.len(),
                    "dropped the kept end of a cut off reply: the agent's history does not say \
                     which reply it is of; the session goes on without it"
                );
                return false;
            };
            lacked || !kept.stopped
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
            let found = answers(&mark(asked, attached), &turn.message);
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
        assert_eq!(restore(&mut turn, &kept, true), None);
        assert_eq!(turn, before);
        // What was cut off after a tool call went on after all.
        kept.stopped = false;
        kept.words.clear();
        assert_eq!(restore(&mut turn, &kept, true), None);
        assert_eq!(turn, before);
        // Killed: the agent has more than Labby knows.
        kept.duration = None;
        assert_eq!(restore(&mut turn, &kept, false), None);
        assert_eq!(restore(&mut turn, &kept, true), Some(false));
        assert_eq!(turn.state, TurnState::Complete);
        assert!(matches!(
            turn.response_parts.last(),
            Some(ResponsePart::SystemNotification(_))
        ));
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
            assert_eq!(restore(&mut turn, &mark, true), Some(lacked));
            let texts: Vec<_> = turn.response_parts.iter().filter_map(text_of).collect();
            assert_eq!(texts, shows);
        }
    }
}
