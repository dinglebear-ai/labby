//! Brings the daemon's alerts to a Claude Code channel.
//!
//! The channel reads an inbox that only this bridge knows, while the daemon is
//! what watches servers. So the bridge polls the alerts as the daemon's caller,
//! with that caller's view, and puts them into the channel's own inbox.

use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{ClientRequest, CustomRequest, ErrorCode, ServerResult};
use rmcp::service::{Peer, ServiceError};
use rmcp::{ErrorData, RoleClient};
use serde_json::{Value, json};

use crate::dispatch::agent_events::AlertKind;
use crate::dispatch::codemode_notices::{AlertDetails, PublishNotice, now_ms};
use crate::mcp::claude_channel::ChannelSession;

const EVERY: Duration = Duration::from_secs(30);

/// Runs until the daemon says that it offers no alerts, or the task is dropped.
pub(crate) async fn relay(daemon: Peer<RoleClient>, channel: Arc<ChannelSession>) {
    let mut cursors: [Option<String>; AlertKind::FOR_INBOX.len()] = Default::default();
    let mut ticks = tokio::time::interval(EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        for (kind, cursor) in AlertKind::FOR_INBOX.into_iter().zip(&mut cursors) {
            let page = match poll(&daemon, kind, cursor.as_deref()).await {
                Ok(page) => page,
                // An older daemon, or one without an inbox.
                Err(ServiceError::McpError(ErrorData { code, .. }))
                    if code == ErrorCode::METHOD_NOT_FOUND || code.0 == -32_023 =>
                {
                    tracing::info!(
                        subsystem = "agent_events",
                        "the daemon offers no alerts for this channel"
                    );
                    return;
                }
                Err(error) => {
                    tracing::debug!(
                        subsystem = "agent_events",
                        error = %error,
                        "alerts could not be read from the daemon"
                    );
                    continue;
                }
            };
            let mut all = true;
            for event in page["events"].as_array().into_iter().flatten() {
                all &= deliver(&channel, kind, event).await;
            }
            // A failed delivery is read again. The inbox drops the others.
            if all && let Some(next) = page["cursor"].as_str() {
                *cursor = Some(next.to_owned());
            }
        }
    }
}

async fn poll(
    daemon: &Peer<RoleClient>,
    kind: AlertKind,
    cursor: Option<&str>,
) -> Result<Value, ServiceError> {
    let mut params = json!({"name": kind.name()});
    if let Some(cursor) = cursor {
        params["cursor"] = cursor.into();
    }
    let request = ClientRequest::CustomRequest(CustomRequest::new("events/poll", Some(params)));
    match daemon.send_request(request).await? {
        ServerResult::CustomResult(result) => Ok(result.0),
        _ => Err(ServiceError::UnexpectedResponse),
    }
}

async fn deliver(channel: &ChannelSession, kind: AlertKind, event: &Value) -> bool {
    let (Some(id), Some(data)) = (event["eventId"].as_str(), event["data"].as_object()) else {
        return true;
    };
    let inbox = match channel
        .store
        .controls(channel.recipient.clone(), true, None)
        .await
    {
        Ok((Some(inbox), _)) => inbox.id,
        _ => return false,
    };
    channel
        .store
        .publish_alert(
            PublishNotice {
                inbox_id: inbox,
                source: kind.name().to_owned(),
                level: kind.level(),
                message: data
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                dedupe_key: id.to_owned(),
                ttl_seconds: 3_600,
            },
            AlertDetails {
                data: Value::Object(data.clone()),
                at: now_ms(),
                offered: true,
            },
        )
        .await
        .is_ok()
}
