//! The gateway manager's side: which interceptors cover a call, where they
//! live, and the two calls each path makes around its work.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared, join_all};
use labby_runtime::agent_error::sanitize_error_text;
use labby_runtime::mcp_extensions::McpExtension;
use labby_runtime::mcp_extensions::interceptors::{
    DEFAULT_INTERCEPTOR_TIMEOUT_MS, InterceptorPhase, InterceptorUse, LABBY_TARGET,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, CustomRequest, GetMeta as _,
    JsonObject, RequestMetaObject,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::policy::{ActiveInterceptor, ListedInterceptor, covers_target};
use super::run::{
    CallPlan, Direction, InterceptorLink, InterceptorRefusal, RecorderSlots, Recordings,
    RefusalCause,
};
use super::status::{InterceptorStatus, InterceptorTally, InterceptorsStatus};
use super::wire::{
    EVENT_PROMPTS_GET, EVENT_RESOURCES_READ, EVENT_TOOLS_CALL, INTERCEPTED_SERVER_META_KEY,
    InterceptorDescriptor, InvokeContext, METHOD_INVOKE, METHOD_LIST, Principal, SUPPORTED_EVENTS,
};
use crate::gateway::manager::GatewayManager;
use crate::upstream::pool::CapabilityCallError;

/// How long a server's list of interceptors is believed.
const LIST_FRESH: Duration = Duration::from_secs(60);
/// How long after it was read an older list may still serve while a newer one is
/// fetched. Past that a call waits: the server may have been replaced.
const LIST_USABLE: Duration = Duration::from_mins(5);
/// How long a failure to list them is believed.
const LIST_RETRY: Duration = Duration::from_secs(5);
/// Longest wait for that list, connecting included.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// Most pages, interceptors and bytes of it that are read.
const MAX_LIST_PAGES: usize = 20;
const MAX_LISTED: usize = 1000;
const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;

/// Where the intercepted call goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterceptTarget<'a> {
    Server(&'a str),
    /// Labby answers it itself.
    Labby,
    /// A server that is only found while the call runs. Every listed
    /// interceptor covers it.
    Unknown,
}

impl<'a> InterceptTarget<'a> {
    /// The target of a call Labby sends to UPSTREAM. Labby's own services are
    /// also reachable as an in-process server; they stay Labby's.
    #[must_use]
    pub fn upstream(upstream: &'a str) -> Self {
        if upstream.starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX) {
            Self::Labby
        } else {
            Self::Server(upstream)
        }
    }

    /// [`Self::upstream`] for a tool. One that is LINKED sits on a server behind
    /// the linked Labby UPSTREAM, so the settings may know it by another name.
    #[must_use]
    pub fn tool(upstream: &'a str, linked: bool) -> Self {
        if linked {
            Self::Unknown
        } else {
            Self::upstream(upstream)
        }
    }

    fn name(&self) -> Option<&str> {
        match self {
            Self::Server(name) => Some(name),
            Self::Labby => Some(LABBY_TARGET),
            Self::Unknown => None,
        }
    }

    fn direction(&self, phase: InterceptorPhase) -> Direction {
        // A request to Labby comes in and its answer goes out; for a connected
        // server it is the other way round.
        if matches!(self, Self::Labby) == (phase == InterceptorPhase::Request) {
            Direction::Receiving
        } else {
            Direction::Sending
        }
    }
}

type Listing = Result<Arc<BTreeMap<String, Value>>, String>;

/// One server's interceptors as last listed, and the request for a newer list.
#[derive(Default)]
struct CachedListing {
    /// Of the server's configuration when it was asked.
    fingerprint: String,
    until: Option<Instant>,
    read_at: Option<Instant>,
    listing: Option<Listing>,
    flight: Option<Shared<BoxFuture<'static, Listing>>>,
}

/// What the manager keeps between calls.
#[derive(Default)]
pub struct InterceptorRuntime {
    tally: Arc<InterceptorTally>,
    slots: Arc<RecorderSlots>,
    lists: Mutex<HashMap<String, CachedListing>>,
}

