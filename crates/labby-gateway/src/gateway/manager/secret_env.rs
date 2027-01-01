//! Staging of write-only secret values: stdio environment and HTTP headers.
//!
//! `gateway.add` and `gateway.update` accept `secret_env_values` (child
//! variable name to value) and `secret_header_values` (header name to value).
//! The values go to the credential file through the config transaction; the
//! upstream keeps only the names, in `secret_env` and `headers_env`.

use std::collections::{BTreeMap, BTreeSet};

use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig, UpstreamOauthRegistration};

use crate::gateway::config::{
    default_secret_env_credential_name, default_secret_header_credential_name,
};
use crate::security::stdio_secret_env::{
    MAX_SECRET_ENV_ENTRIES, MAX_SECRET_ENV_VALUE_BYTES, validate_secret_env_name,
    validate_secret_env_value,
};

/// The write-only values of one `gateway.add` or `gateway.update`.
#[derive(Default)]
pub(crate) struct SecretValues {
    /// Stdio child environment, by variable name.
    pub env: BTreeMap<String, String>,
    /// HTTP headers other than `Authorization`, by header name.
    pub headers: BTreeMap<String, String>,
}

impl SecretValues {
    pub(super) fn is_empty(&self) -> bool {
        self.env.is_empty() && self.headers.is_empty()
    }
}

/// One credential-file write: `(credential variable, value)`.
pub(super) type CredentialWrite = (String, String);

/// Credential-file writes committed with one config transaction.
#[derive(Default)]
pub(super) struct CredentialWrites {
    /// Bearer token value, normalized to an `Authorization` header on write.
    pub bearer: Option<CredentialWrite>,
    /// Secret stdio env and header values, written verbatim.
    pub raw: Vec<CredentialWrite>,
}

impl CredentialWrites {
    pub(super) fn is_empty(&self) -> bool {
        self.bearer.is_none() && self.raw.is_empty()
    }
}

/// The variable of the OAuth client secret of `upstream`.
fn client_secret(upstream: &UpstreamConfig) -> Option<&String> {
    match &upstream.oauth.as_ref()?.registration {
        UpstreamOauthRegistration::Preregistered {
            client_secret_env, ..
        } => client_secret_env.as_ref(),
        _ => None,
    }
}

/// The credential variables that upstreams other than `name` read.
pub(super) fn credentials_of_others(cfg: &GatewayConfig, name: &str) -> BTreeSet<String> {
    cfg.upstream
        .iter()
        .filter(|upstream| upstream.name != name)
        .flat_map(|upstream| {
            let names = upstream.bearer_token_env.iter();
            names
                .chain(upstream.secret_env.values())
                .chain(upstream.headers_env.values())
                .chain(client_secret(upstream))
        })
        .cloned()
        .collect()
}

/// The first name that is not `taken`: `name_with("")`, then `name_with("_2")`
/// and so on.
pub(super) fn free_credential_name(
    taken: &BTreeSet<String>,
    name_with: impl Fn(&str) -> String,
) -> String {
    let mut name = name_with("");
    let mut number = 1;
    while taken.contains(&name) {
        number += 1;
        name = name_with(&format!("_{number}"));
    }
    name
}

/// Validate `values` and record them on `spec`; see the two functions below.
pub(super) fn stage_secret_values(
    spec: &mut UpstreamConfig,
    values: SecretValues,
    taken: &BTreeSet<String>,
) -> Result<Vec<CredentialWrite>, ToolError> {
    let mut writes = stage_secret_env_values(spec, values.env, taken)?;
    writes.extend(stage_secret_header_values(spec, values.headers, taken)?);
    Ok(writes)
}

