//! Files extension relay: Labby carries file bytes between its caller and an
//! upstream's target (SEP-3635 "Gateways").
//!
//! When a target needs relaying (see [`should_relay`]), Labby replaces it
//! with a `path` target under the caller's own MCP address:
//! `<mcp address>/labby-files/<ticket>`, with `credentials: "include"`, the
//! original `method`, no `form`, and an `expiresAt` no later than the
//! original's. The ticket is encrypted and authenticated with the
//! installation key and holds everything the transfer needs: the upstream,
//! the OAuth subject Labby used for it, the original target, and for an
//! upload the `FileInput` metadata a multipart form needs. Nothing is stored,
//! so any Labby process of the installation can serve the transfer. The
//! caller's identity and the route are the ticket's associated data, so a
//! ticket opens only for the caller and on the route it was issued to. The
//! route's current access rules are checked again on every transfer.
//!
//! When the caller sends the file, Labby opens the transfer to the original
//! target and streams the body through, building the multipart body around it
//! for a `form` target, and answers `2xx` only after the target did. A
//! download streams back the same way, with the size enforced as it streams
//! and the digest checked at the end of a whole-file response; a failed check
//! aborts the response instead of completing it.
//!
//! Upstream `path` targets resolve against the upstream's MCP address, and an
//! `include` target gets Labby's own credential for that upstream, never the
//! caller's (see `labby_gateway::files_transfer`).
//!
//! Tickets, targets, headers and credentials are secrets until they expire:
//! nothing here logs them, and no answer echoes them.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use futures::TryStreamExt as _;
use labby_gateway::files_transfer::{self, Direction, FileMeta, TransferError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::FilesRelayMode;
use crate::mcp::bound_access::ProjectAccessObservation;
use crate::mcp::context::team_credential_valid;
use crate::mcp::files_extension::{FilesSettings, state_key};
use crate::mcp::route_scope::McpRouteScope;

/// The path segment, under each MCP address, that serves relay transfers.
pub(crate) const RELAY_SEGMENT: &str = crate::api::route_observability::FILES_RELAY_SEGMENT;

/// Longest relay ticket Labby hands out. Keeps the target's URL well under
/// what proxies accept; a target too large to fit fails the call instead.
const MAX_TICKET_CHARS: usize = 6_000;

/// Upper bound on a ticket's lifetime, matching the sealed `requestState`.
const TICKET_TTL: Duration = Duration::from_hours(2);

/// The verified caller a ticket is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RelayCaller(Vec<u8>);

impl RelayCaller {
    /// Bind to the request's verified identity: the authenticated subject and
    /// per-actor key. An unauthenticated deployment binds every caller alike,
    /// as its MCP route does. `route` is the route the ticket is issued on, so
    /// it opens under no other route's rules.
    pub(crate) fn from_auth(route: &McpRouteScope, auth: Option<&labby_auth::AuthContext>) -> Self {
        let subject = auth.map(|auth| auth.sub.as_str());
        let actor = auth.and_then(|auth| auth.actor_key.as_deref());
        let route = route.label();
        Self(serde_json::to_vec(&("lbrelay2", route, subject, actor)).unwrap_or_default())
    }
}

/// What a relay ticket carries.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ticket {
    /// `u` for an upload, `d` for a download.
    #[serde(rename = "k")]
    kind: char,
    #[serde(rename = "up")]
    upstream: String,
    #[serde(rename = "os", default, skip_serializing_if = "Option::is_none")]
    oauth_subject: Option<String>,
    /// The upstream's original target.
    #[serde(rename = "t")]
    target: Value,
    #[serde(rename = "f", default, skip_serializing_if = "Option::is_none")]
    file: Option<FileMeta>,
    /// Unix seconds after which the ticket no longer opens.
    #[serde(rename = "x")]
    expires: i64,
}

