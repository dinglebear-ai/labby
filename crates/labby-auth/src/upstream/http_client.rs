//! OAuth HTTP client with homelab-aware SSRF enforcement.
//!
//! The operator-selected MCP origin is an explicit trust decision and may
//! resolve to RFC1918, loopback, link-local, CGNAT, or ULA space. Every other
//! OAuth origin remains subject to the public-network SSRF policy. DNS results
//! are pinned into reqwest for each request, and the trusted origin is resolved
//! lazily on its first network operation then reused to close the DNS-rebinding gap.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rmcp_client::transport::AuthorizationManager;
use rmcp_client::transport::auth::{
    OAuthHttpClient, OAuthHttpClientError, OAuthHttpClientFuture, OAuthHttpRedirectPolicy,
    OAuthHttpRequest,
};
use thiserror::Error;
use tokio::sync::OnceCell;
use url::{Host, Url};

use super::dpop;
use super::types::{OAuthEgressKind, OauthError};
use crate::dpop::ProofKey;

const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OAUTH_HTTP_RESPONSE_BODY_BYTES: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_CACHED_HTTP_CLIENTS: usize = 32;

#[derive(Debug, Clone, Error)]
enum OAuthEgressError {
    #[error("invalid OAuth URL: {0}")]
    InvalidUrl(String),
    #[error("OAuth request blocked by SSRF policy: {0}")]
    SsrfBlocked(String),
    #[error("OAuth DNS resolution failed: {0}")]
    Dns(String),
    #[error("OAuth HTTP client failed: {0}")]
    Http(String),
    #[error("OAuth HTTP response body exceeds {0} bytes")]
    ResponseBodyTooLarge(usize),
}

impl OAuthEgressError {
    fn kind(&self) -> OAuthEgressKind {
        match self {
            Self::InvalidUrl(_) => OAuthEgressKind::ValidationFailed,
            Self::SsrfBlocked(_) => OAuthEgressKind::SsrfBlocked,
            Self::Dns(_) => OAuthEgressKind::DnsError,
            Self::Http(message) if message.starts_with("timeout: ") => OAuthEgressKind::Timeout,
            Self::Http(_) => OAuthEgressKind::NetworkError,
            Self::ResponseBodyTooLarge(_) => OAuthEgressKind::ResponseTooLarge,
        }
    }

    fn into_oauth_error(self, context: &str) -> OauthError {
        OauthError::Egress {
            kind: self.kind(),
            message: format!("{context}: {self}"),
        }
    }
}

fn boxed_error(error: OAuthEgressError) -> OAuthHttpClientError {
    Box::new(error)
}

fn reqwest_error(error: reqwest::Error) -> OAuthEgressError {
    let is_timeout = error.is_timeout();
    // All causes, such as "connection refused", not only "error sending request".
    let error = format!("{:#}", anyhow::Error::from(error.without_url()));
    let message = if is_timeout {
        format!("timeout: {error}")
    } else {
        error
    };
    OAuthEgressError::Http(message)
}

/// HTTP policy for an operator-selected upstream OAuth resource.
///
/// The exact resource origin is trusted to use private addressing. Cross-origin
/// destinations must resolve entirely to public addresses.
#[derive(Clone)]
pub(crate) struct TrustedOriginOAuthHttpClient {
    trusted_origin: Url,
    trusted_addresses: Arc<OnceCell<Vec<SocketAddr>>>,
    clients: Arc<Mutex<HashMap<ClientCacheKey, reqwest::Client>>>,
    /// Set when a new grant is to be bound to this key (DPoP).
    bind_grants_to: Arc<OnceLock<Arc<ProofKey>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientCacheKey {
    origin: String,
    addresses: Vec<SocketAddr>,
    timeout: Duration,
    follow_redirects: bool,
}

impl TrustedOriginOAuthHttpClient {
    pub(crate) fn new(base_url: &str) -> Result<Self, OauthError> {
        drop(rustls::crypto::ring::default_provider().install_default());
        let trusted_origin = parse_oauth_url(base_url)
            .map_err(|error| error.into_oauth_error("invalid upstream OAuth URL"))?;
        Ok(Self {
            trusted_origin,
            trusted_addresses: Arc::new(OnceCell::new()),
            clients: Arc::new(Mutex::new(HashMap::new())),
            bind_grants_to: Arc::default(),
        })
    }

