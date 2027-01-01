//! HTTP transfers for the MCP files extension (`io.modelcontextprotocol/files`).
//!
//! Labby performs a transfer in two places: as a relay, when it carries a
//! caller's bytes to an upstream's target or an upstream's file back to its
//! caller, and in Code Mode, when it uploads an artifact or saves a download
//! as one. Both follow the client rules of the working-group draft (SEP-3635)
//! for the hop to the upstream's target:
//!
//! - No redirects, no automatic retries, no transfer encodings, no proxy. A
//!   `3xx`, `401` or `403` answer is a failed transfer, and Labby never starts
//!   authorization discovery from one.
//! - A `url` target must be absolute `https` without userinfo. Its host must
//!   resolve only to globally reachable addresses, checked at connection time
//!   by the resolver below, so a name cannot rebind between the check and the
//!   connection. An operator allowlist may relax this for test and lab setups.
//! - A `path` target resolves under the upstream's own MCP address and goes to
//!   that server, which the operator already chose to connect to. It may use
//!   `http` only when that address is on loopback.
//! - `credentials: "include"` attaches Labby's own credential for that one
//!   upstream, and only on a `path` target or a `url` with the same origin as
//!   the upstream's MCP address. A caller's credential never leaves Labby.
//!
//! The adapted request building, multipart encoding and checks come from the
//! files extension example in the Rust SDK (rust-sdk pull request 1692,
//! `extensions/files/src/transfer.rs`), widened from its loopback-only store
//! to real targets.
//!
//! Target URLs, headers, form fields and bearer credentials are secrets until
//! they expire. Nothing here logs them, and no error carries them.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt};
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName,
    HeaderValue, RANGE,
};
use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Why a transfer did not happen or did not finish. Secret-free by
/// construction: no variant carries a URL, header, field or credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferError {
    /// The target breaks a rule, so Labby never sent anything to it.
    Refused(&'static str),
    /// The connection failed, or the body or connection broke off before the
    /// target answered.
    Unreachable,
    /// The target answered with this status, which is not a success.
    Status(u16),
    /// The bytes do not match the declared size or digest.
    Mismatch(&'static str),
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => write!(f, "the target was refused: {reason}"),
            Self::Unreachable => f.write_str("the transfer broke off before the target answered"),
            Self::Status(status) => write!(f, "the target answered HTTP {status}"),
            Self::Mismatch(reason) => write!(f, "the file failed a check: {reason}"),
        }
    }
}

impl std::error::Error for TransferError {}

/// How Labby treats addresses that are not globally reachable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetPolicy {
    /// Operator allowlist: permit `http` and non-global addresses for `url`
    /// targets. Meant for loopback test rigs; off by default.
    pub allow_private_url_targets: bool,
}

/// A FileInput's metadata, as the call's arguments declared it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMeta {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub mime_type: String,
    pub size: u64,
}

/// Where a target sends its bytes, checked and resolved.
#[derive(Clone)]
pub struct ResolvedTarget {
    url: url::Url,
    method: Method,
    headers: Vec<(HeaderName, HeaderValue)>,
    form: Option<Form>,
    via_path: bool,
    bearer: Option<String>,
    /// The upstream's configured headers, for an `include` target only.
    upstream_headers: Vec<(HeaderName, HeaderValue)>,
}

impl std::fmt::Debug for ResolvedTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the URL, headers, form or credential.
        f.debug_struct("ResolvedTarget")
            .field("method", &self.method)
            .field("via_path", &self.via_path)
            .field("form", &self.form.is_some())
            .finish_non_exhaustive()
    }
}

impl ResolvedTarget {
    /// The method the transfer uses.
    #[must_use]
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// Whether the original target sends the file as a multipart form.
    #[must_use]
    pub fn is_form(&self) -> bool {
        self.form.is_some()
    }

