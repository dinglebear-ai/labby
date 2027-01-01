use axum::{
    extract::{Extension, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::api::error::ApiError;
use crate::api::extract::{Json, Query};
use crate::api::services::gateway::require_platform_authority;
use crate::api::state::AppState;
use crate::dispatch::agent_host::peers::Filed;
use crate::dispatch::error::ToolError;
use crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
use crate::dispatch::redact::redact_url;
use labby_auth::VerifiedIdentity;

mod browser;
pub(crate) mod sign_in;

pub fn gateway_routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    let mut descriptors = gateway_descriptors().into_iter();
    RouteGroup::empty()
        .route(descriptors.next().unwrap(), get(upstreams))
        .route(descriptors.next().unwrap(), post(probe))
        .route(descriptors.next().unwrap(), post(start))
        .route(descriptors.next().unwrap(), get(status))
        .route(descriptors.next().unwrap(), post(clear))
        .route(descriptors.next().unwrap(), post(revoke_google))
}

pub(crate) fn gateway_descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    [
        ("GET", "/upstreams", "upstreams"),
        ("POST", "/probe", "probe"),
        ("POST", "/start", "start"),
        ("GET", "/status", "status"),
        ("POST", "/clear", "clear"),
        ("POST", "/google/revoke", "revoke_google"),
    ]
    .into_iter()
    .map(|(method, path, handler)| {
        RouteDescriptor::new(method, path, handler, "upstream_oauth", RouteAuth::V1)
            .feature("gateway")
            .when("mounted only when the gateway manager is configured")
    })
    .collect()
}

pub fn browser_routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    let mut descriptors = browser_descriptors().into_iter();
    RouteGroup::empty()
        .route(descriptors.next().unwrap(), get(callback))
        .route(descriptors.next().unwrap(), get(result_page))
}

pub(crate) fn browser_descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new(
            "GET",
            "/auth/upstream/callback",
            "callback",
            "upstream_oauth",
            RouteAuth::Public,
        )
        .feature("gateway"),
        RouteDescriptor::new(
            "GET",
            "/gateway/oauth/result",
            "result_page",
            "upstream_oauth",
            RouteAuth::Public,
        )
        .feature("gateway"),
    ]
}

/// Route group for `/.well-known/oauth-client` — the CIMD metadata document.
///
/// Mounted unconditionally; returns 404 when upstream OAuth is not configured.
pub fn well_known_routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    RouteGroup::empty().route(
        well_known_descriptors().remove(0),
        get(oauth_client_metadata),
    )
}

pub(crate) fn well_known_descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new(
            "GET",
            "/.well-known/oauth-client",
            "oauth_client_metadata",
            "upstream_oauth",
            RouteAuth::Public,
        )
        .feature("gateway")
        .when("returns metadata only when upstream OAuth is configured"),
    ]
}

