//! AHP messages as ACP prompts, and ACP permission options as AHP
//! confirmation options.
//!
//! Ported from hydra-ahp's `src/bridge/prompt.ts` (MIT, Copyright (c) 2026
//! Sam Magnuson, <https://github.com/smagnuso/hydra-ahp>). The provider
//! runtime checks the blocks against the agent's `promptCapabilities` before
//! it sends the prompt.

use std::collections::HashSet;

use ahp_types::common::StringOrMarkdown;
use ahp_types::state::{Annotation, ToolCallPendingConfirmationState};
use serde_json::{Value, json};

use super::turns::text;
use crate::{AttachedChat, side_chat};

const ALLOW: &[&str] = &["allow_once", "allow_always"];
const REJECT: &[&str] = &["reject_once", "reject_always"];

/// The key under a call's `_meta.labby` that says an approval has to name an
/// option.
const NEEDS_OPTION: &str = "needsOption";

/// A session's comments on files, and the channel they are on.
pub(super) type Annotations = (String, Vec<Annotation>);

/// `text` on one line.
fn on_one_line(text: &str) -> String {
    let ends = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    text.replace(ends, " ")
}

/// A URI as a URI has it, so that nothing in it reads as what comes after it.
fn no_spaces(uri: &str) -> String {
    let mut clean = String::with_capacity(uri.len());
    for c in uri.chars() {
        if c.is_whitespace() || c.is_control() {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                clean.push_str(&format!("%{byte:02X}"));
            }
        } else {
            clean.push(c);
        }
    }
    clean
}

/// `text` with every line after the first indented, whatever ends its lines.
fn indented(text: &str) -> String {
    let ends = |c: char| {
        matches!(
            c,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    text.replace("\r\n", "\n").replace(ends, "\n  ")
}

/// The comments an attachment names, as the agent reads them. Those in
/// `already` are in the message: a short message could name one many times over.
fn comments(
    attachment: &Value,
    label: &str,
    kept: &Annotations,
    already: &mut HashSet<String>,
) -> Result<String, String> {
    let (channel, kept) = kept;
    let label = on_one_line(label);
    if text(attachment, "resource") != Some(channel) {
        return Err(format!(
            "attachment {label} is not of this session's annotations"
        ));
    }
    let named: Vec<&Annotation> = match attachment.get("annotationIds").and_then(Value::as_array) {
        None => kept.iter().collect(),
        Some(ids) => {
            let gone = || format!("attachment {label} names a comment that is gone");
            let ids: Option<HashSet<&str>> = ids.iter().map(Value::as_str).collect();
            let ids = ids.ok_or_else(gone)?;
            let named: Vec<_> = kept
                .iter()
                .filter(|annotation| ids.contains(annotation.id.as_str()))
                .collect();
            if named.len() < ids.len() {
                return Err(gone());
            }
            named
        }
    };
    let mut said = format!("Comments on files ({label}):");
    if named.is_empty() {
        said.push_str(" none");
    }
    let some = !named.is_empty();
    let new: Vec<_> = named
        .into_iter()
        .filter(|annotation| already.insert(annotation.id.clone()))
        .collect();
    if some && new.is_empty() {
        said.push_str(" the ones above");
    }
    for annotation in new {
        said.push_str("\n\n");
        said.push_str(&no_spaces(&annotation.resource));
        if let Some(range) = &annotation.range {
            // Editors and agents count lines and columns from 1.
            said.push_str(&format!(
                ", line {} column {} to line {} column {}",
                range.start.line.saturating_add(1),
                range.start.character.saturating_add(1),
                range.end.line.saturating_add(1),
                range.end.character.saturating_add(1)
            ));
        }
        if annotation.resolved {
            said.push_str(" (resolved)");
        }
        for entry in &annotation.entries {
            let (StringOrMarkdown::Plain(body) | StringOrMarkdown::Markdown { markdown: body }) =
                &entry.text;
            said.push_str("\n- ");
            said.push_str(&indented(body));
        }
    }
    Ok(said)
}

/// What was said in the chat an attachment names, unless that is in the message
/// already.
fn chat_block(
    attachment: &Value,
    label: &str,
    chats: &[AttachedChat],
    already: &mut HashSet<String>,
) -> Result<Option<Value>, String> {
    let (resource, end) = (text(attachment, "resource"), text(attachment, "endTurn"));
    let named = |one: &&AttachedChat| {
        Some(one.resource.as_str()) == resource && one.end_turn.as_deref() == end
    };
    let chat = chats.iter().find(named).ok_or_else(|| {
        format!("the attached chat {label} can no longer be read up to its turn; attach it again")
    })?;
    let new = already.insert(format!("{} {end:?}", chat.resource));
    Ok(new.then(|| {
        let share = side_chat::MAX_CHARS / chats.len().max(1);
        json!({"type": "text", "text": side_chat::attached(chat, label, share)})
    }))
}

fn attachment_block(
    attachment: &Value,
    annotations: &Annotations,
    chats: &[AttachedChat],
    already: &mut HashSet<String>,
) -> Result<Option<Value>, String> {
    let label = text(attachment, "label").unwrap_or("attachment");
    match text(attachment, "type") {
        Some("simple") => Ok(text(attachment, "modelRepresentation")
            .filter(|body| !body.is_empty())
            .map(|body| json!({"type": "text", "text": body}))),
        Some("resource") => {
            let uri =
                text(attachment, "uri").ok_or_else(|| format!("attachment {label} has no uri"))?;
            let mut link = json!({"type": "resource_link", "uri": uri, "name": label});
            if let Some(mime) = text(attachment, "contentType") {
                link["mimeType"] = json!(mime);
            }
            Ok(Some(link))
        }
        Some("embeddedResource") => {
            let data = text(attachment, "data").unwrap_or_default();
            let mime = text(attachment, "contentType").unwrap_or("application/octet-stream");
            if mime.starts_with("image/") {
                return Ok(Some(
                    json!({"type": "image", "mimeType": mime, "data": data}),
                ));
            }
            let uri = format!("attachment:{}", label.replace(' ', "%20"));
            Ok(Some(json!({
                "type": "resource",
                "resource": {"uri": uri, "mimeType": mime, "blob": data},
            })))
        }
        Some("annotations") => comments(attachment, label, annotations, already)
            .map(|body| Some(json!({"type": "text", "text": body}))),
        Some("chat") => chat_block(attachment, label, chats, already),
        other => Err(format!(
            "{} attachments are not supported by this host yet",
            other.unwrap_or("untyped")
        )),
    }
}

/// Whether a message has an attachment of this `kind`.
pub(super) fn names(message: &Value, kind: &str) -> bool {
    let attachments = message.get("attachments").and_then(Value::as_array);
    let named = |attachment: &Value| text(attachment, "type") == Some(kind);
    attachments.is_some_and(|all| all.iter().any(named))
}

/// An AHP message as an ACP prompt: its text, then one block per attachment.
/// `chats` are those it attaches.
pub(super) fn to_acp_prompt(
    message: &Value,
    annotations: &Annotations,
    chats: &[AttachedChat],
) -> Result<Vec<Value>, String> {
    let mut blocks = Vec::new();
    let mut already = HashSet::new();
    if let Some(said) = text(message, "text").filter(|said| !said.is_empty()) {
        blocks.push(json!({"type": "text", "text": said}));
    }
    for attachment in message
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        blocks.extend(attachment_block(
            attachment,
            annotations,
            chats,
            &mut already,
        )?);
    }
    if blocks.is_empty() {
        return Err("the message is empty".to_owned());
    }
    Ok(blocks)
}

/// The id clients answer with to pick an option of a call's `question`, counted
/// from 1. No two questions of a call share one, so an answer to an earlier one
/// fits no later one. A first question has the agent's own ids, unless one looks
/// like a later question's.
fn answer_id(question: u32, id: &str) -> String {
    let numbered = id.split_once('#').is_some_and(|(number, _)| {
        !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit())
    });
    if question == 1 && !numbered {
        return id.to_owned();
    }
    format!("{question}#{id}")
}