/// Whether Labby relays `target` under `mode`.
pub(crate) fn should_relay(target: &Map<String, Value>, mode: FilesRelayMode) -> bool {
    match mode {
        FilesRelayMode::Off => false,
        FilesRelayMode::All => true,
        FilesRelayMode::PathIncludeOnly => {
            target.get("path").is_some_and(|path| !path.is_null())
                || target.get("credentials").and_then(Value::as_str) == Some("include")
        }
    }
}

/// Everything needed to issue relay targets for one upstream response.
pub(crate) struct RelayIssuer<'a> {
    pub(crate) upstream: &'a str,
    pub(crate) oauth_subject: Option<&'a str>,
    pub(crate) caller: RelayCaller,
    pub(crate) arguments: Option<&'a Map<String, Value>>,
    pub(crate) settings: FilesSettings,
}

impl RelayIssuer<'_> {
    /// Replace an upload target with Labby's own. `bytes_so_far` counts the
    /// relayed bytes of this call against the per-call limit.
    pub(crate) fn relay_upload(
        &self,
        target: &Map<String, Value>,
        bytes_so_far: &mut u64,
    ) -> Result<Value, &'static str> {
        let file_id = target
            .get("fileId")
            .and_then(Value::as_str)
            .ok_or("an upload target has no fileId")?;
        let file = self
            .arguments
            .and_then(|arguments| find_file_input(arguments, file_id, 0))
            .ok_or("an upload target names a file the call does not declare")?;
        if file.size > self.settings.max_file_bytes {
            return Err("a file is larger than this Labby relays");
        }
        *bytes_so_far = bytes_so_far.saturating_add(file.size);
        if *bytes_so_far > self.settings.max_call_bytes {
            return Err("the files of this call are larger in total than this Labby relays");
        }
        let expires = relay_expiry(target)?;
        let mut relayed = Map::new();
        relayed.insert("fileId".into(), Value::String(file_id.to_owned()));
        if let Some(method) = target.get("method").filter(|method| !method.is_null()) {
            relayed.insert("method".into(), method.clone());
        }
        // Without a form the caller must send the target's own Content-Type
        // and no other; Labby sends the original headers itself.
        if target.get("form").is_none_or(Value::is_null)
            && let Some(content_type) =
                target
                    .get("headers")
                    .and_then(Value::as_object)
                    .and_then(|headers| {
                        headers
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                    })
        {
            let mut headers = Map::new();
            headers.insert("Content-Type".into(), content_type.1.clone());
            relayed.insert("headers".into(), Value::Object(headers));
        }
        let ticket = Ticket {
            kind: 'u',
            upstream: self.upstream.to_owned(),
            oauth_subject: self.oauth_subject.map(str::to_owned),
            target: Value::Object(target.clone()),
            file: Some(file),
            expires: expires.as_second(),
        };
        self.finish(relayed, &ticket, expires)
    }

    /// Replace a download target with Labby's own. `bytes_so_far` counts the
    /// relayed bytes of this result against the per-call limit.
    pub(crate) fn relay_download(
        &self,
        target: &Map<String, Value>,
        bytes_so_far: &mut u64,
    ) -> Result<Value, &'static str> {
        let size = target
            .get("size")
            .and_then(Value::as_u64)
            .ok_or("a download target has no valid size")?;
        if size > self.settings.max_file_bytes {
            return Err("the file is larger than this Labby relays");
        }
        *bytes_so_far = bytes_so_far.saturating_add(size);
        if *bytes_so_far > self.settings.max_call_bytes {
            return Err("the files of this result are larger in total than this Labby relays");
        }
        let expires = relay_expiry(target)?;
        let mut relayed = Map::new();
        for member in ["name", "mimeType", "size", "digest"] {
            if let Some(value) = target.get(member).filter(|value| !value.is_null()) {
                relayed.insert(member.into(), value.clone());
            }
        }
        let ticket = Ticket {
            kind: 'd',
            upstream: self.upstream.to_owned(),
            oauth_subject: self.oauth_subject.map(str::to_owned),
            target: Value::Object(target.clone()),
            file: None,
            expires: expires.as_second(),
        };
        self.finish(relayed, &ticket, expires)
    }

    fn finish(
        &self,
        mut relayed: Map<String, Value>,
        ticket: &Ticket,
        expires: jiff::Timestamp,
    ) -> Result<Value, &'static str> {
        let token = seal_ticket(ticket, &self.caller).ok_or("Labby could not secure its target")?;
        if token.len() > MAX_TICKET_CHARS {
            return Err("its target is too large for Labby to relay");
        }
        relayed.insert(
            "path".into(),
            Value::String(format!("/{RELAY_SEGMENT}/{token}")),
        );
        relayed.insert("credentials".into(), Value::String("include".into()));
        relayed.insert("expiresAt".into(), Value::String(expires.to_string()));
        Ok(Value::Object(relayed))
    }
}

