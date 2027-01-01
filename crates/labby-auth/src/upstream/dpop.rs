//! DPoP for Labby as a client of connected servers (RFC 9449).
//!
//! Each `(upstream, subject)` has one key, derived from the key that encrypts
//! its stored credentials, so nothing new is stored and a credential and its
//! key are lost together. The key proves the token requests in `http_client.rs`
//! and the requests that carry a bound token, which go through [`send`].
//!
//! Callers hold tokens as plain strings. The credential store tells this module
//! which of them are bound each time it loads or saves one, and [`send`] looks
//! the token up, so no caller has to carry the token type along.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use oauth2::TokenResponse as _;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use rmcp::model::ClientJsonRpcMessage;
use rmcp::transport::auth::OAuthTokenResponse;
use rmcp::transport::streamable_http_client::{
    SseError, StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
    StreamableHttpResponseLimits,
};
use rmcp_client as rmcp;
use sha2::{Digest as _, Sha256};
use sse_stream::Sse;
use url::Url;

use crate::dpop::ProofKey;
use crate::upstream::encryption::EncryptionKey;

pub(crate) const PROOF_HEADER: HeaderName = HeaderName::from_static("dpop");
const NONCE_HEADER: HeaderName = HeaderName::from_static("dpop-nonce");
const NONCE_ERROR: &str = "use_dpop_nonce";
const MAX_NONCE_BYTES: usize = 1024;
/// Bound tokens remembered at once. Every use of a credential loads it again,
/// so a forgotten token is one that is no longer used.
const MAX_BOUND_TOKENS: usize = 16_384;
const MAX_NONCES: usize = 4_096;

/// Which of a server's two roles a nonce came from; each has its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NonceSource {
    TokenEndpoint,
    Resource,
}

type NonceKey = (String, url::Origin, NonceSource);

#[derive(Default)]
struct Bound {
    keys: HashMap<[u8; 32], (Arc<ProofKey>, u64)>,
    clock: u64,
    /// The one warning that the limit was reached has been given.
    warned: bool,
}

static BOUND: LazyLock<Mutex<Bound>> = LazyLock::new(Mutex::default);
static NONCES: LazyLock<Mutex<HashMap<NonceKey, String>>> = LazyLock::new(Mutex::default);

fn token_id(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// The key for one upstream credential.
pub(crate) fn key_for(
    encryption: &EncryptionKey,
    upstream: &str,
    subject: &str,
) -> Option<Arc<ProofKey>> {
    // A P-256 scalar is out of range about once in 2^32 derivations.
    (0..4_u8)
        .find_map(|attempt| {
            ProofKey::from_scalar(&encryption.derive(
                b"labby upstream dpop v1",
                &[upstream.as_bytes(), subject.as_bytes(), &[attempt]],
            ))
        })
        .map(Arc::new)
}

/// Remember the tokens of a stored credential if the server bound them.
pub(crate) fn remember(
    encryption: &EncryptionKey,
    upstream: &str,
    subject: &str,
    response: &OAuthTokenResponse,
) {
    let tokens = [
        Some(token_id(response.access_token().secret())),
        response
            .refresh_token()
            .map(|token| token_id(token.secret())),
    ];
    let mut bound = BOUND.lock().unwrap_or_else(PoisonError::into_inner);
    if !response.token_type().as_ref().eq_ignore_ascii_case("dpop") {
        // A server may give the same token again as a bearer.
        for token in tokens.into_iter().flatten() {
            bound.keys.remove(&token);
        }
        return;
    }
    bound.clock += 1;
    let clock = bound.clock;
    let mut key = None;
    for token in tokens.into_iter().flatten() {
        if let Some((known, used)) = bound.keys.get_mut(&token) {
            *used = clock;
            key = Some(Arc::clone(known));
            continue;
        }
        let Some(key) = key
            .clone()
            .or_else(|| key_for(encryption, upstream, subject))
        else {
            return;
        };
        if bound.keys.len() >= MAX_BOUND_TOKENS {
            let oldest = bound
                .keys
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(token, _)| *token);
            if let Some(oldest) = oldest {
                bound.keys.remove(&oldest);
                if !std::mem::replace(&mut bound.warned, true) {
                    tracing::warn!(
                        limit = MAX_BOUND_TOKENS,
                        "upstream oauth: more bound tokens than Labby remembers, forgetting the least recently used"
                    );
                }
            }
        }
        bound.keys.insert(token, (key, clock));
    }
}

