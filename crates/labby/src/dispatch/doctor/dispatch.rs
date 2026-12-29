//! Action router for the doctor dispatch service.

use std::sync::Arc;

use serde_json::Value;

use crate::dispatch::clients::ServiceClients;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, to_json};

use super::access;
use super::catalog::ACTIONS;
use super::gateway;
use super::params::{parse_proxy_check, parse_relay_check};
use super::preflight;
use super::proxy;
use super::service;
use super::system;
use super::types::Report;

pub enum AuthConfigSource {
    Resolve,
    Authoritative(Option<Arc<labby_auth::config::AuthConfig>>),
}

/// Standard MCP-path dispatch: builds `ServiceClients` from env on demand.
pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    dispatch_with_surface(action, params, "mcp").await
}

pub async fn dispatch_with_surface(
    action: &str,
    params: Value,
    surface: &'static str,
) -> Result<Value, ToolError> {
    match action {
        "help" => return Ok(help_payload("doctor", ACTIONS)),
        "schema" => {
            let a = crate::dispatch::helpers::require_str(&params, "action")?;
            return action_schema(ACTIONS, a);
        }
        "capabilities.status" => {
            return to_json(Report {
                findings: system::run_capability_checks(),
            });
        }
        "system.checks" => {
            let findings = system::run_system_checks().await;
            return to_json(Report { findings });
        }
        "auth.check" => {
            let live = optional_bool(&params, "live")?;
            let (resolved, config_error) = resolve_auth_config();
            let mut findings = auth_findings(resolved.as_ref()).await?;
            if let Some(error) = config_error.as_deref() {
                findings.push(super::auth_config_error_finding(error));
            }
            if live {
                findings.push(super::provider::live_probe(resolved.as_ref()).await);
            }
            return to_json(Report { findings });
        }
        "access.check" => {
            return to_json(access::check_access_store().await);
        }
        "gateway.upstreams" => {
            return to_json(gateway::check_gateway_upstreams().await);
        }
        "proxy.check" => {
            let p = parse_proxy_check(&params)?;
            return to_json(proxy::check_proxy(p).await?);
        }
        "proxy.preflight" => {
            return to_json(preflight::check_proxy_preflight(surface).await);
        }
        // "oauth.relay.check" intentionally has no early-return arm here:
        // it falls through to `dispatch_with_clients_and_relay` below (which
        // already handles it, passing the same `current_public_relay_manager()`
        // value an early return here would have used) so the action gets
        // the same "dispatch start"/"dispatch ok"/"dispatch warn" structured
        // logging every other action gets, instead of silently bypassing it.
        a if !ACTIONS.iter().any(|s| s.name == a) => {
            return Err(ToolError::UnknownAction {
                message: format!("unknown action `{action}` for service `doctor`"),
                valid: ACTIONS.iter().map(|s| s.name.to_string()).collect(),
                hint: None,
            });
        }
        _ => {}
    }
    // Actions below require ServiceClients — build from env.
    let clients = Arc::new(ServiceClients::from_env());
    dispatch_with_clients_and_relay(
        &clients,
        crate::oauth::public_relay::current_public_relay_manager(),
        action,
        params,
        surface,
    )
    .await
}

/// API-path dispatch: uses pre-built `ServiceClients` from `AppState`.
pub async fn dispatch_with_clients(
    clients: &Arc<ServiceClients>,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    dispatch_with_clients_relay_and_auth(
        clients,
        None,
        AuthConfigSource::Resolve,
        action,
        params,
        "api",
    )
    .await
}

pub async fn dispatch_with_clients_and_relay(
    clients: &Arc<ServiceClients>,
    public_relay: Option<Arc<crate::oauth::public_relay::PublicRelayRegistryManager>>,
    action: &str,
    params: Value,
    surface: &'static str,
) -> Result<Value, ToolError> {
    dispatch_with_clients_relay_and_auth(
        clients,
        public_relay,
        AuthConfigSource::Resolve,
        action,
        params,
        surface,
    )
    .await
}

