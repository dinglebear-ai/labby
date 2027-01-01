//! Generic passthrough of upstream MCP extensions (SEP-2133) and
//! `experimental` keys.
//!
//! Labby implements Tasks, MCP Apps, Skills and Events itself; those keep
//! precedence. For every other extension an exposed upstream declares, this
//! module:
//!
//! - folds the declarations of the upstreams the caller's route may see into
//!   Labby's advertised capabilities ([`LabMcpServer::merge_upstream_extensions`]);
//! - routes a request for a method Labby does not own to the one upstream that
//!   declared the owning extension ([`LabMcpServer::route_extension_request`]);
//! - delivers an upstream's extension notification to legacy persistent
//!   sessions that may see that upstream and declared the extension
//!   ([`notify_extension_peers`], through `NotificationTarget::notify_extension` in `peers.rs`).
//!
//! The naming convention, the disagreement rule and the bounds live in
//! `labby_gateway::upstream::pool::extensions`.

use futures::StreamExt as _;
use labby_gateway::upstream::pool::a2ui::{A2UI_EXTENSION_ID, advertised_settings};
use labby_gateway::upstream::pool::extensions::{
    ExtensionRoute, UPSTREAM_META_KEY, UpstreamExtensionDeclaration, aggregate_extensions,
    is_reserved_method, merge_missing, resolve_extension_route,
};
use labby_gateway::upstream::pool::{CapabilityCallError, UpstreamPool};
use rmcp::model::{
    ClientCapabilities, CustomNotification, CustomRequest, CustomResult, ErrorCode,
    ServerCapabilities,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

use crate::config::UpstreamConfig;
use crate::dispatch::oauth_subject::oauth_upstream_subject_for_request;
use crate::mcp::context::{auth_context_from_extensions, upstream_uses_capability_relay};
use crate::mcp::files_extension::{
    FILES_EXTENSION_ID, advertised_settings as advertised_files_settings,
};
use crate::mcp::server::LabMcpServer;

/// URI prefix of Labby's upstream-qualified resource URIs.
const UPSTREAM_URI_PREFIX: &str = "lab://upstream/";

/// The upstream a request names for itself, if any.
///
/// `_meta["ai.dinglebear.labby/upstream"]` wins; otherwise a `params.uri` of
/// the form `lab://upstream/{name}/{native}` names `name`.
fn routing_hint(context: &RequestContext<RoleServer>, request: &CustomRequest) -> Option<String> {
    if let Some(Value::String(name)) = context.meta.0.get(UPSTREAM_META_KEY) {
        return Some(name.clone());
    }
    let uri = request.params.as_ref()?.get("uri")?.as_str()?;
    let rest = uri.strip_prefix(UPSTREAM_URI_PREFIX)?;
    let (name, _) = rest.split_once('/')?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Turn a Labby-qualified `params.uri` for `upstream` back into the URI the
/// upstream published, and drop the routing hint from `_meta`.
fn prepare_for_upstream(request: &mut CustomRequest, upstream: &str) {
    let prefix = format!("{UPSTREAM_URI_PREFIX}{upstream}/");
    if let Some(Value::Object(params)) = request.params.as_mut()
        && let Some(Value::String(uri)) = params.get_mut("uri")
        && let Some(native) = uri.strip_prefix(&prefix)
    {
        *uri = native.to_owned();
    }
}

fn routing_error(message: String, candidates: Vec<String>) -> ErrorData {
    ErrorData::invalid_params(
        message,
        Some(json!({
            "candidates": candidates,
            "hint": format!(
                "set _meta[\"{UPSTREAM_META_KEY}\"] to one of the candidate upstreams"
            ),
        })),
    )
}

pub(super) fn extension_call_error(
    upstream: &str,
    method: &str,
    error: &CapabilityCallError,
) -> ErrorData {
    if let Some(passthrough) = crate::mcp::upstream::upstream_rpc_error(error) {
        return passthrough;
    }
    let data = Some(json!({ "upstream": upstream, "method": method }));
    match error {
        CapabilityCallError::NotExposed { message } => {
            ErrorData::new(ErrorCode::METHOD_NOT_FOUND, message.clone(), data)
        }
        CapabilityCallError::Cancelled { message } => {
            ErrorData::new(ErrorCode::INTERNAL_ERROR, message.clone(), data)
        }
        // Never sent: the message names the wait.
        CapabilityCallError::RateLimited { message } => ErrorData::internal_error(
            message.clone(),
            Some(json!({ "upstream": upstream, "method": method, "kind": "rate_limited" })),
        ),
        CapabilityCallError::SignInRequired { .. } => ErrorData::internal_error(
            format!(
                "upstream {upstream} needs a new sign-in, so extension request {method} was not sent. Call one of that server's tools to get the sign-in link or the steps, then try this again"
            ),
            Some(json!({ "upstream": upstream, "method": method, "kind": "oauth_needs_reauth" })),
        ),
        other => ErrorData::internal_error(
            format!("upstream {upstream} extension request {method} failed: {other}"),
            data,
        ),
    }
}

/// Most of a person's servers connected at once to learn their extensions.
pub(crate) const LEARN_CONCURRENCY: usize = 8;

impl LabMcpServer {
    async fn extension_pool(&self) -> Option<Arc<UpstreamPool>> {
        self.gateway_manager.as_ref()?.current_pool().await
    }

    /// The declaring upstreams this caller's route may reach for extension
    /// methods. An extension method is a direct upstream operation like a
    /// tool call, so it follows the same route policy: the upstream is on the
    /// route, the loadout exposes Tools, and a Team route's credential binding
    /// for it is still current. Advertisement and routing share this set.
    async fn extension_visible_upstreams(
        &self,
        declarations: &[UpstreamExtensionDeclaration],
    ) -> HashSet<String> {
        let mut visible = HashSet::new();
        if !self.route_scope.exposes_tools() {
            return visible;
        }
        for declaration in declarations {
            if self.route_scope.allows_upstream(&declaration.upstream)
                && self
                    .route_team_credential_valid(&declaration.upstream)
                    .await
            {
                visible.insert(declaration.upstream.clone());
            }
        }
        visible
    }

    /// Add the extension and experimental keys the caller's visible upstreams
    /// declare, and Labby's A2UI entry. Labby's own entries are never replaced.
    pub(crate) async fn merge_upstream_extensions(
        &self,
        capabilities: &mut ServerCapabilities,
        context: &RequestContext<RoleServer>,
    ) {
        let pool = self.extension_pool().await;
        let declarations = match &pool {
            Some(pool) => self.caller_extension_declarations(pool, context).await.0,
            None => Vec::new(),
        };
        let mut aggregated = aggregate_extensions(&declarations, |_| true);
        // Files is the one passed-through extension Labby takes part in, so
        // its entry is Labby's own reading of every visible upstream's
        // settings rather than the generic agreed-settings union.
        aggregated.extensions.remove(FILES_EXTENSION_ID);
        let shown = declarations.iter().collect::<Vec<_>>();
        if let Some(pool) = &pool {
            self.settle_openai_declarations(&mut aggregated, pool, &shown)
                .await;
        }
        let files = advertised_files_settings(
            declarations
                .iter()
                .filter_map(|declaration| declaration.extensions.get(FILES_EXTENSION_ID)),
        );
        // A2UI is Labby's own extension too, and its catalog lists add up.
        aggregated.extensions.remove(A2UI_EXTENSION_ID);
        let a2ui = self.a2ui_settings(&declarations).await;
        merge_missing(&mut capabilities.extensions, aggregated.extensions);
        merge_missing(&mut capabilities.experimental, aggregated.experimental);
        for (key, settings) in [(FILES_EXTENSION_ID, files), (A2UI_EXTENSION_ID, a2ui)] {
            if let Some(settings) = settings {
                capabilities
                    .extensions
                    .get_or_insert_with(Default::default)
                    .insert(key.to_owned(), settings);
            }
        }
    }

    /// Every declaration this caller may use: those of the shared servers on
    /// the route, and what their own sign-ins are known to offer. The second
    /// list holds the servers they may sign in to whose extensions aren't known.
    pub(crate) async fn caller_extension_declarations(
        &self,
        pool: &UpstreamPool,
        context: &RequestContext<RoleServer>,
    ) -> (Vec<UpstreamExtensionDeclaration>, Vec<UpstreamConfig>) {
        if !self.route_scope.exposes_tools() {
            return Default::default();
        }
        // A server with sign-in is only ever the person's own, also where a
        // shared connection to it is open for Labby itself.
        let signed_in = self
            .oauth_upstream_configs()
            .await
            .into_iter()
            .map(|config| config.name)
            .collect::<HashSet<_>>();
        let mut declarations = pool.upstream_extension_declarations().await;
        declarations.retain(|declaration| !signed_in.contains(&declaration.upstream));
        let visible = self.extension_visible_upstreams(&declarations).await;
        declarations.retain(|declaration| visible.contains(&declaration.upstream));
        let Some(subject) = self.extension_subject(context) else {
            return (declarations, Vec::new());
        };
        let own = self
            .route_scoped_oauth_upstream_configs()
            .await
            .into_iter()
            .filter(|config| config.enabled)
            .collect::<Vec<_>>();
        let (known, unknown) = pool.subject_extension_declarations(&own, &subject);
        let unknown = unknown.into_iter().cloned().collect();
        declarations.extend(known);
        declarations.sort_by(|a, b| a.upstream.cmp(&b.upstream));
        (declarations, unknown)
    }

    /// Whose sign-in an extension request or notice of this caller uses.
    pub(crate) fn extension_subject(&self, context: &RequestContext<RoleServer>) -> Option<String> {
        self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth_context_from_extensions(&context.extensions),
            self.request_subject(context),
        ))
        .map(std::borrow::Cow::into_owned)
    }

    /// Connect the caller's own servers in CONFIGS and add what they declare.
    async fn learn_extensions(
        &self,
        pool: &UpstreamPool,
        context: &RequestContext<RoleServer>,
        configs: &[UpstreamConfig],
        declarations: &mut Vec<UpstreamExtensionDeclaration>,
    ) {
        let Some(subject) = self.extension_subject(context) else {
            return;
        };
        // Collected first: a closure inside the stream is not general enough
        // over lifetimes for the `Send` check of the callers' futures.
        let connects = configs
            .iter()
            .map(|config| pool.learn_subject_extensions(config, &subject))
            .collect::<Vec<_>>();
        let learned = futures::stream::iter(connects)
            .buffer_unordered(LEARN_CONCURRENCY)
            .filter_map(std::future::ready)
            .collect::<Vec<_>>();
        tokio::select! {
            () = crate::mcp::call_tool_upstream::request_cancellation_token(context).cancelled_owned() => {}
            learned = learned => declarations.extend(learned),
        }
        declarations.sort_by(|a, b| a.upstream.cmp(&b.upstream));
    }

    /// What Labby says about A2UI to this caller: its own catalogs where it can
    /// reach the `a2ui` service, and those of the visible upstreams whose UI the
    /// operator trusts.
    async fn a2ui_settings(
        &self,
        declarations: &[UpstreamExtensionDeclaration],
    ) -> Option<rmcp::model::JsonObject> {
        let own = if self.service_visible_on_mcp(crate::dispatch::a2ui::META.name) {
            Some(crate::a2ui::catalogs::Catalogs::load().await.ids())
        } else {
            None
        };
        let mut trusted = Vec::new();
        for declaration in declarations {
            if let Some(settings) = declaration.extensions.get(A2UI_EXTENSION_ID)
                && let Some(manager) = &self.gateway_manager
                && manager.trusts_upstream_ui(&declaration.upstream).await
            {
                trusted.push(settings);
            }
        }
        advertised_settings(own.as_deref(), trusted)
    }

    /// Route a request whose method Labby does not own to the exposed upstream
    /// that declared the owning extension. `None` when no visible upstream
    /// declared one, so the caller keeps returning `-32601`.
    pub(crate) async fn route_extension_request(
        &self,
        mut request: CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Option<Result<CustomResult, ErrorData>> {
        if is_reserved_method(&request.method) {
            return None;
        }
        let pool = self.extension_pool().await?;
        let (mut declarations, unknown) = self.caller_extension_declarations(&pool, context).await;
        let hint = routing_hint(context, &request);
        // An extension method carries no read-only declaration Labby can
        // trust, so forwarding one needs the same execute scope as an
        // unannotated upstream tool.
        let may_execute = crate::mcp::context::tool_execute_scope_allowed(
            auth_context_from_extensions(&context.extensions),
        );
        // A server that this person signs in to says what it offers only once
        // it is connected. Ask those that the request could be for.
        if may_execute {
            let ask = match hint.as_deref() {
                // Named, so it is asked also while it is left alone after a
                // failure.
                Some(hint)
                    if !declarations
                        .iter()
                        .any(|declaration| declaration.upstream == hint) =>
                {
                    self.route_scoped_oauth_upstream_configs()
                        .await
                        .into_iter()
                        .filter(|config| config.enabled && config.name == hint)
                        .collect()
                }
                Some(_) => Vec::new(),
                None if declarations
                    .iter()
                    .any(|declaration| declaration.owns_method(&request.method)) =>
                {
                    Vec::new()
                }
                None => unknown,
            };
            if !ask.is_empty() {
                self.learn_extensions(&pool, context, &ask, &mut declarations)
                    .await;
            }
        }
        let upstream = match resolve_extension_route(
            &request.method,
            &declarations,
            |_| true,
            hint.as_deref(),
        ) {
            ExtensionRoute::NotExtension => return None,
            ExtensionRoute::Upstream(upstream) => upstream,
            ExtensionRoute::Ambiguous { candidates } => {
                return Some(Err(routing_error(
                    format!(
                        "{} is declared by several upstreams; name one with _meta[\"{UPSTREAM_META_KEY}\"] or a lab://upstream/<name>/ URI",
                        request.method
                    ),
                    candidates,
                )));
            }
            ExtensionRoute::HintMismatch { hint, candidates } => {
                return Some(Err(routing_error(
                    format!(
                        "upstream {hint} does not serve {} for this route",
                        request.method
                    ),
                    candidates,
                )));
            }
        };
        if !may_execute {
            return Some(Err(ErrorData::new(
                ErrorCode::INVALID_REQUEST,
                format!(
                    "{} needs an execute scope (`lab` or `lab:admin`)",
                    request.method
                ),
                Some(json!({
                    "kind": "forbidden",
                    "upstream": upstream,
                    "method": request.method,
                })),
            )));
        }
        prepare_for_upstream(&mut request, &upstream);

        let mut meta = context.meta.clone();
        meta.0.remove(UPSTREAM_META_KEY);
        super::legacy_input::advertise_declared_capabilities(&mut meta, context);
        let capabilities = crate::mcp::context::forwardable_client_capabilities(Some(&meta));
        *rmcp::model::GetMeta::get_meta_mut(&mut request) = meta;

        let method = request.method.clone();
        let outcome = self
            .send_extension_request(&pool, &upstream, request, capabilities, context)
            .await;
        Some(match outcome {
            Some(Ok(result)) => Ok(result),
            Some(Err(error)) => Err(extension_call_error(&upstream, &method, &error)),
            None => Err(ErrorData::internal_error(
                format!("upstream {upstream} is not connected"),
                Some(json!({ "upstream": upstream, "method": method })),
            )),
        })
    }

    /// Send one extension request to UPSTREAM for this caller: on the
    /// connection of their own sign-in where the server needs one, else on a
    /// connection for this client or, if configured so, the shared one.
    ///
    /// The caller has already been let through: routing, exposure and the
    /// execute scope are checked before this. `None` when UPSTREAM can't be
    /// connected.
    pub(crate) async fn send_extension_request(
        &self,
        pool: &UpstreamPool,
        upstream: &str,
        request: CustomRequest,
        capabilities: ClientCapabilities,
        context: &RequestContext<RoleServer>,
    ) -> Option<Result<CustomResult, CapabilityCallError>> {
        // Gone since it was chosen. Without its settings nothing says whether
        // the shared connection may be used.
        let config = self
            .gateway_manager
            .as_ref()?
            .upstream_config(upstream)
            .await?;
        let subject = if config.oauth.is_some() {
            let subject = self.extension_subject(context);
            if subject.is_none() || !self.route_team_credential_valid(upstream).await {
                // Never another person's sign-in, and never the shared one.
                return Some(Err(CapabilityCallError::NotExposed {
                    message: format!("upstream {upstream} needs a sign-in for this caller"),
                }));
            }
            subject
        } else {
            None
        };
        tracing::debug!(
            surface = "mcp",
            service = "upstream",
            action = "extension.route",
            upstream = %upstream,
            method = %request.method,
            subject_scoped = subject.is_some(),
            "routing extension request to its declaring upstream"
        );
        let cancel = crate::mcp::call_tool_upstream::request_cancellation_token(context);
        if upstream_uses_capability_relay(&config) {
            return pool
                .custom_request_relayed(
                    &config,
                    subject.as_deref(),
                    request,
                    context.peer.clone(),
                    context.id.clone(),
                    cancel,
                    self.relay_session_id,
                    capabilities,
                )
                .await;
        }
        match subject {
            Some(subject) => Some(
                pool.subject_scoped_custom_request(
                    &config,
                    &subject,
                    request,
                    capabilities,
                    &cancel,
                )
                .await,
            ),
            None => {
                pool.custom_request_pooled(upstream, request, capabilities, &cancel)
                    .await
            }
        }
    }
}

/// Deliver an upstream's extension notification (already attributed with
/// `_meta["ai.dinglebear.labby/upstream"]`) to legacy persistent sessions whose
/// route exposes `upstream` and whose client declared the owning extension.
///
/// A `subscriptions/listen` stream that accepted a fitting extension field gets
/// them too, but only from an upstream on an older protocol version: a newer one
/// has a stream per listener (see `extension_notices.rs`), and what it sends
/// here belongs to somebody's request. A session that fails or times
/// out is unregistered, as resource-update delivery does.
pub(crate) async fn notify_extension_peers(
    peers: &crate::mcp::peers::PeerRegistry,
    upstream: &str,
    legacy_upstream: bool,
    notification: CustomNotification,
) {
    let deliveries = crate::mcp::peers::current_peers(peers)
        .await
        .iter()
        .filter(|registered| {
            registered.contract.route_scope.allows_upstream(upstream)
                && registered.hears_extension(&notification.method, legacy_upstream)
        })
        .map(|registered| (registered.registration_id, registered.target.clone()))
        .collect::<Vec<_>>();
    // Deliver concurrently, each bounded by the notification timeout, so a
    // stalled session neither delays healthy ones nor stays registered.
    let timeout = crate::config::resolved_catalog_notification_timeout();
    let notification = &notification;
    let outcomes = futures::future::join_all(deliveries.into_iter().map(
        |(registration_id, target)| async move {
            let delivered =
                tokio::time::timeout(timeout, target.notify_extension(notification.clone()))
                    .await
                    .is_ok_and(|result| result.is_ok());
            (registration_id, delivered)
        },
    ))
    .await;
    let failed = outcomes
        .into_iter()
        .filter_map(|(registration_id, delivered)| (!delivered).then_some(registration_id))
        .collect::<HashSet<_>>();
    if failed.is_empty() {
        return;
    }
    tracing::debug!(
        surface = "mcp",
        service = "upstream",
        action = "extension.notify",
        upstream,
        method = %notification.method,
        failed = failed.len(),
        "extension notification was not delivered to some legacy sessions; dropping them"
    );
    peers
        .write()
        .await
        .retain(|registered| !failed.contains(&registered.registration_id));
}

#[cfg(test)]
#[path = "extension_proxy_tests.rs"]
mod tests;