/// A call whose request went through its interceptors.
#[must_use]
pub struct InterceptedCall {
    plan: CallPlan,
    response_direction: Direction,
    recordings: Recordings,
}

impl InterceptedCall {
    /// Tell the request's recorders, right before the work starts. Labby's own
    /// tools still check then whether the caller may use them, so recorders also
    /// see attempts.
    pub fn commit(&mut self) {
        std::mem::take(&mut self.recordings).send();
    }

    /// The MCP method of the call.
    #[must_use]
    pub fn event(&self) -> &'static str {
        self.plan.event
    }

    /// Whether the answer has to go through [`Self::respond`].
    #[must_use]
    pub fn wants_response(&self) -> bool {
        self.plan.covers(InterceptorPhase::Response)
    }

    /// Run the answer through its interceptors.
    ///
    /// # Errors
    /// The answer must not reach the caller.
    pub async fn respond<T>(&self, result: T) -> Result<T, InterceptorRefusal>
    where
        T: Serialize + DeserializeOwned,
    {
        self.respond_within(result, usize::MAX).await
    }

    /// [`Self::respond`] for an answer that may hold MAX_BYTES as JSON. One that
    /// was longer before may stay so, but a change cannot make it longer.
    ///
    /// # Errors
    /// The answer must not reach the caller.
    pub async fn respond_within<T>(
        &self,
        result: T,
        max_bytes: usize,
    ) -> Result<T, InterceptorRefusal>
    where
        T: Serialize + DeserializeOwned,
    {
        if !self.wants_response() {
            return Ok(result);
        }
        let payload = serde_json::to_value(&result)
            .map_err(|error| self.withheld(format!("its result cannot be read: {error}")))?;
        let run = self
            .plan
            .run(InterceptorPhase::Response, self.response_direction, payload);
        let outcome = Box::pin(run).await?;
        let result = if outcome.changed {
            let changed = serde_json::from_value(outcome.payload)
                .map_err(|_| self.withheld("the changed result is not valid".to_owned()))?;
            let size = json_size(&changed);
            if size > max_bytes && size > json_size(&result) {
                return Err(self.withheld(format!(
                    "the changed result is larger than the {max_bytes} bytes this call may return"
                )));
            }
            changed
        } else {
            result
        };
        outcome.recordings.send();
        Ok(result)
    }

    /// [`Self::respond`] for a bare VALUE, which interceptors see as the
    /// structured content of a tool result.
    ///
    /// # Errors
    /// The answer must not reach the caller.
    pub async fn respond_value(&self, value: Value) -> Result<Value, InterceptorRefusal> {
        if !self.wants_response() {
            return Ok(value);
        }
        let sent = CallToolResult::structured(value);
        let result = self.respond(sent.clone()).await?;
        // The caller gets the structured form. A redaction of the text alone
        // would be lost on it.
        if result.content != sent.content && result.structured_content == sent.structured_content {
            return Err(
                self.withheld("the change left the structured content as it was".to_owned())
            );
        }
        result
            .structured_content
            .ok_or_else(|| self.withheld("the changed result has no structured content".to_owned()))
    }

    /// The refusal for a call that INTERCEPTOR changed into one Labby cannot make.
    #[must_use]
    pub fn refused(&self, interceptor: &str, reason: &str) -> InterceptorRefusal {
        InterceptorRefusal {
            event: self.plan.event,
            phase: InterceptorPhase::Request,
            cause: RefusalCause::Failed {
                interceptor: interceptor.to_owned(),
                reason: reason.to_owned(),
                kind: None,
                timed_out: false,
            },
        }
    }

    /// The refusal for an answer that could not be put before its
    /// interceptors.
    #[must_use]
    pub fn withheld(&self, reason: String) -> InterceptorRefusal {
        InterceptorRefusal {
            event: self.plan.event,
            phase: InterceptorPhase::Response,
            cause: RefusalCause::Failed {
                interceptor: "for its response".to_owned(),
                reason,
                kind: None,
                timed_out: false,
            },
        }
    }
}

