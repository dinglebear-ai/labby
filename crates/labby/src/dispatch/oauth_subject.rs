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
mod tests {
    use super::oauth_upstream_subject_for_request;
    use labby_auth::auth_context::AuthContext;

    fn auth(scopes: &[&str]) -> AuthContext {
        AuthContext {
            sub: "verified-user".to_string(),
            actor_key: None,
            scopes: scopes.iter().map(|scope| (*scope).to_string()).collect(),
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        }
    }

    #[test]
    fn trusted_local_and_admin_callers_share_gateway_credentials() {
        let shared = crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
        assert_eq!(
            oauth_upstream_subject_for_request(None, Some("ignored-local-subject")).as_deref(),
            Some(shared)
        );
        assert_eq!(
            oauth_upstream_subject_for_request(Some(&auth(&["lab:admin"])), Some("admin"))
                .as_deref(),
            Some(shared)
        );
    }

    /// Only the auth layer writes this issuer. A caller that has the static
    /// token's subject by any other way keeps to its own sign-ins.
    #[test]
    fn an_agent_of_the_static_token_uses_the_installations_sign_ins() {
        let mut agent = auth(&["lab", "lab:read"]);
        agent.sub = "static-bearer".into();
        assert_eq!(
            oauth_upstream_subject_for_request(Some(&agent), Some("static-bearer")).as_deref(),
            Some("static-bearer")
        );
        agent.issuer = labby_auth::auth_context::STATIC_TOKEN_AGENT_ISSUER.into();
        assert_eq!(
            oauth_upstream_subject_for_request(Some(&agent), Some("static-bearer")).as_deref(),
            Some(crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT)
        );
    }

    #[test]
    fn authenticated_non_admin_callers_are_subject_scoped_and_fail_closed() {
        let reader = auth(&["lab:read"]);
        assert_eq!(
            oauth_upstream_subject_for_request(Some(&reader), Some("reader")).as_deref(),
            Some("reader")
        );
        for subject in [None, Some(""), Some(" \t\n")] {
            assert!(oauth_upstream_subject_for_request(Some(&reader), subject).is_none());
        }
        for subject in ["alice", "bob", "opaque subject with spaces"] {
            assert_eq!(
                oauth_upstream_subject_for_request(Some(&reader), Some(subject)).as_deref(),
                Some(subject)
            );
        }
    }
}