    /// The `Content-Type` the target asks for, when it lists one.
    #[must_use]
    pub fn content_type(&self) -> Option<&HeaderValue> {
        self.headers
            .iter()
            .find(|(name, _)| *name == CONTENT_TYPE)
            .map(|(_, value)| value)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Form {
    fields: Vec<Field>,
    #[serde(rename = "fileField")]
    file_field: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    name: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawTarget {
    #[serde(rename = "fileId")]
    _file_id: Option<String>,
    url: Option<String>,
    path: Option<String>,
    method: Option<String>,
    form: Option<Form>,
    headers: Option<std::collections::BTreeMap<String, String>>,
    credentials: String,
    expires_at: Option<String>,
    // Download-only members, checked by the caller.
    #[serde(rename = "name")]
    _name: Option<Value>,
    #[serde(rename = "mimeType")]
    _mime_type: Option<Value>,
    #[serde(rename = "size")]
    _size: Option<Value>,
    #[serde(rename = "digest")]
    _digest: Option<Value>,
    #[serde(rename = "_meta")]
    _meta: Option<Value>,
}

/// Which direction a target serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

/// Labby's credential for the upstream that issued a target: what Labby
/// attaches to a `credentials: "include"` transfer, exactly as on its own MCP
/// requests to that upstream.
#[derive(Clone, Default)]
pub struct UpstreamCredential {
    /// A bearer token, sent as `Authorization: Bearer <token>`.
    bearer: Option<String>,
    /// The upstream's configured `headers` and `headers_env`, such as an
    /// access-gateway service token.
    headers: Vec<(HeaderName, HeaderValue)>,
}

impl UpstreamCredential {
    /// Only a bearer token.
    #[must_use]
    pub fn bearer(token: impl Into<String>) -> Self {
        Self {
            bearer: Some(token.into()),
            headers: Vec::new(),
        }
    }

    /// Whether Labby holds nothing to attach.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bearer.is_none() && self.headers.is_empty()
    }
}

impl std::fmt::Debug for UpstreamCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamCredential")
            .field("bearer", &self.bearer.as_ref().map(|_| "<redacted>"))
            .field("headers", &self.headers.len())
            .finish()
    }
}

/// Labby's own credential for `config`, for a target with
/// `credentials: "include"`: the configured bearer token, or the OAuth access
/// token Labby holds for `oauth_subject` on that upstream, plus the
/// upstream's configured custom headers. Empty when none is configured, in
/// which case the target gets no credential.
///
/// # Errors
///
/// [`TransferError::Refused`] when a credential is configured but Labby cannot
/// obtain it: the transfer must not go out anonymously instead.
pub async fn upstream_credential(
    config: &labby_runtime::gateway_config::UpstreamConfig,
    oauth_subject: Option<&str>,
    oauth_cache: Option<&labby_auth::upstream::cache::OauthClientCache>,
) -> Result<UpstreamCredential, TransferError> {
    const UNAVAILABLE: TransferError =
        TransferError::Refused("Labby's credential for the upstream is not available");
    let headers = crate::upstream::pool::configured_custom_headers(config)
        .map_err(|_| UNAVAILABLE)?
        .into_iter()
        .map(|(name, mut value)| {
            value.set_sensitive(true);
            (name, value)
        })
        .collect();
    let bearer = if config.oauth.is_some() {
        let (Some(subject), Some(cache)) = (oauth_subject, oauth_cache) else {
            return Err(UNAVAILABLE);
        };
        let client = cache
            .get_or_build(config, subject)
            .await
            .map_err(|_| UNAVAILABLE)?;
        Some(client.get_access_token().await.map_err(|_| UNAVAILABLE)?)
    } else {
        config
            .bearer_token_env
            .as_deref()
            .map(crate::upstream::auth::required_bearer_token)
            .transpose()
            .map_err(|_| UNAVAILABLE)?
    };
    Ok(UpstreamCredential { bearer, headers })
}

/// The MCP address of an HTTP upstream, against which its `path` targets
/// resolve. `None` for stdio, websocket and Unix-socket upstreams.
#[must_use]
pub fn upstream_mcp_url(
    config: &labby_runtime::gateway_config::UpstreamConfig,
) -> Option<url::Url> {
    // Only a TCP/TLS HTTP upstream: a Unix-socket upstream's `url` is a
    // request target, and the transfer client cannot reach its socket.
    if config.effective_transport() != Some(labby_runtime::gateway_config::UpstreamTransport::Http)
    {
        return None;
    }
    let url = url::Url::parse(config.url.as_deref()?).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// In a target, a member whose value is `null` is absent.
fn omit_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            map.values_mut().for_each(omit_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(omit_nulls),
        _ => {}
    }
}