/// Serve the OAuth Client ID Metadata Document (RFC 9728 / MCP OAuth 2.1).
///
/// Authorization servers that support the Client ID Metadata Document approach
/// (e.g. Cloudflare MCP) fetch this document when they receive an authorization
/// request whose `client_id` is a URL. The lab server uses the URL of this
/// endpoint as its `client_id` for upstreams that do not support RFC 7591
/// dynamic client registration.
async fn oauth_client_metadata(State(state): State<AppState>) -> impl IntoResponse {
    let redirect_uri = state
        .gateway_manager
        .as_ref()
        .and_then(|m| m.oauth_redirect_uri());
    let Some(redirect_uri) = redirect_uri else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let client_id = url::Url::parse(&redirect_uri)
        .ok()
        .map(|mut u| {
            u.set_path("/.well-known/oauth-client");
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        })
        .unwrap_or_default();

    let doc = serde_json::json!({
        "client_id": client_id,
        "client_name": "lab",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "code_challenge_method": "S256"
    });

    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        Json(doc),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct ProbeRequest {
    url: String,
    #[serde(default)]
    upstream: Option<String>,
    confirm: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct StartRequest {
    upstream: String,
}

#[derive(Debug, Deserialize)]
struct StatusQuery {
    upstream: String,
}

#[derive(Debug, Deserialize)]
struct ClearQuery {
    upstream: String,
}

#[derive(Debug, Deserialize)]
struct GoogleRevokeRequest {
    upstream: String,
    confirm: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: String,
    iss: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
    /// Set by Labby itself while it moves a browser to its own session.
    labby_step: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResultQuery {
    upstream: String,
    status: String,
}

#[derive(Debug, Serialize)]
struct StartResponse {
    authorization_url: String,
}

#[derive(Debug, Serialize)]
struct UpstreamEntry {
    name: String,
}

async fn upstreams(
    State(state): State<AppState>,
    Extension(auth): Extension<crate::api::oauth::AuthContext>,
    identity: Option<Extension<VerifiedIdentity>>,
) -> Result<Json<Vec<UpstreamEntry>>, ApiError> {
    require_master(&state)?;
    require_admin_scope(&auth, "upstreams")?;
    let authority = require_platform_authority(
        &state,
        Some(&auth),
        identity.as_ref().map(|value| &value.0),
        "gateway.oauth.upstreams",
    )
    .await?;
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(|| ToolError::internal_message("gateway manager not wired"))?;
    authority.validate_before_external_effect().await?;
    let configs = manager.oauth_upstream_configs().await;
    authority.confirm_current_authority().await?;
    Ok(Json(
        configs
            .into_iter()
            .map(|c| UpstreamEntry { name: c.name })
            .collect(),
    ))
}

fn require_master(_state: &AppState) -> Result<(), ToolError> {
    Ok(())
}

fn require_admin_scope(
    auth: &crate::api::oauth::AuthContext,
    action: &str,
) -> Result<(), ToolError> {
    if auth.scopes.iter().any(|scope| scope == "lab:admin") {
        return Ok(());
    }

    tracing::warn!(
        surface = "api",
        service = "upstream_oauth",
        action,
        subject = %auth.sub,
        kind = "forbidden",
        "upstream oauth action rejected: lab:admin scope required"
    );
    Err(ToolError::Sdk {
        sdk_kind: "forbidden".to_string(),
        message: if action == "start" {
            format!(
                "upstream oauth `{action}` requires `lab:admin` scope. {}",
                crate::access::gateway_denial_message("gateway.oauth.start")
            )
        } else {
            format!("upstream oauth `{action}` requires `lab:admin` scope")
        },
    })
}

async fn callback_subject(
    state: &AppState,
    auth: Option<crate::api::oauth::AuthContext>,
    headers: &HeaderMap,
) -> Result<String, ToolError> {
    if let Some(auth) = auth {
        return Ok(auth.sub);
    }

    if let Some(auth_state) = state.oauth_state.as_ref()
        && let Some(session_id) =
            labby_auth::session::read_cookie(headers, &auth_state.config.session_cookie_name)
    {
        let session = auth_state
            .store
            .find_browser_session(&session_id)
            .await
            .map_err(|error| {
                ToolError::internal_message(format!("browser session lookup failed: {error}"))
            })?;
        if let Some(session) = session {
            return Ok(session.subject);
        }
    }

    Err(ToolError::Sdk {
        sdk_kind: "oauth_state_invalid".to_string(),
        message: "oauth_state_invalid: authenticated browser session required".to_string(),
    })
}

enum BrowserOwner {
    Same,
    Other,
    /// The linked Labby this sign-in was for has moved.
    AddressChanged,
}

/// Whether the browser belongs to SUBJECT, whose personal sign-in to UPSTREAM
/// it opened.
async fn browser_owner(
    state: &AppState,
    manager: &crate::dispatch::gateway::manager::GatewayManager,
    upstream: &str,
    subject: &str,
    auth: Option<crate::api::oauth::AuthContext>,
    headers: &HeaderMap,
) -> BrowserOwner {
    let same = match Filed::parse(subject) {
        Some(filed) => {
            let link = manager.upstream_config(upstream).await;
            if link.and_then(|config| config.url) != filed.url {
                return BrowserOwner::AddressChanged;
            }
            callback_identity(state, headers).await == Some((filed.issuer, filed.subject))
        }
        None => matches!(
            callback_subject(state, auth, headers).await,
            Ok(current) if current == subject
        ),
    };
    if same {
        BrowserOwner::Same
    } else {
        BrowserOwner::Other
    }
}

/// The login issuer and subject of the browser's own session.
async fn callback_identity(state: &AppState, headers: &HeaderMap) -> Option<(String, String)> {
    let auth_state = state.oauth_state.as_ref()?;
    let session_id =
        labby_auth::session::read_cookie(headers, &auth_state.config.session_cookie_name)?;
    let session = auth_state
        .store
        .find_bound_browser_session(&session_id)
        .await
        .inspect_err(|error| warn!(kind = error.kind(), "browser session lookup failed"))
        .ok()??;
    let identity = labby_auth::verified_browser_session_identity(
        &session.binding.identity_issuer,
        &session.value.subject,
        &auth_state.config,
    )
    .ok()?;
    match identity.principal_link() {
        labby_auth::PrincipalLink::External { issuer, subject } => {
            Some((issuer.clone(), subject.clone()))
        }
        labby_auth::PrincipalLink::LocalCredential { .. } => None,
    }
}

fn public_url(state: &AppState) -> Result<&url::Url, ToolError> {
    state
        .auth_config
        .as_ref()
        .and_then(|config| config.public_url.as_ref())
        .ok_or_else(|| {
            ToolError::internal_message("LABBY_PUBLIC_URL is required for upstream oauth")
        })
}

fn append_public_path(base: &url::Url, path: &str) -> Result<url::Url, ToolError> {
    let mut url = base.clone();
    let base_path = url.path().trim_end_matches('/');
    let path = path.trim_start_matches('/');
    let next = if base_path.is_empty() {
        format!("/{path}")
    } else {
        format!("{base_path}/{path}")
    };
    url.set_path(&next);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

async fn probe(
    State(state): State<AppState>,
    Extension(auth): Extension<crate::api::oauth::AuthContext>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(body): Json<ProbeRequest>,
) -> Result<Json<crate::dispatch::gateway::oauth::ProbeResult>, ApiError> {
    let started = std::time::Instant::now();
    require_master(&state)?;
    require_admin_scope(&auth, "probe")?;
    let authority = require_platform_authority(
        &state,
        Some(&auth),
        identity.as_ref().map(|value| &value.0),
        "gateway.oauth.probe",
    )
    .await?;
    if body.confirm != Some(true) {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "confirmation_required".to_string(),
            message: "set confirm=true to probe and prepare upstream oauth".to_string(),
        }));
    }
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(|| ToolError::internal_message("gateway manager not wired"))?;
    authority.validate_before_external_effect().await?;
    let result = crate::dispatch::gateway::oauth::probe_for_upstream(
        &manager,
        &body.url,
        body.upstream.as_deref(),
    )
    .await
    .inspect_err(|error| {
        warn!(
            surface = "api",
            service = "upstream_oauth",
            action = "probe",
            subject = %auth.sub,
            elapsed_ms = started.elapsed().as_millis(),
            kind = error.kind(),
            "upstream oauth probe failed"
        );
    })?;
    info!(
        surface = "api",
        service = "upstream_oauth",
        action = "probe",
        subject = %auth.sub,
        elapsed_ms = started.elapsed().as_millis(),
        url = %redact_url(&body.url),
        oauth_discovered = result.oauth_discovered,
        "upstream oauth probe completed"
    );
    #[cfg(all(test, feature = "proxy-testkit"))]
    authority_races::after_operation(&manager, "probe", None).await;
    authority.validate_after_external_effect().await?;
    Ok(Json(result))
}

async fn start(
    State(state): State<AppState>,
    Extension(auth): Extension<crate::api::oauth::AuthContext>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(body): Json<StartRequest>,
) -> Result<Json<StartResponse>, ApiError> {
    let started = std::time::Instant::now();
    require_master(&state)?;
    require_admin_scope(&auth, "start")?;
    let authority = require_platform_authority(
        &state,
        Some(&auth),
        identity.as_ref().map(|value| &value.0),
        "gateway.oauth.start",
    )
    .await?;
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(|| ToolError::internal_message("gateway manager not wired"))?;
    // Pre-flight: verify SQLite is configured before redirecting the user to
    // the authorization server. Without this check, a misconfigured deployment
    // sends the user off-site only to fail at the callback with "oauth sqlite
    // not configured" — after the user has already left the page.
    if manager.oauth_sqlite().is_none() {
        return Err(ApiError::new(ToolError::internal_message(
            "upstream OAuth not configured (missing SQLite store)",
        )));
    }
    authority.validate_before_external_effect().await?;
    let begin = crate::dispatch::gateway::oauth::begin_authorization(
        &manager,
        &body.upstream,
        SHARED_GATEWAY_OAUTH_SUBJECT,
    )
    .await
    .inspect_err(|error| {
        warn!(
            surface = "api",
            service = "upstream_oauth",
            action = "start",
            subject = %auth.sub,
            oauth_subject = SHARED_GATEWAY_OAUTH_SUBJECT,
            elapsed_ms = started.elapsed().as_millis(),
            kind = error.kind(),
            "upstream oauth start failed"
        );
    })?;
    info!(
        surface = "api",
        service = "upstream_oauth",
        action = "start",
        subject = %auth.sub,
        oauth_subject = SHARED_GATEWAY_OAUTH_SUBJECT,
        elapsed_ms = started.elapsed().as_millis(),
        upstream = %body.upstream,
        "upstream oauth authorization started"
    );
    #[cfg(all(test, feature = "proxy-testkit"))]
    authority_races::after_operation(&manager, "start", Some(begin.authorization_url.clone()))
        .await;
    authority.validate_after_external_effect().await?;
    Ok(Json(StartResponse {
        authorization_url: begin.authorization_url,
    }))
}

async fn status(
    State(state): State<AppState>,
    Query(query): Query<StatusQuery>,
    Extension(auth): Extension<crate::api::oauth::AuthContext>,
    identity: Option<Extension<VerifiedIdentity>>,
) -> Result<Json<crate::dispatch::gateway::oauth::UpstreamOauthStatusView>, ApiError> {
    let started = std::time::Instant::now();
    require_master(&state)?;
    require_admin_scope(&auth, "status")?;
    let authority = require_platform_authority(
        &state,
        Some(&auth),
        identity.as_ref().map(|value| &value.0),
        "gateway.oauth.status",
    )
    .await?;
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(|| ToolError::internal_message("gateway manager not wired"))?;
    authority.validate_before_external_effect().await?;
    let status = crate::dispatch::gateway::oauth::status(
        &manager,
        &query.upstream,
        SHARED_GATEWAY_OAUTH_SUBJECT,
    )
    .await
    .inspect_err(|error| {
        warn!(
            surface = "api",
            service = "upstream_oauth",
            action = "status",
            subject = %auth.sub,
            oauth_subject = SHARED_GATEWAY_OAUTH_SUBJECT,
            elapsed_ms = started.elapsed().as_millis(),
            kind = error.kind(),
            "upstream oauth status failed"
        );
    })?;
    info!(
        surface = "api",
        service = "upstream_oauth",
        action = "status",
        subject = %auth.sub,
        oauth_subject = SHARED_GATEWAY_OAUTH_SUBJECT,
        elapsed_ms = started.elapsed().as_millis(),
        upstream = %query.upstream,
        "upstream oauth status retrieved"
    );
    #[cfg(all(test, feature = "proxy-testkit"))]
    authority_races::after_operation(&manager, "status", None).await;
    authority.validate_after_external_effect().await?;
    Ok(Json(status))
}

async fn clear(
    State(state): State<AppState>,
    Query(query): Query<ClearQuery>,
    Extension(auth): Extension<crate::api::oauth::AuthContext>,
    identity: Option<Extension<VerifiedIdentity>>,
) -> impl IntoResponse {
    let started = std::time::Instant::now();
    if let Err(error) = require_master(&state) {
        return ApiError::new(error).into_response();
    }
    if let Err(error) = require_admin_scope(&auth, "clear") {
        return ApiError::new(error).into_response();
    }
    let authority = match require_platform_authority(
        &state,
        Some(&auth),
        identity.as_ref().map(|value| &value.0),
        "gateway.oauth.clear",
    )
    .await
    {
        Ok(authority) => authority,
        Err(error) => return ApiError::new(error).into_response(),
    };
    let manager = match state.gateway_manager.clone() {
        Some(manager) => manager,
        None => {
            return ApiError::new(ToolError::internal_message("gateway manager not wired"))
                .into_response();
        }
    };
    if let Err(error) = authority.validate_before_external_effect().await {
        return ApiError::new(error).into_response();
    }
    if let Err(error) = crate::dispatch::gateway::oauth::clear(
        &manager,
        &query.upstream,
        SHARED_GATEWAY_OAUTH_SUBJECT,
    )
    .await
    {
        warn!(
            surface = "api",
            service = "upstream_oauth",
            action = "clear",
            subject = %auth.sub,
            oauth_subject = SHARED_GATEWAY_OAUTH_SUBJECT,
            elapsed_ms = started.elapsed().as_millis(),
            kind = error.kind(),
            "upstream oauth clear failed"
        );
        return ApiError::new(error).into_response();
    }
    info!(
        surface = "api",
        service = "upstream_oauth",
        action = "clear",
        subject = %auth.sub,
        oauth_subject = SHARED_GATEWAY_OAUTH_SUBJECT,
        elapsed_ms = started.elapsed().as_millis(),
        upstream = %query.upstream,
        "upstream oauth credentials cleared"
    );
    if let Err(error) = authority.validate_after_external_effect().await {
        return ApiError::new(error).into_response();
    }
    (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
}

async fn revoke_google(
    State(state): State<AppState>,
    Extension(auth): Extension<crate::api::oauth::AuthContext>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(body): Json<GoogleRevokeRequest>,
) -> Result<Json<labby_auth::types::GoogleProviderInvalidation>, ApiError> {
    let started = std::time::Instant::now();
    require_master(&state)?;
    require_admin_scope(&auth, "google_revoke")?;
    let authority = require_platform_authority(
        &state,
        Some(&auth),
        identity.as_ref().map(|value| &value.0),
        "gateway.oauth.google_revoke",
    )
    .await?;
    if body.confirm != Some(true) {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "confirmation_required".to_string(),
            message: "set confirm=true to revoke the shared Google provider credential".to_string(),
        }));
    }
    let manager = state
        .gateway_manager
        .clone()
        .ok_or_else(|| ToolError::internal_message("gateway manager not wired"))?;
    authority.validate_before_external_effect().await?;
    let invalidation = crate::dispatch::gateway::oauth::revoke_google(&manager, &body.upstream)
        .await
        .inspect_err(|error| {
            log_google_revoke_failure(&auth, &body.upstream, started, error.kind());
        })?;
    log_google_revoke_success(&auth, &body.upstream, started, &invalidation);
    authority.validate_after_external_effect().await?;
    Ok(Json(invalidation))
}