/// The relay target's expiry: the original's, or the ticket lifetime when
/// that is sooner or the original has none.
fn relay_expiry(target: &Map<String, Value>) -> Result<jiff::Timestamp, &'static str> {
    let cap = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::try_from(TICKET_TTL).map_err(|_| "time overflow")?)
        .map_err(|_| "time overflow")?;
    match target.get("expiresAt").filter(|value| !value.is_null()) {
        None => Ok(cap),
        Some(value) => {
            let original = value
                .as_str()
                .and_then(|value| value.parse::<jiff::Timestamp>().ok())
                .ok_or("a target's expiresAt is not an RFC 3339 time")?;
            // Round down to whole seconds so the relay never outlives it.
            let original = jiff::Timestamp::from_second(original.as_second())
                .map_err(|_| "a target's expiresAt is out of range")?;
            Ok(original.min(cap))
        }
    }
}

/// Find the `FileInput` whose `id` is `file_id` in the call's arguments.
fn find_file_input(value: &Map<String, Value>, file_id: &str, depth: usize) -> Option<FileMeta> {
    if depth > 16 {
        return None;
    }
    if value.get("id").and_then(Value::as_str) == Some(file_id)
        && value.get("size").is_some_and(Value::is_u64)
    {
        return serde_json::from_value(Value::Object(value.clone())).ok();
    }
    value
        .values()
        .find_map(|child| find_file_input_in(child, file_id, depth + 1))
}

/// Look through any object or array, at any nesting, within the depth bound.
fn find_file_input_in(value: &Value, file_id: &str, depth: usize) -> Option<FileMeta> {
    if depth > 16 {
        return None;
    }
    match value {
        Value::Object(object) => find_file_input(object, file_id, depth),
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_file_input_in(item, file_id, depth + 1)),
        _ => None,
    }
}

fn ticket_cipher() -> Option<XChaCha20Poly1305> {
    XChaCha20Poly1305::new_from_slice(&state_key()?.ticket_key).ok()
}

fn seal_ticket(ticket: &Ticket, caller: &RelayCaller) -> Option<String> {
    use base64::Engine as _;
    let cipher = ticket_cipher()?;
    let plaintext = serde_json::to_vec(ticket).ok()?;
    let mut nonce = [0_u8; 24];
    getrandom::fill(&mut nonce).ok()?;
    let sealed = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &caller.0,
            },
        )
        .ok()?;
    let mut bytes = Vec::with_capacity(1 + nonce.len() + sealed.len());
    bytes.push(1);
    bytes.extend_from_slice(&nonce);
    bytes.extend_from_slice(&sealed);
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn open_ticket(token: &str, caller: &RelayCaller) -> Option<Ticket> {
    use base64::Engine as _;
    if token.len() > MAX_TICKET_CHARS {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(token)
        .ok()?;
    let (&version, rest) = bytes.split_first()?;
    if version != 1 || rest.len() < 24 {
        return None;
    }
    let (nonce, sealed) = rest.split_at(24);
    let plaintext = ticket_cipher()?
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: sealed,
                aad: &caller.0,
            },
        )
        .ok()?;
    let ticket: Ticket = serde_json::from_slice(&plaintext).ok()?;
    (ticket.expires > jiff::Timestamp::now().as_second()).then_some(ticket)
}

