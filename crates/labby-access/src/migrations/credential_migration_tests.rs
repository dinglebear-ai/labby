#[path = "regressions.rs"]
mod regressions;

use super::*;
use labby_auth::{Authenticator, VerifiedIdentity};
use sha2::{Digest, Sha256};

fn legacy_v7() -> Connection {
    let connection = canonical_v7_schema().unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,7,'labby-access-v7-20260905',23,100,0,NULL)",
            [],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection.pragma_update(None, "user_version", 7).unwrap();
    connection.execute_batch("INSERT INTO agent_definitions VALUES('agent-a','personal','principal-a',1,'{}','active',1,1,100);
            INSERT INTO agent_sessions VALUES('session-a','agent-a',1,'principal-a','authority-a','completed',200,100);").unwrap();
    connection
}

fn legacy_v8_20260913() -> Connection {
    let connection = canonical_v8_schema().unwrap();
    connection
        .execute_batch(V8_LEGACY_EXECUTION_EVIDENCE_SCHEMA)
        .unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,8,?1,23,100,0,NULL)",
            [V8_LEGACY_SCHEMA_FINGERPRINT],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection.pragma_update(None, "user_version", 8).unwrap();
    connection
}

#[test]
fn legacy_v8_requires_approval_before_same_version_compatibility_migration() {
    let mut connection = legacy_v8_20260913();
    assert!(matches!(
        migrate_with_evidence(
            &mut connection,
            &MigrationEvidenceSource::Path(PathBuf::from("/nonexistent/approval.json")),
        ),
        Err(AccessStoreError::MigrationEvidenceInvalid { .. })
    ));
    assert_eq!(
        connection
            .query_row(
                "SELECT schema_fingerprint FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        V8_LEGACY_SCHEMA_FINGERPRINT
    );
}

#[test]
fn legacy_v8_empty_execution_tables_migrate_through_v8_to_current() {
    let mut connection = legacy_v8_20260913();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&connection).unwrap();
    let canonical = canonical_current_schema().unwrap();
    assert_eq!(
        schema_manifest(&connection).unwrap(),
        schema_manifest(&canonical).unwrap()
    );
    assert_eq!(
            connection
                .query_row(
                    "SELECT schema_version,schema_fingerprint,global_revision FROM access_metadata WHERE singleton=1",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
                )
                .unwrap(),
            (SCHEMA_VERSION, SCHEMA_FINGERPRINT.to_owned(), 23)
        );
}

#[test]
fn legacy_v8_compatibility_migration_refuses_nonempty_obsolete_tables() {
    let mut connection = legacy_v8_20260913();
    connection
            .execute_batch(
                "INSERT INTO agent_definitions VALUES('agent-a','personal','principal-a',1,'{}','active',1,1,100);
                 INSERT INTO agent_sessions VALUES('session-a','agent-a',1,'principal-a','authority-a','completed',200,100);
                 INSERT INTO agent_session_evidence(session_id,input_digest,input_text,updated_at) VALUES('session-a','sha256:input','payload',100);",
            )
            .unwrap();
    assert!(matches!(
        migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture),
        Err(AccessStoreError::IntegrityViolation {
            check: "legacy_v8_obsolete_payloads"
        })
    ));
    assert_eq!(
        connection
            .query_row(
                "SELECT schema_fingerprint FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        V8_LEGACY_SCHEMA_FINGERPRINT
    );
}

#[test]
fn legacy_v8_same_fingerprint_with_schema_drift_fails_closed_before_approval() {
    let mut connection = legacy_v8_20260913();
    connection
        .execute_batch("CREATE TABLE unexpected_v8_drift(id INTEGER PRIMARY KEY) STRICT;")
        .unwrap();

    assert!(matches!(
        migrate_with_evidence(
            &mut connection,
            &MigrationEvidenceSource::Path(PathBuf::from("/nonexistent/approval.json")),
        ),
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest"
        })
    ));
    assert_eq!(
        connection
            .query_row(
                "SELECT schema_fingerprint FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        V8_LEGACY_SCHEMA_FINGERPRINT
    );
}

#[test]
fn legacy_v8_same_fingerprint_with_changed_definition_fails_closed_before_approval() {
    let mut connection = legacy_v8_20260913();
    connection
        .execute_batch(
            "DROP TABLE agent_task_inputs;
                 CREATE TABLE agent_task_inputs (
                    task_id TEXT PRIMARY KEY,
                    input_digest TEXT NOT NULL,
                    input_text TEXT NOT NULL
                 ) STRICT;",
        )
        .unwrap();

    assert!(matches!(
        migrate_with_evidence(
            &mut connection,
            &MigrationEvidenceSource::Path(PathBuf::from("/nonexistent/approval.json")),
        ),
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest"
        })
    ));
    assert_eq!(
        connection
            .query_row(
                "SELECT schema_fingerprint FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        V8_LEGACY_SCHEMA_FINGERPRINT
    );
}

#[test]
fn current_v8_exact_schema_is_noop_and_healthy() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    let before = logical_fingerprint(&connection).unwrap();

    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();

    super::super::integrity::validate(&connection).unwrap();
    assert_eq!(logical_fingerprint(&connection).unwrap(), before);
}