fn log_google_revoke_failure(
    auth: &crate::api::oauth::AuthContext,
    upstream: &str,
    started: std::time::Instant,
    kind: &str,
) {
    warn!(
        surface = "api",
        service = "upstream_oauth",
        action = "google_revoke",
        actor_key = auth.actor_key.as_deref(),
        upstream,
        elapsed_ms = started.elapsed().as_millis(),
        kind,
        "Google provider credential revoke failed"
    );
}

fn log_google_revoke_success(
    auth: &crate::api::oauth::AuthContext,
    upstream: &str,
    started: std::time::Instant,
    invalidation: &labby_auth::types::GoogleProviderInvalidation,
) {
    info!(
        surface = "api",
        service = "upstream_oauth",
        action = "google_revoke",
        actor_key = auth.actor_key.as_deref(),
        upstream,
        invalidated = invalidation.invalidated,
        revoked_refresh_tokens = invalidation.revoked_refresh_tokens,
        revoked_authorization_codes = invalidation.revoked_authorization_codes,
        elapsed_ms = started.elapsed().as_millis(),
        "Google provider credential explicitly revoked"
    );
}

async fn callback(
    State(state): State<AppState>,
    Query(query): Query<CallbackQuery>,
    auth: Option<Extension<crate::api::oauth::AuthContext>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let started = std::time::Instant::now();
    if let Err(error) = require_master(&state) {
        return ApiError::new(error).into_response();
    }

    let manager = match state.gateway_manager.clone() {
        Some(manager) => manager,
        None => {
            return ApiError::new(ToolError::internal_message("gateway manager not wired"))
                .into_response();
        }
    };
    let base = match public_url(&state) {
        Ok(url) => url.clone(),
        Err(error) => return ApiError::new(error).into_response(),
    };
    let mut redirect_url = match append_public_path(&base, "/gateway/oauth/result") {
        Ok(url) => url,
        Err(error) => return ApiError::new(error).into_response(),
    };

    // Recover (upstream, subject) from the state token — the AS only sends back
    // `code` and `state`, so we can't require `upstream` as a query param.
    let sqlite = match manager.oauth_sqlite() {
        Some(s) => s,
        None => {
            return ApiError::new(ToolError::internal_message("oauth sqlite not configured"))
                .into_response();
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let (upstream, state_subject) = match sqlite
        .find_upstream_oauth_state_owner(&query.state, now)
        .await
    {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            warn!(
                surface = "api",
                service = "upstream_oauth",
                action = "callback",
                "upstream oauth callback: state token not found or expired"
            );
            return browser::expired();
        }
        Err(e) => {
            return ApiError::new(ToolError::internal_message(format!(
                "state lookup failed: {e}"
            )))
            .into_response();
        }
    };

    // Personal grants require the browser to belong to the initiating MCP caller.
    // The credential owner comes only from server-stored, expiring OAuth state.
    if state_subject != SHARED_GATEWAY_OAUTH_SUBJECT {
        match browser_owner(
            &state,
            &manager,
            &upstream,
            &state_subject,
            auth.map(|auth| auth.0),
            &headers,
        )
        .await
        {
            BrowserOwner::Same => {}
            BrowserOwner::AddressChanged => return browser::address_changed(&upstream),
            BrowserOwner::Other => {
                return browser::redirect_or_explain(
                    &state,
                    &query,
                    &headers,
                    &upstream,
                    &state_subject,
                )
                .await;
            }
        }
    }

    // A personal grant may name a browser destination. Read it before the code
    // exchange consumes the state, and re-check it against the current origins.
    if state_subject != SHARED_GATEWAY_OAUTH_SUBJECT {
        match sqlite
            .find_upstream_oauth_state_return_to(&query.state, now)
            .await
        {
            Ok(Some(return_to)) => match url::Url::parse(&return_to) {
                Ok(url) if manager.personal_oauth_return_allowed(&return_to) => {
                    redirect_url = url;
                }
                _ => warn!(
                    surface = "api",
                    service = "upstream_oauth",
                    action = "callback",
                    upstream = %upstream,
                    kind = "return_destination_not_allowed",
                    "personal oauth return destination is no longer allowed; using the result page"
                ),
            },
            Ok(None) => {}
            Err(error) => warn!(
                surface = "api",
                service = "upstream_oauth",
                action = "callback",
                upstream = %upstream,
                kind = error.kind(),
                "personal oauth return destination lookup failed; using the result page"
            ),
        }
    }

    if query.error.is_some() {
        warn!(
            surface = "api",
            service = "upstream_oauth",
            action = "callback",
            upstream = %upstream,
            kind = "authorization_failed",
            error_present = true,
            error_description_present = query.error_description.is_some(),
            error_code_bytes = query.error.as_deref().map_or(0, str::len),
            error_description_bytes = query.error_description.as_deref().map_or(0, str::len),
            elapsed_ms = started.elapsed().as_millis(),
            "upstream oauth callback received error from authorization server"
        );
        if let Err(revoke_err) = sqlite
            .delete_upstream_oauth_state_by_csrf(&query.state, now)
            .await
        {
            warn!(
                surface = "api",
                service = "upstream_oauth",
                action = "callback",
                "failed to revoke oauth state token after authorization error: {revoke_err}"
            );
        }
        if query.error.as_deref() == Some("access_denied") {
            manager.sign_in_declined(&upstream, &state_subject);
        }
        redirect_url
            .query_pairs_mut()
            .append_pair("upstream", &upstream)
            .append_pair("status", "fail")
            .append_pair("error_kind", "authorization_failed");
        return Redirect::to(redirect_url.as_str()).into_response();
    }

    let code = match &query.code {
        Some(code) => code,
        None => {
            if let Err(revoke_err) = sqlite
                .delete_upstream_oauth_state_by_csrf(&query.state, now)
                .await
            {
                warn!(
                    surface = "api",
                    service = "upstream_oauth",
                    action = "callback",
                    "failed to revoke oauth state token after malformed callback: {revoke_err}"
                );
            }
            return ApiError::new(ToolError::InvalidParam {
                message: "Callback missing code parameter".to_string(),
                param: "code".to_string(),
            })
            .into_response();
        }
    };

    let result = crate::dispatch::gateway::oauth::complete_authorization_callback_with_issuer(
        &manager,
        &upstream,
        &state_subject,
        code,
        &query.state,
        query.iss.as_deref(),
    )
    .await;

    // Delete the state token on failure to prevent replay; on success it was already consumed atomically.
    if result.is_err() {
        if let Err(revoke_err) = sqlite
            .delete_upstream_oauth_state_by_csrf(&query.state, now)
            .await
        {
            warn!(
                surface = "api",
                service = "upstream_oauth",
                action = "callback",
                "failed to revoke oauth state token after exchange failure: {revoke_err}"
            );
        }
    }

    let status = if let Err(error) = &result {
        warn!(
            surface = "api",
            service = "upstream_oauth",
            action = "callback",
            state_subject_id = %labby_auth::util::fingerprint(&state_subject),
            elapsed_ms = started.elapsed().as_millis(),
            upstream = %upstream,
            kind = error.kind(),
            "upstream oauth callback failed"
        );
        "fail"
    } else {
        info!(
            surface = "api",
            service = "upstream_oauth",
            action = "callback",
            state_subject_id = %labby_auth::util::fingerprint(&state_subject),
            elapsed_ms = started.elapsed().as_millis(),
            upstream = %upstream,
            "upstream oauth callback completed"
        );
        "ok"
    };
    redirect_url
        .query_pairs_mut()
        .append_pair("upstream", &upstream)
        .append_pair("status", status);

    if let Err(error) = result {
        redirect_url
            .query_pairs_mut()
            .append_pair("error_kind", error.kind());
        return Redirect::to(redirect_url.as_str()).into_response();
    }

    Redirect::to(redirect_url.as_str()).into_response()
}

async fn result_page(Query(query): Query<ResultQuery>) -> axum::response::Response {
    let (page, title, message) = if query.status == "ok" {
        (
            labby_auth::pages::OAuthPage::Success,
            "Authorization Complete",
            format!(
                "Authorization for {} completed for the identity that started this flow. Personal authorization applies only to that caller; gateway controls manage the shared operator grant. Return to your connector and verify an upstream tool call. You can close this tab.",
                query.upstream
            ),
        )
    } else {
        (
            labby_auth::pages::OAuthPage::Error,
            "Authorization Failed",
            format!(
                "Authorization for {} failed. Return to the app and start sign-in again.",
                query.upstream
            ),
        )
    };
    labby_auth::pages::response(StatusCode::OK, page, title, &message)
}

#[cfg(test)]
mod browser_tests;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        Extension,
        body::{self, Body},
        http::{HeaderMap, Request, StatusCode, header},
    };
    use labby_auth::{
        config::{AuthConfig, AuthMode, GoogleConfig},
        state::AuthState,
    };
    use tower::ServiceExt;
    use tracing_subscriber::{EnvFilter, fmt, prelude::*};

    use super::{
        Filed, browser_routes, callback_subject, gateway_routes, log_google_revoke_failure,
        log_google_revoke_success,
    };
    use crate::{
        api::oauth::AuthContext,
        api::state::AppState,
        dispatch::gateway::{
            SHARED_GATEWAY_OAUTH_SUBJECT, config_store::test_gateway_manager,
            manager::GatewayRuntimeHandle,
        },
        oauth::upstream::encryption::load_key,
        test_support::{SharedBuf, captured_logs},
    };

    #[test]
    fn google_revoke_logs_actor_key_without_raw_subject() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            fmt::layer()
                .json()
                .with_writer(buf.clone())
                .with_filter(EnvFilter::new("info")),
        );
        let dispatch = tracing::Dispatch::new(subscriber);
        let auth = AuthContext {
            sub: "distinctive-raw-google-subject".to_string(),
            actor_key: Some(Arc::<str>::from("actor_key_fixture_123")),
            scopes: vec!["lab:admin".to_string()],
            issuer: "https://issuer.example".to_string(),
            via_session: true,
            csrf_token: None,
            email: Some("distinctive-secret@example.com".to_string()),
        };
        let invalidation = labby_auth::types::GoogleProviderInvalidation {
            invalidated: true,
            revoked_refresh_tokens: 2,
            revoked_authorization_codes: 3,
        };

        tracing::dispatcher::with_default(&dispatch, || {
            log_google_revoke_failure(
                &auth,
                "google-upstream",
                std::time::Instant::now(),
                "storage_error",
            );
            log_google_revoke_success(
                &auth,
                "google-upstream",
                std::time::Instant::now(),
                &invalidation,
            );
        });

        let logs = captured_logs(&buf);
        assert!(logs.contains("actor_key_fixture_123"), "{logs}");
        assert!(logs.contains("storage_error"), "{logs}");
        assert!(logs.contains("google-upstream"), "{logs}");
        assert!(logs.contains("\"level\":\"WARN\""), "{logs}");
        assert!(logs.contains("\"level\":\"INFO\""), "{logs}");
        assert!(logs.contains("revoked_refresh_tokens"), "{logs}");
        assert!(!logs.contains("distinctive-raw-google-subject"), "{logs}");
        assert!(!logs.contains("distinctive-secret@example.com"), "{logs}");
        assert!(!logs.contains("subject"), "{logs}");
    }

    #[test]
    fn google_revoke_logs_do_not_invent_an_actor_when_actor_key_is_missing() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            fmt::layer()
                .json()
                .with_writer(buf.clone())
                .with_filter(EnvFilter::new("warn")),
        );
        let dispatch = tracing::Dispatch::new(subscriber);
        let mut auth = test_auth_context();
        auth.sub = "raw-subject-without-actor-key".to_string();
        auth.actor_key = None;

        tracing::dispatcher::with_default(&dispatch, || {
            log_google_revoke_failure(
                &auth,
                "google-upstream",
                std::time::Instant::now(),
                "storage_error",
            );
        });

        let logs = captured_logs(&buf);
        assert!(!logs.contains("raw-subject-without-actor-key"), "{logs}");
        assert!(!logs.contains("anonymous"), "{logs}");
        assert!(!logs.contains("unknown-actor"), "{logs}");
    }

    #[tokio::test]
    async fn callback_requires_authenticated_browser_session() {
        let state = AppState::new();
        let headers = HeaderMap::new();
        let error = callback_subject(&state, None, &headers).await.unwrap_err();
        assert_eq!(error.kind(), "oauth_state_invalid");
    }

    #[tokio::test]
    async fn result_page_escapes_upstream_name() {
        let state = AppState::new();
        let app = browser_routes(state.clone()).router.with_state(state);

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/gateway/oauth/result?upstream=%3Cscript%3Ealert(1)%3C%2Fscript%3E&status=ok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<script>alert(1)</script>"));
    }

    #[tokio::test]
    async fn personal_authorization_completes_through_browser_callback() {
        use labby_runtime::gateway_config::UpstreamConfig;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let (dir, store, _) = callback_test_state().await;
        let server = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": format!("{}/mcp", server.uri()),
            "authorization_endpoint": format!("{}/authorize", server.uri()),
            "token_endpoint": format!("{}/token", server.uri()), "code_challenge_methods_supported":["S256"]
        }))).mount(&server).await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token":"fixture", "token_type":"Bearer", "expires_in":3600
            })))
            .expect(3)
            .mount(&server)
            .await;
        let config: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name":"personal", "enabled":true, "url":format!("{}/mcp", server.uri()),
            "oauth":{"mode":"authorization_code_pkce", "registration":{"strategy":"preregistered", "client_id":"fixture"}}
        })).unwrap();
        let key = load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        let oauth = labby_auth::upstream::manager::UpstreamOauthManager::new(
            store.clone(),
            key.clone(),
            config.clone(),
            "https://lab.example.com/auth/upstream/callback".into(),
        );
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert("personal".into(), oauth.clone());
        let manager = Arc::new(
            test_gateway_manager(
                dir.path().join("personal.toml"),
                GatewayRuntimeHandle::default(),
            )
            .with_oauth_resources(
                store.clone(),
                key,
                "https://lab.example.com/auth/upstream/callback".into(),
            )
            .with_upstream_oauth_managers(managers)
            .with_personal_oauth_return_origins(vec!["https://vml.example".into()]),
        );
        manager.replace_config_for_tests(vec![config]).await;
        let result = crate::dispatch::gateway::dispatch_with_manager_scoped(
            &manager,
            "gateway.oauth.authorize",
            serde_json::json!({"upstream":"personal"}),
            crate::dispatch::gateway::GatewayEnrichmentScope {
                oauth_subject: Some("personal-caller".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let url = url::Url::parse(result["authorization_url"].as_str().unwrap()).unwrap();
        let csrf = url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned();
        let (_auth_dir, auth_state) = test_auth_state().await;
        let session = labby_auth::types::BrowserSessionRow {
            session_id: "personal-browser-session".into(),
            subject: "personal-caller".into(),
            email: Some("personal@example.com".into()),
            csrf_token: "browser-csrf".into(),
            created_at: now_seconds(),
            expires_at: now_seconds() + 3600,
            project_binding: None,
        };
        let binding = auth_state.inbound_provider_binding();
        auth_state
            .store
            .upsert_bound_browser_session(session.clone(), binding.clone())
            .await
            .unwrap();
        auth_state
            .store
            .upsert_bound_verified_inbound_identity(
                &session.subject,
                "personal@example.com",
                now_seconds(),
                binding,
            )
            .await
            .unwrap();
        let cookie = format!(
            "{}={}",
            auth_state.config.session_cookie_name, session.session_id
        );
        let state = AppState::new()
            .with_auth_config((*auth_state.config).clone())
            .with_oauth_state(auth_state)
            .with_gateway_manager(Arc::clone(&manager));
        let app = browser_routes(state.clone()).router.with_state(state);
        let uri = format!("/auth/upstream/callback?state={csrf}&code=fixture-code");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(
            location.starts_with("https://lab.example.com/gateway/oauth/result?")
                && location.contains("status=ok"),
            "{location}"
        );
        assert!(oauth.has_credentials("personal-caller").await.unwrap());
        assert!(!oauth.has_credentials("other-caller").await.unwrap());
        assert!(!oauth.has_credentials("gateway").await.unwrap());
        let replay = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(replay.status(), StatusCode::SEE_OTHER);

        // A personal grant started with an allowed `return_to` lands there with
        // the outcome appended, instead of on the built-in result page.
        let start = |params: serde_json::Value| {
            let manager = Arc::clone(&manager);
            async move {
                let result = crate::dispatch::gateway::dispatch_with_manager_scoped(
                    &manager,
                    "gateway.oauth.authorize",
                    params,
                    crate::dispatch::gateway::GatewayEnrichmentScope {
                        oauth_subject: Some("personal-caller".into()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                url::Url::parse(result["authorization_url"].as_str().unwrap())
                    .unwrap()
                    .query_pairs()
                    .find(|(key, _)| key == "state")
                    .unwrap()
                    .1
                    .into_owned()
            }
        };
        let finish = |csrf: String| {
            let app = app.clone();
            let cookie = cookie.clone();
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .uri(format!(
                                "/auth/upstream/callback?state={csrf}&code=fixture-code"
                            ))
                            .header(header::COOKIE, &cookie)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::SEE_OTHER);
                response.headers()[header::LOCATION]
                    .to_str()
                    .unwrap()
                    .to_string()
            }
        };
        let returning = start(serde_json::json!({
            "upstream": "personal",
            "return_to": "https://vml.example/after?x=1"
        }))
        .await;
        assert_eq!(
            finish(returning).await,
            "https://vml.example/after?x=1&upstream=personal&status=ok"
        );

        // A stored destination outside the current origins (configuration
        // changed mid-flight) falls back to the built-in result page.
        let stale = start(serde_json::json!({"upstream": "personal"})).await;
        assert!(
            store
                .set_upstream_oauth_state_return_to(
                    "personal",
                    "personal-caller",
                    &stale,
                    "https://retired.example/after",
                    now_seconds()
                )
                .await
                .unwrap()
        );
        let location = finish(stale).await;
        assert!(
            location.starts_with("https://lab.example.com/gateway/oauth/result?"),
            "{location}"
        );
    }

    #[tokio::test]
    async fn personal_callback_requires_matching_browser_and_consumes_denied_state() {
        let (_dir, store, state) = callback_test_state().await;
        let now = now_seconds();
        store
            .save_upstream_oauth_state(labby_auth::types::UpstreamOauthStateRow {
                upstream_name: "fixture".into(),
                subject: "personal-caller".into(),
                csrf_token: "personal-state".into(),
                pkce_verifier: "verifier".into(),
                expected_issuer: None,
                require_issuer: false,
                requested_scopes: vec![],
                token_endpoint: None,
                redirect_uri: None,
                created_at: now,
                expires_at: now + 300,
            })
            .await
            .unwrap();
        for browser_subject in [None, Some("different-caller"), Some("personal-caller")] {
            let mut app = browser_routes(state.clone())
                .router
                .with_state(state.clone());
            if let Some(subject) = browser_subject {
                let mut auth = test_auth_context();
                auth.sub = subject.into();
                auth.scopes = vec!["lab".into()];
                app = app.layer(Extension(auth));
            }
            let response = app
                .oneshot(
                    Request::builder()
                        .uri("/auth/upstream/callback?state=personal-state&error=access_denied")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            if browser_subject == Some("personal-caller") {
                assert_eq!(response.status(), StatusCode::SEE_OTHER);
                assert!(
                    store
                        .find_upstream_oauth_state_owner("personal-state", now_seconds())
                        .await
                        .unwrap()
                        .is_none()
                );
            } else {
                assert_ne!(response.status(), StatusCode::SEE_OTHER);
                assert!(
                    store
                        .find_upstream_oauth_state_owner("personal-state", now_seconds())
                        .await
                        .unwrap()
                        .is_some()
                );
            }
        }
    }

    /// A sign-in to a linked Labby is finished by the person who started it,
    /// at the same login, while the link is where it was.
    #[tokio::test]
    async fn a_linked_labby_sign_in_names_its_login_and_address() {
        let (_dir, store, state) = callback_test_state().await;
        let (_auth_dir, auth_state) = test_auth_state().await;
        let session = labby_auth::types::BrowserSessionRow {
            session_id: "anas-session".into(),
            subject: "ana".into(),
            email: Some("ana@example.com".into()),
            csrf_token: "browser-csrf".into(),
            created_at: now_seconds(),
            expires_at: now_seconds() + 3600,
            project_binding: None,
        };
        let binding = auth_state.inbound_provider_binding();
        let login = binding.identity_issuer.clone();
        auth_state
            .store
            .upsert_bound_browser_session(session, binding)
            .await
            .unwrap();
        let cookie = format!("{}=anas-session", auth_state.config.session_cookie_name);
        let link = "https://den.example/mcp";
        let config = serde_json::from_value(serde_json::json!({
            "name": "fixture", "enabled": true, "url": link
        }))
        .unwrap();
        let manager = state.gateway_manager.clone().unwrap();
        manager.replace_config_for_tests(vec![config]).await;
        let state = state.with_oauth_state(auth_state);
        for (issuer, subject, url, finishes) in [
            (login.as_str(), "ana", link, true),
            (login.as_str(), "ben", link, false),
            ("https://login.example", "ana", link, false),
            (login.as_str(), "ana", "https://old.example/mcp", false),
        ] {
            let filed = Filed {
                issuer: issuer.into(),
                subject: subject.into(),
                url: Some(url.into()),
            };
            let csrf = format!("state-{}", labby_auth::util::fingerprint(&filed.key()));
            store
                .save_upstream_oauth_state(labby_auth::types::UpstreamOauthStateRow {
                    upstream_name: "fixture".into(),
                    subject: filed.key(),
                    csrf_token: csrf.clone(),
                    pkce_verifier: "verifier".into(),
                    expected_issuer: None,
                    require_issuer: false,
                    requested_scopes: vec![],
                    token_endpoint: None,
                    redirect_uri: None,
                    created_at: now_seconds(),
                    expires_at: now_seconds() + 300,
                })
                .await
                .unwrap();
            let response = browser_routes(state.clone())
                .router
                .with_state(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/auth/upstream/callback?state={csrf}&error=access_denied"
                        ))
                        .header(header::COOKIE, &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status() == StatusCode::SEE_OTHER,
                finishes,
                "{filed:?}"
            );
        }
    }

    #[tokio::test]
    async fn callback_authorization_error_consumes_oauth_state() {
        let (_dir, store, state) = callback_test_state().await;
        let app = browser_routes(state.clone()).router.with_state(state);

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/auth/upstream/callback?state=csrf-error&error=access_denied")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("location");
        assert!(location.contains("status=fail"));
        assert!(location.contains("error_kind=authorization_failed"));
        let owner = store
            .find_upstream_oauth_state_owner("csrf-error", now_seconds())
            .await
            .unwrap();
        assert!(owner.is_none());
    }

    #[tokio::test]
    async fn callback_missing_code_consumes_oauth_state() {
        let (_dir, store, state) = callback_test_state().await;
        let app = browser_routes(state.clone()).router.with_state(state);

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/auth/upstream/callback?state=csrf-missing-code")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let owner = store
            .find_upstream_oauth_state_owner("csrf-missing-code", now_seconds())
            .await
            .unwrap();
        assert!(owner.is_none());
    }

    async fn authorized_oauth_test_app() -> (tempfile::TempDir, axum::Router) {
        let dir = tempfile::Builder::new()
            .prefix("oauth-api-authority-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let auth = test_auth_context();
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            &auth.sub,
        )
        .unwrap();
        let runtime =
            Arc::new(crate::access::AccessRuntime::initialize(dir.path().join("access.db")).await);
        runtime
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(identity.clone(), "Local", "Default")
                    .unwrap(),
            )
            .await
            .unwrap();
        let state = AppState::new().with_access_runtime(runtime);
        let app = gateway_routes(state.clone())
            .router
            .layer(Extension(auth))
            .layer(Extension(identity))
            .with_state(state);
        (dir, app)
    }

    #[tokio::test]
    async fn clear_does_not_require_explicit_confirmation() {
        let (_dir, app) = authorized_oauth_test_app().await;

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/clear?upstream=test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["kind"], "internal_error");
        assert_eq!(json["message"], "gateway manager not wired");
    }

    #[tokio::test]
    async fn probe_requires_explicit_confirmation() {
        let (_dir, app) = authorized_oauth_test_app().await;

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/probe")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"url":"https://fixture.example.com/mcp"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["kind"], "confirmation_required");
    }

    #[tokio::test]
    async fn upstream_oauth_routes_require_admin_scope() {
        let state = AppState::new();
        let app = gateway_routes(state.clone())
            .router
            .layer(Extension(read_only_auth_context()))
            .with_state(state);

        let cases = [
            (
                "POST",
                "/probe",
                Some(serde_json::json!({"url":"https://fixture.example.com/mcp","confirm":true})),
            ),
            (
                "POST",
                "/start",
                Some(serde_json::json!({"upstream":"fixture"})),
            ),
            ("GET", "/status?upstream=fixture", None),
            ("POST", "/clear?upstream=fixture", None),
        ];

        for (method, uri, body) in cases {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json");
            let body = body.map(|value| value.to_string()).unwrap_or_default();
            let response = app
                .clone()
                .oneshot(request.body(Body::from(body)).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {uri}");
            let body = body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["kind"], "forbidden", "{method} {uri}");
        }
    }

    fn test_auth_context() -> AuthContext {
        AuthContext {
            sub: "browser-user".to_string(),
            actor_key: None,
            scopes: vec!["lab:admin".to_string()],
            issuer: "https://issuer.example".to_string(),
            via_session: true,
            csrf_token: Some("csrf-123".to_string()),
            email: Some("browser@example.com".to_string()),
        }
    }

    fn read_only_auth_context() -> AuthContext {
        AuthContext {
            sub: "read-only-user".to_string(),
            actor_key: None,
            scopes: vec!["lab:read".to_string()],
            issuer: "https://issuer.example".to_string(),
            via_session: true,
            csrf_token: Some("csrf-123".to_string()),
            email: Some("reader@example.com".to_string()),
        }
    }

    async fn test_auth_state() -> (tempfile::TempDir, AuthState) {
        test_auth_state_at(None).await
    }

    /// `login_callback` is where the identity provider sends browsers back to.
    pub(super) async fn test_auth_state_at(
        login_callback: Option<&str>,
    ) -> (tempfile::TempDir, AuthState) {
        let dir = tempfile::tempdir().unwrap();
        let config = AuthConfig {
            mode: AuthMode::OAuth,
            public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
            sqlite_path: dir.path().join("auth.db"),
            key_path: dir.path().join("auth-jwt.pem"),
            bootstrap_secret: Some("bootstrap-secret".to_string()),
            google: GoogleConfig {
                client_id: "client-id".to_string(),
                client_secret: "client-secret".to_string(),
                callback_url: login_callback.map(|url| url::Url::parse(url).unwrap()),
                callback_path: "/auth/google/callback".to_string(),
                scopes: vec![
                    "openid".to_string(),
                    "email".to_string(),
                    "profile".to_string(),
                ],
            },
            token_encryption_key: Some(
                labby_auth::at_rest::TokenEncryptionKey::from_encoded(
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                )
                .unwrap(),
            ),
            ..AuthConfig::default()
        };
        let state = AuthState::new(config).await.unwrap();
        (dir, state)
    }

    pub(super) fn now_seconds() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    }

    pub(super) async fn callback_test_state()
    -> (tempfile::TempDir, labby_auth::sqlite::SqliteStore, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let store = labby_auth::sqlite::SqliteStore::open(dir.path().join("auth.db"))
            .await
            .unwrap();
        for csrf in ["csrf-error", "csrf-missing-code"] {
            let now = now_seconds();
            store
                .save_upstream_oauth_state(labby_auth::types::UpstreamOauthStateRow {
                    upstream_name: "fixture".to_string(),
                    subject: SHARED_GATEWAY_OAUTH_SUBJECT.to_string(),
                    csrf_token: csrf.to_string(),
                    pkce_verifier: "verifier".to_string(),
                    expected_issuer: None,
                    require_issuer: false,
                    requested_scopes: Vec::new(),
                    token_endpoint: None,
                    redirect_uri: None,
                    created_at: now,
                    expires_at: now + 300,
                })
                .await
                .unwrap();
        }
        let key = load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        let manager = Arc::new(
            test_gateway_manager(dir.path().join("lab.toml"), GatewayRuntimeHandle::default())
                .with_oauth_resources(
                    store.clone(),
                    key,
                    "https://lab.example.com/auth/upstream/callback".to_string(),
                ),
        );
        let state = AppState::new()
            .with_auth_config(AuthConfig {
                public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
                ..AuthConfig::default()
            })
            .with_gateway_manager(manager);
        (dir, store, state)
    }
}
#[test]
fn callback_query_preserves_rfc9207_issuer_verbatim() {
    let query: CallbackQuery = serde_json::from_value(serde_json::json!({
        "code": "c", "state": "s", "iss": "https://issuer.example/tenant"
    }))
    .unwrap();
    assert_eq!(query.iss.as_deref(), Some("https://issuer.example/tenant"));
    let missing: CallbackQuery =
        serde_json::from_value(serde_json::json!({"code": "c", "state": "s"})).unwrap();
    assert!(missing.iss.is_none());
}

#[cfg(all(test, feature = "proxy-testkit"))]
#[path = "upstream_oauth_authority_tests.rs"]
mod authority_races;
