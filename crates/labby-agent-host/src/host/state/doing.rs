//! What a chat is doing now, as one short line: the `activity` of the chat and
//! of its session, for lists that show no messages.
//!
//! It comes from the chat's own state, so without a turn there is none. AHP's
//! reducers leave it alone when a turn ends, so the host takes it away in the
//! same step.

use std::time::{Duration, Instant};

use ahp_types::state::{ChatState, ResponsePart, ToolCallRunningState, ToolCallState};
use serde_json::json;

use super::{Core, action};
use crate::host::Chore;

/// The least time between two lines of one chat.
pub(in crate::host) const PACE: Duration = Duration::from_millis(500);
/// Longest line, in characters.
const LONGEST: usize = 100;

/// When a chat's line last changed, and whether a newer one waits.
#[derive(Default)]
pub(super) struct Told {
    at: Option<Instant>,
    waits: bool,
}

/// What runs in a chat: the tool that started last, or what the agent does
/// between tools. `None` when nothing does, or all of it waits for a person,
/// as the chat's status says.
fn line(chat: &ChatState) -> Option<String> {
    let turn = chat.active_turn.as_ref()?;
    if turn.id.starts_with(crate::map::NOTICE_TURN) {
        return None;
    }
    let mut waits = false;
    for part in turn.response_parts.iter().rev() {
        match part {
            ResponsePart::InputRequest(asked) => waits |= asked.response.is_none(),
            ResponsePart::ToolCall(call) => match &call.tool_call {
                // The plan is shown as a call that runs for the whole turn.
                ToolCallState::Running(call) if call.tool_name != "plan" => {
                    return Some(title(call));
                }
                ToolCallState::PendingConfirmation(_)
                | ToolCallState::PendingResultConfirmation(_)
                | ToolCallState::AuthRequired(_) => waits = true,
                _ => {}
            },
            _ => {}
        }
    }
    let doing = match turn.response_parts.last() {
        Some(ResponsePart::Markdown(_)) => "Writing",
        _ => "Thinking",
    };
    (!waits).then(|| doing.to_owned())
}

fn title(call: &ToolCallRunningState) -> String {
    let shown = [&call.display_name, &call.tool_name]
        .into_iter()
        .map(|name| one_line(name))
        .find(|name| !name.is_empty());
    let Some(shown) = shown else {
        return "Using a tool".to_owned();
    };
    let kind = call.meta.as_ref().and_then(|meta| meta.get("toolKind"));
    if kind.is_none_or(|kind| kind != "terminal") {
        return shown;
    }
    // The title of a command is the command itself.
    let command = ["Run ", "Running "]
        .iter()
        .find_map(|word| shown.strip_prefix(word));
    cut(&format!("Running {}", command.unwrap_or(&shown)))
}

/// The first line of `text` with something in it, as plain text.
fn one_line(text: &str) -> String {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next().unwrap_or_default();
    // Marks that turn the direction of text around would do so to what a client
    // shows beside it.
    let odd = |c: char| {
        c.is_control() || c == '`' || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let plain: String = first
        .chars()
        .take(4 * LONGEST)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !odd(*c))
        .collect();
    let mut line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if lines.next().is_some() {
        line.push('…');
    }
    cut(&line)
}

fn cut(line: &str) -> String {
    match line.char_indices().nth(LONGEST) {
        None => line.to_owned(),
        Some(_) => {
            let kept: String = line.chars().take(LONGEST - 1).collect();
            format!("{}…", kept.trim_end())
        }
    }
}

impl Core {
    /// Show what a chat does now, if that changed. A line that comes too soon
    /// after the last one waits, and only the newest then shows; one that goes
    /// does so at once.
    pub(super) fn show_activity(&mut self, chat: &str) {
        // Nobody has connected yet, so nobody watches and nothing would show a
        // line that waits.
        if self.chores_waiting.is_some() {
            return;
        }
        let Some(entry) = self.chats.get_mut(chat) else {
            return;
        };
        let now = line(&entry.state);
        if now == entry.state.activity {
            return;
        }
        let soon = |told: &Told| told.waits || told.at.is_some_and(|at| at.elapsed() < PACE);
        if now.is_some() && soon(&entry.doing) {
            if !std::mem::replace(&mut entry.doing.waits, true) {
                self.chore(Chore::Activity(chat.to_owned()));
            }
            return;
        }
        entry.doing.at = Some(Instant::now());
        let mut news = json!({"type": "chat/activityChanged"});
        if let Some(line) = now {
            news["activity"] = json!(line);
        }
        self.commit_internal(chat, action(news));
    }

    /// Show the line of a chat that waited.
    pub(in crate::host) fn activity_due(&mut self, chat: &str) {
        if let Some(entry) = self.chats.get_mut(chat) {
            entry.doing = Told::default();
            self.show_activity(chat);
        }
    }

    /// Show what every chat does now.
    pub(super) fn show_activities(&mut self) {
        let chats = self.chats.iter();
        let busy = chats.filter(|(_, chat)| chat.state.active_turn.is_some());
        let busy: Vec<String> = busy.map(|(uri, _)| uri.clone()).collect();
        for chat in busy {
            self.show_activity(&chat);
        }
    }
}

#[cfg(test)]
mod tests;