#[test]
fn current_v8_unknown_fingerprint_fails_closed_without_mutation() {
    let mut connection = legacy_v8_20260913();
    connection
            .execute(
                "UPDATE access_metadata SET schema_fingerprint='labby-access-v8-unknown' WHERE singleton=1",
                [],
            )
            .unwrap();

    assert!(matches!(
        migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture),
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata"
        })
    ));
    assert_eq!(
        connection
            .query_row(
                "SELECT schema_fingerprint FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "labby-access-v8-unknown"
    );
}

#[test]
fn legacy_v8_missing_obsolete_table_fails_closed_without_mutation() {
    let mut connection = legacy_v8_20260913();
    connection
        .execute_batch("DROP TABLE agent_task_inputs;")
        .unwrap();

    assert!(matches!(
        migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture),
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest"
        })
    ));
    assert_eq!(
        connection
            .query_row(
                "SELECT schema_fingerprint FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        V8_LEGACY_SCHEMA_FINGERPRINT
    );
}

fn canonical_v8_store() -> Connection {
    let connection = canonical_v8_schema().unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,8,'labby-access-v8-20260916',29,200,0,NULL)",
            [],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", V8_SCHEMA_VERSION)
        .unwrap();
    connection
            .execute(
                "INSERT INTO access_security_events(event_id,occurred_at,event_kind,decision,reason_code,target_fingerprint,peer_fingerprint,metadata_json) VALUES('event-v8',200,'proof','allow','fixture',zeroblob(32),NULL,'{}')",
                [],
            )
            .unwrap();
    connection
}

#[test]
fn v8_migration_preserves_existing_state_and_adds_empty_artifact_distribution_tables() {
    let mut connection = canonical_v8_store();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&connection).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT schema_version FROM access_metadata", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
        SCHEMA_VERSION
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT reason_code FROM access_security_events WHERE event_id='event-v8'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "fixture"
    );
    for table in [
        "artifact_authorities",
        "artifact_publisher_policies",
        "artifact_source_policies",
        "artifact_assignment_distributions",
        "artifact_mirrors",
        "artifact_subscriptions",
    ] {
        let rows: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table} must start empty after v8 migration");
    }

    let mirror_columns = connection
        .prepare("PRAGMA table_info(artifact_mirrors)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for required in [
        "identity_ref_json",
        "authorization_project_id",
        "authorization_team_id",
        "last_checked_at",
    ] {
        assert!(
            mirror_columns.iter().any(|column| column == required),
            "artifact_mirrors missing {required}"
        );
    }

    let subscription_columns = connection
        .prepare("PRAGMA table_info(artifact_subscriptions)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for required in [
        "last_observed_revision_id",
        "last_applied_revision_id",
        "last_checked_at",
    ] {
        assert!(
            subscription_columns.iter().any(|column| column == required),
            "artifact_subscriptions missing {required}"
        );
    }
    for index in [
        "artifact_mirrors_reconcile",
        "artifact_subscriptions_reconcile",
    ] {
        let present: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type='index' AND name=?1",
                [index],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(present, 1, "{index}");
    }
}

#[test]
fn v7_migration_preserves_sessions_and_adds_only_consumed_tables() {
    let mut connection = legacy_v7();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&connection).unwrap();
    let actual: (i64, i64, String) = connection.query_row(
            "SELECT schema_version,global_revision,(SELECT status FROM agent_sessions WHERE session_id='session-a') FROM access_metadata", [],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
    assert_eq!(actual, (9, 23, "completed".into()));
    for table in [
        "agent_task_schedules",
        "agent_task_schedule_occurrences",
        "agent_task_schedule_attempts",
        "dev_container_image_builds",
        "dev_container_launch_manifests",
        "dev_container_published_images",
        "dev_container_template_drafts",
        "dev_container_template_environment",
    ] {
        let rows: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table} must start empty");
    }
    for table in [
        "agent_session_evidence",
        "agent_session_requests",
        "agent_task_inputs",
    ] {
        let present: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name=?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(present, 0, "{table} has no consumer and must not exist");
    }
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        9
    );
}