impl GatewayManager {
    /// Run a `tools/call` through its interceptors, changing PARAMS in place.
    /// `None` when no interceptor covers it.
    ///
    /// # Errors
    /// The call must not be made.
    pub async fn intercept_tool_call(
        &self,
        target: InterceptTarget<'_>,
        params: &mut CallToolRequestParams,
    ) -> Result<Option<InterceptedCall>, InterceptorRefusal> {
        let Some((call, payload)) = self
            .intercept(
                target,
                EVENT_TOOLS_CALL,
                trace_id(params.meta.as_ref()),
                || request_payload(&params.name, params.arguments.as_ref()),
            )
            .await?
        else {
            return Ok(None);
        };
        if let Some(payload) = payload {
            params.arguments = changed_arguments(payload);
        }
        Ok(Some(call))
    }

    /// Run the fetch of prompt NAME, as Labby's callers name it, through its
    /// interceptors, changing ARGUMENTS in place. They see a connected
    /// server's prompt by its own name.
    ///
    /// # Errors
    /// The prompt must not be fetched.
    pub async fn intercept_prompt(
        &self,
        name: &str,
        arguments: &mut Option<JsonObject>,
        meta: Option<&RequestMetaObject>,
    ) -> Result<Option<InterceptedCall>, InterceptorRefusal> {
        if !self.interceptors_active().await {
            return Ok(None);
        }
        let split = match name.strip_prefix("prompt::") {
            Some(rest) => rest.split_once("::"),
            None => name.split_once('/'),
        };
        let (target, name) = self.locate(split, name, InterceptTarget::Labby).await;
        let Some((call, payload)) = self
            .intercept(target, EVENT_PROMPTS_GET, trace_id(meta), || {
                request_payload(name, arguments.as_ref())
            })
            .await?
        else {
            return Ok(None);
        };
        if let Some(payload) = payload {
            *arguments = changed_arguments(payload);
        }
        Ok(Some(call))
    }

    /// Run the read of URI, as Labby's callers know it, through its
    /// interceptors. They see a connected server's resource by its own URI.
    ///
    /// # Errors
    /// The resource must not be read.
    pub async fn intercept_resource(
        &self,
        uri: &str,
        meta: Option<&RequestMetaObject>,
    ) -> Result<Option<InterceptedCall>, InterceptorRefusal> {
        if !self.interceptors_active().await {
            return Ok(None);
        }
        let split = uri
            .strip_prefix("lab://upstream/")
            .and_then(|rest| rest.split_once('/'));
        // Who serves another `ui://` or `skill://` is only found while reading.
        let own = uri.starts_with("lab://")
            || uri.starts_with("stash://")
            || crate::upstream::pool::is_reserved_labby_ui_uri(uri);
        let (target, uri) = self
            .locate(
                split,
                uri,
                if own {
                    InterceptTarget::Labby
                } else {
                    InterceptTarget::Unknown
                },
            )
            .await;
        Ok(self
            .intercept(
                target,
                EVENT_RESOURCES_READ,
                trace_id(meta),
                || json!({ "uri": uri }),
            )
            .await?
            .map(|(call, _)| call))
    }

    /// Run a write or delete of the resource in PARAMS through its
    /// interceptors, changing PARAMS in place. MCP's interceptors have no event
    /// for either, so they see a `tools/call` that is named like METHOD.
    ///
    /// # Errors
    /// The resource must not be changed.
    pub async fn intercept_resource_change(
        &self,
        method: &str,
        params: &mut Value,
        meta: Option<&RequestMetaObject>,
    ) -> Result<Option<InterceptedCall>, InterceptorRefusal> {
        if !self.interceptors_active().await {
            return Ok(None);
        }
        let Some(uri) = params.get("uri").and_then(Value::as_str).map(str::to_owned) else {
            return Ok(None);
        };
        let split = uri
            .strip_prefix("lab://upstream/")
            .and_then(|rest| rest.split_once('/'));
        let (target, own) = self.locate(split, &uri, InterceptTarget::Labby).await;
        let mut arguments = params.as_object().cloned().unwrap_or_default();
        let request_meta = arguments.remove("_meta");
        arguments.insert("uri".to_owned(), own.into());
        let Some((call, changed)) = self
            .intercept(target, EVENT_TOOLS_CALL, trace_id(meta), || {
                request_payload(method, Some(&arguments))
            })
            .await?
        else {
            return Ok(None);
        };
        if let Some(changed) = changed {
            let mut changed = changed_arguments(changed).unwrap_or_default();
            if changed.get("uri").and_then(Value::as_str) != Some(own) {
                return Err(call.refused("that changed the call", "it may not change `uri`"));
            }
            changed.insert("uri".to_owned(), uri.clone().into());
            if let Some(meta) = request_meta {
                changed.insert("_meta".to_owned(), meta);
            }
            *params = Value::Object(changed);
        }
        Ok(Some(call))
    }

