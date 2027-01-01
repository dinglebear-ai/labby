//! Protected store-backed caller fixtures shared by product domain tests.

pub mod logs;

pub use super::artifact_distribution::tests::revoked_mirrors;
pub use super::credential_verifier::tests::{checked_credential, wire_credential};
use crate::{AccessStore, BootstrapOwnerInput};
use labby_auth::{Authenticator, VerifiedIdentity};

pub fn secure_tempdir() -> tempfile::TempDir {
    let base = std::env::current_dir().expect("resolve the test working directory");
    let directory = tempfile::Builder::new()
        .prefix("labby-access-test-")
        .tempdir_in(base)
        .expect("create an access fixture outside the symlinked macOS temporary directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
            .expect("restrict access fixture permissions");
    }
    #[cfg(windows)]
    {
        // The journal contract checks both ownership and a private directory
        // ACL. A workspace TempDir otherwise inherits the runner's broad ACL.
        let handle = labby_winjob::fs::open_directory(directory.path())
            .expect("open the owned access fixture directory");
        labby_winjob::fs::harden_private_directory_dacl(directory.path(), &handle)
            .expect("restrict access fixture ACL");
        labby_winjob::fs::set_created_owner(directory.path(), &handle, true)
            .expect("set the access fixture owner to the current SID");
        labby_winjob::fs::verify_private_directory_dacl(&handle)
            .expect("verify the access fixture directory is private");
    }
    directory
}

pub fn browser(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

/// Someone who signed in at any OpenID Connect login.
pub fn signed_in_at(issuer: &str, subject: &str) -> VerifiedIdentity {
    let config = labby_auth::config::AuthConfig {
        mode: labby_auth::config::AuthMode::OAuth,
        inbound_provider: Some(labby_auth::config::InboundProviderKind::Oidc),
        oidc: Some(labby_auth::config::OidcConfig {
            issuer_url: issuer.parse().unwrap(),
            client_id: "labby".into(),
        }),
        ..Default::default()
    };
    labby_auth::verified_browser_session_identity(issuer, subject, &config).unwrap()
}

/// Open a fresh access store with one bootstrapped owner (a platform admin
/// whose personal owner scope is `personal/bootstrap-owner`).
pub async fn fixture() -> (tempfile::TempDir, AccessStore, VerifiedIdentity) {
    let directory = secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let owner = browser("owner-subject");
    store
        .bootstrap_owner(BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap())
        .await
        .unwrap();
    (directory, store, owner)
}

/// Someone else with a place of their own, who signs in with Google as `eli`.
pub async fn add_eli(runtime: &super::AccessRuntime) {
    let store = runtime.store().await.unwrap();
    store
        .execute_test_statement(
            "INSERT INTO principals VALUES('eli','bootstrap-local','user','active',NULL,1,1);
             INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('eli-link','eli','external','https://accounts.google.com','eli',NULL,'active',1,1,1,1)",
        )
        .await
        .unwrap();
}