#[test]
fn v7_container_migration_preserves_existing_instances_without_inventing_launch_manifests() {
    let mut connection = legacy_v7();
    let image = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    connection.execute(
            "INSERT INTO dev_container_templates VALUES('base-a',?1,4,1000,1048576,1048576,3600,'[]','approved',1,100,100)",
            [image],
        ).unwrap();
    connection.execute(
            "INSERT INTO dev_container_instances VALUES('instance-a','personal','principal-a','base-a',?1,'0123456789abcdef0123456789abcdef','stopped','stopped',1000,1048576,1048576,3600,'[]','authority-a',3,100,200,NULL)",
            [image],
        ).unwrap();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    let retained: (String, i64, Option<String>) = connection.query_row(
            "SELECT image_digest,revision,launch_manifest_digest FROM dev_container_instances WHERE instance_id='instance-a'", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
    assert_eq!(retained, (image.to_owned(), 3, None));
    assert_eq!(connection.query_row(
            "SELECT launch_manifest_digest FROM dev_container_templates WHERE template_id='base-a'", [],
            |row| row.get::<_, Option<String>>(0),
        ).unwrap(), None);
    assert!(connection.execute(
            "UPDATE dev_container_instances SET launch_manifest_digest=?1 WHERE instance_id='instance-a'", [image],
        ).is_err());
    assert!(connection.execute(
            "UPDATE dev_container_templates SET launch_manifest_digest=?1 WHERE template_id='base-a'", [image],
        ).is_err());
    super::super::integrity::validate(&connection).unwrap();
}

/// The v9 manifest adds only the consumed local Artifact distribution state
/// on top of v8. Pairing and network delivery remain outside this schema.
#[test]
fn schema_version_is_nine_for_local_artifact_distribution_state() {
    assert_eq!(SCHEMA_VERSION, 9);
    assert_eq!(SCHEMA_FINGERPRINT, "labby-access-v9-20260918");
    let canonical = canonical_current_schema().unwrap();
    let tables = schema_manifest(&canonical)
        .unwrap()
        .into_iter()
        .filter(|(kind, ..)| kind == "table")
        .map(|(_, name, ..)| name)
        .collect::<Vec<_>>();
    assert_eq!(
        tables,
        [
            "access_admission_buckets",
            "access_audit",
            "access_installations",
            "access_metadata",
            "access_security_events",
            "access_tombstones",
            "agent_definition_audit",
            "agent_definitions",
            "agent_sessions",
            "agent_task_audit",
            "agent_task_schedule_attempts",
            "agent_task_schedule_occurrences",
            "agent_task_schedules",
            "agent_tasks",
            "artifact_assignment_distributions",
            "artifact_authorities",
            "artifact_mirrors",
            "artifact_publisher_policies",
            "artifact_source_policies",
            "artifact_subscriptions",
            "authority_outbox_sequences",
            "authority_projection_outbox",
            "bootstrap_proofs",
            "credential_idempotency",
            "dev_container_image_builds",
            "dev_container_instances",
            "dev_container_launch_manifests",
            "dev_container_ledger",
            "dev_container_owner_quotas",
            "dev_container_published_images",
            "dev_container_template_drafts",
            "dev_container_template_environment",
            "dev_container_templates",
            "gateway_team_credential_bindings",
            "groups",
            "organizations",
            "platform_administrators",
            "principal_epochs",
            "principal_links",
            "principals",
            "project_credentials",
            "project_loadouts",
            "project_membership_epochs",
            "project_memberships",
            "project_policy_publications",
            "projects",
            "team_invitations",
            "team_memberships",
            "team_project_assignments",
        ]
    );
}

#[test]
fn v7_execution_migration_rejects_tampering_without_changing_version() {
    let mut connection = legacy_v7();
    connection
        .execute_batch("CREATE TABLE unexpected(value TEXT);")
        .unwrap();
    assert!(migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).is_err());
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        7
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name='agent_task_schedules'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        connection
            .query_row("SELECT status FROM agent_sessions", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "completed"
    );
}

#[test]
fn legacy_metadata_reader_preserves_operational_sqlite_errors() {
    for code in [
        rusqlite::ffi::SQLITE_BUSY,
        rusqlite::ffi::SQLITE_LOCKED,
        rusqlite::ffi::SQLITE_READONLY,
        rusqlite::ffi::SQLITE_IOERR,
    ] {
        let error = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        let mapped = map_metadata_read_error(error);
        assert!(!matches!(
            mapped,
            AccessStoreError::IntegrityViolation { .. }
        ));
    }

    assert!(matches!(
        map_metadata_read_error(rusqlite::Error::QueryReturnedNoRows),
        AccessStoreError::IntegrityViolation {
            check: "schema_metadata"
        }
    ));
}

fn canonical_v2() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    connection.execute_batch(V2_METADATA_SCHEMA).unwrap();
    connection.execute_batch(DOMAIN_SCHEMA).unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata(
                    singleton,schema_version,schema_fingerprint,global_revision,updated_at,
                    bootstrap_generation,bootstrap_identity_fingerprint
                 ) VALUES(1,?1,?2,7,123,0,NULL)",
            params![V2_SCHEMA_VERSION, V2_SCHEMA_FINGERPRINT],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", V2_SCHEMA_VERSION)
        .unwrap();
    connection
}

fn canonical_v3() -> Connection {
    let connection = canonical_v3_schema().unwrap();
    connection
            .execute(
                "INSERT INTO access_metadata(singleton,schema_version,schema_fingerprint,global_revision,updated_at,bootstrap_generation,bootstrap_identity_fingerprint) VALUES(1,?1,?2,9,123,0,NULL)",
                params![V3_SCHEMA_VERSION, V3_SCHEMA_FINGERPRINT],
            )
            .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", V3_SCHEMA_VERSION)
        .unwrap();
    connection
}

fn canonical_v4() -> Connection {
    let connection = canonical_v4_schema().unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,?1,?2,11,123,0,NULL)",
            params![V4_SCHEMA_VERSION, V4_SCHEMA_FINGERPRINT],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", V4_SCHEMA_VERSION)
        .unwrap();
    connection
}

fn canonical_v5() -> Connection {
    let connection = canonical_v5_schema().unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,?1,?2,13,123,0,NULL)",
            params![V5_SCHEMA_VERSION, V5_SCHEMA_FINGERPRINT],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", V5_SCHEMA_VERSION)
        .unwrap();
    connection
}

