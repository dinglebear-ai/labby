//! RFC 7523 workload JWT-bearer token request, sent by Labby itself.
//!
//! rmcp's enterprise helpers keep their token poster private, so Labby builds
//! this one grant on its pinned OAuth egress client. The checks mirror rmcp's
//! EMA token validation, except that an unattended workload token may never
//! carry more scope than was requested: no user consented to widen it.

use std::collections::HashSet;
use std::time::Duration;

use serde::Deserialize;
use url::{Host, Url};

use super::GrantHttpClient;

const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// Sanitized failures. Provider bodies and the assertion are never retained.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum JwtBearerError {
    InvalidRequest(&'static str),
    RequestFailed,
    InvalidGrant,
    Rejected { status: u16, code: &'static str },
    InvalidResponse(&'static str),
}

impl JwtBearerError {
    /// Sanitized reason and HTTP status for diagnostics; never provider text.
    pub(super) fn reason(&self) -> (&'static str, Option<u16>) {
        match self {
            Self::InvalidRequest(reason) | Self::InvalidResponse(reason) => (reason, None),
            Self::RequestFailed => ("token request failed", None),
            Self::InvalidGrant => ("invalid_grant", None),
            Self::Rejected { status, code } => (code, Some(*status)),
        }
    }
}

/// One public-client workload grant bound to an approved MCP resource.
pub(super) struct JwtBearerGrant {
    issuer: String,
    token_endpoint: String,
    client_id: String,
    resource: String,
    assertion: String,
    scopes: Vec<String>,
}

impl std::fmt::Debug for JwtBearerGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JwtBearerGrant { .. }")
    }
}

/// A validated resource-bound bearer token.
#[derive(Debug)]
pub(super) struct WorkloadToken {
    pub(super) access_token: String,
    pub(super) expires_in: Option<Duration>,
    pub(super) scopes: HashSet<String>,
}

impl JwtBearerGrant {
    pub(super) fn new(
        issuer: impl Into<String>,
        token_endpoint: impl Into<String>,
        client_id: impl Into<String>,
        resource: impl Into<String>,
        assertion: impl Into<String>,
    ) -> Self {
        Self {
            issuer: issuer.into(),
            token_endpoint: token_endpoint.into(),
            client_id: client_id.into(),
            resource: resource.into(),
            assertion: assertion.into(),
            scopes: Vec::new(),
        }
    }