/// Where a relay request finds the gateway it transfers through, and the
/// route whose access rules it follows.
#[derive(Clone)]
pub(crate) struct RelayRuntime {
    pub(crate) manager: Option<Arc<crate::dispatch::gateway::manager::GatewayManager>>,
    pub(crate) route_scope: McpRouteScope,
    pub(crate) access_runtime: Arc<crate::access::AccessRuntime>,
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        text,
    )
        .into_response()
}

/// Log a failed transfer and answer the caller. A [`TransferError`] names no
/// target, header or credential.
fn transfer_failed(upstream: &str, error: TransferError) -> Response {
    tracing::warn!(
        surface = "mcp",
        service = "files",
        action = "files.relay",
        upstream,
        error = %error,
        "file relay failed"
    );
    plain(
        StatusCode::BAD_GATEWAY,
        "Labby could not complete the transfer with the upstream's target.",
    )
}

/// The address a relayed target resolves against. An upstream without an
/// HTTP MCP address (stdio, WebSocket, a Unix socket) can still issue
/// presigned `url` targets with `credentials: "omit"`, which need none; only
/// `path` and `include` targets do.
pub(crate) fn base_address(mcp_url: Option<url::Url>, target: &Value) -> Option<url::Url> {
    if mcp_url.is_some() {
        return mcp_url;
    }
    let needs_address = target.get("path").is_some_and(|path| !path.is_null())
        || target.get("credentials").and_then(Value::as_str) == Some("include");
    if needs_address {
        return None;
    }
    url::Url::parse("https://no-mcp-address.invalid/").ok()
}

/// The ticket in a relay request path, if the path is a relay path.
pub(crate) fn relay_token(path: &str) -> Option<&str> {
    let (_, rest) = path.rsplit_once(&format!("/{RELAY_SEGMENT}/"))?;
    (!rest.is_empty() && !rest.contains('/')).then_some(rest)
}

