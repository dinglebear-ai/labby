use labby_auth::AllowedUserRole;

use super::*;
use crate::AllowlistAdmission;
use crate::test_support::{browser, fixture, signed_in_at as at};

const OLD: &str = "https://accounts.google.com";
const NEW: &str = "https://login.example.test";

fn known(subject: &str, email: &str) -> KnownInboundIdentity {
    KnownInboundIdentity {
        issuer: OLD.into(),
        subject: subject.into(),
        email: email.into(),
        verified_at: 1,
    }
}

fn everyone(known: Vec<KnownInboundIdentity>) -> MoveRequest {
    MoveRequest {
        to_issuer: NEW.into(),
        known,
        arrived: Vec::new(),
        named: Vec::new(),
        skipped: Vec::new(),
    }
}

fn only_named(principal: &str, email: &str) -> MoveRequest {
    MoveRequest {
        named: vec![(principal.into(), email.into())],
        ..everyone(Vec::new())
    }
}

async fn join(store: &AccessStore, identity: VerifiedIdentity) -> AccessStoreResult<String> {
    // An address of its own, which no test signs in with.
    let PrincipalLink::External { subject, .. } = identity.principal_link() else {
        panic!("only people from a login join");
    };
    let email = format!("{subject}@joined.example");
    join_as(store, identity, &email).await
}

async fn join_as(
    store: &AccessStore,
    identity: VerifiedIdentity,
    email: &str,
) -> AccessStoreResult<String> {
    store
        .provision_allowlisted(
            identity.clone(),
            email.into(),
            AllowedUserRole::Member,
            AllowlistAdmission::ConfiguredAdminEmail,
        )
        .await?;
    principal(store, identity).await
}

async fn principal(store: &AccessStore, identity: VerifiedIdentity) -> AccessStoreResult<String> {
    Ok(store.session_authority(identity).await?.principal_id)
}

async fn sign_in(store: &AccessStore, subject: &str, email: &str) -> MoveOutcome {
    store
        .use_identity_move(at(NEW, subject), email.into())
        .await
        .unwrap()
}

async fn refusal(
    store: &AccessStore,
    identity: VerifiedIdentity,
    email: &str,
) -> Option<MoveRefusal> {
    store.sign_in_refusal(identity, email.into()).await.unwrap()
}

fn skipped(principal: &str) -> MoveRequest {
    MoveRequest {
        skipped: vec![principal.into()],
        ..everyone(Vec::new())
    }
}

async fn apply(store: &AccessStore, request: MoveRequest) -> MovePlan {
    store.approve_identity_moves(request, true).await.unwrap()
}