    /// Request distinct scope tokens. No scopes omits the parameter.
    pub(super) fn with_scopes<I, S>(mut self, scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// Exchange once: no retry, redirect or fallback grant. The assertion is
    /// consumed on success and on failure.
    pub(super) async fn exchange(
        self,
        http: &GrantHttpClient,
    ) -> Result<WorkloadToken, JwtBearerError> {
        let request = self.request()?;
        let response = http
            .execute_native(request)
            .await
            .map_err(|_| JwtBearerError::RequestFailed)?;
        let requested = self.scopes.into_iter().collect();
        token_from_response(
            response.status().as_u16(),
            response.body(),
            &self.resource,
            requested,
        )
    }

    /// Validate and serialize the grant. Kept synchronous so no form
    /// serializer is held across an await.
    fn request(&self) -> Result<oauth2::HttpRequest, JwtBearerError> {
        for endpoint in [&self.issuer, &self.token_endpoint, &self.resource] {
            validate_endpoint(endpoint)?;
        }
        if self.client_id.trim().is_empty() || self.assertion.trim().is_empty() {
            return Err(JwtBearerError::InvalidRequest(
                "client ID and workload assertion must not be empty",
            ));
        }
        let distinct: HashSet<_> = self.scopes.iter().map(String::as_str).collect();
        if distinct.len() != self.scopes.len() || !self.scopes.iter().all(|s| is_scope_token(s)) {
            return Err(JwtBearerError::InvalidRequest(
                "scopes must be distinct non-empty tokens",
            ));
        }
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("grant_type", GRANT_TYPE)
            .append_pair("assertion", &self.assertion)
            .append_pair("resource", &self.resource);
        if !self.scopes.is_empty() {
            form.append_pair("scope", &self.scopes.join(" "));
        }
        form.append_pair("client_id", &self.client_id);
        oauth2::http::Request::builder()
            .method(oauth2::http::Method::POST)
            .uri(&self.token_endpoint)
            .header(
                oauth2::http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(oauth2::http::header::ACCEPT, "application/json")
            .body(form.finish().into_bytes())
            .map_err(|_| JwtBearerError::InvalidRequest("invalid token endpoint URI"))
    }
}

fn validate_endpoint(value: &str) -> Result<(), JwtBearerError> {
    let url =
        Url::parse(value).map_err(|_| JwtBearerError::InvalidRequest("invalid endpoint URL"))?;
    let loopback = match url.host() {
        Some(Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(JwtBearerError::InvalidRequest(
            "endpoint must use HTTPS or HTTP loopback without userinfo or fragments",
        ));
    }
    Ok(())
}

fn is_scope_token(scope: &str) -> bool {
    !scope.is_empty()
        && scope
            .bytes()
            .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Resource {
    Single(String),
    Multiple(Vec<String>),
}

impl Resource {
    fn is_exact(&self, expected: &str) -> bool {
        match self {
            Self::Single(value) => value == expected,
            Self::Multiple(values) => values.as_slice() == [expected],
        }
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    token_type: String,
    expires_in: Option<u64>,
    resource: Option<Resource>,
    scope: Option<String>,
    refresh_token: Option<String>,
    authorization_details: Option<Vec<serde_json::Value>>,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: Option<String>,
}

fn token_from_response(
    status: u16,
    body: &[u8],
    resource: &str,
    requested: HashSet<String>,
) -> Result<WorkloadToken, JwtBearerError> {
    if !(200..300).contains(&status) {
        let code = serde_json::from_slice::<ErrorResponse>(body)
            .ok()
            .and_then(|error| error.error);
        let code = match code.as_deref() {
            Some("invalid_grant") => return Err(JwtBearerError::InvalidGrant),
            Some("invalid_request") => "invalid_request",
            Some("invalid_client") => "invalid_client",
            Some("invalid_scope") => "invalid_scope",
            Some("invalid_target") => "invalid_target",
            Some("unauthorized_client") => "unauthorized_client",
            Some("unsupported_grant_type") => "unsupported_grant_type",
            Some("access_denied") => "access_denied",
            Some("temporarily_unavailable") => "temporarily_unavailable",
            Some("server_error") => "server_error",
            _ => "OAuth token request rejected",
        };
        return Err(JwtBearerError::Rejected { status, code });
    }
    let token: TokenResponse = serde_json::from_slice(body)
        .map_err(|_| JwtBearerError::InvalidResponse("malformed token response"))?;
    if token
        .authorization_details
        .as_ref()
        .is_some_and(|details| !details.is_empty())
    {
        return Err(JwtBearerError::InvalidResponse(
            "authorization_details is not supported",
        ));
    }
    if !token.token_type.eq_ignore_ascii_case("bearer")
        || token.access_token.trim().is_empty()
        || token.refresh_token.is_some()
        || token.expires_in == Some(0)
    {
        return Err(JwtBearerError::InvalidResponse(
            "invalid bearer token, lifetime, or unexpected refresh token",
        ));
    }
    // The resource need not be echoed, but must be exact when it is.
    if token
        .resource
        .as_ref()
        .is_some_and(|value| !value.is_exact(resource))
    {
        return Err(JwtBearerError::InvalidResponse(
            "access token resource mismatch",
        ));
    }
    let scopes = match token.scope.as_deref() {
        Some(scope) => {
            let parts: Vec<_> = scope.split(' ').collect();
            let granted: HashSet<_> = parts.iter().copied().collect();
            if granted.len() != parts.len() || !parts.iter().all(|s| is_scope_token(s)) {
                return Err(JwtBearerError::InvalidResponse(
                    "malformed or duplicate scopes",
                ));
            }
            if granted.iter().any(|s| !requested.contains(*s)) {
                return Err(JwtBearerError::InvalidResponse(
                    "access token scope exceeds requested scope",
                ));
            }
            granted.into_iter().map(str::to_owned).collect()
        }
        // Without `scope`, the requested scopes apply (RFC 6749 section 5.1).
        None => requested,
    };
    Ok(WorkloadToken {
        access_token: token.access_token,
        expires_in: token.expires_in.map(Duration::from_secs),
        scopes,
    })
}

#[cfg(test)]
#[path = "machine_jwt_bearer_tests.rs"]
mod tests;