    /// Prove `key` in every new grant this client asks for from now on.
    pub(crate) fn bind_grants_to(&self, key: Arc<ProofKey>) {
        drop(self.bind_grants_to.set(key));
    }

    /// The key to prove in this request: a token request for a new grant that
    /// is to be bound, or the renewal of one that already is.
    fn proof_key_for(&self, request: &reqwest::Request) -> Option<Arc<ProofKey>> {
        if request.method() != reqwest::Method::POST {
            return None;
        }
        let form: HashMap<_, _> =
            url::form_urlencoded::parse(request.body()?.as_bytes()?).collect();
        if form.get("grant_type")? == "refresh_token" {
            return dpop::bound_key(form.get("refresh_token")?);
        }
        self.bind_grants_to.get().cloned()
    }

    /// Send a token request with a proof. A token endpoint that asks for its
    /// nonce gets the request once more.
    async fn execute_proved(
        &self,
        key: Arc<ProofKey>,
        mut request: reqwest::Request,
        redirect_policy: OAuthHttpRedirectPolicy,
        timeout: Option<Duration>,
    ) -> Result<oauth2::HttpResponse, OAuthHttpClientError> {
        let url = request.url().clone();
        let source = dpop::NonceSource::TokenEndpoint;
        let prove = |request: &mut reqwest::Request| {
            let proof = dpop::proof_header(&key, "POST", &url, None, source).ok_or_else(|| {
                boxed_error(OAuthEgressError::Http(
                    "no DPoP proof could be made".to_string(),
                ))
            })?;
            request.headers_mut().insert(dpop::PROOF_HEADER, proof);
            Ok::<_, OAuthHttpClientError>(())
        };
        let replay = request.try_clone();
        prove(&mut request)?;
        let response = self
            .execute_reqwest_inner(request, redirect_policy.clone(), timeout)
            .await?;
        let nonce = dpop::remember_nonce(&key, &url, source, response.headers());
        let Some(mut replay) = replay.filter(|_| {
            nonce.is_some()
                && dpop::token_endpoint_asks_for_nonce(response.status(), response.body())
        }) else {
            return Ok(response);
        };
        prove(&mut replay)?;
        let response = self
            .execute_reqwest_inner(replay, redirect_policy, timeout)
            .await?;
        dpop::remember_nonce(&key, &url, source, response.headers());
        Ok(response)
    }

    /// Execute the native handoff with the same bounded, pinned egress policy.
    pub(crate) async fn execute_native(
        &self,
        request: oauth2::HttpRequest,
    ) -> Result<oauth2::HttpResponse, OAuthHttpClientError> {
        let request = reqwest::Request::try_from(request)
            .map_err(|_| boxed_error(OAuthEgressError::Http("invalid native request".into())))?;
        self.execute_reqwest(
            request,
            OAuthHttpRedirectPolicy::Stop,
            Some(Duration::from_secs(15)),
        )
        .await
    }

    async fn addresses_for(&self, url: &Url) -> Result<Vec<SocketAddr>, OAuthEgressError> {
        validate_request_url(url)?;
        if same_origin(&self.trusted_origin, url) {
            let addresses = self
                .trusted_addresses
                .get_or_try_init(|| async {
                    let addresses = resolve_addresses(&self.trusted_origin).await?;
                    for address in &addresses {
                        check_connectable(address.ip())?;
                        check_plain_http_stays_here(&self.trusted_origin, address.ip())?;
                    }
                    Ok::<_, OAuthEgressError>(addresses)
                })
                .await?;
            return Ok(addresses.clone());
        }

        let host = url
            .host_str()
            .ok_or_else(|| OAuthEgressError::InvalidUrl("URL has no host".to_string()))?;
        if matches!(url.host(), Some(Host::Domain(_))) {
            labby_primitives::ssrf::check_host_not_private(host)
                .map_err(|error| OAuthEgressError::SsrfBlocked(error.to_string()))?;
        }

        let addresses = resolve_addresses(url).await?;
        for address in &addresses {
            labby_primitives::ssrf::check_ip_not_private(address.ip(), host)
                .map_err(|error| OAuthEgressError::SsrfBlocked(error.to_string()))?;
            check_connectable(address.ip())?;
        }
        Ok(addresses)
    }