async fn count(store: &AccessStore, what: &'static str) -> i64 {
    store
        .with_connection(move |connection| {
            connection
                .query_row(&format!("SELECT count(*) FROM {what}"), [], |row| {
                    row.get(0)
                })
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap()
}

/// The owner and a member, both approved to move to the new login.
async fn approved() -> (tempfile::TempDir, AccessStore, String) {
    let (directory, store, _) = fixture().await;
    let member = join(&store, browser("ana-old")).await.unwrap();
    let plan = store
        .approve_identity_moves(
            everyone(vec![
                known("owner-subject", "owner@corp.example"),
                known("ana-old", "ana@corp.example"),
            ]),
            true,
        )
        .await
        .unwrap();
    assert_eq!(plan.moves.len(), 2);
    assert!(!plan.is_blocked());
    (directory, store, member)
}

#[tokio::test]
async fn people_keep_their_account_teams_and_rights_at_the_new_login() {
    let (directory, store, member) = approved().await;
    let before = store
        .session_authority(browser("owner-subject"))
        .await
        .unwrap();

    assert_eq!(
        sign_in(&store, "owner-new", "owner@corp.example").await,
        MoveOutcome::Linked
    );
    // The login may write the same address differently.
    assert_eq!(
        sign_in(&store, "ana-new", " Ana@Corp.example").await,
        MoveOutcome::Linked
    );

    let after = store.session_authority(at(NEW, "owner-new")).await.unwrap();
    assert_eq!(after.principal_id, "bootstrap-owner");
    assert!(after.platform_administrator);
    assert_eq!(after.teams, before.teams);
    assert_eq!(after.projects, before.projects);
    assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), member);
    // Joining again finds the account instead of making a second one.
    assert_eq!(join(&store, at(NEW, "ana-new")).await.unwrap(), member);
    assert_eq!(count(&store, "principals").await, 2);
    // The way back stays open and the store passes its integrity check.
    assert_eq!(principal(&store, browser("ana-old")).await.unwrap(), member);
    AccessStore::open_existing_current(directory.path().join("access.db"))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_address_nobody_approved_changes_nothing() {
    let (_directory, store, _) = approved().await;
    let audits = count(&store, "access_audit").await;
    assert_eq!(
        sign_in(&store, "stranger", "stranger@corp.example").await,
        MoveOutcome::NotExpected
    );
    // Approved for the new login only.
    assert_eq!(
        store
            .use_identity_move(
                at("https://other.example.test", "x"),
                "owner@corp.example".into()
            )
            .await
            .unwrap(),
        MoveOutcome::NotExpected
    );
    assert_eq!(count(&store, "access_audit").await, audits);
    assert_eq!(count(&store, "principal_links").await, 2);
}

#[tokio::test]
async fn a_dry_run_reports_the_same_plan_and_writes_nothing() {
    let (_directory, store, _) = fixture().await;
    let request = || everyone(vec![known("owner-subject", "owner@corp.example")]);
    let audits = count(&store, "access_audit").await;
    let dry = store
        .approve_identity_moves(request(), false)
        .await
        .unwrap();
    assert_eq!(count(&store, "access_audit").await, audits);
    assert_eq!(
        sign_in(&store, "owner-new", "owner@corp.example").await,
        MoveOutcome::NotExpected
    );
    let applied = store.approve_identity_moves(request(), true).await.unwrap();
    assert_eq!(dry, applied);
    assert_eq!(
        dry.moves,
        [PlannedMove {
            principal_id: "bootstrap-owner".into(),
            email: "owner@corp.example".into(),
            blocked: false,
            verified_at: Some(1),
        }]
    );
}

/// The old login's addresses are gone once its sign-ins ended, so a second
/// run must not call the people it already approved lost.
#[tokio::test]
async fn a_second_run_remembers_who_is_already_approved() {
    let (_directory, store, member) = approved().await;
    let again = store
        .approve_identity_moves(everyone(Vec::new()), true)
        .await
        .unwrap();
    assert_eq!(
        again,
        MovePlan {
            approved_earlier: vec!["bootstrap-owner".into(), member.clone()],
            ..MovePlan::default()
        }
    );
    // Nor does a run that still knows them change what was decided.
    let known_again = store
        .approve_identity_moves(everyone(vec![known("ana-old", "ana@corp.example")]), true)
        .await
        .unwrap();
    assert_eq!(known_again, again);
    assert_eq!(
        sign_in(&store, "owner-new", "owner@corp.example").await,
        MoveOutcome::Linked
    );
    // An approval for one login says nothing about another.
    let elsewhere = MoveRequest {
        to_issuer: "https://other.example.test".into(),
        ..everyone(Vec::new())
    };
    let plan = store
        .approve_identity_moves(elsewhere, false)
        .await
        .unwrap();
    assert_eq!(
        plan.without_address,
        ["bootstrap-owner".to_owned(), member.clone()]
    );
    // Nor does one that ran out.
    store
        .execute_test_statement(
            "UPDATE access_audit SET metadata_json=json_set(metadata_json,'$.expires_at',1)
                 WHERE action='access.identity_move.prepare'",
        )
        .await
        .unwrap();
    let plan = store
        .approve_identity_moves(everyone(Vec::new()), false)
        .await
        .unwrap();
    assert_eq!(plan.without_address, [member]);
}

/// A new login must not be a way around a suspension.
#[tokio::test]
async fn blocked_people_stay_blocked() {
    for block in [
        "UPDATE principals SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE principal_links SET status='revoked' WHERE link_id LIKE 'team-link-%'",
        // How the Team page suspends and removes people.
        "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE team_memberships SET status='revoked',revoked_at=1 WHERE principal_id LIKE 'team-member-%'",
    ] {
        for before_approval in [true, false] {
            let (_directory, store, _) = fixture().await;
            join(&store, browser("ana-old")).await.unwrap();
            if before_approval {
                store.execute_test_statement(block).await.unwrap();
            }
            let plan = store
                .approve_identity_moves(everyone(vec![known("ana-old", "ana@corp.example")]), true)
                .await
                .unwrap();
            assert_eq!(plan.moves[0].blocked, before_approval);
            if !before_approval {
                store.execute_test_statement(block).await.unwrap();
            }
            assert_eq!(
                sign_in(&store, "ana-new", "ana@corp.example").await,
                MoveOutcome::Linked
            );
            assert_eq!(
                refusal(&store, at(NEW, "ana-new"), "someone@corp.example").await,
                Some(MoveRefusal::Blocked),
                "{block}"
            );
            assert_eq!(count(&store, "principals").await, 2);
        }
    }
}

/// Give the person behind `ana-old` a second sign-in at the old login.
async fn also_signs_in_as_old(store: &AccessStore) {
    store
            .execute_test_statement(
                "INSERT INTO principal_links SELECT 'second',principal_id,'external',issuer,'ana-old-2',NULL,'active',1,1,1,1 FROM principal_links WHERE subject='ana-old'",
            )
            .await
            .unwrap();
}

async fn expire(store: &AccessStore) {
    store
        .execute_test_statement(
            "UPDATE access_audit SET metadata_json=json_set(metadata_json,'$.expires_at',1)
                 WHERE action='access.identity_move.prepare'",
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_expired_approval_refuses_until_it_is_given_again() {
    let (_directory, store, member) = approved().await;
    expire(&store).await;
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::Refused(MoveRefusal::Expired)
    );
    assert_eq!(count(&store, "principal_links").await, 2);
    store
        .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
        .await
        .unwrap();
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::Linked
    );
    // Once moved, the approval's age no longer matters.
    expire(&store).await;
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::AlreadyLinked
    );
}

#[tokio::test]
async fn an_approval_works_for_one_sign_in_only() {
    let (_directory, store, _) = approved().await;
    let outcomes: [_; 2] = tokio::join!(
        store.use_identity_move(at(NEW, "ana-new"), "ana@corp.example".into()),
        store.use_identity_move(at(NEW, "ana-second"), "ana@corp.example".into())
    )
    .into();
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Ok(MoveOutcome::Linked)))
            .count(),
        1,
        "{outcomes:?}"
    );
    assert_eq!(count(&store, "principal_links").await, 3);
    assert_eq!(
        sign_in(&store, "someone-else", "ana@corp.example").await,
        MoveOutcome::Refused(MoveRefusal::AlreadyUsed)
    );
    assert_eq!(count(&store, "principal_links").await, 3);
}

/// Someone who signed in before the operator approved their move already
/// got a new account. It gives way, unless it matters by now.
#[tokio::test]
async fn an_account_made_by_mistake_gives_way_to_the_approved_one() {
    for (state, outcome) in [
        ("", MoveOutcome::Linked),
        (
            "UPDATE team_memberships SET role='owner' WHERE principal_id LIKE 'team-member-%' AND role='member' AND principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
            MoveOutcome::KeptOwnAccount,
        ),
        (
            "UPDATE principals SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
            MoveOutcome::KeptOwnAccount,
        ),
        (
            "INSERT INTO platform_administrators SELECT principal_id,'active',1,principal_id,1,1,NULL FROM principal_links WHERE subject='ana-new'",
            MoveOutcome::KeptOwnAccount,
        ),
        (
            "UPDATE team_memberships SET created_by='bootstrap-owner' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
            MoveOutcome::KeptOwnAccount,
        ),
        (
            "UPDATE team_memberships SET role='admin' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
            MoveOutcome::KeptOwnAccount,
        ),
        (
            "INSERT INTO dev_container_owner_quotas SELECT 'personal',principal_id,1,1,1 FROM principal_links WHERE subject='ana-new'",
            MoveOutcome::KeptOwnAccount,
        ),
    ] {
        let (_directory, store, _) = fixture().await;
        let member = join(&store, browser("ana-old")).await.unwrap();
        let mistake = join(&store, at(NEW, "ana-new")).await.unwrap();
        assert_ne!(mistake, member);
        if !state.is_empty() {
            store.execute_test_statement(state).await.unwrap();
        }
        store
            .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
            .await
            .unwrap();
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            outcome,
            "{state}"
        );
        if outcome == MoveOutcome::Linked {
            assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), member);
            assert_eq!(count(&store, "principals WHERE status='disabled'").await, 1);
            assert_eq!(
                sign_in(&store, "ana-new", "ana@corp.example").await,
                MoveOutcome::AlreadyLinked
            );
        }
    }
}

