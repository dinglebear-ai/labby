//! DPoP: tokens tied to the key of the client that got them (RFC 9449).
//!
//! Follows the MCP profile whose revision and setting are registered as
//! `labby_runtime::mcp_extensions::McpExtension::Dpop`. Proof creation is used by
//! Labby as a client of connected servers; proof checks by Labby as an
//! authorization server and a resource server.
//!
//! The setting decides only what Labby advertises and which new bindings it
//! makes. A token or grant that is already bound keeps needing its proof when
//! the setting is turned off, so turning it off never makes one a bearer token.

use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use url::Url;

use crate::util::{now_unix, random_token};

#[cfg(feature = "http-axum")]
pub mod server;

/// The proof algorithms Labby accepts and advertises everywhere.
pub const SIGNING_ALGORITHMS: &[&str] = &["ES256"];
/// How far a proof's `iat` may be from now, either way.
const PROOF_WINDOW_SECS: i64 = 300;
const MAX_PROOF_BYTES: usize = 8 * 1024;
const MAX_JTI_BYTES: usize = 256;
/// Proofs remembered at once. When full the oldest is forgotten, which leaves
/// that one proof to its time window instead of refusing honest clients.
const MAX_REMEMBERED_PROOFS: usize = 65_536;

/// Whether the extension is on. Ask at each use: the setting applies live.
#[cfg(any(feature = "http-axum", feature = "upstream-oauth-rmcp"))]
pub(crate) fn enabled() -> bool {
    labby_runtime::mcp_extensions::enabled(labby_runtime::mcp_extensions::McpExtension::Dpop)
}

/// The algorithms for a metadata document: `None` while the extension is off.
#[cfg(feature = "http-axum")]
#[must_use]
pub fn advertised_algorithms() -> Option<Vec<String>> {
    enabled().then(|| SIGNING_ALGORITHMS.iter().map(ToString::to_string).collect())
}

/// Why a proof was refused. The text is safe to show and never quotes the proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProofError {
    #[error("DPoP proof is missing")]
    Missing,
    #[error("more than one DPoP proof was sent")]
    Repeated,
    #[error("DPoP proof is malformed")]
    Malformed,
    #[error("DPoP proof algorithm is not supported")]
    Algorithm,
    #[error("DPoP proof signature is invalid")]
    Signature,
    #[error("DPoP proof htm does not match the request method")]
    Method,
    #[error("DPoP proof htu does not match the request URI")]
    Uri,
    #[error("DPoP proof iat is outside the accepted window")]
    Time,
    #[error("DPoP proof ath does not match the access token")]
    AccessToken,
    #[error("DPoP proof was made with another key")]
    Key,
    #[error("DPoP proof was already used")]
    Replayed,
}

/// What a proof must be about.
#[derive(Clone, Copy)]
pub struct ProofTarget<'a> {
    pub method: &'a str,
    /// The addresses this server answers the request at; the proof must name one.
    pub uris: &'a [String],
    /// The access token the proof is sent with. `None` at the token endpoint.
    pub access_token: Option<&'a str>,
}

/// A proof that passed every check but the replay one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedProof {
    /// RFC 7638 SHA-256 thumbprint of the proof's key.
    pub thumbprint: String,
    replay_id: [u8; 32],
    expires_at: i64,
}

