//! Server Cards (SEP-2127) for protected MCP routes.
//!
//! A protected route publishes its card at `{public_path}/server-card` on its
//! public host, without authentication, as the spec requires.
//!
//! - `gateway_subset` routes are served by Labby itself, so their card is
//!   Labby's identity with the route's public resource as the only remote.
//! - `upstream` and `backend_url` routes proxy another MCP server, so Labby
//!   fetches that server's own card and republishes it. Only validated
//!   identity fields are kept; `remotes` is replaced with the route's public
//!   resource so the backend address, its headers, and its variables never
//!   leave the gateway. When the backend publishes no valid card the route
//!   serves 404 rather than inventing an identity the backend's
//!   `initialize` response would contradict.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use dashmap::DashMap;
use futures::StreamExt;
use serde_json::{Map, Value, json};

use super::super::server_card::{
    LABBY_META_KEY, SERVER_CARD_MEDIA_TYPE, SERVER_CARD_SCHEMA_URL, apply_discovery_cors,
    discovery_document_response, labby_card_identity, labby_protocol_versions,
    protected_route_card_path, split_host_port, static_bearer_header_inputs,
    streamable_http_remote, truncate_chars,
};
use super::proxy::protected_route_upstream_url;
use crate::api::state::AppState;
use crate::config::{ProtectedMcpRouteConfig, ProtectedMcpRouteEffectiveTarget};

/// Proxied cards can change whenever the backend redeploys.
const PROXIED_CARD_MAX_AGE_SECS: u32 = 300;
const UPSTREAM_CARD_CACHE_TTL: Duration = Duration::from_secs(300);
const UPSTREAM_CARD_CACHE_MAX_ENTRIES: usize = 256;
const UPSTREAM_CARD_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const UPSTREAM_CARD_MAX_BYTES: usize = 64 * 1024;
const MAX_ICONS: usize = 8;
const CARD_TEXT_MAX_CHARS: usize = 100;

struct CachedUpstreamCard {
    fetched_at: Instant,
    card: Option<Value>,
}

/// Fetched backend cards (including misses), keyed by route and card URL, so
/// unauthenticated discovery traffic cannot drive repeated backend requests.
static UPSTREAM_CARD_CACHE: LazyLock<Mutex<HashMap<String, CachedUpstreamCard>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// One fetch at a time per cache key, so callers that arrive together share
/// one backend request. Keys come from configuration, not from requests.
static UPSTREAM_CARD_FETCHES: LazyLock<DashMap<String, Arc<tokio::sync::Mutex<()>>>> =
    LazyLock::new(DashMap::new);

/// Whether `path` is this route's card path.
pub(super) fn is_card_request(route: &ProtectedMcpRouteConfig, path: &str) -> bool {
    path == protected_route_card_path(&route.public_path)
}

/// `GET {public_path}/server-card` on a protected route.
pub(super) async fn protected_route_card_response(
    state: &AppState,
    route: &ProtectedMcpRouteConfig,
    request_headers: &HeaderMap,
) -> Response {
    let proxied = !matches!(
        route.effective_target(),
        ProtectedMcpRouteEffectiveTarget::GatewaySubset(_)
    );
    match protected_route_card(state, route).await {
        Some(card) => {
            tracing::info!(route = %route.name, proxied, "protected MCP route server card served");
            discovery_document_response(
                request_headers,
                &card,
                SERVER_CARD_MEDIA_TYPE,
                if proxied {
                    PROXIED_CARD_MAX_AGE_SECS
                } else {
                    super::super::server_card::OWN_DOCUMENT_MAX_AGE_SECS
                },
            )
        }
        None => {
            let mut response = StatusCode::NOT_FOUND.into_response();
            apply_discovery_cors(response.headers_mut());
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("public, max-age=300"),
            );
            response
        }
    }
}