#[tokio::test]
async fn an_owner_or_moved_person_never_takes_over_a_second_account() {
    let (_directory, store, member) = approved().await;
    sign_in(&store, "owner-new", "owner@corp.example").await;
    store
        .approve_identity_moves(only_named(&member, "both@corp.example"), true)
        .await
        .unwrap();
    assert_eq!(
        sign_in(&store, "owner-new", "both@corp.example").await,
        MoveOutcome::KeptOwnAccount
    );
    assert_eq!(
        principal(&store, at(NEW, "owner-new")).await.unwrap(),
        "bootstrap-owner"
    );
}

#[tokio::test]
async fn the_plan_names_everyone_who_would_be_lost() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    let plan = store
        .approve_identity_moves(
            everyone(vec![
                known("owner-subject", "owner@corp.example"),
                known("never-joined", "guest@corp.example"),
            ]),
            true,
        )
        .await
        .unwrap();
    assert_eq!(plan.without_address, [ana]);
    assert_eq!(plan.without_account, ["guest@corp.example"]);
    assert!(!plan.is_blocked());
}

#[tokio::test]
async fn an_address_two_accounts_claim_stops_the_move_until_it_is_settled() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    let audits = count(&store, "access_audit").await;
    let shared = || {
        everyone(vec![
            known("owner-subject", "shared@corp.example"),
            known("ana-old", "Shared@corp.example"),
        ])
    };
    let plan = store.approve_identity_moves(shared(), true).await.unwrap();
    assert!(plan.is_blocked());
    assert_eq!(
        plan.conflicts["shared@corp.example"],
        ["bootstrap-owner".to_owned(), ana.clone()]
    );
    let unknown = store
        .approve_identity_moves(only_named("nobody", "x@corp.example"), true)
        .await
        .unwrap();
    assert!(unknown.is_blocked());
    assert_eq!(unknown.unknown_principals, ["nobody"]);
    assert_eq!(count(&store, "access_audit").await, audits);

    let mut settled = shared();
    settled.named = vec![(ana.clone(), "ana@corp.example".into())];
    assert!(
        !store
            .approve_identity_moves(settled, true)
            .await
            .unwrap()
            .is_blocked()
    );
    sign_in(&store, "ana-new", "ana@corp.example").await;
    assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
}

#[tokio::test]
async fn a_later_run_replaces_what_was_approved_before() {
    let (_directory, store, member) = approved().await;
    store
        .approve_identity_moves(only_named(&member, "ana.b@corp.example"), true)
        .await
        .unwrap();
    assert_eq!(
        sign_in(&store, "x", "ana@corp.example").await,
        MoveOutcome::NotExpected
    );
    assert_eq!(
        sign_in(&store, "ana-new", "ana.b@corp.example").await,
        MoveOutcome::Linked
    );

    let (_directory, store, member) = approved().await;
    let mut skip = everyone(Vec::new());
    skip.skipped = vec![member];
    let plan = store.approve_identity_moves(skip, true).await.unwrap();
    assert_eq!(plan.moves, []);
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::NotExpected
    );
    // The owner's approval is untouched.
    assert_eq!(
        sign_in(&store, "owner-new", "owner@corp.example").await,
        MoveOutcome::Linked
    );
}

/// Claude and Codex accounts and chats are filed under the first subject.
#[tokio::test]
async fn the_first_subject_survives_several_moves_and_the_way_back() {
    let (_directory, store, member) = approved().await;
    let first = async |identity| store.first_subject(identity).await.unwrap();
    assert_eq!(first(browser("ana-old")).await, None);
    assert_eq!(first(at(NEW, "ana-new")).await, None);
    sign_in(&store, "ana-new", "ana@corp.example").await;
    assert_eq!(first(at(NEW, "ana-new")).await.as_deref(), Some("ana-old"));

    let third = "https://third.example.test";
    store
        .approve_identity_moves(
            MoveRequest {
                to_issuer: third.into(),
                known: vec![KnownInboundIdentity {
                    issuer: NEW.into(),
                    ..known("ana-new", "ana@corp.example")
                }],
                ..everyone(Vec::new())
            },
            true,
        )
        .await
        .unwrap();
    store
        .use_identity_move(at(third, "ana-3"), "ana@corp.example".into())
        .await
        .unwrap();
    assert_eq!(principal(&store, at(third, "ana-3")).await.unwrap(), member);
    assert_eq!(first(at(third, "ana-3")).await.as_deref(), Some("ana-old"));

    // Back at the first login: nothing to approve, and still the same person.
    let back = store
        .approve_identity_moves(
            MoveRequest {
                to_issuer: OLD.into(),
                known: vec![KnownInboundIdentity {
                    issuer: third.into(),
                    ..known("ana-3", "ana@corp.example")
                }],
                ..everyone(Vec::new())
            },
            true,
        )
        .await
        .unwrap();
    assert_eq!(back, MovePlan::default());
    assert_eq!(first(browser("ana-old")).await, None);
}

/// Suspended or removed, and nothing says at which address. Left alone they
/// would come back as somebody new.
#[tokio::test]
async fn a_blocked_person_without_an_address_stops_the_move() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            )
            .await
            .unwrap();
    let request = || everyone(vec![known("owner-subject", "owner@corp.example")]);
    let plan = store.approve_identity_moves(request(), true).await.unwrap();
    assert!(plan.is_blocked());
    assert_eq!(plan.blocked_without_address, [ana.clone()]);
    assert_eq!(plan.without_address, Vec::<String>::new());
    assert_eq!(
        sign_in(&store, "owner-new", "owner@corp.example").await,
        MoveOutcome::NotExpected
    );
    for settle in [true, false] {
        let mut request = request();
        if settle {
            request.skipped = vec![ana.clone()];
        }
        // A later run does not ask again.
        let plan = store.approve_identity_moves(request, true).await.unwrap();
        assert!(!plan.is_blocked(), "{plan:?}");
    }
}