fn production_shaped_v4() -> Connection {
    let connection = canonical_v4();
    connection
            .execute_batch(
                "INSERT INTO organizations VALUES
                   ('org-production', 'Production Équipe', 'active', 17, 100, 200);
                 INSERT INTO principals VALUES
                   ('principal-owner', 'org-production', 'user', 'active', 'Owner', 100, 200),
                   ('principal-member', 'org-production', 'user', 'active', 'Member', 101, 201),
                   ('principal-disabled', 'org-production', 'user', 'disabled', NULL, 102, 202);
                 INSERT INTO principal_links VALUES
                   ('link-owner', 'principal-owner', 'external', 'https://issuer.example', 'owner-subject', NULL, 'active', 1, 1, 100, 200),
                   ('link-member', 'principal-member', 'external', 'https://issuer.example', 'member-subject', NULL, 'active', 1, 2, 101, 201),
                   ('link-disabled', 'principal-disabled', 'local_credential', NULL, NULL, 'legacy-disabled', 'revoked', 1, 3, 102, 202);
                 INSERT INTO projects VALUES
                   ('project-alpha', 'org-production', 'Alpha', 'active', 9, 110, 210),
                   ('project-beta', 'org-production', 'Beta', 'suspended', 4, 111, 211);
                 INSERT INTO project_memberships VALUES
                   ('membership-owner', 'org-production', 'project-alpha', 'principal-owner', 'owner', 'active', 'principal-owner', 120, 220),
                   ('membership-member', 'org-production', 'project-alpha', 'principal-member', 'member', 'active', 'principal-owner', 121, 221),
                   ('membership-viewer', 'org-production', 'project-beta', 'principal-member', 'viewer', 'suspended', 'principal-owner', 122, 222);
                 INSERT INTO project_loadouts VALUES
                   ('org-production', 'project-alpha', 'production-default', 'principal-owner', 130, 230);
                 INSERT INTO access_audit VALUES
                   ('audit-owner', 140, 'correlation-1', 'principal-owner', 'org-production', 'project-alpha', 'project.read', 'project', 'sha256:alpha', 'allow', 'membership', 17, '{}'),
                   ('audit-deny', 141, 'correlation-2', 'principal-member', 'org-production', 'project-beta', 'project.use', 'project', 'sha256:beta', 'deny', 'project_suspended', 17, '{}');
                 INSERT INTO project_policy_publications VALUES
                   ('project-alpha', zeroblob(32), 9, 230);",
            )
            .unwrap();
    connection
}

fn production_shaped_v5() -> Connection {
    let connection = canonical_v5();
    connection
            .execute_batch(
                "INSERT INTO organizations VALUES
                   ('org-production', 'Production Équipe', 'active', 17, 100, 200);
                 INSERT INTO principals VALUES
                   ('principal-owner', 'org-production', 'user', 'active', 'Owner', 100, 200),
                   ('principal-member', 'org-production', 'user', 'active', 'Member', 101, 201);
                 INSERT INTO principal_links VALUES
                   ('link-owner', 'principal-owner', 'external', 'https://issuer.example', 'owner-subject', NULL, 'active', 1, 1, 100, 200),
                   ('link-member', 'principal-member', 'external', 'https://issuer.example', 'member-subject', NULL, 'active', 1, 2, 101, 201);
                 INSERT INTO projects VALUES
                   ('project-alpha', 'org-production', 'Alpha', 'active', 9, 110, 210);
                 INSERT INTO project_memberships VALUES
                   ('membership-owner', 'org-production', 'project-alpha', 'principal-owner', 'owner', 'active', 'principal-owner', 120, 220),
                   ('membership-member', 'org-production', 'project-alpha', 'principal-member', 'member', 'active', 'principal-owner', 121, 221);
                 INSERT INTO project_loadouts VALUES
                   ('org-production', 'project-alpha', 'production-default', 'principal-owner', 130, 230);
                 INSERT INTO access_audit VALUES
                   ('audit-owner', 140, 'correlation-1', 'principal-owner', 'org-production', 'project-alpha', 'project.read', 'project', 'sha256:alpha', 'allow', 'membership', 17, '{}');
                 INSERT INTO project_policy_publications VALUES
                   ('project-alpha', zeroblob(32), 9, 230);",
            )
            .unwrap();
    connection
        .execute_batch(
            "INSERT INTO access_admission_buckets VALUES
                   ('credential_peer', zeroblob(32), 300, 3, 303);
                 INSERT INTO access_security_events VALUES
                   ('security-deny', 304, 'credential_verify', 'deny',
                    'credential_invalid', zeroblob(32), NULL, '{}');",
        )
        .unwrap();
    validate_migratable(&connection, V5_SCHEMA_VERSION).unwrap();
    connection
}

