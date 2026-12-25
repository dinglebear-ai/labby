//! Sign-ins that clients hand to the host with AHP `authenticate`, for agents
//! whose configuration names what they need one for ([`crate::SignInSpec`]).
//!
//! A token is its owner's: only agents that run that owner's sessions get it, as
//! an environment variable when they start. It is held in memory and never
//! written down or logged, so a client hands it over again once Labby restarts.
//! ACP has no message that gives a running agent a token, so a session's agent
//! gets a changed one before the session's next message, by starting again.

use std::time::{Duration, Instant};

use ahp_types::commands::AuthenticateParams;
use ahp_types::errors::ahp_error_codes as ahp_codes;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::{ConnId, Core, RpcError, notification, rpc_error};
use crate::{OwnerId, ProviderKind, SecretValue, SignInSpec};

/// A token a client handed over.
pub(super) struct Token {
    /// No other token has it.
    id: u64,
    value: SecretValue,
    /// When it ends, if the client said so.
    ends: Option<Instant>,
}

impl Core {
    /// Let the agent `provider` ask clients to sign in.
    pub(in crate::host) fn set_sign_in(&mut self, provider: ProviderKind, spec: SignInSpec) {
        let mut agents = self.root.agents.iter_mut();
        if let Some(agent) = agents.find(|agent| agent.provider == provider.as_str()) {
            agent.protected_resources = serde_json::from_value(json!([resource_of(&spec)])).ok();
            self.sign_ins.insert(provider, spec);
        }
    }

    /// Take a token from a client, or take one back when it is empty. `false`
    /// when no agent asks for a sign-in to this resource.
    pub(in crate::host) fn sign_in(&mut self, conn: ConnId, given: AuthenticateParams) -> bool {
        let Some(owner) = self.conns.get(&conn).map(|conn| conn.owner.clone()) else {
            return false;
        };
        if !(self.sign_ins.values()).any(|spec| spec.resource == given.resource) {
            return false;
        }
        let key = (owner, given.resource);
        if given.token.is_empty() {
            self.tokens.remove(&key);
            tracing::info!(surface = "agent_host", owner = %key.0, "a client took its sign-in to an agent back");
            return true;
        }
        self.last_token += 1;
        let lasts = given
            .expires_in
            .and_then(|seconds| u64::try_from(seconds).ok());
        let token = Token {
            id: self.last_token,
            value: SecretValue::new(given.token),
            // One that ends later than this clock can say does not end.
            ends: lasts
                .and_then(|seconds| Instant::now().checked_add(Duration::from_secs(seconds))),
        };
        tracing::info!(surface = "agent_host", owner = %key.0, expires = token.ends.is_some(), "a client signed in to an agent");
        self.tokens.insert(key, token);
        true
    }

    /// The owner's token for an agent, while it lasts.
    fn token(&self, owner: &OwnerId, provider: ProviderKind) -> Option<&Token> {
        let spec = self.sign_ins.get(&provider)?;
        let token = self.tokens.get(&(owner.clone(), spec.resource.clone()))?;
        token
            .ends
            .is_none_or(|ends| Instant::now() < ends)
            .then_some(token)
    }

    /// The sign-in that an agent has to have before it can start, if its owner
    /// gave none.
    fn missing_sign_in(&self, owner: &OwnerId, provider: ProviderKind) -> Option<&SignInSpec> {
        let spec = self.sign_ins.get(&provider).filter(|spec| spec.required)?;
        self.token(owner, provider).is_none().then_some(spec)
    }