/// The card a protected route publishes, if it has one.
pub(super) async fn protected_route_card(
    state: &AppState,
    route: &ProtectedMcpRouteConfig,
) -> Option<Value> {
    let public_resource = route.public_resource();
    let headers = static_bearer_header_inputs(state);
    if let ProtectedMcpRouteEffectiveTarget::GatewaySubset(_) = route.effective_target() {
        let mut card = labby_card_identity(&format!("Labby: {}", route.name));
        card["remotes"] = json!([streamable_http_remote(
            &public_resource,
            headers,
            Some(labby_protocol_versions()),
        )]);
        card["_meta"] = json!({ LABBY_META_KEY: { "route": route.name } });
        return Some(card);
    }
    let upstream = upstream_card(state, route).await?;
    republish_upstream_card(&upstream, &public_resource, headers, &route.name)
}

/// AI Catalog entries for enabled protected routes published on `host`.
pub(crate) async fn server_card_catalog_entries(state: &AppState, host: &str) -> Vec<Value> {
    let Some(manager) = state.gateway_manager.as_ref() else {
        return Vec::new();
    };
    let routes: Vec<_> = manager
        .protected_route_list()
        .await
        .into_iter()
        .filter(|route| route.enabled && route_published_on_host(&route.public_host, host))
        .collect();
    let cards = futures::future::join_all(
        routes
            .iter()
            .map(|route| async move { protected_route_card(state, route).await.is_some() }),
    )
    .await;
    routes
        .iter()
        .zip(cards)
        .filter(|(_, has_card)| *has_card)
        .map(|(route, _)| {
            let (publisher, _) = split_host_port(&route.public_host);
            json!({
                "identifier": format!("urn:air:{publisher}:mcp:{}", catalog_name(&route.name)),
                "type": SERVER_CARD_MEDIA_TYPE,
                "url": format!(
                    "https://{}{}",
                    route.public_host,
                    protected_route_card_path(&route.public_path)
                ),
            })
        })
        .collect()
}

/// Whether a route's public host serves requests for `host`, using the same
/// exact-then-bare-host fallback as protected route resolution.
fn route_published_on_host(public_host: &str, host: &str) -> bool {
    public_host.eq_ignore_ascii_case(host)
        || public_host.eq_ignore_ascii_case(split_host_port(host).0)
}

/// A route name reduced to the characters an AI Catalog name segment allows.
fn catalog_name(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '.' | '_') {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if slug.is_empty() {
        "route".to_owned()
    } else {
        slug
    }
}

async fn upstream_card(state: &AppState, route: &ProtectedMcpRouteConfig) -> Option<Value> {
    // The backend's own card endpoint is public by spec, so no upstream
    // credential is acquired or sent: a missing or expired one must not hide
    // a public card.
    let (target, _label, _exposure) = protected_route_upstream_url(state, route).await.ok()?;
    let card_url = upstream_card_url(target);
    let key = format!("{}\n{card_url}", route.name);
    if let Some(cached) = cached_upstream_card(&key) {
        return cached;
    }
    // Edited routes leave their old keys behind: drop locks nobody holds,
    // as the CIMD fetch locks do.
    if UPSTREAM_CARD_FETCHES.len() >= UPSTREAM_CARD_CACHE_MAX_ENTRIES {
        UPSTREAM_CARD_FETCHES.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    let fetch = Arc::clone(
        UPSTREAM_CARD_FETCHES
            .entry(key.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .value(),
    );
    let _fetching = fetch.lock().await;
    // Another caller may have fetched it while this one waited.
    if let Some(cached) = cached_upstream_card(&key) {
        return cached;
    }
    let card = fetch_upstream_card(&CARD_HTTP_CLIENT, card_url, &route.name).await;
    store_upstream_card(key, card.clone());
    card
}

/// Card fetches are triggered by unauthenticated requests, so they never
/// follow a backend redirect. The shared protected MCP client follows
/// same-origin 307 and 308 redirects for proxied MCP traffic.
static CARD_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    // See api/state.rs::build_protected_mcp_http_client for why this call is
    // needed under "rustls-no-provider" -- idempotent, safe to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("server card HTTP client configuration is valid")
});