fn logical_inventory(connection: &Connection) -> Vec<(String, i64, String)> {
    use rusqlite::types::ValueRef;

    let mut tables = connection
        .prepare(
            "SELECT name FROM sqlite_schema
                 WHERE type='table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
        )
        .unwrap();
    let names = tables
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    drop(tables);

    let mut inventory = Vec::with_capacity(names.len());
    for table in names {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
            .unwrap();
        let columns = statement.column_count();
        let mut rows = statement.query([]).unwrap();
        let mut count = 0_i64;
        let mut digest = Sha256::new();
        while let Some(row) = rows.next().unwrap() {
            count += 1;
            digest.update([0xff]);
            for index in 0..columns {
                match row.get_ref(index).unwrap() {
                    ValueRef::Null => digest.update([0]),
                    ValueRef::Integer(value) => {
                        digest.update([1]);
                        digest.update(value.to_be_bytes());
                    }
                    ValueRef::Real(value) => {
                        digest.update([2]);
                        digest.update(value.to_bits().to_be_bytes());
                    }
                    ValueRef::Text(value) => {
                        digest.update([3]);
                        digest.update(value.len().to_be_bytes());
                        digest.update(value);
                    }
                    ValueRef::Blob(value) => {
                        digest.update([4]);
                        digest.update(value.len().to_be_bytes());
                        digest.update(value);
                    }
                }
            }
        }
        let digest = digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        inventory.push((table, count, digest));
    }
    inventory
}

fn snapshot_into(connection: &Connection, path: &Path) {
    connection
        .execute("VACUUM INTO ?1", [path.to_string_lossy().as_ref()])
        .unwrap();
}

#[test]
fn migration_evidence_binds_checkpoint_and_replay_operation() {
    let directory = super::super::test_support::secure_tempdir();
    let database_path = directory.path().join("access-v5.db");
    let checkpoint_path = directory.path().join("access-v5.checkpoint.db");
    let evidence_path = directory.path().join("approval.json");
    let source = canonical_v5_schema().unwrap();
    snapshot_into(&source, &database_path);
    std::fs::copy(&database_path, &checkpoint_path).unwrap();
    let checkpoint_sha256 = sha256_file(&checkpoint_path).unwrap();
    let write_evidence = |operation_id: &str| {
        std::fs::write(
            &evidence_path,
            serde_json::to_vec(&serde_json::json!({
                "schema_version": "labby.access-migration-approval/v1",
                "operation_id": operation_id,
                "source_version": 5,
                "target_version": SCHEMA_VERSION,
                "target_fingerprint": SCHEMA_FINGERPRINT,
                "source_sha256": checkpoint_sha256,
                "checkpoint_path": checkpoint_path,
                "checkpoint_sha256": checkpoint_sha256,
                "activate": true
            }))
            .unwrap(),
        )
        .unwrap();
    };
    write_evidence("operation-one");
    let connection = Connection::open(&database_path).unwrap();
    let operation = verify_migration_evidence(&connection, 5, &evidence_path).unwrap();
    assert!(operation.marker_path.as_ref().unwrap().exists());
    write_evidence("operation-two");
    assert!(matches!(
        verify_migration_evidence(&connection, 5, &evidence_path),
        Err(AccessStoreError::MigrationEvidenceInvalid { .. })
    ));
}

