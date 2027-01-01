//! MCP adaptation only: derive recipient authority, handle control inputs, and
//! attach advisory notices without replacing the user's result or error.
use crate::dispatch::codemode_notices::{
    NoticeBatch, NoticeError, NoticeRecipient, NoticeStore, validate_acknowledgments,
};
use crate::mcp::{
    notice_identity::{legacy_notice_recipient, notice_recipient},
    server::LabMcpServer,
};
use rmcp::{
    RoleServer,
    model::{CallToolResult, ContentBlock},
    service::RequestContext,
};
use serde_json::{Map, Value};

pub(crate) struct NoticeControl {
    store: NoticeStore,
    recipient: Option<NoticeRecipient>,
    alternate: Option<NoticeRecipient>,
    fields: Map<String, Value>,
}

pub(crate) struct NoticeInput {
    register: bool,
    ids: Option<Vec<String>>,
}

pub(super) async fn prepare(
    server: &LabMcpServer,
    args: &Map<String, Value>,
    context: &RequestContext<RoleServer>,
    read_only: bool,
) -> Result<NoticeControl, NoticeError> {
    let recipient = legacy_notice_recipient(server, context);
    let alternate = notice_recipient(server, context).filter(|verified| {
        recipient
            .as_ref()
            .is_some_and(|primary| verified != primary)
    });
    let input = NoticeInput::parse(args, read_only)?;
    let register = input.register;
    let control = prepare_for_recipient(
        server.route_runtime.code_mode_notifications.clone(),
        recipient,
        alternate,
        input,
    )
    .await?;
    // An agent that registers for notices is also told when one of its servers
    // or sign-ins stops working.
    if register
        && let Some(events) = &server.route_runtime.agent_events
        && let Some(inbox) = control
            .fields
            .get("notification_inbox")
            .and_then(|inbox| inbox["id"].as_str())
    {
        events
            .follow_alerts_in_inbox(inbox, server.alert_reader(context))
            .await;
    }
    Ok(control)
}

impl NoticeInput {
    pub(crate) fn parse(args: &Map<String, Value>, read_only: bool) -> Result<Self, NoticeError> {
        let register = match args.get("notification_inbox") {
            Some(Value::Bool(v)) => *v,
            None => false,
            _ => return Err(NoticeError::Invalid),
        };
        let ids = match args.get("ack_notifications") {
            None => None,
            Some(value) => {
                let values = value
                    .as_array()
                    .filter(|v| v.len() <= crate::dispatch::codemode_notices::MAX_ACKS)
                    .ok_or(NoticeError::Invalid)?;
                let ids = values
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .filter(|s| s.len() == 33)
                            .map(ToOwned::to_owned)
                            .ok_or(NoticeError::Invalid)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Some(ids)
            }
        };
        if let Some(ids) = &ids {
            validate_acknowledgments(ids)?;
        }
        if read_only && (register || ids.is_some()) {
            return Err(NoticeError::ReadOnly);
        }
        Ok(Self { register, ids })
    }

    /// Whether the controls register an inbox, and how many IDs they ACK.
    /// Diagnostics use these counts; the IDs themselves are never logged.
    pub(crate) fn shape(&self) -> (bool, usize) {
        (self.register, self.ids.as_ref().map_or(0, Vec::len))
    }
}

/// Mark an admitted result whose notification controls could not settle.
///
/// The stdio bridge runs its local controls after the daemon has already run
/// the script, so a control failure must not turn that result into an error.
/// It adds a typed `notification_controls` field instead of leaving the client
/// to infer failure from a missing receipt. `retryable` says whether repeating
/// only the controls, with the same ACK IDs, can settle them. Like any notice
/// decoration, it is skipped (and the result left unchanged) when a field
/// would collide or the response would exceed its budget.
pub(crate) fn mark_unsettled(result: &mut CallToolResult, error: NoticeError, max_bytes: usize) {
    let fields = unsettled_fields(error);
    if let Some(candidate) = decorated(result, &fields, None, max_bytes) {
        *result = candidate;
    }
}

