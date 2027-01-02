use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use bytes::BytesMut;
use std::error::Error as _;

use super::policy::{
    PUBLIC_CONNECT_TIMEOUT, PUBLIC_READ_TIMEOUT, PUBLIC_RESPONSE_LIMIT_BYTES, PUBLIC_TOTAL_TIMEOUT,
    filter_public_request_headers, filter_public_response_headers,
};
use super::types::{PublicRelayError, RelayTarget};

pub struct PublicRelayForwarder {
    client: reqwest::Client,
}

pub struct ForwardRequest {
    pub method: Method,
    pub target: RelayTarget,
    pub suffix_path: String,
    pub query: Option<String>,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Debug)]
pub struct ForwardResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OAuthCallbackQueryPresence {
    pub has_code: bool,
    pub has_state: bool,
    pub has_issuer: bool,
}

pub fn oauth_callback_query_presence(query: Option<&str>) -> OAuthCallbackQueryPresence {
    let mut presence = OAuthCallbackQueryPresence::default();
    let Some(query) = query else {
        return presence;
    };
    for (name, _) in url::form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "code" => presence.has_code = true,
            "state" => presence.has_state = true,
            "iss" => presence.has_issuer = true,
            _ => {}
        }
    }
    presence
}

impl PublicRelayForwarder {
    pub fn new() -> Result<Self, PublicRelayError> {
        drop(rustls::crypto::ring::default_provider().install_default());
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(PUBLIC_CONNECT_TIMEOUT)
            .read_timeout(PUBLIC_READ_TIMEOUT)
            .timeout(PUBLIC_TOTAL_TIMEOUT)
            .no_gzip()
            .build()
            .map_err(|error| PublicRelayError::ForwarderInitFailed(error.to_string()))?;
        Ok(Self { client })
    }

    pub async fn forward(
        &self,
        request: ForwardRequest,
    ) -> Result<ForwardResponse, PublicRelayError> {
        let target_label = request.target.redacted_label();
        let mut url = request.target.url().clone();
        let base_path = url.path().trim_end_matches('/').to_string();
        if !request.suffix_path.is_empty() {
            let mut path = base_path.clone();
            if !path.ends_with('/') {
                path.push('/');
            }
            path.push_str(request.suffix_path.trim_matches('/'));
            url.set_path(&path);
        }
        if !path_is_under_base(url.path(), &base_path) {
            return Err(PublicRelayError::InvalidSuffix(
                "normalized path escapes machine callback route".into(),
            ));
        }
        url.set_query(request.query.as_deref().filter(|query| !query.is_empty()));
        let query_presence = oauth_callback_query_presence(url.query());
        let request_id = request
            .headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok());
        tracing::debug!(
            surface = "api",
            service = "oauth_relay",
            action = "callback",
            stage = "forward_request",
            request_id,
            target = %target_label,
            query_has_code = query_presence.has_code,
            query_has_state = query_presence.has_state,
            query_has_issuer = query_presence.has_issuer,
            "public oauth callback relay outbound request prepared"
        );

        let mut builder = self.client.request(request.method, url);
        for (name, value) in &filter_public_request_headers(&request.headers) {
            builder = builder.header(name, value);
        }
        if !request.body.is_empty() {
            builder = builder.body(request.body);
        }

        let mut response = builder
            .send()
            .await
            .map_err(|error| map_forward_error("send", &target_label, error))?;
        let status_code = response.status().as_u16();
        let status = StatusCode::from_u16(status_code).map_err(|error| {
            // Practically unreachable: `reqwest::StatusCode` and
            // `axum::http::StatusCode` are both backed by the same `http`
            // crate type, so a status the upstream returned should always
            // convert. Still log it -- every other forward() failure branch
            // routes through `map_forward_error`'s `tracing::warn!`, and a
            // silent `UpstreamError` here would be the one asymmetric
            // exception.
            tracing::warn!(
                surface = "api",
                service = "oauth_relay",
                action = "callback.forward",
                stage = "status_code",
                target = %target_label,
                status_code,
                error = %error,
                "public oauth callback relay upstream returned an unconvertible status code"
            );
            PublicRelayError::UpstreamError
        })?;
        let headers = filter_public_response_headers(response.headers());
        let mut out = BytesMut::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| map_forward_error("read_body", &target_label, error))?
        {
            if out.len() + chunk.len() > PUBLIC_RESPONSE_LIMIT_BYTES {
                return Err(PublicRelayError::ResponseTooLarge);
            }
            out.extend_from_slice(&chunk);
        }
        Ok(ForwardResponse {
            status,
            headers,
            body: out.freeze(),
        })
    }
}

fn path_is_under_base(path: &str, base: &str) -> bool {
    path == base
        || path
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn map_forward_error(
    stage: &'static str,
    target_label: &str,
    error: reqwest::Error,
) -> PublicRelayError {
    let mapped = if error.is_timeout() {
        PublicRelayError::UpstreamTimeout
    } else {
        PublicRelayError::UpstreamError
    };
    tracing::warn!(
        surface = "api",
        service = "oauth_relay",
        action = "callback.forward",
        stage,
        target = target_label,
        kind = mapped.kind(),
        source = %reqwest_source_without_url(&error),
        "public oauth callback relay upstream failure"
    );
    mapped
}

fn reqwest_source_without_url(error: &reqwest::Error) -> String {
    let mut parts = Vec::new();
    let mut source = error.source();
    while let Some(cause) = source {
        parts.push(cause.to_string());
        source = cause.source();
    }
    if parts.is_empty() {
        if error.is_timeout() {
            "timeout".to_string()
        } else if error.is_connect() {
            "connect error".to_string()
        } else if error.is_body() {
            "body error".to_string()
        } else {
            "request error".to_string()
        }
    } else {
        parts.join(": ")
    }
}

#[cfg(test)]
mod tests;
