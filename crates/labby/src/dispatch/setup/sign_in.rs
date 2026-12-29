//! `sign_in.providers`: the ways to sign in to this Labby, where each sends
//! the browser back to, and what to change when that is not Labby's own
//! address. Setting names only; no client ID or secret is ever returned.

use std::collections::HashMap;

use labby_auth::config::{AuthConfig, AuthMode, InboundProviderKind};
use schemars::JsonSchema;
use serde::Serialize;
use url::Url;

use crate::config::{AuthFileConfig, LabConfig};

#[cfg(test)]
mod tests;

/// Where one provider stands.
#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SignInState {
    /// People sign in with it.
    InUse,
    /// Everything it needs is set, but Labby does not use it.
    Ready,
    /// Some of what it needs is set.
    Incomplete,
    /// Nothing is set.
    NotSetUp,
}

/// One setting a provider needs, by name.
#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SignInSetting {
    /// Environment variable name.
    pub name: &'static str,
    /// What it is, in plain words.
    pub label: &'static str,
    /// Whether it has a value. The value is never returned.
    pub set: bool,
    /// Whether the provider works without it.
    pub optional: bool,
}

/// A sign-in address that is not on Labby's own address.
#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SignInWarning {
    /// What goes wrong.
    pub message: String,
    /// What to do about it, in order.
    pub steps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SignInProvider {
    /// Value of `LABBY_AUTH_PROVIDER` that selects it.
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub state: SignInState,
    pub settings: Vec<SignInSetting>,
    /// Where the provider sends the browser back to; register this address
    /// with it. `None` while Labby has no public address.
    pub return_address: Option<String>,
    /// The setting `return_address` comes from, when one overrides it.
    pub return_address_setting: Option<&'static str>,
    pub warning: Option<SignInWarning>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SignInProviders {
    /// Whether people can sign in in the browser.
    pub browser_sign_in: bool,
    /// Whether requests may carry the gateway's own token.
    pub token_sign_in: bool,
    /// The address people open Labby at.
    pub public_address: Option<String>,
    /// Why Labby cannot use the sign-in settings as they are.
    pub problem: Option<String>,
    pub providers: Vec<SignInProvider>,
}

struct Needs {
    env: &'static str,
    label: &'static str,
    optional: bool,
    /// The same setting in `[auth]` of config.toml.
    file: fn(&AuthFileConfig) -> bool,
}

const fn needs(
    env: &'static str,
    label: &'static str,
    optional: bool,
    file: fn(&AuthFileConfig) -> bool,
) -> Needs {
    Needs {
        env,
        label,
        optional,
        file,
    }
}

fn filled(value: Option<&String>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

const GOOGLE_CALLBACK_URL: &str = "LABBY_GOOGLE_CALLBACK_URL";
const LINEAR_CLIENT_ID: &str = "LABBY_LINEAR_CLIENT_ID";
const LINEAR_UPSTREAM: &str = "LABBY_LINEAR_MCP_UPSTREAM";

fn described(kind: InboundProviderKind) -> (&'static str, &'static str, Vec<Needs>) {
    match kind {
        InboundProviderKind::Google => (
            "Google",
            "People sign in with their Google account.",
            vec![
                needs("LABBY_GOOGLE_CLIENT_ID", "Client ID", false, |file| {
                    filled(file.google_client_id.as_ref())
                }),
                needs(
                    "LABBY_GOOGLE_CLIENT_SECRET",
                    "Client secret",
                    false,
                    |file| filled(file.google_client_secret.as_ref()),
                ),
                needs(GOOGLE_CALLBACK_URL, "Own return address", true, |_| false),
            ],
        ),
        InboundProviderKind::Authelia => (
            "Authelia",
            "People sign in at your own Authelia.",
            vec![
                needs("LABBY_AUTHELIA_ISSUER_URL", "Address", false, |file| {
                    filled(file.authelia_issuer_url.as_ref())
                }),
                needs("LABBY_AUTHELIA_CLIENT_ID", "Client ID", false, |file| {
                    filled(file.authelia_client_id.as_ref())
                }),
                needs(
                    "LABBY_AUTHELIA_CLIENT_SECRET",
                    "Client secret",
                    false,
                    |file| filled(file.authelia_client_secret.as_ref()),
                ),
            ],
        ),
        InboundProviderKind::Linear => (
            "Linear",
            "Members of one Linear workspace sign in with their Linear account.",
            vec![
                needs("LABBY_LINEAR_WORKSPACE_ID", "Workspace", false, |file| {
                    filled(file.linear_workspace_id.as_ref())
                }),
                needs(LINEAR_CLIENT_ID, "Client ID", false, |file| {
                    filled(file.linear_client_id.as_ref())
                }),
                needs(
                    LINEAR_UPSTREAM,
                    "Linear server to use instead",
                    true,
                    |file| filled(file.linear_mcp_upstream.as_ref()),
                ),
            ],
        ),
        InboundProviderKind::Oidc => (
            "OpenID Connect",
            "People sign in at any login that speaks OpenID Connect.",
            vec![
                needs("LABBY_OIDC_ISSUER_URL", "Address", false, |file| {
                    filled(file.oidc_issuer_url.as_ref())
                }),
                needs("LABBY_OIDC_CLIENT_ID", "Client ID", false, |file| {
                    filled(file.oidc_client_id.as_ref())
                }),
            ],
        ),
        InboundProviderKind::McpTeam => (
            "Team server",
            "Members of a team sign in through one of your connected servers.",
            vec![
                needs("LABBY_MCP_TEAM_UPSTREAM", "Server", false, |file| {
                    filled(file.mcp_team_upstream.as_ref())
                }),
                needs("LABBY_MCP_TEAM_ISSUER_URL", "Address", false, |file| {
                    filled(file.mcp_team_issuer_url.as_ref())
                }),
            ],
        ),
    }
}

/// What the sign-in settings of `config` and `variables` add up to. No value
/// leaves this function except the addresses.
pub(super) fn providers(
    config: &LabConfig,
    variables: &HashMap<String, String>,
) -> SignInProviders {
    let env = |name: &str| {
        variables
            .get(name)
            .filter(|value| !value.trim().is_empty())
            .cloned()
    };
    let resolved = crate::config::resolve_auth_for_config_with_env(config, variables.clone());
    let file = config.auth.clone().unwrap_or_default();
    let public_address = resolved
        .as_ref()
        .ok()
        .and_then(|auth| auth.public_url.clone())
        .or_else(|| {
            env("LABBY_PUBLIC_URL")
                .or_else(|| file.public_url.clone())
                .or_else(|| config.public_urls().app)
                .and_then(|value| Url::parse(&value).ok())
        })
        .filter(super::settings::is_public_address);
    let used = resolved.as_ref().ok().and_then(provider_in_use);
    let providers = InboundProviderKind::ALL
        .into_iter()
        .map(|kind| {
            let (name, description, needed) = described(kind);
            let settings = settings(needed, &file, &env);
            let own_return_address = (kind == InboundProviderKind::Google)
                .then(|| env(GOOGLE_CALLBACK_URL))
                .flatten()
                .and_then(|value| Url::parse(&value).ok());
            let expected = public_address
                .as_ref()
                .map(|public| on_public_address(public, kind, resolved.as_ref().ok()));
            let warning = own_return_address
                .as_ref()
                .zip(expected.as_ref())
                .and_then(|(own, expected)| elsewhere(own, expected, name));
            let return_address = own_return_address.clone().or(expected);
            SignInProvider {
                id: kind.as_str(),
                name,
                description,
                state: state(used == Some(kind), &settings),
                settings,
                return_address: return_address
                    .filter(super::settings::is_public_address)
                    .map(String::from),
                return_address_setting: own_return_address.is_some().then_some(GOOGLE_CALLBACK_URL),
                warning,
            }
        })
        .collect();
    SignInProviders {
        browser_sign_in: used.is_some(),
        token_sign_in: env("LABBY_MCP_HTTP_TOKEN").is_some(),
        public_address: public_address.map(|url| url.as_str().trim_end_matches('/').to_owned()),
        problem: resolved.err().map(|error| format!("{error:#}")),
        providers,
    }
}

fn provider_in_use(auth: &AuthConfig) -> Option<InboundProviderKind> {
    (auth.mode == AuthMode::OAuth)
        .then(|| auth.resolved_inbound_provider().ok())
        .flatten()
}

fn settings(
    needed: Vec<Needs>,
    file: &AuthFileConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<SignInSetting> {
    let mut settings: Vec<SignInSetting> = needed
        .into_iter()
        .map(|need| SignInSetting {
            name: need.env,
            label: need.label,
            set: env(need.env).is_some() || (need.file)(file),
            optional: need.optional,
        })
        .collect();
    // Linear signs people in with a client of its own or through a connected
    // server, so either one is enough.
    if settings
        .iter()
        .any(|setting| setting.name == LINEAR_UPSTREAM && setting.set)
        && let Some(client) = settings
            .iter_mut()
            .find(|setting| setting.name == LINEAR_CLIENT_ID)
    {
        client.optional = true;
    }
    settings
}

fn state(used: bool, settings: &[SignInSetting]) -> SignInState {
    if used {
        SignInState::InUse
    } else if settings
        .iter()
        .all(|setting| setting.set || setting.optional)
    {
        SignInState::Ready
    } else if settings.iter().any(|setting| setting.set) {
        SignInState::Incomplete
    } else {
        SignInState::NotSetUp
    }
}

fn on_public_address(public: &Url, kind: InboundProviderKind, auth: Option<&AuthConfig>) -> Url {
    let path = match (kind, auth) {
        (InboundProviderKind::Google, Some(auth)) => auth.google.callback_path.as_str(),
        _ => kind.callback_path(),
    };
    labby_auth::config::provider_return_address(public, path)
}

/// A browser keeps a sign-in for the address that set it, so one that ends on
/// another address leaves the person signed out on Labby's own.
fn elsewhere(own: &Url, expected: &Url, name: &str) -> Option<SignInWarning> {
    if own.origin() == expected.origin() {
        return None;
    }
    let returned = own.origin().ascii_serialization();
    let public = expected.origin().ascii_serialization();
    Some(SignInWarning {
        message: format!(
            "{name} sends people back to {returned}, but Labby's own address is {public}. \
             A browser keeps the sign-in for {returned} only, so people can stay signed out at \
             {public}."
        ),
        steps: vec![
            format!("At {name}, add {expected} to the return addresses of Labby's client."),
            format!("Remove {GOOGLE_CALLBACK_URL} from Labby's settings, or set it to {expected}."),
            "Restart Labby.".to_owned(),
        ],
    })
}