fn write_approval(
    evidence_path: &Path,
    checkpoint_path: &Path,
    source_version: i64,
    operation_id: &str,
) {
    let checkpoint_sha256 = sha256_file(checkpoint_path).unwrap();
    std::fs::write(
        evidence_path,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": "labby.access-migration-approval/v1",
            "operation_id": operation_id,
            "source_version": source_version,
            "target_version": SCHEMA_VERSION,
            "target_fingerprint": SCHEMA_FINGERPRINT,
            "checkpoint_path": checkpoint_path,
            "checkpoint_sha256": checkpoint_sha256,
            "activate": true
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn every_legacy_version_is_gated_and_the_gate_runs_end_to_end() {
    // Each supported legacy version is refused without evidence, before
    // any transform runs; nothing crosses implicitly.
    let fixtures: [(i64, fn() -> Connection); 6] = [
        (V2_SCHEMA_VERSION, canonical_v2),
        (V3_SCHEMA_VERSION, canonical_v3),
        (V4_SCHEMA_VERSION, canonical_v4),
        (V5_SCHEMA_VERSION, canonical_v5),
        (V7_SCHEMA_VERSION, legacy_v7),
        (V8_SCHEMA_VERSION, canonical_v8_store),
    ];
    for (version, fixture) in fixtures {
        let mut connection = fixture();
        assert!(matches!(
            migrate_with_evidence(
                &mut connection,
                &MigrationEvidenceSource::Path(PathBuf::from("/nonexistent/approval.json"))
            ),
            Err(AccessStoreError::MigrationEvidenceInvalid { .. })
        ));
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            version
        );
    }

    // End to end: a WAL-mode v5 store whose committed rows still live in
    // its WAL (so its main file bytes differ from the consolidated
    // checkpoint) migrates with a logically bound approval document, and
    // the completion marker is published after commit.
    let directory = super::super::test_support::secure_tempdir();
    let database_path = directory.path().join("access.db");
    let checkpoint_path = directory.path().join("access.checkpoint.db");
    let evidence_path = directory.path().join("approval.json");
    let source = production_shaped_v5();
    snapshot_into(&source, &database_path);
    drop(source);
    let mut live = Connection::open(&database_path).unwrap();
    live.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    live.execute(
        "INSERT INTO projects VALUES('project-gamma','org-production','Gamma','active',1,300,300)",
        [],
    )
    .unwrap();
    // Consolidated checkpoint of the quiesced source (includes WAL frames).
    snapshot_into(&live, &checkpoint_path);
    assert_ne!(
        sha256_file(&database_path).unwrap(),
        sha256_file(&checkpoint_path).unwrap(),
        "the WAL-diverged main file must not be required to match the checkpoint byte-for-byte"
    );
    assert!(matches!(
        migrate_with_evidence(&mut live, &MigrationEvidenceSource::Environment),
        Err(AccessStoreError::MigrationApprovalRequired { found: 5 })
    ));
    write_approval(
        &evidence_path,
        &checkpoint_path,
        V5_SCHEMA_VERSION,
        "gate-e2e",
    );
    live.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(
        &mut live,
        &MigrationEvidenceSource::Path(evidence_path.clone()),
    )
    .unwrap();
    super::super::integrity::validate(&live).unwrap();
    let marker = std::fs::read_to_string(
        database_path.with_extension(format!("migration-v{SCHEMA_VERSION}.state")),
    )
    .unwrap();
    assert!(marker.starts_with("complete\noperation_id=gate-e2e\n"));
    assert_eq!(
        live.query_row("SELECT count(*) FROM projects", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        2
    );

    // A checkpoint that does not logically match the live source is refused.
    let other_directory = super::super::test_support::secure_tempdir();
    let other_path = other_directory.path().join("access.db");
    let stale_checkpoint = other_directory.path().join("stale.db");
    let stale_evidence = other_directory.path().join("approval.json");
    let source = production_shaped_v5();
    snapshot_into(&source, &stale_checkpoint);
    source
            .execute(
                "INSERT INTO projects VALUES('project-delta','org-production','Delta','active',1,301,301)",
                [],
            )
            .unwrap();
    snapshot_into(&source, &other_path);
    drop(source);
    let mut diverged = Connection::open(&other_path).unwrap();
    write_approval(
        &stale_evidence,
        &stale_checkpoint,
        V5_SCHEMA_VERSION,
        "stale",
    );
    assert!(matches!(
        migrate_with_evidence(&mut diverged, &MigrationEvidenceSource::Path(stale_evidence)),
        Err(AccessStoreError::MigrationEvidenceInvalid { reason })
            if reason.contains("logically")
    ));
    assert_eq!(
        diverged
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        V5_SCHEMA_VERSION
    );
}

#[test]
fn migration_evidence_file_size_is_bounded() {
    let directory = super::super::test_support::secure_tempdir();
    let evidence_path = directory.path().join("oversized-approval.json");
    std::fs::write(&evidence_path, vec![b'x'; MAX_MIGRATION_EVIDENCE_BYTES + 1]).unwrap();
    let connection = Connection::open_in_memory().unwrap();

    assert!(matches!(
        verify_migration_evidence(&connection, V5_SCHEMA_VERSION, &evidence_path),
        Err(AccessStoreError::MigrationEvidenceInvalid { reason })
            if reason.contains("size limit")
    ));
}

#[test]
fn fresh_database_contains_bounded_credential_schema() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&connection).unwrap();

    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
    for table in [
        "access_installations",
        "bootstrap_proofs",
        "project_credentials",
        "credential_idempotency",
        "access_tombstones",
    ] {
        assert!(
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                    [table],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
        );
    }
}

#[test]
fn canonical_v2_upgrades_atomically_and_preserves_metadata() {
    let mut connection = canonical_v2();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&connection).unwrap();
    let metadata = connection
        .query_row(
            "SELECT schema_version,schema_fingerprint,global_revision,
                        bootstrap_generation,bootstrap_identity_fingerprint
                 FROM access_metadata WHERE singleton=1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        metadata,
        (SCHEMA_VERSION, SCHEMA_FINGERPRINT.into(), 7, 0, None)
    );
}