/// The draft's `path` grammar: `1*( "/" segment )`.
#[must_use]
pub fn is_valid_target_path(path: &str) -> bool {
    path.starts_with('/')
        && path[1..].split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'~' | b'.'))
        })
}

/// Append `path` to the path of `mcp_url`, before its query, without a
/// doubled `/`.
#[must_use]
pub fn resolve_path(mcp_url: &url::Url, path: &str) -> url::Url {
    let mut resolved = mcp_url.clone();
    resolved.set_fragment(None);
    let base = mcp_url.path().trim_end_matches('/');
    resolved.set_path(&format!("{base}{path}"));
    resolved
}

fn is_loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Headers a target must never set, beyond the draft's forbidden list, when
/// a Labby credential could ride along.
const CREDENTIALED_FORBIDDEN_HEADERS: &[&str] = &[
    "forwarded",
    "x-original-url",
    "x-rewrite-url",
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];

/// Headers that must not appear beside a multipart `form`, because the client
/// builds the body and its framing.
pub const FORM_FORBIDDEN_HEADERS: &[&str] = &[
    "content-type",
    "content-encoding",
    "content-range",
    "content-digest",
    "repr-digest",
];

/// Whether `name` can name a multipart form field without breaking its header.
#[must_use]
pub fn is_valid_form_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
}

/// Check a target's shape and resolve it against `mcp_url`, the issuing
/// upstream's MCP address.
///
/// # Errors
///
/// [`TransferError::Refused`] when the target breaks a rule.
pub fn resolve_target(
    target: &Value,
    direction: Direction,
    mcp_url: &url::Url,
    credential: &UpstreamCredential,
    policy: TargetPolicy,
) -> Result<ResolvedTarget, TransferError> {
    let mut raw = target.clone();
    omit_nulls(&mut raw);
    let raw: RawTarget = serde_json::from_value(raw)
        .map_err(|_| TransferError::Refused("the target does not have the draft's shape"))?;

    let include = match raw.credentials.as_str() {
        "omit" => false,
        "include" => true,
        _ => return Err(TransferError::Refused("credentials is not omit or include")),
    };
    if let Some(expires) = raw.expires_at.as_deref() {
        let deadline = expires
            .parse::<jiff::Timestamp>()
            .map_err(|_| TransferError::Refused("expiresAt is not an RFC 3339 time"))?;
        if deadline <= jiff::Timestamp::now() {
            return Err(TransferError::Refused("the target has expired"));
        }
    }

    let (url, via_path) = match (raw.url.as_deref(), raw.path.as_deref()) {
        (Some(url), None) => {
            let parsed = url::Url::parse(url)
                .map_err(|_| TransferError::Refused("the url is not an absolute URL"))?;
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(TransferError::Refused("the url carries userinfo"));
            }
            if parsed.host().is_none() {
                return Err(TransferError::Refused("the url has no host"));
            }
            match parsed.scheme() {
                "https" => {}
                "http" if policy.allow_private_url_targets => {}
                _ => return Err(TransferError::Refused("the url is not https")),
            }
            if include && parsed.origin() != mcp_url.origin() {
                return Err(TransferError::Refused(
                    "an include target's url is not at the upstream's own origin",
                ));
            }
            (parsed, false)
        }
        (None, Some(path)) => {
            if !is_valid_target_path(path) {
                return Err(TransferError::Refused("the path is not valid"));
            }
            if mcp_url.scheme() != "https" && !is_loopback_host(mcp_url) {
                return Err(TransferError::Refused(
                    "a path target over http needs a loopback MCP address",
                ));
            }
            (resolve_path(mcp_url, path), true)
        }
        _ => {
            return Err(TransferError::Refused(
                "a target must give exactly one of url and path",
            ));
        }
    };

    let method = match (direction, raw.method.as_deref()) {
        (Direction::Download, None) => Method::GET,
        (Direction::Download, Some(_)) => {
            return Err(TransferError::Refused("a download target sets a method"));
        }
        (Direction::Upload, None | Some("PUT")) => Method::PUT,
        (Direction::Upload, Some("POST")) => Method::POST,
        (Direction::Upload, Some(_)) => {
            return Err(TransferError::Refused("the method is not PUT or POST"));
        }
    };
    if raw.form.is_some() && (direction == Direction::Download || method != Method::POST) {
        return Err(TransferError::Refused("a form target does not use POST"));
    }

    let mut headers = Vec::new();
    for (name, value) in raw.headers.unwrap_or_default() {
        let lower = name.to_ascii_lowercase();
        if (via_path || include)
            && (CREDENTIALED_FORBIDDEN_HEADERS.contains(&lower.as_str())
                || lower.starts_with("x-forwarded-"))
        {
            return Err(TransferError::Refused(
                "a credentialed target sets a header that could redirect it",
            ));
        }
        if matches!(
            lower.as_str(),
            "authorization" | "cookie" | "host" | "content-length" | "transfer-encoding"
        ) || lower.starts_with("proxy-")
            || lower.starts_with("sec-")
        {
            return Err(TransferError::Refused(
                "the target sets a header the client sets itself",
            ));
        }
        if raw.form.is_some() && FORM_FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            return Err(TransferError::Refused(
                "a form target sets a header that conflicts with its form",
            ));
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| TransferError::Refused("a header name is not valid"))?;
        let mut value = HeaderValue::from_str(&value)
            .map_err(|_| TransferError::Refused("a header value is not valid"))?;
        value.set_sensitive(true);
        if headers.iter().any(|(existing, _)| *existing == name) {
            return Err(TransferError::Refused("the target repeats a header"));
        }
        headers.push((name, value));
    }

    if let Some(form) = raw.form.as_ref() {
        if !is_valid_form_name(&form.file_field)
            || form.fields.iter().any(|field| {
                !is_valid_form_name(&field.name)
                    || field.name == form.file_field
                    || field.value.contains(['\r', '\n', '\0'])
            })
        {
            return Err(TransferError::Refused("the form is not valid"));
        }
    }

    // An include target for an upstream with no credential configured goes
    // out without one; the target will refuse it if it needs one.
    let (bearer, upstream_headers) = if include {
        (credential.bearer.clone(), credential.headers.clone())
    } else {
        (None, Vec::new())
    };

    // A url target must not reach a non-global address unless allowlisted.
    // IP literals are checked here; names are checked by the resolver at
    // connection time.
    if !via_path && !policy.allow_private_url_targets {
        match url.host() {
            Some(url::Host::Ipv4(ip)) => check_global(IpAddr::V4(ip))?,
            Some(url::Host::Ipv6(ip)) => check_global(IpAddr::V6(ip))?,
            Some(url::Host::Domain(domain)) => {
                labby_primitives::ssrf::check_host_not_private(domain)
                    .map_err(|_| TransferError::Refused("the url's host is not public"))?;
            }
            None => return Err(TransferError::Refused("the url has no host")),
        }
    }

    Ok(ResolvedTarget {
        url,
        method,
        headers,
        form: raw.form,
        via_path,
        bearer,
        upstream_headers,
    })
}

