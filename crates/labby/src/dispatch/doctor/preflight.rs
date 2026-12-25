//! Read-only preflight for persisted ephemeral stdio-proxy preferences.

use std::ffi::OsStr;
#[cfg(feature = "gateway")]
use std::path::PathBuf;

use crate::proxy::config::{ProxyAuthMode, ProxyExposure, ProxyPreferences};
#[cfg(feature = "gateway")]
use crate::proxy::tailscale::{ServeStatus, TailscaleStatus};

use super::types::{Finding, Report, Severity};

fn finding(check: &str, severity: Severity, message: impl Into<String>) -> Finding {
    Finding {
        service: "proxy".to_string(),
        check: check.to_string(),
        severity,
        message: message.into(),
    }
}

#[cfg(feature = "gateway")]
fn dependency_failure(check: &str, dependency: &str) -> Finding {
    finding(
        check,
        Severity::Fail,
        format!("check unavailable because {dependency} failed"),
    )
}

#[cfg(not(feature = "gateway"))]
fn gateway_feature_unavailable(check: &str) -> Finding {
    finding(
        check,
        Severity::Fail,
        "gateway feature is not compiled into this labby build",
    )
}

pub async fn check_proxy_preflight(surface: &'static str) -> Report {
    let config = match crate::config::load() {
        Ok(config) => config,
        Err(error) => {
            return Report {
                findings: vec![finding(
                    "proxy:config",
                    Severity::Fail,
                    format!("persisted proxy configuration is invalid: {error:#}"),
                )],
            };
        }
    };
    let preferences = &config.proxy;
    let mut findings = vec![config_finding(preferences)];
    #[cfg(not(feature = "gateway"))]
    findings.push(gateway_feature_unavailable("proxy:gateway-feature"));
    findings.extend(launcher_findings());
    findings.extend(auth_findings(&config, preferences, surface).await);
    if matches!(preferences.exposure, ProxyExposure::Local) {
        findings.push(finding(
            "proxy:tailscale-skipped",
            Severity::Ok,
            "local exposure does not require Tailscale",
        ));
    } else {
        #[cfg(feature = "gateway")]
        findings.extend(tailscale_findings(preferences.exposure).await);
        #[cfg(not(feature = "gateway"))]
        findings.push(gateway_feature_unavailable("proxy:tailscale-version"));
    }
    Report { findings }
}

fn config_finding(preferences: &ProxyPreferences) -> Finding {
    match preferences.validate() {
        Ok(()) => finding(
            "proxy:config",
            Severity::Ok,
            format!(
                "persisted proxy path and port selection are valid ({}, {}..={})",
                preferences.path, preferences.port_range_start, preferences.port_range_end
            ),
        ),
        Err(error) => finding(
            "proxy:config",
            Severity::Fail,
            format!("persisted proxy configuration is invalid: {error}"),
        ),
    }
}

fn launcher_findings() -> Vec<Finding> {
    let path = std::env::var_os("PATH");
    [
        ("proxy:launcher-node", "node"),
        ("proxy:launcher-python3", "python3"),
    ]
    .into_iter()
    .map(|(check, launcher)| {
        let available =
            crate::proxy::command::executable_on_path(OsStr::new(launcher), path.as_deref())
                .is_some();
        finding(
            check,
            if available {
                Severity::Ok
            } else {
                Severity::Fail
            },
            if available {
                format!("`{launcher}` launcher is available")
            } else {
                format!("`{launcher}` launcher is not available on PATH")
            },
        )
    })
    .collect()
}