pub async fn dispatch_with_clients_relay_and_auth(
    clients: &Arc<ServiceClients>,
    public_relay: Option<Arc<crate::oauth::public_relay::PublicRelayRegistryManager>>,
    auth: AuthConfigSource,
    action: &str,
    params: Value,
    surface: &'static str,
) -> Result<Value, ToolError> {
    let start = std::time::Instant::now();
    tracing::debug!(
        surface = "dispatch",
        service = "doctor",
        action,
        "dispatch start"
    );

    let result = match action {
        "help" => Ok(help_payload("doctor", ACTIONS)),
        "schema" => {
            let a = crate::dispatch::helpers::require_str(&params, "action")?;
            action_schema(ACTIONS, a)
        }
        "capabilities.status" => to_json(Report {
            findings: system::run_capability_checks(),
        }),
        "system.checks" => to_json(Report {
            findings: system::run_system_checks().await,
        }),
        "auth.check" => {
            let live = optional_bool(&params, "live")?;
            let (resolved, config_error) = match auth {
                AuthConfigSource::Authoritative(config) => (config, None),
                AuthConfigSource::Resolve => {
                    let (config, error) = resolve_auth_config();
                    (config.map(Arc::new), error)
                }
            };
            let mut findings = auth_findings(resolved.as_deref()).await?;
            if let Some(error) = config_error.as_deref() {
                findings.push(super::auth_config_error_finding(error));
            }
            if live {
                findings.push(super::provider::live_probe(resolved.as_deref()).await);
            }
            to_json(Report { findings })
        }
        "access.check" => to_json(access::check_access_store().await),
        "gateway.upstreams" => to_json(gateway::check_gateway_upstreams().await),
        "proxy.check" => {
            let p = parse_proxy_check(&params)?;
            to_json(proxy::check_proxy(p).await?)
        }
        "proxy.preflight" => to_json(preflight::check_proxy_preflight(surface).await),
        "oauth.relay.check" => {
            let p = parse_relay_check(&params)?;
            to_json(super::relay::check_public_relay(public_relay.clone(), p.probe_targets).await)
        }
        "audit.full" => {
            // Non-streaming path: collect all findings and return at once.
            // Streaming is handled by `api/services/doctor.rs` SSE endpoint.
            // gateway.upstreams is included so the full audit surfaces pool state.
            let (tx, mut rx) = tokio::sync::mpsc::channel(64);
            let clients = clients.clone();
            let public_relay = public_relay.clone();
            let (resolved_auth, config_error) = match auth {
                AuthConfigSource::Authoritative(config) => (config, None),
                AuthConfigSource::Resolve => {
                    let (config, error) = resolve_auth_config();
                    (config.map(Arc::new), error)
                }
            };
            crate::update_drain::owned_worker::withdraw_for_actual_unowned_work();
            tokio::spawn(async move {
                service::stream_audit_full_with_relay_and_auth(
                    clients,
                    public_relay,
                    resolved_auth.as_deref().cloned(),
                    tx,
                )
                .await;
            });
            let mut findings = Vec::new();
            while let Some(f) = rx.recv().await {
                findings.push(f);
            }
            if let Some(error) = config_error.as_deref() {
                findings.push(super::auth_config_error_finding(error));
            }
            to_json(Report { findings })
        }
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `{unknown}` for service `doctor`"),
            valid: ACTIONS.iter().map(|s| s.name.to_string()).collect(),
            hint: None,
        }),
    };

    let elapsed_ms = start.elapsed().as_millis();
    match &result {
        Ok(_) => tracing::info!(
            surface = "dispatch",
            service = "doctor",
            action,
            elapsed_ms,
            "dispatch ok"
        ),
        Err(e) if e.is_internal() => tracing::error!(
            surface = "dispatch",
            service = "doctor",
            action,
            elapsed_ms,
            kind = e.kind(),
            "dispatch error"
        ),
        Err(e) => tracing::warn!(
            surface = "dispatch",
            service = "doctor",
            action,
            elapsed_ms,
            kind = e.kind(),
            "dispatch warn"
        ),
    }
    result
}

fn optional_bool(params: &Value, name: &str) -> Result<bool, ToolError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(ToolError::InvalidParam {
            message: format!("`{name}` must be a boolean"),
            param: name.to_string(),
        }),
    }
}

fn resolve_auth_config() -> (Option<labby_auth::config::AuthConfig>, Option<String>) {
    match crate::config::toml_candidates()
        .and_then(|candidates| crate::config::load_toml(&candidates))
        .and_then(|config| crate::config::resolve_auth_for_config(&config))
    {
        Ok(config) => (Some(config), None),
        // `{error:#}` keeps the typed cause the outer context names.
        Err(error) => (None, Some(format!("{error:#}"))),
    }
}

async fn auth_findings(
    config: Option<&labby_auth::config::AuthConfig>,
) -> Result<Vec<super::Finding>, ToolError> {
    let config = config.cloned();
    tokio::task::spawn_blocking(move || system::run_auth_checks_with_config(config.as_ref()))
        .await
        .map_err(|e| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("auth.check task panicked: {e}"),
        })
}