/// Being out of one Team is not being out of Labby.
#[tokio::test]
async fn only_people_without_any_active_membership_are_refused() {
    let (_directory, store, _) = fixture().await;
    join(&store, browser("ana")).await.unwrap();
    let refused = async || refusal(&store, browser("ana"), "ana@corp.example").await;
    assert_eq!(refused().await, None);
    for (change, expected) in [
        (
            "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            Some(MoveRefusal::Blocked),
        ),
        (
            "INSERT INTO platform_administrators SELECT principal_id,'active',1,principal_id,1,1,NULL FROM principal_links WHERE subject='ana'",
            None,
        ),
        (
            "UPDATE platform_administrators SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            Some(MoveRefusal::Blocked),
        ),
        (
            "UPDATE team_memberships SET status='active' WHERE principal_id LIKE 'team-member-%'",
            None,
        ),
    ] {
        store.execute_test_statement(change).await.unwrap();
        assert_eq!(refused().await, expected, "{change}");
    }
    // Somebody new is no concern of this.
    assert_eq!(
        refusal(&store, at(NEW, "somebody"), "someone@corp.example").await,
        None
    );
}

/// A protected route admits people to a Project and to no Team.
#[tokio::test]
async fn people_known_by_a_project_alone_are_refused_once_it_ends() {
    let (_directory, store, _) = fixture().await;
    store
        .provision_team_member(
            at(NEW, "route"),
            "first@corp.example".into(),
            "bootstrap-default".into(),
        )
        .await
        .unwrap();
    let refused = async || refusal(&store, at(NEW, "route"), "route@corp.example").await;
    assert_eq!(refused().await, None);
    for (change, expected) in [
        (
            "UPDATE project_memberships SET status='disabled' WHERE principal_id LIKE 'team-member-%'",
            Some(MoveRefusal::Blocked),
        ),
        (
            "UPDATE project_memberships SET status='active' WHERE principal_id LIKE 'team-member-%'",
            None,
        ),
    ] {
        store.execute_test_statement(change).await.unwrap();
        assert_eq!(refused().await, expected, "{change}");
        let again = refusal(&store, at(NEW, "route-2"), "first@corp.example").await;
        assert_eq!(again, expected, "a second account: {change}");
    }
}

/// The old login's own record says which address a Viewer has.
#[tokio::test]
async fn a_viewer_admitted_by_their_domain_moves_by_address() {
    let (_directory, store, _) = fixture().await;
    store
        .provision_team_viewer(browser("vic-old"), "bootstrap-default".into())
        .await
        .unwrap();
    let viewer = principal(&store, browser("vic-old")).await.unwrap();
    let plan = apply(&store, everyone(vec![known("vic-old", "vic@corp.example")])).await;
    assert_eq!(plan.moves[0].principal_id, viewer);
    assert_eq!(
        sign_in(&store, "vic-new", "vic@corp.example").await,
        MoveOutcome::Linked
    );
    assert_eq!(principal(&store, at(NEW, "vic-new")).await.unwrap(), viewer);
}

/// Agent accounts are filed under the bare subject, so the same one from
/// another login would open somebody else's.
#[tokio::test]
async fn a_subject_that_belongs_to_somebody_at_another_login_is_refused() {
    let (_directory, store, _) = fixture().await;
    assert_eq!(
        refusal(&store, at(NEW, "owner-subject"), "someone@corp.example").await,
        Some(MoveRefusal::SubjectTaken)
    );
    // Unless it is that somebody.
    store
        .approve_identity_moves(
            everyone(vec![known("owner-subject", "owner@corp.example")]),
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        sign_in(&store, "owner-subject", "owner@corp.example").await,
        MoveOutcome::Linked
    );
    assert_eq!(
        refusal(&store, at(NEW, "owner-subject"), "someone@corp.example").await,
        None
    );
}

/// Removing an allowed person has to reach the account waiting for them. Once
/// they have it, their sign-in says who they are and an old address does not.
#[tokio::test]
async fn removing_an_address_reaches_only_the_account_that_waits_for_it() {
    for signed_in in [false, true] {
        let (_directory, store, _) = approved().await;
        if signed_in {
            sign_in(&store, "ana-new", "ana@corp.example").await;
        }
        for (address, reached) in [
            ("guest@corp.example", false),
            ("Ana@corp.example", !signed_in),
        ] {
            let outcome = store
                .revoke_moving(NEW.into(), address.into(), "fp".into())
                .await
                .unwrap();
            assert_eq!(outcome.team_membership, reached);
            assert_eq!(outcome.project_membership, reached);
        }
        sign_in(&store, "ana-new", "ana@corp.example").await;
        assert_eq!(
            refusal(&store, at(NEW, "ana-new"), "ana@corp.example").await,
            (!signed_in).then_some(MoveRefusal::Blocked)
        );
    }
}

/// A wrong address gave the account to somebody else, who is signed in.
#[tokio::test]
async fn a_used_wrong_approval_can_be_put_right() {
    for joined_before in [false, true] {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        let own = if joined_before {
            Some(join(&store, at(NEW, "ben-new")).await.unwrap())
        } else {
            None
        };
        store
            .approve_identity_moves(only_named(&ana, "ben@corp.example"), true)
            .await
            .unwrap();
        assert_eq!(
            sign_in(&store, "ben-new", "ben@corp.example").await,
            MoveOutcome::Linked
        );
        assert_eq!(principal(&store, at(NEW, "ben-new")).await.unwrap(), ana);

        let right = || only_named(&ana, "ana@corp.example");
        let dry = store.approve_identity_moves(right(), false).await.unwrap();
        assert_eq!(dry.taken_back, [ana.clone()]);
        assert_eq!(principal(&store, at(NEW, "ben-new")).await.unwrap(), ana);
        let plan = store.approve_identity_moves(right(), true).await.unwrap();
        assert_eq!(plan, dry);
        assert_eq!(plan.signed_out, ["ben-new"]);

        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Linked
        );
        assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
        // The other person gets what was theirs and nothing of hers.
        assert_eq!(
            sign_in(&store, "ben-new", "ben@corp.example").await,
            MoveOutcome::NotExpected
        );
        assert_eq!(
            refusal(&store, at(NEW, "ben-new"), "someone@corp.example").await,
            None
        );
        let ben = join(&store, at(NEW, "ben-new")).await.unwrap();
        assert_ne!(ben, ana);
        if let Some(own) = own {
            assert_eq!(ben, own);
        }
        assert_eq!(store.first_subject(at(NEW, "ben-new")).await.unwrap(), None);
        // Running it once more finds nothing left to put right.
        let again = store.approve_identity_moves(right(), true).await.unwrap();
        assert!(again.taken_back.is_empty(), "{again:?}");
    }
}