fn check_global(ip: IpAddr) -> Result<(), TransferError> {
    labby_primitives::ssrf::check_ip_not_private(ip, "<target>")
        .map_err(|_| TransferError::Refused("the url's address is not globally reachable"))
}

/// Resolver that only hands back globally reachable addresses, so the
/// connection itself cannot land on a private one after the name changes.
struct GlobalOnlyResolver;

impl reqwest::dns::Resolve for GlobalOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| {
                    labby_primitives::ssrf::check_ip_not_private(addr.ip(), "<target>").is_ok()
                })
                .collect();
            if addrs.is_empty() {
                return Err("the target's host has no globally reachable address".into());
            }
            let addrs: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

/// Longest one upload may take, from connecting to the target's answer. The
/// target answers only after the whole body, so silence says nothing about an
/// upload that has stalled; this bounds it instead.
pub const UPLOAD_TIMEOUT: Duration = Duration::from_mins(30);

/// Longest a download may go without a byte arriving.
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_mins(2);

fn build_client(global_only: bool, direction: Direction) -> Option<Client> {
    // The binary installs the ring provider at startup; tests and embedders
    // may not. Idempotent: an error only means one is installed already.
    drop(rustls::crypto::ring::default_provider().install_default());
    let mut builder = Client::builder()
        .no_proxy()
        .no_gzip()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10));
    // reqwest's read timeout runs until the response starts, however fast the
    // request body moves, so an upload must not have one.
    if direction == Direction::Download {
        builder = builder.read_timeout(DOWNLOAD_STALL_TIMEOUT);
    }
    if global_only {
        builder = builder.dns_resolver(Arc::new(GlobalOnlyResolver));
    }
    builder.build().ok()
}