#[test]
fn canonical_v3_upgrades_atomically_with_empty_policy_epoch_registry() {
    let mut connection = canonical_v3();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    let canonical = canonical_current_schema().unwrap();
    assert_eq!(
        schema_manifest(&connection).unwrap(),
        schema_manifest(&canonical).unwrap()
    );
    super::super::integrity::validate(&connection).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT global_revision FROM access_metadata", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        9
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM project_policy_publications",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
fn canonical_v4_adds_bounded_security_tables_atomically() {
    let mut connection = canonical_v4();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    let expected = canonical_current_schema().unwrap();
    assert_eq!(
        schema_manifest(&connection).unwrap(),
        schema_manifest(&expected).unwrap()
    );
    super::super::integrity::validate(&connection).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM access_admission_buckets", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM access_security_events", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn canonical_v6_adds_empty_dev_container_ledger_atomically() {
    let mut connection = canonical_v6_schema().unwrap();
    connection
            .execute(
                "INSERT INTO access_metadata(singleton,schema_version,schema_fingerprint,global_revision,updated_at,bootstrap_generation,bootstrap_identity_fingerprint) VALUES(1,?1,?2,11,100,0,NULL)",
                params![V6_SCHEMA_VERSION, V6_SCHEMA_FINGERPRINT],
            )
            .unwrap();
    connection
        .pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", V6_SCHEMA_VERSION)
        .unwrap();

    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();

    super::super::integrity::validate(&connection).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
    for table in [
        "dev_container_templates",
        "dev_container_owner_quotas",
        "dev_container_instances",
        "dev_container_ledger",
    ] {
        assert_eq!(
            connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn v5_bootstrap_migrates_to_explicit_platform_admin_and_initial_team_owner() {
    let mut connection = canonical_v5();
    let identity =
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap();
    let fingerprint = identity.safe_fingerprint();
    connection
        .execute_batch(
            "INSERT INTO organizations VALUES
                   ('bootstrap-local','Local','active',0,100,100);
                 INSERT INTO principals VALUES
                   ('bootstrap-owner','bootstrap-local','user','active',NULL,100,100);
                 INSERT INTO principal_links VALUES
                   ('bootstrap-owner-link','bootstrap-owner','local_credential',NULL,NULL,
                    'static-bearer:primary','active',1,1,100,100);
                 INSERT INTO projects VALUES
                   ('bootstrap-default','bootstrap-local','Default','active',0,100,100);
                 INSERT INTO project_memberships VALUES
                   ('bootstrap-owner-membership','bootstrap-local','bootstrap-default',
                    'bootstrap-owner','owner','active','bootstrap-owner',100,100);",
        )
        .unwrap();
    connection.execute("INSERT INTO access_audit VALUES('bootstrap-owner-audit',100,NULL,'bootstrap-owner','bootstrap-local','bootstrap-default','access.bootstrap_owner','project',?1,'allow','explicit_owner_bootstrap',0,'{}')", [&fingerprint]).unwrap();
    connection.execute("UPDATE access_metadata SET global_revision=1,bootstrap_generation=1,bootstrap_identity_fingerprint=?1,updated_at=100", [&fingerprint]).unwrap();

    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&connection).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema
                     WHERE name IN ('authority_outbox_sequences',
                                    'authority_projection_outbox',
                                    'enqueue_authority_projection_after_audit')",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        3,
        "a v5 upgrade must install the complete v7 authority projection outbox",
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT principal_id,status,authority_epoch FROM platform_administrators",
                [],
                |row| Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?
                )),
            )
            .unwrap(),
        ("bootstrap-owner".into(), "active".into(), 1)
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT team_id,principal_id,role,status,membership_epoch
                     FROM team_memberships",
                [],
                |row| Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?
                )),
            )
            .unwrap(),
        (
            "bootstrap-initial-team".into(),
            "bootstrap-owner".into(),
            "owner".into(),
            "active".into(),
            1
        )
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM access_audit
                     WHERE event_id IN ('bootstrap-platform-admin-audit',
                                        'bootstrap-initial-team-audit')",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        2
    );
    assert!(
        connection
            .execute(
                "UPDATE team_memberships SET status='revoked',revoked_at=999
                     WHERE membership_id='bootstrap-initial-team-owner'",
                [],
            )
            .is_err(),
        "the last active Team owner must not be revocable"
    );
}

#[test]
fn production_shaped_v4_rehearsal_preserves_inventory_reopens_and_restores() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("production-v4.db");
    let checkpoint_path = directory.path().join("production-v4.backup.db");
    let restored_path = directory.path().join("restored-v4.db");

    let source = production_shaped_v4();
    let before = logical_inventory(&source);
    snapshot_into(&source, &source_path);
    snapshot_into(&source, &checkpoint_path);
    drop(source);

    let mut migrated = Connection::open(&source_path).unwrap();
    migrated.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(&mut migrated, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&migrated).unwrap();
    assert_eq!(
        migrated
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
    let after = logical_inventory(&migrated);
    for (table, expected_count, expected_digest) in &before {
        if matches!(
            table.as_str(),
            "access_metadata" | "access_admission_buckets" | "access_security_events"
        ) {
            continue;
        }
        let (_, actual_count, actual_digest) = after
            .iter()
            .find(|(candidate, _, _)| candidate == table)
            .unwrap_or_else(|| panic!("table disappeared: {table}"));
        assert_eq!(
            actual_count, expected_count,
            "row count changed for {table}"
        );
        assert_eq!(
            actual_digest, expected_digest,
            "content changed for {table}"
        );
    }
    drop(migrated);

    for _ in 0..2 {
        let reopened = Connection::open(&source_path).unwrap();
        reopened.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        super::super::integrity::validate(&reopened).unwrap();
    }

    std::fs::copy(&checkpoint_path, &restored_path).unwrap();
    let restored = Connection::open(&restored_path).unwrap();
    restored.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    validate_migratable(&restored, V4_SCHEMA_VERSION).unwrap();
    assert_eq!(logical_inventory(&restored), before);
    assert_eq!(
        restored
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        V4_SCHEMA_VERSION
    );
}

#[test]
fn production_shaped_v5_checkpoint_restores_exact_logical_inventory() {
    let directory = tempfile::tempdir().unwrap();
    let checkpoint_path = directory.path().join("production-v5.backup.db");
    let restored_path = directory.path().join("restored-v5.db");
    let migrated_path = directory.path().join("migrated-v6.db");
    let source = production_shaped_v5();
    let expected = logical_inventory(&source);
    snapshot_into(&source, &checkpoint_path);
    drop(source);

    std::fs::copy(&checkpoint_path, &restored_path).unwrap();
    std::fs::copy(&checkpoint_path, &migrated_path).unwrap();
    let mut migrated = Connection::open(&migrated_path).unwrap();
    migrated.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(&mut migrated, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&migrated).unwrap();
    drop(migrated);

    for _ in 0..2 {
        let restored = Connection::open(&restored_path).unwrap();
        restored.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        validate_migratable(&restored, V5_SCHEMA_VERSION).unwrap();
        assert_eq!(logical_inventory(&restored), expected);
        assert_eq!(
            restored
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            V5_SCHEMA_VERSION
        );
    }
}