    async fn execute_reqwest(
        &self,
        request: reqwest::Request,
        redirect_policy: OAuthHttpRedirectPolicy,
        timeout: Option<Duration>,
    ) -> Result<oauth2::HttpResponse, OAuthHttpClientError> {
        let started = std::time::Instant::now();
        let method = request.method().clone();
        let path = request.url().path().to_string();
        let request_host = request.url().host_str().unwrap_or("<missing>").to_string();
        tracing::info!(
            event = "request.start",
            service = "upstream_oauth",
            method = %method,
            path,
            host = %request_host,
            "outbound OAuth request started"
        );
        let result = match self.proof_key_for(&request) {
            Some(key) => {
                Box::pin(self.execute_proved(key, request, redirect_policy, timeout)).await
            }
            None => {
                self.execute_reqwest_inner(request, redirect_policy, timeout)
                    .await
            }
        };
        match &result {
            Ok(response) => tracing::info!(
                event = "request.finish",
                service = "upstream_oauth",
                method = %method,
                path,
                host = %request_host,
                status = response.status().as_u16(),
                elapsed_ms = started.elapsed().as_millis(),
                "outbound OAuth request finished"
            ),
            Err(error) => tracing::warn!(
                event = "request.error",
                service = "upstream_oauth",
                method = %method,
                path,
                host = %request_host,
                kind = oauth_http_error_kind(error),
                message = %error,
                elapsed_ms = started.elapsed().as_millis(),
                "outbound OAuth request failed"
            ),
        }
        result
    }

    async fn execute_reqwest_inner(
        &self,
        request: reqwest::Request,
        redirect_policy: OAuthHttpRedirectPolicy,
        timeout: Option<Duration>,
    ) -> Result<oauth2::HttpResponse, OAuthHttpClientError> {
        let url = request.url().clone();
        let addresses = self
            .addresses_for(&url)
            .await
            .map_err(|error| boxed_error(error))?;
        let host = url
            .host_str()
            .ok_or_else(|| {
                boxed_error(OAuthEgressError::InvalidUrl("URL has no host".to_string()))
            })?
            .to_string();

        let follow_redirects = matches!(redirect_policy, OAuthHttpRedirectPolicy::Follow);
        let timeout = timeout.unwrap_or(DEFAULT_HTTP_TIMEOUT);
        let key = ClientCacheKey {
            origin: origin_key(&url),
            addresses: addresses.clone(),
            timeout,
            follow_redirects,
        };
        let client = self.client_for(&key, &url, &host)?;
        let mut response = client
            .execute(request)
            .await
            .map_err(|error| boxed_error(reqwest_error(error)))?;

        let status = response.status();
        let version = response.version();
        let headers = response.headers().clone();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| boxed_error(reqwest_error(error)))?
        {
            if chunk.len() > MAX_OAUTH_HTTP_RESPONSE_BODY_BYTES.saturating_sub(body.len()) {
                return Err(boxed_error(OAuthEgressError::ResponseBodyTooLarge(
                    MAX_OAUTH_HTTP_RESPONSE_BODY_BYTES,
                )));
            }
            body.extend_from_slice(&chunk);
        }

        let mut response_builder = oauth2::http::Response::builder()
            .status(status)
            .version(version);
        for (name, value) in &headers {
            response_builder = response_builder.header(name, value);
        }
        response_builder
            .body(body)
            .map_err(|error| boxed_error(OAuthEgressError::Http(error.to_string())))
    }