/// ACP permission options as AHP confirmation options; approvals and denials
/// go in separate groups. One of a kind that ACP does not define is left out:
/// nothing says whether it approves.
pub(super) fn confirmation_options(question: u32, options: &[Value]) -> Vec<Value> {
    options
        .iter()
        .filter_map(|option| {
            let id = text(option, "optionId")?;
            let kind = text(option, "kind").unwrap_or_default();
            let approve = ALLOW.contains(&kind);
            if !approve && !REJECT.contains(&kind) {
                return None;
            }
            Some(json!({
                "id": answer_id(question, id),
                "label": text(option, "name").unwrap_or(id),
                "kind": if approve { "approve" } else { "deny" },
                "group": i32::from(!approve),
            }))
        })
        .collect()
}

/// The first option of the first of these kinds that the question has.
fn first_of<'a>(options: &'a [Value], kinds: &[&str]) -> Option<&'a str> {
    kinds.iter().find_map(|kind| {
        options
            .iter()
            .find(|option| text(option, "kind") == Some(kind))
            .and_then(|option| text(option, "optionId"))
    })
}

/// The ACP option of a call's `question` that stands for an approval that names
/// none: only one for this time, and only where the approval cannot be for an
/// earlier question.
fn plain_approval(question: u32, options: &[Value]) -> Option<&str> {
    first_of(options, &["allow_once"]).filter(|_| question == 1)
}

/// Have a question tell clients that an approval has to name an option, where
/// one that names none stands for nothing.
pub(super) fn mark_needs_option(ready: &mut Value, question: u32, options: &[Value]) {
    if plain_approval(question, options).is_none() {
        ready["_meta"]["labby"][NEEDS_OPTION] = json!(true);
    }
}

/// Whether an approval of this call has to name an option.
pub(crate) fn needs_option(call: &ToolCallPendingConfirmationState) -> bool {
    let labby = call.meta.as_ref().and_then(|meta| meta.get("labby"));
    labby.is_some_and(|labby| labby[NEEDS_OPTION] == true)
}

/// The agent's answer to a call's `question`. `None` when the client's is not
/// for this question. A denial always is: the chat shows the call as denied.
pub(super) fn outcome(
    question: u32,
    options: &[Value],
    approved: bool,
    selected: Option<&str>,
) -> Option<Value> {
    let wanted = if approved { ALLOW } else { REJECT };
    let picked = selected.and_then(|selected| {
        options
            .iter()
            .filter(|option| text(option, "kind").is_some_and(|kind| wanted.contains(&kind)))
            .filter_map(|option| text(option, "optionId"))
            .find(|id| answer_id(question, id) == selected)
    });
    let option = match (picked, approved) {
        (Some(picked), _) => Some(picked),
        (None, true) if selected.is_some() => return None,
        (None, true) => Some(plain_approval(question, options)?),
        (None, false) => first_of(options, REJECT),
    };
    Some(option.map_or_else(
        || json!({"outcome": {"outcome": "cancelled"}}),
        |option| json!({"outcome": {"outcome": "selected", "optionId": option}}),
    ))
}
