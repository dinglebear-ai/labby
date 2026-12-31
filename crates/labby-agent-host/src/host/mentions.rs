//! What an "@" in a message completes to: files and folders where its chat
//! works, and the person's other chats.

use serde_json::{Value, json};

#[cfg(unix)]
use super::resources::{Files, mentions::Mention};
use super::server::Dispatcher;
use super::state::ConnId;

/// Most files and folders, and most chats, that one answer lists. Typing more
/// narrows them.
#[cfg(unix)]
const MOST_FILES: usize = 40;
const MOST_CHATS: usize = 10;

/// Longest text after the "@" that is looked for, in characters.
const MOST_TYPED: usize = 256;

/// Longest title that stands for a chat in the message, in characters.
const MOST_TITLE: usize = 80;

/// Whether a character ends a line, or changes how the text around it reads
/// without being seen itself.
pub(super) const fn is_unseen(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The mention a client is typing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Word {
    /// What is typed of it so far, without the "@" and in lower case.
    pub(super) typed: String,
    /// What a mention replaces, in UTF-16 units.
    pub(super) start: usize,
    pub(super) end: usize,
}

/// The mention at `offset` of `text`, in UTF-16 units: a word that starts with
/// an "@", at the start of the text or after a space. A name with spaces is in
/// quotes, `@"like this"`, and ends at the cursor while it has no second quote.
pub(super) fn word(text: &str, offset: usize) -> Option<Word> {
    // Each character with where it starts.
    let mut at = 0;
    let chars: Vec<(usize, char)> = text
        .chars()
        .map(|c| {
            let start = at;
            at += c.len_utf16();
            (start, c)
        })
        .collect();
    let units = |index: usize| chars.get(index).map_or(at, |(start, _)| *start);
    let cursor = chars
        .iter()
        .take_while(|(start, c)| start + c.len_utf16() <= offset);
    let cursor = cursor.count();
    let is = |index: usize, wanted: char| chars.get(index).is_some_and(|(_, c)| *c == wanted);
    let is_space = |index: usize| chars.get(index).is_none_or(|(_, c)| c.is_whitespace());
    let begins = |index: usize| is(index, '@') && (index == 0 || is_space(index - 1));
    let start = (0..cursor).rev().find(|index| {
        begins(*index) && (is(index + 1, '"') || (index + 1..cursor).all(|at| !is_space(at)))
    })?;
    let quoted = is(start + 1, '"') && cursor > start + 1;
    let from = start + 1 + usize::from(quoted);
    let typed: String = chars[from..cursor].iter().map(|(_, c)| *c).collect();
    let over = |c: char| c == '\n' || (quoted && c == '"');
    if typed.contains(over) || typed.chars().count() > MOST_TYPED {
        return None;
    }
    let end = if quoted {
        // One that comes later can belong to something else.
        let second = (cursor..chars.len()).find(|index| is(*index, '"') || is(*index, '\n'));
        let second = second.filter(|index| is(*index, '"') && is_space(index + 1));
        let second = second.filter(|index| *index == from || !is_space(index - 1));
        second.map_or(cursor, |index| index + 1)
    } else {
        (cursor..chars.len())
            .find(|index| is_space(*index))
            .unwrap_or(chars.len())
    };
    Some(Word {
        typed: typed.to_lowercase(),
        start: units(start),
        end: units(end),
    })
}

/// The mention that a `completions` request is about, if it is about one.
pub(super) fn asked(params: &Value) -> Option<Word> {
    let text = params["text"].as_str()?;
    let offset = usize::try_from(params["offset"].as_i64()?).ok()?;
    let fits = params["kind"] == "userMessage" && offset <= text.encode_utf16().count();
    fits.then(|| word(text, offset)).flatten()
}

impl Word {
    /// A completion that puts `name` in the message and `attachment` beside it.
    /// What follows the name is the client's: after a folder a person can go on
    /// with what is in it.
    fn item(&self, name: &str, attachment: Value) -> Value {
        let quotes = name.starts_with('"') || name.contains(char::is_whitespace);
        let quote = if quotes { "\"" } else { "" };
        json!({
            "insertText": format!("@{quote}{name}{quote}"),
            "rangeStart": self.start,
            "rangeEnd": self.end,
            "attachment": attachment,
        })
    }

    #[cfg(unix)]
    fn file(&self, found: &Mention) -> Value {
        let kind = if found.is_dir {
            "directory"
        } else {
            "document"
        };
        self.item(
            &found.label,
            json!({"type": "resource", "uri": found.uri, "label": found.label, "displayKind": kind}),
        )
    }

    fn chat(&self, uri: &str, title: &str) -> Value {
        // Its attachment names the chat, so the text needs no exact title.
        // Clients show a line break in a title as they do elsewhere.
        let title = title.replace(|c: char| is_unseen(c) && !c.is_control(), " ");
        let plain = |c: char| match c {
            '"' => '\'',
            c if is_unseen(c) => ' ',
            c => c,
        };
        let name: String = title.chars().map(plain).take(MOST_TITLE).collect();
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.item(
            &name,
            json!({"type": "chat", "resource": uri, "label": title}),
        )
    }
}

/// The completions of `word` in `channel`, a chat or a session.
pub(super) async fn items(
    dispatcher: &Dispatcher,
    #[cfg(unix)] files: &Files,
    conn: ConnId,
    channel: &str,
    word: &Word,
) -> Vec<Value> {
    #[cfg(unix)]
    let found = super::resources::mentions::find(files, conn, channel, &word.typed, MOST_FILES);
    #[cfg(unix)]
    let mut items: Vec<Value> = found.await.iter().map(|found| word.file(found)).collect();
    #[cfg(not(unix))]
    let mut items: Vec<Value> = Vec::new();
    let chats = dispatcher
        .lock()
        .chats_titled(conn, channel, &word.typed, MOST_CHATS);
    items.extend(chats.iter().map(|(uri, title)| word.chat(uri, title)));
    items
}

#[cfg(test)]
mod tests;
