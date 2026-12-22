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

#[derive(Clone)]
pub struct OidcProvider {
    config: OidcConfig,
    redirect_uri: Url,
    issuer: String,
    discovery: Arc<Mutex<Option<Discovery>>>,
}

struct Discovery {
    at: Instant,
    result: Result<Arc<AutheliaProvider>, AuthError>,
}

impl Discovery {
    fn is_current(&self) -> bool {
        self.at.elapsed()
            < match self.result {
                Ok(_) => DISCOVERY_TTL,
                Err(_) => DISCOVERY_RETRY,
            }
    }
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
        if let Some(known) = discovery.as_ref().filter(|known| known.is_current()) {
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
                "the sign-in service could not be reached or is not usable; new sign-ins fail until it is"
            );
        }
        *discovery = Some(Discovery {
            at: Instant::now(),
            result: result.clone(),
        });
        result
    }

    pub(crate) async fn authorize_url(
        &self,
        request: &AuthorizeUrlRequest,
    ) -> Result<Url, AuthError> {
        self.login().await?.authorize_url(request)
    }

    pub(crate) async fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        expected_nonce: &str,
    ) -> Result<ProviderExchange, AuthError> {
        self.login()
            .await?
            .exchange_code(code, code_verifier, expected_nonce)
            .await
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
            at: Instant::now(),
            result: Ok(Arc::new(login)),
        })));
        provider
    }
}
