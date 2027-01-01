//! Staging of write-only secret stdio environment values.
//!
//! `gateway.add` and `gateway.update` accept `secret_env_values` (child
//! variable name to value). The values go to the credential file through the
//! config transaction; the upstream keeps only the names in `secret_env`.

use std::collections::{BTreeMap, BTreeSet};

use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig, UpstreamOauthRegistration};

use crate::gateway::config::default_secret_env_credential_name;
use crate::security::stdio_secret_env::{
    MAX_SECRET_ENV_ENTRIES, validate_secret_env_name, validate_secret_env_value,
};

/// One credential-file write: `(credential variable, value)`.
pub(super) type CredentialWrite = (String, String);

/// Credential-file writes committed with one config transaction.
#[derive(Default)]
pub(super) struct CredentialWrites {
    /// Bearer token value, normalized to an `Authorization` header on write.
    pub bearer: Option<CredentialWrite>,
    /// Secret stdio env values, written verbatim.
    pub raw: Vec<CredentialWrite>,
}

impl CredentialWrites {
    pub(super) fn is_empty(&self) -> bool {
        self.bearer.is_none() && self.raw.is_empty()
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
                .chain(
                    upstream
                        .oauth
                        .iter()
                        .filter_map(|oauth| match &oauth.registration {
                            UpstreamOauthRegistration::Preregistered {
                                client_secret_env, ..
                            } => client_secret_env.as_ref(),
                            _ => None,
                        }),
                )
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

/// Validate `values` and record them on `spec`.
///
/// Each child variable keeps its existing credential name, so a renamed
/// upstream rotates the same key, or gets a derived name on first write that no
/// other upstream uses (`taken`). It also gets one if an older Labby derived the
/// same name for another upstream. A
/// plain `env` entry with the same name is replaced. Errors never include a
/// value.
pub(super) fn stage_secret_env_values(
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