#[derive(Deserialize)]
struct ProofHeader {
    typ: String,
    alg: String,
    jwk: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    crit: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ProofClaims {
    jti: String,
    htm: String,
    htu: String,
    /// A NumericDate, which may have a fraction (RFC 7519 section 2).
    iat: f64,
    #[serde(default)]
    ath: Option<String>,
}

/// Check a proof against the request it came with (RFC 9449 section 4.3).
///
/// # Errors
/// The first check the proof fails.
pub fn verify_proof(proof: &str, target: ProofTarget<'_>) -> Result<VerifiedProof, ProofError> {
    verify_proof_at(proof, target, now_unix())
}

fn verify_proof_at(
    proof: &str,
    target: ProofTarget<'_>,
    now: i64,
) -> Result<VerifiedProof, ProofError> {
    if proof.len() > MAX_PROOF_BYTES {
        return Err(ProofError::Malformed);
    }
    let (header, _) = proof.split_once('.').ok_or(ProofError::Malformed)?;
    let header: ProofHeader = URL_SAFE_NO_PAD
        .decode(header)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(ProofError::Malformed)?;
    if header.typ != "dpop+jwt" || header.crit.is_some() {
        return Err(ProofError::Malformed);
    }
    if !SIGNING_ALGORITHMS.contains(&header.alg.as_str()) {
        return Err(ProofError::Algorithm);
    }
    let (x, y) = p256_coordinates(&header.jwk).ok_or(ProofError::Malformed)?;
    let key = DecodingKey::from_ec_components(&x, &y).map_err(|_| ProofError::Malformed)?;
    let mut validation = Validation::new(Algorithm::ES256);
    validation.required_spec_claims.clear();
    validation.validate_exp = false;
    validation.validate_aud = false;
    let claims = jsonwebtoken::decode::<ProofClaims>(proof, &key, &validation)
        .map_err(|error| match error.kind() {
            jsonwebtoken::errors::ErrorKind::InvalidSignature => ProofError::Signature,
            _ => ProofError::Malformed,
        })?
        .claims;
    if claims.jti.is_empty() || claims.jti.len() > MAX_JTI_BYTES {
        return Err(ProofError::Malformed);
    }
    if claims.htm != target.method {
        return Err(ProofError::Method);
    }
    let proven = comparable_uri(&claims.htu).ok_or(ProofError::Uri)?;
    if !target
        .uris
        .iter()
        .filter_map(|uri| comparable_uri(uri))
        .any(|uri| uri == proven)
    {
        return Err(ProofError::Uri);
    }
    let iat = claims.iat.floor() as i64;
    if iat < now.saturating_sub(PROOF_WINDOW_SECS) || iat > now.saturating_add(PROOF_WINDOW_SECS) {
        return Err(ProofError::Time);
    }
    if let Some(token) = target.access_token {
        let proven = claims.ath.ok_or(ProofError::AccessToken)?;
        if !bool::from(access_token_hash(token).as_bytes().ct_eq(proven.as_bytes())) {
            return Err(ProofError::AccessToken);
        }
    }
    let thumbprint = thumbprint(&x, &y);
    let replay_id = Sha256::new()
        .chain_update(thumbprint.as_bytes())
        .chain_update(claims.jti.as_bytes())
        .finalize()
        .into();
    Ok(VerifiedProof {
        thumbprint,
        replay_id,
        expires_at: iat.saturating_add(PROOF_WINDOW_SECS),
    })
}

/// The canonical coordinates of a public P-256 JWK. `None` for any other key,
/// and for one that gives its private part away.
fn p256_coordinates(jwk: &serde_json::Map<String, serde_json::Value>) -> Option<(String, String)> {
    let text = |name: &str| jwk.get(name).and_then(serde_json::Value::as_str);
    if text("kty") != Some("EC") || text("crv") != Some("P-256") || jwk.contains_key("d") {
        return None;
    }
    let coordinate = |name: &str| {
        let bytes = URL_SAFE_NO_PAD.decode(text(name)?).ok()?;
        (bytes.len() == 32).then(|| URL_SAFE_NO_PAD.encode(bytes))
    };
    Some((coordinate("x")?, coordinate("y")?))
}

/// RFC 7638: the required members in name order, without spaces.
fn thumbprint(x: &str, y: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(format!(
        r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#
    )))
}

/// Whether `value` has the shape of a SHA-256 thumbprint (`dpop_jkt`).
#[must_use]
pub fn is_thumbprint(value: &str) -> bool {
    value.len() == 43
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32)
}

