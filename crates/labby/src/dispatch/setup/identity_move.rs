//! `labby auth identity move`: approve, with the gateway stopped, that people
//! keep their accounts at the login the settings now select. Never an HTTP or
//! MCP action.
use std::collections::BTreeSet;

use anyhow::Context as _;
use labby_auth::config::{AuthConfig, AuthMode};
use labby_auth::sqlite::SqliteStore;
use serde::Serialize;

use crate::access::AccessStore;
use crate::access::identity_move::{MovePlan, MoveRequest};
use crate::installation::{InstallationLifecycleLock, InstallationPaths};

#[derive(Debug, Default)]
pub(crate) struct MoveOptions {
    /// Without it the report only says what would happen.
    pub confirm: bool,
    pub named: Vec<(String, String)>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct MoveReport {
    pub from_issuer: String,
    pub to_issuer: String,
    /// Whether anything was written.
    pub applied: bool,
    /// Whether the change of login ends (or ended) everyone's sign-in.
    pub ends_sign_ins: bool,
    pub sign_ins_ended: u64,
    #[serde(flatten)]
    pub plan: MovePlan,
}

pub(crate) async fn run(options: MoveOptions) -> anyhow::Result<MoveReport> {
    let paths = InstallationPaths::resolve()?;
    let _lease = InstallationLifecycleLock::acquire_offline(&paths)
        .context("stop the gateway before moving identities")?;
    let settings = crate::config::load_toml(&crate::config::toml_candidates()?)?;
    let auth = crate::config::resolve_auth_for_config(&settings)?;
    move_identities(&paths, &auth, options).await
}

async fn move_identities(
    paths: &InstallationPaths,
    auth: &AuthConfig,
    options: MoveOptions,
) -> anyhow::Result<MoveReport> {
    anyhow::ensure!(
        matches!(auth.mode, AuthMode::OAuth),
        "people sign in only with auth.mode = \"oauth\"; there is no login to move to"
    );
    let to_issuer = auth.inbound_issuer()?;
    let fingerprint = auth.inbound_provider_fingerprint()?;
    anyhow::ensure!(
        auth.sqlite_path.is_file(),
        "nobody has signed in to this gateway yet, so there is nobody to move"
    );
    let mut decided = BTreeSet::new();
    let principals = options.named.iter().map(|(principal, _)| principal);
    for principal in principals.chain(&options.skipped) {
        anyhow::ensure!(
            decided.insert(principal),
            "`{principal}` is given more than once; name or skip each principal one time"
        );
    }
    // As found: a cleanup would take the addresses of people who signed out.
    let sign_ins =
        SqliteStore::open_as_found(auth.sqlite_path.clone(), auth.token_encryption_key.clone())
            .await?;
    let bound = sign_ins.inbound_provider_state().await?;
    labby_auth::config::validate_mcp_team_namespace_transition(
        &bound.provider,
        &bound.issuer,
        &bound.config_fingerprint,
        auth.selected_inbound_provider()?.kind().as_str(),
        &to_issuer,
        &fingerprint,
    )?;
    let moving = bound.issuer != to_issuer;
    let people = sign_ins.known_inbound_identities().await?;
    let (known, arrived) = if moving {
        (people, Vec::new())
    } else {
        (Vec::new(), people)
    };
    let request = MoveRequest {
        to_issuer: to_issuer.clone(),
        known,
        arrived,
        named: options.named,
        skipped: options.skipped,
    };
    // The gateway takes a store it has never bound to a login as it is.
    let ends_sign_ins = moving
        || !matches!(
            bound.config_fingerprint.as_str(),
            "legacy-google" | "uninitialized"
        ) && bound.config_fingerprint != fingerprint;
    let accounts = if paths.access_db().exists() {
        Some(AccessStore::open_existing_current(paths.access_db()).await?)
    } else {
        None
    };
    let mut plan = match &accounts {
        Some(accounts) => {
            accounts
                .approve_identity_moves(request.clone(), false)
                .await?
        }
        None => without_accounts(request.clone()),
    };
    let applied = options.confirm && !plan.is_blocked();
    let mut sign_ins_ended = 0;
    if applied {
        // At the same login these sign-ins go first: once the accounts are
        // right, another run no longer knows whose had to end.
        if !ends_sign_ins {
            for subject in &plan.signed_out {
                let (codes, tokens, sessions) = sign_ins
                    .revoke_inbound_identity(&to_issuer, subject)
                    .await?;
                sign_ins_ended += codes + tokens + sessions;
            }
        }
        if let Some(accounts) = &accounts {
            plan = accounts.approve_identity_moves(request, true).await?;
        }
        // At another login the approvals go first: were this to stop in
        // between, the gateway would refuse to start and running this again
        // would end the rest.
        if ends_sign_ins {
            sign_ins_ended = sign_ins.end_all_sign_ins().await?;
        }
    }
    Ok(MoveReport {
        from_issuer: bound.issuer,
        to_issuer,
        applied,
        ends_sign_ins,
        sign_ins_ended,
        plan,
    })
}

/// The plan of an installation that keeps no accounts yet.
fn without_accounts(request: MoveRequest) -> MovePlan {
    MovePlan {
        without_account: request
            .known
            .into_iter()
            .map(|person| person.email)
            .collect(),
        unknown_principals: request
            .named
            .into_iter()
            .map(|(principal, _)| principal)
            .chain(request.skipped)
            .collect(),
        ..MovePlan::default()
    }
}

#[cfg(test)]
mod tests {
    use labby_auth::config::{InboundProviderKind, OidcConfig};

