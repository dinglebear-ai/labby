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

use labby_gateway::upstream::pool::a2ui::{A2UI_EXTENSION_ID, advertised_settings};
use labby_gateway::upstream::pool::extensions::{
    ExtensionRoute, UPSTREAM_META_KEY, UpstreamExtensionDeclaration, aggregate_extensions,
    client_declares_notification, merge_missing, resolve_extension_route,
};
use labby_gateway::upstream::pool::{CapabilityCallError, UpstreamPool};
use rmcp::model::{CustomNotification, CustomRequest, CustomResult, ErrorCode, ServerCapabilities};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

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

fn extension_call_error(upstream: &str, method: &str, error: &CapabilityCallError) -> ErrorData {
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
        other => ErrorData::internal_error(
            format!("upstream {upstream} extension request {method} failed: {other}"),
            data,
        ),
    }
}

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
    /// Returns whether anything that depends on the caller was added, so
    /// `discover` can mark the result uncacheable across routes.
    pub(crate) async fn merge_upstream_extensions(
        &self,
        capabilities: &mut ServerCapabilities,
    ) -> bool {
        let declarations = match self.extension_pool().await {
            Some(pool) => pool.upstream_extension_declarations().await,
            None => Vec::new(),
        };
        let visible_upstreams = self.extension_visible_upstreams(&declarations).await;
        let visible = |name: &str| visible_upstreams.contains(name);
        let mut aggregated = aggregate_extensions(&declarations, visible);
        // Files is the one passed-through extension Labby takes part in, so
        // its entry is Labby's own reading of every visible upstream's
        // settings rather than the generic agreed-settings union.
        aggregated.extensions.remove(FILES_EXTENSION_ID);
        let files = advertised_files_settings(
            declarations
                .iter()
                .filter(|declaration| visible(&declaration.upstream))
                .filter_map(|declaration| declaration.extensions.get(FILES_EXTENSION_ID)),
        );
        // A2UI is Labby's own extension too, and its catalog lists add up.
        aggregated.extensions.remove(A2UI_EXTENSION_ID);
        let a2ui = self.a2ui_settings(&declarations, &visible_upstreams).await;
        let added = !aggregated.extensions.is_empty()
            || !aggregated.experimental.is_empty()
            || files.is_some()
            || a2ui.is_some();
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
        added
    }

    /// The one upstream that gets what happens on a surface, if it is clear which.
    ///
    /// A client draws every surface as Labby's, so its events name no upstream.
    /// They can only be a single visible upstream's whose UI is trusted: Labby's
    /// own surfaces send none. One that says nothing about A2UI counts too,
    /// because its results can still draw.
    pub(crate) async fn surface_upstream(&self) -> Option<String> {
        if !self.route_scope.exposes_tools() {
            return None;
        }
        let only = self
            .gateway_manager
            .as_ref()?
            .sole_trusted_app_upstream(self.route_scope.allowed_upstreams())
            .await?;
        self.route_team_credential_valid(&only)
            .await
            .then_some(only)
    }

    /// What Labby says about A2UI to this caller: its own catalogs where it can
    /// reach the `a2ui` service, and those of the visible upstreams whose UI the
    /// operator trusts.
    async fn a2ui_settings(
        &self,
        declarations: &[UpstreamExtensionDeclaration],
        visible: &HashSet<String>,
    ) -> Option<rmcp::model::JsonObject> {
        let own = if self.service_visible_on_mcp(crate::dispatch::a2ui::META.name) {
            Some(crate::a2ui::catalogs::Catalogs::load().await.ids())
        } else {
            None
        };
        let mut trusted = Vec::new();
        for declaration in declarations {
            if let Some(settings) = declaration.extensions.get(A2UI_EXTENSION_ID)
                && visible.contains(&declaration.upstream)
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
        let pool = self.extension_pool().await?;
        let declarations = pool.upstream_extension_declarations().await;
        let visible_upstreams = self.extension_visible_upstreams(&declarations).await;
        let hint = routing_hint(context, &request);
        let upstream = match resolve_extension_route(
            &request.method,
            &declarations,
            |name| visible_upstreams.contains(name),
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
        // An extension method carries no read-only declaration Labby can
        // trust, so forwarding one needs the same execute scope as an
        // unannotated upstream tool.
        if !crate::mcp::context::tool_execute_scope_allowed(
            crate::mcp::context::auth_context_from_extensions(&context.extensions),
        ) {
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
        tracing::debug!(
            surface = "mcp",
            service = "upstream",
            action = "extension.route",
            upstream = %upstream,
            method = %method,
            "routing extension request to its declaring upstream"
        );
        let relay_config = match &self.gateway_manager {
            Some(manager) => manager
                .upstream_config(&upstream)
                .await
                .filter(crate::mcp::context::upstream_uses_capability_relay),
            None => None,
        };
        let cancel = crate::mcp::call_tool_upstream::request_cancellation_token(context);
        let outcome = match relay_config {
            Some(config) => {
                pool.custom_request_relayed(
                    &config,
                    request,
                    context.peer.clone(),
                    context.id.clone(),
                    cancel,
                    self.relay_session_id,
                    capabilities,
                )
                .await
            }
            None => {
                pool.custom_request_pooled(&upstream, request, capabilities, &cancel)
                    .await
            }
        };
        Some(match outcome {
            Some(Ok(result)) => Ok(result),
            Some(Err(error)) => Err(extension_call_error(&upstream, &method, &error)),
            None => Err(ErrorData::internal_error(
                format!("upstream {upstream} is not connected"),
                Some(json!({ "upstream": upstream, "method": method })),
            )),
        })
    }
}

/// Deliver an upstream's extension notification (already attributed with
/// `_meta["ai.dinglebear.labby/upstream"]`) to legacy persistent sessions whose
/// route exposes `upstream` and whose client declared the owning extension.
///
/// Modern `subscriptions/listen` streams carry only the standard
/// notifications, so they never receive these. A session that fails or times
/// out is unregistered, as resource-update delivery does.
pub(crate) async fn notify_extension_peers(
    peers: &crate::mcp::peers::PeerRegistry,
    upstream: &str,
    notification: CustomNotification,
) {
    let deliveries = crate::mcp::peers::current_peers(peers)
        .await
        .iter()
        .filter(|registered| {
            registered.contract.route_scope.allows_upstream(upstream)
                && registered
                    .target
                    .legacy_client_capabilities()
                    .is_some_and(|capabilities| {
                        client_declares_notification(&capabilities, &notification.method)
                    })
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
