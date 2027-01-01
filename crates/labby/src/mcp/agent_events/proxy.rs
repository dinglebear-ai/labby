//! Upstream servers' MCP Events, proxied under `{upstream}/{name}`.
//!
//! Labby's own event name has no `/`, so a slash in `params.name` always means
//! an upstream event. The adapter keeps naming, scope policy and wire mapping;
//! the pool owns the upstream connections, permits and deadlines.
//!
//! Who may reach which upstream:
//! - An OAuth upstream is called as the caller's own subject, so read scope is
//!   enough to list, poll and stream, and `lab`/`lab:admin` to (un)subscribe.
//! - A shared-credential upstream sees every Labby caller as one principal.
//!   Read scope can list, poll and stream its events, as for an OAuth
//!   upstream. Webhook subscriptions, which outlive the request and are not
//!   owned per caller upstream, need `lab:admin`.
//! - Webhook subscribe and unsubscribe answer `-32026` while the daemon runs
//!   without `--mcp-events`, for upstream events as for Labby's own.
//!
//! An upstream outside those rules reads as an unknown event, as on the
//! resource path, so its existence does not leak.
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use labby_auth::auth_context::AuthContext;
use rmcp::{
    RoleServer,
    model::{
        CustomNotification, CustomRequest, CustomResult, ErrorCode, ErrorData, GetMeta as _,
        RequestMetaObject, ServerNotification,
    },
    service::RequestContext,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::config::UpstreamConfig;
use crate::dispatch::agent_events::{
    EventAuthorizer, EventError, check_proxied_callback, recheck_authority, require_current,
};
use crate::dispatch::codemode_notices::NoticeError;
use crate::dispatch::oauth_subject::oauth_upstream_subject_for_request;
use crate::dispatch::upstream::pool::{UpstreamEventError, UpstreamPool};

use super::super::{context, server::LabMcpServer};
use super::{check_name_header, event_error};

/// How often a proxied stream rechecks the caller's authority, matching the
/// local stream's default heartbeat.
pub(super) const AUTHORITY_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

const SUBSCRIPTION_ID_META: &str = "io.modelcontextprotocol/subscriptionId";

/// `(upstream, upstream's own name)` for a proxied event name.
pub(super) fn split_name(name: &str) -> Option<(&str, &str)> {
    let (upstream, event) = name.split_once('/')?;
    (!upstream.is_empty() && !event.is_empty()).then_some((upstream, event))
}

/// The proxied `params.name`, or `None` when the request is for Labby's own
/// event (or has no usable name, which the local handler rejects).
pub(super) fn proxied_name(params: Option<&Value>) -> Option<String> {
    let name = params?.get("name")?.as_str()?;
    split_name(name).map(|_| name.to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    /// `events/list`, `events/poll`, `events/stream`.
    Read,
    /// `events/subscribe`, `events/unsubscribe`.
    Subscribe,
}

fn admin(auth: Option<&AuthContext>) -> bool {
    auth.is_none_or(|auth| auth.scopes.iter().any(|scope| scope == "lab:admin"))
}

fn allowed(config: &UpstreamConfig, auth: Option<&AuthContext>, access: Access) -> bool {
    match (config.oauth.is_some(), access) {
        (_, Access::Read) => context::code_mode_read_scope_allowed(auth),
        (true, Access::Subscribe) => context::tool_execute_scope_allowed(auth),
        (false, Access::Subscribe) => admin(auth),
    }
}

/// Whether a caller on this route may reach `config` for `access`.
pub(super) async fn upstream_visible(
    route_scope: &crate::mcp::route_scope::McpRouteScope,
    access_runtime: &crate::access::AccessRuntime,
    config: &UpstreamConfig,
    auth: Option<&AuthContext>,
    access: Access,
) -> bool {
    config.enabled
        && route_scope.allows_upstream(&config.name)
        && allowed(config, auth, access)
        && context::team_credential_valid(route_scope, access_runtime, &config.name).await
}

impl LabMcpServer {
    async fn event_pool(&self) -> Result<Arc<UpstreamPool>, ErrorData> {
        self.current_upstream_pool()
            .await
            .ok_or_else(|| event_error(EventError::UnknownEvent))
    }

    pub(super) fn event_subject<'a>(
        &self,
        context: &'a RequestContext<RoleServer>,
    ) -> Option<std::borrow::Cow<'a, str>> {
        let auth = context::auth_context_from_extensions(&context.extensions);
        self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth,
            self.request_subject(context),
        ))
    }

    /// Whether this route and caller may reach `config` for `access`.
    async fn event_upstream_visible(
        &self,
        config: &UpstreamConfig,
        auth: Option<&AuthContext>,
        access: Access,
    ) -> bool {
        upstream_visible(
            &self.route_scope,
            &self.access_runtime,
            config,
            auth,
            access,
        )
        .await
    }

    /// Every visible upstream's events, named `{upstream}/{name}`. Webhook
    /// delivery is dropped from upstreams where this caller may not subscribe,
    /// and from every upstream when this daemon has webhooks turned off.
    pub(super) async fn list_proxied_events(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Vec<Value> {
        let (Some(manager), Some(pool)) =
            (&self.gateway_manager, self.current_upstream_pool().await)
        else {
            return Vec::new();
        };
        let auth = context::auth_context_from_extensions(&context.extensions);
        let mut configs = Vec::new();
        for config in manager.upstream_configs().await {
            if self
                .event_upstream_visible(&config, auth, Access::Read)
                .await
            {
                configs.push(config);
            }
        }
        let webhooks = self.event_webhooks_enabled();
        let can_subscribe: std::collections::HashSet<String> = configs
            .iter()
            .filter(|config| webhooks && allowed(config, auth, Access::Subscribe))
            .map(|config| config.name.clone())
            .collect();
        let subject = self.event_subject(context);
        pool.list_upstream_events(configs, subject.as_deref())
            .await
            .into_iter()
            .flat_map(|listed| {
                let webhook = can_subscribe.contains(&listed.upstream);
                let upstream = listed.upstream;
                listed.events.into_iter().map(move |mut event| {
                    prefix_name(&mut event, &upstream);
                    if !webhook
                        && let Some(modes) = event.get_mut("delivery").and_then(Value::as_array_mut)
                    {
                        modes.retain(|mode| mode.as_str() != Some("webhook"));
                    }
                    event
                })
            })
            .collect()
    }

    /// The events of UPSTREAM alone, named as [`Self::list_proxied_events`]
    /// names them, or why they could not be listed. One that has no events
    /// lists none.
    pub(super) async fn named_proxied_events(
        &self,
        upstream: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<Value>, ErrorData> {
        let (config, subject) = self.event_route(upstream, Access::Read, context).await?;
        let pool = self.event_pool().await?;
        let mut events = match pool
            .named_upstream_events(&config, subject.as_deref())
            .await
        {
            Err(UpstreamEventError::Unavailable) => Vec::new(),
            listed => listed.map_err(upstream_error)?,
        };
        for event in &mut events {
            prefix_name(event, &config.name);
        }
        Ok(events)
    }

    /// The upstream that CONTEXT may reach for ACCESS, and the subject it is
    /// reached as. One outside the caller's rules reads as an unknown event.
    async fn event_route<'a>(
        &self,
        upstream: &str,
        access: Access,
        context: &'a RequestContext<RoleServer>,
    ) -> Result<(UpstreamConfig, Option<std::borrow::Cow<'a, str>>), ErrorData> {
        let auth = context::auth_context_from_extensions(&context.extensions);
        let config = match &self.gateway_manager {
            Some(manager) => manager.upstream_config(upstream).await,
            None => None,
        };
        let Some(config) = config else {
            return Err(event_error(EventError::UnknownEvent));
        };
        if !self.event_upstream_visible(&config, auth, access).await {
            return Err(event_error(EventError::UnknownEvent));
        }
        let subject = self.event_subject(context);
        if config.oauth.is_some() && subject.is_none() {
            return Err(event_error(EventError::UnknownEvent));
        }
        Ok((config, subject))
    }

    /// Forward `events/poll`, `events/stream`, `events/subscribe` or
    /// `events/unsubscribe` for a `{upstream}/{name}` event.
    pub(super) async fn proxied_event_request(
        &self,
        request: CustomRequest,
        name: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        check_name_header(context, name)?;
        let (upstream, event) = split_name(name).ok_or_else(|| event_error(EventError::Invalid))?;
        let access = match request.method.as_str() {
            "events/poll" | "events/stream" => Access::Read,
            "events/subscribe" | "events/unsubscribe" => Access::Subscribe,
            _ => return Err(event_error(EventError::Invalid)),
        };
        if access == Access::Subscribe && !self.event_webhooks_enabled() {
            return Err(event_error(EventError::Unsupported("webhook")));
        }
        let (config, subject) = self.event_route(upstream, access, context).await?;
        let capabilities = context::forwardable_client_capabilities(Some(request.get_meta()));
        let mut params = request.params.unwrap_or_else(|| json!({}));
        params["name"] = Value::String(event.to_owned());
        if request.method == "events/subscribe"
            && let Some(url) = params.pointer("/delivery/url").and_then(Value::as_str)
        {
            check_proxied_callback(url).map_err(event_error)?;
        }
        let pool = self.event_pool().await?;
        let method: &'static str = match request.method.as_str() {
            "events/poll" => "events/poll",
            "events/subscribe" => "events/subscribe",
            "events/unsubscribe" => "events/unsubscribe",
            _ => {
                return self
                    .proxied_event_stream(
                        &pool,
                        &config,
                        subject.as_deref(),
                        params,
                        capabilities,
                        context,
                    )
                    .await;
            }
        };
        let mut value = pool
            .upstream_event_call(
                &config,
                subject.as_deref(),
                method,
                params,
                None,
                Some(&context.ct),
            )
            .await
            .map_err(upstream_error)?;
        prefix_name(&mut value, &config.name);
        if let Some(events) = value.get_mut("events").and_then(Value::as_array_mut) {
            for event in events {
                prefix_name(event, &config.name);
            }
        }
        Ok(CustomResult::new(value))
    }

    /// Run one upstream `events/stream` with FORWARD as its receiver, until it
    /// ends, CANCEL fires, or the caller's authority lapses. The second part
    /// of the answer is that lapse.
    #[allow(clippy::too_many_arguments)]
    async fn relay_event_stream<F, Fut>(
        &self,
        pool: &UpstreamPool,
        config: &UpstreamConfig,
        subject: Option<&str>,
        params: Value,
        capabilities: rmcp::model::ClientCapabilities,
        context: &RequestContext<RoleServer>,
        cancel: CancellationToken,
        forward: F,
    ) -> Result<
        (
            Result<Option<Value>, UpstreamEventError>,
            Option<NoticeError>,
        ),
        ErrorData,
    >
    where
        F: FnMut(CustomNotification) -> Fut,
        Fut: Future<Output = bool>,
    {
        // A pooled connection's handler drops notifications, so only a
        // dedicated relay connection can carry a stream.
        if !context::upstream_uses_capability_relay(config) {
            return Err(event_error(EventError::Unsupported("push")));
        }
        // The upstream stream runs on shared credentials, so the caller's own
        // authority is rechecked for its whole life, as local streams do on
        // each heartbeat; losing it cancels the upstream stream.
        let identity = context::verified_identity_from_extensions(&context.extensions)
            .ok_or_else(|| event_error(NoticeError::Identity.into()))?;
        let authority: Arc<dyn EventAuthorizer> = Arc::new(
            self.event_authority(identity, context)
                .ok_or_else(|| event_error(NoticeError::Identity.into()))?,
        );
        require_current(authority.as_ref())
            .await
            .map_err(|error| event_error(error.into()))?;
        let lapsed: Arc<std::sync::Mutex<Option<NoticeError>>> = Arc::default();
        let watch = {
            let authority = Arc::clone(&authority);
            let stream_cancel = cancel.clone();
            let lapsed = Arc::clone(&lapsed);
            async move {
                let mut misses = 0;
                loop {
                    tokio::time::sleep(AUTHORITY_RECHECK).await;
                    if let Some(error) = recheck_authority(authority.as_ref(), &mut misses).await {
                        *lapsed
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
                        stream_cancel.cancel();
                        std::future::pending::<()>().await;
                    }
                }
            }
        };
        let stream = pool.stream_upstream_events(
            config,
            subject,
            context.peer.clone(),
            self.relay_session_id,
            capabilities,
            params,
            RequestMetaObject::default(),
            forward,
            cancel,
        );
        // The watch only cancels the stream; the stream itself always ends
        // the select, after telling the upstream to stop.
        let outcome = tokio::select! {
            outcome = stream => outcome,
            () = watch => unreachable!("the authority watch never completes"),
        };
        let lapsed = lapsed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        Ok((outcome, lapsed))
    }

    async fn proxied_event_stream(
        &self,
        pool: &UpstreamPool,
        config: &UpstreamConfig,
        subject: Option<&str>,
        params: Value,
        capabilities: rmcp::model::ClientCapabilities,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let opened = Arc::new(AtomicBool::new(false));
        let forward = {
            let peer = context.peer.clone();
            let subscription = context.id.clone();
            let upstream = config.name.clone();
            let opened = Arc::clone(&opened);
            move |mut notification: CustomNotification| {
                let peer = peer.clone();
                let opened = Arc::clone(&opened);
                notification
                    .get_meta_mut()
                    .set_subscription_id(subscription.clone());
                if let Some(params) = notification.params.as_mut() {
                    prefix_name(params, &upstream);
                }
                if notification.method == "notifications/events/active" {
                    opened.store(true, Ordering::Release);
                }
                async move {
                    peer.send_notification(ServerNotification::CustomNotification(notification))
                        .await
                        .is_ok()
                }
            }
        };
        let (outcome, lapsed) = self
            .relay_event_stream(
                pool,
                config,
                subject,
                params,
                capabilities,
                context,
                context.ct.child_token(),
                forward,
            )
            .await?;
        if let Some(error) = lapsed {
            let mut notification = CustomNotification::new(
                "notifications/events/terminated",
                Some(json!({"error": EventError::from(error).wire().to_json()})),
            );
            notification
                .get_meta_mut()
                .set_subscription_id(context.id.clone());
            drop(
                context
                    .peer
                    .send_notification(ServerNotification::CustomNotification(notification))
                    .await,
            );
            return Ok(CustomResult::new(json!({
                "resultType": "complete",
                "_meta": { (SUBSCRIPTION_ID_META): context.id },
            })));
        }
        let complete = |mut value: Value| {
            if !value.is_object() {
                value = json!({});
            }
            value["resultType"] = json!("complete");
            value["_meta"] = json!({ (SUBSCRIPTION_ID_META): context.id });
            CustomResult::new(value)
        };
        match outcome {
            Ok(result) => Ok(complete(result.unwrap_or(Value::Null))),
            // Once the stream is open it must end with `terminated`, not a
            // JSON-RPC error; before that the error is the answer.
            Err(error @ (UpstreamEventError::Lagged | UpstreamEventError::Transport))
                if opened.load(Ordering::Acquire) =>
            {
                let reason = match error {
                    UpstreamEventError::Lagged => "upstream_relay_lagged",
                    _ => "upstream_unavailable",
                };
                let mut notification = CustomNotification::new(
                    "notifications/events/terminated",
                    Some(json!({
                        "error": {
                            "code": ErrorCode::INTERNAL_ERROR.0,
                            "message": "upstream event stream ended; resume from the last cursor",
                            "data": {"kind": "unavailable", "reason": reason},
                        }
                    })),
                );
                notification
                    .get_meta_mut()
                    .set_subscription_id(context.id.clone());
                drop(
                    context
                        .peer
                        .send_notification(ServerNotification::CustomNotification(notification))
                        .await,
                );
                Ok(complete(Value::Null))
            }
            Err(error) => Err(upstream_error(error)),
        }
    }

    /// Hand every notification of the upstream event NAME's stream to FORWARD,
    /// for a receiver inside Labby instead of the caller's own stream.
    pub(super) async fn receive_proxied_events<F, Fut>(
        &self,
        name: &str,
        mut params: Value,
        context: &RequestContext<RoleServer>,
        cancel: CancellationToken,
        mut forward: F,
    ) -> Result<(), ErrorData>
    where
        F: FnMut(CustomNotification) -> Fut,
        Fut: Future<Output = bool>,
    {
        let (upstream, event) = split_name(name).ok_or_else(|| event_error(EventError::Invalid))?;
        let (config, subject) = self.event_route(upstream, Access::Read, context).await?;
        params["name"] = Value::String(event.to_owned());
        let pool = self.event_pool().await?;
        let prefix = config.name.clone();
        let (outcome, lapsed) = self
            .relay_event_stream(
                &pool,
                &config,
                subject.as_deref(),
                params,
                context::forwardable_client_capabilities(Some(&context.meta)),
                context,
                cancel,
                move |mut notification: CustomNotification| {
                    if let Some(params) = notification.params.as_mut() {
                        prefix_name(params, &prefix);
                    }
                    forward(notification)
                },
            )
            .await?;
        if let Some(error) = lapsed {
            return Err(event_error(error.into()));
        }
        outcome.map(drop).map_err(upstream_error)
    }
}