    use super::*;
    use crate::access::identity_move::MoveOutcome;
    use crate::access::test_support::{fixture, signed_in_at};

    const OLD: &str = "https://accounts.google.com";
    const NEW: &str = "https://login.example.test";

    fn auth(paths: &InstallationPaths) -> AuthConfig {
        AuthConfig {
            mode: AuthMode::OAuth,
            public_url: Some("https://lab.example.test".parse().unwrap()),
            inbound_provider: Some(InboundProviderKind::Oidc),
            oidc: Some(OidcConfig {
                issuer_url: NEW.parse().unwrap(),
                client_id: "labby".into(),
            }),
            sqlite_path: paths.root().join("auth.db"),
            key_path: paths.root().join("auth-jwt.pem"),
            ..AuthConfig::default()
        }
    }

    fn confirmed() -> MoveOptions {
        MoveOptions {
            confirm: true,
            ..MoveOptions::default()
        }
    }

    /// An installation whose owner is signed in with Google.
    async fn installation() -> (tempfile::TempDir, InstallationPaths, SqliteStore) {
        let (directory, store, _) = fixture().await;
        drop(store);
        let paths = InstallationPaths::from_root(directory.path()).unwrap();
        let sign_ins = SqliteStore::open(auth(&paths).sqlite_path).await.unwrap();
        sign_ins
            .activate_inbound_provider_checked("google", OLD, "google", None, 1)
            .await
            .unwrap();
        sign_ins
            .upsert_verified_inbound_identity(
                OLD,
                "owner-subject",
                "owner@corp.example",
                labby_auth::util::now_unix(),
            )
            .await
            .unwrap();
        sign_ins
            .insert_browser_login_state(labby_auth::types::BrowserLoginStateRow {
                state: "state".into(),
                return_to: "/".into(),
                provider_code_verifier: "verifier".into(),
                created_at: 1,
                expires_at: i64::MAX,
            })
            .await
            .unwrap();
        (directory, paths, sign_ins)
    }