async fn auth_findings(
    _config: &crate::config::LabConfig,
    preferences: &ProxyPreferences,
    surface: &'static str,
) -> Vec<Finding> {
    match preferences.auth {
        ProxyAuthMode::None => vec![finding(
            "proxy:auth-none",
            Severity::Warn,
            "proxy authentication is disabled",
        )],
        ProxyAuthMode::Bearer => {
            let present = std::env::var_os(&preferences.bearer_token_env)
                .is_some_and(|value| !value.is_empty());
            vec![finding(
                "proxy:bearer-secret",
                if present {
                    Severity::Ok
                } else {
                    Severity::Fail
                },
                if present {
                    format!(
                        "bearer secret is present in `{}`",
                        preferences.bearer_token_env
                    )
                } else {
                    format!(
                        "bearer secret is missing from `{}`",
                        preferences.bearer_token_env
                    )
                },
            )]
        }
        ProxyAuthMode::Tailnet => vec![finding(
            "proxy:auth-tailnet",
            Severity::Ok,
            "tailnet identity authentication is selected",
        )],
        ProxyAuthMode::Oauth => {
            #[cfg(feature = "gateway")]
            {
                if preferences.exposure == ProxyExposure::Funnel {
                    funnel_oauth_findings(_config, preferences).await
                } else {
                    oauth_findings(_config, surface).await
                }
            }
            #[cfg(not(feature = "gateway"))]
            {
                vec![gateway_feature_unavailable("proxy:oauth-daemon")]
            }
        }
    }
}

#[cfg(feature = "gateway")]
async fn funnel_oauth_findings(
    config: &crate::config::LabConfig,
    preferences: &ProxyPreferences,
) -> Vec<Finding> {
    let mut options = crate::proxy::tailscale::TailscaleServeOptions::for_proxy(
        std::net::SocketAddr::from(([127, 0, 0, 1], 1)),
        preferences.path.clone(),
        preferences.port,
        preferences.port_range_start,
        preferences.port_range_end,
    );
    options.exposure = preferences.exposure;
    options.auth = preferences.auth;
    if let Some(executable) = std::env::var_os("LABBY_TAILSCALE_BIN") {
        options.executable = executable.into();
    }
    let result = async {
        let plan = crate::proxy::tailscale::TailscaleServePlan::prepare(options).await?;
        preferences.validate()?;
        let auth = crate::proxy::oauth::resolve_self_hosted_auth_config(config, plan.public_url())?;
        validate_funnel_state_paths(&auth)?;
        anyhow::Ok(())
    }
    .await;
    vec![match result {
        Ok(()) => finding(
            "proxy:oauth-self-hosted",
            Severity::Ok,
            "Funnel OAuth credentials, admission policy, persistent state paths, and planned issuer are configured; no live Labby daemon is required",
        ),
        Err(error) => finding(
            "proxy:oauth-self-hosted",
            Severity::Fail,
            format!("self-hosted Funnel OAuth preflight failed: {error:#}"),
        ),
    }]
}

