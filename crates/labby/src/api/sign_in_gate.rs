//! Gives people who arrive from a new login the account the operator approved
//! for them (`labby auth identity move`), before anything else is created.

use std::pin::Pin;
use std::sync::Arc;

use labby_auth::VerifiedIdentity;
use labby_auth::config::InboundProviderKind;
use labby_auth::error::AuthError;
use labby_auth::state::{AuthState, SignInGate};

use crate::access::identity_move::{MoveOutcome, MoveRefusal};
use crate::access::{AccessRuntime, AccessRuntimeError};

struct IdentityMoveGate {
    access: Arc<AccessRuntime>,
    /// Whether the store has the last word: suspended people are refused, and
    /// so is everyone while it cannot be read, because a suspended person could
    /// be among them. The older providers have always let people in then, so
    /// they keep doing that.
    needs_store: bool,
}

fn gate_for(login: InboundProviderKind, access: Arc<AccessRuntime>) -> IdentityMoveGate {
    IdentityMoveGate {
        access,
        needs_store: login.open_to_anyone(),
    }
}

/// Ask the access store about every sign-in to `auth` from now on.
pub(super) fn install(auth: &AuthState, access: Arc<AccessRuntime>) {
    let gate = gate_for(auth.inbound_provider.kind(), access);
    if !auth.set_sign_in_gate(Arc::new(gate)) {
        tracing::warn!(
            surface = "api",
            service = "auth",
            "a sign-in gate was already set; approved identity moves are not used"
        );
    }
}

impl IdentityMoveGate {
    async fn refusal(
        &self,
        identity: VerifiedIdentity,
        email: String,
    ) -> Result<Option<MoveRefusal>, AccessRuntimeError> {
        match self
            .access
            .use_identity_move(identity.clone(), email.clone())
            .await?
        {
            MoveOutcome::NotExpected | MoveOutcome::AlreadyLinked => {}
            MoveOutcome::Linked => tracing::info!(
                surface = "api",
                service = "auth",
                "a person used their approved move to this login"
            ),
            MoveOutcome::KeptOwnAccount => tracing::warn!(
                surface = "api",
                service = "auth",
                "a person with an account of their own signed in with an address approved for another account; they keep their own"
            ),
            MoveOutcome::Refused(refusal) => return Ok(Some(refusal)),
        }
        if self.needs_store {
            self.access.sign_in_refusal(identity, email).await
        } else {
            Ok(None)
        }
    }