#[tokio::test]
async fn leaving_someone_behind_takes_back_what_a_move_gave() {
    let (_directory, store, member) = approved().await;
    sign_in(&store, "ana-new", "ana@corp.example").await;
    let skip = MoveRequest {
        skipped: vec![member.clone()],
        ..everyone(Vec::new())
    };
    let plan = store.approve_identity_moves(skip, true).await.unwrap();
    assert_eq!(plan.taken_back, [member.clone()]);
    assert_ne!(join(&store, at(NEW, "ana-new")).await.unwrap(), member);
    assert_eq!(principal(&store, browser("ana-old")).await.unwrap(), member);
}

/// A sign-in a person already had at that login is theirs, whatever address
/// an approval named.
#[tokio::test]
async fn going_back_to_an_earlier_login_never_costs_the_link_there() {
    let (_directory, store, member) = approved().await;
    sign_in(&store, "ana-new", "ana@corp.example").await;
    let back = |email: &str| MoveRequest {
        to_issuer: OLD.into(),
        ..only_named(&member, email)
    };
    for email in ["ana@corp.example", "other@corp.example"] {
        let plan = store
            .approve_identity_moves(back(email), true)
            .await
            .unwrap();
        assert!(plan.taken_back.is_empty(), "{plan:?}");
        assert_eq!(
            store
                .use_identity_move(browser("ana-old"), email.into())
                .await
                .unwrap(),
            MoveOutcome::AlreadyLinked
        );
        assert_eq!(principal(&store, browser("ana-old")).await.unwrap(), member);
        assert_eq!(
            store
                .first_subject(browser("ana-old"))
                .await
                .unwrap()
                .as_deref()
                .unwrap_or("ana-old"),
            "ana-old"
        );
    }
}

/// Someone who has two separate sign-ins filed work under each.
#[tokio::test]
async fn an_approval_for_a_known_sign_in_changes_nothing_about_its_work() {
    let (_directory, store, member) = approved().await;
    store
            .execute_test_statement(
                "INSERT INTO principal_links SELECT 'second',principal_id,'external','https://login.example.test','ana-own',NULL,'active',1,1,1,1 FROM principal_links WHERE subject='ana-old'",
            )
            .await
            .unwrap();
    store
        .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
        .await
        .unwrap();
    assert_eq!(
        sign_in(&store, "ana-own", "ana@corp.example").await,
        MoveOutcome::AlreadyLinked
    );
    let first = store.first_subject(at(NEW, "ana-own")).await.unwrap();
    assert_eq!(first.as_deref().unwrap_or("ana-own"), "ana-own");
}

/// The address moved on to a new colleague, who never got an account.
#[tokio::test]
async fn an_address_two_people_had_is_never_guessed() {
    let (_directory, store, _) = fixture().await;
    let request = || {
        everyone(vec![
            known("owner-subject", "shared@corp.example"),
            known("without-account", "shared@corp.example"),
        ])
    };
    let plan = store.approve_identity_moves(request(), true).await.unwrap();
    assert!(plan.is_blocked());
    assert_eq!(plan.conflicts["shared@corp.example"], ["bootstrap-owner"]);
    let mut named = request();
    named.named = vec![("bootstrap-owner".into(), "shared@corp.example".into())];
    let plan = store.approve_identity_moves(named, true).await.unwrap();
    assert!(!plan.is_blocked());
    assert_eq!(plan.moves[0].verified_at, None);
}

/// One run after another must not quietly hand an address to someone else.
#[tokio::test]
async fn an_address_an_earlier_run_gave_away_is_a_conflict() {
    for used in [false, true] {
        let (_directory, store, member) = approved().await;
        if used {
            sign_in(&store, "ana-new", "ana@corp.example").await;
        }
        let plan = store
            .approve_identity_moves(only_named("bootstrap-owner", "ana@corp.example"), true)
            .await
            .unwrap();
        assert_eq!(
            plan.conflicts["ana@corp.example"],
            ["bootstrap-owner".to_owned(), member.clone()]
        );
        let mut settled = only_named("bootstrap-owner", "ana@corp.example");
        settled.skipped = vec![member];
        let plan = store.approve_identity_moves(settled, true).await.unwrap();
        assert!(!plan.is_blocked(), "{plan:?}");
    }
}

/// People who are signed in already keep what they have until their next
/// sign-in, so that has to come.
#[tokio::test]
async fn people_who_already_arrived_are_signed_out_or_reported() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    join(&store, at(NEW, "ana-new")).await.unwrap();
    let request = || MoveRequest {
        arrived: vec![KnownInboundIdentity {
            issuer: NEW.into(),
            ..known("ana-new", "ana@corp.example")
        }],
        ..only_named(&ana, "ana@corp.example")
    };
    let plan = store
        .approve_identity_moves(request(), false)
        .await
        .unwrap();
    assert!(!plan.is_blocked());
    assert_eq!(plan.signed_out, ["ana-new"]);
    store
            .execute_test_statement(
                "UPDATE team_memberships SET role='owner' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
            )
            .await
            .unwrap();
    let plan = store.approve_identity_moves(request(), true).await.unwrap();
    assert!(plan.is_blocked());
    assert_eq!(plan.conflicts["ana@corp.example"].len(), 2);
}

/// What an approval says never locks out someone who has an account.
#[tokio::test]
async fn an_established_person_is_let_in_as_themselves() {
    let (_directory, store, member) = approved().await;
    let own = join(&store, at(NEW, "ben-new")).await.unwrap();
    expire(&store).await;
    assert_eq!(
        sign_in(&store, "ben-new", "ana@corp.example").await,
        MoveOutcome::KeptOwnAccount
    );
    store
        .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
        .await
        .unwrap();
    sign_in(&store, "ana-new", "ana@corp.example").await;
    assert_eq!(
        sign_in(&store, "ben-new", "ana@corp.example").await,
        MoveOutcome::KeptOwnAccount
    );
    assert_eq!(principal(&store, at(NEW, "ben-new")).await.unwrap(), own);
}

