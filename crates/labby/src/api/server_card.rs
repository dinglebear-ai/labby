//! MCP Server Card (SEP-2127) discovery documents.
//!
//! Labby publishes:
//! - its own card at `GET /mcp/server-card` (only when the HTTP MCP transport is
//!   mounted),
//! - a domain-level AI Catalog at `GET /.well-known/ai-catalog.json`,
//! - a card for every protected MCP route at `{public_path}/server-card` on the
//!   route's public host (see `protected_mcp_route/server_card.rs`).
//!
//! Cards carry public identity and connection metadata only. Remote URLs come
//! from the configured public URL or the route's configured public resource,
//! never from request headers or upstream/backend URLs, so internal topology
//! and credentials stay out of every card.

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::state::AppState;

pub(crate) const SERVER_CARD_SCHEMA_URL: &str =
    "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json";
pub(crate) const SERVER_CARD_MEDIA_TYPE: &str = "application/mcp-server-card+json";
pub(crate) const AI_CATALOG_MEDIA_TYPE: &str = "application/ai-catalog+json";
pub(crate) const AI_CATALOG_PATH: &str = "/.well-known/ai-catalog.json";
pub(crate) const LABBY_SERVER_CARD_PATH: &str = "/mcp/server-card";
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) const SERVER_CARD_SUFFIX: &str = "/server-card";
pub(crate) const LABBY_SERVER_CARD_NAME: &str = "ai.dinglebear/labby";
/// `_meta` key for Labby-specific card metadata (reverse-DNS prefixed).
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) const LABBY_META_KEY: &str = "ai.dinglebear/labby";
/// Cards Labby generates itself change only on restart or config change.
pub(crate) const OWN_DOCUMENT_MAX_AGE_SECS: u32 = 3600;

const LABBY_TITLE: &str = "Labby";
const LABBY_DESCRIPTION: &str = "Rust MCP gateway with Code Mode, authentication, setup, logs, CLI, HTTP API, and operator web UI.";
const LABBY_REPOSITORY_URL: &str = "https://github.com/dinglebear-ai/labby";
const LABBY_REPOSITORY_ID: &str = "1204404948";
const CARD_TEXT_MAX_CHARS: usize = 100;

/// Labby's own Server Card.
///
/// `remotes` is present only when a public URL is configured, because a card
/// must not advertise a loopback, LAN, or Host-header-derived address.
pub(crate) fn labby_server_card(state: &AppState) -> Value {
    let mut card = labby_card_identity(LABBY_TITLE);
    if let Some(resource) = labby_public_resource_url(state) {
        card["remotes"] = json!([streamable_http_remote(
            &resource,
            static_bearer_header_inputs(state),
            Some(labby_protocol_versions()),
        )]);
    }
    card
}

/// The identity fields shared by every card that Labby itself serves.
pub(crate) fn labby_card_identity(title: &str) -> Value {
    json!({
        "$schema": SERVER_CARD_SCHEMA_URL,
        "name": LABBY_SERVER_CARD_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "title": truncate_chars(title, CARD_TEXT_MAX_CHARS),
        "description": LABBY_DESCRIPTION,
        "websiteUrl": LABBY_REPOSITORY_URL,
        "repository": {
            "url": LABBY_REPOSITORY_URL,
            "source": "github",
            "id": LABBY_REPOSITORY_ID,
        },
        "icons": [crate::mcp::native_metadata::server_icon()],
    })
}

/// Protocol versions Labby's streamable HTTP transport negotiates.
pub(crate) fn labby_protocol_versions() -> Vec<String> {
    rmcp::model::ProtocolVersion::KNOWN_VERSIONS
        .iter()
        .map(|version| version.as_str().to_owned())
        .collect()
}

/// One `streamable-http` remote entry.
pub(crate) fn streamable_http_remote(
    url: &str,
    headers: Option<Value>,
    supported_protocol_versions: Option<Vec<String>>,
) -> Value {
    let mut remote = json!({ "type": "streamable-http", "url": url });
    if let Some(headers) = headers {
        remote["headers"] = headers;
    }
    if let Some(versions) = supported_protocol_versions.filter(|versions| !versions.is_empty()) {
        remote["supportedProtocolVersions"] = json!(versions);
    }
    remote
}