fn unsettled_fields(error: NoticeError) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert(
        "notification_controls".into(),
        serde_json::json!({
            "status": "unsettled",
            "kind": error.kind(),
            "retryable": matches!(error, NoticeError::Busy | NoticeError::Deadline),
        }),
    );
    fields
}

pub(crate) async fn prepare_for_recipient(
    store: NoticeStore,
    recipient: Option<NoticeRecipient>,
    alternate: Option<NoticeRecipient>,
    input: NoticeInput,
) -> Result<NoticeControl, NoticeError> {
    let NoticeInput { register, ids } = input;
    let mut fields = Map::new();
    if register || ids.is_some() {
        let who = recipient.clone().ok_or(NoticeError::Identity)?;
        let (inbox, acknowledged) = match store
            .controls_for_recipients(who, alternate.clone(), register, ids)
            .await
        {
            Ok(receipts) => receipts,
            Err(error @ (NoticeError::Busy | NoticeError::Deadline)) => {
                fields = unsettled_fields(error);
                (None, None)
            }
            Err(error) => return Err(error),
        };
        if let Some(inbox) = inbox {
            fields.insert(
                "notification_inbox".into(),
                serde_json::to_value(inbox).map_err(|_| NoticeError::Unavailable)?,
            );
        }
        if let Some(acknowledged) = acknowledged {
            fields.insert(
                "acknowledged_notifications".into(),
                serde_json::to_value(acknowledged).map_err(|_| NoticeError::Unavailable)?,
            );
        }
    }
    Ok(NoticeControl {
        store,
        recipient,
        alternate,
        fields,
    })
}

fn decorated(
    result: &CallToolResult,
    fields: &Map<String, Value>,
    batch: Option<&NoticeBatch>,
    max_bytes: usize,
) -> Option<CallToolResult> {
    let has_controls = !fields.is_empty();
    let mut fields = fields.clone();
    if let Some(batch) = batch {
        let Value::Object(batch) = serde_json::to_value(batch).ok()? else {
            return None;
        };
        fields.extend(batch);
    }
    if fields.is_empty() {
        return None;
    }
    let mut candidate = result.clone();
    let mut text: Value = serde_json::from_str(&candidate.content.first()?.as_text()?.text).ok()?;
    let structured = candidate.structured_content.as_mut()?.as_object_mut()?;
    let text_object = text.as_object_mut()?;
    for (key, value) in fields {
        if structured.contains_key(&key) || text_object.contains_key(&key) {
            return None;
        }
        structured.insert(key.clone(), value.clone());
        text_object.insert(key, value);
    }
    let ContentBlock::Text(block) = candidate.content.first_mut()? else {
        return None;
    };
    block.text = serde_json::to_string(&text).ok()?;
    if has_controls {
        super::bound_upstream_content(&mut candidate, max_bytes);
    }
    let encoded = serde_json::to_string(&candidate).ok()?;
    if encoded.len() > max_bytes {
        return None;
    }
    Some(candidate)
}

impl NoticeControl {
    pub(crate) async fn attach(&self, result: &mut CallToolResult, max_bytes: usize) {
        if let Some(who) = self.recipient.clone() {
            let original = result.clone();
            let fields = self.fields.clone();
            match self
                .store
                .deliver_for_recipients(who, self.alternate.clone(), move |batch| {
                    decorated(&original, &fields, Some(batch), max_bytes)
                })
                .await
            {
                Ok(Some(candidate)) => {
                    *result = candidate;
                    return;
                }
                Ok(None) => {}
                Err(error) => tracing::debug!(
                    subsystem = "agent_notifications",
                    action = "defer",
                    kind = error.kind(),
                    "notices deferred; execution result preserved"
                ),
            }
        }
        if !self.fields.is_empty() {
            if let Some(candidate) = decorated(result, &self.fields, None, max_bytes) {
                *result = candidate;
            } else {
                tracing::warn!(
                    max_bytes,
                    "Code Mode notice control confirmations could not fit the result"
                );
                let fields =
                    Map::from_iter([("notification_controls_omitted".into(), Value::Bool(true))]);
                if let Some(candidate) = decorated(result, &fields, None, max_bytes) {
                    *result = candidate;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