    async fn can_switch(sign_ins: &SqliteStore) -> bool {
        sign_ins
            .activate_inbound_provider_checked("oidc", NEW, "oidc", None, 2)
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn moving_approves_everyone_and_lets_the_gateway_start_with_the_new_login() {
        let (_directory, paths, sign_ins) = installation().await;
        let dry = move_identities(&paths, &auth(&paths), MoveOptions::default())
            .await
            .unwrap();
        assert!(!dry.applied && dry.ends_sign_ins);
        assert_eq!(dry.sign_ins_ended, 0);
        assert_eq!(
            (dry.from_issuer.as_str(), dry.to_issuer.as_str()),
            (OLD, NEW)
        );
        assert_eq!(dry.plan.moves[0].email, "owner@corp.example");
        assert!(!can_switch(&sign_ins).await);

        let moved = move_identities(&paths, &auth(&paths), confirmed())
            .await
            .unwrap();
        assert!(moved.applied);
        assert_eq!(moved.sign_ins_ended, 1);
        assert_eq!(moved.plan, dry.plan);
        assert!(can_switch(&sign_ins).await);

        let store = AccessStore::open_existing_current(paths.access_db())
            .await
            .unwrap();
        assert_eq!(
            store
                .use_identity_move(signed_in_at(NEW, "owner-new"), "owner@corp.example".into())
                .await
                .unwrap(),
            MoveOutcome::Linked
        );
    }

    #[tokio::test]
    async fn an_unsettled_plan_signs_nobody_out() {
        let (_directory, paths, sign_ins) = installation().await;
        let report = move_identities(
            &paths,
            &auth(&paths),
            MoveOptions {
                named: vec![("nobody".into(), "x@corp.example".into())],
                ..confirmed()
            },
        )
        .await
        .unwrap();
        assert!(!report.applied);
        assert_eq!(report.plan.unknown_principals, ["nobody"]);
        assert!(!can_switch(&sign_ins).await);
    }

    /// The sign-ins that are left are what stops the gateway from starting at
    /// the new login without the approvals.
    #[tokio::test]
    async fn approvals_that_could_not_be_stored_sign_nobody_out() {
        let (_directory, paths, sign_ins) = installation().await;
        let accounts = rusqlite::Connection::open(paths.access_db()).unwrap();
        // Takes the id of the first approval, which only the real run writes.
        accounts
            .execute_batch(
                "INSERT INTO access_audit(event_id,occurred_at,actor_principal_id,organization_id,
                    action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
                 SELECT 'identity-move-prepare:'||(m.global_revision+1)||':0',1,p.principal_id,
                    p.organization_id,'test.occupied','principal_link','test','allow','test',1,'{}'
                 FROM access_metadata m, principals p WHERE p.principal_id='bootstrap-owner'",
            )
            .unwrap();
        move_identities(&paths, &auth(&paths), confirmed())
            .await
            .unwrap_err();
        assert!(!can_switch(&sign_ins).await);

        accounts
            .execute_batch("UPDATE access_metadata SET global_revision=global_revision+1")
            .unwrap();
        let moved = move_identities(&paths, &auth(&paths), confirmed())
            .await
            .unwrap();
        assert!(moved.applied);
        assert!(can_switch(&sign_ins).await);
    }

    /// Fixing one person's address later must not sign everyone out again.
    #[tokio::test]
    async fn approving_one_more_person_after_the_switch_keeps_sign_ins() {
        let (_directory, paths, sign_ins) = installation().await;
        let auth = auth(&paths);
        sign_ins.end_all_sign_ins().await.unwrap();
        sign_ins
            .activate_inbound_provider_checked(
                "oidc",
                NEW,
                &auth.inbound_provider_fingerprint().unwrap(),
                None,
                2,
            )
            .await
            .unwrap();
        let report = move_identities(
            &paths,
            &auth,
            MoveOptions {
                named: vec![("bootstrap-owner".into(), "owner@corp.example".into())],
                ..confirmed()
            },
        )
        .await
        .unwrap();
        assert!(report.applied && !report.ends_sign_ins);
        assert_eq!(report.plan.moves.len(), 1);
        assert_eq!(report.plan.without_address, Vec::<String>::new());
    }

    /// Someone who got a new account at the new login stays in it until they
    /// sign in again, so the run that fixes that signs them out, and only them.
    #[tokio::test]
    async fn approving_someone_who_already_arrived_signs_only_them_out() {
        let (_directory, paths, sign_ins) = installation().await;
        let auth = auth(&paths);
        sign_ins.end_all_sign_ins().await.unwrap();
        sign_ins
            .activate_inbound_provider_checked(
                "oidc",
                NEW,
                &auth.inbound_provider_fingerprint().unwrap(),
                None,
                2,
            )
            .await
            .unwrap();
        let generation = sign_ins.inbound_provider_state().await.unwrap().generation;
        for (subject, email) in [
            ("owner-new", "owner@corp.example"),
            ("ben", "ben@corp.example"),
        ] {
            sign_ins
                .upsert_verified_inbound_identity(NEW, subject, email, 3)
                .await
                .unwrap();
            sign_ins
                .upsert_bound_browser_session(
                    labby_auth::types::BrowserSessionRow {
                        session_id: format!("session-{subject}"),
                        subject: subject.into(),
                        email: Some(email.into()),
                        csrf_token: format!("csrf-{subject}"),
                        created_at: 3,
                        expires_at: i64::MAX,
                        project_binding: None,
                    },
                    labby_auth::types::ProviderBinding {
                        identity_issuer: NEW.into(),
                        provider_generation: generation,
                    },
                )
                .await
                .unwrap();
        }
        let options = |confirm| MoveOptions {
            confirm,
            named: vec![("bootstrap-owner".into(), "owner@corp.example".into())],
            ..MoveOptions::default()
        };
        let preview = move_identities(&paths, &auth, options(false))
            .await
            .unwrap();
        assert_eq!((preview.applied, preview.sign_ins_ended), (false, 0));
        let report = move_identities(&paths, &auth, options(true)).await.unwrap();
        assert!(report.applied && !report.ends_sign_ins);
        assert_eq!(report.sign_ins_ended, 1);
        let left = sign_ins.known_inbound_identities().await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].subject, "ben");
    }