    fn client_for(
        &self,
        key: &ClientCacheKey,
        url: &Url,
        host: &str,
    ) -> Result<reqwest::Client, OAuthHttpClientError> {
        if let Ok(clients) = self.clients.lock()
            && let Some(client) = clients.get(key)
        {
            return Ok(client.clone());
        }

        let redirect = if key.follow_redirects {
            same_origin_redirect_policy(url)
        } else {
            reqwest::redirect::Policy::none()
        };
        let mut builder =
            configure_oauth_client_builder(reqwest::Client::builder(), key.timeout, redirect);
        if matches!(url.host(), Some(Host::Domain(_))) {
            builder = builder.resolve_to_addrs(host, &key.addresses);
        }
        let client = builder
            .build()
            .map_err(|error| boxed_error(reqwest_error(error)))?;
        if let Ok(mut clients) = self.clients.lock() {
            if clients.len() >= MAX_CACHED_HTTP_CLIENTS {
                clients.clear();
            }
            clients.insert(key.clone(), client.clone());
        }
        Ok(client)
    }

    pub(crate) async fn get(&self, url: Url) -> Result<oauth2::HttpResponse, OauthError> {
        self.look_up(reqwest::Request::new(reqwest::Method::GET, url))
            .await
    }

    /// Ask the MCP server at `url` who it is, without credentials, to see the
    /// challenge it answers with. A POST, because many servers take nothing else.
    pub(crate) async fn unauthenticated_discover(
        &self,
        url: Url,
    ) -> Result<oauth2::HttpResponse, OauthError> {
        const VERSION: &str = "2026-07-28";
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "server/discover",
            "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": VERSION,
                "io.modelcontextprotocol/clientInfo": {
                    "name": "labby",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "io.modelcontextprotocol/clientCapabilities": {},
            }},
        });
        let mut request = reqwest::Request::new(reqwest::Method::POST, url);
        for (name, value) in [
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-protocol-version", VERSION),
            ("mcp-method", "server/discover"),
        ] {
            request.headers_mut().insert(
                reqwest::header::HeaderName::from_static(name),
                reqwest::header::HeaderValue::from_static(value),
            );
        }
        *request.body_mut() = Some(body.to_string().into());
        self.look_up(request).await
    }

    async fn look_up(&self, request: reqwest::Request) -> Result<oauth2::HttpResponse, OauthError> {
        self.execute_reqwest(
            request,
            OAuthHttpRedirectPolicy::Stop,
            Some(DEFAULT_HTTP_TIMEOUT),
        )
        .await
        .map_err(|error| match error.downcast::<OAuthEgressError>() {
            Ok(error) => error.into_oauth_error("fetch OAuth metadata"),
            Err(error) => OauthError::Egress {
                kind: OAuthEgressKind::NetworkError,
                message: format!("fetch OAuth metadata: {error}"),
            },
        })
    }
}

/// Fetch a published client document without redirects or unbounded responses.
///
/// Only an absent document (404 or 410) permits registration fallback. Invalid
/// documents, rejected requests, and transport failures remain explicit errors.
pub async fn fetch_client_metadata_document(
    resource_url: &str,
    client_id: &str,
) -> Result<Option<serde_json::Value>, OauthError> {
    let client = TrustedOriginOAuthHttpClient::new(resource_url)?;
    let url = parse_oauth_url(client_id)
        .map_err(|error| error.into_oauth_error("invalid client metadata URL"))?;
    let response = client.get(url).await?;
    if matches!(response.status().as_u16(), 404 | 410) {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(OauthError::Egress {
            kind: OAuthEgressKind::UpstreamError,
            message: format!(
                "client metadata returned HTTP {}",
                response.status().as_u16()
            ),
        });
    }
    let document: serde_json::Value =
        serde_json::from_slice(response.body()).map_err(|_| OauthError::Egress {
            kind: OAuthEgressKind::ValidationFailed,
            message: "client metadata is not valid JSON".to_owned(),
        })?;
    if !document.is_object()
        || document
            .get("client_id")
            .and_then(serde_json::Value::as_str)
            != Some(client_id)
    {
        return Err(OauthError::Egress {
            kind: OAuthEgressKind::ValidationFailed,
            message: "client metadata must be an object with the exact requested client_id"
                .to_owned(),
        });
    }
    Ok(Some(document))
}