    /// The target of `<server>/<own name>`, and that own name. A prefix that is
    /// no connected server's may be one behind a linked Labby.
    async fn locate<'a>(
        &self,
        split: Option<(&'a str, &'a str)>,
        whole: &'a str,
        unprefixed: InterceptTarget<'a>,
    ) -> (InterceptTarget<'a>, &'a str) {
        match split {
            Some((server, own)) if self.upstream_config(server).await.is_some() => {
                (InterceptTarget::Server(server), own)
            }
            Some(_) => (InterceptTarget::Unknown, whole),
            None => (unprefixed, whole),
        }
    }

    /// Whether any interceptor can run at all.
    pub async fn interceptors_active(&self) -> bool {
        self.config.read().await.interceptors.is_active()
    }

    /// The payload comes back only when it changed. Boxed, because calls nest:
    /// a run in a snippet that calls Labby passes here three times.
    fn intercept<'a>(
        &'a self,
        target: InterceptTarget<'a>,
        event: &'static str,
        trace_id: Option<String>,
        payload: impl FnOnce() -> Value + Send + 'a,
    ) -> BoxFuture<'a, Result<Option<(InterceptedCall, Option<Value>)>, InterceptorRefusal>> {
        async move {
            let config = {
                let config = self.config.read().await;
                if !config.interceptors.is_active() {
                    return Ok(None);
                }
                config.interceptors.clone()
            };
            let entries: Vec<&InterceptorUse> = config
                .entries
                .iter()
                .filter(|entry| covers_target(entry, target.name()))
                .collect();
            let deadline = Instant::now() + config.total_timeout();
            let mut interceptors = self.resolve_interceptors(&entries, deadline).await;
            interceptors.retain(|one| {
                one.applies(event, InterceptorPhase::Request)
                    || one.applies(event, InterceptorPhase::Response)
            });
            if interceptors.is_empty() {
                return Ok(None);
            }
            let plan = CallPlan {
                event,
                target: target.name().map(str::to_owned),
                interceptors,
                context: call_context(trace_id),
                total_timeout: config.total_timeout(),
                link: Arc::new(ManagerLink(self.clone())),
                tally: Arc::clone(&self.interceptors.tally),
                slots: Arc::clone(&self.interceptors.slots),
            };
            let outcome = plan
                .run_until(
                    InterceptorPhase::Request,
                    target.direction(InterceptorPhase::Request),
                    payload(),
                    deadline,
                )
                .await?;
            Ok(Some((
                InterceptedCall {
                    plan,
                    response_direction: target.direction(InterceptorPhase::Response),
                    recordings: outcome.recordings,
                },
                outcome.changed.then_some(outcome.payload),
            )))
        }
        .boxed()
    }

    /// Look every entry up, each within its own timeout and DEADLINE.
    async fn resolve_interceptors(
        &self,
        entries: &[&InterceptorUse],
        deadline: Instant,
    ) -> Vec<ListedInterceptor> {
        join_all(entries.iter().map(|entry| async move {
            let own = entry.timeout_ms.unwrap_or(DEFAULT_INTERCEPTOR_TIMEOUT_MS);
            let until = deadline.min(Instant::now() + Duration::from_millis(own));
            match self.find_interceptor(entry, until).await {
                Ok(active) => ListedInterceptor::Active(Box::new(active)),
                Err(reason) => ListedInterceptor::Unusable {
                    entry: Box::new((*entry).clone()),
                    reason,
                },
            }
        }))
        .await
    }

    async fn find_interceptor(
        &self,
        entry: &InterceptorUse,
        until: Instant,
    ) -> Result<ActiveInterceptor, String> {
        let declared = self
            .server_interceptor(&entry.server, &entry.name, until)
            .await?
            .ok_or_else(|| {
                format!(
                    "server `{}` offers no interceptor named `{}`",
                    entry.server, entry.name
                )
            })?;
        let descriptor: InterceptorDescriptor = serde_json::from_value(declared)
            .map_err(|error| format!("its description is not valid: {error}"))?;
        ActiveInterceptor::resolve(entry, &descriptor)
    }

    /// The description of interceptor NAME on SERVER. A list older than
    /// [`LIST_FRESH`] is still used while a newer one is fetched, up to
    /// [`LIST_USABLE`]; after that the call waits, at most UNTIL. Calls that
    /// arrive together share one request, which none of them can cut short.
    ///
    /// A server that cannot be asked keeps its last known list, however old, so
    /// that its recorders do not start to stop calls. Its checks still do,
    /// because they cannot be reached either.
    async fn server_interceptor(
        &self,
        server: &str,
        name: &str,
        until: Instant,
    ) -> Result<Option<Value>, String> {
        let fingerprint = self
            .upstream_config(server)
            .await
            .map(|config| crate::gateway::code_mode::catalog_cache::fingerprint(&config))
            .unwrap_or_default();
        let (known, flight) = {
            let mut lists = self
                .interceptors
                .lists
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let cached = lists.entry(server.to_owned()).or_default();
            if cached.fingerprint != fingerprint {
                *cached = CachedListing {
                    fingerprint: fingerprint.clone(),
                    ..CachedListing::default()
                };
            }
            let now = Instant::now();
            if cached.until.is_none_or(|until| until <= now) && cached.flight.is_none() {
                cached.flight = Some(self.refresh_interceptors(server.to_owned(), fingerprint));
            }
            let usable = cached.read_at.is_some_and(|at| now < at + LIST_USABLE);
            (
                cached.listing.clone(),
                cached.flight.clone().filter(|_| !usable),
            )
        };
        let listing = match (known, flight) {
            (Some(known), None) => known,
            (known, Some(flight)) => match tokio::time::timeout_at(until, flight).await {
                Ok(Ok(listed)) => Ok(listed),
                Ok(Err(reason)) => known.and_then(Result::ok).ok_or(reason),
                Err(_) => known
                    .and_then(Result::ok)
                    .ok_or_else(|| "its server did not list its interceptors in time".to_owned()),
            },
            (None, None) => Err("its server was not asked for its interceptors".to_owned()),
        };
        listing.map(|listed| listed.get(name).cloned())
    }

    /// Ask SERVER for its interceptors in a task of its own and keep the
    /// answer, unless the server's configuration changed since. A failure leaves
    /// the last known list in place.
    fn refresh_interceptors(
        &self,
        server: String,
        fingerprint: String,
    ) -> Shared<BoxFuture<'static, Listing>> {
        let manager = self.clone();
        let task = tokio::spawn(async move {
            let list = tokio::time::timeout(LIST_TIMEOUT, manager.list_interceptors(&server));
            // Nothing may leave the flight behind: no later list would start.
            let listed = match std::panic::AssertUnwindSafe(list).catch_unwind().await {
                Ok(Ok(listed)) => listed,
                Ok(Err(_)) => Err("its server did not list its interceptors in time".to_owned()),
                Err(_) => Err("asking its server for its interceptors failed".to_owned()),
            };
            let mut lists = manager
                .interceptors
                .lists
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let cached = lists.entry(server.clone()).or_default();
            if cached.fingerprint != fingerprint {
                return listed;
            }
            let now = Instant::now();
            cached.flight = None;
            match (&listed, &cached.listing) {
                (Ok(_), _) => {
                    cached.until = Some(now + LIST_FRESH);
                    cached.read_at = Some(now);
                    cached.listing = Some(listed.clone());
                }
                (Err(reason), Some(Ok(_))) => {
                    cached.until = Some(now + LIST_RETRY);
                    tracing::warn!(
                        surface = "dispatch",
                        service = "interceptors",
                        action = "interceptor.list",
                        interceptor_server = server,
                        reason = %reason,
                        "could not refresh a server's interceptors; the last known ones stand"
                    );
                }
                (Err(_), _) => {
                    cached.until = Some(now + LIST_RETRY);
                    cached.listing = Some(listed.clone());
                }
            }
            listed
        });
        async move {
            task.await
                .unwrap_or_else(|_| Err("asking its server for its interceptors failed".to_owned()))
        }
        .boxed()
        .shared()
    }

    async fn list_interceptors(&self, server: &str) -> Listing {
        let mut found = BTreeMap::new();
        let mut cursor: Option<String> = None;
        let mut bytes = 0;
        for _ in 0..MAX_LIST_PAGES {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
            let page = self
                .interceptor_request(
                    server,
                    CustomRequest::new(METHOD_LIST, Some(params)),
                    LIST_TIMEOUT,
                )
                .await?;
            let listed = page
                .get("interceptors")
                .and_then(Value::as_array)
                .ok_or("its server's list of interceptors is not valid")?;
            bytes += json_size(listed);
            if bytes > MAX_LIST_BYTES || found.len() + listed.len() > MAX_LISTED {
                return Err(format!(
                    "its server lists more than {MAX_LISTED} interceptors or {MAX_LIST_BYTES} bytes of them"
                ));
            }
            for one in listed {
                if let Some(name) = one.get("name").and_then(Value::as_str) {
                    found.insert(name.to_owned(), one.clone());
                }
            }
            let next = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if next.is_none() {
                return Ok(Arc::new(found));
            }
            if next == cursor {
                break;
            }
            cursor = next;
        }
        Err("its server's list of interceptors does not end".to_owned())
    }

    /// Send one extension request on SERVER's shared connection, connecting
    /// first when there is none. The caller stops waiting after TIMEOUT.
    async fn interceptor_request(
        &self,
        server: &str,
        request: CustomRequest,
        timeout: Duration,
    ) -> Result<Value, String> {
        let config = self
            .upstream_config(server)
            .await
            .ok_or_else(|| format!("server `{server}` is not connected to Labby"))?;
        if !config.enabled {
            return Err(format!("server `{server}` is switched off"));
        }
        if config.oauth.is_some() {
            return Err(format!(
                "server `{server}` needs each person to sign in, which interceptors do not support"
            ));
        }
        for connected in [false, true] {
            if connected {
                self.ensure_upstream_call_ready(server, None, None)
                    .await
                    .map_err(|error| sanitize_error_text(error.user_message(), 512))?;
            }
            let Some(pool) = self.current_pool().await else {
                continue;
            };
            if let Some(answer) = pool
                .custom_request_pooled_within(
                    server,
                    request.clone(),
                    ClientCapabilities::default(),
                    &CancellationToken::new(),
                    // The caller's own timer comes first. It ends the request
                    // without counting against the server's tools.
                    timeout + Duration::from_secs(5),
                )
                .await
            {
                return answer
                    .map(|result| result.0)
                    .map_err(|error| request_failure(&error));
            }
        }
        Err(format!("server `{server}` is not reachable"))
    }

    /// Every listed interceptor: whether it works, its policy, and what it did.
    pub async fn interceptors_status(&self) -> InterceptorsStatus {
        let (config, servers) = {
            let config = self.config.read().await;
            let servers: Vec<String> = config
                .upstream
                .iter()
                .map(|upstream| upstream.name.clone())
                .collect();
            (config.interceptors.clone(), servers)
        };
        let enabled = config.enabled == Some(true);
        let listed = if enabled {
            let entries: Vec<&InterceptorUse> = config.entries.iter().collect();
            self.resolve_interceptors(&entries, Instant::now() + LIST_TIMEOUT)
                .await
        } else {
            config
                .entries
                .iter()
                .map(|entry| ListedInterceptor::Unusable {
                    entry: Box::new(entry.clone()),
                    reason: "interceptors are switched off".to_owned(),
                })
                .collect()
        };
        InterceptorsStatus {
            enabled,
            spec_revision: McpExtension::Interceptors.spec().revision,
            supported_events: SUPPORTED_EVENTS,
            interceptors: listed
                .into_iter()
                .map(|one| status_of(one, &servers, &self.interceptors.tally))
                .collect(),
        }
    }
}