    /// A run that fails half way must leave the next one enough to finish: the
    /// wrong person may not stay signed in to an account that was taken back.
    #[tokio::test]
    async fn a_correction_that_could_not_sign_somebody_out_changes_nothing() {
        let (_directory, paths, sign_ins) = installation().await;
        let auth = auth(&paths);
        sign_ins.end_all_sign_ins().await.unwrap();
        sign_ins
            .activate_inbound_provider_checked(
                "oidc",
                NEW,
                &auth.inbound_provider_fingerprint().unwrap(),
                None,
                2,
            )
            .await
            .unwrap();
        let options = |email: &str| MoveOptions {
            named: vec![("bootstrap-owner".into(), email.into())],
            ..confirmed()
        };
        move_identities(&paths, &auth, options("ben@corp.example"))
            .await
            .unwrap();
        let store = AccessStore::open_existing_current(paths.access_db())
            .await
            .unwrap();
        assert_eq!(
            store
                .use_identity_move(signed_in_at(NEW, "ben"), "ben@corp.example".into())
                .await
                .unwrap(),
            MoveOutcome::Linked
        );
        sign_ins
            .upsert_verified_inbound_identity(NEW, "ben", "ben@corp.example", 3)
            .await
            .unwrap();
        let database = rusqlite::Connection::open(&auth.sqlite_path).unwrap();
        database
            .execute_batch(
                "CREATE TRIGGER stuck BEFORE DELETE ON inbound_verified_identities
                 BEGIN SELECT RAISE(ABORT,'stuck'); END",
            )
            .unwrap();
        move_identities(&paths, &auth, options("owner@corp.example"))
            .await
            .unwrap_err();
        database.execute_batch("DROP TRIGGER stuck").unwrap();
        let report = move_identities(&paths, &auth, options("owner@corp.example"))
            .await
            .unwrap();
        assert_eq!(report.plan.taken_back, ["bootstrap-owner"]);
        assert_eq!(sign_ins.known_inbound_identities().await.unwrap().len(), 0);
    }

