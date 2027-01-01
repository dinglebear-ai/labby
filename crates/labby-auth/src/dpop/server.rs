//! Labby as the server: which token a request presents, whether its client
//! proved it, and what a refusal tells the client.

use axum::http::{HeaderMap, HeaderValue, Method, header};

use super::{ProofError, ProofTarget, SIGNING_ALGORITHMS, VerifiedProof, verify_proof};
use crate::error::AuthError;
use crate::jwt::AccessClaims;
use crate::state::AuthState;

/// The request header that carries a proof.
pub const PROOF_HEADER: &str = "dpop";

/// The token of an `Authorization` header and how it was sent.
pub struct PresentedToken {
    pub token: String,
    /// Sent with the `DPoP` scheme, which only takes tokens tied to a key.
    pub with_proof: bool,
}

impl PresentedToken {
    /// `None` for a malformed header or any other scheme.
    #[must_use]
    pub fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
        if let Some(token) = crate::middleware::parse_bearer_token(value) {
            return Some(Self {
                token,
                with_proof: false,
            });
        }
        let mut parts = value.split_whitespace();
        let (scheme, token) = (parts.next()?, parts.next()?);
        (parts.next().is_none() && scheme.eq_ignore_ascii_case("dpop")).then(|| Self {
            token: token.to_owned(),
            with_proof: true,
        })
    }
}

/// The request a token came with.
pub struct TokenRequestContext<'a> {
    pub headers: &'a HeaderMap,
    pub method: &'a Method,
    /// The public addresses that reach this request.
    pub uris: &'a [String],
    /// The proof was checked when the request came in, and it counts only once.
    pub proof_checked: bool,
}

/// Why a token was refused, as far as its challenge tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenRefusal {
    /// An ordinary bearer token that is not valid here.
    Bearer,
    /// A token that is tied to a key came without its proof, as a bearer token.
    BoundAsBearer,
    /// The token of a `DPoP` request is not valid here or not tied to a key.
    DpopToken,
    /// The token is good, but its proof is not.
    Proof(ProofError),
}

impl AuthState {
    /// Validate the access token of a request, and its client's proof when the
    /// token is tied to a key.
    ///
    /// # Errors
    /// What to tell the client; see [`append_challenge`].
    pub fn validate_request_token(
        &self,
        presented: &PresentedToken,
        request: &TokenRequestContext<'_>,
        audience: &str,
        issuer: &str,
    ) -> Result<AccessClaims, TokenRefusal> {
        let invalid = if presented.with_proof {
            TokenRefusal::DpopToken
        } else {
            TokenRefusal::Bearer
        };
        let claims = self
            .signing_keys
            .validate_any_access_token(&presented.token, audience, issuer)
            .map_err(|_| invalid)?;
        let Some(bound) = claims.cnf.as_ref() else {
            return if presented.with_proof {
                Err(TokenRefusal::DpopToken)
            } else {
                Ok(claims)
            };
        };
        if !presented.with_proof {
            tracing::warn!(
                kind = "auth_failed",
                reason = "dpop_bound_token_as_bearer",
                "access token rejected"
            );
            return Err(TokenRefusal::BoundAsBearer);
        }
        if request.proof_checked {
            return Ok(claims);
        }
        let proof = proof_of(
            request.headers,
            ProofTarget {
                method: request.method.as_str(),
                uris: request.uris,
                access_token: Some(&presented.token),
            },
        )
        .and_then(|proof| proof.ok_or(ProofError::Missing))
        .and_then(|proof| {
            if proof.thumbprint == bound.jkt {
                Ok(proof)
            } else {
                Err(ProofError::Key)
            }
        })
        .and_then(|proof| self.request_proofs.consume(&proof));
        proof.map_err(|error| {
            // Only the holder of a valid token gets here, so this cannot be
            // used to flood the log without one.
            tracing::warn!(
                kind = "auth_failed",
                reason = %error,
                "access token rejected: DPoP proof refused"
            );
            TokenRefusal::Proof(error)
        })?;
        Ok(claims)
    }
}

