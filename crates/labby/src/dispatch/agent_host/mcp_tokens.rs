//! Each agent session's Labby MCP token (the agent host's `mcp_token` seam).
//!
//! An agent gets an access token Labby signs itself, for the session owner and
//! with the owner's scopes, where `lab` takes the place of `lab:admin`, so it
//! reaches the owner's tools and never the agent host, which needs that scope.
//! The token is minted with the same signing keys, issuer and audience as the
//! owner's own OAuth token (`labby_auth::token`'s minting), under the client id
//! [`AGENT_CLIENT_ID`].
//! Labby's auth layer asks [`AgentMcpTokens`] about every such token
//! (`AuthState::set_access_token_check`): it is live only while its session's
//! adapter runs, so disposing, idling out or restarting ends it.
//!
//! Only an owner who reached the agent host with a Labby OAuth token gets one:
//! a project credential carries a loadout binding an access token cannot, and a
//! static bearer or browser session has no OAuth grant to stand beside.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use labby_agent_host::mcp_token::{LABBY_MCP_SERVER, McpTokens};
use labby_agent_host::{McpEndpoint, OwnerId, SecretValue, SessionId};
use labby_auth::jwt::AccessClaims;
use labby_auth::state::{AccessTokenCheck, AuthState};

/// The `azp` of every agent token; only these are checked against live sessions.
pub const AGENT_CLIENT_ID: &str = "labby-agent-host";

/// The scope an agent token never carries.
const ADMIN_SCOPE: &str = "lab:admin";

/// The scope of an agent that only reads: Labby then serves it only tools that
/// say they change nothing.
const READ_SCOPE: &str = "lab:read";

/// How long a token is signed for. Revocation ends it sooner; a session that
/// runs longer gets a new one when its adapter next starts.
const TOKEN_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// Mints, tracks and checks agent session tokens.
pub struct AgentMcpTokens {
    auth: Arc<AuthState>,
    state: Mutex<Tokens>,
}

#[derive(Default)]
struct Tokens {
    /// Each owner's latest OAuth connection to the agent host.
    owners: HashMap<OwnerId, SignIn>,
    /// Each session's live token.
    live: HashMap<SessionId, LiveToken>,
}

struct LiveToken {
    /// The sign-in subject it was minted for.
    subject: String,
    jti: String,
    /// Whether that sign-in was an administrator's.
    administrator: bool,
}

/// What an agent's token takes over from its owner's.
#[derive(Clone)]
struct SignIn {
    /// Who the owner is signed in as now, which after a move to another login
    /// is not the subject their accounts are filed under.
    subject: String,
    scopes: Vec<String>,
    /// Whether the sign-in carried `lab:admin`, which `scopes` leaves out.
    administrator: bool,
}

impl std::fmt::Debug for AgentMcpTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentMcpTokens").finish_non_exhaustive()
    }
}

/// The process's tokens, installed as `auth`'s check on first use. The router
/// calls this when it builds the auth layers, so a token from before a restart
/// is refused from the first request, not only once the agent host starts.
pub fn installation(auth: &Arc<AuthState>) -> Arc<AgentMcpTokens> {
    static TOKENS: std::sync::OnceLock<Arc<AgentMcpTokens>> = std::sync::OnceLock::new();
    TOKENS
        .get_or_init(|| AgentMcpTokens::install(Arc::clone(auth)))
        .clone()
}

impl AgentMcpTokens {
    /// Tokens signed with `auth`'s keys. Registers itself as the access token
    /// check, so revoked agent tokens are refused everywhere Labby
    /// authenticates.
    pub fn install(auth: Arc<AuthState>) -> Arc<Self> {
        let tokens = Arc::new(Self {
            auth: Arc::clone(&auth),
            state: Mutex::default(),
        });
        if !auth.set_access_token_check(tokens.clone()) {
            tracing::warn!(
                service = super::SERVICE,
                "an access token check was already set; agent tokens are refused"
            );
        }
        tokens
    }

    /// An owner reached the agent host, signed in as `subject`: with `oauth` (a
    /// Labby OAuth token) their agents get `scopes` minus `lab:admin`. Any other
    /// connection changes nothing, so it cannot take the tools from the OAuth
    /// client.
    pub fn connected(&self, owner: &OwnerId, subject: &str, oauth: bool, scopes: &[String]) {
        if oauth {
            let sign_in = SignIn {
                subject: subject.to_owned(),
                scopes: agent_scopes(scopes),
                administrator: scopes.iter().any(|scope| scope == ADMIN_SCOPE),
            };
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .owners
                .insert(owner.clone(), sign_in);
        }
    }