/// Header inputs a client needs when Labby only accepts its static bearer
/// token. OAuth deployments need none: clients discover OAuth from the 401
/// challenge and protected-resource metadata. The token value is never
/// included, only a secret input for the client to fill in.
pub(crate) fn static_bearer_header_inputs(state: &AppState) -> Option<Value> {
    if state.oauth_state.is_some() || state.bearer_token.is_none() {
        return None;
    }
    Some(json!([{
        "name": "Authorization",
        "description": "Bearer token for this Labby instance.",
        "isRequired": true,
        "isSecret": true,
        "value": "Bearer {token}",
        "variables": {
            "token": {
                "description": "Labby bearer token.",
                "isRequired": true,
                "isSecret": true,
            },
        },
    }]))
}

/// Labby's canonical public MCP resource URL, if a public URL is configured.
fn labby_public_resource_url(state: &AppState) -> Option<String> {
    if let Some(auth_state) = state.oauth_state.as_deref() {
        return Some(labby_auth::metadata::canonical_resource_url(auth_state));
    }
    let config = state.auth_config.as_deref()?;
    let base = config.public_url.as_ref()?.as_str().trim_end_matches('/');
    let path = config.resource_path.trim_start_matches('/');
    Some(if path.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{path}")
    })
}

fn labby_public_url(state: &AppState) -> Option<&url::Url> {
    state
        .oauth_state
        .as_deref()
        .and_then(|auth| auth.config.public_url.as_ref())
        .or_else(|| {
            state
                .auth_config
                .as_deref()
                .and_then(|config| config.public_url.as_ref())
        })
}

/// AI Catalog entry for Labby's own card.
///
/// With a public URL the entry points at the hosted card and is listed only on
/// that URL's host, matching domain-level discovery. Without one the card is
/// inlined and carries no remote.
fn labby_catalog_entry(state: &AppState, request_host: Option<&str>) -> Option<Value> {
    let Some(public_url) = labby_public_url(state) else {
        return Some(json!({
            "identifier": "urn:air:localhost:mcp:labby",
            "type": SERVER_CARD_MEDIA_TYPE,
            "data": labby_server_card(state),
        }));
    };
    if request_host.is_some_and(|host| !host_matches_url(host, public_url)) {
        return None;
    }
    let publisher = public_url.host_str()?;
    let base = public_url.as_str().trim_end_matches('/');
    Some(json!({
        "identifier": format!("urn:air:{publisher}:mcp:labby"),
        "type": SERVER_CARD_MEDIA_TYPE,
        "url": format!("{base}{LABBY_SERVER_CARD_PATH}"),
    }))
}

/// `GET /mcp/server-card`.
pub(crate) async fn labby_server_card_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    discovery_document_response(
        &headers,
        &labby_server_card(&state),
        SERVER_CARD_MEDIA_TYPE,
        OWN_DOCUMENT_MAX_AGE_SECS,
    )
}

/// `GET /.well-known/ai-catalog.json`.
///
/// Lists the cards served on the requesting host: Labby's own card (when the
/// HTTP MCP transport is mounted) and every enabled protected MCP route whose
/// public host is this host and whose card is available.
pub(crate) async fn ai_catalog(
    state: AppState,
    headers: HeaderMap,
    labby_card_mounted: bool,
) -> Response {
    let host = super::request_host_from_headers(&headers, state.config.api.trust_forwarded_headers);
    let mut entries = Vec::new();
    if labby_card_mounted && let Some(entry) = labby_catalog_entry(&state, host.as_deref()) {
        entries.push(entry);
    }
    #[cfg(feature = "gateway")]
    if let Some(host) = host.as_deref() {
        entries.extend(super::protected_mcp_route::server_card_catalog_entries(&state, host).await);
    }
    discovery_document_response(
        &headers,
        &json!({ "specVersion": "1.0", "entries": entries }),
        AI_CATALOG_MEDIA_TYPE,
        OWN_DOCUMENT_MAX_AGE_SECS,
    )
}

