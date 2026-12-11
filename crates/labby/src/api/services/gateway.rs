use std::{net::SocketAddr, sync::Arc};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, header},
    response::IntoResponse,
    routing::post,
};
use labby_auth::VerifiedIdentity;
use serde::Deserialize;
use serde_json::Value;

use crate::api::error::ApiError;
use crate::api::oauth::AuthContext;
use crate::api::services::helpers::{dispatch_meta_from_headers, handle_action_with_meta};
use crate::api::{ActionRequest, state::AppState};
use crate::dispatch::error::ToolError;

pub fn routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    let mut descriptors = descriptors().into_iter();
    RouteGroup::empty()
        .route(descriptors.next().unwrap(), post(handle))
        .route(descriptors.next().unwrap(), post(search_tools))
        .route(descriptors.next().unwrap(), post(describe_tool))
}

pub(crate) fn descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new("POST", "/", "handle", "gateway", RouteAuth::V1),
        RouteDescriptor::new(
            "POST",
            "/codemode/tools/search",
            "search_tools",
            "gateway",
            RouteAuth::V1,
        ),
        RouteDescriptor::new(
            "POST",
            "/codemode/tools/describe",
            "describe_tool",
            "gateway",
            RouteAuth::V1,
        ),
    ]
    .into_iter()
    .map(|route| {
        route
            .feature("gateway")
            .when("mounted only when API authentication is configured")
    })
    .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolSearchRequest {
    query: String,
    #[serde(default = "default_tool_search_limit")]
    limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolDescribeRequest {
    target: String,
}

const fn default_tool_search_limit() -> usize {
    50
}

async fn search_tools(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(request): Json<ToolSearchRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let started = std::time::Instant::now();
    let authority = require_platform_authority(
        &state,
        auth.as_ref().map(|value| &value.0),
        identity.as_ref().map(|value| &value.0),
        "gateway.tools.search",
    )
    .await
    .map_err(|error| private_tool_error(error, "tools.search", started, &headers))?;
    if request.query.len() > labby_codemode::QUERY_MAX_BYTES {
        return Err(private_tool_error(
            ToolError::InvalidParam {
                message: format!(
                    "query exceeds {} UTF-8 bytes",
                    labby_codemode::QUERY_MAX_BYTES
                ),
                param: "query".into(),
            },
            "tools.search",
            started,
            &headers,
        ));
    }
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(manager_not_wired)
        .map_err(|error| private_tool_error(error, "tools.search", started, &headers))?;
    let subject = auth.as_ref().map(|value| value.0.sub.clone());
    authority
        .validate_before_external_effect()
        .await
        .map_err(|error| private_tool_error(error, "tools.search", started, &headers))?;
    let response = manager
        .search_admin_tools(subject, &request.query, request.limit)
        .await
        .map_err(|error| private_tool_error(error, "tools.search", started, &headers))?;
    authority
        .validate_before_external_effect()
        .await
        .map_err(|error| private_tool_error(error, "tools.search", started, &headers))?;
    tracing::info!(
        surface = "api",
        service = "gateway",
        action = "tools.search",
        elapsed_ms = started.elapsed().as_millis(),
        result_count = response.results.len(),
        response_bytes = serde_json::to_vec(&response).map_or(0, |bytes| bytes.len()),
        request_id = headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        "dispatch completed"
    );
    Ok(no_referrer(Json(response)))
}

async fn describe_tool(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(request): Json<ToolDescribeRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let started = std::time::Instant::now();
    let authority = require_platform_authority(
        &state,
        auth.as_ref().map(|value| &value.0),
        identity.as_ref().map(|value| &value.0),
        "gateway.tools.describe",
    )
    .await
    .map_err(|error| private_tool_error(error, "tools.describe", started, &headers))?;
    if request.target.len() > labby_codemode::TARGET_MAX_BYTES {
        return Err(private_tool_error(
            ToolError::InvalidParam {
                message: format!(
                    "target exceeds {} UTF-8 bytes",
                    labby_codemode::TARGET_MAX_BYTES
                ),
                param: "target".into(),
            },
            "tools.describe",
            started,
            &headers,
        ));
    }
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(manager_not_wired)
        .map_err(|error| private_tool_error(error, "tools.describe", started, &headers))?;
    let subject = auth.as_ref().map(|value| value.0.sub.clone());
    authority
        .validate_before_external_effect()
        .await
        .map_err(|error| private_tool_error(error, "tools.describe", started, &headers))?;
    let response = manager
        .describe_admin_tool(subject, &request.target)
        .await
        .map_err(|error| private_tool_error(error, "tools.describe", started, &headers))?;
    authority
        .validate_before_external_effect()
        .await
        .map_err(|error| private_tool_error(error, "tools.describe", started, &headers))?;
    tracing::info!(
        surface = "api",
        service = "gateway",
        action = "tools.describe",
        elapsed_ms = started.elapsed().as_millis(),
        response_bytes = serde_json::to_vec(&response).map_or(0, |bytes| bytes.len()),
        request_id = headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        "dispatch completed"
    );
    Ok(no_referrer(Json(response)))
}

/// Scope is an outer ceiling; current durable PlatformManage authority is the
/// admission decision shared by dedicated OAuth and private discovery routes.
pub(crate) async fn require_platform_authority(
    state: &AppState,
    auth: Option<&AuthContext>,
    identity: Option<&VerifiedIdentity>,
    action: &str,
) -> Result<crate::access::GatewayActionAuthorization, ToolError> {
    let denied = || ToolError::Forbidden {
        message: "Gateway operation is not authorized".into(),
        required_scopes: vec!["lab:admin".into()],
    };
    let auth = auth
        .filter(|auth| auth.scopes.iter().any(|scope| scope == "lab:admin"))
        .ok_or_else(denied)?;
    let identity = identity.ok_or_else(denied)?.clone();
    crate::access::authorize_gateway_action(
        &state.access_runtime,
        identity,
        crate::access::AuthorityCeiling::from_auth_context(auth),
        state.installation_id.as_deref(),
        None,
        action,
    )
    .await?
    .ok_or_else(denied)
}

fn manager_not_wired() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: "gateway manager not wired".into(),
    }
}

fn private_tool_error(
    error: ToolError,
    action: &'static str,
    started: std::time::Instant,
    headers: &HeaderMap,
) -> ApiError {
    let elapsed_ms = started.elapsed().as_millis();
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok());
    if error.kind() == "internal_error" {
        let diagnostic =
            labby_runtime::agent_error::redact_secret_like_segments(&error.to_string());
        tracing::error!(
            surface = "api",
            service = "gateway",
            action,
            elapsed_ms,
            kind = error.kind(),
            error = %diagnostic,
            request_id,
            "dispatch failed"
        );
    } else {
        tracing::warn!(
            surface = "api",
            service = "gateway",
            action,
            elapsed_ms,
            kind = error.kind(),
            request_id,
            "dispatch failed"
        );
    }
    ApiError::new(error).with_service_action("gateway", action)
}

fn no_referrer<T: serde::Serialize>(body: Json<T>) -> impl IntoResponse {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    (headers, body)
}

/// Returns true when the action requires `lab:admin` scope.
///
/// `ActionSpec.requires_admin` in the gateway catalog is the single source of
/// truth: it is `true` exactly for installation-scoped platform
/// administration and `false` for Team-scoped policy actions, which the
/// domain evaluator authorizes by durable Team role instead. No second
/// per-surface table exists.
fn gateway_action_requires_admin(action: &str) -> bool {
    // Universal built-ins are never admin-gated, whether the caller passes them
    // bare (`help`) or service-prefixed (`gateway.help`). The catalog stores them
    // bare, so strip any `gateway.` prefix before the discovery check.
    let bare = action.strip_prefix("gateway.").unwrap_or(action);
    if bare == "help" || bare == "schema" {
        return false;
    }
    crate::dispatch::gateway::ACTIONS
        .iter()
        .find(|spec| spec.name == action)
        .map(|spec| spec.requires_admin)
        // Unknown actions default to admin-required (fail-safe).
        .unwrap_or(true)
}

/// Team authority selector. An absent header is a legitimate installation
/// scope; a present but malformed value is caller-fixable, never silently
/// treated as absent.
fn selected_team_id(headers: &HeaderMap) -> Result<Option<&str>, ToolError> {
    headers
        .get("x-labby-team-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .filter(|team| !team.trim().is_empty() && team.is_ascii())
                .ok_or_else(|| ToolError::InvalidParam {
                    message: "team context header is invalid".to_owned(),
                    param: "x-labby-team-id".to_owned(),
                })
        })
        .transpose()
}