fn access_token_hash(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

/// A URI as RFC 9449 compares it: normalized, without query and fragment.
fn comparable_uri(uri: &str) -> Option<Url> {
    let mut url = Url::parse(uri).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

/// The proofs seen lately, so that each is accepted once. Kept in memory: after
/// a restart a proof is limited by its time window alone.
#[derive(Default)]
pub struct ProofReplayCache {
    seen: Mutex<SeenProofs>,
}

#[derive(Default)]
struct SeenProofs {
    ids: HashSet<[u8; 32]>,
    order: VecDeque<([u8; 32], i64)>,
}

impl ProofReplayCache {
    /// Use up `proof`.
    ///
    /// # Errors
    /// [`ProofError::Replayed`] when it was used before.
    pub fn consume(&self, proof: &VerifiedProof) -> Result<(), ProofError> {
        self.consume_at(proof, now_unix(), MAX_REMEMBERED_PROOFS)
    }

    fn consume_at(&self, proof: &VerifiedProof, now: i64, limit: usize) -> Result<(), ProofError> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.ids.contains(&proof.replay_id) {
            return Err(ProofError::Replayed);
        }
        while seen
            .order
            .front()
            .is_some_and(|(_, expires_at)| *expires_at < now || seen.order.len() >= limit)
        {
            if let Some((id, _)) = seen.order.pop_front() {
                seen.ids.remove(&id);
            }
        }
        seen.ids.insert(proof.replay_id);
        seen.order.push_back((proof.replay_id, proof.expires_at));
        Ok(())
    }
}

/// A P-256 key that proves who holds a token.
pub struct ProofKey {
    key: EcdsaKeyPair,
    x: String,
    y: String,
}

impl std::fmt::Debug for ProofKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProofKey(<redacted>)")
    }
}

impl ProofKey {
    /// The key with this private scalar. `None` in the rare case that the bytes
    /// are no valid P-256 scalar.
    #[must_use]
    pub fn from_scalar(scalar: &[u8; 32]) -> Option<Self> {
        // RFC 5915 ECPrivateKey for P-256, without the optional public key.
        let mut der = Vec::with_capacity(51);
        der.extend_from_slice(&[0x30, 0x31, 0x02, 0x01, 0x01, 0x04, 0x20]);
        der.extend_from_slice(scalar);
        der.extend_from_slice(&[
            0xa0, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
        ]);
        let key = EcdsaKeyPair::from_private_key_der(&ECDSA_P256_SHA256_FIXED_SIGNING, &der);
        der.fill(0);
        let key = key.ok()?;
        // An uncompressed point: 0x04, then both coordinates.
        let point = key.public_key().as_ref();
        let x = URL_SAFE_NO_PAD.encode(point.get(1..33)?);
        let y = URL_SAFE_NO_PAD.encode(point.get(33..65)?);
        Some(Self { key, x, y })
    }

    #[must_use]
    pub fn thumbprint(&self) -> String {
        thumbprint(&self.x, &self.y)
    }

    /// A new proof for one request. `None` when `uri` is no HTTP address or the
    /// system gives no randomness.
    #[must_use]
    pub fn prove(
        &self,
        method: &str,
        uri: &str,
        access_token: Option<&str>,
        nonce: Option<&str>,
    ) -> Option<String> {
        self.prove_at(method, uri, access_token, nonce, now_unix())
    }

    pub(crate) fn prove_at(
        &self,
        method: &str,
        uri: &str,
        access_token: Option<&str>,
        nonce: Option<&str>,
        issued_at: i64,
    ) -> Option<String> {
        let header = serde_json::json!({
            "typ": "dpop+jwt",
            "alg": "ES256",
            "jwk": {"kty": "EC", "crv": "P-256", "x": self.x, "y": self.y},
        });
        let mut claims = serde_json::json!({
            "jti": random_token(18).ok()?,
            "htm": method,
            "htu": comparable_uri(uri)?.as_str(),
            "iat": issued_at,
        });
        if let Some(token) = access_token {
            claims["ath"] = access_token_hash(token).into();
        }
        if let Some(nonce) = nonce {
            claims["nonce"] = nonce.into();
        }
        self.sign(&header, &claims)
    }

    pub(crate) fn sign(
        &self,
        header: &serde_json::Value,
        claims: &serde_json::Value,
    ) -> Option<String> {
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self.key.sign(&SystemRandom::new(), input.as_bytes()).ok()?;
        Some(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

#[cfg(test)]
mod tests;