/// The same command again, say to add one more person, must not let a second
/// sign-in with the address in, and must not hide who has to go.
#[tokio::test]
async fn approving_the_same_address_again_changes_nothing() {
    let (_directory, store, member) = approved().await;
    sign_in(&store, "ben-new", "ana@corp.example").await;
    let audits = count(&store, "access_audit").await;
    let again = apply(&store, only_named(&member, "Ana@corp.example")).await;
    assert_eq!(again.moves, []);
    assert_eq!(again.taken_back, Vec::<String>::new());
    assert!(again.approved_earlier.contains(&member), "{again:?}");
    assert_eq!(count(&store, "access_audit").await, audits);
    assert_eq!(
        sign_in(&store, "someone-else", "ana@corp.example").await,
        MoveOutcome::Refused(MoveRefusal::AlreadyUsed)
    );
    sign_in(&store, "ben-new", "ana@corp.example").await;
    let right = apply(&store, only_named(&member, "ana.b@corp.example")).await;
    assert_eq!(right.taken_back, [member.clone()]);
    assert_eq!(right.signed_out, ["ben-new"]);
}

/// The owner arrived before their move was approved and already made
/// something, so the operator has to say which account to keep.
#[tokio::test]
async fn an_account_made_at_the_new_login_can_be_left_behind() {
    let (_directory, store, _) = fixture().await;
    let new = join(&store, at(NEW, "owner-new")).await.unwrap();
    store
            .execute_test_statement(
                "INSERT INTO dev_container_owner_quotas SELECT 'personal',principal_id,1,1,1 FROM principal_links WHERE subject='owner-new'",
            )
            .await
            .unwrap();
    let request = || MoveRequest {
        arrived: vec![KnownInboundIdentity {
            issuer: NEW.into(),
            ..known("owner-new", "owner@corp.example")
        }],
        ..only_named("bootstrap-owner", "owner@corp.example")
    };
    let plan = apply(&store, request()).await;
    assert_eq!(
        plan.conflicts["owner@corp.example"],
        ["bootstrap-owner".to_owned(), new.clone()]
    );
    let settled = MoveRequest {
        skipped: vec![new.clone()],
        ..request()
    };
    let plan = apply(&store, settled).await;
    assert!(!plan.is_blocked(), "{plan:?}");
    assert_eq!(plan.signed_out, ["owner-new"]);
    assert_eq!(
        sign_in(&store, "owner-new", "owner@corp.example").await,
        MoveOutcome::Linked
    );
    assert_eq!(
        principal(&store, at(NEW, "owner-new")).await.unwrap(),
        "bootstrap-owner"
    );
    // Undone, the other account is back as it was.
    apply(&store, skipped("bootstrap-owner")).await;
    assert_eq!(principal(&store, at(NEW, "owner-new")).await.unwrap(), new);
}

/// Usually the administrator tries a new login first, and is admitted there
/// as an administrator before their own account was approved.
#[tokio::test]
async fn an_administrators_account_made_by_mistake_gives_way_to_their_own() {
    let (_directory, store, _) = fixture().await;
    store
        .provision_allowlisted(
            at(NEW, "owner-new"),
            "owner@corp.example".into(),
            AllowedUserRole::Admin,
            AllowlistAdmission::ConfiguredAdminEmail,
        )
        .await
        .unwrap();
    let request = MoveRequest {
        arrived: vec![KnownInboundIdentity {
            issuer: NEW.into(),
            ..known("owner-new", "owner@corp.example")
        }],
        ..only_named("bootstrap-owner", "owner@corp.example")
    };
    let plan = apply(&store, request).await;
    assert!(!plan.is_blocked(), "{plan:?}");
    assert_eq!(plan.signed_out, ["owner-new"]);
    assert_eq!(
        sign_in(&store, "owner-new", "owner@corp.example").await,
        MoveOutcome::Linked
    );
    assert_eq!(
        principal(&store, at(NEW, "owner-new")).await.unwrap(),
        "bootstrap-owner"
    );
}

/// Whoever suspended the replaced account meant it.
#[tokio::test]
async fn taking_a_move_back_does_not_lift_a_suspension() {
    for (status, after) in [
        ("disabled", None),
        ("suspended", Some(MoveRefusal::Blocked)),
    ] {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        join(&store, at(NEW, "ben-new")).await.unwrap();
        apply(&store, only_named(&ana, "ben@corp.example")).await;
        sign_in(&store, "ben-new", "ben@corp.example").await;
        store
            .execute_test_statement(match status {
                "suspended" => "UPDATE principals SET status='suspended' WHERE status='disabled'",
                _ => "SELECT 1",
            })
            .await
            .unwrap();
        apply(&store, only_named(&ana, "ana@corp.example")).await;
        assert_eq!(
            refusal(&store, at(NEW, "ben-new"), "ben@corp.example").await,
            after,
            "{status}"
        );
    }
}

/// Taking back a move in the middle must not cut people off from what is
/// filed under their first sign-in, nor break the logins that came later.
#[tokio::test]
async fn a_move_taken_back_leaves_the_later_ones_whole() {
    let (_directory, store, member) = approved().await;
    sign_in(&store, "ana-new", "ana@corp.example").await;
    let third = "https://third.example.test";
    let to_third = || MoveRequest {
        to_issuer: third.into(),
        ..everyone(vec![KnownInboundIdentity {
            issuer: NEW.into(),
            ..known("ana-new", "ana@corp.example")
        }])
    };
    apply(&store, to_third()).await;
    store
        .use_identity_move(at(third, "ana-3"), "ana@corp.example".into())
        .await
        .unwrap();

    let back = apply(&store, only_named(&member, "ana.b@corp.example")).await;
    assert_eq!(back.taken_back, [member.clone()]);
    sign_in(&store, "ana-newer", "ana.b@corp.example").await;
    for identity in [at(third, "ana-3"), at(NEW, "ana-newer")] {
        assert_eq!(
            store.first_subject(identity).await.unwrap().as_deref(),
            Some("ana-old")
        );
    }
    store
        .use_identity_move(at(third, "ana-3"), "ana@corp.example".into())
        .await
        .unwrap();
    apply(&store, to_third()).await;
}

const SUSPEND_MEMBERS: &str =
    "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'";