/// Answer CORS preflights for discovery documents before the global CORS
/// layer, which only admits configured origins. SEP-2127 requires cards to be
/// readable from any origin; they hold no credentials, and these paths accept
/// only `GET`.
pub(crate) async fn discovery_preflight(
    State((state, labby_card_mounted)): State<(AppState, bool)>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if request.method() == Method::OPTIONS {
        let path = request.uri().path().to_owned();
        let host = super::request_host_from_headers(
            request.headers(),
            state.config.api.trust_forwarded_headers,
        );
        if is_discovery_path(&state, host, &path, labby_card_mounted).await {
            let mut response = StatusCode::NO_CONTENT.into_response();
            apply_discovery_cors(response.headers_mut());
            return response;
        }
    }
    next.run(request).await
}

async fn is_discovery_path(
    state: &AppState,
    host: Option<String>,
    path: &str,
    labby_card_mounted: bool,
) -> bool {
    if path == AI_CATALOG_PATH || (labby_card_mounted && path == LABBY_SERVER_CARD_PATH) {
        return true;
    }
    #[cfg(feature = "gateway")]
    if let (Some(manager), Some(host)) = (state.gateway_manager.as_ref(), host)
        && let Some(route) = manager.resolve_protected_route(&host, path).await
    {
        return path == protected_route_card_path(&route.public_path);
    }
    #[cfg(not(feature = "gateway"))]
    drop((state, host));
    false
}

/// The card path for a protected route mounted at `public_path`.
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) fn protected_route_card_path(public_path: &str) -> String {
    format!("{}{SERVER_CARD_SUFFIX}", public_path.trim_end_matches('/'))
}

/// Serialize a discovery document with the headers SEP-2127 asks for:
/// media type, open CORS, `Cache-Control`, and an `ETag` honoured through
/// `If-None-Match`.
pub(crate) fn discovery_document_response(
    request_headers: &HeaderMap,
    document: &Value,
    media_type: &'static str,
    max_age_secs: u32,
) -> Response {
    let body = serde_json::to_vec(document).unwrap_or_default();
    let digest = Sha256::digest(&body);
    let etag = format!("\"{}\"", hex::encode(&digest[..16]));
    let mut response = if if_none_match_matches(request_headers, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut response = Response::new(Body::from(body));
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(media_type));
        response
    };
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!("public, max-age={max_age_secs}")) {
        headers.insert(header::CACHE_CONTROL, value);
    }
    apply_discovery_cors(headers);
    response
}

/// CORS headers SEP-2127 requires on card responses.
pub(crate) fn apply_discovery_cors(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, If-None-Match"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("ETag"),
    );
}

fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate.trim_start_matches("W/") == etag)
}

/// Whether a `Host` value (`name[:port]`) names the host and port of `url`.
pub(crate) fn host_matches_url(host: &str, url: &url::Url) -> bool {
    let Some(url_host) = url.host_str() else {
        return false;
    };
    let (name, port) = split_host_port(host);
    name.eq_ignore_ascii_case(url_host.trim_start_matches('[').trim_end_matches(']'))
        && port.map_or(url.port().is_none(), |port| {
            Some(port) == url.port_or_known_default()
        })
}

/// Split `name[:port]`, including bracketed IPv6 literals.
pub(crate) fn split_host_port(host: &str) -> (&str, Option<u16>) {
    if let Some(rest) = host.strip_prefix('[') {
        let Some((name, tail)) = rest.split_once(']') else {
            return (host, None);
        };
        return (
            name,
            tail.strip_prefix(':').and_then(|port| port.parse().ok()),
        );
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') => (name, port.parse().ok()),
        _ => (host, None),
    }
}

/// Truncate to at most `max` characters, the SEP-2127 limit for
/// `title`/`description`.
pub(crate) fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

#[cfg(test)]
#[path = "server_card/tests.rs"]
mod tests;
