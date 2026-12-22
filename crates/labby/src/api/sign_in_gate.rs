//! Gives people who arrive from a new login the account the operator approved
//! for them (`labby auth identity move`), before anything else is created.

use std::pin::Pin;
use std::sync::Arc;

use labby_auth::VerifiedIdentity;
use labby_auth::config::InboundProviderKind;
use labby_auth::error::AuthError;
use labby_auth::state::{AuthState, SignInGate};

use crate::access::AccessRuntime;
use crate::access::identity_move::MoveOutcome;

struct IdentityMoveGate {
    access: Arc<AccessRuntime>,
    /// Whether a store that cannot be read refuses the sign-in. Letting it
    /// through could give a suspended person a fresh account. The older
    /// providers have always let people in then, so they keep doing that.
    needs_store: bool,
}

/// Ask the access store about every sign-in to `auth` from now on.
pub(super) fn install(auth: &AuthState, access: Arc<AccessRuntime>) {
    let gate = IdentityMoveGate {
        access,
        needs_store: auth.inbound_provider.kind() == InboundProviderKind::Oidc,
    };
    if !auth.set_sign_in_gate(Arc::new(gate)) {
        tracing::warn!(
            surface = "api",
            service = "auth",
            "a sign-in gate was already set; approved identity moves are not used"
        );
    }
}

impl IdentityMoveGate {
    async fn check(&self, identity: VerifiedIdentity, email: String) -> Result<(), AuthError> {
        match self.access.use_identity_move(identity, email).await {
            Ok(MoveOutcome::NotExpected | MoveOutcome::AlreadyLinked) => Ok(()),
            Ok(MoveOutcome::Linked) => {
                tracing::info!(
                    surface = "api",
                    service = "auth",
                    "a person used their approved move to this login"
                );
                Ok(())
            }
            Ok(MoveOutcome::Refused(refusal)) => Err(AuthError::AuthFailed(refusal.to_string())),
            Err(error) => {
                tracing::warn!(
                    surface = "api",
                    service = "auth",
                    refused = self.needs_store,
                    error = %error,
                    "could not look up an approved identity move at sign-in"
                );
                if self.needs_store {
                    return Err(AuthError::Server(
                        "accounts are unavailable right now; try signing in again".into(),
                    ));
                }
                Ok(())
            }
        }
    }
}

impl SignInGate for IdentityMoveGate {
    fn admit<'a>(
        &'a self,
        identity: &'a VerifiedIdentity,
        email: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'a>> {
        Box::pin(self.check(identity.clone(), email.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::identity_move::{KnownPerson, MoveRequest};
    use crate::access::test_support::{fixture, signed_in_at};
    use crate::access::{AccessBlockedReason, AccessStore};

    const NEW: &str = "https://login.example.test";

    fn arriving(subject: &str) -> VerifiedIdentity {
        signed_in_at(NEW, subject)
    }

    async fn approve_owner(store: &AccessStore) {
        store
            .approve_identity_moves(
                MoveRequest {
                    to_issuer: NEW.into(),
                    known: vec![KnownPerson {
                        issuer: "https://accounts.google.com".into(),
                        subject: "owner-subject".into(),
                        email: "owner@corp.example".into(),
                        verified_at: 1,
                    }],
                    named: Vec::new(),
                    skipped: Vec::new(),
                    complete: true,
                },
                true,
            )
            .await
            .unwrap();
    }

    fn gate(access: AccessRuntime, needs_store: bool) -> IdentityMoveGate {
        IdentityMoveGate {
            access: Arc::new(access),
            needs_store,
        }
    }

    #[tokio::test]
    async fn an_approved_person_arrives_in_their_own_account() {
        let (directory, store, _) = fixture().await;
        approve_owner(&store).await;
        drop(store);
        let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
        let gate = gate(access, true);
        gate.admit(&arriving("owner-new"), "owner@corp.example")
            .await
            .unwrap();
        gate.admit(&arriving("stranger"), "stranger@corp.example")
            .await
            .unwrap();
        assert_eq!(
            gate.access
                .session_authority(arriving("owner-new"))
                .await
                .unwrap()
                .principal_id,
            "bootstrap-owner"
        );
        // Someone else with the same address does not get in at all.
        let refused = gate
            .admit(&arriving("impostor"), "owner@corp.example")
            .await
            .unwrap_err();
        assert!(matches!(refused, AuthError::AuthFailed(_)), "{refused:?}");
    }

    #[tokio::test]
    async fn an_unreadable_store_refuses_sign_ins_at_a_login_anyone_can_use() {
        let blocked = || AccessRuntime::blocked_for_test(AccessBlockedReason::Locked);
        let refused = gate(blocked(), true)
            .admit(&arriving("x"), "x@corp.example")
            .await
            .unwrap_err();
        assert!(matches!(refused, AuthError::Server(_)), "{refused:?}");
        gate(blocked(), false)
            .admit(&arriving("x"), "x@corp.example")
            .await
            .unwrap();
    }

    /// The very first owner signs in before there is a store.
    #[tokio::test]
    async fn sign_ins_work_before_the_store_is_set_up() {
        let directory = crate::access::test_support::secure_tempdir();
        let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
        gate(access, true)
            .admit(&arriving("x"), "x@corp.example")
            .await
            .unwrap();
    }
}
