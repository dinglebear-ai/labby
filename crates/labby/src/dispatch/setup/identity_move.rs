//! `labby auth identity move`: approve, with the gateway stopped, that people
//! keep their accounts at the login the settings now select. Never an HTTP or
//! MCP action.
use std::collections::BTreeSet;

use anyhow::Context as _;
use labby_auth::config::{AuthConfig, AuthMode};
use labby_auth::sqlite::SqliteStore;
use serde::Serialize;

use crate::access::AccessStore;
use crate::access::identity_move::{KnownPerson, MovePlan, MoveRequest};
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
    let moving = bound.issuer != to_issuer;
    let people = sign_ins
        .known_inbound_identities()
        .await?
        .into_iter()
        .map(|person| KnownPerson {
            issuer: person.issuer,
            subject: person.subject,
            email: person.email,
            verified_at: person.verified_at,
        })
        .collect();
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
    // Approvals first: were this to stop in between, the gateway would refuse
    // to start with the new login and running this again would end the rest.
    let plan = if paths.access_db().exists() {
        AccessStore::open_existing_current(paths.access_db())
            .await?
            .approve_identity_moves(request, options.confirm)
            .await?
    } else {
        without_accounts(request)
    };
    // The gateway takes a store it has never bound to a login as it is.
    let ends_sign_ins = moving
        || !matches!(
            bound.config_fingerprint.as_str(),
            "legacy-google" | "uninitialized"
        ) && bound.config_fingerprint != fingerprint;
    let applied = options.confirm && !plan.is_blocked();
    let mut sign_ins_ended = 0;
    if applied && ends_sign_ins {
        sign_ins_ended = sign_ins.end_all_sign_ins().await?;
    } else if applied {
        for subject in &plan.signed_out {
            let (codes, tokens, sessions) = sign_ins
                .revoke_inbound_identity(&to_issuer, subject)
                .await?;
            sign_ins_ended += codes + tokens + sessions;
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
