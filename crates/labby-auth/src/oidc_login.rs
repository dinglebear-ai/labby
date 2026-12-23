//! Sign-in through any OpenID Connect issuer as a public client: PKCE and a
//! nonce, no client secret.
//!
//! Unlike Authelia, the login is not the operator's own service, so the gateway
//! does not depend on it to start: discovery waits for the first sign-in.

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Url;
use tokio::sync::Mutex;

use crate::authelia::{AutheliaProvider, PUBLIC_CLIENT};
use crate::config::{AutheliaConfig, OidcConfig};
use crate::error::AuthError;
use crate::google::AuthorizeUrlRequest;
use crate::oauth_provider::ProviderExchange;

/// Discovery pins the addresses the issuer resolved to, so it is repeated to
/// follow the login when it moves.
const DISCOVERY_TTL: Duration = Duration::from_hours(1);
/// People who arrive while the login is down share one failed attempt instead of
/// each waiting for their own.
const DISCOVERY_RETRY: Duration = Duration::from_secs(5);
/// The same while the last good answer is still in use, so that asking again
/// rarely keeps anybody waiting.
const KEPT_DISCOVERY_RETRY: Duration = Duration::from_mins(1);

#[derive(Clone)]
pub struct OidcProvider {
    config: OidcConfig,
    pub(crate) redirect_uri: Url,
    issuer: String,
    discovery: Arc<Mutex<Option<Discovery>>>,
}

struct Discovery {
    /// When to ask the login again.
    until: Instant,
    result: Result<Arc<AutheliaProvider>, AuthError>,
}

/// What to go by after asking again, and for how long. A login that does not
/// answer, or answers with an error or something that is no discovery document,
/// has not changed. One whose document no longer qualifies has.
fn keep_known<T>(
    known: Option<T>,
    answer: Result<T, AuthError>,
) -> (Result<T, AuthError>, Duration) {
    match (answer, known) {
        (Ok(found), _) => (Ok(found), DISCOVERY_TTL),
        (Err(AuthError::Network(_) | AuthError::Decode(_)), Some(known)) => {
            (Ok(known), KEPT_DISCOVERY_RETRY)
        }
        (Err(error), _) => (Err(error), DISCOVERY_RETRY),
    }
}

fn unusable() -> AuthError {
    AuthError::Network("the sign-in service cannot be used right now; try again later".into())
}

impl std::fmt::Debug for OidcProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcProvider")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl OidcProvider {
    pub(crate) fn new(config: OidcConfig, redirect_uri: Url) -> Self {
        let issuer = config.issuer_url.as_str().trim_end_matches('/').to_string();
        Self {
            config,
            redirect_uri,
            issuer,
            discovery: Arc::new(Mutex::new(None)),
        }
    }

    /// Explicit operator probe, by the path production sign-ins use.
    pub async fn live_probe(config: OidcConfig, redirect_uri: Url) -> Result<(), AuthError> {
        Self::new(config, redirect_uri).login().await?.probe().await
    }

    pub(crate) fn client_id(&self) -> &str {
        &self.config.client_id
    }

    pub(crate) fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The login as it describes itself. One caller asks; the others wait for
    /// that answer.
    async fn login(&self) -> Result<Arc<AutheliaProvider>, AuthError> {
        let mut discovery = self.discovery.lock().await;
        if let Some(known) = discovery
            .as_ref()
            .filter(|known| Instant::now() < known.until)
        {
            return known.result.clone();
        }
        let result = AutheliaProvider::discover_as(
            &PUBLIC_CLIENT,
            AutheliaConfig {
                issuer_url: self.config.issuer_url.clone(),
                client_id: self.config.client_id.clone(),
                client_secret: String::new(),
                trusted_private_origin: None,
                ca_certificate_path: None,
            },
            self.redirect_uri.clone(),
        )
        .await
        .map(Arc::new);
        if let Err(error) = &result {
            tracing::warn!(
                issuer = %self.config.issuer_url.origin().ascii_serialization(),
                %error,
                "the sign-in service could not be reached or is not usable; new sign-ins may fail until it is"
            );
        }
        let known = discovery.take().and_then(|known| known.result.ok());
        let (result, ttl) = keep_known(known, result);
        *discovery = Some(Discovery {
            until: Instant::now() + ttl,
            result: result.clone(),
        });
        result
    }

    /// `login` for people who are signing in. Anyone can ask, so why it failed
    /// is only in the log.
    async fn usable_login(&self) -> Result<Arc<AutheliaProvider>, AuthError> {
        self.login().await.map_err(|_| unusable())
    }

    pub(crate) async fn authorize_url(
        &self,
        request: &AuthorizeUrlRequest,
    ) -> Result<Url, AuthError> {
        self.usable_login().await?.authorize_url(request)
    }

    pub(crate) async fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        expected_nonce: &str,
    ) -> Result<ProviderExchange, AuthError> {
        self.usable_login()
            .await?
            .exchange_code(code, code_verifier, expected_nonce)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "the sign-in service did not complete a sign-in");
                match error {
                    // About this sign-in, not about the login.
                    AuthError::AuthFailed(_)
                    | AuthError::InvalidGrant(_)
                    | AuthError::OauthNeedsReauth(_)
                    | AuthError::RateLimited { .. } => error,
                    _ => unusable(),
                }
            })
    }

    /// As if the last discovery were too old to go by.
    #[cfg(test)]
    pub(crate) async fn forget_discovery_age(&self) {
        if let Some(known) = self.discovery.lock().await.as_mut() {
            known.until = Instant::now();
        }
    }

    /// A provider whose discovery already answered, for tests.
    #[cfg(test)]
    pub(crate) fn discovered(login: AutheliaProvider) -> Self {
        let mut provider = Self::new(
            OidcConfig {
                issuer_url: Url::parse(login.issuer()).unwrap(),
                client_id: login.client_id.clone(),
            },
            login.redirect_uri.clone(),
        );
        provider.discovery = Arc::new(Mutex::new(Some(Discovery {
            until: Instant::now() + DISCOVERY_TTL,
            result: Ok(Arc::new(login)),
        })));
        provider
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_document_that_no_longer_qualifies_replaces_the_last_good_one() {
        let kept = |error| keep_known(Some(1), Err(error)).0;
        assert_eq!(kept(AuthError::Network("down".into())).unwrap(), 1);
        assert_eq!(kept(AuthError::Decode("a web page".into())).unwrap(), 1);
        kept(AuthError::Validation("no PKCE".into())).unwrap_err();
        assert_eq!(keep_known(Some(1), Ok(2)).0.unwrap(), 2);
        let (first, ttl) = keep_known::<()>(None, Err(AuthError::Network("down".into())));
        first.unwrap_err();
        assert_eq!(ttl, DISCOVERY_RETRY);
    }
}
