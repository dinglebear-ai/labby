use std::fmt;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::SigningKey;
use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use tracing::warn;

use crate::error::AuthError;
use crate::util::{
    create_secret_file_atomically, ensure_restrictive_permissions, set_restrictive_permissions,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessClaims {
    pub iss: String,
    pub sub: String,
    pub aud: String,
    pub exp: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nbf: Option<usize>,
    pub iat: usize,
    pub jti: String,
    pub scope: String,
    pub azp: String,
    /// Canonical external identity-provider issuer verified before minting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_issuer: Option<String>,
    /// Stable local credential ID verified before minting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_credential_id: Option<String>,
    /// The refresh grant this token was issued under, which keeps its name when
    /// it is renewed. Absent from tokens that have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_family: Option<String>,
}

#[must_use]
pub fn is_canonical_access_token_id(token_id: &str) -> bool {
    !token_id.is_empty()
        && token_id.trim() == token_id
        && token_id.len() <= 256
        && !token_id.chars().any(char::is_control)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwksDocument {
    pub keys: Vec<JwkKey>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkKey {
    pub kty: String,
    #[serde(rename = "use")]
    pub use_: String,
    pub alg: String,
    pub kid: String,
    pub crv: String,
    pub x: String,
}

#[derive(Clone)]
pub struct SigningKeys {
    pub key_id: String,
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    jwks: JwksDocument,
}

impl fmt::Debug for SigningKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKeys")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

impl SigningKeys {
    pub fn load_or_create(path: &Path) -> Result<Self, AuthError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                AuthError::Storage(format!(
                    "create signing key directory `{}`: {error}",
                    parent.display()
                ))
            })?;
        }

        let existed = path.exists();
        if existed {
            ensure_restrictive_permissions(path)?;
        }

        let private_key = if existed {
            let key_bytes = std::fs::read(path).map_err(|error| {
                AuthError::Storage(format!("read signing key `{}`: {error}", path.display()))
            })?;
            match SigningKey::from_pkcs8_der(&key_bytes) {
                Ok(key) => key,
                Err(_) => {
                    // Pre-Ed25519 releases stored an RSA PKCS#8 key at this
                    // path. Quarantine any non-Ed25519 material and rotate to
                    // a constant-time signing primitive; never silently reuse
                    // the vulnerable signing path.
                    let retired =
                        path.with_extension(format!("retired-{}", crate::util::now_unix()));
                    std::fs::rename(path, &retired).map_err(|error| {
                        AuthError::Storage(format!(
                            "retire legacy signing key `{}`: {error}",
                            path.display()
                        ))
                    })?;
                    set_restrictive_permissions(&retired)?;
                    generate_signing_key(path)?
                }
            }
        } else {
            generate_signing_key(path)?
        };

        ensure_restrictive_permissions(path)?;
        Self::from_private_key(&private_key)
    }

    /// Load an already persisted Ed25519 key for a quarantined candidate.
    /// Never create or rotate key material at this boundary.
    pub(crate) fn load_existing(path: &Path) -> Result<Self, AuthError> {
        use std::io::Read as _;
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags, open};
            let fd = open(
                path,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|_| AuthError::Storage("existing signing key unavailable".into()))?;
            std::fs::File::from(fd)
        };
        #[cfg(not(unix))]
        let file = std::fs::File::open(path)
            .map_err(|_| AuthError::Storage("existing signing key unavailable".into()))?;
        let metadata = file
            .metadata()
            .map_err(|_| AuthError::Storage("existing signing key unavailable".into()))?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 16 * 1024 {
            return Err(AuthError::Storage(
                "existing signing key is unverified".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(AuthError::InsecurePermissions {
                    path: path.to_path_buf(),
                });
            }
        }
        #[cfg(not(unix))]
        ensure_restrictive_permissions(path)?;
        let mut raw = Vec::new();
        file.take(16 * 1024 + 1)
            .read_to_end(&mut raw)
            .map_err(|_| AuthError::Storage("existing signing key unavailable".into()))?;
        if raw.len() > 16 * 1024 {
            return Err(AuthError::Storage(
                "existing signing key is unverified".into(),
            ));
        }
        let key = SigningKey::from_pkcs8_der(&raw)
            .map_err(|_| AuthError::Storage("existing Ed25519 signing key required".into()))?;
        Self::from_private_key(&key)
    }

    pub fn issue_access_token(&self, claims: &AccessClaims) -> Result<String, AuthError> {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.key_id.clone());
        encode(&header, claims, &self.encoding_key)
            .map_err(|error| AuthError::Storage(format!("encode access token: {error}")))
    }

    /// Validate signature, algorithm, audience, AND issuer in a single
    /// pass — the issuer is enforced via `Validation::set_issuer` BEFORE
    /// decode (RFC 7519 §4.1.1 compliant) rather than via a manual
    /// `claims.iss != expected` check after decode.
    pub fn validate_access_token_with_issuer(
        &self,
        token: &str,
        expected_audience: &str,
        expected_issuer: &str,
    ) -> Result<AccessClaims, AuthError> {
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[expected_audience]);
        validation.set_issuer(&[expected_issuer]);
        validation.validate_nbf = true;
        let claims = decode::<AccessClaims>(token, &self.decoding_key, &validation)
            .map(|data| data.claims)
            .map_err(|error| {
                warn!(
                    kind = "auth_failed",
                    reason = ?error.kind(),
                    "access token rejected"
                );
                AuthError::InvalidAccessToken
            })?;
        if claims.azp.trim().is_empty() || claims.azp != claims.azp.trim() {
            warn!(
                kind = "auth_failed",
                reason = "invalid_azp",
                "access token rejected"
            );
            return Err(AuthError::InvalidAccessToken);
        }
        Ok(claims)
    }

    pub const fn jwks(&self) -> &JwksDocument {
        &self.jwks
    }

    fn from_private_key(private_key: &SigningKey) -> Result<Self, AuthError> {
        let private_der = private_key
            .to_pkcs8_der()
            .map_err(|error| AuthError::Storage(format!("encode signing key DER: {error}")))?;
        let public_key = private_key.verifying_key();
        let public_der = public_key
            .to_public_key_der()
            .map_err(|error| AuthError::Storage(format!("encode public key DER: {error}")))?;
        let digest = Sha256::digest(public_der.as_bytes());
        let key_id = URL_SAFE_NO_PAD.encode(&digest[..12]);

        let jwks = JwksDocument {
            keys: vec![JwkKey {
                kty: "OKP".to_string(),
                use_: "sig".to_string(),
                alg: "EdDSA".to_string(),
                kid: key_id.clone(),
                crv: "Ed25519".to_string(),
                x: URL_SAFE_NO_PAD.encode(public_key.as_bytes()),
            }],
        };

        Ok(Self {
            key_id,
            encoding_key: EncodingKey::from_ed_der(private_der.as_bytes()),
            // jsonwebtoken's RustCrypto verifier consumes the raw 32-byte
            // Ed25519 public point here (its from_ed_der name is historical).
            decoding_key: DecodingKey::from_ed_der(public_key.as_bytes()),
            jwks,
        })
    }
}