fn configure_oauth_client_builder(
    builder: reqwest::ClientBuilder,
    timeout: Duration,
    redirect: reqwest::redirect::Policy,
) -> reqwest::ClientBuilder {
    // System proxy discovery would move DNS resolution to the proxy and defeat
    // the address validation and pinning performed for every request.
    builder.timeout(timeout).redirect(redirect).no_proxy()
}

fn oauth_http_error_kind(error: &OAuthHttpClientError) -> &'static str {
    oauth_http_error_class(error).as_str()
}

pub(crate) fn oauth_http_error_class(error: &OAuthHttpClientError) -> OAuthEgressKind {
    error
        .downcast_ref::<OAuthEgressError>()
        .map_or(OAuthEgressKind::NetworkError, OAuthEgressError::kind)
}

impl OAuthHttpClient for TrustedOriginOAuthHttpClient {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let redirect_policy = request.redirect_policy;
            let timeout = request.timeout;
            let request = reqwest::Request::try_from(request.request)
                .map_err(|error| boxed_error(OAuthEgressError::Http(error.to_string())))?;
            self.execute_reqwest(request, redirect_policy, timeout)
                .await
        })
    }
}

/// Build rmcp's authorization manager with LABBY's egress policy installed for
/// every discovery, registration, token, and refresh request.
pub async fn authorization_manager_for_upstream(
    upstream_url: &str,
) -> Result<AuthorizationManager, OauthError> {
    authorization_manager_with_client(
        upstream_url,
        Arc::new(TrustedOriginOAuthHttpClient::new(upstream_url)?),
    )
    .await
}

/// As [`authorization_manager_for_upstream`], over a client the caller keeps.
pub(crate) async fn authorization_manager_with_client(
    upstream_url: &str,
    client: Arc<TrustedOriginOAuthHttpClient>,
) -> Result<AuthorizationManager, OauthError> {
    AuthorizationManager::new_with_oauth_http_client(upstream_url, client)
        .await
        .map_err(|_| OauthError::Egress {
            // rmcp 3.1 performs URL parsing only in this constructor. OAuth
            // discovery is deferred and retains the injected client's kinds.
            kind: OAuthEgressKind::ValidationFailed,
            message: "create auth manager: invalid upstream OAuth URL".to_string(),
        })
}

fn parse_oauth_url(raw: &str) -> Result<Url, OAuthEgressError> {
    let parsed =
        Url::parse(raw).map_err(|error| OAuthEgressError::InvalidUrl(error.to_string()))?;
    validate_request_url(&parsed)?;
    Ok(parsed)
}