    /// Whoever signs in as `subject` was removed: their live tokens end, and
    /// their agents get no new one until they connect again.
    pub fn forget_subject(&self, subject: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.owners.retain(|_, sign_in| sign_in.subject != subject);
        state.live.retain(|_, token| token.subject != subject);
    }

    /// The session whose agent holds the token `jti` now.
    pub fn session_of(&self, jti: &str) -> Option<SessionId> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut live = state.live.iter();
        live.find(|(_, token)| token.jti == jti)
            .map(|(session, _)| session.clone())
    }

    /// Whether an agent that an administrator started holds the token `jti` now.
    pub fn is_administrators(&self, jti: &str) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .live
            .values()
            .any(|token| token.jti == jti && token.administrator)
    }

    fn mint(
        &self,
        sign_in: &SignIn,
        scopes: &[String],
    ) -> Result<(String, String, String), String> {
        let config = &self.auth.config;
        let issuer = config
            .public_url
            .as_ref()
            .map(|url| url.as_str().trim_end_matches('/').to_owned())
            .ok_or("this Labby has no public URL, so it cannot sign agent tokens")?;
        let audience = labby_auth::metadata::canonical_resource_url(&self.auth)
            .trim_end_matches('/')
            .to_owned();
        let now = labby_auth::util::now_unix();
        let as_usize = |value: i64| usize::try_from(value).map_err(|_| "clock out of range");
        let jti = format!("agent-{}", uuid::Uuid::new_v4());
        let token = self
            .auth
            .signing_keys
            .issue_access_token(&AccessClaims {
                iss: issuer,
                sub: sign_in.subject.clone(),
                aud: audience.clone(),
                exp: as_usize(now.saturating_add(TOKEN_TTL_SECS))?,
                nbf: None,
                iat: as_usize(now)?,
                jti: jti.clone(),
                scope: scopes.join(" "),
                azp: AGENT_CLIENT_ID.to_owned(),
                identity_issuer: None,
                identity_credential_id: None,
                grant_family: None,
            })
            .map_err(|_| "Labby could not sign an agent token".to_owned())?;
        Ok((jti, token, audience))
    }
}

/// The owner's scopes an agent keeps: all but `lab:admin`, whose right to run
/// tools stays as `lab`.
fn agent_scopes(scopes: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = scopes
        .iter()
        .map(|scope| match scope.as_str() {
            ADMIN_SCOPE => "lab".to_owned(),
            _ => scope.clone(),
        })
        .collect();
    kept.sort();
    kept.dedup();
    kept
}

impl McpTokens for AgentMcpTokens {
    fn issue(
        &self,
        owner: &OwnerId,
        session: &SessionId,
        read_only: bool,
    ) -> Result<McpEndpoint, String> {
        // Held until the token is live, so `forget_subject` cannot miss it.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let sign_in =
            state.owners.get(owner).cloned().ok_or(
                "Labby gives agents its tools only when you sign in with a Labby OAuth token",
            )?;
        if sign_in.scopes.is_empty() {
            return Err("your sign-in has no scope an agent may keep".to_owned());
        }
        // Every scope an agent may keep includes reading.
        let reading = [READ_SCOPE.to_owned()];
        let scopes = if read_only {
            &reading
        } else {
            &sign_in.scopes[..]
        };
        let (jti, token, url) = self.mint(&sign_in, scopes)?;
        state.live.insert(
            session.clone(),
            LiveToken {
                subject: sign_in.subject,
                jti,
                administrator: sign_in.administrator,
            },
        );
        Ok(McpEndpoint {
            name: LABBY_MCP_SERVER.to_owned(),
            url,
            bearer: SecretValue::new(token),
        })
    }

    fn revoke(&self, session: &SessionId) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .live
            .remove(session);
    }
}