fn status_of(
    listed: ListedInterceptor,
    servers: &[String],
    tally: &InterceptorTally,
) -> InterceptorStatus {
    let entry = listed.entry().clone();
    let mut status = InterceptorStatus {
        counts: tally.get(&entry.server, &entry.name),
        unknown_servers: entry
            .only_servers
            .iter()
            .flatten()
            .filter(|name| *name != LABBY_TARGET && !servers.contains(name))
            .cloned()
            .collect(),
        server: entry.server,
        name: entry.name,
        usable: false,
        problem: None,
        kind: None,
        hooks: entry.hooks.unwrap_or_default(),
        unsupported_events: Vec::new(),
        only_servers: entry.only_servers,
        mode: entry.mode,
        fail_open: entry.fail_open.unwrap_or(false),
    };
    match listed {
        ListedInterceptor::Active(active) => {
            status.usable = true;
            status.kind = Some(active.kind);
            status.unsupported_events = active.unsupported_events();
            status.mode = Some(active.mode);
            status.fail_open = active.fail_open;
            status.hooks = active.hooks;
        }
        ListedInterceptor::Unusable { reason, .. } => status.problem = Some(reason),
    }
    status
}

fn request_payload(name: &str, arguments: Option<&JsonObject>) -> Value {
    arguments.map_or_else(
        || json!({ "name": name }),
        |arguments| json!({ "name": name, "arguments": arguments }),
    )
}

