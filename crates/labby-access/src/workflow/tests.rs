use labby_auth::{Authenticator, VerifiedIdentity};

use super::*;

const ADMIN: &str = "owner@example.com";

fn secure_tempdir() -> tempfile::TempDir {
    super::super::test_support::secure_tempdir()
}

fn browser_identity(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

fn admin_scopes() -> Vec<String> {
    vec!["lab:read".into(), "lab:admin".into()]
}

fn caller<'a>(
    identity: &'a VerifiedIdentity,
    subject: &'a str,
    scopes: &'a [String],
    email: Option<&'a str>,
) -> OwnerBootstrapCaller<'a> {
    OwnerBootstrapCaller {
        via_session: true,
        subject,
        scopes,
        email,
        identity,
    }
}

async fn run(
    runtime: &AccessRuntime,
    identity: &VerifiedIdentity,
    subject: &str,
) -> Result<BootstrapOutcome, OwnerBootstrapError> {
    let scopes = admin_scopes();
    let admins = admins();
    bootstrap_owner(
        runtime,
        caller(identity, subject, &scopes, Some(ADMIN)),
        Some(&admins),
        "Local".into(),
        "Default".into(),
    )
    .await
}

fn admins() -> Vec<String> {
    vec!["second-admin@example.com".to_owned(), ADMIN.to_owned()]
}

#[test]
fn admission_requires_every_rule_and_hides_which_one_failed() {
    let identity = browser_identity("subject");
    let admin = admin_scopes();
    let admins = admins();
    let read = vec!["lab:read".to_owned()];
    let ok = caller(&identity, "subject", &admin, Some("OWNER@example.com"));
    assert_eq!(owner_bootstrap_admission(&ok, Some(&admins)), Ok(()));
    let second = caller(
        &identity,
        "subject",
        &admin,
        Some("second-admin@example.com"),
    );
    assert_eq!(owner_bootstrap_admission(&second, Some(&admins)), Ok(()));

    let bearer = VerifiedIdentity::external(
        Authenticator::OauthBearer,
        "https://accounts.google.com",
        "subject",
    )
    .unwrap();
    let local = VerifiedIdentity::local_credential(
        Authenticator::BrowserSession,
        "browser-local-credential",
    )
    .unwrap();
    let refused = [
        OwnerBootstrapCaller {
            via_session: false,
            ..ok
        },
        caller(&bearer, "subject", &admin, Some(ADMIN)),
        caller(&local, "subject", &admin, Some(ADMIN)),
        caller(&identity, "different-subject", &admin, Some(ADMIN)),
        caller(&identity, "subject", &read, Some(ADMIN)),
        caller(&identity, "subject", &admin, Some("colleague@example.com")),
        caller(&identity, "subject", &admin, None),
    ];
    for refused in refused {
        assert_eq!(
            owner_bootstrap_admission(&refused, Some(&admins)),
            Err(OwnerBootstrapError::IdentityNotEligible),
            "{refused:?}"
        );
    }
    assert_eq!(
        owner_bootstrap_admission(&ok, None),
        Err(OwnerBootstrapError::NotConfigured)
    );
}

#[tokio::test]
async fn browser_external_identity_creates_then_idempotently_reuses_owner() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let runtime = AccessRuntime::initialize(path).await;
    let identity = browser_identity("owner");

    assert_eq!(
        run(&runtime, &identity, "owner").await,
        Ok(BootstrapOutcome::Created)
    );
    assert_eq!(
        run(&runtime, &identity, "owner").await,
        Ok(BootstrapOutcome::AlreadyApplied)
    );
}

/// Otherwise the first owner, suspended before their second sign-in, could
/// come back with another account that has the same address.
#[tokio::test]
async fn an_owner_is_known_by_their_address_from_the_start() {
    let directory = secure_tempdir();
    let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
    run(&runtime, &browser_identity("owner"), "owner")
        .await
        .unwrap();
    let store = runtime.store().await.unwrap();
    store
        .execute_test_statement("UPDATE principal_links SET status='revoked'")
        .await
        .unwrap();
    assert_eq!(
        store
            .sign_in_refusal(browser_identity("owner-2"), ADMIN.into())
            .await
            .unwrap(),
        Some(crate::identity_move::MoveRefusal::Blocked)
    );
}

#[tokio::test]
async fn ineligible_callers_are_rejected_before_store_open() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let runtime = AccessRuntime::initialize(path.clone()).await;
    let bearer = VerifiedIdentity::external(
        Authenticator::OauthBearer,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    let local = VerifiedIdentity::local_credential(
        Authenticator::BrowserSession,
        "browser-local-credential",
    )
    .unwrap();
    let identity = browser_identity("owner");
    let scopes = admin_scopes();
    let admins = admins();

    for (identity, email) in [
        (&bearer, Some(ADMIN)),
        (&local, Some(ADMIN)),
        (&identity, Some("colleague@example.com")),
    ] {
        assert_eq!(
            bootstrap_owner(
                &runtime,
                caller(identity, "owner", &scopes, email),
                Some(&admins),
                "Local".into(),
                "Default".into(),
            )
            .await,
            Err(OwnerBootstrapError::IdentityNotEligible)
        );
    }
    assert!(!path.exists());
}

#[tokio::test]
async fn identity_or_configuration_drift_is_a_redacted_conflict() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let runtime = AccessRuntime::initialize(path).await;
    run(&runtime, &browser_identity("owner"), "owner")
        .await
        .unwrap();

    assert_eq!(
        run(&runtime, &browser_identity("other"), "other").await,
        Err(OwnerBootstrapError::Conflict)
    );
}

#[tokio::test]
async fn storage_errors_do_not_expose_paths_or_sqlite_details() {
    let directory = secure_tempdir();
    let missing_parent = directory
        .path()
        .join("missing-ancestor")
        .join("access")
        .join("access.db");

    let runtime = AccessRuntime::initialize(missing_parent.clone()).await;
    let error = run(&runtime, &browser_identity("owner"), "owner")
        .await
        .unwrap_err();
    assert_eq!(error, OwnerBootstrapError::Unavailable);
    assert!(
        !error
            .to_string()
            .contains(&missing_parent.display().to_string())
    );
    assert!(!error.to_string().to_ascii_lowercase().contains("sqlite"));
}