/// Returns true when the authenticated context carries `lab:admin`.
///
/// T1 fix: when auth IS configured on the HTTP surface, `None` auth means the
/// request arrived without credentials — it must be DENIED admin actions.
/// `is_none_or(...)` is only safe for stdio (which is handled separately via
/// the MCP surface and never reaches this API handler).
fn has_admin_scope(auth: Option<&Extension<AuthContext>>) -> bool {
    auth.is_some_and(|ctx| ctx.0.scopes.iter().any(|scope| scope == "lab:admin"))
}

fn http_oauth_subject(auth: Option<&AuthContext>, request_subject: Option<&str>) -> Option<String> {
    auth.and_then(|auth| {
        crate::dispatch::oauth_subject::oauth_upstream_subject_for_request(
            Some(auth),
            request_subject,
        )
        .map(|subject| subject.into_owned())
    })
}

fn require_gateway_admin(
    action: &str,
    request_id: Option<&str>,
    auth: Option<&Extension<AuthContext>>,
) -> Result<(), ToolError> {
    if !gateway_action_requires_admin(action) || has_admin_scope(auth) {
        return Ok(());
    }

    tracing::warn!(
        surface = "api",
        service = "gateway",
        action,
        request_id,
        kind = "forbidden",
        "gateway action rejected: lab:admin scope required"
    );
    Err(ToolError::Sdk {
        sdk_kind: "forbidden".to_string(),
        message: format!("action `{action}` requires `lab:admin` scope"),
    })
}

async fn handle(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(req): Json<ActionRequest>,
) -> Result<Json<Value>, ApiError> {
    let request_id = headers.get("x-request-id").and_then(|v| v.to_str().ok());
    require_gateway_admin(&req.action, request_id, auth.as_ref())?;
    let auth_context = auth.as_ref().ok_or_else(|| {
        ApiError::from(ToolError::Forbidden {
            message: "Gateway operation is not authorized".into(),
            required_scopes: Vec::new(),
        })
    })?;
    let identity = identity
        .ok_or_else(|| {
            ApiError::from(ToolError::Forbidden {
                message: "Gateway operation is not authorized".into(),
                required_scopes: Vec::new(),
            })
        })?
        .0;
    let team_id = selected_team_id(&headers)
        .map_err(|error| ApiError::new(error).with_service_action("gateway", &req.action))?;
    let gateway_authority = crate::access::authorize_gateway_action(
        &state.access_runtime,
        identity,
        crate::access::AuthorityCeiling::from_auth_context(&auth_context.0),
        state.installation_id.as_deref(),
        team_id,
        &req.action,
    )
    .await
    .map_err(ApiError::from)?;
    let team_id = team_id.map(str::to_owned);
    let subject = auth.as_ref().map(|value| value.0.sub.clone());
    let usage_actor_tag = auth_context
        .0
        .actor_key
        .as_deref()
        .map(crate::mcp::context::redact_actor_key_for_logging)
        .filter(|value| !value.is_empty());
    let auth_for_dispatch = auth.clone();
    let gateway_authority_for_dispatch = gateway_authority.clone();
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: "gateway manager not wired".to_string(),
        })?;

    handle_action_with_meta(
        "gateway",
        "api",
        dispatch_meta_from_headers(
            &headers,
            auth.as_ref().map(|value| &value.0),
            peer.map(|Extension(ConnectInfo(addr))| addr),
        ),
        req,
        crate::dispatch::gateway::ACTIONS,
        move |action, params| {
            let manager = Arc::clone(&manager);
            let subject = subject.clone();
            let usage_actor_tag = usage_actor_tag.clone();
            let auth = auth_for_dispatch.clone();
            let gateway_authority = gateway_authority_for_dispatch.clone();
            async move {
                let params = crate::access::prepare_gateway_action_params(
                    gateway_authority.as_ref(),
                    &action,
                    team_id.as_deref(),
                    params,
                )
                .await?;
                if let Some(authority) = gateway_authority.as_ref() {
                    authority.validate_before_external_effect().await?;
                }
                let params = crate::dispatch::gateway::adapter_registration::normalize(
                    &manager, &action, params,
                )
                .await?;
                let params = inject_gateway_owner(&action, params, subject.as_deref(), request_id);
                // Unlike trusted stdio MCP, an unauthenticated HTTP request
                // must never inherit the shared gateway OAuth credential.
                let oauth_subject =
                    http_oauth_subject(auth.as_ref().map(|value| &value.0), subject.as_deref());
                let oauth_subject = crate::access::gateway_runtime_subject(
                    &action,
                    team_id.as_deref(),
                    oauth_subject.as_deref(),
                );
                let response = labby_runtime::usage_actor::scope_attributed(
                    labby_runtime::usage_actor::UsageAttribution::inbound(
                        usage_actor_tag,
                        "api",
                        None,
                    ),
                    crate::dispatch::gateway::dispatch_with_manager_scoped(
                        &manager,
                        &action,
                        params,
                        crate::dispatch::gateway::GatewayEnrichmentScope {
                            route_visible_upstreams: None,
                            oauth_subject,
                        },
                    ),
                )
                .await;
                if let Some(authority) = gateway_authority.as_ref() {
                    authority.validate_after_external_effect().await?;
                }
                let mut response = response?;
                // Only Team-scoped policy responses are projected through the
                // Team namespace; platform responses (upstream lists, OAuth
                // state) must stay complete for an administrator who happens
                // to have a Team selected.
                if crate::dispatch::gateway::team_scoped_gateway_action(&action) {
                    crate::access::filter_team_gateway_projection(
                        team_id.as_deref(),
                        &mut response,
                    );
                }
                Ok(response)
            }
        },
    )
    .await
}