/// The key a stored access or refresh token is bound to. `None` for a bearer.
pub(crate) fn bound_key(token: &str) -> Option<Arc<ProofKey>> {
    BOUND
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keys
        .get(&token_id(token))
        .map(|(key, _)| Arc::clone(key))
}

pub(crate) fn nonce(key: &ProofKey, url: &Url, source: NonceSource) -> Option<String> {
    NONCES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(key.thumbprint(), url.origin(), source))
        .cloned()
}

/// Keep the nonce a response carries for the next proof, and return it.
pub(crate) fn remember_nonce(
    key: &ProofKey,
    url: &Url,
    source: NonceSource,
    headers: &HeaderMap,
) -> Option<String> {
    let mut values = headers.get_all(NONCE_HEADER).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    // RFC 9449 section 8.1: 1*NQCHAR.
    let value = value.to_str().ok().filter(|value| {
        (1..=MAX_NONCE_BYTES).contains(&value.len())
            && value
                .bytes()
                .all(|byte| matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
    })?;
    let mut nonces = NONCES.lock().unwrap_or_else(PoisonError::into_inner);
    if nonces.len() >= MAX_NONCES {
        nonces.clear();
    }
    nonces.insert((key.thumbprint(), url.origin(), source), value.to_owned());
    Some(value.to_owned())
}

/// A proof as a header value, with the nonce last seen from this server.
pub(crate) fn proof_header(
    key: &ProofKey,
    method: &str,
    url: &Url,
    access_token: Option<&str>,
    source: NonceSource,
) -> Option<HeaderValue> {
    let nonce = nonce(key, url, source);
    let proof = key.prove(method, url.as_str(), access_token, nonce.as_deref())?;
    let mut value = HeaderValue::from_str(&proof).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn authorization(scheme: &str, token: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(&format!("{scheme} {token}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// The headers that carry `token` on one request: a bearer, or the token and a
/// proof for exactly this method and address. For requests that [`send`] cannot
/// make, such as a WebSocket handshake. `None` when the token is no valid
/// header value or no proof could be made.
#[must_use]
pub fn credential_headers(token: &str, method: &str, url: &Url) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    let Some(key) = bound_key(token) else {
        headers.insert(AUTHORIZATION, authorization("Bearer", token)?);
        return Some(headers);
    };
    // A WebSocket handshake is an HTTP request; the proof names it as one.
    let http = match url.scheme() {
        "ws" => Some("http"),
        "wss" => Some("https"),
        _ => None,
    };
    let http_url = match http {
        Some(scheme) => {
            Url::parse(&format!("{scheme}{}", &url.as_str()[url.scheme().len()..])).ok()?
        }
        None => url.clone(),
    };
    let proof = proof_header(&key, method, &http_url, Some(token), NonceSource::Resource)?;
    headers.insert(AUTHORIZATION, authorization("DPoP", token)?);
    headers.insert(PROOF_HEADER, proof);
    Some(headers)
}

fn asks_for_nonce(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.contains(NONCE_ERROR))
}

/// Whether a token endpoint's answer asks for a proof with its nonce.
pub(crate) fn token_endpoint_asks_for_nonce(status: reqwest::StatusCode, body: &[u8]) -> bool {
    status.is_client_error()
        && serde_json::from_slice::<serde_json::Value>(body)
            .is_ok_and(|body| body["error"] == NONCE_ERROR)
}

/// Send `request` with an OAuth access token: as a bearer, or with a proof when
/// the server bound the token.
///
/// A bound token is not sent as a bearer while Labby remembers it. Its request
/// is sent again at most twice, only after a 401: once when the server asks for
/// its nonce, and once
/// when a redirect led to another address of the same origin, which the first
/// proof did not name. A body that cannot be replayed is sent once.
///
/// # Errors
/// What building or sending the request fails with.
///
/// The future is boxed because callers poll it deep inside other futures, where
/// its size would count against each of them.
pub fn send(
    request: reqwest::RequestBuilder,
    token: &str,
) -> BoxFuture<'_, reqwest::Result<reqwest::Response>> {
    match bound_key(token) {
        Some(key) => Box::pin(send_proved(request, token, key)),
        None => Box::pin(request.bearer_auth(token).send()),
    }
}

async fn send_proved(
    request: reqwest::RequestBuilder,
    token: &str,
    key: Arc<ProofKey>,
) -> reqwest::Result<reqwest::Response> {
    let (client, request) = request.build_split();
    let mut request = request?;
    let mut nonce_retried = false;
    let mut redirect_retried = false;
    loop {
        let url = request.url().clone();
        // Without a proof the server refuses the token, which is the safe end.
        let headers = request.headers_mut();
        headers.remove(PROOF_HEADER);
        if let Some(value) = authorization("DPoP", token) {
            headers.insert(AUTHORIZATION, value);
        }
        let method = request.method().as_str().to_owned();
        if let Some(proof) = proof_header(&key, &method, &url, Some(token), NonceSource::Resource) {
            request.headers_mut().insert(PROOF_HEADER, proof);
        }
        let replay = request.try_clone();
        let response = client.execute(request).await?;
        let answered = response.url().clone();
        if answered.origin() != url.origin() {
            return Ok(response);
        }
        let nonce = remember_nonce(&key, &answered, NonceSource::Resource, response.headers());
        if response.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let Some(mut replay) = replay else {
            return Ok(response);
        };
        if nonce.is_some() && asks_for_nonce(&response) && !nonce_retried {
            nonce_retried = true;
        } else if answered != url && !redirect_retried {
            redirect_retried = true;
        } else {
            return Ok(response);
        }
        *replay.url_mut() = answered;
        request = replay;
    }
}

/// rmcp's stock HTTP client, with proofs for bound tokens. For callers outside
/// the gateway, whose own client uses [`send`].
///
/// The stock client does not show a response's headers, so this one cannot
/// answer a server that asks for a nonce.
#[derive(Clone)]
pub struct ProofHttpClient(pub reqwest::Client);

impl ProofHttpClient {
    /// Move a bound token into headers, so the stock client adds no bearer.
    fn prove(
        token: Option<String>,
        method: &str,
        uri: &str,
        headers: &mut HashMap<HeaderName, HeaderValue>,
    ) -> Result<Option<String>, StreamableHttpError<reqwest::Error>> {
        let Some(token) = token else {
            return Ok(None);
        };
        if bound_key(&token).is_none() {
            return Ok(Some(token));
        }
        let proved = Url::parse(uri)
            .ok()
            .and_then(|url| credential_headers(&token, method, &url))
            .ok_or_else(|| {
                StreamableHttpError::UnexpectedServerResponse("no DPoP proof could be made".into())
            })?;
        headers.extend(
            proved
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
        Ok(None)
    }
}

impl StreamableHttpClient for ProofHttpClient {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_token: Option<String>,
        mut headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let token = Self::prove(auth_token, "POST", &uri, &mut headers)?;
        self.0
            .post_message(uri, message, session_id, token, headers)
            .await
    }

    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_token: Option<String>,
        mut headers: HashMap<HeaderName, HeaderValue>,
        limits: StreamableHttpResponseLimits,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let token = Self::prove(auth_token, "POST", &uri, &mut headers)?;
        self.0
            .post_message_with_response_limits(uri, message, session_id, token, headers, limits)
            .await
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        auth_token: Option<String>,
        mut headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        let token = Self::prove(auth_token, "DELETE", &uri, &mut headers)?;
        self.0.delete_session(uri, session_id, token, headers).await
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_token: Option<String>,
        mut headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let token = Self::prove(auth_token, "GET", &uri, &mut headers)?;
        self.0
            .get_stream(uri, session_id, last_event_id, token, headers)
            .await
    }

    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_token: Option<String>,
        mut headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let token = Self::prove(auth_token, "GET", &uri, &mut headers)?;
        self.0
            .get_stream_with_max_sse_event_size(
                uri,
                session_id,
                last_event_id,
                token,
                headers,
                max_sse_event_size,
            )
            .await
    }
}

#[cfg(all(test, feature = "http-axum"))]
mod tests;