#[test]
fn rehearsal_failures_leave_v4_inventory_and_version_unchanged() {
    let mut malformed = production_shaped_v4();
    malformed
        .execute_batch("DROP INDEX project_credentials_authority;")
        .unwrap();
    let malformed_before = logical_inventory(&malformed);
    assert!(matches!(
        migrate_with_evidence(&mut malformed, &MigrationEvidenceSource::UnitFixture),
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest"
        })
    ));
    assert_eq!(logical_inventory(&malformed), malformed_before);
    assert_eq!(
        malformed
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        V4_SCHEMA_VERSION
    );

    let mut read_only = production_shaped_v4();
    let read_only_before = logical_inventory(&read_only);
    read_only.execute_batch("PRAGMA query_only=ON;").unwrap();
    assert!(matches!(
        migrate_with_evidence(&mut read_only, &MigrationEvidenceSource::UnitFixture),
        Err(AccessStoreError::ReadOnly)
    ));
    assert_eq!(logical_inventory(&read_only), read_only_before);
    assert_eq!(
        read_only
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        V4_SCHEMA_VERSION
    );
}

#[test]
fn altered_v3_manifest_refuses_without_advancing_version() {
    let mut connection = canonical_v3();
    connection.execute_batch("DROP INDEX project_credentials_authority; CREATE INDEX project_credentials_authority ON project_credentials(project_id);").unwrap();
    assert!(matches!(
        migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture),
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest"
        })
    ));
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        V3_SCHEMA_VERSION
    );
}

#[test]
fn migrated_file_reopens_at_exact_current_schema() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("access.db");
    let mut connection = Connection::open(&path).unwrap();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    drop(connection);

    let reopened = Connection::open(path).unwrap();
    reopened.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    super::super::integrity::validate(&reopened).unwrap();
}

#[test]
fn altered_v2_manifest_refuses_without_advancing_version() {
    let mut connection = canonical_v2();
    connection.execute_batch("DROP INDEX principal_links_local_unique; CREATE INDEX principal_links_local_unique ON principal_links(credential_id);").unwrap();
    assert!(matches!(
        migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture),
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest"
        })
    ));
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        V2_SCHEMA_VERSION
    );
}

#[test]
fn newer_schema_is_refused_without_mutation() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    assert!(matches!(
        migrate(&mut connection),
        Err(AccessStoreError::UnsupportedSchema { found, supported })
            if found == SCHEMA_VERSION + 1 && supported == SCHEMA_VERSION
    ));
}

#[test]
fn digest_status_and_attempt_constraints_fail_closed() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    let short_digest = vec![0_u8; 31];
    assert!(
        connection
            .execute(
                "INSERT INTO bootstrap_proofs(
                proof_id,prepare_id,installation_id,installation_generation,proof_digest,
                manifest_digest,request_digest,idempotency_digest,credential_id,
                credential_digest,proof_generation,semantic_attempts,status,created_at,
                expires_at,updated_at
             ) VALUES('proof','prepare','install',1,?1,zeroblob(32),zeroblob(32),
                      randomblob(32),'credential',randomblob(32),1,0,'active',1,2,1)",
                [&short_digest],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "INSERT INTO access_tombstones(
                tombstone_id,installation_id,artifact_kind,public_id,canonical_digest,
                artifact_generation,reason_code,created_at
             ) VALUES('tombstone','install','unknown','id',zeroblob(32),1,'test',1)",
                [],
            )
            .is_err()
    );
}

#[test]
fn migration_classifies_existing_rows_as_installation_or_bootstrap_personal_never_team() {
    let mut connection = production_shaped_v5();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate_with_evidence(&mut connection, &MigrationEvidenceSource::UnitFixture).unwrap();
    super::super::integrity::validate(&connection).unwrap();
    // The production-shaped v5 fixture has bootstrap generation 0: no
    // bootstrap Principal exists, so no platform administrator or Team is
    // seeded and no pre-existing Project is assigned to any Team.
    let (administrators, teams, memberships, assignments): (i64, i64, i64, i64) = connection
        .query_row(
            "SELECT (SELECT count(*) FROM platform_administrators),
                        (SELECT count(*) FROM groups),
                        (SELECT count(*) FROM team_memberships),
                        (SELECT count(*) FROM team_project_assignments)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (administrators, teams, memberships, assignments),
        (0, 0, 0, 0)
    );
    // Direct Project memberships survive as-is and receive epoch 1.
    assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM project_memberships m JOIN project_membership_epochs e ON e.membership_id=m.membership_id WHERE e.epoch=1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            2
        );
    assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM principals p JOIN principal_epochs e ON e.principal_id=p.principal_id WHERE e.epoch=1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            2
        );
}