    /// Refuse a new session or chat of an agent that the owner has yet to sign
    /// in to.
    pub(in crate::host) fn need_sign_in(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> Result<(), RpcError> {
        let Some(spec) = self.missing_sign_in(owner, provider) else {
            return Ok(());
        };
        let mut error = rpc_error(ahp_codes::AUTH_REQUIRED, sign_in_first(provider));
        error.data = Some(json!({"resources": [resource_of(spec)]}));
        Err(error)
    }

    /// What the session's agent starts with, noting that it has it. An error
    /// when it cannot start without a sign-in; the owner's clients are asked.
    pub(in crate::host) fn give_sign_in(
        &mut self,
        uri: &str,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> Result<Option<(String, SecretValue)>, String> {
        if self.missing_sign_in(owner, provider).is_some() {
            self.ask_sign_in(owner, provider);
            return Err(sign_in_first(provider));
        }
        let id = self.token(owner, provider).map(|token| token.id);
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.signed_in = id;
        }
        Ok(self.signed_in(owner, provider))
    }

    /// The owner's sign-in to an agent, as the environment variable it reads.
    pub(in crate::host) fn signed_in(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> Option<(String, SecretValue)> {
        let token = self.token(owner, provider)?;
        Some((
            self.sign_ins.get(&provider)?.env.clone(),
            token.value.clone(),
        ))
    }

    /// Something that is another with another token, and does not tell it.
    pub(super) fn sign_in_mark(&self, owner: &OwnerId, provider: ProviderKind) -> String {
        let token = self.token(owner, provider);
        token.map_or_else(String::new, |token| {
            URL_SAFE_NO_PAD.encode(Sha256::digest(token.value.expose()))
        })
    }

    /// Whether the agent that runs has another sign-in than it is to have.
    pub(in crate::host) fn misses_sign_in(&self, uri: &str) -> bool {
        self.sessions.get(uri).is_some_and(|entry| {
            let token = self.token(&entry.owner, entry.provider);
            entry.attached && entry.signed_in != token.map(|token| token.id)
        })
    }

    /// The session's agent says that it needs a sign-in, or another one. What
    /// it was given is not used again. `false` for an agent that clients cannot
    /// sign in to.
    pub(in crate::host) fn sign_in_refused(&mut self, uri: &str) -> bool {
        let Some(entry) = self.sessions.get(uri) else {
            return false;
        };
        let (owner, provider, given) = (entry.owner.clone(), entry.provider, entry.signed_in);
        let Some(spec) = self.sign_ins.get(&provider) else {
            return false;
        };
        let key = (owner.clone(), spec.resource.clone());
        self.ask_sign_in(&owner, provider);
        // A newer one was not refused.
        if let Some(token) = self.tokens.get_mut(&key)
            && Some(token.id) == given
        {
            token.ends = Some(Instant::now());
        }
        true
    }

    /// Ask the owner's clients to sign in to an agent.
    fn ask_sign_in(&mut self, owner: &OwnerId, provider: ProviderKind) {
        let Some(spec) = self.sign_ins.get(&provider) else {
            return;
        };
        let had = self
            .tokens
            .contains_key(&(owner.clone(), spec.resource.clone()));
        let reason = if had { "expired" } else { "required" };
        tracing::info!(surface = "agent_host", %owner, provider = provider.as_str(), reason, "asked the owner's clients to sign in to an agent");
        let params = json!({
            "channel": ahp_types::common::ROOT_RESOURCE_URI,
            "resource": resource_of(spec),
            "reason": reason,
        });
        self.send_root(owner, &notification("auth/required", params));
    }
}

fn sign_in_first(provider: ProviderKind) -> String {
    format!(
        "Authentication required: {} needs a sign-in; get a token for the resource in its protectedResources and send it with authenticate",
        provider.as_str()
    )
}

/// The RFC 9728 metadata of what an agent wants a sign-in for.
fn resource_of(spec: &SignInSpec) -> Value {
    let mut resource = json!({"resource": spec.resource, "required": spec.required});
    if let Some(name) = &spec.name {
        resource["resource_name"] = json!(name);
    }
    if !spec.authorization_servers.is_empty() {
        resource["authorization_servers"] = json!(spec.authorization_servers);
    }
    if !spec.scopes.is_empty() {
        resource["scopes_supported"] = json!(spec.scopes);
    }
    resource
}
