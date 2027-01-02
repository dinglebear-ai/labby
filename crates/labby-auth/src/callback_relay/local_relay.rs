//! Loopback-only OAuth callback forwarder.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::Response,
    routing::any,
};
use serde_json::json;
use tokio::net::TcpListener;
use url::form_urlencoded;

const MAX_CALLBACK_QUERY_BYTES: usize = 8 * 1024;
const MAX_CALLBACK_RESPONSE_BYTES: usize = 1024 * 1024;

use crate::callback_relay::error::OauthRelayError;
use crate::callback_relay::target::{
    ResolvedTarget, build_forward_url, filter_hop_by_hop_request_headers,
    filter_hop_by_hop_response_headers,
};

#[derive(Debug, Clone)]
pub struct LocalRelayConfig {
    pub bind_addr: SocketAddr,
    pub resolved_target: ResolvedTarget,
    pub request_timeout: Duration,
}

#[derive(Clone)]
struct RelayState {
    resolved_target: ResolvedTarget,
    request_timeout: Duration,
    client: reqwest::Client,
}

pub async fn run_local_relay(config: LocalRelayConfig) -> Result<(), OauthRelayError> {
    let bind_addr = config.bind_addr;
    let listener = bind_local_relay_listener(bind_addr).await?;
    serve_local_relay(listener, config).await
}

pub async fn bind_local_relay_listener(
    bind_addr: SocketAddr,
) -> Result<TcpListener, OauthRelayError> {
    TcpListener::bind(bind_addr)
        .await
        .map_err(|source| OauthRelayError::Bind {
            bind_addr: bind_addr.to_string(),
            source,
        })
}

pub async fn serve_local_relay(
    listener: TcpListener,
    config: LocalRelayConfig,
) -> Result<(), OauthRelayError> {
    let bind_addr = config.bind_addr;

    tracing::info!(
        surface = "oauth_relay",
        bind_addr = %config.bind_addr,
        machine_id = ?config.resolved_target.machine_id,
        default_port = ?config.resolved_target.default_port,
        target = %redact_forward_target(&config.resolved_target.target_url),
        "oauth relay local listener ready"
    );

    // See api/state.rs::build_protected_mcp_http_client for why this call is
    // needed under "rustls-no-provider" -- idempotent, safe to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let state = RelayState {
        resolved_target: config.resolved_target,
        request_timeout: config.request_timeout,
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(config.request_timeout)
            .no_gzip()
            .build()
            .map_err(|source| OauthRelayError::ClientBuild {
                detail: source.to_string(),
            })?,
    };

    let app = Router::new()
        .fallback(any(relay_callback))
        .with_state(state);
    axum::serve(listener, app)
        .await
        .map_err(|source| OauthRelayError::Bind {
            bind_addr: bind_addr.to_string(),
            source,
        })
}