/// The one proof in `headers`, checked against `target`. `None` without any.
fn proof_of(
    headers: &HeaderMap,
    target: ProofTarget<'_>,
) -> Result<Option<VerifiedProof>, ProofError> {
    let mut values = headers.get_all(PROOF_HEADER).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(ProofError::Repeated);
    }
    let proof = value.to_str().map_err(|_| ProofError::Malformed)?;
    verify_proof(proof, target).map(Some)
}

/// The addresses a client may have used for a request with this path: at the
/// resource's origin, and below the public URL when that has a path of its own.
#[must_use]
pub fn request_uris(audience: &str, public_url: &str, path: &str) -> Vec<String> {
    let mut uris = Vec::with_capacity(2);
    if let Ok(audience) = url::Url::parse(audience) {
        uris.push(format!("{}{path}", audience.origin().ascii_serialization()));
    }
    uris.push(format!("{}{path}", public_url.trim_end_matches('/')));
    uris
}

/// Add the `DPoP` challenge beside the `Bearer` one in `headers`.
///
/// The `Bearer` challenge stays its own header value, unchanged, so clients
/// that do not know DPoP see what they always saw. Nothing is added while the
/// extension is off, unless the client tried to use a token tied to a key.
pub fn append_challenge(headers: &mut HeaderMap, refusal: TokenRefusal) {
    if !super::enabled() && refusal == TokenRefusal::Bearer {
        return;
    }
    let Some(parameters) = headers
        .get(header::WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_owned)
    else {
        return;
    };
    let error = match refusal {
        TokenRefusal::Bearer => String::new(),
        TokenRefusal::BoundAsBearer => {
            "error=\"invalid_token\", error_description=\"The access token needs a DPoP proof\", "
                .into()
        }
        TokenRefusal::DpopToken => "error=\"invalid_token\", ".into(),
        TokenRefusal::Proof(error) => {
            format!("error=\"invalid_dpop_proof\", error_description=\"{error}\", ")
        }
    };
    let challenge = format!(
        "DPoP {error}algs=\"{}\", {parameters}",
        SIGNING_ALGORITHMS.join(" ")
    );
    if let Ok(value) = HeaderValue::from_str(&challenge) {
        headers.append(header::WWW_AUTHENTICATE, value);
    }
}

/// The key a token request proved.
pub(crate) struct TokenRequestProof(Result<Option<String>, ProofError>);

impl TokenRequestProof {
    pub(crate) fn from_headers(state: &AuthState, headers: &HeaderMap) -> Self {
        let uris = [crate::metadata::token_endpoint(state)];
        let target = ProofTarget {
            method: Method::POST.as_str(),
            uris: &uris,
            access_token: None,
        };
        Self(proof_of(headers, target).and_then(|proof| {
            proof
                .map(|proof| {
                    state.token_proofs.consume(&proof)?;
                    Ok(proof.thumbprint)
                })
                .transpose()
        }))
    }

    /// The key to tie the new token to, or `None` for a bearer token.
    ///
    /// `bound` is the key the redeemed code or refresh token is tied to, and
    /// `required` says that the client registered as one that always uses DPoP.
    /// Otherwise a proof counts only while the extension is on.
    pub(crate) fn key(
        &self,
        bound: Option<&str>,
        required: bool,
    ) -> Result<Option<String>, AuthError> {
        if bound.is_none() && !required && !super::enabled() {
            return Ok(None);
        }
        let key = self.0.clone()?;
        match (bound, &key) {
            (Some(_), None) => Err(ProofError::Missing.into()),
            (None, None) if required => Err(ProofError::Missing.into()),
            (Some(bound), Some(key)) if bound != key => Err(AuthError::InvalidGrant(
                "the grant is tied to another DPoP key".into(),
            )),
            _ => Ok(key),
        }
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
pub(crate) mod tests;
