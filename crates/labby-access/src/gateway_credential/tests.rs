use super::*;

fn connection() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(super::super::migrations::GATEWAY_CREDENTIAL_SCHEMA)
        .unwrap();
    connection
}

#[test]
fn rotation_and_revocation_advance_generation_without_secret_columns() {
    let mut connection = connection();
    let input = PutTeamCredentialBinding {
        binding_id: "binding-a-v1".into(),
        team_id: "alpha".into(),
        upstream_name: "shared".into(),
        custodian_principal_id: "owner-a".into(),
        rotated_at_millis: 1,
    };
    let first = put(&mut connection, &input).unwrap();
    let mut rotated = input;
    rotated.binding_id = "binding-a-v2".into();
    rotated.rotated_at_millis = 2;
    let second = put(&mut connection, &rotated).unwrap();
    assert_eq!(second.generation, first.generation + 1);
    let revoked = revoke(&mut connection, "alpha", "shared", 3).unwrap();
    assert_eq!(revoked.generation, second.generation + 1);
    assert!(!revoked.usable(second.generation));
    assert!(matches!(
        revoke(&mut connection, "alpha", "shared", 4),
        Err(AccessStoreError::TeamCredentialBindingUnavailable)
    ));
    assert!(matches!(
        revoke(&mut connection, "alpha", "missing", 4),
        Err(AccessStoreError::TeamCredentialBindingUnavailable)
    ));
    let columns: String = connection
            .query_row(
                "SELECT group_concat(name, ',') FROM pragma_table_info('gateway_team_credential_bindings')",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert!(!columns.contains("secret"));
    assert!(!columns.contains("token"));
}

#[test]
fn teams_sharing_an_upstream_cannot_observe_each_others_binding() {
    let mut connection = connection();
    for team in ["alpha", "beta"] {
        put(
            &mut connection,
            &PutTeamCredentialBinding {
                binding_id: format!("binding-{team}"),
                team_id: team.into(),
                upstream_name: "shared".into(),
                custodian_principal_id: format!("owner-{team}"),
                rotated_at_millis: 1,
            },
        )
        .unwrap();
    }
    let alpha = list(&mut connection, "alpha").unwrap();
    assert_eq!(alpha.len(), 1);
    assert_eq!(alpha[0].binding_id, "binding-alpha");
}

fn owner() -> labby_auth::VerifiedIdentity {
    labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap()
}

fn team_request(action: &str) -> super::super::AuthorityRequest {
    use labby_primitives::access::{
        ActionRef, Capability, OwnerScope, ResourceFamily, ResourceId, ResourceRef, TeamId,
    };
    let action = ActionRef::new("access", action).unwrap();
    super::super::AuthorityRequest::new(
        owner(),
        super::super::ActionAuthoritySpec::SCHEMA_VERSION,
        action.clone(),
        ResourceRef::new(
            OwnerScope::Team(TeamId::new("bootstrap-initial-team").unwrap()),
            ResourceFamily::Platform,
            ResourceId::new("bootstrap-initial-team").unwrap(),
        ),
        super::super::AuthorityCeiling::trusted_local(),
        None,
        1_000,
        vec![labby_runtime::authority::AuthoritySafeBoundary::BeforeDispatch],
        vec![super::super::ActionAuthoritySpec::new(
            action,
            ResourceFamily::Platform,
            Capability::ScopeManage,
        )],
    )
}

fn binding(binding_id: &str, rotated_at_millis: u64) -> PutTeamCredentialBinding {
    PutTeamCredentialBinding {
        binding_id: binding_id.into(),
        team_id: "bootstrap-initial-team".into(),
        upstream_name: "github".into(),
        custodian_principal_id: super::super::bootstrap::PRINCIPAL_ID.into(),
        rotated_at_millis,
    }
}

async fn audit_rows(store: &super::super::AccessStore) -> Vec<(String, String, String)> {
    store
        .with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT action,reason_code,metadata_json FROM access_audit
                         WHERE target_kind='team_gateway_credential' ORDER BY rowid",
                )
                .map_err(map_sqlite_error)?;
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .map_err(map_sqlite_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap()
}

/// SEC-M3 / TST-M2: every authorized bind, rebind, and revoke writes an
/// `access_audit` row in the same transaction; a failed audit write
/// rolls the binding change back.
#[tokio::test]
async fn rebind_is_audited_atomically_and_audit_failure_rolls_back() {
    let directory = super::super::test_support::secure_tempdir();
    let store = super::super::AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    store
        .bootstrap_owner(
            super::super::BootstrapOwnerInput::new(owner(), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    for (binding_id, at) in [("binding-1", 1_000), ("binding-2", 2_000)] {
        store
            .put_team_gateway_credential_binding_authorized(
                team_request(BIND_ACTION),
                binding(binding_id, at),
            )
            .await
            .unwrap();
    }
    let rows = audit_rows(&store).await;
    assert_eq!(
        rows.iter()
            .map(|(action, reason, _)| (action.as_str(), reason.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (BIND_ACTION, "team_credential_bound"),
            (BIND_ACTION, "team_credential_rebound"),
        ]
    );
    assert!(
        rows.iter()
            .all(|(_, _, metadata)| !metadata.contains("binding-1")
                && !metadata.contains("binding-2")),
        "binding ids are recorded only as fingerprints"
    );
    assert!(rows[1].2.contains("\"prior_binding_fingerprint\":\""));

    store
            .with_connection(|connection| {
                connection
                    .execute_batch(
                        "CREATE TEMP TRIGGER fail_gateway_credential_audit BEFORE INSERT ON access_audit WHEN NEW.target_kind='team_gateway_credential' BEGIN SELECT RAISE(ABORT,'forced'); END;",
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    assert!(
        store
            .put_team_gateway_credential_binding_authorized(
                team_request(BIND_ACTION),
                binding("binding-3", 3_000),
            )
            .await
            .is_err()
    );
    let current = store
        .get_team_gateway_credential_binding("bootstrap-initial-team".into(), "github".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (current.binding_id.as_str(), current.generation),
        ("binding-2", 2),
        "a binding must not advance without its audit row"
    );
    assert!(
        store
            .revoke_team_gateway_credential_binding_authorized(
                team_request(REVOKE_ACTION),
                "bootstrap-initial-team".into(),
                "github".into(),
                4_000,
            )
            .await
            .is_err(),
        "revocation is audited under the same rule"
    );

    store
        .with_connection(|connection| {
            connection
                .execute_batch("DROP TRIGGER fail_gateway_credential_audit")
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    store
        .revoke_team_gateway_credential_binding_authorized(
            team_request(REVOKE_ACTION),
            "bootstrap-initial-team".into(),
            "github".into(),
            4_000,
        )
        .await
        .unwrap();
    let rows = audit_rows(&store).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(
        (rows[2].0.as_str(), rows[2].1.as_str()),
        (REVOKE_ACTION, "team_credential_revoked")
    );
}