    /// The gateway binds sign-ins to the client id as well.
    #[tokio::test]
    async fn another_client_id_at_the_same_login_ends_every_sign_in() {
        let (_directory, paths, sign_ins) = installation().await;
        let mut auth = auth(&paths);
        move_identities(&paths, &auth, confirmed()).await.unwrap();
        let bind = async |auth: &AuthConfig| {
            let fingerprint = auth.inbound_provider_fingerprint().unwrap();
            sign_ins
                .activate_inbound_provider_checked("oidc", NEW, &fingerprint, None, 2)
                .await
        };
        bind(&auth).await.unwrap();
        sign_ins
            .insert_browser_login_state(labby_auth::types::BrowserLoginStateRow {
                state: "state".into(),
                return_to: "/".into(),
                provider_code_verifier: "verifier".into(),
                created_at: 1,
                expires_at: i64::MAX,
            })
            .await
            .unwrap();
        auth.oidc.as_mut().unwrap().client_id = "another".into();
        bind(&auth).await.unwrap_err();
        let report = move_identities(&paths, &auth, confirmed()).await.unwrap();
        assert!(report.ends_sign_ins);
        assert_eq!(report.sign_ins_ended, 1);
        bind(&auth).await.unwrap();
    }

    #[tokio::test]
    async fn people_can_move_to_authelia() {
        let (_directory, paths, sign_ins) = installation().await;
        let mut auth = auth(&paths);
        auth.inbound_provider = Some(InboundProviderKind::Authelia);
        auth.oidc = None;
        auth.authelia = Some(labby_auth::config::AutheliaConfig {
            issuer_url: NEW.parse().unwrap(),
            client_id: "labby".into(),
            client_secret: "secret".into(),
            trusted_private_origin: None,
            ca_certificate_path: None,
        });
        let report = move_identities(&paths, &auth, confirmed()).await.unwrap();
        assert!(report.applied);
        // As its sign-ins carry it, without the slash the setting ends in.
        assert_eq!(report.to_issuer, NEW);
        assert!(can_switch(&sign_ins).await);
        let accounts = AccessStore::open_existing_current(paths.access_db())
            .await
            .unwrap();
        assert_eq!(
            accounts
                .use_identity_move(
                    signed_in_at(NEW, "authelia-subject"),
                    "owner@corp.example".into(),
                )
                .await
                .unwrap(),
            MoveOutcome::Linked
        );
    }

    /// The addresses of people who signed out long ago are the ones that matter
    /// most here; only a starting gateway may clean them up.
    #[tokio::test]
    async fn people_whose_sign_in_expired_are_still_known() {
        let (_directory, paths, sign_ins) = installation().await;
        sign_ins
            .upsert_verified_inbound_identity(OLD, "owner-subject", "owner@corp.example", 1)
            .await
            .unwrap();
        for _ in 0..2 {
            let preview = move_identities(&paths, &auth(&paths), MoveOptions::default())
                .await
                .unwrap();
            assert_eq!(preview.plan.moves.len(), 1, "{preview:?}");
        }
    }

    #[tokio::test]
    async fn contradicting_options_are_refused() {
        let (_directory, paths, _) = installation().await;
        let person = |email: &str| ("bootstrap-owner".to_owned(), email.to_owned());
        for (named, skipped) in [
            (
                vec![person("a@corp.example"), person("b@corp.example")],
                vec![],
            ),
            (
                vec![person("a@corp.example")],
                vec!["bootstrap-owner".into()],
            ),
        ] {
            let options = MoveOptions {
                confirm: true,
                named,
                skipped,
            };
            let error = move_identities(&paths, &auth(&paths), options)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("bootstrap-owner"), "{error}");
        }
    }

    #[tokio::test]
    async fn an_installation_without_accounts_only_switches_the_login() {
        let (_directory, paths, sign_ins) = installation().await;
        std::fs::remove_file(paths.access_db()).unwrap();
        let report = move_identities(&paths, &auth(&paths), confirmed())
            .await
            .unwrap();
        assert!(report.applied);
        assert_eq!(report.plan.without_account, ["owner@corp.example"]);
        assert!(!paths.access_db().exists());
        assert!(can_switch(&sign_ins).await);
    }

    #[tokio::test]
    async fn bearer_mode_has_no_login_to_move_to() {
        let (_directory, paths, _) = installation().await;
        let mut auth = auth(&paths);
        auth.mode = AuthMode::Bearer;
        assert!(move_identities(&paths, &auth, confirmed()).await.is_err());
    }
}

#[cfg(test)]
#[path = "identity_move/mcp_team_namespace_tests.rs"]
mod mcp_team_namespace_tests;