fn client_for(
    target: &ResolvedTarget,
    direction: Direction,
    policy: TargetPolicy,
) -> Result<&'static Client, TransferError> {
    static CLIENTS: [OnceLock<Option<Client>>; 4] = [const { OnceLock::new() }; 4];
    let global_only = !(target.via_path || policy.allow_private_url_targets);
    let index = usize::from(global_only) * 2 + usize::from(direction == Direction::Upload);
    CLIENTS[index]
        .get_or_init(|| build_client(global_only, direction))
        .as_ref()
        .ok_or(TransferError::Refused("no HTTP client is available"))
}

/// The multipart prefix and suffix that surround the file part, and the
/// `Content-Type` that names their boundary.
fn multipart_frame(form: &Form, file: &FileMeta) -> (String, Bytes, Bytes) {
    let boundary = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut prefix = String::new();
    for Field { name, value } in &form.fields {
        prefix.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    let filename = file
        .name
        .as_deref()
        .and_then(|s| s.rsplit(['/', '\\']).next())
        .filter(|s| !matches!(*s, "" | "." | ".."))
        .unwrap_or("file")
        .replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A");
    let mime = if is_valid_media_type(&file.mime_type) {
        file.mime_type.as_str()
    } else {
        "application/octet-stream"
    };
    prefix.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{filename}\"\r\n\
         Content-Type: {mime}\r\n\r\n",
        form.file_field
    ));
    let suffix = format!("\r\n--{boundary}--\r\n");
    (
        format!("multipart/form-data; boundary={boundary}"),
        Bytes::from(prefix),
        Bytes::from(suffix),
    )
}

/// Whether `value` is a concrete `type/subtype` media type, parameters
/// allowed, with no wildcard and no characters that could split a header.
#[must_use]
pub fn is_valid_media_type(value: &str) -> bool {
    let essence = value.split(';').next().unwrap_or_default().trim();
    let Some((kind, subtype)) = essence.split_once('/') else {
        return false;
    };
    let token = |part: &str| {
        !part.is_empty()
            && part != "*"
            && part.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'!' | b'#' | b'$' | b'&' | b'-' | b'^' | b'_' | b'.' | b'+'
                    )
            })
    };
    token(kind) && token(subtype) && !value.bytes().any(|b| b.is_ascii_control())
}

/// A stream of file bytes from the caller or an artifact.
pub type ByteStream =
    std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static>>;

/// Cap a byte stream at `limit` bytes, failing as soon as it goes over.
pub fn capped(stream: ByteStream, limit: u64) -> ByteStream {
    let mut seen = 0_u64;
    Box::pin(stream.map(move |chunk| {
        let chunk = chunk?;
        seen = seen.saturating_add(chunk.len() as u64);
        if seen > limit {
            return Err(std::io::Error::other("the body is larger than allowed"));
        }
        Ok(chunk)
    }))
}

/// Upload `body`, exactly `length` bytes of `file`, to `target`.
///
/// Labby sends `Content-Length` and, without a form, the target's own
/// `Content-Type` only. With a form, it builds the multipart body around the
/// streamed file part. The answer counts as success only if it is `2xx`.
///
/// # Errors
///
/// A [`TransferError`] that names no URL, header or credential.
pub async fn upload(
    target: &ResolvedTarget,
    file: &FileMeta,
    body: ByteStream,
    length: u64,
    policy: TargetPolicy,
) -> Result<(), TransferError> {
    let client = client_for(target, Direction::Upload, policy)?;
    let body = capped(body, length);
    let (content_type, total, body) = match target.form.as_ref() {
        Some(form) => {
            let (content_type, prefix, suffix) = multipart_frame(form, file);
            let total = prefix.len() as u64 + length + suffix.len() as u64;
            let framed = futures::stream::once(async move { Ok::<_, std::io::Error>(prefix) })
                .chain(body)
                .chain(futures::stream::once(async move { Ok(suffix) }));
            (
                Some(HeaderValue::from_str(&content_type).map_err(|_| {
                    TransferError::Refused("the multipart boundary is not a valid header")
                })?),
                total,
                reqwest::Body::wrap_stream(framed),
            )
        }
        None => (
            target.content_type().cloned(),
            length,
            reqwest::Body::wrap_stream(body),
        ),
    };
    // The upstream's configured headers go first, so the target's own
    // headers and the transfer's framing (type, length) always win.
    let mut headers = configured_headers(target);
    for (name, value) in &target.headers {
        if *name != CONTENT_TYPE {
            headers.insert(name.clone(), value.clone());
        }
    }
    if let Some(content_type) = content_type {
        headers.insert(CONTENT_TYPE, content_type);
    }
    headers.insert(CONTENT_LENGTH, HeaderValue::from(total));
    if let Some(token) = target.bearer.as_deref() {
        headers.extend(credential_headers(token, &target.method, &target.url)?);
    }
    let response = client
        .request(target.method.clone(), target.url.clone())
        .headers(headers)
        .body(body)
        .timeout(UPLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|_| TransferError::Unreachable)?;
    let status = response.status();
    drop(response);
    if status.is_success() {
        Ok(())
    } else {
        Err(TransferError::Status(status.as_u16()))
    }
}