    async fn check(&self, identity: VerifiedIdentity, email: String) -> Result<(), AuthError> {
        match self.refusal(identity, email).await {
            Ok(None) => Ok(()),
            Ok(Some(refusal @ MoveRefusal::Busy)) => Err(AuthError::Server(refusal.to_string())),
            Ok(Some(refusal @ MoveRefusal::Undecided)) => {
                tracing::warn!(
                    surface = "api",
                    service = "auth",
                    "a new person was refused because suspended accounts of the earlier login are undecided; run `labby auth identity move`"
                );
                Err(AuthError::Server(refusal.to_string()))
            }
            Ok(Some(refusal)) => {
                tracing::warn!(
                    surface = "api",
                    service = "auth",
                    reason = %refusal,
                    "a person was refused at sign-in or renewal"
                );
                Err(AuthError::AuthFailed(refusal.to_string()))
            }
            Err(error) => {
                tracing::warn!(
                    surface = "api",
                    service = "auth",
                    refused = self.needs_store,
                    error = ?error,
                    "could not look up a person's account at sign-in"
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

    fn is_administrator<'a>(
        &'a self,
        identity: &'a VerifiedIdentity,
    ) -> Pin<Box<dyn Future<Output = Result<bool, AuthError>> + Send + 'a>> {
        Box::pin(async {
            self.access
                .manages_platform(identity.clone())
                .await
                .map_err(|error| {
                    tracing::warn!(
                        surface = "api",
                        service = "auth",
                        error = ?error,
                        "could not look up whether a person is a platform administrator"
                    );
                    AuthError::Server(
                        "accounts are unavailable right now; try signing in again".into(),
                    )
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use labby_auth::types::KnownInboundIdentity;

    use crate::access::identity_move::MoveRequest;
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
                    known: vec![KnownInboundIdentity {
                        issuer: "https://accounts.google.com".into(),
                        subject: "owner-subject".into(),
                        email: "owner@corp.example".into(),
                        verified_at: 1,
                    }],
                    named: Vec::new(),
                    skipped: Vec::new(),
                    arrived: Vec::new(),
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

    /// Only there is the store all that keeps suspended people out.
    #[test]
    fn only_a_login_anyone_can_use_depends_on_the_store() {
        for login in InboundProviderKind::ALL {
            let access = AccessRuntime::blocked_for_test(AccessBlockedReason::Locked);
            assert_eq!(
                gate_for(login, Arc::new(access)).needs_store,
                matches!(
                    login,
                    InboundProviderKind::Oidc | InboundProviderKind::McpStaff
                ),
                "{login:?}"
            );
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

    /// At a login where a company address is enough to get in, only this keeps
    /// out people who were suspended. The older providers have a list for that.
    #[tokio::test]
    async fn suspended_people_are_kept_out_of_a_login_anyone_can_use() {
        let (directory, store, _) = fixture().await;
        store
            .provision_allowlisted(
                arriving("ana"),
                "ana@corp.example".into(),
                crate::access::AllowedUserRole::Member,
                crate::access::AllowlistAdmission::ConfiguredAdminEmail,
            )
            .await
            .unwrap();
        store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            )
            .await
            .unwrap();
        drop(store);
        let path = directory.path().join("access.db");
        for needs_store in [true, false] {
            let gate = gate(AccessRuntime::initialize(path.clone()).await, needs_store);
            let answer = gate.admit(&arriving("ana"), "ana@corp.example").await;
            assert_eq!(
                matches!(answer, Err(AuthError::AuthFailed(_))),
                needs_store,
                "{answer:?}"
            );
        }
    }

    /// Only the operator can settle this, so nobody's grants end over it, and
    /// strangers do not hear about it.
    #[tokio::test]
    async fn undecided_accounts_end_nobodys_sign_in() {
        let (directory, store, _) = fixture().await;
        store
            .provision_allowlisted(
                crate::access::test_support::browser("ana-old"),
                "ana@corp.example".into(),
                crate::access::AllowedUserRole::Member,
                crate::access::AllowlistAdmission::ConfiguredAdminEmail,
            )
            .await
            .unwrap();
        store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            )
            .await
            .unwrap();
        drop(store);
        let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
        let refused = gate(access, true)
            .admit(&arriving("new"), "new@corp.example")
            .await
            .unwrap_err();
        assert!(matches!(refused, AuthError::Server(_)), "{refused:?}");
        assert!(!refused.to_string().contains("suspended"), "{refused}");
    }

    /// Nobody else is kept waiting by whoever holds the writer. Somebody whose
    /// account waits for them has to come back, at any login: let in without it
    /// they would get a new one.
    #[tokio::test]
    async fn only_people_with_an_account_waiting_need_the_writer() {
        let (directory, store, _) = fixture().await;
        approve_owner(&store).await;
        drop(store);
        for needs_store in [true, false] {
            let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
            let gate = gate(access, needs_store);
            let writer = gate.access.acquire_bootstrap_writer().await.unwrap();
            gate.admit(&arriving("stranger"), "stranger@corp.example")
                .await
                .unwrap();
            let refused = gate
                .admit(&arriving("owner-new"), "owner@corp.example")
                .await
                .unwrap_err();
            assert!(matches!(refused, AuthError::Server(_)), "{refused:?}");
            drop(writer);
        }
        let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
        gate(access, true)
            .admit(&arriving("owner-new"), "owner@corp.example")
            .await
            .unwrap();
    }

    /// Admission makes nobody an administrator; the store does, and takes it
    /// back.
    #[tokio::test]
    async fn the_store_knows_the_platform_administrators() {
        use crate::access::test_support::browser;
        let (directory, store, owner) = fixture().await;
        for (subject, role) in [
            ("member", crate::access::AllowedUserRole::Member),
            ("admin", crate::access::AllowedUserRole::Admin),
        ] {
            store
                .provision_allowlisted(
                    browser(subject),
                    format!("{subject}@corp.example"),
                    role,
                    crate::access::AllowlistAdmission::ConfiguredAdminEmail,
                )
                .await
                .unwrap();
        }
        let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
        let gate = gate(access, false);
        for (who, administrator) in [
            (owner.clone(), true),
            (browser("admin"), true),
            (browser("member"), false),
            (browser("stranger"), false),
            // The same subject at another login is somebody else.
            (arriving("owner-subject"), false),
        ] {
            assert_eq!(
                gate.is_administrator(&who).await.unwrap(),
                administrator,
                "{who:?}"
            );
        }
        store
            .execute_test_statement(
                "UPDATE platform_administrators SET status='revoked',revoked_at=11 WHERE principal_id='bootstrap-owner'",
            )
            .await
            .unwrap();
        assert!(!gate.is_administrator(&owner).await.unwrap());
    }

    #[tokio::test]
    async fn without_a_readable_store_nobody_is_called_an_administrator() {
        let blocked = AccessRuntime::blocked_for_test(AccessBlockedReason::Locked);
        let answer = gate(blocked, false).is_administrator(&arriving("x")).await;
        assert!(matches!(answer, Err(AuthError::Server(_))), "{answer:?}");
        // Before the owner exists there is nobody to ask about.
        let directory = crate::access::test_support::secure_tempdir();
        let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
        assert!(
            !gate(access, false)
                .is_administrator(&arriving("x"))
                .await
                .unwrap()
        );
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