#[cfg(feature = "gateway")]
fn validate_funnel_state_paths(auth: &labby_auth::config::AuthConfig) -> anyhow::Result<()> {
    for path in [&auth.sqlite_path, &auth.key_path] {
        anyhow::ensure!(path.is_absolute(), "OAuth state paths must be absolute");
        match std::fs::metadata(path) {
            Ok(metadata) => anyhow::ensure!(metadata.is_file(), "OAuth state path is not a file"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::ensure!(
        auth.sqlite_path != auth.key_path,
        "OAuth database and signing key require separate paths"
    );
    Ok(())
}

#[cfg(feature = "gateway")]
async fn oauth_findings(config: &crate::config::LabConfig, surface: &'static str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let issuer = match crate::config::resolve_auth_for_config(config) {
        Ok(auth) if matches!(auth.mode, labby_auth::config::AuthMode::OAuth) => auth.public_url,
        Ok(_) => None,
        Err(error) => {
            findings.push(finding(
                "proxy:oauth-stable-issuer",
                Severity::Fail,
                format!("OAuth configuration is invalid: {error}"),
            ));
            None
        }
    };
    let issuer = match issuer {
        Some(issuer) => {
            findings.push(finding(
                "proxy:oauth-stable-issuer",
                Severity::Ok,
                format!("stable OAuth issuer is configured at {issuer}"),
            ));
            Some(issuer)
        }
        None => {
            if !findings
                .iter()
                .any(|item| item.check == "proxy:oauth-stable-issuer")
            {
                findings.push(finding(
                    "proxy:oauth-stable-issuer",
                    Severity::Fail,
                    "proxy OAuth requires auth mode oauth and a stable public issuer",
                ));
            }
            None
        }
    };

    let gateway = match crate::live_gateway::detect(config, surface).await {
        Ok(Some(gateway)) => gateway,
        Ok(None) => {
            findings.push(finding(
                "proxy:oauth-daemon",
                Severity::Fail,
                "no live Labby daemon is reachable",
            ));
            for check in [
                "proxy:oauth-lease-create",
                "proxy:oauth-lease-renew",
                "proxy:oauth-lease-release",
                "proxy:oauth-issuer-metadata",
                "proxy:oauth-jwks",
            ] {
                findings.push(dependency_failure(check, "live daemon discovery"));
            }
            return findings;
        }
        Err(error) => {
            findings.push(finding(
                "proxy:oauth-daemon",
                Severity::Fail,
                format!(
                    "configured live Labby daemon failed: {}",
                    crate::oauth::cli_session::failure::in_words(&error.into())
                ),
            ));
            for check in [
                "proxy:oauth-lease-create",
                "proxy:oauth-lease-renew",
                "proxy:oauth-lease-release",
                "proxy:oauth-issuer-metadata",
                "proxy:oauth-jwks",
            ] {
                findings.push(dependency_failure(
                    check,
                    "configured live daemon discovery",
                ));
            }
            return findings;
        }
    };
    findings.push(finding(
        "proxy:oauth-daemon",
        Severity::Ok,
        "live Labby daemon is reachable",
    ));
    findings.extend(oauth_daemon_findings(&gateway, issuer).await);
    findings
}

/// Lease and issuer checks against a daemon that answered.
#[cfg(feature = "gateway")]
async fn oauth_daemon_findings(
    gateway: &crate::live_gateway::LiveGateway,
    issuer: Option<url::Url>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let action_catalog = gateway.action_catalog().await;
    for (check, action) in [
        (
            "proxy:oauth-lease-create",
            "gateway.oauth.resource_lease.create",
        ),
        (
            "proxy:oauth-lease-renew",
            "gateway.oauth.resource_lease.renew",
        ),
        (
            "proxy:oauth-lease-release",
            "gateway.oauth.resource_lease.release",
        ),
    ] {
        match &action_catalog {
            Ok(actions) if actions.contains(action) => findings.push(finding(
                check,
                Severity::Ok,
                format!("live daemon supports `{action}`"),
            )),
            Ok(_) => findings.push(finding(
                check,
                Severity::Fail,
                format!("live daemon does not support `{action}`"),
            )),
            Err(error) => findings.push(finding(
                check,
                Severity::Fail,
                format!(
                    "could not inspect live daemon action catalog: {}",
                    crate::oauth::cli_session::failure::in_words(&error.clone().into())
                ),
            )),
        }
    }

    let Some(issuer) = issuer else {
        findings.push(dependency_failure(
            "proxy:oauth-issuer-metadata",
            "stable issuer configuration",
        ));
        findings.push(dependency_failure(
            "proxy:oauth-jwks",
            "stable issuer configuration",
        ));
        return findings;
    };
    match gateway.verify_oauth_issuer(&issuer).await {
        Ok(_) => {
            findings.push(finding(
                "proxy:oauth-issuer-metadata",
                Severity::Ok,
                "authorization-server metadata exactly matches the stable issuer",
            ));
            findings.push(finding(
                "proxy:oauth-jwks",
                Severity::Ok,
                "issuer JWKS is reachable and valid",
            ));
        }
        Err(error) => {
            let message = error.user_message();
            let jwks_failure = message.contains("JWKS");
            findings.push(finding(
                "proxy:oauth-issuer-metadata",
                if jwks_failure {
                    Severity::Ok
                } else {
                    Severity::Fail
                },
                if jwks_failure {
                    "authorization-server metadata exactly matches the stable issuer".to_string()
                } else {
                    format!("issuer metadata verification failed: {message}")
                },
            ));
            findings.push(finding(
                "proxy:oauth-jwks",
                Severity::Fail,
                if jwks_failure {
                    format!("issuer JWKS verification failed: {message}")
                } else {
                    "check unavailable because issuer metadata verification failed".to_string()
                },
            ));
        }
    }
    findings
}

#[cfg(feature = "gateway")]
async fn tailscale_findings(exposure: ProxyExposure) -> Vec<Finding> {
    let executable = std::env::var_os("LABBY_TAILSCALE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("tailscale"));
    let mut findings = Vec::new();
    match crate::proxy::tailscale::run_checked(&executable, ["version"]).await {
        Ok(version) if !version.trim().is_empty() => findings.push(finding(
            "proxy:tailscale-version",
            Severity::Ok,
            format!("Tailscale CLI version {} is available", version.trim()),
        )),
        Ok(_) => findings.push(finding(
            "proxy:tailscale-version",
            Severity::Fail,
            "Tailscale CLI returned an empty version",
        )),
        Err(error) => {
            findings.push(finding(
                "proxy:tailscale-version",
                Severity::Fail,
                format!("Tailscale CLI is unavailable: {error:#}"),
            ));
            for check in [
                "proxy:tailscale-running",
                "proxy:tailscale-online",
                "proxy:tailscale-dns",
                "proxy:tailscale-https-serve",
            ] {
                findings.push(dependency_failure(check, "Tailscale executable/version"));
            }
            return findings;
        }
    }

    let status = match crate::proxy::tailscale::run_checked(&executable, ["status", "--json"])
        .await
        .and_then(|raw| TailscaleStatus::parse(&raw))
    {
        Ok(status) => status,
        Err(error) => {
            findings.push(finding(
                "proxy:tailscale-running",
                Severity::Fail,
                format!("Tailscale status is unavailable or invalid: {error:#}"),
            ));
            for check in [
                "proxy:tailscale-online",
                "proxy:tailscale-dns",
                "proxy:tailscale-https-serve",
            ] {
                findings.push(dependency_failure(check, "Tailscale status"));
            }
            return findings;
        }
    };
    findings.push(finding(
        "proxy:tailscale-running",
        if status.backend_running() {
            Severity::Ok
        } else {
            Severity::Fail
        },
        if status.backend_running() {
            "Tailscale backend state is Running"
        } else {
            "Tailscale backend state is not Running"
        },
    ));
    findings.push(finding(
        "proxy:tailscale-online",
        if status.online() {
            Severity::Ok
        } else {
            Severity::Fail
        },
        if status.online() {
            "local Tailscale node is online"
        } else {
            "local Tailscale node is offline"
        },
    ));
    findings.push(finding(
        "proxy:tailscale-dns",
        if status.dns_name().is_empty() {
            Severity::Fail
        } else {
            Severity::Ok
        },
        if status.dns_name().is_empty() {
            "local Tailscale node has no DNS name".to_string()
        } else {
            format!("local Tailscale DNS name is {}", status.dns_name())
        },
    ));

    let publication = if exposure == ProxyExposure::Funnel {
        "funnel"
    } else {
        "serve"
    };
    match crate::proxy::tailscale::run_checked(&executable, [publication, "status", "--json"])
        .await
        .and_then(|raw| ServeStatus::parse(&raw))
    {
        Ok(_) => findings.push(finding(
            "proxy:tailscale-https-serve",
            Severity::Ok,
            format!("Tailscale HTTPS {publication} status is readable without mutation"),
        )),
        Err(error) => findings.push(finding(
            "proxy:tailscale-https-serve",
            Severity::Fail,
            format!("Tailscale HTTPS {publication} capability is unavailable: {error:#}"),
        )),
    }
    findings
}

#[cfg(all(test, not(feature = "gateway")))]
mod feature_boundary_tests {
    use super::*;

    #[test]
    fn gateway_feature_fallback_is_a_structured_failure() {
        let finding = gateway_feature_unavailable("proxy:gateway-feature");

        assert_eq!(finding.service, "proxy");
        assert_eq!(finding.check, "proxy:gateway-feature");
        assert!(matches!(finding.severity, Severity::Fail));
        assert_eq!(
            finding.message,
            "gateway feature is not compiled into this labby build"
        );
    }
}

#[cfg(all(test, feature = "gateway"))]
mod funnel_tests {
    use super::*;

    fn auth_at(home: &std::path::Path) -> labby_auth::config::AuthConfig {
        labby_auth::config::AuthConfigBuilder::new()
            .env_prefix("LABBY")
            .build_from_sources([
                ("LABBY_AUTH_MODE".to_string(), "oauth".to_string()),
                (
                    "LABBY_PUBLIC_URL".to_string(),
                    "https://host.tailnet.ts.net:8443/".to_string(),
                ),
                (
                    "LABBY_GOOGLE_CLIENT_ID".to_string(),
                    "test-client".to_string(),
                ),
                (
                    "LABBY_GOOGLE_CLIENT_SECRET".to_string(),
                    "test-secret".to_string(),
                ),
                (
                    "LABBY_AUTH_ADMIN_EMAIL".to_string(),
                    "owner@example.com".to_string(),
                ),
                ("LABBY_TOKEN_ENCRYPTION_KEY".to_string(), "11".repeat(32)),
                (
                    "LABBY_AUTH_SQLITE_PATH".to_string(),
                    home.join("auth.db").display().to_string(),
                ),
                (
                    "LABBY_AUTH_KEY_PATH".to_string(),
                    home.join("auth-jwt.pem").display().to_string(),
                ),
            ])
            .unwrap()
    }

    #[test]
    fn funnel_state_checks_do_not_open_state_or_daemon() {
        let home = tempfile::tempdir().unwrap();
        validate_funnel_state_paths(&auth_at(home.path())).unwrap();
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn funnel_state_rejects_directory_and_shared_database_key_path() {
        let home = tempfile::tempdir().unwrap();
        let mut auth = auth_at(home.path());
        auth.sqlite_path = home.path().to_path_buf();
        assert!(validate_funnel_state_paths(&auth).is_err());
        let mut auth = auth_at(home.path());
        auth.key_path = auth.sqlite_path.clone();
        assert!(validate_funnel_state_paths(&auth).is_err());
    }
}

#[cfg(all(test, feature = "gateway"))]
mod oauth_daemon_tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn messages(server: &MockServer) -> std::collections::BTreeMap<String, String> {
        let gateway = crate::live_gateway::tests::test_gateway(server.uri(), None);
        let issuer = url::Url::parse(&server.uri()).unwrap();
        oauth_daemon_findings(&gateway, Some(issuer))
            .await
            .into_iter()
            .map(|finding| (finding.check, finding.message))
            .collect()
    }

    #[tokio::test]
    async fn daemon_failures_are_reported_in_plain_words() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/gateway/actions"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let found = messages(&server).await;
        for check in ["create", "renew", "release"] {
            let message = &found[&format!("proxy:oauth-lease-{check}")];
            assert!(
                message.starts_with(&format!(
                    "could not inspect live daemon action catalog: \
                     Could not use the Labby at {}: ",
                    server.uri()
                )),
                "{message}"
            );
            assert!(
                message.ends_with("Then run this again."),
                "keeps the next step: {message}"
            );
        }
        assert_eq!(
            found["proxy:oauth-issuer-metadata"],
            "issuer metadata verification failed: \
             OAuth authorization-server metadata returned HTTP 404 Not Found"
        );
        assert_eq!(
            found["proxy:oauth-jwks"],
            "check unavailable because issuer metadata verification failed"
        );
    }

    #[tokio::test]
    async fn jwks_failure_is_reported_in_plain_words() {
        let server = MockServer::start().await;
        Mock::given(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": server.uri(),
                "jwks_uri": format!("{}/jwks", server.uri()),
            })))
            .mount(&server)
            .await;
        let found = messages(&server).await;
        assert_eq!(
            found["proxy:oauth-issuer-metadata"],
            "authorization-server metadata exactly matches the stable issuer"
        );
        assert_eq!(
            found["proxy:oauth-jwks"],
            "issuer JWKS verification failed: OAuth JWKS returned HTTP 404 Not Found"
        );
    }
}
