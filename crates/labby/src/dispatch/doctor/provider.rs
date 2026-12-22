//! Provider-aware Doctor checks shared by CLI, MCP, and HTTP.

use labby_auth::oauth_provider::InboundProvider;

use super::{Finding, Severity};

pub async fn live_probe(config: Option<&labby_auth::config::AuthConfig>) -> Finding {
    let Some(config) = config else {
        return Finding {
            service: "auth".into(),
            check: "auth:live-provider-probe".into(),
            severity: Severity::Fail,
            message: "kind=config_error; resolve auth configuration before probing; verify provider-specific environment variables".into(),
        };
    };
    let provider = match config.selected_inbound_provider() {
        Ok(provider @ (InboundProvider::Authelia(_) | InboundProvider::Oidc(_))) => provider,
        _ => {
            return Finding {
                service: "auth".into(),
                check: "auth:live-provider-probe".into(),
                severity: Severity::Warn,
                message: "kind=unsupported_provider; live discovery/JWKS probing is currently available for Authelia and OIDC".into(),
            };
        }
    };
    let Some(public_url) = config.public_url.as_ref() else {
        return Finding {
            service: "auth".into(),
            check: "auth:live-provider-probe".into(),
            severity: Severity::Fail,
            message: "kind=config_error; LABBY_PUBLIC_URL is required for the live provider probe"
                .into(),
        };
    };
    let Ok(redirect) =
        public_url.join(labby_auth::config::AUTHELIA_CALLBACK_PATH.trim_start_matches('/'))
    else {
        return Finding {
            service: "auth".into(),
            check: "auth:live-provider-probe".into(),
            severity: Severity::Fail,
            message: "kind=config_error; public URL cannot form the provider callback".into(),
        };
    };

    let kind = provider.kind();
    let probe = async {
        match provider {
            InboundProvider::Authelia(login) => {
                labby_auth::authelia::AutheliaProvider::live_probe(login, redirect).await
            }
            InboundProvider::Oidc(login) => {
                labby_auth::oidc_login::OidcProvider::live_probe(login, redirect).await
            }
            InboundProvider::Google(_) | InboundProvider::Linear(_) => Ok(()),
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(35), probe).await
    {
        Ok(Ok(())) => Finding {
            service: "auth".into(),
            check: "auth:live-provider-probe".into(),
            severity: Severity::Ok,
            message: format!("{} discovery and JWKS probe passed", kind.as_str()),
        },
        Ok(Err(error)) => {
            tracing::warn!(
                surface = "doctor",
                phase = "auth.live_probe",
                provider = kind.as_str(),
                kind = error.kind(),
                error = %error,
                "provider discovery/JWKS probe failed"
            );
            Finding {
                service: "auth".into(),
                check: "auth:live-provider-probe".into(),
                severity: Severity::Fail,
                message: format!(
                    "kind={}; provider discovery/JWKS probe failed; verify issuer reachability and the configured trust policy",
                    error.kind()
                ),
            }
        }
        Err(_) => Finding {
            service: "auth".into(),
            check: "auth:live-provider-probe".into(),
            severity: Severity::Fail,
            message: "kind=network_error; provider discovery/JWKS probe exceeded 35 seconds; verify issuer reachability".into(),
        },
    }
}