/// `<backend MCP URL>/server-card`, the location SEP-2127 recommends.
fn upstream_card_url(mut target: reqwest::Url) -> reqwest::Url {
    let path = format!(
        "{}{}",
        target.path().trim_end_matches('/'),
        super::super::server_card::SERVER_CARD_SUFFIX
    );
    target.set_path(&path);
    target.set_query(None);
    target.set_fragment(None);
    target
}

#[allow(clippy::option_option)]
fn cached_upstream_card(key: &str) -> Option<Option<Value>> {
    let cache = UPSTREAM_CARD_CACHE.lock().ok()?;
    cache
        .get(key)
        .filter(|entry| entry.fetched_at.elapsed() < UPSTREAM_CARD_CACHE_TTL)
        .map(|entry| entry.card.clone())
}

fn store_upstream_card(key: String, card: Option<Value>) {
    let Ok(mut cache) = UPSTREAM_CARD_CACHE.lock() else {
        return;
    };
    if cache.len() >= UPSTREAM_CARD_CACHE_MAX_ENTRIES {
        cache.retain(|_, entry| entry.fetched_at.elapsed() < UPSTREAM_CARD_CACHE_TTL);
        if cache.len() >= UPSTREAM_CARD_CACHE_MAX_ENTRIES {
            cache.clear();
        }
    }
    cache.insert(
        key,
        CachedUpstreamCard {
            fetched_at: Instant::now(),
            card,
        },
    );
}

async fn fetch_upstream_card(
    client: &reqwest::Client,
    url: reqwest::Url,
    route: &str,
) -> Option<Value> {
    let response = match client
        .get(url)
        .header(
            header::ACCEPT,
            "application/mcp-server-card+json, application/json;q=0.9",
        )
        .timeout(UPSTREAM_CARD_FETCH_TIMEOUT)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(route, kind = "network_error", error = %error.without_url(), "protected MCP route server card fetch failed");
            return None;
        }
    };
    let status = response.status();
    if status.is_redirection() {
        tracing::warn!(
            route,
            status = status.as_u16(),
            "protected MCP route server card redirect not followed"
        );
        return None;
    }
    if !status.is_success() {
        tracing::info!(
            route,
            status = status.as_u16(),
            "protected MCP route backend publishes no server card"
        );
        return None;
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            tracing::warn!(
                route,
                kind = "network_error",
                "protected MCP route server card body read failed"
            );
            return None;
        };
        if body.len() + chunk.len() > UPSTREAM_CARD_MAX_BYTES {
            tracing::warn!(
                route,
                kind = "too_large",
                limit = UPSTREAM_CARD_MAX_BYTES,
                "protected MCP route server card exceeded size limit"
            );
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(card) if card.is_object() => Some(card),
        _ => {
            tracing::warn!(
                route,
                kind = "decode_error",
                "protected MCP route server card is not a JSON object"
            );
            None
        }
    }
}

