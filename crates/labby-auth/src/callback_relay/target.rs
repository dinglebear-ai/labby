//! Target resolution and forwarding helpers for the local OAuth relay.

use std::collections::BTreeMap;

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::callback_relay::error::OauthRelayError;
use crate::callback_relay::header_filter::{
    LOCAL_RESPONSE_HEADER_ALLOWLIST, REQUEST_HEADER_ALLOWLIST, filter_headers,
};

/// A named OAuth callback relay target.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OauthMachineConfig {
    /// Full callback target base URL.
    pub target_url: String,
    /// Optional operator-facing description.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional preferred callback port for the browser-local listener.
    #[serde(default)]
    pub default_port: Option<u16>,
}

/// A resolved forwarding target.
#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub machine_id: Option<String>,
    pub target_url: Url,
    pub default_port: Option<u16>,
}

/// Resolve a named machine target from config.
pub fn resolve_machine_target(
    machines: &BTreeMap<String, OauthMachineConfig>,
    machine_id: &str,
) -> Result<ResolvedTarget, OauthRelayError> {
    let config = machines
        .get(machine_id)
        .ok_or_else(|| OauthRelayError::UnknownMachine {
            machine_id: machine_id.to_string(),
            available: machines.keys().cloned().collect::<Vec<_>>().join(", "),
        })?;
    let target_url = parse_target_url(&config.target_url)?;

    Ok(ResolvedTarget {
        machine_id: Some(machine_id.to_string()),
        target_url,
        default_port: config.default_port,
    })
}

/// Resolve an ad hoc forwarding target from a CLI-supplied base URL.
pub fn resolve_explicit_target(
    target_url: &str,
    default_port: Option<u16>,
) -> Result<ResolvedTarget, OauthRelayError> {
    let target_url = parse_target_url(target_url)?;

    Ok(ResolvedTarget {
        machine_id: None,
        target_url,
        default_port,
    })
}

fn parse_target_url(value: &str) -> Result<Url, OauthRelayError> {
    let url = Url::parse(value).map_err(|source| OauthRelayError::InvalidTargetUrl {
        // Never echo a possibly credential-bearing URL into CLI output/logs.
        value: "<redacted>".to_string(),
        source,
    })?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(OauthRelayError::InvalidTargetPolicy {
            detail: "URL userinfo is not allowed",
        });
    }
    Ok(url)
}

/// Construct a forwarding URL by appending the incoming suffix path and query.
pub fn build_forward_url(
    target_base: &Url,
    suffix_path: &str,
    query_items: &[(&str, &str)],
) -> Result<Url, OauthRelayError> {
    let mut url = target_base.clone();
    let suffix_path = suffix_path.trim_matches('/');
    if !suffix_path.is_empty() {
        let mut path = url.path().trim_end_matches('/').to_string();
        if path.is_empty() {
            path.push('/');
        }
        if !path.ends_with('/') {
            path.push('/');
        }
        path.push_str(suffix_path);
        url.set_path(&path);
    }

    let mut merged_query = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    merged_query.extend(
        query_items
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
    );

    {
        let mut serializer = url.query_pairs_mut();
        serializer.clear();
        for (key, value) in merged_query {
            serializer.append_pair(&key, &value);
        }
    }

    Ok(url)
}

/// Filter hop-by-hop headers from an inbound request before forwarding.
pub fn filter_hop_by_hop_request_headers(headers: &HeaderMap) -> HeaderMap {
    filter_headers(headers, REQUEST_HEADER_ALLOWLIST)
}

/// Filter hop-by-hop headers from an upstream response before returning it.
///
/// Uses [`LOCAL_RESPONSE_HEADER_ALLOWLIST`], which (unlike the public
/// relay's allowlist) preserves `Location` because the local relay only
/// forwards to an operator-configured trusted target.
pub fn filter_hop_by_hop_response_headers(headers: &HeaderMap) -> HeaderMap {
    filter_headers(headers, LOCAL_RESPONSE_HEADER_ALLOWLIST)
}

// Not `target/tests.rs`: git ignores every folder named `target`.
#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