/// An open download from an upstream's target.
pub struct OpenDownload {
    /// `200` for the whole file, `206` for a range.
    pub status: StatusCode,
    /// Headers worth passing on: `Content-Type`, `Content-Length`,
    /// `Content-Range`, `Accept-Ranges`, `ETag`, `Last-Modified`.
    pub headers: HeaderMap,
    response: reqwest::Response,
}

impl std::fmt::Debug for OpenDownload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenDownload")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

const PASSED_DOWNLOAD_HEADERS: &[HeaderName] = &[
    CONTENT_TYPE,
    CONTENT_LENGTH,
    reqwest::header::CONTENT_RANGE,
    reqwest::header::ACCEPT_RANGES,
    reqwest::header::ETAG,
    reqwest::header::LAST_MODIFIED,
];

/// The upstream's token for one transfer request. A token tied to Labby's key
/// (DPoP) comes with a proof for this address. A transfer follows no redirect
/// and is not sent again, so a server that asks for a new nonce refuses it.
fn credential_headers(
    token: &str,
    method: &Method,
    url: &url::Url,
) -> Result<HeaderMap, TransferError> {
    labby_auth::upstream::dpop::credential_headers(token, method.as_str(), url).ok_or(
        TransferError::Refused("Labby's upstream credential is not a valid header"),
    )
}

/// Start a `GET` to a download target. `range` passes a caller's `Range`
/// header through; Labby asks for the bytes as stored (`identity`).
///
/// # Errors
///
/// A [`TransferError`] when the target refuses, is unreachable, or answers
/// with anything but `200`, or `206` to a range request.
pub async fn open_download(
    target: &ResolvedTarget,
    range: Option<&HeaderValue>,
    policy: TargetPolicy,
) -> Result<OpenDownload, TransferError> {
    let client = client_for(target, Direction::Download, policy)?;
    let mut headers = configured_headers(target);
    for (name, value) in &target.headers {
        headers.insert(name.clone(), value.clone());
    }
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    if let Some(range) = range {
        headers.insert(RANGE, range.clone());
    }
    if let Some(token) = target.bearer.as_deref() {
        headers.extend(credential_headers(token, &Method::GET, &target.url)?);
    }
    let response = client
        .get(target.url.clone())
        .headers(headers)
        .send()
        .await
        .map_err(|_| TransferError::Unreachable)?;
    let status = response.status();
    let ranged = range.is_some() || target.headers.iter().any(|(name, _)| *name == RANGE);
    if !(status == StatusCode::OK || (status == StatusCode::PARTIAL_CONTENT && ranged)) {
        return Err(TransferError::Status(status.as_u16()));
    }
    if response
        .headers()
        .get_all(CONTENT_ENCODING)
        .iter()
        .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(TransferError::Mismatch("the target encoded the bytes"));
    }
    let mut passed = HeaderMap::new();
    for name in PASSED_DOWNLOAD_HEADERS {
        for value in response.headers().get_all(name) {
            passed.append(name.clone(), value.clone());
        }
    }
    Ok(OpenDownload {
        status,
        headers: passed,
        response,
    })
}

