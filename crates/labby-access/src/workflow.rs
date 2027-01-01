use labby_auth::{Authenticator, PrincipalLink, VerifiedIdentity};
use thiserror::Error;

use super::{
    AccessBlockedReason, AccessRuntime, AccessRuntimeError, BootstrapOutcome, BootstrapOwnerInput,
};

const ADMIN_SCOPE: &str = "lab:admin";

/// Stable, redacted failures suitable for an application-surface adapter.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum OwnerBootstrapError {
    /// Every admission failure collapses here so a caller cannot learn which
    /// rule (session, subject, scope, or configured admin email) refused it.
    #[error("owner bootstrap requires an authenticated browser admin")]
    IdentityNotEligible,
    /// No configured admin exists on this process (not an OAuth deployment).
    #[error("owner bootstrap is only available in OAuth mode")]
    NotConfigured,
    #[error("owner bootstrap input is invalid")]
    InvalidInput,
    #[error("owner bootstrap conflicts with existing access state")]
    Conflict,
    #[error("owner bootstrap storage is busy")]
    Busy,
    #[error("owner bootstrap storage failed integrity validation")]
    Integrity,
    #[error("owner bootstrap storage is unavailable")]
    Unavailable,
}

/// Transport facts an adapter extracts from an authenticated request.
///
/// Adapters build this from `AuthContext` + `VerifiedIdentity` (or from the
/// equivalent browser-session facts); the admission rule itself lives only in
/// [`owner_bootstrap_admission`].
#[derive(Clone, Copy, Debug)]
pub struct OwnerBootstrapCaller<'a> {
    /// The request was authenticated by a browser session cookie.
    pub via_session: bool,
    /// Subject the transport authenticated.
    pub subject: &'a str,
    /// Transport scopes granted to the caller.
    pub scopes: &'a [String],
    /// Verified email of the caller, when known.
    pub email: Option<&'a str>,
    /// Verified identity the transport attached.
    pub identity: &'a VerifiedIdentity,
}

/// The single owner-bootstrap admission rule.
///
/// Admits only a browser-session caller whose verified identity is an external
/// link for the same subject, who holds `lab:admin`, and whose email is one of
/// the configured admin emails. `configured_admin_emails` is `None` outside
/// OAuth mode.
pub fn owner_bootstrap_admission(
    caller: &OwnerBootstrapCaller<'_>,
    configured_admin_emails: Option<&[String]>,
) -> Result<(), OwnerBootstrapError> {
    let identity_consistent = caller.via_session
        && caller.identity.authenticator() == Authenticator::BrowserSession
        && matches!(
            caller.identity.principal_link(),
            PrincipalLink::External { subject, .. } if subject == caller.subject
        );
    if !identity_consistent || !caller.scopes.iter().any(|scope| scope == ADMIN_SCOPE) {
        return Err(OwnerBootstrapError::IdentityNotEligible);
    }
    let Some(admin_emails) = configured_admin_emails else {
        return Err(OwnerBootstrapError::NotConfigured);
    };
    if !labby_auth::is_configured_admin_email(admin_emails, caller.email) {
        return Err(OwnerBootstrapError::IdentityNotEligible);
    }
    Ok(())
}

/// Run the one-shot owner bootstrap for an admitted browser admin.
///
/// This is intentionally below all transports: it neither authenticates a request nor
/// exposes a generic CLI/MCP operation. It enforces the full admission rule itself, so
/// no adapter can reach the lifecycle with a weaker check. Callers pass the
/// process-scoped runtime owner.
pub async fn bootstrap_owner(
    runtime: &AccessRuntime,
    caller: OwnerBootstrapCaller<'_>,
    configured_admin_emails: Option<&[String]>,
    organization_name: String,
    project_name: String,
) -> Result<BootstrapOutcome, OwnerBootstrapError> {
    owner_bootstrap_admission(&caller, configured_admin_emails)?;
    let input = BootstrapOwnerInput::new(caller.identity.clone(), organization_name, project_name)
        .map_err(|_| OwnerBootstrapError::InvalidInput)?
        .with_email(caller.email);
    runtime
        .bootstrap_owner(input)
        .await
        .map_err(map_runtime_error)
}

fn map_runtime_error(error: AccessRuntimeError) -> OwnerBootstrapError {
    match error {
        AccessRuntimeError::InvalidBootstrapInput => OwnerBootstrapError::InvalidInput,
        AccessRuntimeError::BootstrapConflict => OwnerBootstrapError::Conflict,
        AccessRuntimeError::Blocked(AccessBlockedReason::Locked) => OwnerBootstrapError::Busy,
        AccessRuntimeError::Blocked(
            AccessBlockedReason::Corrupt | AccessBlockedReason::NewerSchema,
        ) => OwnerBootstrapError::Integrity,
        AccessRuntimeError::SetupRequired(_)
        | AccessRuntimeError::Blocked(_)
        | AccessRuntimeError::LifecycleUnavailable => OwnerBootstrapError::Unavailable,
    }
}

#[cfg(test)]
mod tests;
