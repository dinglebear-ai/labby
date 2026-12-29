//! `credentials.list`: what Labby keeps for signing in elsewhere, by name,
//! owner, use and end date. Never a value, not even in part.

use std::collections::BTreeMap;

use labby_auth::sqlite::{SignInOverview, StoredUpstreamSignIn};
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamOauthCredentialSource};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::LabConfig;

#[cfg(test)]
mod tests;

/// The owner a sign-in for the whole gateway is stored under.
const SHARED: &str = "gateway";

#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// Someone signed in to a connected server in the browser.
    SignIn,
    /// A Google account that several servers can use.
    Google,
    /// A password, token or key in Labby's settings.
    Secret,
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CredentialState {
    /// It works, as far as Labby can tell without using it.
    Ok,
    /// It has run out.
    Expired,
    /// Something needs it and it is not there.
    Missing,
    /// Nothing uses it.
    Unused,
}

/// An action that changes a credential, ready to call.
#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq)]
pub struct CredentialAction {
    pub service: &'static str,
    pub action: &'static str,
    pub params: Value,
    /// What it does, to ask before doing it.
    pub says: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq)]
pub struct Credential {
    /// Stays the same between lists.
    pub id: String,
    pub kind: CredentialKind,
    pub name: String,
    /// Whose it is: `Everyone here`, an email, or `One person`.
    pub owner: String,
    /// Connected servers, or `Labby`, that use it.
    pub used_by: Vec<String>,
    pub kept_in: &'static str,
    pub state: CredentialState,
    /// When it was last obtained or renewed.
    pub since: Option<String>,
    /// When it runs out; with `renews`, when Labby renews it by itself.
    pub expires_at: Option<String>,
    pub renews: bool,
    pub sign_in_again: Option<CredentialAction>,
    pub remove: Option<CredentialAction>,
    /// How to change it when neither action is there.
    pub change: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq)]
pub struct Credentials {
    pub credentials: Vec<Credential>,
    /// Why part of the list is missing, in one sentence.
    pub problem: Option<String>,
}

/// The sign-in store of this installation, without its secrets.
pub(super) fn sign_ins(config: &LabConfig) -> Result<SignInOverview, String> {
    let path = crate::config::resolve_auth_for_config(config).map_or_else(
        // Sign-in settings Labby refuses have their own page.
        |_| super::client::lab_home().join("auth.db"),
        |auth| auth.sqlite_path,
    );
    labby_auth::sqlite::sign_in_overview(&path).map_err(|error| {
        tracing::warn!(service = "setup", %error, "the sign-in store could not be read");
        "Labby's sign-in store could not be read.".to_owned()
    })
}

/// A secret setting: its name and whether it has a value.
pub(super) struct SecretSetting {
    pub name: String,
    pub description: String,
    pub set: bool,
}

pub(super) fn list(
    config: &LabConfig,
    sign_ins: Result<SignInOverview, String>,
    secrets: &[SecretSetting],
    is_set: &dyn Fn(&str) -> bool,
    now: i64,
) -> Credentials {
    let (overview, problem) = match sign_ins {
        Ok(overview) => (overview, None),
        Err(problem) => (SignInOverview::default(), Some(problem)),
    };
    let mut credentials: Vec<Credential> = overview
        .upstream
        .iter()
        .map(|stored| upstream_sign_in(config, &overview, stored, now))
        .collect();
    credentials.extend(missing_sign_ins(config, &overview));
    credentials.extend(google(config, &overview));
    credentials.extend(settings(config, secrets, is_set));
    Credentials {
        credentials,
        problem,
    }
}

fn date(seconds: i64) -> Option<String> {
    jiff::Timestamp::from_second(seconds)
        .ok()
        .map(|time| time.to_string())
}

fn start(upstream: &str) -> CredentialAction {
    CredentialAction {
        service: "gateway",
        action: "gateway.oauth.start",
        params: json!({ "upstream": upstream }),
        says: format!("Opens the sign-in page of {upstream}."),
    }
}

fn upstream_sign_in(
    config: &LabConfig,
    overview: &SignInOverview,
    stored: &StoredUpstreamSignIn,
    now: i64,
) -> Credential {
    let shared = stored.subject == SHARED;
    let used = config
        .upstream
        .iter()
        .any(|upstream| upstream.name == stored.upstream);
    let owner = if shared {
        "Everyone here".to_owned()
    } else {
        overview
            .google
            .iter()
            .find(|google| google.subject == stored.subject)
            .and_then(|google| google.email.clone())
            .unwrap_or_else(|| "One person".to_owned())
    };
    Credential {
        id: format!("sign_in:{}:{}", stored.upstream, stored.subject),
        kind: CredentialKind::SignIn,
        name: stored.upstream.clone(),
        owner,
        used_by: if used {
            vec![stored.upstream.clone()]
        } else {
            Vec::new()
        },
        kept_in: "Labby's sign-in store, encrypted",
        state: if !used {
            CredentialState::Unused
        } else if !stored.renews && stored.expires_at <= now {
            CredentialState::Expired
        } else {
            CredentialState::Ok
        },
        since: date(stored.received_at),
        expires_at: date(stored.expires_at),
        renews: stored.renews,
        sign_in_again: (shared && used).then(|| start(&stored.upstream)),
        // The action looks the server up first, so it cannot clear the sign-in
        // of one that is gone.
        remove: (shared && used).then(|| CredentialAction {
            service: "gateway",
            action: "gateway.oauth.clear",
            params: json!({ "upstream": stored.upstream }),
            says: format!(
                "Agents can use {} again only after someone signs in.",
                stored.upstream
            ),
        }),
        change: (!shared)
            .then(|| "Only the person it belongs to can sign in again or remove it.".to_owned())
            .or_else(|| {
                (!used).then(|| {
                    format!(
                        "No server is named {} any more, so nothing uses it.",
                        stored.upstream
                    )
                })
            }),
    }
}