/// Where anyone can have an account, making another one is no way back in.
#[tokio::test]
async fn a_suspended_person_does_not_get_in_with_a_second_sign_in() {
    let (_directory, store, _) = fixture().await;
    join(&store, at(NEW, "ana")).await.unwrap();
    assert_eq!(
        refusal(&store, at(NEW, "ana"), "ana@corp.example").await,
        None
    );
    assert_eq!(
        refusal(&store, at(NEW, "ana-2"), "ana@corp.example").await,
        None
    );
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    for (address, expected) in [
        ("ana@corp.example", Some(MoveRefusal::Blocked)),
        ("Ana+again@corp.example", Some(MoveRefusal::Blocked)),
        ("anabel@corp.example", None),
    ] {
        assert_eq!(
            refusal(&store, at(NEW, "ana-2"), address).await,
            expected,
            "{address}"
        );
    }
}

/// The address went to a new colleague, and only the operator can know.
#[tokio::test]
async fn leaving_a_suspended_account_behind_frees_its_address() {
    let (_directory, store, _) = fixture().await;
    let carl = join(&store, at(NEW, "carl")).await.unwrap();
    refusal(&store, at(NEW, "carl"), "carl@corp.example").await;
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    let hire = async || refusal(&store, at(NEW, "hire"), "carl@corp.example").await;
    assert_eq!(hire().await, Some(MoveRefusal::Blocked));
    let plan = apply(&store, skipped(&carl)).await;
    assert!(!plan.is_blocked(), "{plan:?}");
    assert_eq!(hire().await, None);
    // The account itself stays suspended.
    assert_eq!(
        refusal(&store, at(NEW, "carl"), "carl@corp.example").await,
        Some(MoveRefusal::Blocked)
    );
}

/// Nor is leaving them behind a way back in for those a move brought here.
#[tokio::test]
async fn a_suspended_account_left_behind_keeps_its_sign_in() {
    for joined_before in [false, true] {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        if joined_before {
            join(&store, at(NEW, "ana-new")).await.unwrap();
        }
        apply(&store, only_named(&ana, "ana@corp.example")).await;
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Linked
        );
        refusal(&store, at(NEW, "ana-new"), "ana@corp.example").await;
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        let plan = apply(&store, skipped(&ana)).await;
        assert_eq!(plan.taken_back, Vec::<String>::new());
        assert_eq!(
            refusal(&store, at(NEW, "ana-new"), "ana@corp.example").await,
            Some(MoveRefusal::Blocked),
            "{joined_before}"
        );
        assert_eq!(
            refusal(&store, at(NEW, "hire"), "ana@corp.example").await,
            None
        );
    }
}

/// Going back to an earlier login, both of a person's sign-ins count.
#[tokio::test]
async fn leaving_a_suspended_account_behind_frees_its_address_at_an_earlier_login() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, at(NEW, "ana")).await.unwrap();
    refusal(&store, at(NEW, "ana"), "ana@corp.example").await;
    store
            .execute_test_statement(
                "INSERT INTO principal_links SELECT 'identity-move:9:0',principal_id,'external','https://other.example.test','ana-other',NULL,'active',1,1,1,1 FROM principal_links WHERE subject='ana'",
            )
            .await
            .unwrap();
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    apply(&store, skipped(&ana)).await;
    assert_eq!(
        refusal(&store, at(NEW, "hire"), "ana@corp.example").await,
        None
    );
}

/// The account they are left behind with is no way into somebody else's.
#[tokio::test]
async fn a_suspended_person_does_not_take_what_their_old_address_gets() {
    let (_directory, store, _) = fixture().await;
    let hire = join(&store, browser("hire-old")).await.unwrap();
    let ana = join(&store, at(NEW, "ana")).await.unwrap();
    store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana')",
            )
            .await
            .unwrap();
    let request = MoveRequest {
        skipped: vec![ana.clone()],
        ..only_named(&hire, "ana@corp.example")
    };
    assert!(!apply(&store, request).await.is_blocked());
    assert_eq!(
        sign_in(&store, "ana", "ana@corp.example").await,
        MoveOutcome::KeptOwnAccount
    );
    assert_eq!(
        refusal(&store, at(NEW, "ana"), "ana@corp.example").await,
        Some(MoveRefusal::Blocked)
    );
    assert_eq!(
        sign_in(&store, "hire-new", "ana@corp.example").await,
        MoveOutcome::Linked
    );
}

/// The approved address stands for the mailbox, before and after its use.
#[tokio::test]
async fn a_suspended_person_does_not_get_in_with_a_form_of_the_approved_address() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    apply(&store, only_named(&ana, "ana+work@corp.example")).await;
    let other = async || refusal(&store, at(NEW, "other"), "Ana+2@corp.example").await;
    assert_eq!(other().await, Some(MoveRefusal::Blocked));
    assert_eq!(
        sign_in(&store, "ana-new", "ana+work@corp.example").await,
        MoveOutcome::Linked
    );
    assert_eq!(other().await, Some(MoveRefusal::Blocked));
    // A later decision replaces it.
    apply(&store, only_named(&ana, "ana.b@corp.example")).await;
    assert_eq!(other().await, None);
}

/// Being refused is a sign-in too.
#[tokio::test]
async fn a_refused_person_is_known_by_the_address_they_came_with() {
    let (_directory, store, _) = fixture().await;
    join(&store, at(NEW, "ana")).await.unwrap();
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    for subject in ["ana", "ana-2"] {
        assert_eq!(
            refusal(&store, at(NEW, subject), "ana@corp.example").await,
            Some(MoveRefusal::Blocked),
            "{subject}"
        );
    }
}

/// Somebody suspended before they signed in a second time.
#[tokio::test]
async fn an_account_is_known_by_its_address_from_the_start() {
    let (_directory, store, _) = fixture().await;
    join_as(&store, at(NEW, "ana"), "ana@corp.example")
        .await
        .unwrap();
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    assert_eq!(
        refusal(&store, at(NEW, "ana-2"), "ana@corp.example").await,
        Some(MoveRefusal::Blocked)
    );
}

/// Upstream credentials and agent accounts are filed under the bare subject.
#[tokio::test]
async fn a_move_never_links_a_subject_that_is_somebody_elses() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    apply(&store, only_named(&ana, "ana@corp.example")).await;
    assert_eq!(
        sign_in(&store, "owner-subject", "ana@corp.example").await,
        MoveOutcome::Refused(MoveRefusal::SubjectTaken)
    );
    // The approval is not used up.
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::Linked
    );
}