/// Rebuild a backend's card for publication at `public_resource`.
///
/// Keeps only validated identity fields (`name`, `version`, `description`,
/// `title`, HTTPS `websiteUrl` and `repository`, HTTPS or `data:image/`
/// icons) and the protocol versions of the backend's streamable HTTP remote.
/// Everything else, including the backend's URLs, headers, variables,
/// `extensionsInfo` and `_meta`, is dropped. Returns `None` when a required
/// field is missing or invalid.
pub(crate) fn republish_upstream_card(
    upstream: &Value,
    public_resource: &str,
    headers: Option<Value>,
    route_name: &str,
) -> Option<Value> {
    let name = upstream
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| valid_card_name(name))?;
    let version = upstream
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| !version.trim().is_empty() && version.len() <= 255)?;
    let description = bounded_text(upstream.get("description"))?;

    let mut card = Map::new();
    card.insert("$schema".into(), json!(SERVER_CARD_SCHEMA_URL));
    card.insert("name".into(), json!(name));
    card.insert("version".into(), json!(version));
    card.insert("description".into(), json!(description));
    if let Some(title) = bounded_text(upstream.get("title")) {
        card.insert("title".into(), json!(title));
    }
    if let Some(website) = upstream
        .get("websiteUrl")
        .and_then(Value::as_str)
        .filter(|url| is_https_url(url))
    {
        card.insert("websiteUrl".into(), json!(website));
    }
    if let Some(repository) = upstream.get("repository").and_then(sanitize_repository) {
        card.insert("repository".into(), repository);
    }
    let icons: Vec<Value> = upstream
        .get("icons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(sanitize_icon)
        .take(MAX_ICONS)
        .collect();
    if !icons.is_empty() {
        card.insert("icons".into(), Value::Array(icons));
    }
    card.insert(
        "remotes".into(),
        json!([streamable_http_remote(
            public_resource,
            headers,
            upstream_protocol_versions(upstream),
        )]),
    );
    card.insert(
        "_meta".into(),
        json!({ LABBY_META_KEY: { "proxied": true, "route": route_name } }),
    );
    Some(Value::Object(card))
}

/// SEP-2127 `name`: reverse-DNS namespace, one `/`, 3-200 characters.
fn valid_card_name(name: &str) -> bool {
    let Some((namespace, server)) = name.split_once('/') else {
        return false;
    };
    (3..=200).contains(&name.len())
        && !namespace.is_empty()
        && !server.is_empty()
        && namespace
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-'))
        && server.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

fn bounded_text(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty()).then(|| truncate_chars(text, CARD_TEXT_MAX_CHARS))
}

fn is_https_url(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| url.scheme() == "https" && url.host_str().is_some())
}

fn sanitize_repository(repository: &Value) -> Option<Value> {
    let url = repository
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| is_https_url(url))?;
    let source = repository
        .get("source")
        .and_then(Value::as_str)
        .filter(|source| !source.is_empty() && source.len() <= 64)?;
    let mut sanitized = json!({ "url": url, "source": source });
    for field in ["subfolder", "id"] {
        if let Some(value) = repository
            .get(field)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 255)
        {
            sanitized[field] = json!(value);
        }
    }
    Some(sanitized)
}

fn sanitize_icon(icon: &Value) -> Option<Value> {
    let src = icon
        .get("src")
        .and_then(Value::as_str)
        .filter(|src| is_https_url(src) || src.starts_with("data:image/"))?;
    let mut sanitized = json!({ "src": src });
    if let Some(mime_type) = icon
        .get("mimeType")
        .and_then(Value::as_str)
        .filter(|mime| mime.starts_with("image/") && mime.len() <= 64)
    {
        sanitized["mimeType"] = json!(mime_type);
    }
    if let Some(sizes) = icon.get("sizes").and_then(Value::as_array) {
        let sizes: Vec<&str> = sizes
            .iter()
            .filter_map(Value::as_str)
            .filter(|size| size.len() <= 16)
            .collect();
        if !sizes.is_empty() {
            sanitized["sizes"] = json!(sizes);
        }
    }
    if let Some(theme) = icon
        .get("theme")
        .and_then(Value::as_str)
        .filter(|theme| matches!(*theme, "light" | "dark"))
    {
        sanitized["theme"] = json!(theme);
    }
    Some(sanitized)
}

/// Protocol versions from the backend's first streamable HTTP remote.
fn upstream_protocol_versions(upstream: &Value) -> Option<Vec<String>> {
    let remote = upstream
        .get("remotes")?
        .as_array()?
        .iter()
        .find(|remote| remote.get("type").and_then(Value::as_str) == Some("streamable-http"))?;
    let versions: Vec<String> = remote
        .get("supportedProtocolVersions")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter(|version| is_protocol_version(version))
        .map(str::to_owned)
        .collect();
    (!versions.is_empty()).then_some(versions)
}

/// MCP protocol versions are `YYYY-MM-DD` dates.
fn is_protocol_version(version: &str) -> bool {
    let bytes = version.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}