fn inject_gateway_owner(
    action: &str,
    params: Value,
    subject: Option<&str>,
    request_id: Option<&str>,
) -> Value {
    if !crate::dispatch::gateway::shared::action_accepts_runtime_owner(action) {
        return params;
    }
    let Some(mut object) = params.as_object().cloned() else {
        return params;
    };
    let owner = crate::dispatch::gateway::shared::make_api_runtime_owner(subject, request_id);
    let origin = owner.raw.clone();
    // Serialize the owner struct into its JSON shape for the params object.
    // The fields match the GatewayRuntimeOwnerParams shape consumed by dispatch.
    object.insert(
        "owner".to_string(),
        serde_json::json!({
            "surface": owner.surface,
            "subject": owner.subject,
            "request_id": owner.request_id,
            "raw": owner.raw,
        }),
    );
    if let Some(origin) = origin {
        object.insert("origin".to_string(), Value::String(origin));
    }
    Value::Object(object)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{
        Extension, Router,
        body::Body,
        http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    };
    use serde_json::json;
    use tower::ServiceExt;

    use super::{gateway_action_requires_admin, http_oauth_subject, inject_gateway_owner};

    use crate::api::oauth::AuthContext;
    use crate::api::{
        router::{build_router_with_bearer, build_router_with_external_auth},
        state::AppState,
    };
    use crate::config::{
        LabConfig, UpstreamConfig, VirtualServerConfig, VirtualServerSurfacesConfig,
    };
    use crate::dispatch::gateway::config_store::{
        load_gateway_config, test_gateway_manager, write_gateway_config,
    };
    use crate::dispatch::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
    use crate::registry::build_default_registry;

    // ── Test fixtures ────────────────────────────────────────────────────────

    fn test_manager_with_path() -> (Arc<GatewayManager>, std::path::PathBuf) {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
        let path = std::env::temp_dir().join(format!(
            "labby-gateway-api-test-{}-{}.toml",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        (
            Arc::new(test_gateway_manager(
                path.clone(),
                GatewayRuntimeHandle::default(),
            )),
            path,
        )
    }

    fn test_manager() -> Arc<GatewayManager> {
        test_manager_with_path().0
    }

    /// Build a test app WITH bearer auth configured (gateway routes are mounted).
    ///
    /// T1 fix: `test_app()` previously used `build_router_with_bearer(state, None, None)`
    /// which set `needs_auth=false` and, before the fix, mounted gateway routes without
    /// any authentication gate.  Now gateway routes are only mounted when auth IS
    /// configured.  Tests that exercise gateway actions must use an authenticated app.
    async fn authorized_test_state_for_identity(
        manager: Arc<GatewayManager>,
        identity: labby_auth::VerifiedIdentity,
    ) -> AppState {
        let directory = tempfile::Builder::new()
            .prefix("labby-gateway-access-test-")
            .tempdir_in(std::env::current_dir().expect("test working directory"))
            .expect("access tempdir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .expect("secure access tempdir");
        }
        let directory = directory.keep();
        let runtime =
            Arc::new(crate::access::AccessRuntime::initialize(directory.join("access.db")).await);
        runtime
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(identity, "Local", "Default")
                    .expect("bootstrap input"),
            )
            .await
            .expect("bootstrap access authority");
        AppState::from_registry(build_default_registry())
            .with_gateway_manager(manager)
            .with_access_runtime(runtime)
    }

    /// Field report (v1.20.1): an uninitialized access store answered HTTP 503
    /// with a retryable transport error. It is a setup gate: HTTP 409, a
    /// distinct kind, and no same-argument retry.
    #[tokio::test]
    async fn gateway_action_reports_an_uninitialized_access_store_as_a_setup_gate() {
        let state = super::super::uninitialized_access_state()
            .await
            .with_gateway_manager(test_manager());
        let app = build_router_with_bearer(state, Some("test-token".into()), None);
        let response = post_gateway(app, json!({ "action": "gateway.list", "params": {} })).await;

        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(payload["kind"], "access_setup_required", "{payload}");
        assert_eq!(payload["recovery"]["same_arguments"], "never", "{payload}");
        assert_eq!(
            payload["recovery"]["action"], "start_dependency",
            "{payload}"
        );
        assert!(
            payload["message"]
                .as_str()
                .is_some_and(|message| message.contains("access setup is required")),
            "{payload}"
        );
    }

    async fn authorized_test_state(manager: Arc<GatewayManager>) -> AppState {
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .expect("static bearer identity");
        authorized_test_state_for_identity(manager, identity).await
    }

    async fn test_app_with_manager(manager: Arc<GatewayManager>) -> Router {
        let state = authorized_test_state(manager).await;
        // Use a static bearer token so needs_auth=true and /v1/gateway is mounted.
        build_router_with_bearer(state, Some("test-token".into()), None)
    }

    async fn test_app() -> Router {
        test_app_with_manager(test_manager()).await
    }

    /// App with bearer auth + an injected AuthContext (for scope-gated tests).
    async fn test_app_with_auth_context(manager: Arc<GatewayManager>, auth: AuthContext) -> Router {
        test_app_with_manager(manager).await.layer(Extension(auth))
    }

    /// Mount ONLY the gateway route group with a layered `AuthContext` and no
    /// bearer-auth middleware — exercises the per-action scope gate in isolation.
    ///
    /// The full-router static bearer path always injects `lab:admin`, so it
    /// cannot model a non-admin caller. Mounting `services::gateway::routes`
    /// directly (mirroring `upstream_oauth_routes_require_admin_scope`) lets the
    /// layered read-only context survive to the handler's scope gate.
    async fn gateway_routes_with_auth_context(
        manager: Arc<GatewayManager>,
        auth: AuthContext,
    ) -> Router {
        gateway_routes_with_auth_context_and_platform_role(manager, auth, true).await
    }

    async fn gateway_routes_with_auth_context_and_platform_role(
        manager: Arc<GatewayManager>,
        auth: AuthContext,
        platform_administrator: bool,
    ) -> Router {
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            &auth.sub,
        )
        .expect("static bearer identity");
        let state = authorized_test_state_for_identity(manager, identity.clone()).await;
        if !platform_administrator {
            state
                .access_runtime
                .store()
                .await
                .expect("access store")
                .execute_test_statement(
                    "UPDATE platform_administrators SET status='revoked', revoked_at=11",
                )
                .await
                .expect("revoke platform administrator");
        }
        super::routes(state.clone())
            .router
            .layer(Extension(auth))
            .layer(Extension(identity))
            .with_state(state)
    }

    /// POST to a directly-mounted gateway route group (no bearer header).
    async fn post_gateway_routes(app: Router, body: serde_json::Value) -> axum::response::Response {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
    }

    fn admin_auth_context() -> AuthContext {
        AuthContext {
            sub: "admin-user".to_string(),
            actor_key: None,
            scopes: vec!["lab:admin".to_string()],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: Some("admin@example.com".to_string()),
        }
    }

    fn read_only_auth_context() -> AuthContext {
        AuthContext {
            sub: "read-only-user".to_string(),
            actor_key: None,
            scopes: vec!["lab:read".to_string()],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: Some("reader@example.com".to_string()),
        }
    }

    fn manage_auth_context(subject: &str) -> AuthContext {
        AuthContext {
            sub: subject.to_string(),
            actor_key: None,
            scopes: vec!["lab".to_string()],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: Some("personal@example.com".to_string()),
        }
    }

    #[test]
    fn gateway_owner_injection_skips_strict_read_only_actions() {
        let params = json!({"upstream": "fixture"});
        let enriched = inject_gateway_owner(
            "gateway.skills.list",
            params.clone(),
            Some("admin-user"),
            Some("request-1"),
        );
        assert_eq!(enriched, params);
    }

    #[test]
    fn gateway_owner_injection_preserves_mutation_provenance() {
        let enriched = inject_gateway_owner(
            "gateway.add",
            json!({"spec": {"name": "fixture"}}),
            Some("admin-user"),
            Some("request-1"),
        );
        assert_eq!(enriched["owner"]["surface"], "api");
        assert_eq!(enriched["owner"]["subject"], "admin-user");
        assert_eq!(enriched["owner"]["request_id"], "request-1");
        assert_eq!(enriched["origin"], "api:admin-user:request-1");
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn gateway_skills_list_api_keeps_strict_action_params_clean() {
        let response = post_gateway_as_admin(
            test_manager(),
            json!({"action": "gateway.skills.list", "params": {}}),
        )
        .await;

        assert_ne!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        if !response.status().is_success() {
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
            assert_ne!(payload["kind"], "invalid_param");
            assert!(!payload.to_string().contains("unknown field `owner`"));
        }
    }

    #[test]
    fn http_oauth_subject_fails_closed_without_verified_auth_context() {
        assert!(http_oauth_subject(None, None).is_none());
        assert!(http_oauth_subject(None, Some("forged-subject")).is_none());

        let admin = admin_auth_context();
        assert_eq!(
            http_oauth_subject(Some(&admin), Some("admin-user")).as_deref(),
            Some(crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT)
        );

        let reader = read_only_auth_context();
        assert_eq!(
            http_oauth_subject(Some(&reader), Some("read-only-user")).as_deref(),
            Some("read-only-user")
        );
    }

    #[tokio::test]
    async fn personal_oauth_authorize_enforces_api_scope_and_caller_subject() {
        use labby_auth::upstream::encryption::load_key;
        use labby_auth::upstream::manager::UpstreamOauthManager;
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

        let directory = tempfile::tempdir().expect("oauth tempdir");
        let store = labby_auth::sqlite::SqliteStore::open(directory.path().join("auth.db"))
            .await
            .expect("oauth store");
        let provider = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": format!("{}/mcp", provider.uri()),
                "authorization_endpoint": format!("{}/authorize", provider.uri()),
                "token_endpoint": format!("{}/token", provider.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&provider)
            .await;
        let config: UpstreamConfig = serde_json::from_value(json!({
            "name": "personal",
            "enabled": true,
            "url": format!("{}/mcp", provider.uri()),
            "oauth": {
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "preregistered", "client_id": "fixture"}
            }
        }))
        .expect("oauth upstream config");
        let key = load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").expect("oauth key");
        let oauth = UpstreamOauthManager::new(
            store.clone(),
            key.clone(),
            config.clone(),
            "https://lab.example/auth/upstream/callback".into(),
        );
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert("personal".into(), oauth);
        let manager = Arc::new(
            test_gateway_manager(
                directory.path().join("gateway.toml"),
                GatewayRuntimeHandle::default(),
            )
            .with_oauth_resources(
                store.clone(),
                key,
                "https://lab.example/auth/upstream/callback".into(),
            )
            .with_upstream_oauth_managers(managers)
            .with_personal_oauth_return_origins(vec!["https://vml.example".into()]),
        );
        manager.replace_config_for_tests(vec![config]).await;
        let request = || {
            json!({
                "action": "gateway.oauth.authorize",
                "params": {"upstream": "personal"}
            })
        };

        let read_only = gateway_routes_with_auth_context_and_platform_role(
            Arc::clone(&manager),
            read_only_auth_context(),
            false,
        )
        .await;
        let denied = post_gateway_routes(read_only, request()).await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert!(provider.received_requests().await.unwrap().is_empty());

        let forged = gateway_routes_with_auth_context_and_platform_role(
            Arc::clone(&manager),
            manage_auth_context("personal-user"),
            false,
        )
        .await;
        let rejected = post_gateway_routes(
            forged,
            json!({
                "action": "gateway.oauth.authorize",
                "params": {"upstream": "personal", "subject": "forged-subject"}
            }),
        )
        .await;
        assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(provider.received_requests().await.unwrap().is_empty());

        let admin =
            gateway_routes_with_auth_context(Arc::clone(&manager), admin_auth_context()).await;
        let shared = post_gateway_routes(admin, request()).await;
        assert_eq!(shared.status(), StatusCode::FORBIDDEN);
        assert!(provider.received_requests().await.unwrap().is_empty());

        // An ordinary caller with a manage transport scope authorizes only its
        // own personal credential.
        let personal = gateway_routes_with_auth_context_and_platform_role(
            Arc::clone(&manager),
            manage_auth_context("personal-user"),
            false,
        )
        .await;
        let allowed = post_gateway_routes(personal, request()).await;
        assert_eq!(allowed.status(), StatusCode::OK);
        let state = authorization_state(allowed).await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        assert_eq!(
            store
                .find_upstream_oauth_state_owner(&state, now)
                .await
                .expect("state owner"),
            Some(("personal".into(), "personal-user".into()))
        );
        assert!(!provider.received_requests().await.unwrap().is_empty());

        // Durable platform role and transport scope are independent axes. A
        // platform administrator using `lab` remains caller-scoped here.
        let platform = gateway_routes_with_auth_context_and_platform_role(
            Arc::clone(&manager),
            manage_auth_context("platform-user"),
            true,
        )
        .await;
        let platform_allowed = post_gateway_routes(platform, request()).await;
        assert_eq!(platform_allowed.status(), StatusCode::OK);
        let platform_state = authorization_state(platform_allowed).await;
        assert_ne!(platform_state, state);
        assert_eq!(
            store
                .find_upstream_oauth_state_owner(&platform_state, now)
                .await
                .expect("platform state owner"),
            Some(("personal".into(), "platform-user".into()))
        );
        assert_eq!(
            store
                .find_upstream_oauth_state_return_to(&state, now)
                .await
                .expect("return lookup"),
            None,
            "authorize without return_to stores no destination"
        );

        // A browser return destination must sit on a configured origin; it is
        // refused before the authorization server is contacted.
        let requests_before = provider.received_requests().await.unwrap().len();
        for rejected in [
            "https://evil.example/",
            "http://vml.example/",
            "https://vml.example.evil.example/",
        ] {
            let routes = gateway_routes_with_auth_context_and_platform_role(
                Arc::clone(&manager),
                manage_auth_context("personal-user"),
                false,
            )
            .await;
            let response = post_gateway_routes(
                routes,
                json!({
                    "action": "gateway.oauth.authorize",
                    "params": {"upstream": "personal", "return_to": rejected}
                }),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{rejected}"
            );
        }
        assert_eq!(
            provider.received_requests().await.unwrap().len(),
            requests_before
        );

        let routes = gateway_routes_with_auth_context_and_platform_role(
            Arc::clone(&manager),
            manage_auth_context("personal-user"),
            false,
        )
        .await;
        let returning = post_gateway_routes(
            routes,
            json!({
                "action": "gateway.oauth.authorize",
                "params": {"upstream": "personal", "return_to": "https://vml.example/after?x=1"}
            }),
        )
        .await;
        assert_eq!(returning.status(), StatusCode::OK);
        let returning_state = authorization_state(returning).await;
        assert_eq!(
            store
                .find_upstream_oauth_state_return_to(&returning_state, now)
                .await
                .expect("return lookup")
                .as_deref(),
            Some("https://vml.example/after?x=1")
        );
        assert_eq!(
            store
                .find_upstream_oauth_state_owner(&returning_state, now)
                .await
                .expect("state owner"),
            Some(("personal".into(), "personal-user".into()))
        );
    }

    // ── Request helpers ──────────────────────────────────────────────────────

    async fn post_gateway(app: Router, body: serde_json::Value) -> axum::response::Response {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/gateway")
                .header(header::CONTENT_TYPE, "application/json")
                // Include the static bearer token so the auth middleware passes.
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
    }

    async fn authorization_state(response: axum::response::Response) -> String {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
        let authorization = url::Url::parse(
            payload["authorization_url"]
                .as_str()
                .expect("authorization url"),
        )
        .expect("authorization url parses");
        authorization
            .query_pairs()
            .find(|(key, _)| key == "state")
            .expect("state parameter")
            .1
            .into_owned()
    }

    /// Post to /v1/gateway as admin (bearer token + lab:admin AuthContext injected).
    async fn post_gateway_as_admin(
        manager: Arc<GatewayManager>,
        body: serde_json::Value,
    ) -> axum::response::Response {
        let app = test_app_with_auth_context(manager, admin_auth_context()).await;
        post_gateway(app, body).await
    }

    async fn get_gateway_actions(app: Router) -> axum::response::Response {
        app.oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/gateway/actions")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response")
    }

    // ── T1: Security posture tests ───────────────────────────────────────────

    /// T1 (Critical): when auth IS configured, a request arriving with NO
    /// AuthContext (no bearer token, no session) must be DENIED on all admin
    /// gateway actions — not silently allowed.
    #[tokio::test]
    async fn gateway_admin_actions_refused_when_no_auth_context_present() {
        // App has bearer auth configured (gateway IS mounted), but the request
        // carries no Authorization header → no AuthContext in extensions.
        let app = test_app().await;

        for action in [
            "gateway.list",
            "gateway.get",
            "gateway.status",
            "gateway.add",
            "gateway.reload",
            "gateway.oauth.probe",
            "gateway.mcp.cleanup",
            "gateway.service_config.get",
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/gateway")
                        .header(header::CONTENT_TYPE, "application/json")
                        // No Authorization header → no AuthContext
                        .body(Body::from(
                            json!({
                                "action": action,
                                "params": {
                                    "confirm": true,
                                    "name": "fixture",
                                    "spec": {"name": "fixture", "url": "https://fixture.example.com/mcp"}
                                }
                            })
                            .to_string(),
                        ))
                        .expect("request"),
                )
                .await
                .expect("response");
            // Bearer auth middleware rejects unauthenticated requests before the
            // gateway handler, so we accept either 401 (middleware) or 403 (handler).
            let status = response.status();
            assert!(
                status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
                "action `{action}` with no auth should be 401 or 403, got {status}"
            );
        }
    }

    /// T1: /v1/gateway must NOT be mounted when auth is not configured.
    #[tokio::test]
    async fn gateway_routes_not_mounted_when_auth_not_configured() {
        // Build a router with NO bearer token and NO OAuth state → needs_auth=false
        let state =
            AppState::from_registry(build_default_registry()).with_gateway_manager(test_manager());
        let app = build_router_with_bearer(state, None, None);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/gateway")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"action": "gateway.list", "params": {}}).to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");

        // Route is not mounted → 404 or 405, never 200.
        assert_ne!(
            response.status(),
            StatusCode::OK,
            "/v1/gateway must not be accessible when auth is not configured"
        );
        assert!(
            response.status() == StatusCode::NOT_FOUND
                || response.status() == StatusCode::METHOD_NOT_ALLOWED,
            "expected 404/405 when gateway not mounted, got {}",
            response.status()
        );
    }

    #[tokio::test]
    async fn trusted_outer_auth_mounts_gateway_without_bearer_middleware() {
        let state = authorized_test_state(test_manager()).await;
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .expect("static bearer identity");
        let app = build_router_with_external_auth(state, None, None, None, &[], true)
            .layer(Extension(admin_auth_context()))
            .layer(Extension(identity));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/gateway")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"action": "gateway.list", "params": {}}).to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::OK);
    }

    // ── T5: Catalog-parametric scope test ───────────────────────────────────

    /// T5: every gateway action that has requires_admin=true must return FORBIDDEN
    /// on the API surface when the caller has only lab:read scope.
    #[tokio::test]
    async fn gateway_admin_actions_require_admin_scope_on_api() {
        let admin_actions: Vec<&str> = crate::dispatch::gateway::ACTIONS
            .iter()
            .filter(|spec| spec.requires_admin)
            .map(|spec| spec.name)
            .collect();

        assert!(
            !admin_actions.is_empty(),
            "no gateway admin actions found in catalog — catalog bug"
        );

        let manager = test_manager();
        let app = gateway_routes_with_auth_context(manager, read_only_auth_context()).await;

        for action in admin_actions {
            let response = post_gateway_routes(
                app.clone(),
                json!({
                    "action": action,
                    "params": {
                        "confirm": true,
                        "name": "fixture",
                        "upstream": "fixture",
                        "service": "gateway-alpha",
                        "url": "https://fixture.example.com/mcp",
                        "spec": {"name":"fixture","url":"https://fixture.example.com/mcp"}
                    }
                }),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "action `{action}` should require lab:admin scope on API"
            );
        }
    }

    #[tokio::test]
    async fn resource_lease_api_returns_typed_document_for_admin() {
        let registry = labby_auth::resource_registry::ResourceRegistry::new();
        let manager = Arc::new(
            test_gateway_manager(
                std::env::temp_dir().join("labby-resource-lease-api.toml"),
                GatewayRuntimeHandle::default(),
            )
            .with_resource_registry(registry),
        );
        let app = gateway_routes_with_auth_context(manager, admin_auth_context()).await;
        let response = post_gateway_routes(
            app,
            json!({
                "action": "gateway.oauth.resource_lease.create",
                "params": {
                    "resource": "https://proxy.example:53147/mcp",
                    "scopes": ["mcp:read"],
                    "ttl_secs": 120,
                    "owner": "api-test"
                }
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        let lease: labby_auth::resource_registry::ResourceLease =
            serde_json::from_slice(&body).unwrap();
        assert_eq!(lease.resource, "https://proxy.example:53147/mcp");
        assert_eq!(lease.scopes, vec!["mcp:read"]);
        assert_ne!(lease.id, "");
    }

    /// T5 (MCP surface): every gateway action that has requires_admin=true is
    /// correctly identified by `builtin_action_requires_admin` in mcp/context.rs.
    #[test]
    fn gateway_catalog_requires_admin_matches_mcp_context_gate() {
        use std::future::Future;

        use crate::mcp::context::builtin_action_requires_admin;
        use crate::registry::RegisteredService;

        fn noop_dispatch(
            _: String,
            _: serde_json::Value,
        ) -> std::pin::Pin<
            Box<
                dyn Future<Output = Result<serde_json::Value, crate::dispatch::error::ToolError>>
                    + Send,
            >,
        > {
            Box::pin(async { Ok(serde_json::Value::Null) })
        }

        let entry = RegisteredService {
            name: "gateway",
            description: "Gateway",
            category: "bootstrap",
            kind: crate::registry::RegisteredServiceKind::BootstrapOperator,
            status: "available",
            actions: crate::dispatch::gateway::ACTIONS,
            dispatch: noop_dispatch,
        };

        for spec in crate::dispatch::gateway::ACTIONS {
            let catalog_says = spec.requires_admin;
            let mcp_says = builtin_action_requires_admin(&entry, spec.name);
            assert_eq!(
                catalog_says, mcp_says,
                "mismatch for `{}`: catalog.requires_admin={catalog_says} but mcp gate={mcp_says}",
                spec.name
            );
        }
    }

    // ── Existing functional tests (updated for authenticated app) ────────────

    #[tokio::test]
    async fn gateway_list_route_exists() {
        let response =
            post_gateway_as_admin(test_manager(), json!({"action":"gateway.list","params":{}}))
                .await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn gateway_http_list_and_detail_preserve_unknown_credential_observation() {
        let manager = test_manager();
        let upstream: UpstreamConfig = serde_json::from_value(json!({
            "name": "cold-oauth", "url": "http://127.0.0.1:9/mcp",
            "oauth": {"mode":"authorization_code_pkce", "registration":{"strategy":"preregistered", "client_id":"fixture"}}
        })).expect("OAuth fixture config");
        manager.replace_config_for_tests(vec![upstream]).await;
        for (action, params) in [
            ("gateway.list", json!({})),
            ("gateway.server.get", json!({"id":"cold-oauth"})),
        ] {
            let response =
                post_gateway_as_admin(manager.clone(), json!({"action":action,"params":params}))
                    .await;
            assert_eq!(response.status(), StatusCode::OK, "{action}");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            let payload: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
            let row = if action == "gateway.list" {
                &payload[0]
            } else {
                &payload
            };
            let observation = &row["capability_observation"];
            assert_eq!(observation["scope"], "credential", "{action}: {payload}");
            assert_eq!(observation["tools"]["state"], "unknown", "{action}");
            assert!(observation["tools"]["discovered"].is_null(), "{action}");
            assert!(observation["tools"]["exposed"].is_null(), "{action}");
        }
    }

    #[tokio::test]
    #[cfg(feature = "proxy-testkit")]
    #[allow(clippy::disallowed_methods)] // Mock upstream descriptors, not Labby-owned tools.
    async fn gateway_http_scoped_counts_and_inventory_use_installation_credential() {
        let upstream: UpstreamConfig = serde_json::from_value(json!({
            "name":"warm-oauth", "url":"http://127.0.0.1:9/mcp",
            "expose_tools": (0..90).map(|index| format!("tool-{index}")).collect::<Vec<_>>(),
            "oauth":{"mode":"authorization_code_pkce","registration":{"strategy":"preregistered","client_id":"fixture"}}
        })).expect("OAuth config");
        let pool = Arc::new(labby_gateway::upstream::pool::UpstreamPool::new());
        for (subject, count) in [
            (crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT, 91),
            ("another-person", 7),
        ] {
            pool.install_test_subject_tools_for_upstream(
                &upstream,
                subject,
                (0..count)
                    .map(|index| {
                        rmcp::model::Tool::new(
                            format!("tool-{index}"),
                            "fixture",
                            Arc::new(serde_json::Map::new()),
                        )
                    })
                    .collect(),
            )
            .await;
        }
        let runtime = GatewayRuntimeHandle::default();
        runtime.swap(Some(pool)).await;
        let manager = Arc::new(test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ));
        manager.replace_config_for_tests(vec![upstream]).await;
        for (action, params) in [
            ("gateway.list", json!({})),
            ("gateway.server.get", json!({"id":"warm-oauth"})),
            ("gateway.discovered_tools", json!({"name":"warm-oauth"})),
        ] {
            let response =
                post_gateway_as_admin(manager.clone(), json!({"action":action,"params":params}))
                    .await;
            assert_eq!(response.status(), StatusCode::OK, "{action}");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            let payload: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
            if action == "gateway.discovered_tools" {
                assert_eq!(
                    payload.as_array().expect("tools").len(),
                    91,
                    "installation inventory must not use another person's catalog"
                );
                assert_eq!(
                    payload
                        .as_array()
                        .expect("tools")
                        .iter()
                        .filter(|row| row["exposed"] == true)
                        .count(),
                    90
                );
            } else {
                let row = if action == "gateway.list" {
                    &payload[0]
                } else {
                    &payload
                };
                assert_eq!(
                    row["capability_observation"]["scope"], "credential",
                    "{action}"
                );
                assert_eq!(
                    row["capability_observation"]["tools"]["state"], "known",
                    "{action}"
                );
                assert_eq!(
                    row["capability_observation"]["tools"]["discovered"], 91,
                    "{action}"
                );
                assert_eq!(
                    row["capability_observation"]["tools"]["exposed"], 90,
                    "{action}"
                );
            }
            assert!(!payload.to_string().contains("another-person"));
        }
    }

    #[tokio::test]
    async fn gateway_code_mode_mcp_ui_update_persists_via_api() {
        let _guard = crate::config::process_code_mode_test_guard();
        let (manager, path) = test_manager_with_path();
        manager
            .seed_config_unchecked_for_tests(
                LabConfig {
                    code_mode: crate::config::CodeModeConfig {
                        mcp_ui_enabled: true,
                        ..crate::config::CodeModeConfig::default()
                    },
                    ..LabConfig::default()
                }
                .to_gateway_config(),
            )
            .await;
        assert!(manager.code_mode_app_state().is_enabled());

        let response = post_gateway_as_admin(
            Arc::clone(&manager),
            json!({
                "action": "gateway.code_mode.set",
                "params": {
                    "mcp_ui_enabled": false,
                    "search_sources": ["team_depot"],
                    "search_kinds": ["skill", "prompt"]
                }
            }),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(payload["mcp_ui_enabled"], false);
        assert_eq!(payload["search"]["sources"], json!(["team_depot"]));
        assert_eq!(payload["search"]["kinds"], json!(["skill", "prompt"]));
        assert!(!manager.code_mode_app_state().is_enabled());
        assert!(!manager.code_mode_config().await.mcp_ui_enabled);

        let persisted = load_gateway_config(&path).expect("load persisted gateway config");
        assert!(!persisted.code_mode.mcp_ui_enabled);
        assert_eq!(
            serde_json::to_value(&persisted.code_mode.search).expect("search policy"),
            payload["search"]
        );

        let restarted = Arc::new(test_gateway_manager(path, GatewayRuntimeHandle::default()));
        restarted
            .seed_config_unchecked_for_tests(persisted.to_gateway_config())
            .await;
        assert!(!restarted.code_mode_app_state().is_enabled());
        assert!(!restarted.code_mode_config().await.mcp_ui_enabled);
        assert_eq!(
            serde_json::to_value(&restarted.code_mode_config().await.search)
                .expect("restarted search policy"),
            payload["search"]
        );
    }

    #[tokio::test]
    async fn gateway_sensitive_actions_require_admin_when_authenticated() {
        let app = gateway_routes_with_auth_context(test_manager(), read_only_auth_context()).await;

        for action in [
            "gateway.list",
            "gateway.status",
            "gateway.service_config.get",
            "gateway.add",
            "gateway.reload",
            "gateway.oauth.probe",
            "gateway.mcp.cleanup",
        ] {
            let response = post_gateway_routes(
                app.clone(),
                json!({
                    "action": action,
                    "params": {
                        "confirm": true,
                        "service": "gateway-alpha",
                        "url": "https://fixture.example.com/mcp",
                        "name": "fixture-http",
                        "spec": {"name":"fixture-http","url":"https://fixture.example.com/mcp"}
                    }
                }),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{action}");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
            assert_eq!(payload["kind"], "forbidden", "{action}");
        }
    }

    #[tokio::test]
    async fn gateway_list_returns_stale_virtual_server_warning() {
        let manager = test_manager();
        manager
            .seed_config_unchecked_for_tests(
                LabConfig {
                    virtual_servers: vec![VirtualServerConfig {
                        id: "stale-service".to_string(),
                        service: "missing-service".to_string(),
                        enabled: true,
                        surfaces: VirtualServerSurfacesConfig {
                            mcp: true,
                            ..VirtualServerSurfacesConfig::default()
                        },
                        mcp_policy: None,
                    }],
                    ..LabConfig::default()
                }
                .to_gateway_config(),
            )
            .await;

        let response =
            post_gateway_as_admin(manager, json!({"action":"gateway.list","params":{}})).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(payload[0]["id"], "stale-service");
        assert_eq!(payload[0]["warnings"][0]["code"], "unknown_service");
    }

    #[tokio::test]
    async fn gateway_reload_quarantines_stale_virtual_server_before_list() {
        let (manager, path) = test_manager_with_path();
        write_gateway_config(
            &path,
            &LabConfig {
                virtual_servers: vec![VirtualServerConfig {
                    id: "stale-service".to_string(),
                    service: "missing-service".to_string(),
                    enabled: true,
                    surfaces: VirtualServerSurfacesConfig {
                        mcp: true,
                        ..VirtualServerSurfacesConfig::default()
                    },
                    mcp_policy: None,
                }],
                ..LabConfig::default()
            },
        )
        .expect("write config");
        let app = test_app_with_auth_context(manager.clone(), admin_auth_context()).await;

        let reloaded = post_gateway(
            app.clone(),
            json!({"action":"gateway.reload","params":{"confirm":true}}),
        )
        .await;
        assert_eq!(reloaded.status(), StatusCode::OK);

        let listed = post_gateway(app, json!({"action":"gateway.list","params":{}})).await;
        assert_eq!(listed.status(), StatusCode::OK);
        let body = axum::body::to_bytes(listed.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(payload.as_array().expect("array").len(), 0);

        let migrated = load_gateway_config(&path).expect("load migrated config");
        assert_eq!(migrated.virtual_servers, Vec::<VirtualServerConfig>::new());
        assert_eq!(migrated.quarantined_virtual_servers.len(), 1);
        assert_eq!(migrated.quarantined_virtual_servers[0].id, "stale-service");
    }

    #[tokio::test]
    async fn gateway_get_returns_not_found_for_missing_gateway() {
        let response = post_gateway_as_admin(
            test_manager(),
            json!({"action":"gateway.get","params":{"name":"fixture-http"}}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[derive(Clone, Default)]
    struct StdioProbeEvents {
        spawned: Arc<std::sync::atomic::AtomicBool>,
        negotiation_failed: Arc<std::sync::atomic::AtomicBool>,
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StdioProbeEvents {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct Actions<'a>(&'a StdioProbeEvents);
            impl tracing::field::Visit for Actions<'_> {
                fn record_debug(
                    &mut self,
                    _field: &tracing::field::Field,
                    _value: &dyn std::fmt::Debug,
                ) {
                }
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "action" {
                        let flag = match value {
                            "upstream.spawn.started" => &self.0.spawned,
                            "upstream.protocol.discovery_failed" => &self.0.negotiation_failed,
                            _ => return,
                        };
                        flag.store(true, Ordering::SeqCst);
                    }
                }
            }
            event.record(&mut Actions(self));
        }
    }

    #[tokio::test]
    async fn gateway_test_accepts_proposed_spec() {
        use tracing::instrument::WithSubscriber as _;
        use tracing_subscriber::prelude::*;

        // The test executable is always available; its help text deliberately
        // fails MCP negotiation without depending on PATH's echo or a shell.
        let command = std::env::current_exe().expect("test executable");
        let events = StdioProbeEvents::default();
        let subscriber = tracing_subscriber::registry().with(events.clone());
        let response = post_gateway_as_admin(
            test_manager(),
            json!({
                "action":"gateway.test",
                "params":{"confirm":true,"spec":{"name":"fixture-stdio","command":command,"args":["--help"]}}
            }),
        )
        .with_subscriber(subscriber)
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            events.spawned.load(Ordering::SeqCst),
            "probe must spawn its child"
        );
        assert!(
            events.negotiation_failed.load(Ordering::SeqCst),
            "probe must exercise SDK negotiation, not an earlier configuration failure"
        );
    }

    #[test]
    fn gateway_test_api_completes_with_one_mib_serving_stack() {
        // Exercise the handler and scoped dispatcher together, rather than
        // inferring serving-stack safety from a child future's size.
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(gateway_test_accepts_proposed_spec)
            .unwrap()
            .join()
            .unwrap();
    }

    #[tokio::test]
    async fn atomic_gateway_save_api_rejects_selected_team_before_effects() {
        let (manager, path) = test_manager_with_path();
        let app = gateway_routes_with_auth_context(manager.clone(), admin_auth_context()).await;
        let response = app.oneshot(Request::builder().method("POST").uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-labby-team-id", "alpha")
            .body(Body::from(json!({"action":"gateway.add","params":{
                "spec":{"name":"must-not-install","url":"https://example.test/mcp"},
                "protected_route":{"operation":"upsert","route":{
                    "name":"route","enabled":true,"public_host":"mcp.example.test","public_path":"/route",
                    "backend_url":"https://example.test/mcp","backend_mcp_path":"/mcp","scopes":["mcp:read"]
                }}
            }}).to_string())).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let error: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(error["kind"], "invalid_param", "{error}");
        assert!(error["message"].as_str().unwrap().contains("Team"));
        assert!(manager.current_config().await.upstream.is_empty());
        assert!(!path.exists());
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn gateway_add_update_remove_reload_routes_exist() {
        let manager = test_manager();
        let app = test_app_with_auth_context(manager, admin_auth_context()).await;

        let added = post_gateway(app.clone(), json!({
            "action":"gateway.add",
            "params":{"confirm":true,"spec":{"name":"fixture-http","url":"https://fixture.example.com/mcp","bearer_token_env":"FIXTURE_HTTP_TOKEN"}}
        }))
        .await;
        assert_eq!(added.status(), StatusCode::OK);

        let updated = post_gateway(
            app.clone(),
            json!({
                "action":"gateway.update",
                "params":{"confirm":true,"name":"fixture-http","patch":{"proxy_resources":true}}
            }),
        )
        .await;
        assert_eq!(updated.status(), StatusCode::OK);

        let removed = post_gateway(
            app.clone(),
            json!({"action":"gateway.remove","params":{"confirm":true,"name":"fixture-http"}}),
        )
        .await;
        assert_eq!(removed.status(), StatusCode::OK);

        let reloaded = post_gateway(
            app,
            json!({"action":"gateway.reload","params":{"confirm":true}}),
        )
        .await;
        assert_eq!(reloaded.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn gateway_client_config_get_route_matches_advertised_action() {
        let manager = test_manager();
        manager
            .replace_config_for_tests(vec![UpstreamConfig {
                secret_env: Default::default(),
                display_name: None,
                lifecycle: None,
                enabled: true,
                name: "fixture-http".to_string(),
                url: Some("https://fixture.example.com/mcp".to_string()),
                transport: None,
                socket_path: None,
                headers: Default::default(),
                headers_env: Default::default(),
                bearer_token_env: Some("FIXTURE_HTTP_TOKEN".to_string()),
                command: None,
                args: Vec::new(),
                env: std::collections::BTreeMap::new(),
                proxy_resources: false,
                proxy_prompts: false,
                expose_tools: None,
                expose_resources: None,
                expose_prompts: None,
                proxy_skills: false,
                proxy_apps: false,
                expose_skills: None,
                code_mode_hint: None,
                oauth: None,
                imported_from: None,
                priority: 1.0,
            }])
            .await;

        let response = post_gateway_as_admin(
            manager,
            json!({"action":"gateway.client_config.get","params":{"name":"fixture-http"}}),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(payload["name"], "fixture-http");
        assert_eq!(payload["type"], "http");
        assert_eq!(payload["url"], "https://fixture.example.com/mcp");
    }

    #[tokio::test]
    async fn gateway_routes_do_not_require_destructive_confirm_under_data_loss_definition() {
        let manager = test_manager();
        let app = test_app_with_auth_context(manager, admin_auth_context()).await;
        let response = post_gateway(
            app,
            json!({
                "action":"gateway.add",
                "params":{"spec":{"name":"fixture-http","url":"http://127.0.0.1:9001","bearer_token_env":"FIXTURE_HTTP_TOKEN"}}
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn gateway_actions_endpoint_is_registered() {
        let response = get_gateway_actions(test_app().await).await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    async fn post_tool_browser(
        app: Router,
        path: &str,
        body: serde_json::Value,
    ) -> axum::response::Response {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
    }

    #[tokio::test]
    async fn dedicated_admin_routes_reject_revoked_roles_and_missing_identity() {
        let cases = [
            ("POST", "/codemode/tools/search", json!({"query":"ping"})),
            (
                "POST",
                "/codemode/tools/describe",
                json!({"target":"alpha::ping"}),
            ),
            ("GET", "/oauth/upstreams", json!(null)),
            (
                "POST",
                "/oauth/probe",
                json!({"url":"https://fixture.invalid/mcp","confirm":true}),
            ),
            ("POST", "/oauth/start", json!({"upstream":"fixture"})),
            ("GET", "/oauth/status?upstream=fixture", json!(null)),
            ("POST", "/oauth/clear?upstream=fixture", json!(null)),
            (
                "POST",
                "/oauth/google/revoke",
                json!({"upstream":"fixture","confirm":true}),
            ),
        ];
        let mut failures = Vec::new();
        for denied_state in ["revoked", "disabled", "missing_identity"] {
            let auth = admin_auth_context();
            let identity = labby_auth::VerifiedIdentity::local_credential(
                labby_auth::Authenticator::StaticBearer,
                &auth.sub,
            )
            .unwrap();
            let state = authorized_test_state_for_identity(test_manager(), identity.clone()).await;
            if denied_state != "missing_identity" {
                let statement = if denied_state == "revoked" {
                    "UPDATE platform_administrators SET status='revoked', revoked_at=11"
                } else {
                    "UPDATE principals SET status='disabled'"
                };
                state
                    .access_runtime
                    .store()
                    .await
                    .unwrap()
                    .execute_test_statement(statement)
                    .await
                    .unwrap();
            }
            let app = super::routes(state.clone())
                .router
                .nest(
                    "/oauth",
                    crate::api::upstream_oauth::gateway_routes(state.clone()).router,
                )
                .layer(Extension(auth));
            let app = if denied_state == "missing_identity" {
                app
            } else {
                app.layer(Extension(identity))
            }
            .with_state(state);
            for (method, path, body) in &cases {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(*method)
                            .uri(*path)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                if response.status() != StatusCode::FORBIDDEN {
                    failures.push(format!(
                        "{denied_state}: {method} {path}: {}",
                        response.status()
                    ));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "dedicated routes bypassed durable authority: {failures:?}"
        );
    }

    #[tokio::test]
    async fn dedicated_oauth_clear_uses_current_role_and_preserves_denied_credentials() {
        use labby_auth::upstream::{encryption::load_key, manager::UpstreamOauthManager};

        let directory = tempfile::tempdir().unwrap();
        let store = labby_auth::sqlite::SqliteStore::open(directory.path().join("auth.db"))
            .await
            .unwrap();
        let config: UpstreamConfig = serde_json::from_value(json!({
            "name": "fixture", "enabled": true, "url": "https://fixture.invalid/mcp",
            "oauth": {"mode": "authorization_code_pkce", "registration": {"strategy": "dynamic"}}
        }))
        .unwrap();
        let key = load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        let redirect_uri = "https://lab.example/auth/upstream/callback".to_string();
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert(
            "fixture".into(),
            UpstreamOauthManager::new(
                store.clone(),
                key.clone(),
                config.clone(),
                redirect_uri.clone(),
            ),
        );
        let manager = Arc::new(
            test_gateway_manager(
                directory.path().join("gateway.toml"),
                GatewayRuntimeHandle::default(),
            )
            .with_oauth_resources(store.clone(), key, redirect_uri)
            .with_upstream_oauth_managers(managers),
        );
        manager.replace_config_for_tests(vec![config]).await;
        let subject = crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
        // Clear never decrypts this row: it must retain every byte on denial
        // and remove the shared identity only after current durable admission.
        store
            .upsert_upstream_oauth_credentials(labby_auth::types::UpstreamOauthCredentialRow {
                upstream_name: "fixture".into(),
                subject: subject.into(),
                client_id: "fixture-client".into(),
                granted_scopes_json: "[]".into(),
                token_blob: vec![1, 2, 3],
                token_blob_nonce: vec![4, 5, 6],
                token_received_at: 1,
                access_token_expires_at: i64::MAX,
                refresh_token_present: true,
            })
            .await
            .unwrap();
        let auth = admin_auth_context();
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            &auth.sub,
        )
        .unwrap();
        let state = authorized_test_state_for_identity(manager, identity.clone()).await;
        let access = state.access_runtime.store().await.unwrap();
        access
            .execute_test_statement(
                "UPDATE platform_administrators SET status='revoked', revoked_at=11",
            )
            .await
            .unwrap();
        let app = crate::api::upstream_oauth::gateway_routes(state.clone())
            .router
            .layer(Extension(auth))
            .layer(Extension(identity))
            .with_state(state);
        let request = || {
            Request::builder()
                .method("POST")
                .uri("/clear?upstream=fixture")
                .body(Body::empty())
                .unwrap()
        };

        let denied = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let retained = store
            .find_upstream_oauth_credentials("fixture", subject)
            .await
            .unwrap()
            .expect("denied clear preserves credentials");
        assert_eq!(retained.token_blob, [1, 2, 3]);
        assert_eq!(retained.token_blob_nonce, [4, 5, 6]);
        assert!(retained.refresh_token_present);

        access
            .execute_test_statement(
                "UPDATE platform_administrators SET status='active', revoked_at=NULL",
            )
            .await
            .unwrap();
        let listed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/upstreams")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        let payload: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(listed.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(payload, json!([{"name": "fixture"}]));
        let allowed = app.oneshot(request()).await.unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        assert!(
            store
                .find_upstream_oauth_credentials("fixture", subject)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn api_admin_tool_browser_requires_exact_admin_scope() {
        let read = gateway_routes_with_auth_context(test_manager(), read_only_auth_context()).await;
        let response =
            post_tool_browser(read, "/codemode/tools/search", json!({"query":"issues"})).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let admin = gateway_routes_with_auth_context(test_manager(), admin_auth_context()).await;
        let response =
            post_tool_browser(admin, "/codemode/tools/search", json!({"query":"issues"})).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::REFERRER_POLICY).unwrap(),
            "no-referrer"
        );
    }

    #[tokio::test]
    async fn api_admin_tool_browser_rejects_authority_injection() {
        let admin = gateway_routes_with_auth_context(test_manager(), admin_auth_context()).await;
        let response = post_tool_browser(
            admin,
            "/codemode/tools/search",
            json!({"query":"issues", "scope": {}}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn api_admin_tool_describe_enforces_auth_validation_and_neutral_not_found() {
        let read = gateway_routes_with_auth_context(test_manager(), read_only_auth_context()).await;
        let forbidden = post_tool_browser(
            read,
            "/codemode/tools/describe",
            json!({"target":"alpha::ping"}),
        )
        .await;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        let admin = gateway_routes_with_auth_context(test_manager(), admin_auth_context()).await;
        let oversized = post_tool_browser(
            admin.clone(),
            "/codemode/tools/describe",
            json!({"target":"x".repeat(labby_codemode::TARGET_MAX_BYTES + 1)}),
        )
        .await;
        assert_eq!(oversized.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let unknown = post_tool_browser(
            admin,
            "/codemode/tools/describe",
            json!({"target":"alpha::missing"}),
        )
        .await;
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        let body = axum::body::to_bytes(unknown.into_body(), usize::MAX)
            .await
            .expect("body");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(payload["kind"], "unknown_tool");
    }

    #[test]
    fn unknown_tool_maps_to_not_found_for_private_describe() {
        use axum::response::IntoResponse;
        let response = crate::api::error::ApiError::new(crate::dispatch::error::ToolError::Sdk {
            sdk_kind: "unknown_tool".into(),
            message: "hidden".into(),
        })
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn team_policy_actions_reach_domain_authorization_without_admin_scope() {
        assert!(!gateway_action_requires_admin("gateway.loadout.list"));
        assert!(!gateway_action_requires_admin("gateway.loadout.add"));
        assert!(!gateway_action_requires_admin(
            "gateway.protected_route.remove"
        ));
        assert!(gateway_action_requires_admin("gateway.add"));
        assert!(gateway_action_requires_admin("gateway.oauth.clear"));
        assert!(gateway_action_requires_admin("gateway.unknown"));
        // The surface gate is exactly the catalog flag, which in turn is
        // exactly the domain authority class.
        for spec in crate::dispatch::gateway::ACTIONS {
            if matches!(
                spec.name,
                "help" | "schema" | "gateway.help" | "gateway.schema"
            ) {
                continue;
            }
            assert_eq!(
                gateway_action_requires_admin(spec.name),
                crate::access::gateway_transport_requires_admin(spec.name),
                "{}",
                spec.name
            );
        }
    }

    #[test]
    fn team_header_is_validated_not_silently_dropped() {
        let mut headers = HeaderMap::new();
        assert_eq!(super::selected_team_id(&headers).unwrap(), None);
        headers.insert("x-labby-team-id", HeaderValue::from_static("alpha"));
        assert_eq!(super::selected_team_id(&headers).unwrap(), Some("alpha"));
        headers.insert("x-labby-team-id", HeaderValue::from_static("   "));
        assert_eq!(
            super::selected_team_id(&headers).unwrap_err().kind(),
            "invalid_param"
        );
        headers.insert(
            "x-labby-team-id",
            HeaderValue::from_bytes(b"t\xc3\xa9am").unwrap(),
        );
        let error = super::selected_team_id(&headers).unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
        assert!(error.to_string().contains("x-labby-team-id"));
    }

    /// B-C1: an administrator with a Team selected must still see the whole
    /// platform-scoped response; only Team-scoped policy is namespaced.
    #[test]
    fn team_projection_filter_is_gated_on_team_scoped_actions() {
        assert!(crate::dispatch::gateway::team_scoped_gateway_action(
            "gateway.loadout.list"
        ));
        assert!(!crate::dispatch::gateway::team_scoped_gateway_action(
            "gateway.list"
        ));
        let mut platform = json!({"upstreams": [{"name": "github"}, {"name": "team:alpha:x"}]});
        let expected = platform.clone();
        if crate::dispatch::gateway::team_scoped_gateway_action("gateway.list") {
            crate::access::filter_team_gateway_projection(Some("alpha"), &mut platform);
        }
        assert_eq!(platform, expected);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn gateway_http_fences_revocation_during_discovery() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
        let provider = MockServer::start().await;
        let entered = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let responder_entered = entered.clone();
        let responder_gate = gate.clone();
        let response = ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": format!("{}/mcp", provider.uri()),
            "authorization_endpoint": format!("{}/authorize", provider.uri()),
            "token_endpoint": format!("{}/token", provider.uri()),
            "code_challenge_methods_supported": ["S256"]
        }));
        Mock::given(method("GET"))
            .respond_with(move |_: &wiremock::Request| {
                responder_entered.notify_one();
                let (lock, ready) = &*responder_gate;
                let released = lock.lock().unwrap();
                let (released, timeout) = ready
                    .wait_timeout_while(released, std::time::Duration::from_secs(5), |released| {
                        !*released
                    })
                    .unwrap();
                assert!(
                    *released && !timeout.timed_out(),
                    "authority test barrier was not released"
                );
                response.clone()
            })
            .mount(&provider)
            .await;
        let dir = tempfile::Builder::new()
            .prefix("labby-code-mode-oauth-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let store = labby_auth::sqlite::SqliteStore::open(dir.path().join("auth.db"))
            .await
            .unwrap();
        let config: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name": "personal", "enabled": true,
            "url": format!("{}/mcp", provider.uri()),
            "oauth": {"mode": "authorization_code_pkce", "registration": {
                "strategy": "preregistered", "client_id": "fixture"
            }}
        }))
        .unwrap();
        let key = crate::oauth::upstream::encryption::load_key(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        )
        .unwrap();
        let callback = "https://lab.example.com/auth/upstream/callback";
        let oauth = labby_auth::upstream::manager::UpstreamOauthManager::new(
            store.clone(),
            key.clone(),
            config.clone(),
            callback.into(),
        );
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert("personal".to_owned(), oauth);
        let manager = test_gateway_manager(dir.path().join("lab.toml"), Default::default())
            .with_oauth_resources(store.clone(), key, callback.into())
            .with_upstream_oauth_managers(managers);
        manager.replace_config_for_tests(vec![config]).await;

        let manager = Arc::new(manager);
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "personal-user",
        )
        .unwrap();
        let state = authorized_test_state_for_identity(manager, identity.clone()).await;
        let access = state.access_runtime.clone();
        let app = super::routes(state.clone())
            .router
            .layer(Extension(manage_auth_context("personal-user")))
            .layer(Extension(identity))
            .with_state(state);
        let operation = tokio::spawn(async move {
            post_gateway_routes(
                app,
                json!({"action":"gateway.oauth.authorize", "params":{"upstream":"personal"}}),
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
            .await
            .unwrap();
        access
            .store()
            .await
            .unwrap()
            .execute_test_statement("UPDATE principals SET status='disabled', updated_at=12")
            .await
            .unwrap();
        {
            let (lock, ready) = &*gate;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), operation)
            .await
            .unwrap()
            .unwrap();
        assert!(!result.status().is_success());
        let body = axum::body::to_bytes(result.into_body(), usize::MAX)
            .await
            .unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(envelope["kind"], "authority_changed", "{envelope}");
        assert_eq!(envelope["original_kind"], "forbidden", "{envelope}");
        assert_eq!(envelope["action"], "gateway.oauth.authorize", "{envelope}");
        assert_eq!(envelope["side_effects"], "possible");
        assert_eq!(envelope["recovery"]["same_arguments"], "discouraged");
    }
}
