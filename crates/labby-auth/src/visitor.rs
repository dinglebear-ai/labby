//! Signing a visitor in only to learn which organization's address they hold.
//!
//! The visitor gets no Labby session, identity, or access from this: nothing is
//! stored, and the provider's tokens are dropped. A caller holds the pending
//! sign-in itself and decides what the answer is good for.

use std::net::SocketAddr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::authorize::remote_ip;
use crate::config::{InboundProviderKind, plain_email_domain, valid_viewer_domain};
use crate::error::AuthError;
use crate::google::AuthorizeUrlRequest;
use crate::oauth_provider::ProviderExchange;
use crate::state::AuthState;
use crate::types::{CallbackQuery, ProviderBinding};
use crate::util::random_token;

/// A sign-in that went to the provider and has not come back.
#[derive(Clone)]
pub struct PendingVisitor {
    code_verifier: String,
    binding: ProviderBinding,
}

/// Whether `domain` is one exact lowercase-insensitive DNS domain.
#[must_use]
pub fn is_email_domain(domain: &str) -> bool {
    valid_viewer_domain(domain)
}

/// Whether the sign-in provider of `state` can vouch for an email domain.
#[must_use]
pub fn vouches_for_domains(state: &AuthState) -> bool {
    kind_vouches(state.inbound_provider.kind())
}

fn kind_vouches(kind: InboundProviderKind) -> bool {
    matches!(kind, InboundProviderKind::Google) || kind.admits_by_email_domain()
}

/// Start a sign-in. Returns its state token, what to keep until the callback
/// brings that token back, and where to send the visitor.
pub async fn begin(
    state: &AuthState,
    addr: SocketAddr,
) -> Result<(String, PendingVisitor, Url), AuthError> {
    state.check_authorize_rate_limit(remote_ip(addr)).await?;
    if !vouches_for_domains(state) {
        return Err(AuthError::Config(
            "the sign-in provider cannot vouch for an email domain".into(),
        ));
    }
    let code_verifier = random_token(32)?;
    let request_state = random_token(24)?;
    let location = state
        .inbound_provider
        .authorize_url(&AuthorizeUrlRequest {
            state: request_state.clone(),
            scope: state.config.default_scope.clone(),
            code_challenge: URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes())),
            code_challenge_method: "S256".to_string(),
            offline_access: false,
            force_consent: false,
        })
        .await?;
    let pending = PendingVisitor {
        code_verifier,
        binding: state.inbound_provider_binding(),
    };
    Ok((request_state, pending, location))
}

/// Finish a sign-in. Returns the lowercase email domain the provider vouches
/// for, or `None` when it vouches for none, as for a personal account.
pub async fn finish(
    state: &AuthState,
    addr: SocketAddr,
    pending: &PendingVisitor,
    query: &CallbackQuery,
) -> Result<Option<String>, AuthError> {
    state.check_callback_rate_limit(remote_ip(addr)).await?;
    if pending.binding != state.inbound_provider_binding() {
        return Err(AuthError::InvalidGrant(
            "sign-in provider changed while a visitor was signing in".into(),
        ));
    }
    let denied = || AuthError::AuthFailed("upstream authorization was denied".into());
    let code = query
        .code
        .as_deref()
        .filter(|code| query.error.is_none() && !code.is_empty() && code.len() <= 4096)
        .ok_or_else(denied)?;
    if query
        .iss
        .as_deref()
        .is_some_and(|issuer| issuer != state.inbound_provider.response_issuer())
    {
        return Err(denied());
    }
    let exchange = state
        .inbound_provider
        .exchange_code(code, &pending.code_verifier, &query.state)
        .await?;
    Ok(vouched_domain(state.inbound_provider.kind(), &exchange))
}

/// Anyone can open a personal Google account with an address at a company they
/// have left. Only a hosted domain says that the organization runs the account.
fn vouched_domain(kind: InboundProviderKind, exchange: &ProviderExchange) -> Option<String> {
    if !kind_vouches(kind)
        || exchange.email_verified != Some(true)
        || (matches!(kind, InboundProviderKind::Google) && exchange.hosted_domain.is_none())
    {
        return None;
    }
    plain_email_domain(exchange.email.as_deref()?).map(str::to_ascii_lowercase)
}

#[cfg(test)]
#[path = "visitor_tests.rs"]
mod tests;