/// Validate header `values` and record them on `spec`.
///
/// A header keeps the credential it already has when that is one this module
/// named and nothing else reads it, neither this upstream nor another (`taken`), so
/// an upstream that is renamed rotates the same key. One that an operator pointed at a variable of their own
/// gets a new name instead, because that variable may be used elsewhere. A plain `headers` entry of the same name
/// is replaced. Errors never include a value.
fn stage_secret_header_values(
    spec: &mut UpstreamConfig,
    values: BTreeMap<String, String>,
    taken: &BTreeSet<String>,
) -> Result<Vec<CredentialWrite>, ToolError> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    let invalid = |message: String| ToolError::InvalidParam {
        message,
        param: "secret_header_values".to_string(),
    };
    if spec.command.is_some() {
        return Err(invalid(
            "secret header values apply only to upstreams with an address".to_string(),
        ));
    }
    if values.len() > MAX_SECRET_ENV_ENTRIES {
        return Err(invalid(format!(
            "at most {MAX_SECRET_ENV_ENTRIES} secret header values may be set at once"
        )));
    }
    let mut writes = Vec::new();
    for (name, value) in values {
        let header = reqwest::header::HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|_| invalid(format!("`{name}` is not a header name")))?;
        if header == reqwest::header::AUTHORIZATION {
            return Err(invalid(
                "use bearer_token_value for the Authorization header".to_string(),
            ));
        }
        let fits = reqwest::header::HeaderValue::from_str(&value).is_ok();
        if !fits || value.trim().is_empty() || value.len() > MAX_SECRET_ENV_VALUE_BYTES {
            return Err(invalid(format!(
                "header `{header}` needs a value of one line, at most {MAX_SECRET_ENV_VALUE_BYTES} bytes"
            )));
        }
        let same = |known: &String| known.trim().eq_ignore_ascii_case(header.as_str());
        spec.headers.retain(|known, _| !same(known));
        let others = spec.headers_env.iter().filter(|(known, _)| !same(known));
        let mut used: BTreeSet<String> = others.map(|(_, credential)| credential.clone()).collect();
        used.extend(taken.iter().cloned());
        used.extend(spec.bearer_token_env.iter().cloned());
        used.extend(client_secret(spec).cloned());
        let known = spec
            .headers_env
            .iter()
            .find(|(known, credential)| {
                same(known) && credential.starts_with("LABBY_GW_") && !used.contains(*credential)
            })
            .map(|(_, credential)| credential.clone());
        let credential = known.unwrap_or_else(|| {
            free_credential_name(&used, |end| {
                let name = default_secret_header_credential_name(&spec.name, header.as_str());
                format!("{name}{end}")
            })
        });
        spec.headers_env.retain(|known, _| !same(known));
        spec.headers_env
            .insert(name.trim().to_string(), credential.clone());
        writes.push((credential, value));
    }
    Ok(writes)
}

/// Validate env `values` and record them on `spec`.
///
/// Each child variable keeps its existing credential name, so a renamed
/// upstream rotates the same key, or gets a derived name on first write that no
/// other upstream uses (`taken`). It also gets one if an older Labby derived the
/// same name for another upstream. A
/// plain `env` entry with the same name is replaced. Errors never include a
/// value.
fn stage_secret_env_values(
    spec: &mut UpstreamConfig,
    values: BTreeMap<String, String>,
    taken: &BTreeSet<String>,
) -> Result<Vec<CredentialWrite>, ToolError> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    let invalid = |message: String| ToolError::InvalidParam {
        message,
        param: "secret_env_values".to_string(),
    };
    if spec.command.is_none() {
        return Err(invalid(
            "secret env values apply only to stdio upstreams; set `command`".to_string(),
        ));
    }
    if values.len() > MAX_SECRET_ENV_ENTRIES {
        return Err(invalid(format!(
            "at most {MAX_SECRET_ENV_ENTRIES} secret env values may be set at once"
        )));
    }
    for (child, value) in &values {
        validate_secret_env_name(child)?;
        validate_secret_env_value(child, value)?;
    }
    Ok(values
        .into_iter()
        .map(|(child, value)| {
            let derived_twice = |credential: &String| {
                taken.contains(credential)
                    && *credential == default_secret_env_credential_name(&spec.name, &child)
            };
            let existing = spec.secret_env.get(&child).cloned();
            let existing = existing.filter(|credential| !derived_twice(credential));
            let credential = existing.unwrap_or_else(|| {
                free_credential_name(taken, |suffix| {
                    let name = format!("{}{suffix}", spec.name);
                    default_secret_env_credential_name(&name, &child)
                })
            });
            spec.env.remove(&child);
            spec.secret_env.insert(child, credential.clone());
            (credential, value)
        })
        .collect())
}
