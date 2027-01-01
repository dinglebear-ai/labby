//! MCP Events for a run.
//!
//! Events belong to the caller's authenticated MCP request: the product host
//! answers them through the same handler as a direct `events/list` or
//! `events/poll`. This module adds the scope of the run itself and the
//! connection an event list needs.

use std::time::Duration;

use labby_codemode::{CodeModeCaller, CodeModeSurface, EventPoll, ToolScope};
use labby_runtime::error::ToolError;
use serde_json::{Value, json};

use crate::gateway::manager::GatewayManager;

use super::code_mode_host::{oauth_subject, runtime_owner};
use super::native::NATIVE_NAMESPACE;

/// How often a wait checks that the run may still use the upstream.
const SCOPE_RECHECK: Duration = Duration::from_secs(30);
/// How long past the end of a wait its upstream may take to connect. The wait
/// itself ends 5 seconds before the run, which leaves room for this.
const CONNECT_GRACE: Duration = Duration::from_secs(2);

fn unavailable() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "forbidden".to_owned(),
        message: "events are only available to a Code Mode run started over Labby's main MCP HTTP route by a signed-in caller with the `lab` scope; the CLI, protected routes and Project routes have none".to_owned(),
    }
}

fn out_of_scope(source: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "forbidden".to_owned(),
        message: format!("the events of `{source}` are outside this Code Mode scope"),
    }
}

/// The upstream part of an event's name. Labby's own events have none.
fn event_source(name: &str) -> &str {
    name.split_once('/')
        .map_or(NATIVE_NAMESPACE, |(upstream, _)| upstream)
}

async fn allows(manager: &GatewayManager, scope: &ToolScope, source: &str) -> bool {
    if source == NATIVE_NAMESPACE {
        return scope.allows(NATIVE_NAMESPACE, "events");
    }
    manager
        .scope_upstreams(scope)
        .await
        .is_none_or(|allowed| allowed.contains(source))
}

/// Check that the run may use SOURCE, then connect it: only a connected server
/// can say which events it has.
async fn ready(
    manager: &GatewayManager,
    source: &str,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<(), ToolError> {
    if !allows(manager, scope, source).await {
        return Err(out_of_scope(source));
    }
    if source == NATIVE_NAMESPACE {
        return Ok(());
    }
    let owner = runtime_owner(caller, surface);
    let subject = oauth_subject(caller).filter(|subject| !subject.is_empty());
    manager
        .ensure_upstream_call_ready(source, Some(&owner), subject)
        .await
}

/// List the events this run may read, of UPSTREAM alone or of everything
/// connected.
pub(super) async fn list_events(
    manager: &GatewayManager,
    upstream: Option<&str>,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    let (token, provider) = manager
        .code_mode_native_token(scope, surface)
        .await
        .ok_or_else(unavailable)?;
    if let Some(upstream) = upstream {
        ready(manager, upstream, caller, surface, scope).await?;
    }
    let allowed = manager.scope_upstreams(scope).await;
    let own = scope.allows(NATIVE_NAMESPACE, "events");
    let mut events = provider
        .list_events(token, upstream.filter(|name| *name != NATIVE_NAMESPACE))
        .await?;
    events.retain(|event| {
        let source = event_source(event["name"].as_str().unwrap_or_default());
        upstream.is_none_or(|upstream| upstream == source)
            && if source == NATIVE_NAMESPACE {
                own
            } else {
                allowed
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(source))
            }
    });
    for event in &mut events {
        // A script has no address that a webhook could reach.
        if let Some(modes) = event.get_mut("delivery").and_then(Value::as_array_mut) {
            modes.retain(|mode| mode != "webhook");
        }
    }
    Ok(json!({ "events": events }))
}

pub(super) async fn poll_events(
    manager: &GatewayManager,
    poll: EventPoll,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    let (token, provider) = manager
        .code_mode_native_token(scope, surface)
        .await
        .ok_or_else(unavailable)?;
    let source = event_source(&poll.name).to_owned();
    let connect = ready(manager, &source, caller, surface, scope);
    match poll.wait_until {
        Some(until) => tokio::time::timeout_at(until + CONNECT_GRACE, connect)
            .await
            .map_err(|_| ToolError::Sdk {
                sdk_kind: "timeout".to_owned(),
                message: format!(
                    "`{source}` did not connect within `waitMs`; no events were read, so the same cursor still holds"
                ),
            })??,
        None => connect.await?,
    }
    while_allowed(manager, scope, &source, provider.poll_events(token, poll)).await
}

/// WAIT, or a refusal once SOURCE leaves the run's scope: an upstream that
/// stops being shared also ends a wait for it.
async fn while_allowed(
    manager: &GatewayManager,
    scope: &ToolScope,
    source: &str,
    wait: impl Future<Output = Result<Value, ToolError>>,
) -> Result<Value, ToolError> {
    let lost = async {
        loop {
            tokio::time::sleep(SCOPE_RECHECK).await;
            if !allows(manager, scope, source).await {
                break;
            }
        }
    };
    tokio::select! {
        answer = wait => answer,
        () = lost => Err(out_of_scope(source)),
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