fn uses_google(upstream: &UpstreamConfig) -> bool {
    upstream.oauth.as_ref().is_some_and(|oauth| {
        matches!(
            oauth.credential,
            UpstreamOauthCredentialSource::GoogleProvider { .. }
        )
    })
}

/// Servers that need a sign-in nobody has made yet.
fn missing_sign_ins<'a>(
    config: &'a LabConfig,
    overview: &'a SignInOverview,
) -> impl Iterator<Item = Credential> + 'a {
    config
        .upstream
        .iter()
        .filter(|upstream| upstream.enabled && upstream.oauth.is_some() && !uses_google(upstream))
        .filter(|upstream| {
            !overview
                .upstream
                .iter()
                .any(|stored| stored.upstream == upstream.name)
        })
        .map(|upstream| Credential {
            id: format!("sign_in:{}:{SHARED}", upstream.name),
            kind: CredentialKind::SignIn,
            name: upstream.name.clone(),
            owner: "Everyone here".to_owned(),
            used_by: vec![upstream.name.clone()],
            kept_in: "Labby's sign-in store, encrypted",
            state: CredentialState::Missing,
            since: None,
            expires_at: None,
            renews: false,
            sign_in_again: Some(start(&upstream.name)),
            remove: None,
            change: None,
        })
}

fn google<'a>(
    config: &'a LabConfig,
    overview: &'a SignInOverview,
) -> impl Iterator<Item = Credential> + 'a {
    let accounts = overview.google.len();
    overview.google.iter().map(move |stored| {
        let used_by: Vec<String> = config
            .upstream
            .iter()
            .filter(|upstream| {
                upstream
                    .oauth
                    .as_ref()
                    .is_some_and(|oauth| match &oauth.credential {
                        UpstreamOauthCredentialSource::GoogleProvider { account: Some(account) } => {
                            *account == stored.subject
                                || stored
                                    .email
                                    .as_ref()
                                    .is_some_and(|email| email.eq_ignore_ascii_case(account))
                        }
                        UpstreamOauthCredentialSource::GoogleProvider { account: None } => {
                            accounts == 1
                        }
                        UpstreamOauthCredentialSource::Dedicated => false,
                    })
            })
            .map(|upstream| upstream.name.clone())
            .collect();
        let owner = stored
            .email
            .clone()
            .unwrap_or_else(|| "One person".to_owned());
        Credential {
            id: format!("google:{}", stored.subject),
            kind: CredentialKind::Google,
            name: "Google account".to_owned(),
            remove: used_by.first().map(|upstream| CredentialAction {
                service: "gateway",
                action: "gateway.oauth.google_revoke",
                params: json!({ "upstream": upstream, "confirm": true }),
                says: format!(
                    "Takes Labby's access to this Google account back. {owner} has to sign in to Labby again, and {} stop working until then.",
                    used_by.join(", ")
                ),
            }),
            change: used_by.is_empty().then(|| {
                "It is renewed when its owner signs in to Labby with Google.".to_owned()
            }),
            owner,
            used_by: std::iter::once("Labby".to_owned()).chain(used_by).collect(),
            kept_in: "Labby's sign-in store, encrypted",
            state: CredentialState::Ok,
            since: stored.received_at.and_then(date),
            expires_at: stored.expires_at.and_then(date),
            // Labby keeps a Google account only with what renews it.
            renews: true,
            sign_in_again: None,
        }
    })
}

/// Names of the settings a server takes secrets from.
fn secret_names(upstream: &UpstreamConfig) -> impl Iterator<Item = &String> {
    upstream
        .bearer_token_env
        .iter()
        .chain(upstream.headers_env.values())
        .chain(upstream.secret_env.values())
}

fn settings(
    config: &LabConfig,
    secrets: &[SecretSetting],
    is_set: &dyn Fn(&str) -> bool,
) -> Vec<Credential> {
    let mut servers: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for upstream in &config.upstream {
        for name in secret_names(upstream) {
            let users = servers.entry(name).or_default();
            if !users.contains(&upstream.name) {
                users.push(upstream.name.clone());
            }
        }
    }
    let mut found: Vec<Credential> = secrets
        .iter()
        .filter(|secret| secret.set && !servers.contains_key(secret.name.as_str()))
        .map(|secret| {
            setting(
                &secret.name,
                vec!["Labby".to_owned()],
                true,
                secret.description.clone(),
            )
        })
        .collect();
    found.extend(servers.into_iter().map(|(name, users)| {
        let change = format!("Change it with the settings of {}.", users.join(", "));
        setting(name, users, is_set(name), change)
    }));
    found
}

fn setting(name: &str, used_by: Vec<String>, set: bool, change: String) -> Credential {
    Credential {
        id: format!("secret:{name}"),
        kind: CredentialKind::Secret,
        name: name.to_owned(),
        owner: "Everyone here".to_owned(),
        used_by,
        kept_in: "Labby's settings (.env or the service)",
        state: if set {
            CredentialState::Ok
        } else {
            CredentialState::Missing
        },
        since: None,
        expires_at: None,
        renews: false,
        sign_in_again: None,
        remove: None,
        change: Some(change),
    }
}