impl AccessTokenCheck for AgentMcpTokens {
    fn admits(&self, claims: &AccessClaims) -> bool {
        if claims.azp != AGENT_CLIENT_ID {
            return true;
        }
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.live.values().any(|token| token.jti == claims.jti)
            && !claims
                .scope
                .split_whitespace()
                .any(|scope| scope == ADMIN_SCOPE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn agent_tokens_carry_no_admin_and_die_with_their_session() {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let root = directory.path().canonicalize().unwrap();
        let auth = Arc::new(
            AuthState::new(labby_auth::config::AuthConfig {
                mode: labby_auth::config::AuthMode::OAuth,
                public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
                sqlite_path: root.join("auth.db"),
                key_path: root.join("auth-key.pem"),
                google: labby_auth::config::GoogleConfig {
                    client_id: "client".into(),
                    client_secret: "secret".into(),
                    callback_url: None,
                    callback_path: "/auth/google/callback".into(),
                    scopes: vec!["openid".into()],
                },
                token_encryption_key: Some(
                    labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32))
                        .unwrap(),
                ),
                ..Default::default()
            })
            .await
            .unwrap(),
        );
        let tokens = AgentMcpTokens::install(Arc::clone(&auth));
        let owner = OwnerId::new("owner-test");
        let session = SessionId::new("s1");

        // No OAuth connection yet: no token, and a reason.
        assert!(tokens.issue(&owner, &session, false).is_err());
        // The subject differs from the owner once they moved to another login.
        let scopes = ["lab:admin".into(), "lab:read".into()];
        tokens.connected(&owner, "current-subject", true, &scopes);
        let endpoint = tokens.issue(&owner, &session, false).unwrap();
        let audience = labby_auth::metadata::canonical_resource_url(&auth);
        let issuer = auth
            .config
            .public_url
            .as_ref()
            .unwrap()
            .as_str()
            .trim_end_matches('/')
            .to_owned();
        let claims = auth
            .signing_keys
            .validate_access_token_with_issuer(
                endpoint.bearer.expose(),
                audience.trim_end_matches('/'),
                &issuer,
            )
            .unwrap();
        assert_eq!(claims.sub, "current-subject");
        assert_eq!(claims.scope, "lab lab:read");
        assert_eq!(claims.azp, AGENT_CLIENT_ID);
        assert!(tokens.admits(&claims));
        // The token leaves `lab:admin` out, but Labby knows whose agent it is.
        assert!(tokens.is_administrators(&claims.jti));

        // One that only reads can only read.
        let reading = tokens.issue(&owner, &session, true).unwrap();
        let reading = auth
            .signing_keys
            .validate_access_token_with_issuer(
                reading.bearer.expose(),
                audience.trim_end_matches('/'),
                &issuer,
            )
            .unwrap();
        assert_eq!(reading.scope, "lab:read");
        assert!(tokens.admits(&reading));

        // A new start replaces the old token.
        let again = tokens.issue(&owner, &session, false).unwrap();
        assert!(!tokens.admits(&claims));
        let current = auth
            .signing_keys
            .validate_access_token_with_issuer(
                again.bearer.expose(),
                audience.trim_end_matches('/'),
                &issuer,
            )
            .unwrap();
        assert!(tokens.admits(&current));
        tokens.revoke(&session);
        assert!(!tokens.admits(&current));

        // Other tokens are not this check's business.
        let mut other = current.clone();
        other.azp = "some-client".into();
        assert!(tokens.admits(&other));

        // A browser connection leaves the owner's OAuth client its tools, and
        // gives none to an owner who never used one.
        tokens.connected(&owner, "current-subject", false, &["lab:read".into()]);
        assert!(tokens.issue(&owner, &session, false).is_ok());
        let browser_only = OwnerId::new("owner-browser");
        tokens.connected(
            &browser_only,
            "browser-subject",
            false,
            &["lab:read".into()],
        );
        assert!(
            tokens
                .issue(&browser_only, &SessionId::new("s2"), false)
                .is_err()
        );

        // Forgetting who an owner signs in as ends their tokens and no one
        // else's.
        let other = OwnerId::new("owner-other");
        tokens.connected(&other, "other-subject", true, &["lab:read".into()]);
        let claims_of = |endpoint: McpEndpoint| {
            auth.signing_keys
                .validate_access_token_with_issuer(
                    endpoint.bearer.expose(),
                    audience.trim_end_matches('/'),
                    &issuer,
                )
                .unwrap()
        };
        let mine = claims_of(tokens.issue(&owner, &session, false).unwrap());
        let theirs = claims_of(tokens.issue(&other, &SessionId::new("s3"), false).unwrap());
        tokens.forget_subject("current-subject");
        assert!(!tokens.admits(&mine));
        assert!(tokens.issue(&owner, &session, false).is_err());
        assert!(tokens.admits(&theirs));
    }

    #[test]
    fn agents_keep_the_execute_right_admin_implies() {
        for (given, kept) in [
            (&["lab:read", "lab:admin"][..], &["lab", "lab:read"][..]),
            (&["lab:admin"], &["lab"]),
            (&["lab", "lab:admin"], &["lab"]),
            (&["lab:read"], &["lab:read"]),
        ] {
            let given: Vec<String> = given.iter().map(ToString::to_string).collect();
            assert_eq!(agent_scopes(&given), kept, "{given:?}");
        }
    }
}