/// Rename an upstream event or event-bearing object to `{upstream}/{name}`.
fn prefix_name(value: &mut Value, upstream: &str) {
    if let Some(name) = value.get_mut("name")
        && let Some(own) = name.as_str()
    {
        *name = Value::String(format!("{upstream}/{own}"));
    }
}

fn upstream_error(error: UpstreamEventError) -> ErrorData {
    let unavailable = |reason: &str| {
        ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "upstream events are unavailable; retry later",
            Some(json!({"kind": "unavailable", "reason": reason})),
        )
    };
    match error {
        UpstreamEventError::Upstream(error) => error,
        UpstreamEventError::Unavailable => event_error(EventError::UnknownEvent),
        UpstreamEventError::RateLimited { message } => ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            message,
            Some(json!({"kind": "rate_limited"})),
        ),
        UpstreamEventError::Busy => unavailable("busy"),
        UpstreamEventError::Timeout => unavailable("timeout"),
        UpstreamEventError::Lagged => unavailable("upstream_relay_lagged"),
        UpstreamEventError::ClientGone => unavailable("client_gone"),
        UpstreamEventError::Transport => unavailable("upstream_unavailable"),
        UpstreamEventError::Cancelled => unavailable("cancelled"),
        UpstreamEventError::ListTooLarge => unavailable("list_too_large"),
        UpstreamEventError::ResponseTooLarge => unavailable("response_too_large"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_on_the_first_slash_only() {
        assert_eq!(
            split_name("ci/build.finished"),
            Some(("ci", "build.finished"))
        );
        assert_eq!(split_name("ci/a/b"), Some(("ci", "a/b")));
        assert_eq!(split_name("labby.notification.created"), None);
        assert_eq!(split_name("/x"), None);
        assert_eq!(split_name("ci/"), None);
    }

    #[test]
    fn proxied_name_ignores_labbys_own_event() {
        assert_eq!(
            proxied_name(Some(&json!({"name": "ci/build.finished"}))).as_deref(),
            Some("ci/build.finished")
        );
        assert_eq!(
            proxied_name(Some(&json!({"name": "labby.notification.created"}))),
            None
        );
        assert_eq!(proxied_name(Some(&json!({"name": 3}))), None);
        assert_eq!(proxied_name(None), None);
    }

    #[test]
    fn prefixing_touches_only_a_string_name() {
        let mut event = json!({"name": "build.finished", "data": {"name": "inner"}});
        prefix_name(&mut event, "ci");
        assert_eq!(event["name"], "ci/build.finished");
        assert_eq!(event["data"]["name"], "inner");
        let mut nameless = json!({"cursor": "c"});
        prefix_name(&mut nameless, "ci");
        assert_eq!(nameless, json!({"cursor": "c"}));
    }

    #[test]
    fn shared_credential_events_are_readable_with_read_scope_and_admin_for_webhooks() {
        let shared: UpstreamConfig =
            serde_json::from_value(json!({"name": "ci", "url": "https://ci.example/mcp"}))
                .expect("shared-credential upstream config");
        assert!(shared.oauth.is_none());
        let caller = |scope: &str| AuthContext {
            sub: "caller".to_owned(),
            actor_key: None,
            scopes: vec![scope.to_owned()],
            issuer: "local".to_owned(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let reader = caller("lab:read");
        let operator = caller("lab");
        let admin_caller = caller("lab:admin");
        assert!(allowed(&shared, Some(&reader), Access::Read));
        assert!(allowed(&shared, Some(&operator), Access::Read));
        assert!(!allowed(&shared, Some(&reader), Access::Subscribe));
        assert!(!allowed(&shared, Some(&operator), Access::Subscribe));
        assert!(allowed(&shared, Some(&admin_caller), Access::Subscribe));
        assert!(!allowed(&shared, Some(&caller("other")), Access::Read));
    }

    #[test]
    fn upstream_errors_pass_through_and_unavailable_reads_as_unknown() {
        let passed = upstream_error(UpstreamEventError::Upstream(ErrorData::new(
            ErrorCode(-32025),
            "exhausted",
            None,
        )));
        assert_eq!(passed.code, ErrorCode(-32025));
        let hidden = upstream_error(UpstreamEventError::Unavailable);
        assert_eq!(hidden.code, ErrorCode(-32023));
        assert_eq!(hidden.data, Some(json!({"kind": "event"})));
        let held = upstream_error(UpstreamEventError::RateLimited {
            message: "tracker is rate limiting this gateway (HTTP 429 Too Many Requests); retry after 40 s".to_owned(),
        });
        assert_eq!(held.code, ErrorCode(-32603));
        assert_eq!(held.data, Some(json!({"kind": "rate_limited"})));
        assert!(held.message.contains("retry after 40 s"), "{held:?}");
    }
}