/// Serve one relay transfer. The request must already carry its verified
/// [`labby_auth::AuthContext`], as every request under an MCP address does.
pub(crate) async fn serve(runtime: RelayRuntime, request: Request<Body>) -> Response {
    let caller = RelayCaller::from_auth(
        &runtime.route_scope,
        request.extensions().get::<labby_auth::AuthContext>(),
    );
    let Some(token) = relay_token(request.uri().path()) else {
        return plain(StatusCode::NOT_FOUND, "Not found.");
    };
    let Some(ticket) = open_ticket(token, &caller) else {
        // Unknown, foreign, tampered and expired tickets look the same.
        return plain(StatusCode::NOT_FOUND, "Not found.");
    };
    // A transfer is direct use of an upstream tool's file, so it follows the
    // route's current access like the call that offered it. Refusals look like
    // an unknown ticket.
    let project_unavailable = matches!(
        request.extensions().get::<ProjectAccessObservation>(),
        Some(ProjectAccessObservation::Unavailable)
    );
    if project_unavailable
        || !runtime.route_scope.exposes_tools()
        || !runtime.route_scope.allows_upstream(&ticket.upstream)
    {
        return plain(StatusCode::NOT_FOUND, "Not found.");
    }
    let settings = crate::mcp::files_extension::settings();
    let Some(manager) = runtime.manager.as_ref() else {
        return plain(StatusCode::BAD_GATEWAY, "The upstream is not available.");
    };
    if runtime.route_scope.is_root()
        && !crate::mcp::context::admin_only_upstreams_allowed(
            request.extensions().get::<labby_auth::AuthContext>(),
            request
                .extensions()
                .get::<labby_auth::auth_context::AccessTokenId>()
                .map(|id| id.0.as_ref()),
        )
        && manager.is_admin_only_upstream(&ticket.upstream).await
    {
        return plain(StatusCode::NOT_FOUND, "Not found.");
    }
    let Some(config) = manager
        .upstream_config(&ticket.upstream)
        .await
        .filter(|config| config.enabled)
    else {
        return plain(StatusCode::BAD_GATEWAY, "The upstream is not available.");
    };
    // As on a tool call, only an OAuth upstream uses the Team's credential.
    if config.oauth.is_some()
        && !team_credential_valid(
            &runtime.route_scope,
            &runtime.access_runtime,
            &ticket.upstream,
        )
        .await
    {
        return plain(StatusCode::NOT_FOUND, "Not found.");
    }
    let Some(mcp_url) = base_address(files_transfer::upstream_mcp_url(&config), &ticket.target)
    else {
        return plain(
            StatusCode::BAD_GATEWAY,
            "The upstream has no HTTP address to transfer through.",
        );
    };
    let direction = if ticket.kind == 'u' {
        Direction::Upload
    } else {
        Direction::Download
    };
    let includes = ticket.target.get("credentials").and_then(Value::as_str) == Some("include");
    let credential = if includes {
        match files_transfer::upstream_credential(
            &config,
            ticket.oauth_subject.as_deref(),
            manager.oauth_client_cache().as_ref(),
        )
        .await
        {
            Ok(credential) => credential,
            Err(error) => return transfer_failed(&ticket.upstream, error),
        }
    } else {
        files_transfer::UpstreamCredential::default()
    };
    let target = match files_transfer::resolve_target(
        &ticket.target,
        direction,
        &mcp_url,
        &credential,
        settings.target_policy,
    ) {
        Ok(target) => target,
        Err(error) => return transfer_failed(&ticket.upstream, error),
    };

    match direction {
        Direction::Upload => {
            if request.method() != target.method() {
                return plain(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            let Some(file) = ticket.file else {
                return plain(StatusCode::NOT_FOUND, "Not found.");
            };
            relay_upload(request, &ticket.upstream, &target, &file, settings).await
        }
        Direction::Download => {
            if request.method() != Method::GET {
                return plain(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            relay_download(
                request.headers(),
                &ticket.upstream,
                &target,
                &ticket.target,
                settings,
            )
            .await
        }
    }
}

async fn relay_upload(
    request: Request<Body>,
    upstream: &str,
    target: &files_transfer::ResolvedTarget,
    file: &FileMeta,
    settings: FilesSettings,
) -> Response {
    let Some(length) = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return plain(StatusCode::LENGTH_REQUIRED, "Content-Length is required.");
    };
    // Never send more than the declared size. A shorter body passes through:
    // the upstream confirms what arrived before it runs the tool.
    if length > file.size || length > settings.max_file_bytes {
        return plain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The body is larger than the file's declared size.",
        );
    }
    let body: files_transfer::ByteStream = Box::pin(
        request
            .into_body()
            .into_data_stream()
            .map_err(std::io::Error::other),
    );
    let sent = FileMeta {
        size: length,
        ..file.clone()
    };
    match files_transfer::upload(target, &sent, body, length, settings.target_policy).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => transfer_failed(upstream, error),
    }
}

async fn relay_download(
    headers: &HeaderMap,
    upstream: &str,
    target: &files_transfer::ResolvedTarget,
    original: &Value,
    settings: FilesSettings,
) -> Response {
    let range = headers.get(header::RANGE);
    let open = match files_transfer::open_download(target, range, settings.target_policy).await {
        Ok(open) => open,
        Err(error) => return transfer_failed(upstream, error),
    };
    let size = original.get("size").and_then(Value::as_u64).unwrap_or(0);
    let digest = original
        .get("digest")
        .and_then(|digest| digest.get("value"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let status = open.status;
    let passed = open.headers.clone();
    let body = open.into_checked_stream(size, digest, settings.max_file_bytes);
    let mut response = Response::new(Body::from_stream(body));
    *response.status_mut() = status;
    for (name, value) in &passed {
        response.headers_mut().append(name.clone(), value.clone());
    }
    response
}

#[cfg(test)]
#[path = "files_relay_tests.rs"]
mod tests;