fn changed_arguments(mut payload: Value) -> Option<JsonObject> {
    match payload.get_mut("arguments").map(Value::take) {
        Some(Value::Object(arguments)) => Some(arguments),
        _ => None,
    }
}

/// Why a request to an interceptor's server failed. The server's own words can
/// quote the payload, and this reaches logs and the status report.
fn request_failure(error: &CapabilityCallError) -> String {
    match error {
        CapabilityCallError::Mcp { data, .. } => {
            format!("its server answered with error {}", data.code.0)
        }
        CapabilityCallError::Timeout { .. } => "its server did not answer in time".to_owned(),
        CapabilityCallError::ResponseTooLarge { .. } => {
            "its server's answer was too large".to_owned()
        }
        CapabilityCallError::QueueSaturated { .. } => "its server is too busy".to_owned(),
        CapabilityCallError::RateLimited { .. } => {
            "its server asked Labby to wait before new requests".to_owned()
        }
        _ => "the connection to its server failed".to_owned(),
    }
}

pub(super) fn json_size(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |json| json.len())
}

fn call_context(trace_id: Option<String>) -> InvokeContext {
    InvokeContext {
        principal: labby_runtime::usage_actor::current().map(|id| Principal { kind: "user", id }),
        trace_id,
        timestamp: jiff::Timestamp::now().to_string(),
    }
}

/// The trace id of a W3C `traceparent` (`version-trace-span-flags`).
fn trace_id(meta: Option<&RequestMetaObject>) -> Option<String> {
    let parent = meta?.0.0.get("traceparent")?.as_str()?;
    parent.split('-').nth(1).map(str::to_owned)
}

struct ManagerLink(GatewayManager);

impl InterceptorLink for ManagerLink {
    fn invoke<'a>(
        &'a self,
        server: &'a str,
        params: Value,
        intercepted_server: Option<&'a str>,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<Value, String>> {
        let mut request = CustomRequest::new(METHOD_INVOKE, Some(params));
        if let Some(intercepted) = intercepted_server {
            request
                .get_meta_mut()
                .insert(INTERCEPTED_SERVER_META_KEY.to_owned(), json!(intercepted));
        }
        Box::pin(self.0.interceptor_request(server, request, timeout))
    }
}

#[cfg(test)]
mod tests;