async fn relay_callback(
    State(state): State<RelayState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !matches!(method, Method::GET | Method::POST) {
        return json_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "oauth relay only supports GET and POST callback requests",
        );
    }
    if uri
        .query()
        .is_some_and(|query| query.len() > MAX_CALLBACK_QUERY_BYTES)
    {
        tracing::warn!(
            surface = "oauth_relay",
            method = %method,
            path = %uri.path(),
            query_bytes = uri.query().map_or(0, str::len),
            max_query_bytes = MAX_CALLBACK_QUERY_BYTES,
            "oauth relay rejected oversized callback query"
        );
        return json_error(
            StatusCode::URI_TOO_LONG,
            "oauth callback query is too large",
        );
    }

    let suffix_path =
        match suffix_path_for_request(state.resolved_target.target_url.path(), uri.path()) {
            Ok(path) => path,
            Err(detail) => return json_error(StatusCode::NOT_FOUND, detail),
        };
    let query_items = parse_query_items(uri.query());
    let query_refs = query_items
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect::<Vec<_>>();
    let forward_url =
        match build_forward_url(&state.resolved_target.target_url, &suffix_path, &query_refs) {
            Ok(url) => url,
            Err(error) => {
                return json_error(StatusCode::BAD_GATEWAY, error.to_string());
            }
        };
    let target_host = forward_url.host_str().unwrap_or("unknown").to_string();
    let redacted_target = redact_forward_target(&forward_url);

    let mut request = state
        .client
        .request(method.clone(), forward_url.clone())
        .timeout(state.request_timeout);
    for (name, value) in &filter_hop_by_hop_request_headers(&headers) {
        request = request.header(name, value);
    }
    if let Some(machine_id) = state.resolved_target.machine_id.as_deref() {
        request = request.header("x-lab-oauth-relay-machine-id", machine_id);
    }
    if !body.is_empty() {
        request = request.body(body.clone());
    }

    let start = Instant::now();
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            let detail = OauthRelayError::UpstreamTimeout {
                target: redacted_target.clone(),
                timeout_ms: state.request_timeout.as_millis() as u64,
            }
            .to_string();
            tracing::warn!(
                surface = "oauth_relay",
                method = %method,
                path = %uri.path(),
                machine_id = ?state.resolved_target.machine_id,
                target_host,
                elapsed_ms = start.elapsed().as_millis(),
                "oauth relay target timed out"
            );
            return json_error(StatusCode::GATEWAY_TIMEOUT, detail);
        }
        Err(error) => {
            let detail = format_upstream_error(&forward_url, &redacted_target, &error);
            tracing::warn!(
                surface = "oauth_relay",
                method = %method,
                path = %uri.path(),
                machine_id = ?state.resolved_target.machine_id,
                target_host,
                elapsed_ms = start.elapsed().as_millis(),
                error = %detail,
                "oauth relay forward failed"
            );
            return json_error(StatusCode::BAD_GATEWAY, detail);
        }
    };

    let status = response.status();
    let response_headers = filter_hop_by_hop_response_headers(response.headers());
    let response_body = match labby_runtime::response_body::read_response_body_capped(
        response,
        MAX_CALLBACK_RESPONSE_BYTES,
    )
    .await
    {
        Ok(bytes) => Bytes::from(bytes),
        Err(labby_runtime::response_body::CappedResponseBodyError::TooLarge { .. }) => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                "oauth relay target response_too_large",
            );
        }
        Err(labby_runtime::response_body::CappedResponseBodyError::Transport(error))
            if error.is_timeout() =>
        {
            return json_error(
                StatusCode::GATEWAY_TIMEOUT,
                OauthRelayError::UpstreamTimeout {
                    target: redacted_target,
                    timeout_ms: state.request_timeout.as_millis() as u64,
                }
                .to_string(),
            );
        }
        Err(error) => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                format_response_body_error(&forward_url, &error),
            );
        }
    };

    let elapsed = start.elapsed();
    tracing::info!(
        surface = "oauth_relay",
        method = %method,
        path = %uri.path(),
        machine_id = ?state.resolved_target.machine_id,
        target_host,
        status = %status,
        elapsed_ms = elapsed.as_millis(),
        "oauth relay forward complete"
    );

    build_response(status, &response_headers, response_body)
}

fn build_response(status: StatusCode, headers: &HeaderMap, body: Bytes) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().extend(headers.clone());
    response
}

fn json_error(status: StatusCode, detail: impl Into<String>) -> Response {
    let body = Body::from(json!({ "detail": detail.into() }).to_string());
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

fn suffix_path_for_request(
    target_base_path: &str,
    request_path: &str,
) -> Result<String, &'static str> {
    let normalized_base = target_base_path.trim_end_matches('/');
    let request_path = request_path.trim_end_matches('/');
    let suffix = if request_path == normalized_base {
        ""
    } else if normalized_base.is_empty() {
        request_path
    } else if let Some(rest) = request_path.strip_prefix(normalized_base) {
        match rest.strip_prefix('/') {
            Some(rest) => rest,
            None if rest.is_empty() => "",
            None => return Err("path not under relay target"),
        }
    } else {
        request_path
    };

    Ok(suffix.trim_matches('/').to_string())
}

fn parse_query_items(query: Option<&str>) -> Vec<(String, String)> {
    query
        .map(|query| {
            form_urlencoded::parse(query.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn redact_forward_target(url: &reqwest::Url) -> String {
    let mut redacted = url.clone();
    let _ = redacted.set_username("");
    let _ = redacted.set_password(None);
    redacted.set_query(None);
    redacted.set_fragment(None);
    redacted.to_string()
}

fn format_upstream_error(
    url: &reqwest::Url,
    redacted_target: &str,
    error: &reqwest::Error,
) -> String {
    let sanitized_source = error.to_string().replace(url.as_str(), redacted_target);
    format!(
        "failed to reach oauth relay target `{}`: {}",
        redacted_target, sanitized_source
    )
}

fn format_response_body_error(
    url: &reqwest::Url,
    error: &labby_runtime::response_body::CappedResponseBodyError,
) -> String {
    let redacted = redact_forward_target(url);
    match error {
        labby_runtime::response_body::CappedResponseBodyError::Transport(error) => {
            format_upstream_error(url, &redacted, error)
        }
        _ => format!("oauth relay target {redacted} response read failed: {error}"),
    }
}

#[cfg(test)]
mod tests;
