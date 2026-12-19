//! AHP messages as ACP prompts, and ACP permission options as AHP
//! confirmation options.
//!
//! Ported from hydra-ahp's `src/bridge/prompt.ts` (MIT, Copyright (c) 2026
//! Sam Magnuson, <https://github.com/smagnuso/hydra-ahp>). The provider
//! runtime checks the blocks against the agent's `promptCapabilities` before
//! it sends the prompt.

use serde_json::{Value, json};

use super::turns::text;

const ALLOW: &[&str] = &["allow_once", "allow_always"];
const REJECT: &[&str] = &["reject_once", "reject_always"];

fn attachment_block(attachment: &Value) -> Result<Option<Value>, String> {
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
        other => Err(format!(
            "{} attachments are not supported by this host yet",
            other.unwrap_or("untyped")
        )),
    }
}

/// An AHP message as an ACP prompt: its text, then one block per attachment.
pub(super) fn to_acp_prompt(message: &Value) -> Result<Vec<Value>, String> {
    let mut blocks = Vec::new();
    if let Some(said) = text(message, "text").filter(|said| !said.is_empty()) {
        blocks.push(json!({"type": "text", "text": said}));
    }
    for attachment in message
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        blocks.extend(attachment_block(attachment)?);
    }
    if blocks.is_empty() {
        return Err("the message is empty".to_owned());
    }
    Ok(blocks)
}

/// ACP permission options as AHP confirmation options; approvals and denials
/// go in separate groups.
pub(super) fn confirmation_options(options: &[Value]) -> Vec<Value> {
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
                "id": id,
                "label": text(option, "name").unwrap_or(id),
                "kind": if approve { "approve" } else { "deny" },
                "group": i32::from(!approve),
            }))
        })
        .collect()
}

/// The ACP option to answer with: the client's pick when it is one of ours,
/// otherwise the first of the right kind, once before always.
pub(super) fn choose_option(
    options: &[Value],
    approved: bool,
    selected: Option<&str>,
) -> Option<String> {
    let wanted = if approved { ALLOW } else { REJECT };
    let kind_of = |id: &str| {
        options
            .iter()
            .find(|option| text(option, "optionId") == Some(id))
            .and_then(|option| text(option, "kind"))
    };
    if let Some(selected) = selected
        && kind_of(selected).is_some_and(|kind| wanted.contains(&kind))
    {
        return Some(selected.to_owned());
    }
    wanted.iter().find_map(|kind| {
        options
            .iter()
            .find(|option| text(option, "kind") == Some(kind))
            .and_then(|option| text(option, "optionId"))
            .map(str::to_owned)
    })
}
