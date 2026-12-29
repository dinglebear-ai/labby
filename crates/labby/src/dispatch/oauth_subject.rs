//! Surface-neutral upstream OAuth credential-subject policy.

use std::borrow::Cow;

use labby_auth::auth_context::AuthContext;

/// Resolve the credential-cache subject for an upstream OAuth request.
///
/// A missing authentication context represents a trusted local/stdio caller.
/// Network adapters must establish a verified [`AuthContext`] before calling
/// this helper so unauthenticated traffic cannot inherit shared credentials.
///
/// The static token signs in to upstreams for the installation and never for
/// itself, so an agent its owner started has no other sign-in than that one.
pub(crate) fn oauth_upstream_subject_for_request<'a>(
    auth: Option<&AuthContext>,
    request_subject: Option<&'a str>,
) -> Option<Cow<'a, str>> {
    match auth {
        None => Some(Cow::Borrowed(
            crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT,
        )),
        Some(ctx)
            if ctx.scopes.iter().any(|scope| scope == "lab:admin")
                || ctx.is_static_token_agent() =>
        {
            Some(Cow::Borrowed(
                crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT,
            ))
        }
        Some(_) => request_subject
            .filter(|subject| !subject.trim().is_empty())
            .map(Cow::Borrowed),
    }
}

#[cfg(test)]
#[path = "oauth_subject_tests.rs"]
mod tests;
