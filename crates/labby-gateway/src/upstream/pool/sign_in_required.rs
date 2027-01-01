//! Telling "this server wants its person to sign in again" from other failures.
//!
//! Only failures that prove the tool did not run count: no connection could be
//! made with the stored sign-in, or the server refused the request over HTTP
//! (401, or 403 naming a missing scope) before any MCP handler saw it. An MCP
//! error or tool result that talks about authentication is the server's own
//! answer and is never read as one of these.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use labby_auth::upstream::types::OauthError;
use rmcp::transport::auth::AuthError;
use rmcp::transport::streamable_http_client::{AuthRequiredError, InsufficientScopeError};

use super::helpers::SUBJECT_CONN_MAX_ENTRIES;
use super::{CapabilityCallError, UpstreamPool};

/// The SDK's own words for a refused or missing sign-in. The handshake errors
/// hold the transport error without exposing it as their source.
const REFUSED: [&str; 5] = [
    "Auth required",
    "Insufficient scope",
    "OAuth authorization required",
    "OAuth refresh token was rejected",
    "Token expired",
];

/// ERROR as a connect failure: the same text as ever, and still an
/// [`OauthError`] to whoever asks.
pub(super) fn oauth_required(error: OauthError) -> anyhow::Error {
    let text = format!("oauth_required: {error}");
    anyhow::Error::new(error).context(text)
}

/// Whether an OAuth upstream could not be connected for want of a sign-in.
/// Nothing has been called at that point.
pub(crate) fn connect_needs_sign_in(error: &anyhow::Error) -> bool {
    if let Some(error) = error.downcast_ref::<OauthError>() {
        return matches!(
            error,
            OauthError::NeedsReauth(_) | OauthError::ScopeUpgradeRequired { .. }
        );
    }
    let text = error.to_string();
    REFUSED.iter().any(|refused| text.contains(refused))
}

/// [`CapabilityCallError::SignInRequired`] for such a connect failure.
pub(super) fn sign_in_connect_error(error: &anyhow::Error) -> Option<CapabilityCallError> {
    connect_needs_sign_in(error).then(|| CapabilityCallError::SignInRequired {
        message: error.to_string(),
    })
}

/// Whether the transport refused a request for want of a sign-in, so that the
/// upstream's tools never saw it.
pub(super) fn request_needs_sign_in(error: &rmcp::ServiceError) -> bool {
    let rmcp::ServiceError::TransportSend(error) = error else {
        return false;
    };
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error.error.as_ref());
    while let Some(error) = cause {
        if error.is::<AuthRequiredError>()
            || error.is::<InsufficientScopeError>()
            || matches!(
                error.downcast_ref::<AuthError>(),
                Some(
                    AuthError::AuthorizationRequired
                        | AuthError::TokenRefreshRejected(_)
                        | AuthError::TokenExpired
                )
            )
        {
            return true;
        }
        cause = error.source();
    }
    false
}

/// The tool names each caller last saw on an OAuth upstream.
///
/// A rejected sign-in drops the caller's connection and its catalog. A client
/// that still holds the old tool list then calls a name nobody knows, and could
/// not be told where to sign in.
#[derive(Default)]
pub(super) struct KnownSubjectTools(Mutex<HashMap<(String, String), (HashSet<String>, Instant)>>);

impl KnownSubjectTools {
    fn lock(&self) -> MutexGuard<'_, HashMap<(String, String), (HashSet<String>, Instant)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn remember(&self, key: &(String, String), tools: &[rmcp::model::Tool]) {
        let names = tools.iter().map(|tool| tool.name.to_string()).collect();
        let mut known = self.lock();
        if known.len() >= SUBJECT_CONN_MAX_ENTRIES && !known.contains_key(key) {
            let oldest = known
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                known.remove(&oldest);
            }
        }
        known.insert(key.clone(), (names, Instant::now()));
    }

    fn offered(&self, upstream: &str, subject: &str, tool: &str) -> bool {
        self.lock()
            .get(&(upstream.to_owned(), subject.to_owned()))
            .is_some_and(|(names, _)| names.contains(tool))
    }
}

impl UpstreamPool {
    /// Whether UPSTREAM offered TOOL when SUBJECT last connected to it.
    pub(crate) fn subject_last_saw_tool(&self, upstream: &str, subject: &str, tool: &str) -> bool {
        self.known_subject_tools.offered(upstream, subject, tool)
    }
}

#[cfg(test)]
#[path = "sign_in_required_tests.rs"]
mod tests;