/// What was noted about a sign-in goes with it to the approved account.
#[tokio::test]
async fn an_address_noted_before_a_move_follows_the_person() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    join(&store, at(NEW, "ana-new")).await.unwrap();
    refusal(&store, at(NEW, "ana-new"), "ana.b@corp.example").await;
    apply(&store, only_named(&ana, "ana@corp.example")).await;
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::Linked
    );
    let other = async || refusal(&store, at(NEW, "other"), "ana.b@corp.example").await;
    assert_eq!(other().await, None);
    store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-old')",
            )
            .await
            .unwrap();
    assert_eq!(other().await, Some(MoveRefusal::Blocked));
}

/// The operator saw that this account has no address and went on, so what
/// happens to it later is no reason to keep everybody else out.
#[tokio::test]
async fn an_account_the_operator_let_go_closes_the_login_to_nobody() {
    let (_directory, store, _) = fixture().await;
    let ben = join(&store, browser("ben-old")).await.unwrap();
    let listed = ["bootstrap-owner".to_owned(), ben];
    let plan = apply(&store, everyone(Vec::new())).await;
    assert_eq!(plan.without_address, listed);
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    assert_eq!(
        refusal(&store, at(NEW, "new"), "new@corp.example").await,
        None
    );
    // They can still be named, so they are still listed.
    let plan = apply(&store, everyone(Vec::new())).await;
    assert!(!plan.is_blocked(), "{plan:?}");
    assert_eq!(plan.without_address, listed);
}

/// A gateway can come up with a new login without anybody running the move,
/// and then nothing connects a suspended person to who arrives.
#[tokio::test]
async fn newcomers_wait_until_suspended_people_of_the_old_login_are_decided() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    let ben = join(&store, at(NEW, "ben")).await.unwrap();
    let newcomer = async || refusal(&store, at(NEW, "new"), "new@corp.example").await;
    assert_eq!(newcomer().await, None);
    store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-old')",
            )
            .await
            .unwrap();
    assert_eq!(newcomer().await, Some(MoveRefusal::Undecided));
    // Nobody who has an account here is affected.
    assert_eq!(
        refusal(&store, at(NEW, "ben"), "ben@corp.example").await,
        None
    );

    // The command says who it is about, also when the login is in use.
    let plan = apply(&store, everyone(Vec::new())).await;
    assert_eq!(plan.blocked_without_address, [ana.clone()]);
    assert_eq!(plan.without_address, ["bootstrap-owner"]);
    assert!(!plan.without_address.contains(&ben));
    apply(&store, only_named(&ana, "ana@corp.example")).await;
    assert_eq!(newcomer().await, None);
    // An approval that ran out still refuses that address, so it is still
    // a decision.
    expire(&store).await;
    assert_eq!(newcomer().await, None);
    assert!(!apply(&store, everyone(Vec::new())).await.is_blocked());
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::Refused(MoveRefusal::Expired)
    );
}

/// What a later run says about one login is not about another, or somebody
/// suspended could come back as new at the login they were expected at.
#[tokio::test]
async fn a_decision_for_one_login_leaves_the_others_as_they_were() {
    let (_directory, store, member) = approved().await;
    store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
    let elsewhere = || MoveRequest {
        to_issuer: "https://third.example.test".into(),
        ..only_named(&member, "ana@corp.example")
    };
    assert!(!apply(&store, elsewhere()).await.is_blocked());
    let left_behind = MoveRequest {
        named: Vec::new(),
        skipped: vec![member.clone()],
        ..elsewhere()
    };
    apply(&store, left_behind).await;
    assert_eq!(
        refusal(&store, at(NEW, "other"), "ana@corp.example").await,
        Some(MoveRefusal::Blocked)
    );
    assert_eq!(
        sign_in(&store, "ana-new", "ana@corp.example").await,
        MoveOutcome::Linked
    );
}

/// Both addresses of a person with two old sign-ins are approved. Once the
/// operator says which is theirs, the other opens nothing and locks nobody
/// out.
#[tokio::test]
async fn naming_the_address_somebody_came_with_ends_their_other_approvals() {
    for other_used in [false, true] {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        also_signs_in_as_old(&store).await;
        let both = everyone(vec![
            known("ana-old", "ana@corp.example"),
            known("ana-old-2", "old@corp.example"),
        ]);
        assert_eq!(apply(&store, both).await.moves.len(), 2);
        sign_in(&store, "ana-new", "ana@corp.example").await;
        if other_used {
            assert_eq!(
                sign_in(&store, "ben-new", "old@corp.example").await,
                MoveOutcome::Linked
            );
        }
        let right = || only_named(&ana, "ana@corp.example");
        let plan = apply(&store, right()).await;
        assert_eq!(plan.taken_back.len(), usize::from(other_used), "{plan:?}");
        assert_eq!(
            sign_in(&store, "ben-new", "old@corp.example").await,
            MoveOutcome::NotExpected
        );
        assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
        assert_eq!(
            sign_in(&store, "someone-else", "ana@corp.example").await,
            MoveOutcome::Refused(MoveRefusal::AlreadyUsed)
        );
        // Every run also lists the owner, whose address nobody knows.
        let decisions = async || {
            count(
                &store,
                "access_audit WHERE action='access.identity_move.prepare'",
            )
            .await
        };
        let audits = decisions().await;
        apply(&store, right()).await;
        assert_eq!(decisions().await, audits);
    }
}

/// One person, two old sign-ins, one address: the latest usable one moves.
#[tokio::test]
async fn two_sign_ins_with_one_address_make_one_move() {
    let (_directory, store, _) = fixture().await;
    let ana = join(&store, browser("ana-old")).await.unwrap();
    also_signs_in_as_old(&store).await;
    let mut later = known("ana-old-2", "ana@corp.example");
    later.verified_at = 2;
    let plan = apply(
        &store,
        everyone(vec![later, known("ana-old", "ana@corp.example")]),
    )
    .await;
    assert_eq!(plan.moves.len(), 1, "{plan:?}");
    assert_eq!(plan.moves[0].verified_at, Some(2));
    sign_in(&store, "ana-new", "ana@corp.example").await;
    assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
    assert_eq!(
        store
            .first_subject(at(NEW, "ana-new"))
            .await
            .unwrap()
            .as_deref(),
        Some("ana-old-2")
    );
}

#[tokio::test]
async fn an_approval_lasts_thirty_days() {
    let (_directory, store, _) = approved().await;
    assert_eq!(
        count(
            &store,
            "access_audit WHERE action='access.identity_move.prepare'
                   AND metadata_json->>'$.expires_at'-occurred_at=2592000"
        )
        .await,
        2
    );
}