fn generate_signing_key(path: &Path) -> Result<SigningKey, AuthError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| AuthError::Storage(format!("generate Ed25519 key material: {error}")))?;
    let key = SigningKey::from_bytes(&bytes);
    bytes.fill(0);
    let der = key
        .to_pkcs8_der()
        .map_err(|error| AuthError::Storage(format!("encode signing key DER: {error}")))?;
    if create_secret_file_atomically(path, der.as_bytes())? {
        Ok(key)
    } else {
        // A concurrent initializer published first. Every process must use
        // that persisted identity rather than its discarded candidate.
        ensure_restrictive_permissions(path)?;
        let winner = std::fs::read(path).map_err(|error| {
            AuthError::Storage(format!("read signing key `{}`: {error}", path.display()))
        })?;
        SigningKey::from_pkcs8_der(&winner)
            .map_err(|error| AuthError::Storage(format!("decode winning signing key: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::decode_header;

    use super::{AccessClaims, SigningKeys};

    #[test]
    fn generated_key_is_reused_on_second_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth-jwt.pem");
        let first = SigningKeys::load_or_create(&path).unwrap();
        let second = SigningKeys::load_or_create(&path).unwrap();
        assert_eq!(first.key_id, second.key_id);
    }

    #[test]
    fn concurrent_fresh_home_initializers_share_persisted_jwks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth-jwt.pem");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let handles = (0..16)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    SigningKeys::load_or_create(&path).unwrap().jwks().clone()
                })
            })
            .collect::<Vec<_>>();
        let persisted = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        let reloaded = SigningKeys::load_or_create(&path).unwrap().jwks().clone();
        assert!(persisted.iter().all(|jwks| jwks == &reloaded));
    }

    #[cfg(unix)]
    #[test]
    fn signing_key_refuses_world_readable_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth-jwt.pem");
        std::fs::write(&path, "bad").unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o644)).unwrap();
        let err = SigningKeys::load_or_create(&path).unwrap_err();
        assert!(err.to_string().contains("permissions"));
    }

    #[test]
    fn minted_access_token_round_trips_and_contains_kid() {
        let signer = test_signer();
        let claims = sample_claims();
        let token = signer.issue_access_token(&claims).unwrap();
        let claims = signer
            .validate_access_token_with_issuer(
                &token,
                "https://lab.example.com",
                "https://lab.example.com",
            )
            .unwrap();
        assert_eq!(claims.aud, "https://lab.example.com");
        assert_ne!(claims.jti, "");
        assert!(decode_header(&token).unwrap().kid.is_some());
    }

    #[test]
    fn wrong_audience_is_rejected() {
        let signer = test_signer();
        let claims = sample_claims();
        let token = signer.issue_access_token(&claims).unwrap();
        let result = signer.validate_access_token_with_issuer(
            &token,
            "https://other.example.com",
            "https://lab.example.com",
        );
        assert!(
            result.is_err(),
            "token with wrong audience must be rejected"
        );
    }

    #[test]
    fn expired_access_token_is_rejected() {
        let signer = test_signer();
        let mut claims = sample_claims();
        claims.exp = 1;
        let token = signer.issue_access_token(&claims).unwrap();
        assert!(
            signer
                .validate_access_token_with_issuer(
                    &token,
                    "https://lab.example.com",
                    "https://lab.example.com",
                )
                .is_err()
        );
    }

    #[test]
    fn not_yet_valid_access_token_is_rejected() {
        let signer = test_signer();
        let mut claims = sample_claims();
        claims.nbf = Some(4_102_444_000);
        let token = signer.issue_access_token(&claims).unwrap();
        assert!(
            signer
                .validate_access_token_with_issuer(
                    &token,
                    "https://lab.example.com",
                    "https://lab.example.com",
                )
                .is_err()
        );
    }

    #[test]
    fn empty_authorized_party_is_rejected() {
        let signer = test_signer();
        let mut claims = sample_claims();
        claims.azp.clear();
        let token = signer.issue_access_token(&claims).unwrap();
        assert!(
            signer
                .validate_access_token_with_issuer(
                    &token,
                    "https://lab.example.com",
                    "https://lab.example.com",
                )
                .is_err(),
            "access token without a non-empty authorized party must be rejected"
        );
    }

    #[test]
    fn validate_with_issuer_accepts_matching_issuer() {
        let signer = test_signer();
        let claims = sample_claims();
        let token = signer.issue_access_token(&claims).unwrap();
        let decoded = signer
            .validate_access_token_with_issuer(
                &token,
                "https://lab.example.com",
                "https://lab.example.com",
            )
            .expect("token with matching issuer must validate");
        assert_eq!(decoded.iss, "https://lab.example.com");
    }

    #[test]
    fn validate_with_issuer_rejects_wrong_issuer_via_validation_struct() {
        // Locked decision: issuer enforcement uses Validation::set_issuer
        // BEFORE decode (so jsonwebtoken rejects up-front), not a manual
        // post-decode `claims.iss != expected` comparison.
        let signer = test_signer();
        let claims = sample_claims();
        let token = signer.issue_access_token(&claims).unwrap();
        let result = signer.validate_access_token_with_issuer(
            &token,
            "https://lab.example.com",
            "https://attacker.example.com",
        );
        assert!(
            result.is_err(),
            "token signed by us but with wrong expected issuer must be rejected"
        );
    }

    fn test_signer() -> SigningKeys {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth-jwt.pem");
        SigningKeys::load_or_create(&path).unwrap()
    }

    fn sample_claims() -> AccessClaims {
        AccessClaims {
            iss: "https://lab.example.com".to_string(),
            sub: "google-user".to_string(),
            aud: "https://lab.example.com".to_string(),
            exp: 4_102_444_800,
            nbf: None,
            iat: 1_700_000_000,
            jti: "test-jti".to_string(),
            scope: "lab".to_string(),
            azp: "client".to_string(),
            identity_issuer: Some(crate::google::GOOGLE_ISSUER.to_string()),
            identity_credential_id: None,
            grant_family: None,
        }
    }
}