impl OpenDownload {
    /// The body, checked as it streams. On a whole-file (`200`) response the
    /// stream fails at the first byte past `expected_size`, and at the end
    /// if the size or `expected_sha256` (base64url, no padding) does not
    /// match, so a relay aborts its own response instead of completing it.
    /// A range (`206`) response is capped at `expected_size` only.
    #[must_use]
    pub fn into_checked_stream(
        self,
        expected_size: u64,
        expected_sha256: Option<String>,
        max_bytes: u64,
    ) -> ByteStream {
        let whole = self.status == StatusCode::OK;
        if whole
            && self
                .response
                .content_length()
                .is_some_and(|n| n != expected_size)
        {
            return Box::pin(futures::stream::once(async {
                Err(std::io::Error::other(
                    "the download's length does not match its size",
                ))
            }));
        }
        Box::pin(CheckedBody {
            inner: Box::pin(self.response.bytes_stream().map_err(std::io::Error::other)),
            whole,
            expected_size,
            expected_sha256,
            limit: expected_size.min(max_bytes),
            seen: 0,
            hasher: Some(Sha256::new()),
            held: None,
        })
    }
}

/// A download body that enforces its size while streaming and checks the
/// digest once it ends.
struct CheckedBody {
    inner: ByteStream,
    whole: bool,
    expected_size: u64,
    expected_sha256: Option<String>,
    limit: u64,
    seen: u64,
    hasher: Option<Sha256>,
    /// The latest chunk of a whole-file body, held back until the end-of-body
    /// size and digest checks pass, so a receiver that stops reading at
    /// `Content-Length` never gets every byte of a failed file.
    held: Option<Bytes>,
}

impl CheckedBody {
    fn fail(&mut self, reason: &'static str) -> Option<Result<Bytes, std::io::Error>> {
        self.hasher = None;
        self.held = None;
        Some(Err(std::io::Error::other(reason)))
    }

    /// The end-of-body checks of a whole file.
    fn finish(&mut self, hasher: Option<Sha256>) -> Result<(), &'static str> {
        if self.seen != self.expected_size {
            return Err("the download is shorter than its size");
        }
        if let (Some(expected), Some(hasher)) = (self.expected_sha256.as_deref(), hasher) {
            use base64::Engine as _;
            let actual = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());
            if actual != expected {
                return Err("the download's digest does not match");
            }
        }
        Ok(())
    }
}

impl Stream for CheckedBody {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;
        loop {
            if self.hasher.is_none() {
                // Finished: a chunk held back for the checks goes out last.
                return Poll::Ready(self.held.take().map(Ok));
            }
            match self.inner.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Err(error))) => {
                    self.hasher = None;
                    self.held = None;
                    return Poll::Ready(Some(Err(error)));
                }
                Poll::Ready(Some(Ok(chunk))) => {
                    self.seen = self.seen.saturating_add(chunk.len() as u64);
                    if self.seen > self.limit {
                        return Poll::Ready(self.fail("the download is larger than allowed"));
                    }
                    if !self.whole {
                        return Poll::Ready(Some(Ok(chunk)));
                    }
                    if let Some(hasher) = self.hasher.as_mut() {
                        hasher.update(&chunk);
                    }
                    if chunk.is_empty() {
                        continue;
                    }
                    if let Some(previous) = self.held.replace(chunk) {
                        return Poll::Ready(Some(Ok(previous)));
                    }
                }
                Poll::Ready(None) => {
                    let hasher = self.hasher.take();
                    if !self.whole {
                        return Poll::Ready(None);
                    }
                    if let Err(reason) = self.finish(hasher) {
                        return Poll::Ready(self.fail(reason));
                    }
                }
            }
        }
    }
}

/// An `include` target's configured upstream headers, minus the ones a
/// transfer sets itself.
fn configured_headers(target: &ResolvedTarget) -> HeaderMap {
    const TRANSFER_OWNED: &[HeaderName] = &[
        CONTENT_TYPE,
        CONTENT_LENGTH,
        ACCEPT_ENCODING,
        RANGE,
        reqwest::header::TRANSFER_ENCODING,
        CONTENT_ENCODING,
    ];
    let mut headers = HeaderMap::new();
    for (name, value) in &target.upstream_headers {
        if !TRANSFER_OWNED.contains(name) {
            headers.insert(name.clone(), value.clone());
        }
    }
    headers
}

/// SHA-256 of `bytes`, base64url without padding, as the draft spells digests.
#[must_use]
pub fn sha256_b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

#[cfg(test)]
#[path = "files_transfer_tests.rs"]
mod tests;