fn validate_request_url(url: &Url) -> Result<(), OAuthEgressError> {
    if url.scheme() != "https" && !(url.scheme() == "http" && is_loopback_url(url)) {
        return Err(OAuthEgressError::InvalidUrl(
            "OAuth requests must use https, except for loopback http".to_string(),
        ));
    }
    if url.host().is_none() {
        return Err(OAuthEgressError::InvalidUrl("URL has no host".to_string()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(OAuthEgressError::InvalidUrl(
            "URL must not include userinfo".to_string(),
        ));
    }
    if url.fragment().is_some() {
        return Err(OAuthEgressError::InvalidUrl(
            "URL must not include a fragment".to_string(),
        ));
    }
    Ok(())
}

async fn resolve_addresses(url: &Url) -> Result<Vec<SocketAddr>, OAuthEgressError> {
    let port = url
        .port_or_known_default()
        .ok_or_else(|| OAuthEgressError::InvalidUrl("URL has no resolvable port".to_string()))?;
    let addresses = match url.host() {
        Some(Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Some(Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        Some(Host::Domain(host)) => tokio::net::lookup_host((host, port))
            .await
            .map_err(|error| OAuthEgressError::Dns(format!("resolve {host}: {error}")))?
            .collect(),
        None => Vec::new(),
    };
    if addresses.is_empty() {
        return Err(OAuthEgressError::Dns(
            "OAuth host resolved to no addresses".to_string(),
        ));
    }
    Ok(addresses)
}

fn check_connectable(ip: IpAddr) -> Result<(), OAuthEgressError> {
    let blocked = match ip {
        IpAddr::V4(ip) => ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast(),
        IpAddr::V6(ip) => ip.is_unspecified() || ip.is_multicast(),
    };
    if blocked {
        return Err(OAuthEgressError::SsrfBlocked(format!(
            "address {ip} is not a valid outbound OAuth destination"
        )));
    }
    Ok(())
}

/// `localhost` is a name, and a name can resolve to anywhere.
fn check_plain_http_stays_here(url: &Url, ip: IpAddr) -> Result<(), OAuthEgressError> {
    if url.scheme() == "http" && !ip.is_loopback() {
        return Err(OAuthEgressError::SsrfBlocked(format!(
            "plain http would leave this computer for {ip}"
        )));
    }
    Ok(())
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(host)) => {
            host.eq_ignore_ascii_case("localhost")
                || host.to_ascii_lowercase().ends_with(".localhost")
        }
        None => false,
    }
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left
            .host_str()
            .zip(right.host_str())
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
        && left.port_or_known_default() == right.port_or_known_default()
}

fn origin_key(url: &Url) -> String {
    format!(
        "{}://{}:{}",
        url.scheme(),
        url.host_str().unwrap_or("<missing>").to_ascii_lowercase(),
        url.port_or_known_default().unwrap_or(0)
    )
}

fn same_origin_redirect_policy(origin: &Url) -> reqwest::redirect::Policy {
    let origin = origin.clone();
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.stop();
        }
        if same_origin(&origin, attempt.url()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

#[cfg(test)]
mod loopback_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn serve_once(status: &str, headers: &[(&str, String)], body: Vec<u8>) -> Url {
        serve_once_with_body(status, headers, |_| body).await
    }

    async fn serve_once_with_body(
        status: &str,
        headers: &[(&str, String)],
        body: impl FnOnce(&Url) -> Vec<u8>,
    ) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let url = Url::parse(&format!("http://{address}/metadata")).unwrap();
        let body = body(&url);
        let status = status.to_string();
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = stream.read(&mut request).await.unwrap();
            let mut response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
            for (name, value) in headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str("Connection: close\r\n\r\n");
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        url
    }

    #[tokio::test]
    async fn client_document_fetch_accepts_exact_identity() {
        let url = serve_once_with_body("200 OK", &[], |url| {
            serde_json::to_vec(&serde_json::json!({"client_id": url.as_str()})).unwrap()
        })
        .await;
        let document = fetch_client_metadata_document(url.as_str(), url.as_str())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(document, serde_json::json!({"client_id": url.as_str()}));
    }

    #[tokio::test]
    async fn client_document_fallback_is_only_for_absent_documents() {
        for status in ["404 Not Found", "410 Gone"] {
            let url = serve_once(status, &[], b"not JSON".to_vec()).await;
            assert!(
                fetch_client_metadata_document(url.as_str(), url.as_str())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        for status in [
            "302 Found",
            "401 Unauthorized",
            "403 Forbidden",
            "500 Internal Server Error",
        ] {
            let url = serve_once(
                status,
                &[("Location", "http://127.0.0.1:1/redirect".into())],
                Vec::new(),
            )
            .await;
            assert!(matches!(
                fetch_client_metadata_document(url.as_str(), url.as_str()).await,
                Err(OauthError::Egress {
                    kind: OAuthEgressKind::UpstreamError,
                    ..
                })
            ));
        }
    }

    #[tokio::test]
    async fn client_document_rejects_malformed_or_mismatched_identity() {
        for body in [
            "not JSON",
            "[]",
            "{}",
            r#"{"client_id":"https://other.example/client"}"#,
        ] {
            let url = serve_once("200 OK", &[], body.as_bytes().to_vec()).await;
            assert!(matches!(
                fetch_client_metadata_document(url.as_str(), url.as_str()).await,
                Err(OauthError::Egress {
                    kind: OAuthEgressKind::ValidationFailed,
                    ..
                })
            ));
        }
    }

    #[tokio::test]
    async fn client_document_preserves_egress_and_size_limits() {
        assert!(matches!(
            fetch_client_metadata_document("https://example.com/mcp", "http://127.0.0.1:1/client")
                .await,
            Err(OauthError::Egress {
                kind: OAuthEgressKind::SsrfBlocked,
                ..
            })
        ));
        let url = serve_once(
            "200 OK",
            &[],
            vec![b'x'; MAX_OAUTH_HTTP_RESPONSE_BODY_BYTES + 1],
        )
        .await;
        assert!(matches!(
            fetch_client_metadata_document(url.as_str(), url.as_str()).await,
            Err(OauthError::Egress {
                kind: OAuthEgressKind::ResponseTooLarge,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn trusted_private_origin_is_allowed_and_pinned() {
        let client = TrustedOriginOAuthHttpClient::new("https://10.1.0.8/mcp")
            .expect("trusted private upstream");
        let target = Url::parse("https://10.1.0.8/token").unwrap();
        let addresses = client.addresses_for(&target).await.expect("same origin");
        assert_eq!(addresses, vec!["10.1.0.8:443".parse().unwrap()]);
    }

    #[tokio::test]
    async fn trusted_hostname_reuses_the_first_pinned_resolution() {
        let client = TrustedOriginOAuthHttpClient::new("https://oauth.example.invalid/mcp")
            .expect("trusted upstream");
        let pinned = vec!["203.0.113.10:443".parse().unwrap()];
        client.trusted_addresses.set(pinned.clone()).unwrap();

        let target = Url::parse("https://oauth.example.invalid/token").unwrap();
        assert_eq!(client.addresses_for(&target).await.unwrap(), pinned);
    }

    #[tokio::test]
    async fn different_private_origin_is_blocked() {
        let client = TrustedOriginOAuthHttpClient::new("https://10.1.0.8/mcp")
            .expect("trusted private upstream");
        let target = Url::parse("https://10.1.0.9/token").unwrap();
        let error = client
            .addresses_for(&target)
            .await
            .expect_err("cross-origin private target must be blocked");
        assert!(matches!(error, OAuthEgressError::SsrfBlocked(_)));
    }

    #[tokio::test]
    async fn different_public_origin_is_allowed() {
        let client = TrustedOriginOAuthHttpClient::new("https://10.1.0.8/mcp")
            .expect("trusted private upstream");
        let target = Url::parse("https://8.8.8.8/token").unwrap();
        let addresses = client.addresses_for(&target).await.expect("public target");
        assert_eq!(addresses, vec!["8.8.8.8:443".parse().unwrap()]);
    }

    #[tokio::test]
    async fn transport_errors_do_not_include_request_urls() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        let secret = "client_secret=must-not-leak";
        let error = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(10))
            .build()
            .unwrap()
            .get(format!("http://{address}/token?{secret}"))
            .send()
            .await
            .expect_err("server intentionally withholds its response");

        let error = reqwest_error(error);
        assert_eq!(error.kind().as_str(), "timeout");
        assert!(!error.to_string().contains(secret));
        assert!(!error.to_string().contains(&address.to_string()));
        server.abort();
    }

    #[test]
    fn origin_comparison_includes_scheme_and_port() {
        let base = Url::parse("https://example.test:8443/mcp").unwrap();
        assert!(same_origin(
            &base,
            &Url::parse("https://EXAMPLE.test:8443/token").unwrap()
        ));
        assert!(!same_origin(
            &base,
            &Url::parse("https://example.test/token").unwrap()
        ));
        assert!(!same_origin(
            &base,
            &Url::parse("http://example.test:8443/token").unwrap()
        ));
    }

    #[test]
    fn request_url_validation_covers_security_boundaries() {
        for raw in [
            "http://example.com/token",
            "https://user:secret@example.com/token",
            "https://example.com/token#fragment",
        ] {
            assert!(parse_oauth_url(raw).is_err(), "{raw}");
        }
        assert!(parse_oauth_url("http://localhost/token").is_ok());
        assert!(parse_oauth_url("http://127.0.0.1/token").is_ok());

        let error = TrustedOriginOAuthHttpClient::new("http://example.com/token")
            .err()
            .expect("public HTTP must be rejected");
        assert_eq!(error.kind(), "validation_failed");
        assert_eq!(error.http_status_code(), 400);
    }

    #[tokio::test]
    async fn response_body_limit_accepts_exact_limit_and_rejects_overflow() {
        let exact_url = serve_once(
            "200 OK",
            &[],
            vec![b'x'; MAX_OAUTH_HTTP_RESPONSE_BODY_BYTES],
        )
        .await;
        let exact_client = TrustedOriginOAuthHttpClient::new(exact_url.as_str()).unwrap();
        let response = exact_client.get(exact_url).await.unwrap();
        assert_eq!(response.body().len(), MAX_OAUTH_HTTP_RESPONSE_BODY_BYTES);

        let overflow_url = serve_once(
            "200 OK",
            &[],
            vec![b'x'; MAX_OAUTH_HTTP_RESPONSE_BODY_BYTES + 1],
        )
        .await;
        let overflow_client = TrustedOriginOAuthHttpClient::new(overflow_url.as_str()).unwrap();
        let error = overflow_client.get(overflow_url).await.unwrap_err();
        assert_eq!(error.kind(), "response_too_large");
    }

    #[tokio::test]
    async fn redirect_policy_stops_cross_origin() {
        let final_url = serve_once("200 OK", &[], b"done".to_vec()).await;
        let same_origin_redirect = serve_once(
            "302 Found",
            &[("Location", final_url.to_string())],
            Vec::new(),
        )
        .await;
        // The helpers use distinct ephemeral ports, so this is cross-origin and
        // must be returned without contacting the Location target.
        let client = TrustedOriginOAuthHttpClient::new(same_origin_redirect.as_str()).unwrap();
        let request = reqwest::Request::new(reqwest::Method::GET, same_origin_redirect);
        let response = client
            .execute_reqwest(request, OAuthHttpRedirectPolicy::Follow, None)
            .await
            .unwrap();
        assert_eq!(response.status(), oauth2::http::StatusCode::FOUND);
    }

    #[tokio::test]
    async fn oauth_client_disables_even_an_explicit_proxy() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let origin = serve_once("200 OK", &[], b"direct".to_vec()).await;
        let unreachable_proxy = reqwest::Proxy::all("http://127.0.0.1:9").unwrap();
        let client = configure_oauth_client_builder(
            reqwest::Client::builder().proxy(unreachable_proxy),
            Duration::from_secs(2),
            reqwest::redirect::Policy::none(),
        )
        .build()
        .unwrap();
        let response = client.get(origin).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    }

    #[test]
    fn equivalent_pins_reuse_one_http_client() {
        let client = TrustedOriginOAuthHttpClient::new("http://127.0.0.1:8765/mcp").unwrap();
        let url = Url::parse("http://127.0.0.1:8765/token").unwrap();
        let key = ClientCacheKey {
            origin: origin_key(&url),
            addresses: vec!["127.0.0.1:8765".parse().unwrap()],
            timeout: DEFAULT_HTTP_TIMEOUT,
            follow_redirects: false,
        };
        client.client_for(&key, &url, "127.0.0.1").unwrap();
        client.client_for(&key, &url, "127.0.0.1").unwrap();
        assert_eq!(client.clients.lock().unwrap().len(), 1);
    }
}
