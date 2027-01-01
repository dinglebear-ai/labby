use rusqlite::{Connection, TransactionBehavior, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use super::error::{AccessStoreError, AccessStoreResult};

use super::credential_schema;

pub const SCHEMA_VERSION: i64 = 9;
const MAX_MIGRATION_EVIDENCE_BYTES: usize = 128 * 1024;
pub(super) const APPLICATION_ID: i64 = 0x4c_41_43_31;
pub(super) const SCHEMA_FINGERPRINT: &str = "labby-access-v9-20260918";
pub(super) const V8_SCHEMA_VERSION: i64 = 8;
pub(super) const V8_SCHEMA_FINGERPRINT: &str = "labby-access-v8-20260916";
/// The superseded v8 expansion shipped by #652.
///
/// #680 rolled main back to v7 because that expansion created tables no
/// consumer read; the v8 re-pin then landed without three of them. A store
/// that ran the intermediate build reports `user_version = 8` with this
/// fingerprint, so it is current by version but not by shape.
pub(super) const V8_LEGACY_SCHEMA_FINGERPRINT: &str = "labby-access-v8-20260913";
/// Tables the superseded v8 expansion created that current v8 does not define.
const V8_LEGACY_OBSOLETE_TABLES: [&str; 3] = [
    "agent_session_evidence",
    "agent_session_requests",
    "agent_task_inputs",
];
/// Exact schema carried by the superseded v8 build. Compatibility is allowed
/// only when the entire store manifest matches this audited shape.
const V8_LEGACY_EXECUTION_EVIDENCE_SCHEMA: &str = r"
CREATE TABLE agent_session_evidence (
    session_id TEXT PRIMARY KEY REFERENCES agent_sessions(session_id),
    input_digest TEXT NOT NULL,
    input_text TEXT NOT NULL CHECK(length(CAST(input_text AS BLOB)) <= 1048576),
    output_digest TEXT,
    transcript TEXT CHECK(transcript IS NULL OR length(CAST(transcript AS BLOB)) <= 1048576),
    error_code TEXT CHECK(error_code IS NULL OR length(error_code) <= 128),
    resumed_from_session_id TEXT REFERENCES agent_sessions(session_id),
    updated_at INTEGER NOT NULL,
    completed_at INTEGER
) STRICT;
CREATE TABLE agent_task_inputs (
    task_id TEXT PRIMARY KEY REFERENCES agent_tasks(task_id),
    input_digest TEXT NOT NULL,
    input_text TEXT NOT NULL CHECK(length(CAST(input_text AS BLOB)) <= 1048576)
) STRICT;
CREATE TABLE agent_session_requests (
    principal_id TEXT NOT NULL,
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('installation','personal','team','project')),
    owner_id TEXT NOT NULL,
    request_key TEXT NOT NULL CHECK(length(request_key) BETWEEN 1 AND 256),
    operation TEXT NOT NULL CHECK(operation IN ('run','resume')),
    agent_id TEXT NOT NULL REFERENCES agent_definitions(agent_id) ON DELETE RESTRICT,
    agent_version INTEGER NOT NULL CHECK(agent_version > 0),
    input_digest TEXT NOT NULL,
    resumed_from_session_id TEXT REFERENCES agent_sessions(session_id) ON DELETE RESTRICT,
    session_id TEXT NOT NULL UNIQUE REFERENCES agent_sessions(session_id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(principal_id,owner_kind,owner_id,request_key),
    CHECK((operation = 'run' AND resumed_from_session_id IS NULL)
       OR (operation = 'resume' AND resumed_from_session_id IS NOT NULL))
) STRICT;
";
pub(super) const V7_SCHEMA_VERSION: i64 = 7;
pub(super) const V7_SCHEMA_FINGERPRINT: &str = "labby-access-v7-20260905";
pub(super) const V6_SCHEMA_VERSION: i64 = 6;
pub(super) const V6_SCHEMA_FINGERPRINT: &str = "labby-access-v6-20260905";
pub(super) const V5_SCHEMA_VERSION: i64 = 5;
pub(super) const V5_SCHEMA_FINGERPRINT: &str = "labby-access-v5-20260827";
pub(super) const V4_SCHEMA_VERSION: i64 = 4;
pub(super) const V4_SCHEMA_FINGERPRINT: &str = "labby-access-v4-20260827";
pub(super) const V3_SCHEMA_VERSION: i64 = 3;
pub(super) const V3_SCHEMA_FINGERPRINT: &str = "labby-access-v3-20260827";
pub(super) const V1_SCHEMA_VERSION: i64 = 1;
pub(super) const V1_SCHEMA_FINGERPRINT: &str = "labby-access-v1-20260823";
pub(super) const V2_SCHEMA_VERSION: i64 = 2;
pub(super) const V2_SCHEMA_FINGERPRINT: &str = "labby-access-v2-20260823";
pub(super) const V2_METADATA_SCHEMA: &str = "
CREATE TABLE access_metadata (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    schema_version INTEGER NOT NULL CHECK(schema_version = 2),
    schema_fingerprint TEXT NOT NULL,
    global_revision INTEGER NOT NULL CHECK(global_revision >= 0),
    updated_at INTEGER NOT NULL,
    bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)),
    bootstrap_identity_fingerprint TEXT,
    CHECK (
      (bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL)
      OR
      (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL
       AND length(trim(bootstrap_identity_fingerprint)) > 0)
    )
) STRICT;
";

/// Where migration approval evidence comes from.
///
/// Every schema crossing (v1 through v6 to the current version) is gated:
/// an old store never migrates implicitly on open.
#[derive(Clone, Debug)]
pub enum MigrationEvidenceSource {
    /// `LABBY_ACCESS_MIGRATION_EVIDENCE` names the approval document.
    Environment,
    /// An explicit approval document path (operator tooling and tests).
    Path(PathBuf),
    /// Unit migration fixtures exercising the transform itself, never a
    /// production-shaped store. Only constructible from tests.
    #[cfg(any(test, feature = "testkit"))]
    UnitFixture,
}

pub(super) fn migrate(connection: &mut Connection) -> AccessStoreResult<()> {
    migrate_with_evidence(connection, &MigrationEvidenceSource::Environment)
}

pub(super) fn migrate_with_evidence(
    connection: &mut Connection,
    evidence: &MigrationEvidenceSource,
) -> AccessStoreResult<()> {
    let found = connection
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(super::store::map_sqlite_error)?;
    if found > SCHEMA_VERSION {
        return Err(AccessStoreError::UnsupportedSchema {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    // A superseded-v8 store reports `user_version = 8` but not the canonical
    // v8 shape. It is first repaired onto canonical v8 and then continues
    // through the ordinary v8 -> current chain, all under one approval.
    let legacy_v8 = found == V8_SCHEMA_VERSION
        && stored_schema_fingerprint(connection)?.as_deref() == Some(V8_LEGACY_SCHEMA_FINGERPRINT);
    if legacy_v8 {
        // A matching fingerprint is only a hint. Prove the complete audited
        // legacy shape before asking for approval or making any mutation.
        validate_legacy_v8_before_migration(connection)?;
    }
    let migration_operation = if (found > 0 && found < SCHEMA_VERSION) || legacy_v8 {
        Some(require_migration_evidence(connection, found, evidence)?)
    } else {
        None
    };
    if legacy_v8 {
        migrate_legacy_v8(connection)?;
    }
    migrate_found(connection, found)?;
    if found == SCHEMA_VERSION {
        // A current-version store is a no-op only when it is actually the
        // exact current schema. Unknown fingerprints or same-version drift
        // must fail here rather than relying on a later AccessStore open
        // validation to catch them. Keep all validation reads on one snapshot:
        // another connection may bootstrap the store while this one opens.
        let validation = connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(super::store::map_sqlite_error)?;
        super::integrity::validate(&validation)?;
        validation
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    if let Some(operation) = &migration_operation {
        complete_migration_operation(operation);
    }
    Ok(())
}

fn stored_schema_fingerprint(connection: &Connection) -> AccessStoreResult<Option<String>> {
    match connection.query_row(
        "SELECT schema_fingerprint FROM access_metadata WHERE singleton = 1",
        [],
        |row| row.get::<_, String>(0),
    ) {
        Ok(fingerprint) => Ok(Some(fingerprint)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(super::store::map_sqlite_error(error)),
    }
}

pub(super) fn canonical_legacy_v8_schema() -> AccessStoreResult<Connection> {
    let connection = canonical_v8_schema()?;
    connection
        .execute_batch(V8_LEGACY_EXECUTION_EVIDENCE_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    Ok(connection)
}

fn validate_legacy_v8_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let metadata = read_legacy_metadata(connection)?;
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(super::store::map_sqlite_error)?;
    if metadata.schema_version != V8_SCHEMA_VERSION
        || metadata.schema_fingerprint != V8_LEGACY_SCHEMA_FINGERPRINT
        || metadata.global_revision < 0
        || !metadata.has_valid_bootstrap_fields()
        || application_id != APPLICATION_ID
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    if schema_manifest(connection)? != schema_manifest(&canonical_legacy_v8_schema()?)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    validate_pre_migration_integrity(connection)?;
    super::integrity::validate_bootstrap_state(connection, metadata.bootstrap_generation)?;
    super::integrity::validate_team_authority(connection, metadata.bootstrap_generation)
}

/// Reconcile a superseded-v8 store onto the canonical v8 shape.
///
/// The caller then runs the ordinary v8 -> current migration on the result.
///
/// The only structural difference is the three execution-evidence tables the
/// current expansion never defines. They are dropped when empty. Rows in them
/// mean this store served a build whose data this transform cannot map, so it
/// is refused rather than silently discarded; the caller keeps the untouched
/// store and an operator decides.
fn migrate_legacy_v8(connection: &mut Connection) -> AccessStoreResult<()> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .map_err(super::store::map_sqlite_error)?;
    validate_legacy_v8_before_migration(&transaction)?;
    for table in V8_LEGACY_OBSOLETE_TABLES {
        let present: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
                params![table],
                |row| row.get(0),
            )
            .map_err(super::store::map_sqlite_error)?;
        if !present {
            continue;
        }
        let rows: i64 = transaction
            .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
                row.get(0)
            })
            .map_err(super::store::map_sqlite_error)?;
        if rows > 0 {
            return Err(AccessStoreError::IntegrityViolation {
                check: "legacy_v8_obsolete_payloads",
            });
        }
        transaction
            .execute_batch(&format!("DROP TABLE \"{table}\""))
            .map_err(super::store::map_sqlite_error)?;
    }
    transaction
        .execute(
            "UPDATE access_metadata SET schema_fingerprint = ?1, updated_at = unixepoch()
             WHERE singleton = 1",
            params![V8_SCHEMA_FINGERPRINT],
        )
        .map_err(super::store::map_sqlite_error)?;
    // Prove the post-transform store is exactly the canonical v8 shape before
    // publishing the transaction; the v8 -> current step revalidates it.
    validate_v8_before_migration(&transaction)?;
    transaction
        .commit()
        .map_err(super::store::map_sqlite_error)?;
    Ok(())
}

fn migrate_found(connection: &mut Connection, found: i64) -> AccessStoreResult<()> {
    if found == 0 {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch(SCHEMA_V2_METADATA)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch(DOMAIN_SCHEMA)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute(
                "INSERT INTO access_metadata(
                singleton, schema_version, schema_fingerprint, global_revision, updated_at,
                bootstrap_generation, bootstrap_identity_fingerprint
             ) VALUES (1, ?1, ?2, 0, unixepoch(), 0, NULL)",
                params![SCHEMA_VERSION, SCHEMA_FINGERPRINT],
            )
            .map_err(super::store::map_sqlite_error)?;
        install_team_schema_and_seed(&transaction)?;
        install_dev_container_schema(&transaction)?;
        install_v7_expansion(&transaction)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
        return Ok(());
    }
    if found == V1_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        super::integrity::validate_v1_before_migration(&transaction)?;
        rebuild_metadata_from_v1(&transaction)?;
        install_team_schema_and_seed(&transaction)?;
        install_dev_container_schema(&transaction)?;
        install_v7_expansion(&transaction)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
        return Ok(());
    }
    if found == V2_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        validate_v2_before_migration(&transaction)?;
        rebuild_metadata_from_v2(&transaction)?;
        install_team_schema_and_seed(&transaction)?;
        install_dev_container_schema(&transaction)?;
        install_v7_expansion(&transaction)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    if found == V3_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        validate_v3_before_migration(&transaction)?;
        transaction
            .execute_batch(
                "ALTER TABLE access_metadata RENAME TO access_metadata_v3;
                CREATE TABLE access_metadata (
                    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                    schema_version INTEGER NOT NULL CHECK(schema_version = 9),
                    schema_fingerprint TEXT NOT NULL,
                    global_revision INTEGER NOT NULL CHECK(global_revision >= 0),
                    updated_at INTEGER NOT NULL,
                    bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)),
                    bootstrap_identity_fingerprint TEXT,
                    CHECK (
                      (bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL)
                      OR
                      (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL
                        AND length(trim(bootstrap_identity_fingerprint)) > 0)
                    )
                ) STRICT;
                CREATE TABLE project_policy_publications (
                    project_id TEXT PRIMARY KEY CHECK(length(trim(project_id)) > 0),
                    policy_fingerprint BLOB NOT NULL CHECK(length(policy_fingerprint) = 32),
                    policy_epoch INTEGER NOT NULL CHECK(policy_epoch > 0),
                    updated_at INTEGER NOT NULL
                ) STRICT;
                CREATE TABLE access_admission_buckets ( admission_class TEXT NOT NULL CHECK(admission_class IN ('proof_global','proof_peer','credential_global','credential_peer')), bucket_fingerprint BLOB NOT NULL CHECK(length(bucket_fingerprint) = 32), window_started_at INTEGER NOT NULL, attempts INTEGER NOT NULL CHECK(attempts BETWEEN 0 AND 64), updated_at INTEGER NOT NULL, PRIMARY KEY(admission_class, bucket_fingerprint) ) STRICT;
                CREATE INDEX access_admission_buckets_updated ON access_admission_buckets(updated_at);
                CREATE TABLE access_security_events ( event_id TEXT PRIMARY KEY CHECK(length(event_id) BETWEEN 1 AND 96), occurred_at INTEGER NOT NULL, event_kind TEXT NOT NULL CHECK(event_kind IN ('proof','credential_verify','credential_issue','credential_revoke')), decision TEXT NOT NULL CHECK(decision IN ('allow','deny')), reason_code TEXT NOT NULL CHECK(length(reason_code) BETWEEN 1 AND 64), target_fingerprint BLOB NOT NULL CHECK(length(target_fingerprint) = 32), peer_fingerprint BLOB CHECK(peer_fingerprint IS NULL OR length(peer_fingerprint) = 32), metadata_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(metadata_json) AND length(metadata_json) <= 1024) ) STRICT;
                CREATE INDEX access_security_events_retention ON access_security_events(occurred_at, event_id);",
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute(
                "INSERT INTO access_metadata SELECT singleton,?1,?2,global_revision,updated_at,bootstrap_generation,bootstrap_identity_fingerprint FROM access_metadata_v3",
                params![SCHEMA_VERSION, SCHEMA_FINGERPRINT],
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch("DROP TABLE access_metadata_v3;")
            .map_err(super::store::map_sqlite_error)?;
        install_team_schema_and_seed(&transaction)?;
        install_dev_container_schema(&transaction)?;
        install_v7_expansion(&transaction)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    if found == V4_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        validate_v4_before_migration(&transaction)?;
        transaction.execute_batch("CREATE TABLE access_admission_buckets ( admission_class TEXT NOT NULL CHECK(admission_class IN ('proof_global','proof_peer','credential_global','credential_peer')), bucket_fingerprint BLOB NOT NULL CHECK(length(bucket_fingerprint) = 32), window_started_at INTEGER NOT NULL, attempts INTEGER NOT NULL CHECK(attempts BETWEEN 0 AND 64), updated_at INTEGER NOT NULL, PRIMARY KEY(admission_class, bucket_fingerprint) ) STRICT; CREATE INDEX access_admission_buckets_updated ON access_admission_buckets(updated_at); CREATE TABLE access_security_events ( event_id TEXT PRIMARY KEY CHECK(length(event_id) BETWEEN 1 AND 96), occurred_at INTEGER NOT NULL, event_kind TEXT NOT NULL CHECK(event_kind IN ('proof','credential_verify','credential_issue','credential_revoke')), decision TEXT NOT NULL CHECK(decision IN ('allow','deny')), reason_code TEXT NOT NULL CHECK(length(reason_code) BETWEEN 1 AND 64), target_fingerprint BLOB NOT NULL CHECK(length(target_fingerprint) = 32), peer_fingerprint BLOB CHECK(peer_fingerprint IS NULL OR length(peer_fingerprint) = 32), metadata_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(metadata_json) AND length(metadata_json) <= 1024) ) STRICT; CREATE INDEX access_security_events_retention ON access_security_events(occurred_at, event_id); ALTER TABLE access_metadata RENAME TO access_metadata_v4; CREATE TABLE access_metadata (singleton INTEGER PRIMARY KEY CHECK(singleton = 1), schema_version INTEGER NOT NULL CHECK(schema_version = 9), schema_fingerprint TEXT NOT NULL, global_revision INTEGER NOT NULL CHECK(global_revision >= 0), updated_at INTEGER NOT NULL, bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)), bootstrap_identity_fingerprint TEXT, CHECK ( (bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL) OR (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL AND length(trim(bootstrap_identity_fingerprint)) > 0) ) ) STRICT;").map_err(super::store::map_sqlite_error)?;
        transaction.execute("INSERT INTO access_metadata SELECT singleton,?1,?2,global_revision,updated_at,bootstrap_generation,bootstrap_identity_fingerprint FROM access_metadata_v4",params![SCHEMA_VERSION,SCHEMA_FINGERPRINT]).map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch("DROP TABLE access_metadata_v4;")
            .map_err(super::store::map_sqlite_error)?;
        install_team_schema_and_seed(&transaction)?;
        install_dev_container_schema(&transaction)?;
        install_v7_expansion(&transaction)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    if found == V5_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        validate_v5_before_migration(&transaction)?;
        transaction
            .execute_batch(
                "ALTER TABLE access_metadata RENAME TO access_metadata_v5;
                 CREATE TABLE access_metadata (
                    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                    schema_version INTEGER NOT NULL CHECK(schema_version = 9),
                    schema_fingerprint TEXT NOT NULL,
                    global_revision INTEGER NOT NULL CHECK(global_revision >= 0),
                    updated_at INTEGER NOT NULL,
                    bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)),
                    bootstrap_identity_fingerprint TEXT,
                    CHECK ((bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL)
                      OR (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL
                        AND length(trim(bootstrap_identity_fingerprint)) > 0))
                 ) STRICT;",
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute(
                "INSERT INTO access_metadata
                 SELECT singleton,?1,?2,global_revision,updated_at,
                        bootstrap_generation,bootstrap_identity_fingerprint
                 FROM access_metadata_v5",
                params![SCHEMA_VERSION, SCHEMA_FINGERPRINT],
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch("DROP TABLE access_metadata_v5;")
            .map_err(super::store::map_sqlite_error)?;
        install_team_schema_and_seed(&transaction)?;
        install_dev_container_schema(&transaction)?;
        install_v7_expansion(&transaction)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    if found == V6_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        validate_v6_before_migration(&transaction)?;
        let bootstrap_trigger = transaction
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='seed_bootstrap_team_authority'",
                [],
                |row| row.get::<_, String>(0),
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch("DROP TRIGGER seed_bootstrap_team_authority;")
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch(
                "ALTER TABLE access_metadata RENAME TO access_metadata_v6;
                 CREATE TABLE access_metadata (
                    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                    schema_version INTEGER NOT NULL CHECK(schema_version = 9),
                    schema_fingerprint TEXT NOT NULL,
                    global_revision INTEGER NOT NULL CHECK(global_revision >= 0),
                    updated_at INTEGER NOT NULL,
                    bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)),
                    bootstrap_identity_fingerprint TEXT,
                    CHECK ((bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL)
                      OR (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL
                        AND length(trim(bootstrap_identity_fingerprint)) > 0))
                 ) STRICT;",
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction.execute("INSERT INTO access_metadata SELECT singleton,?1,?2,global_revision,updated_at,bootstrap_generation,bootstrap_identity_fingerprint FROM access_metadata_v6", params![SCHEMA_VERSION, SCHEMA_FINGERPRINT]).map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch("DROP TABLE access_metadata_v6;")
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch(&bootstrap_trigger)
            .map_err(super::store::map_sqlite_error)?;
        install_dev_container_schema(&transaction)?;
        install_v7_expansion(&transaction)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    if found == V7_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        validate_v7_before_migration(&transaction)?;
        let bootstrap_trigger: String = transaction.query_row(
            "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='seed_bootstrap_team_authority'",
            [], |row| row.get(0)).map_err(super::store::map_sqlite_error)?;
        transaction.execute_batch("DROP TRIGGER seed_bootstrap_team_authority; ALTER TABLE access_metadata RENAME TO access_metadata_v7;")
            .map_err(super::store::map_sqlite_error)?;
        // Reuse only the metadata table; credential tables already exist.
        let metadata = SCHEMA_V2_METADATA
            .split("STRICT;")
            .next()
            .ok_or(AccessStoreError::MalformedVocabulary)?;
        transaction
            .execute_batch(&format!("{metadata}STRICT;"))
            .map_err(super::store::map_sqlite_error)?;
        transaction.execute("INSERT INTO access_metadata SELECT singleton,?1,?2,global_revision,updated_at,bootstrap_generation,bootstrap_identity_fingerprint FROM access_metadata_v7",params![SCHEMA_VERSION,SCHEMA_FINGERPRINT])
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch("DROP TABLE access_metadata_v7;")
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch(&bootstrap_trigger)
            .map_err(super::store::map_sqlite_error)?;
        install_v8_expansion(&transaction)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        super::integrity::validate(&transaction)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    if found == V8_SCHEMA_VERSION {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(super::store::map_sqlite_error)?;
        validate_v8_before_migration(&transaction)?;
        let bootstrap_trigger: String = transaction
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='seed_bootstrap_team_authority'",
                [],
                |row| row.get(0),
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch(
                "DROP TRIGGER seed_bootstrap_team_authority;
                 ALTER TABLE access_metadata RENAME TO access_metadata_v8;",
            )
            .map_err(super::store::map_sqlite_error)?;
        let metadata = SCHEMA_V2_METADATA
            .split("STRICT;")
            .next()
            .ok_or(AccessStoreError::MalformedVocabulary)?;
        transaction
            .execute_batch(&format!("{metadata}STRICT;"))
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute(
                "INSERT INTO access_metadata SELECT singleton,?1,?2,global_revision,updated_at,bootstrap_generation,bootstrap_identity_fingerprint FROM access_metadata_v8",
                params![SCHEMA_VERSION, SCHEMA_FINGERPRINT],
            )
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch("DROP TABLE access_metadata_v8;")
            .map_err(super::store::map_sqlite_error)?;
        transaction
            .execute_batch(&bootstrap_trigger)
            .map_err(super::store::map_sqlite_error)?;
        install_v9_expansion(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(super::store::map_sqlite_error)?;
        super::integrity::validate(&transaction)?;
        transaction
            .commit()
            .map_err(super::store::map_sqlite_error)?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MigrationEvidence {
    schema_version: String,
    operation_id: String,
    source_version: i64,
    target_version: i64,
    target_fingerprint: String,
    /// Retained for documents written by the earlier byte-identical contract;
    /// when present it must equal `checkpoint_sha256`. The live store is
    /// verified logically, never by file bytes, because a WAL store's main
    /// file legitimately differs from its consolidated checkpoint.
    #[serde(default)]
    source_sha256: Option<String>,
    checkpoint_path: PathBuf,
    checkpoint_sha256: String,
    activate: bool,
}

struct MigrationOperation {
    marker_path: Option<PathBuf>,
    operation_id: String,
    checkpoint_sha256: String,
}

fn invalid_evidence(reason: impl Into<String>) -> AccessStoreError {
    AccessStoreError::MigrationEvidenceInvalid {
        reason: reason.into(),
    }
}

fn require_migration_evidence(
    connection: &Connection,
    found: i64,
    source: &MigrationEvidenceSource,
) -> AccessStoreResult<MigrationOperation> {
    match source {
        MigrationEvidenceSource::Environment => {
            let evidence_path = std::env::var_os("LABBY_ACCESS_MIGRATION_EVIDENCE")
                .map(PathBuf::from)
                .ok_or(AccessStoreError::MigrationApprovalRequired { found })?;
            verify_migration_evidence(connection, found, &evidence_path)
        }
        MigrationEvidenceSource::Path(evidence_path) => {
            verify_migration_evidence(connection, found, evidence_path)
        }
        #[cfg(any(test, feature = "testkit"))]
        MigrationEvidenceSource::UnitFixture => Ok(MigrationOperation {
            marker_path: None,
            operation_id: format!("unit-v{found}"),
            checkpoint_sha256: "unit-fixture".into(),
        }),
    }
}

fn verify_migration_evidence(
    connection: &Connection,
    found: i64,
    evidence_path: &Path,
) -> AccessStoreResult<MigrationOperation> {
    use std::io::Read as _;

    let file = std::fs::File::open(evidence_path)
        .map_err(|error| invalid_evidence(format!("cannot read evidence: {error}")))?;
    let mut bytes = Vec::with_capacity(MAX_MIGRATION_EVIDENCE_BYTES.min(4096));
    file.take((MAX_MIGRATION_EVIDENCE_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| invalid_evidence(format!("cannot read evidence: {error}")))?;
    if bytes.len() > MAX_MIGRATION_EVIDENCE_BYTES {
        return Err(invalid_evidence(
            "migration approval evidence exceeds the size limit",
        ));
    }
    let evidence: MigrationEvidence = serde_json::from_slice(&bytes)
        .map_err(|error| invalid_evidence(format!("malformed evidence: {error}")))?;
    if evidence.schema_version != "labby.access-migration-approval/v1"
        || evidence.source_version != found
        || evidence.target_version != SCHEMA_VERSION
        || evidence.target_fingerprint != SCHEMA_FINGERPRINT
        || !evidence.activate
        || evidence.operation_id.trim().is_empty()
        || evidence.operation_id.len() > 96
    {
        return Err(invalid_evidence(
            "approval does not bind the source, target, fingerprint, operation, and activation decision",
        ));
    }
    if !lowercase_sha256(&evidence.checkpoint_sha256)
        || evidence
            .source_sha256
            .as_deref()
            .is_some_and(|source| source != evidence.checkpoint_sha256)
    {
        return Err(invalid_evidence(
            "checkpoint digest must be a lowercase SHA-256 that any source digest repeats",
        ));
    }
    let database_path = main_database_path(connection)?;
    let checkpoint = std::fs::canonicalize(&evidence.checkpoint_path)
        .map_err(|error| invalid_evidence(format!("cannot resolve checkpoint: {error}")))?;
    if checkpoint
        == std::fs::canonicalize(&database_path)
            .map_err(|error| invalid_evidence(error.to_string()))?
    {
        return Err(invalid_evidence(
            "checkpoint must be an independent rollback artifact",
        ));
    }
    let checkpoint_digest = sha256_file(&checkpoint)?;
    if checkpoint_digest != evidence.checkpoint_sha256 {
        return Err(invalid_evidence(
            "checkpoint digest does not match evidence",
        ));
    }
    // The checkpoint is a consolidated SQLite backup of the quiesced source.
    // Compare the two stores logically (schema manifest plus every table's
    // primary-key-ordered content) so a WAL-mode source with committed frames
    // still verifies against its `VACUUM INTO`/backup-API checkpoint.
    let checkpoint_connection = open_immutable(&checkpoint)?;
    let checkpoint_logical = logical_fingerprint(&checkpoint_connection)?;
    drop(checkpoint_connection);
    if logical_fingerprint(connection)? != checkpoint_logical {
        return Err(invalid_evidence(
            "live source does not logically match the approved checkpoint",
        ));
    }
    let marker_path = migration_marker_path(connection, &database_path, found)?;
    let expected = format!(
        "prepared\noperation_id={}\ncheckpoint_sha256={}\n",
        evidence.operation_id, checkpoint_digest
    );
    match std::fs::read_to_string(&marker_path) {
        Ok(existing) if existing == expected => {}
        Ok(existing) if existing.starts_with("complete\n") => {
            return Err(invalid_evidence(
                "completed migration marker exists beside a legacy store",
            ));
        }
        Ok(_) => {
            return Err(invalid_evidence(
                "migration marker belongs to different evidence",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write_marker(&marker_path, &expected)?;
        }
        Err(error) => {
            return Err(invalid_evidence(format!(
                "cannot read migration marker: {error}"
            )));
        }
    }
    Ok(MigrationOperation {
        marker_path: Some(marker_path),
        operation_id: evidence.operation_id,
        checkpoint_sha256: checkpoint_digest,
    })
}

fn migration_marker_path(
    connection: &Connection,
    database_path: &Path,
    found: i64,
) -> AccessStoreResult<PathBuf> {
    // The superseded v8 build may already have a completed v8 marker from the
    // earlier v7 -> v8 crossing. Its compatibility repair is a distinct
    // operation and must never reuse or overwrite that historical receipt.
    let extension = if found == V8_SCHEMA_VERSION
        && stored_schema_fingerprint(connection)?.as_deref() == Some(V8_LEGACY_SCHEMA_FINGERPRINT)
    {
        format!("migration-v{SCHEMA_VERSION}-from-20260913.state")
    } else {
        format!("migration-v{SCHEMA_VERSION}.state")
    };
    Ok(database_path.with_extension(extension))
}

fn lowercase_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn main_database_path(connection: &Connection) -> AccessStoreResult<PathBuf> {
    connection
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |row| row.get::<_, String>(0).map(PathBuf::from),
        )
        .map_err(super::store::map_sqlite_error)
}

fn open_immutable(path: &Path) -> AccessStoreResult<Connection> {
    let mut uri = url::Url::from_file_path(path)
        .map_err(|()| invalid_evidence("checkpoint path is not absolute"))?;
    uri.set_query(Some("immutable=1&mode=ro"));
    Connection::open_with_flags(
        uri.as_str(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|error| invalid_evidence(format!("cannot open checkpoint: {error}")))
}

/// SHA-256 over the schema manifest and every table's primary-key-ordered
/// content, encoded with value-type tags. Two stores with the same logical
/// state produce the same fingerprint regardless of page layout, WAL state,
/// or free-list contents.
pub(super) fn logical_fingerprint(connection: &Connection) -> AccessStoreResult<String> {
    use rusqlite::types::ValueRef;
    let mut digest = Sha256::new();
    for entry in schema_manifest(connection)? {
        let parts: [String; 4] = entry.into();
        for part in parts {
            digest.update(part.len().to_be_bytes());
            digest.update(part.as_bytes());
        }
    }
    let tables = connection
        .prepare(
            "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(super::store::map_sqlite_error)?
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(super::store::map_sqlite_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(super::store::map_sqlite_error)?;
    for table in tables {
        let quoted = format!("\"{}\"", table.replace('"', "\"\""));
        let mut info = connection
            .prepare(&format!("PRAGMA table_info({quoted})"))
            .map_err(super::store::map_sqlite_error)?;
        let mut keys = info
            .query_map([], |row| {
                Ok((row.get::<_, i64>(5)?, row.get::<_, String>(1)?))
            })
            .map_err(super::store::map_sqlite_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(super::store::map_sqlite_error)?
            .into_iter()
            .filter(|(position, _)| *position > 0)
            .collect::<Vec<_>>();
        keys.sort();
        let order = if keys.is_empty() {
            "rowid".to_owned()
        } else {
            keys.iter()
                .map(|(_, column)| format!("\"{}\"", column.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(",")
        };
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {quoted} ORDER BY {order}"))
            .map_err(super::store::map_sqlite_error)?;
        let columns = statement.column_count();
        let mut rows = statement
            .query([])
            .map_err(super::store::map_sqlite_error)?;
        digest.update([0xfe]);
        digest.update(table.len().to_be_bytes());
        digest.update(table.as_bytes());
        while let Some(row) = rows.next().map_err(super::store::map_sqlite_error)? {
            digest.update([0xff]);
            for index in 0..columns {
                match row.get_ref(index).map_err(super::store::map_sqlite_error)? {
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
    }
    Ok(hex::encode(digest.finalize()))
}

/// Streamed SHA-256 of a file; the checkpoint is never read into memory whole.
pub(super) fn sha256_file(path: &Path) -> AccessStoreResult<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)
        .map_err(|error| invalid_evidence(format!("cannot read checkpoint: {error}")))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| invalid_evidence(format!("cannot read checkpoint: {error}")))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn write_marker(path: &Path, contents: &str) -> AccessStoreResult<()> {
    let temporary = path.with_extension(format!("migration-v{SCHEMA_VERSION}.state.tmp"));
    std::fs::write(&temporary, contents)
        .map_err(|error| invalid_evidence(format!("cannot write migration marker: {error}")))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| invalid_evidence(format!("cannot publish migration marker: {error}")))
}

/// Publish the completion marker after the migration transaction committed.
/// A marker failure here must not fail the (already durable) migration open;
/// it is logged so the operator can republish the marker by hand.
fn complete_migration_operation(operation: &MigrationOperation) {
    let Some(marker_path) = &operation.marker_path else {
        return;
    };
    if let Err(error) = write_marker(
        marker_path,
        &format!(
            "complete\noperation_id={}\ncheckpoint_sha256={}\ntarget_version={}\ntarget_fingerprint={}\n",
            operation.operation_id, operation.checkpoint_sha256, SCHEMA_VERSION, SCHEMA_FINGERPRINT
        ),
    ) {
        tracing::error!(
            surface = "access_store",
            operation_id = %operation.operation_id,
            marker = %marker_path.display(),
            error = %error,
            "access schema migration committed but its completion marker could not be published"
        );
    }
}

pub(super) fn validate_migratable(connection: &Connection, version: i64) -> AccessStoreResult<()> {
    match version {
        V1_SCHEMA_VERSION => super::integrity::validate_v1_before_migration(connection),
        V2_SCHEMA_VERSION => validate_v2_before_migration(connection),
        V3_SCHEMA_VERSION => validate_v3_before_migration(connection),
        V4_SCHEMA_VERSION => validate_v4_before_migration(connection),
        V5_SCHEMA_VERSION => validate_v5_before_migration(connection),
        V6_SCHEMA_VERSION => validate_v6_before_migration(connection),
        V7_SCHEMA_VERSION => validate_v7_before_migration(connection),
        V8_SCHEMA_VERSION
            if stored_schema_fingerprint(connection)?.as_deref()
                == Some(V8_LEGACY_SCHEMA_FINGERPRINT) =>
        {
            // The superseded v8 shape is migratable through its repair step.
            validate_legacy_v8_before_migration(connection)
        }
        V8_SCHEMA_VERSION => validate_v8_before_migration(connection),
        _ => Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        }),
    }
}

fn validate_v8_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let metadata = read_legacy_metadata(connection)?;
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(super::store::map_sqlite_error)?;
    if metadata.schema_version != V8_SCHEMA_VERSION
        || metadata.schema_fingerprint != V8_SCHEMA_FINGERPRINT
        || metadata.global_revision < 0
        || !metadata.has_valid_bootstrap_fields()
        || application_id != APPLICATION_ID
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    if schema_manifest(connection)? != schema_manifest(&canonical_v8_schema()?)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    validate_pre_migration_integrity(connection)?;
    super::integrity::validate_bootstrap_state(connection, metadata.bootstrap_generation)?;
    super::integrity::validate_team_authority(connection, metadata.bootstrap_generation)
}

pub(super) fn canonical_v8_schema() -> AccessStoreResult<Connection> {
    let connection = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(&SCHEMA_V2_METADATA.replace("schema_version = 9", "schema_version = 8"))
        .map_err(super::store::map_sqlite_error)?;
    for schema in [DOMAIN_SCHEMA, TEAM_AUTHORITY_SCHEMA, DEV_CONTAINER_SCHEMA] {
        connection
            .execute_batch(schema)
            .map_err(super::store::map_sqlite_error)?;
    }
    install_v7_expansion(&connection)?;
    install_v8_expansion(&connection)?;
    Ok(connection)
}

fn validate_v7_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let metadata = read_legacy_metadata(connection)?;
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(super::store::map_sqlite_error)?;
    if metadata.schema_version != V7_SCHEMA_VERSION
        || metadata.schema_fingerprint != V7_SCHEMA_FINGERPRINT
        || metadata.global_revision < 0
        || !metadata.has_valid_bootstrap_fields()
        || application_id != APPLICATION_ID
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    if schema_manifest(connection)? != schema_manifest(&canonical_v7_schema()?)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    validate_pre_migration_integrity(connection)?;
    super::integrity::validate_bootstrap_state(connection, metadata.bootstrap_generation)?;
    super::integrity::validate_team_authority(connection, metadata.bootstrap_generation)
}

fn canonical_v7_schema() -> AccessStoreResult<Connection> {
    let connection = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(&SCHEMA_V2_METADATA.replace("schema_version = 9", "schema_version = 7"))
        .map_err(super::store::map_sqlite_error)?;
    for schema in [DOMAIN_SCHEMA, TEAM_AUTHORITY_SCHEMA, DEV_CONTAINER_SCHEMA] {
        connection
            .execute_batch(schema)
            .map_err(super::store::map_sqlite_error)?;
    }
    install_v7_expansion(&connection)?;
    Ok(connection)
}

fn validate_v5_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let metadata = read_legacy_metadata(connection)?;
    let application_id = connection
        .query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
        .map_err(super::store::map_sqlite_error)?;
    if metadata.schema_version != V5_SCHEMA_VERSION
        || metadata.schema_fingerprint != V5_SCHEMA_FINGERPRINT
        || metadata.global_revision < 0
        || !metadata.has_valid_bootstrap_fields()
        || application_id != APPLICATION_ID
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    let canonical = canonical_v5_schema()?;
    if schema_manifest(connection)? != schema_manifest(&canonical)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    validate_pre_migration_integrity(connection)?;
    super::integrity::validate_bootstrap_state(connection, metadata.bootstrap_generation)?;
    Ok(())
}

fn validate_v6_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let metadata = read_legacy_metadata(connection)?;
    let application_id = connection
        .query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
        .map_err(super::store::map_sqlite_error)?;
    if metadata.schema_version != V6_SCHEMA_VERSION
        || metadata.schema_fingerprint != V6_SCHEMA_FINGERPRINT
        || metadata.global_revision < 0
        || !metadata.has_valid_bootstrap_fields()
        || application_id != APPLICATION_ID
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    let canonical = canonical_v6_schema()?;
    if schema_manifest(connection)? != schema_manifest(&canonical)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    validate_pre_migration_integrity(connection)?;
    super::integrity::validate_bootstrap_state(connection, metadata.bootstrap_generation)?;
    super::integrity::validate_team_authority(connection, metadata.bootstrap_generation)
}

fn canonical_v6_schema() -> AccessStoreResult<Connection> {
    let connection = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    let v6_metadata = SCHEMA_V2_METADATA.replace("schema_version = 9", "schema_version = 6");
    connection
        .execute_batch(&v6_metadata)
        .map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(DOMAIN_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(TEAM_AUTHORITY_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    Ok(connection)
}

pub(super) fn canonical_v5_schema() -> AccessStoreResult<Connection> {
    let connection = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(SCHEMA_V2_METADATA)
        .map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(DOMAIN_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(
            "ALTER TABLE access_metadata RENAME TO access_metadata_v6;
             CREATE TABLE access_metadata (
                singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                schema_version INTEGER NOT NULL CHECK(schema_version = 5),
                schema_fingerprint TEXT NOT NULL,
                global_revision INTEGER NOT NULL CHECK(global_revision >= 0),
                updated_at INTEGER NOT NULL,
                bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)),
                bootstrap_identity_fingerprint TEXT,
                CHECK ((bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL)
                  OR (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL
                    AND length(trim(bootstrap_identity_fingerprint)) > 0))
             ) STRICT;
             DROP TABLE access_metadata_v6;",
        )
        .map_err(super::store::map_sqlite_error)?;
    Ok(connection)
}

fn validate_v4_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let metadata = read_legacy_metadata(connection)?;
    let application_id = connection
        .query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
        .map_err(super::store::map_sqlite_error)?;
    if metadata.schema_version != V4_SCHEMA_VERSION
        || metadata.schema_fingerprint != V4_SCHEMA_FINGERPRINT
        || metadata.global_revision < 0
        || !metadata.has_valid_bootstrap_fields()
        || application_id != APPLICATION_ID
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    let canonical = canonical_v4_schema()?;
    if schema_manifest(connection)? != schema_manifest(&canonical)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    validate_pre_migration_integrity(connection)?;
    super::integrity::validate_bootstrap_state(connection, metadata.bootstrap_generation)?;
    Ok(())
}

pub(super) fn canonical_v4_schema() -> AccessStoreResult<Connection> {
    let connection = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(SCHEMA_V2_METADATA)
        .map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(DOMAIN_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    connection.execute_batch("DROP INDEX access_admission_buckets_updated; DROP TABLE access_admission_buckets; DROP INDEX access_security_events_retention; DROP TABLE access_security_events; ALTER TABLE access_metadata RENAME TO access_metadata_v5; CREATE TABLE access_metadata (singleton INTEGER PRIMARY KEY CHECK(singleton = 1), schema_version INTEGER NOT NULL CHECK(schema_version = 4), schema_fingerprint TEXT NOT NULL, global_revision INTEGER NOT NULL CHECK(global_revision >= 0), updated_at INTEGER NOT NULL, bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)), bootstrap_identity_fingerprint TEXT, CHECK ((bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL) OR (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL AND length(trim(bootstrap_identity_fingerprint)) > 0))) STRICT; DROP TABLE access_metadata_v5;").map_err(super::store::map_sqlite_error)?;
    Ok(connection)
}

fn validate_v3_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let application_id = connection
        .query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
        .map_err(super::store::map_sqlite_error)?;
    let metadata = read_legacy_metadata(connection)?;
    if application_id != APPLICATION_ID
        || metadata.schema_version != V3_SCHEMA_VERSION
        || metadata.schema_fingerprint != V3_SCHEMA_FINGERPRINT
        || metadata.global_revision < 0
        || !metadata.has_valid_bootstrap_fields()
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    validate_pre_migration_integrity(connection)?;
    let canonical = canonical_v3_schema()?;
    if schema_manifest(connection)? != schema_manifest(&canonical)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    super::integrity::validate_bootstrap_state(connection, metadata.bootstrap_generation)?;
    Ok(())
}

struct LegacyMetadata {
    schema_version: i64,
    schema_fingerprint: String,
    global_revision: i64,
    bootstrap_generation: i64,
    bootstrap_identity_fingerprint: Option<String>,
}

impl LegacyMetadata {
    fn has_valid_bootstrap_fields(&self) -> bool {
        matches!(
            (
                self.bootstrap_generation,
                self.bootstrap_identity_fingerprint.as_deref()
            ),
            (0, None)
        ) || matches!(
            (self.bootstrap_generation, self.bootstrap_identity_fingerprint.as_deref()),
            (1, Some(value)) if !value.is_empty()
        )
    }
}

fn read_legacy_metadata(connection: &Connection) -> AccessStoreResult<LegacyMetadata> {
    connection
        .query_row(
            "SELECT schema_version,schema_fingerprint,global_revision,bootstrap_generation,bootstrap_identity_fingerprint FROM access_metadata WHERE singleton=1",
            [],
            |row| {
                Ok(LegacyMetadata {
                    schema_version: row.get(0)?,
                    schema_fingerprint: row.get(1)?,
                    global_revision: row.get(2)?,
                    bootstrap_generation: row.get(3)?,
                    bootstrap_identity_fingerprint: row.get(4)?,
                })
            },
        )
        .map_err(map_metadata_read_error)
}

fn map_metadata_read_error(error: rusqlite::Error) -> AccessStoreError {
    if let Some(failure) = error.sqlite_error()
        && matches!(
            failure.code,
            rusqlite::ErrorCode::DatabaseBusy
                | rusqlite::ErrorCode::DatabaseLocked
                | rusqlite::ErrorCode::ReadOnly
                | rusqlite::ErrorCode::DiskFull
                | rusqlite::ErrorCode::DatabaseCorrupt
                | rusqlite::ErrorCode::NotADatabase
                | rusqlite::ErrorCode::OutOfMemory
                | rusqlite::ErrorCode::SystemIoFailure
                | rusqlite::ErrorCode::CannotOpen
        )
    {
        return super::store::map_sqlite_error(error);
    }
    AccessStoreError::IntegrityViolation {
        check: "schema_metadata",
    }
}

fn validate_pre_migration_integrity(connection: &Connection) -> AccessStoreResult<()> {
    let quick_check = connection
        .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
        .map_err(super::store::map_sqlite_error)?;
    let foreign_key_failure = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(super::store::map_sqlite_error)?;
    if quick_check != "ok" || foreign_key_failure {
        return Err(AccessStoreError::IntegrityViolation {
            check: "pre_migration",
        });
    }
    Ok(())
}

pub(super) fn canonical_v3_schema() -> AccessStoreResult<Connection> {
    let connection = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(SCHEMA_V2_METADATA)
        .map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(DOMAIN_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    connection.execute_batch("DROP TABLE project_policy_publications; DROP INDEX access_admission_buckets_updated; DROP TABLE access_admission_buckets; DROP INDEX access_security_events_retention; DROP TABLE access_security_events; ALTER TABLE access_metadata RENAME TO access_metadata_v2; CREATE TABLE access_metadata (singleton INTEGER PRIMARY KEY CHECK(singleton = 1), schema_version INTEGER NOT NULL CHECK(schema_version = 3), schema_fingerprint TEXT NOT NULL, global_revision INTEGER NOT NULL CHECK(global_revision >= 0), updated_at INTEGER NOT NULL, bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)), bootstrap_identity_fingerprint TEXT, CHECK ((bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL) OR (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL AND length(trim(bootstrap_identity_fingerprint)) > 0))) STRICT; DROP TABLE access_metadata_v2;").map_err(super::store::map_sqlite_error)?;
    Ok(connection)
}

fn rebuild_metadata_from_v1(transaction: &rusqlite::Transaction<'_>) -> AccessStoreResult<()> {
    transaction
        .execute_batch(SCHEMA_V2_REBUILD_BEGIN)
        .map_err(super::store::map_sqlite_error)?;
    transaction
        .execute_batch(SCHEMA_V2_METADATA)
        .map_err(super::store::map_sqlite_error)?;
    transaction.execute("INSERT INTO access_metadata(singleton, schema_version, schema_fingerprint, global_revision, updated_at, bootstrap_generation, bootstrap_identity_fingerprint) SELECT singleton, ?1, ?2, global_revision, updated_at, 0, NULL FROM access_metadata_v1", params![SCHEMA_VERSION, SCHEMA_FINGERPRINT]).map_err(super::store::map_sqlite_error)?;
    transaction
        .execute_batch(SCHEMA_V2_REBUILD_END)
        .map_err(super::store::map_sqlite_error)
}

fn rebuild_metadata_from_v2(transaction: &rusqlite::Transaction<'_>) -> AccessStoreResult<()> {
    transaction
        .execute_batch("ALTER TABLE access_metadata RENAME TO access_metadata_v2;")
        .map_err(super::store::map_sqlite_error)?;
    transaction
        .execute_batch(SCHEMA_V2_METADATA)
        .map_err(super::store::map_sqlite_error)?;
    transaction
        .execute(
            "INSERT INTO access_metadata(
            singleton, schema_version, schema_fingerprint, global_revision, updated_at,
            bootstrap_generation, bootstrap_identity_fingerprint
         ) SELECT singleton, ?1, ?2, global_revision, updated_at,
                  bootstrap_generation, bootstrap_identity_fingerprint
           FROM access_metadata_v2",
            params![SCHEMA_VERSION, SCHEMA_FINGERPRINT],
        )
        .map_err(super::store::map_sqlite_error)?;
    transaction
        .execute_batch("DROP TABLE access_metadata_v2;")
        .map_err(super::store::map_sqlite_error)
}

fn validate_v2_before_migration(connection: &Connection) -> AccessStoreResult<()> {
    let application_id = connection
        .query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
        .map_err(super::store::map_sqlite_error)?;
    let metadata = connection
        .query_row(
            "SELECT schema_version, schema_fingerprint, global_revision,
                bootstrap_generation, bootstrap_identity_fingerprint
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
        .map_err(map_metadata_read_error)?;
    let bootstrap_valid = matches!((&metadata.3, metadata.4.as_deref()), (0, None))
        || matches!((&metadata.3, metadata.4.as_deref()), (1, Some(value)) if !value.is_empty());
    if application_id != APPLICATION_ID
        || metadata.0 != V2_SCHEMA_VERSION
        || metadata.1 != V2_SCHEMA_FINGERPRINT
        || metadata.2 < 0
        || !bootstrap_valid
    {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_metadata",
        });
    }
    let quick_check = connection
        .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
        .map_err(super::store::map_sqlite_error)?;
    let foreign_key_failure = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(super::store::map_sqlite_error)?;
    if quick_check != "ok" || foreign_key_failure {
        return Err(AccessStoreError::IntegrityViolation {
            check: "pre_migration",
        });
    }
    let canonical = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    canonical
        .execute_batch(V2_METADATA_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    canonical
        .execute_batch(DOMAIN_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    if schema_manifest(connection)? != schema_manifest(&canonical)? {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest",
        });
    }
    super::integrity::validate_bootstrap_state(connection, metadata.3)?;
    Ok(())
}

fn schema_manifest(
    connection: &Connection,
) -> AccessStoreResult<Vec<(String, String, String, String)>> {
    let mut statement = connection
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_schema
             WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
             ORDER BY type, name, tbl_name",
        )
        .map_err(super::store::map_sqlite_error)?;
    statement
        .query_map([], |row| {
            let sql = row.get::<_, String>(3)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                sql.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace("( ", "(")
                    .replace(" )", ")"),
            ))
        })
        .map_err(super::store::map_sqlite_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(super::store::map_sqlite_error)
}

pub(super) const SCHEMA_V2_REBUILD_BEGIN: &str = "
ALTER TABLE access_metadata RENAME TO access_metadata_v1;
";

pub(super) const SCHEMA_V2_METADATA: &str = concat!(
    "
CREATE TABLE access_metadata (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    schema_version INTEGER NOT NULL CHECK(schema_version = 9),
    schema_fingerprint TEXT NOT NULL,
    global_revision INTEGER NOT NULL CHECK(global_revision >= 0),
    updated_at INTEGER NOT NULL,
    bootstrap_generation INTEGER NOT NULL DEFAULT 0 CHECK(bootstrap_generation IN (0, 1)),
    bootstrap_identity_fingerprint TEXT,
    CHECK (
      (bootstrap_generation = 0 AND bootstrap_identity_fingerprint IS NULL)
      OR
      (bootstrap_generation = 1 AND bootstrap_identity_fingerprint IS NOT NULL
       AND length(trim(bootstrap_identity_fingerprint)) > 0)
    )
) STRICT;
",
    credential_schema::credential_schema_sql!()
);
pub(super) const SCHEMA_V2_REBUILD_END: &str = "DROP TABLE access_metadata_v1;";

pub(super) const V1_METADATA_SCHEMA: &str = "
CREATE TABLE access_metadata (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    schema_version INTEGER NOT NULL CHECK(schema_version = 1),
    schema_fingerprint TEXT NOT NULL,
    global_revision INTEGER NOT NULL CHECK(global_revision >= 0),
    updated_at INTEGER NOT NULL
) STRICT;
";

pub(super) const TEAM_AUTHORITY_SCHEMA: &str = "
CREATE TABLE platform_administrators (
    principal_id TEXT PRIMARY KEY,
    status TEXT NOT NULL CHECK(status IN ('active', 'suspended', 'revoked')),
    authority_epoch INTEGER NOT NULL CHECK(authority_epoch > 0),
    granted_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revoked_at INTEGER,
    CHECK ((status = 'revoked') = (revoked_at IS NOT NULL)),
    FOREIGN KEY (principal_id) REFERENCES principals(principal_id) ON DELETE RESTRICT,
    FOREIGN KEY (granted_by) REFERENCES principals(principal_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX platform_administrators_status
    ON platform_administrators(status, authority_epoch, principal_id);

CREATE TABLE groups (
    group_id TEXT PRIMARY KEY CHECK(length(trim(group_id)) > 0),
    organization_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind = 'team'),
    name TEXT NOT NULL CHECK(length(trim(name)) BETWEEN 1 AND 128),
    status TEXT NOT NULL CHECK(status IN
      ('active', 'suspended', 'deletion_pending', 'deleted')),
    policy_epoch INTEGER NOT NULL CHECK(policy_epoch > 0),
    membership_epoch INTEGER NOT NULL CHECK(membership_epoch > 0),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER,
    CHECK ((status = 'deleted') = (deleted_at IS NOT NULL)),
    UNIQUE (organization_id, group_id),
    FOREIGN KEY (organization_id) REFERENCES organizations(organization_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, created_by)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX groups_organization_status
    ON groups(organization_id, status, group_id);

CREATE TABLE team_memberships (
    membership_id TEXT PRIMARY KEY CHECK(length(trim(membership_id)) > 0),
    organization_id TEXT NOT NULL,
    team_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('owner', 'admin', 'member')),
    status TEXT NOT NULL CHECK(status IN ('active', 'suspended', 'revoked')),
    membership_epoch INTEGER NOT NULL CHECK(membership_epoch > 0),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revoked_at INTEGER,
    CHECK ((status = 'revoked') = (revoked_at IS NOT NULL)),
    UNIQUE (organization_id, team_id, principal_id),
    FOREIGN KEY (organization_id, team_id)
      REFERENCES groups(organization_id, group_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, principal_id)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, created_by)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX team_memberships_principal
    ON team_memberships(organization_id, principal_id, status, team_id);
CREATE INDEX team_memberships_team
    ON team_memberships(organization_id, team_id, status, role, principal_id);

CREATE TABLE team_invitations (
    invitation_digest BLOB PRIMARY KEY CHECK(length(invitation_digest) = 32),
    organization_id TEXT NOT NULL,
    team_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('owner', 'admin', 'member')),
    invited_principal_id TEXT NOT NULL,
    inviter_principal_id TEXT NOT NULL,
    team_membership_epoch INTEGER NOT NULL CHECK(team_membership_epoch > 0),
    status TEXT NOT NULL CHECK(status IN ('pending', 'accepted', 'revoked', 'expired')),
    accepted_principal_id TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK(expires_at > created_at),
    accepted_at INTEGER,
    revoked_at INTEGER,
    updated_at INTEGER NOT NULL,
    CHECK ((status = 'accepted') =
      (accepted_principal_id IS NOT NULL AND accepted_at IS NOT NULL)),
    CHECK ((status = 'revoked') = (revoked_at IS NOT NULL)),
    FOREIGN KEY (organization_id, team_id)
      REFERENCES groups(organization_id, group_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, inviter_principal_id)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, invited_principal_id)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, accepted_principal_id)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX team_invitations_pending
    ON team_invitations(organization_id, team_id, status, expires_at);

CREATE TABLE team_project_assignments (
    assignment_id TEXT PRIMARY KEY CHECK(length(trim(assignment_id)) > 0),
    organization_id TEXT NOT NULL,
    team_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('owner', 'admin', 'member', 'viewer')),
    status TEXT NOT NULL CHECK(status IN ('active', 'suspended', 'revoked')),
    assignment_epoch INTEGER NOT NULL CHECK(assignment_epoch > 0),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revoked_at INTEGER,
    CHECK ((status = 'revoked') = (revoked_at IS NOT NULL)),
    UNIQUE (organization_id, team_id, project_id),
    FOREIGN KEY (organization_id, team_id)
      REFERENCES groups(organization_id, group_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, project_id)
      REFERENCES projects(organization_id, project_id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, created_by)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX team_project_assignments_project
    ON team_project_assignments(organization_id, project_id, status, team_id);

CREATE TRIGGER team_memberships_keep_last_owner_delete
BEFORE DELETE ON team_memberships
WHEN OLD.role = 'owner' AND OLD.status = 'active'
 AND EXISTS(SELECT 1 FROM groups
            WHERE organization_id=OLD.organization_id AND group_id=OLD.team_id
              AND status != 'deleted')
 AND NOT EXISTS(SELECT 1 FROM team_memberships
                WHERE organization_id=OLD.organization_id AND team_id=OLD.team_id
                  AND role='owner' AND status='active'
                  AND membership_id != OLD.membership_id)
BEGIN
  SELECT RAISE(ABORT, 'team requires an active owner');
END;

CREATE TRIGGER team_memberships_keep_last_owner_update
BEFORE UPDATE OF role, status ON team_memberships
WHEN OLD.role = 'owner' AND OLD.status = 'active'
 AND NOT (NEW.role = 'owner' AND NEW.status = 'active')
 AND EXISTS(SELECT 1 FROM groups
            WHERE organization_id=OLD.organization_id AND group_id=OLD.team_id
              AND status != 'deleted')
 AND NOT EXISTS(SELECT 1 FROM team_memberships
                WHERE organization_id=OLD.organization_id AND team_id=OLD.team_id
                  AND role='owner' AND status='active'
                  AND membership_id != OLD.membership_id)
BEGIN
  SELECT RAISE(ABORT, 'team requires an active owner');
END;

CREATE TRIGGER seed_bootstrap_team_authority
AFTER UPDATE OF bootstrap_generation ON access_metadata
WHEN OLD.bootstrap_generation = 0 AND NEW.bootstrap_generation = 1
BEGIN
  INSERT INTO platform_administrators(
    principal_id,status,authority_epoch,granted_by,created_at,updated_at,revoked_at)
  VALUES('bootstrap-owner','active',1,'bootstrap-owner',NEW.updated_at,NEW.updated_at,NULL);
  INSERT INTO groups(
    group_id,organization_id,kind,name,status,policy_epoch,membership_epoch,
    created_by,created_at,updated_at,deleted_at)
  VALUES('bootstrap-initial-team','bootstrap-local','team','Initial Team','active',1,1,
         'bootstrap-owner',NEW.updated_at,NEW.updated_at,NULL);
  INSERT INTO team_memberships(
    membership_id,organization_id,team_id,principal_id,role,status,membership_epoch,
    created_by,created_at,updated_at,revoked_at)
  VALUES('bootstrap-initial-team-owner','bootstrap-local','bootstrap-initial-team',
         'bootstrap-owner','owner','active',1,'bootstrap-owner',
         NEW.updated_at,NEW.updated_at,NULL);
  INSERT INTO access_audit(
    event_id,occurred_at,correlation_id,actor_principal_id,organization_id,project_id,
    action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
  VALUES('bootstrap-platform-admin-audit',NEW.updated_at,NULL,'bootstrap-owner',
         'bootstrap-local',NULL,'access.platform_admin.bootstrap','principal',
         'bootstrap-owner','allow','canonical_bootstrap_principal',0,'{}');
  INSERT INTO access_audit(
    event_id,occurred_at,correlation_id,actor_principal_id,organization_id,project_id,
    action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
  VALUES('bootstrap-initial-team-audit',NEW.updated_at,NULL,'bootstrap-owner',
         'bootstrap-local',NULL,'access.team.bootstrap','team',
         'bootstrap-initial-team','allow','canonical_bootstrap_principal',0,'{}');
END;
";

fn install_team_schema_and_seed(connection: &Connection) -> AccessStoreResult<()> {
    connection
        .execute_batch(TEAM_AUTHORITY_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    let generation = connection
        .query_row(
            "SELECT bootstrap_generation FROM access_metadata WHERE singleton=1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(super::store::map_sqlite_error)?;
    if generation == 1 {
        let updated_at = connection
            .query_row(
                "SELECT updated_at FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(super::store::map_sqlite_error)?;
        connection.execute("INSERT INTO platform_administrators VALUES('bootstrap-owner','active',1,'bootstrap-owner',?1,?1,NULL)", [updated_at]).map_err(super::store::map_sqlite_error)?;
        connection.execute("INSERT INTO groups VALUES('bootstrap-initial-team','bootstrap-local','team','Initial Team','active',1,1,'bootstrap-owner',?1,?1,NULL)", [updated_at]).map_err(super::store::map_sqlite_error)?;
        connection.execute("INSERT INTO team_memberships VALUES('bootstrap-initial-team-owner','bootstrap-local','bootstrap-initial-team','bootstrap-owner','owner','active',1,'bootstrap-owner',?1,?1,NULL)", [updated_at]).map_err(super::store::map_sqlite_error)?;
        connection.execute("INSERT INTO access_audit VALUES('bootstrap-platform-admin-audit',?1,NULL,'bootstrap-owner','bootstrap-local',NULL,'access.platform_admin.bootstrap','principal','bootstrap-owner','allow','canonical_bootstrap_principal',0,'{}')", [updated_at]).map_err(super::store::map_sqlite_error)?;
        connection.execute("INSERT INTO access_audit VALUES('bootstrap-initial-team-audit',?1,NULL,'bootstrap-owner','bootstrap-local',NULL,'access.team.bootstrap','team','bootstrap-initial-team','allow','canonical_bootstrap_principal',0,'{}')", [updated_at]).map_err(super::store::map_sqlite_error)?;
    }
    Ok(())
}

fn install_dev_container_schema(connection: &Connection) -> AccessStoreResult<()> {
    connection
        .execute_batch(DEV_CONTAINER_SCHEMA)
        .map_err(super::store::map_sqlite_error)
}

/// Versioned v7 expansion applied by every migration path and by fresh stores.
///
/// Everything a v7 store contains beyond the frozen v1-v5 domain schema, the
/// v6 Team authority schema, and the Dev Container ledger lives here so the
/// integrity manifest of a migrated store is byte-identical (after whitespace
/// normalization) to a freshly created one. Tables must never be created
/// lazily at runtime: the manifest check would classify the store as corrupt
/// on the next open.
pub(super) const AUTHORITY_OUTBOX_SCHEMA: &str = "
CREATE TABLE authority_outbox_sequences (
    organization_id TEXT PRIMARY KEY,
    next_sequence INTEGER NOT NULL CHECK(next_sequence > 0),
    acknowledged_sequence INTEGER NOT NULL DEFAULT 0 CHECK(acknowledged_sequence >= 0),
    acknowledged_digest TEXT,
    CHECK ((acknowledged_sequence = 0) = (acknowledged_digest IS NULL)),
    FOREIGN KEY (organization_id) REFERENCES organizations(organization_id) ON DELETE RESTRICT
) STRICT;

CREATE TABLE authority_projection_outbox (
    organization_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK(sequence > 0),
    event_id TEXT NOT NULL UNIQUE,
    payload_json TEXT NOT NULL CHECK(json_valid(payload_json)),
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','inflight','sent','failed')),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK(attempt_count >= 0),
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    envelope_digest TEXT,
    created_at INTEGER NOT NULL,
    sent_at INTEGER,
    PRIMARY KEY (organization_id, sequence),
    FOREIGN KEY (organization_id) REFERENCES organizations(organization_id) ON DELETE RESTRICT,
    FOREIGN KEY (event_id) REFERENCES access_audit(event_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX authority_projection_outbox_delivery
    ON authority_projection_outbox(status,next_attempt_at,organization_id,sequence);

CREATE TRIGGER enqueue_authority_projection_after_audit
AFTER INSERT ON access_audit
WHEN NEW.decision='allow'
BEGIN
  INSERT OR IGNORE INTO authority_outbox_sequences(organization_id,next_sequence)
  VALUES(NEW.organization_id,1);
  INSERT INTO authority_projection_outbox(
    organization_id,sequence,event_id,payload_json,status,attempt_count,next_attempt_at,created_at)
  SELECT NEW.organization_id,next_sequence,NEW.event_id,
    json_object('event_id',NEW.event_id,'action',NEW.action,'target_kind',NEW.target_kind),
    'pending',0,0,NEW.occurred_at
  FROM authority_outbox_sequences WHERE organization_id=NEW.organization_id;
  UPDATE authority_outbox_sequences SET next_sequence=next_sequence+1
  WHERE organization_id=NEW.organization_id;
END;
";

/// Agent definitions, sessions, and Task ledger. The Agents and Tasks services
/// are retired; the tables stay so existing stores keep opening unchanged.
pub(super) const AGENT_TASK_SCHEMA: &str = "
CREATE TABLE agent_definitions (
    agent_id TEXT PRIMARY KEY,
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('installation','team','project','personal')),
    owner_id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK(version > 0),
    definition_json TEXT NOT NULL CHECK(json_valid(definition_json)),
    state TEXT NOT NULL CHECK(state IN ('active','suspended','deleted')),
    authority_epoch INTEGER NOT NULL CHECK(authority_epoch >= 0),
    publication_epoch INTEGER NOT NULL CHECK(publication_epoch >= 0),
    updated_at INTEGER NOT NULL
);
CREATE INDEX agent_definitions_owner
    ON agent_definitions(owner_kind,owner_id,state,agent_id);
CREATE TABLE agent_definition_audit (
    event_id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL,
    actor_principal_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK(action IN ('create','update','suspend','delete')),
    authority_epoch INTEGER NOT NULL,
    occurred_at INTEGER NOT NULL,
    FOREIGN KEY (agent_id) REFERENCES agent_definitions(agent_id)
);
CREATE TABLE agent_sessions (
    session_id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL,
    agent_version INTEGER NOT NULL,
    principal_id TEXT NOT NULL,
    authority_fingerprint TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('admitted','running','completed','failed','cancelled','revoked','interrupted')),
    lease_expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (agent_id) REFERENCES agent_definitions(agent_id)
);
CREATE INDEX agent_sessions_agent ON agent_sessions(agent_id,created_at,session_id);
CREATE TABLE agent_tasks (
    task_id TEXT PRIMARY KEY,
    idempotency_key TEXT NOT NULL,
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('installation','team','project','personal')),
    owner_id TEXT NOT NULL,
    project_id TEXT,
    creator_principal_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    agent_version INTEGER NOT NULL CHECK(agent_version > 0),
    agent_revision_digest TEXT NOT NULL,
    input_digest TEXT NOT NULL,
    catalog_generation TEXT NOT NULL,
    authority_fingerprint TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('created','queued','running','cancelling','succeeded','failed','cancelled','expired')),
    attempt INTEGER NOT NULL DEFAULT 0 CHECK(attempt >= 0),
    fencing_token TEXT,
    lease_expires_at INTEGER,
    output_digest TEXT,
    error_code TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (owner_kind,owner_id,idempotency_key)
);
CREATE INDEX agent_tasks_owner_state ON agent_tasks(owner_kind,owner_id,state,task_id);
CREATE TABLE agent_task_audit (
    event_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    actor_principal_id TEXT NOT NULL,
    from_state TEXT,
    to_state TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    occurred_at INTEGER NOT NULL,
    FOREIGN KEY (task_id) REFERENCES agent_tasks(task_id) ON DELETE CASCADE
);
";

/// Secret-free Team credential bindings for Gateway loadouts.
pub(super) const GATEWAY_CREDENTIAL_SCHEMA: &str = "
CREATE TABLE gateway_team_credential_bindings (
  binding_id TEXT PRIMARY KEY CHECK(length(trim(binding_id)) BETWEEN 1 AND 256),
  team_id TEXT NOT NULL CHECK(length(trim(team_id)) BETWEEN 1 AND 256),
  upstream_name TEXT NOT NULL CHECK(length(trim(upstream_name)) BETWEEN 1 AND 256),
  custodian_principal_id TEXT NOT NULL
    CHECK(length(trim(custodian_principal_id)) BETWEEN 1 AND 256),
  generation INTEGER NOT NULL CHECK(generation > 0),
  rotated_at_millis INTEGER NOT NULL CHECK(rotated_at_millis > 0),
  status TEXT NOT NULL CHECK(status IN ('active','revoked')),
  revoked_at_millis INTEGER,
  CHECK ((status = 'revoked') = (revoked_at_millis IS NOT NULL)),
  UNIQUE(team_id, upstream_name)
) STRICT;
CREATE INDEX gateway_team_credential_bindings_team
  ON gateway_team_credential_bindings(team_id,status,upstream_name);
";

/// Monotonic authority epochs for Principals and direct Project memberships.
///
/// They live beside the frozen domain tables and are maintained by triggers,
/// so every mutation path (including raw statements) advances the epoch in
/// the same transaction as the mutation. Display-label and timestamp edits do
/// not change authority and therefore do not bump an epoch.
pub(super) const AUTHORITY_EPOCH_SCHEMA: &str = "
CREATE TABLE principal_epochs (
    principal_id TEXT PRIMARY KEY,
    epoch INTEGER NOT NULL CHECK(epoch > 0),
    FOREIGN KEY (principal_id) REFERENCES principals(principal_id) ON DELETE CASCADE
) STRICT;
CREATE TABLE project_membership_epochs (
    membership_id TEXT PRIMARY KEY,
    epoch INTEGER NOT NULL CHECK(epoch > 0),
    FOREIGN KEY (membership_id) REFERENCES project_memberships(membership_id) ON DELETE CASCADE
) STRICT;
CREATE TRIGGER principal_epochs_after_insert
AFTER INSERT ON principals
BEGIN
  INSERT INTO principal_epochs(principal_id,epoch) VALUES(NEW.principal_id,1);
END;
CREATE TRIGGER principal_epochs_after_update
AFTER UPDATE OF organization_id, kind, status ON principals
BEGIN
  UPDATE principal_epochs SET epoch=epoch+1 WHERE principal_id=NEW.principal_id;
END;
CREATE TRIGGER principal_epochs_after_link_update
AFTER UPDATE OF status, link_generation, principal_id ON principal_links
BEGIN
  UPDATE principal_epochs SET epoch=epoch+1
  WHERE principal_id IN (OLD.principal_id, NEW.principal_id);
END;
CREATE TRIGGER project_membership_epochs_after_insert
AFTER INSERT ON project_memberships
BEGIN
  INSERT INTO project_membership_epochs(membership_id,epoch) VALUES(NEW.membership_id,1);
END;
CREATE TRIGGER project_membership_epochs_after_update
AFTER UPDATE OF organization_id, project_id, principal_id, role, status ON project_memberships
BEGIN
  UPDATE project_membership_epochs SET epoch=epoch+1 WHERE membership_id=NEW.membership_id;
END;
";

fn install_v7_expansion(connection: &Connection) -> AccessStoreResult<()> {
    for schema in [
        AUTHORITY_OUTBOX_SCHEMA,
        AGENT_TASK_SCHEMA,
        GATEWAY_CREDENTIAL_SCHEMA,
        AUTHORITY_EPOCH_SCHEMA,
    ] {
        connection
            .execute_batch(schema)
            .map_err(super::store::map_sqlite_error)?;
    }
    // Existing rows predate the epoch triggers; seed them at epoch 1 so the
    // epoch tables are complete before any authority read joins against them.
    connection
        .execute_batch(
            "INSERT INTO principal_epochs(principal_id,epoch)
               SELECT principal_id,1 FROM principals
               WHERE principal_id NOT IN (SELECT principal_id FROM principal_epochs);
             INSERT INTO project_membership_epochs(membership_id,epoch)
               SELECT membership_id,1 FROM project_memberships
               WHERE membership_id NOT IN (SELECT membership_id FROM project_membership_epochs);",
        )
        .map_err(super::store::map_sqlite_error)
}

pub(super) const TASK_SCHEDULE_SCHEMA: &str = r#"
CREATE TABLE agent_task_schedules (
 schedule_id TEXT PRIMARY KEY CHECK(length(schedule_id) BETWEEN 1 AND 256),
 owner_kind TEXT NOT NULL CHECK(owner_kind IN ('personal','team','project','installation')),
 owner_id TEXT NOT NULL,
 creator_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 200),
 task_template_json TEXT NOT NULL CHECK(json_valid(task_template_json) AND length(CAST(task_template_json AS BLOB)) <= 2097152),
 retry_policy_json TEXT NOT NULL DEFAULT '{"max_retries":0,"backoff_ms":300000}' CHECK(json_valid(retry_policy_json) AND length(retry_policy_json)<=1024),
 schedule_spec_json TEXT NOT NULL CHECK(json_valid(schedule_spec_json) AND length(schedule_spec_json) <= 4096),
 identity_ref_json TEXT NOT NULL CHECK(json_valid(identity_ref_json) AND length(identity_ref_json) <= 16384),
 ceiling_json TEXT NOT NULL CHECK(json_valid(ceiling_json) AND length(ceiling_json) <= 16384),
 armed INTEGER NOT NULL CHECK(armed IN (0,1)),
 next_run_at INTEGER NOT NULL CHECK(next_run_at >= 0),
 revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0),
 last_task_id TEXT,
 last_error_kind TEXT,
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX agent_task_schedules_due ON agent_task_schedules(armed,next_run_at);
CREATE TABLE agent_task_schedule_occurrences (
 schedule_id TEXT NOT NULL REFERENCES agent_task_schedules(schedule_id) ON DELETE CASCADE,
 occurrence_key TEXT NOT NULL,
 task_id TEXT NOT NULL UNIQUE,
 due_at INTEGER NOT NULL,
 schedule_revision INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('pending','submitted','skipped')),
 claim_token TEXT,
 claim_expires_at INTEGER,
 error_kind TEXT,
 PRIMARY KEY(schedule_id,occurrence_key)
) STRICT;
CREATE INDEX agent_task_schedule_occurrences_pending ON agent_task_schedule_occurrences(state,claim_expires_at);
CREATE TABLE agent_task_schedule_attempts (
 schedule_id TEXT NOT NULL,
 occurrence_key TEXT NOT NULL,
 attempt_number INTEGER NOT NULL CHECK(attempt_number BETWEEN 0 AND 10),
 task_id TEXT NOT NULL UNIQUE,
 next_attempt_at INTEGER NOT NULL CHECK(next_attempt_at>=0),
 state TEXT NOT NULL CHECK(state IN ('pending','submitted','succeeded','failed','cancelled','skipped')),
 claim_token TEXT,
 claim_expires_at INTEGER,
 error_kind TEXT,
 PRIMARY KEY(schedule_id,occurrence_key,attempt_number),
 FOREIGN KEY(schedule_id,occurrence_key) REFERENCES agent_task_schedule_occurrences(schedule_id,occurrence_key) ON DELETE CASCADE
) STRICT;
CREATE INDEX agent_task_schedule_attempts_due ON agent_task_schedule_attempts(state,next_attempt_at,claim_expires_at);
"#;

/// Tables of the removed Dev Containers service, part of every v7-v9 store.
///
/// Nothing in Labby reads or writes them. They stay because the schema manifest
/// is compared exactly on open: dropping them needs a new schema version, and
/// every version crossing costs the operator an approved offline migration.
pub(super) const DEV_CONTAINER_SCHEMA: &str = "
CREATE TABLE dev_container_templates (
    template_id TEXT PRIMARY KEY CHECK(length(trim(template_id)) > 0),
    image_digest TEXT NOT NULL CHECK(length(image_digest) = 71 AND substr(image_digest,1,7) = 'sha256:' AND substr(image_digest,8) NOT GLOB '*[^0-9a-f]*'),
    max_active_instances INTEGER NOT NULL CHECK(max_active_instances > 0),
    cpu_millis INTEGER NOT NULL CHECK(cpu_millis > 0),
    memory_bytes INTEGER NOT NULL CHECK(memory_bytes > 0),
    disk_bytes INTEGER NOT NULL CHECK(disk_bytes > 0),
    max_lifetime_seconds INTEGER NOT NULL CHECK(max_lifetime_seconds > 0),
    host_capabilities_json TEXT NOT NULL CHECK(json_valid(host_capabilities_json)),
    status TEXT NOT NULL CHECK(status IN ('approved','revoked')),
    policy_epoch INTEGER NOT NULL CHECK(policy_epoch > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE dev_container_owner_quotas (
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('installation','team','project','personal')),
    owner_id TEXT NOT NULL CHECK(length(trim(owner_id)) > 0),
    max_active_instances INTEGER NOT NULL CHECK(max_active_instances > 0),
    policy_epoch INTEGER NOT NULL CHECK(policy_epoch > 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(owner_kind, owner_id)
) STRICT;

CREATE TABLE dev_container_instances (
    instance_id TEXT PRIMARY KEY CHECK(length(trim(instance_id)) > 0),
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('installation','team','project','personal')),
    owner_id TEXT NOT NULL CHECK(length(trim(owner_id)) > 0),
    template_id TEXT NOT NULL,
    image_digest TEXT NOT NULL CHECK(length(image_digest) = 71 AND substr(image_digest,1,7) = 'sha256:' AND substr(image_digest,8) NOT GLOB '*[^0-9a-f]*'),
    lifecycle_nonce TEXT NOT NULL UNIQUE CHECK(length(lifecycle_nonce) BETWEEN 32 AND 128),
    desired_state TEXT NOT NULL CHECK(desired_state IN ('running','stopped','deleted')),
    observed_state TEXT NOT NULL CHECK(observed_state IN ('pending','starting','running','stopping','stopped','failed','deleted')),
    cpu_millis INTEGER NOT NULL CHECK(cpu_millis > 0),
    memory_bytes INTEGER NOT NULL CHECK(memory_bytes > 0),
    disk_bytes INTEGER NOT NULL CHECK(disk_bytes > 0),
    lifetime_seconds INTEGER NOT NULL CHECK(lifetime_seconds > 0),
    secret_references_json TEXT NOT NULL CHECK(json_valid(secret_references_json)),
    authority_fingerprint TEXT NOT NULL CHECK(length(trim(authority_fingerprint)) > 0),
    revision INTEGER NOT NULL CHECK(revision > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER,
    CHECK ((desired_state = 'deleted') = (deleted_at IS NOT NULL)),
    FOREIGN KEY(template_id) REFERENCES dev_container_templates(template_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX dev_container_instances_owner_state
    ON dev_container_instances(owner_kind, owner_id, desired_state, observed_state, instance_id);

CREATE TABLE dev_container_ledger (
    event_id TEXT PRIMARY KEY CHECK(length(trim(event_id)) > 0),
    instance_id TEXT NOT NULL,
    lifecycle_nonce TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    event_kind TEXT NOT NULL CHECK(event_kind IN ('created','desired_changed','observed_changed','reconciled')),
    occurred_at INTEGER NOT NULL,
    detail_json TEXT NOT NULL CHECK(json_valid(detail_json) AND length(detail_json) <= 4096),
    UNIQUE(instance_id, revision),
    FOREIGN KEY(instance_id) REFERENCES dev_container_instances(instance_id) ON DELETE RESTRICT
) STRICT;
";

/// Dev Container image tables, unused like [`DEV_CONTAINER_SCHEMA`].
pub(super) const CONTAINER_IMAGE_SCHEMA: &str = r"
CREATE TABLE dev_container_template_drafts (
    template_id TEXT PRIMARY KEY CHECK(length(trim(template_id)) BETWEEN 1 AND 256),
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('installation','team','project','personal')),
    owner_id TEXT NOT NULL CHECK(length(trim(owner_id)) BETWEEN 1 AND 256),
    base_template_id TEXT NOT NULL,
    definition_json TEXT NOT NULL CHECK(json_valid(definition_json) AND length(definition_json) <= 65536),
    max_active_instances INTEGER NOT NULL CHECK(max_active_instances > 0),
    cpu_millis INTEGER NOT NULL CHECK(cpu_millis > 0),
    memory_bytes INTEGER NOT NULL CHECK(memory_bytes > 0),
    disk_bytes INTEGER NOT NULL CHECK(disk_bytes > 0),
    max_lifetime_seconds INTEGER NOT NULL CHECK(max_lifetime_seconds > 0),
    revision INTEGER NOT NULL CHECK(revision > 0),
    authority_fingerprint TEXT NOT NULL CHECK(length(trim(authority_fingerprint)) > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    FOREIGN KEY(base_template_id) REFERENCES dev_container_templates(template_id) ON DELETE RESTRICT
) STRICT;
CREATE INDEX dev_container_template_drafts_owner
    ON dev_container_template_drafts(owner_kind, owner_id, template_id);

CREATE TABLE dev_container_template_environment (
    template_id TEXT NOT NULL,
    name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 128),
    value_kind TEXT NOT NULL CHECK(value_kind IN ('literal','secret_reference')),
    literal_value TEXT CHECK(literal_value IS NULL OR length(literal_value) <= 4096),
    secret_reference TEXT CHECK(secret_reference IS NULL OR length(secret_reference) BETWEEN 1 AND 256),
    PRIMARY KEY(template_id, name),
    CHECK (
        (value_kind = 'literal' AND literal_value IS NOT NULL AND secret_reference IS NULL)
        OR
        (value_kind = 'secret_reference' AND literal_value IS NULL AND secret_reference IS NOT NULL)
    ),
    FOREIGN KEY(template_id) REFERENCES dev_container_template_drafts(template_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE dev_container_image_builds (
    build_id TEXT PRIMARY KEY CHECK(length(trim(build_id)) BETWEEN 1 AND 128),
    request_id TEXT NOT NULL CHECK(length(trim(request_id)) BETWEEN 1 AND 256),
    actor_principal_id TEXT NOT NULL CHECK(length(trim(actor_principal_id)) BETWEEN 1 AND 256),
    identity_ref_json TEXT NOT NULL CHECK(json_valid(identity_ref_json) AND length(identity_ref_json) <= 16384),
    ceiling_json TEXT NOT NULL CHECK(json_valid(ceiling_json) AND length(ceiling_json) <= 16384),
    template_id TEXT NOT NULL,
    source_revision INTEGER NOT NULL CHECK(source_revision > 0),
    source_digest TEXT NOT NULL CHECK(length(source_digest) = 71 AND substr(source_digest,1,7) = 'sha256:' AND substr(source_digest,8) NOT GLOB '*[^0-9a-f]*'),
    source_snapshot_json TEXT NOT NULL CHECK(json_valid(source_snapshot_json) AND length(source_snapshot_json) <= 65536),
    lifecycle_nonce TEXT NOT NULL UNIQUE CHECK(length(lifecycle_nonce) BETWEEN 32 AND 128),
    builder_instance_name TEXT NOT NULL UNIQUE CHECK(length(trim(builder_instance_name)) BETWEEN 1 AND 63),
    request_kind TEXT NOT NULL CHECK(request_kind IN ('build','rebuild')),
    state TEXT NOT NULL CHECK(state IN ('queued','building','succeeded','failed','paused')),
    step TEXT NOT NULL CHECK(step IN ('queued','launching','provisioning','publishing','cleanup','complete')),
    progress INTEGER NOT NULL CHECK(progress BETWEEN 0 AND 100),
    engine_operation_id TEXT CHECK(engine_operation_id IS NULL OR length(engine_operation_id) BETWEEN 1 AND 256),
    output_image_digest TEXT CHECK(output_image_digest IS NULL OR (length(output_image_digest) = 71 AND substr(output_image_digest,1,7) = 'sha256:' AND substr(output_image_digest,8) NOT GLOB '*[^0-9a-f]*')),
    error_kind TEXT CHECK(error_kind IS NULL OR length(error_kind) <= 64),
    error_summary TEXT CHECK(error_summary IS NULL OR length(error_summary) <= 1024),
    authority_fingerprint TEXT NOT NULL CHECK(length(trim(authority_fingerprint)) > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    started_at INTEGER,
    completed_at INTEGER,
    UNIQUE(actor_principal_id, request_id),
    CHECK (
        (state = 'succeeded' AND output_image_digest IS NOT NULL AND error_kind IS NULL AND completed_at IS NOT NULL)
        OR
        (state = 'failed' AND output_image_digest IS NULL AND error_kind IS NOT NULL AND completed_at IS NOT NULL)
        OR
        (state IN ('queued','building','paused') AND output_image_digest IS NULL AND completed_at IS NULL)
    ),
    FOREIGN KEY(template_id) REFERENCES dev_container_template_drafts(template_id) ON DELETE RESTRICT,
    FOREIGN KEY(actor_principal_id) REFERENCES principals(principal_id) ON DELETE RESTRICT
) STRICT;
CREATE UNIQUE INDEX dev_container_image_builds_one_active
    ON dev_container_image_builds(template_id)
    WHERE state IN ('queued','building','paused');
CREATE INDEX dev_container_image_builds_template_created
    ON dev_container_image_builds(template_id, created_at DESC, build_id);

CREATE TABLE dev_container_published_images (
    template_id TEXT NOT NULL,
    publication_revision INTEGER NOT NULL CHECK(publication_revision > 0),
    source_revision INTEGER NOT NULL CHECK(source_revision > 0),
    source_digest TEXT NOT NULL CHECK(length(source_digest) = 71 AND substr(source_digest,1,7) = 'sha256:' AND substr(source_digest,8) NOT GLOB '*[^0-9a-f]*'),
    image_digest TEXT NOT NULL CHECK(length(image_digest) = 71 AND substr(image_digest,1,7) = 'sha256:' AND substr(image_digest,8) NOT GLOB '*[^0-9a-f]*'),
    build_id TEXT NOT NULL UNIQUE,
    is_current INTEGER NOT NULL CHECK(is_current IN (0,1)),
    published_at INTEGER NOT NULL,
    PRIMARY KEY(template_id, publication_revision),
    FOREIGN KEY(template_id) REFERENCES dev_container_template_drafts(template_id) ON DELETE RESTRICT,
    FOREIGN KEY(build_id) REFERENCES dev_container_image_builds(build_id) ON DELETE RESTRICT
) STRICT;
CREATE UNIQUE INDEX dev_container_published_images_one_current
    ON dev_container_published_images(template_id)
    WHERE is_current = 1;

CREATE TABLE dev_container_launch_manifests (
    manifest_digest TEXT PRIMARY KEY CHECK(length(manifest_digest) = 71 AND substr(manifest_digest,1,7) = 'sha256:' AND substr(manifest_digest,8) NOT GLOB '*[^0-9a-f]*'),
    template_id TEXT NOT NULL,
    source_revision INTEGER NOT NULL CHECK(source_revision > 0),
    source_digest TEXT NOT NULL CHECK(length(source_digest) = 71 AND substr(source_digest,1,7) = 'sha256:' AND substr(source_digest,8) NOT GLOB '*[^0-9a-f]*'),
    source_build_id TEXT NOT NULL UNIQUE,
    image_digest TEXT NOT NULL CHECK(length(image_digest) = 71 AND substr(image_digest,1,7) = 'sha256:' AND substr(image_digest,8) NOT GLOB '*[^0-9a-f]*'),
    catalog_generation TEXT NOT NULL CHECK(length(catalog_generation) BETWEEN 1 AND 256),
    catalog_digest TEXT NOT NULL CHECK(length(catalog_digest) = 71 AND substr(catalog_digest,1,7) = 'sha256:' AND substr(catalog_digest,8) NOT GLOB '*[^0-9a-f]*'),
    network_mask INTEGER NOT NULL CHECK(network_mask BETWEEN 0 AND 15),
    profiles_json TEXT NOT NULL CHECK(json_valid(profiles_json) AND json_type(profiles_json) = 'array'),
    environment_json TEXT NOT NULL CHECK(json_valid(environment_json) AND json_type(environment_json) = 'array'),
    created_at INTEGER NOT NULL CHECK(created_at >= 0),
    FOREIGN KEY(source_build_id) REFERENCES dev_container_image_builds(build_id) ON DELETE RESTRICT
) STRICT;
ALTER TABLE dev_container_templates ADD COLUMN launch_manifest_digest TEXT
    REFERENCES dev_container_launch_manifests(manifest_digest) ON DELETE RESTRICT;
ALTER TABLE dev_container_instances ADD COLUMN launch_manifest_digest TEXT
    REFERENCES dev_container_launch_manifests(manifest_digest) ON DELETE RESTRICT;
CREATE INDEX dev_container_instances_launch_manifest_idx
    ON dev_container_instances(launch_manifest_digest);
";

/// v8 added only tables a shipped feature consumed: recurring Task schedules
/// (since retired, tables kept) and dev-container image drafts, builds, and
/// publications. Session evidence and Task-input tables are not part of v8.
fn install_v8_expansion(connection: &Connection) -> AccessStoreResult<()> {
    connection
        .execute_batch(TASK_SCHEDULE_SCHEMA)
        .map_err(super::store::map_sqlite_error)?;
    connection
        .execute_batch(CONTAINER_IMAGE_SCHEMA)
        .map_err(super::store::map_sqlite_error)
}

/// v9 adds the first consumed local Artifact distribution state: authoritative
/// ownership/publisher ceilings, assignment ceilings, managed mirrors, and
/// follow subscriptions. Destination pairing and network delivery remain a
/// later migration so the local policy/state machine is proven independently.
fn install_v9_expansion(connection: &Connection) -> AccessStoreResult<()> {
    connection
        .execute_batch(super::artifact_distribution::SCHEMA)
        .map_err(super::store::map_sqlite_error)
}

/// In-memory connection holding the exact current schema. Both integrity
/// validation and migration tests compare manifests against this.
pub(super) fn canonical_current_schema() -> AccessStoreResult<Connection> {
    let connection = Connection::open_in_memory().map_err(super::store::map_sqlite_error)?;
    for schema in [
        SCHEMA_V2_METADATA,
        DOMAIN_SCHEMA,
        TEAM_AUTHORITY_SCHEMA,
        DEV_CONTAINER_SCHEMA,
    ] {
        connection
            .execute_batch(schema)
            .map_err(super::store::map_sqlite_error)?;
    }
    install_v7_expansion(&connection)?;
    install_v8_expansion(&connection)?;
    install_v9_expansion(&connection)?;
    Ok(connection)
}

pub(super) const DOMAIN_SCHEMA: &str = "
CREATE TABLE organizations (
    organization_id TEXT PRIMARY KEY,
    name TEXT NOT NULL CHECK(length(trim(name)) > 0),
    status TEXT NOT NULL CHECK(status IN ('active', 'suspended', 'disabled')),
    policy_epoch INTEGER NOT NULL DEFAULT 0 CHECK(policy_epoch >= 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (organization_id, policy_epoch)
) STRICT;

CREATE TABLE principals (
    principal_id TEXT PRIMARY KEY,
    organization_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('user', 'service_account')),
    status TEXT NOT NULL CHECK(status IN ('active', 'suspended', 'disabled')),
    display_name TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (organization_id, principal_id),
    FOREIGN KEY (organization_id) REFERENCES organizations(organization_id) ON DELETE RESTRICT
) STRICT;

CREATE TABLE principal_links (
    link_id TEXT PRIMARY KEY,
    principal_id TEXT NOT NULL,
    link_kind TEXT NOT NULL CHECK(link_kind IN ('external', 'local_credential')),
    issuer TEXT,
    subject TEXT,
    credential_id TEXT,
    status TEXT NOT NULL CHECK(status IN ('active', 'revoked')),
    verification_generation INTEGER NOT NULL CHECK(verification_generation > 0),
    link_generation INTEGER NOT NULL CHECK(link_generation > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK (
      (link_kind = 'external' AND issuer IS NOT NULL AND length(trim(issuer)) > 0
       AND subject IS NOT NULL AND length(trim(subject)) > 0 AND credential_id IS NULL)
      OR
      (link_kind = 'local_credential' AND issuer IS NULL AND subject IS NULL
       AND credential_id IS NOT NULL AND length(trim(credential_id)) > 0)
    ),
    FOREIGN KEY (principal_id) REFERENCES principals(principal_id) ON DELETE RESTRICT
) STRICT;
CREATE UNIQUE INDEX principal_links_external_unique
    ON principal_links(issuer, subject) WHERE link_kind = 'external';
CREATE UNIQUE INDEX principal_links_local_unique
    ON principal_links(credential_id) WHERE link_kind = 'local_credential';

CREATE TABLE projects (
    project_id TEXT PRIMARY KEY,
    organization_id TEXT NOT NULL,
    name TEXT NOT NULL CHECK(length(trim(name)) > 0),
    status TEXT NOT NULL CHECK(status IN ('active', 'suspended', 'disabled')),
    project_policy_epoch INTEGER NOT NULL DEFAULT 0 CHECK(project_policy_epoch >= 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (organization_id, project_id),
    FOREIGN KEY (organization_id) REFERENCES organizations(organization_id) ON DELETE RESTRICT
) STRICT;

CREATE TABLE project_memberships (
    membership_id TEXT PRIMARY KEY,
    organization_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('owner', 'admin', 'member', 'viewer')),
    status TEXT NOT NULL CHECK(status IN ('active', 'suspended', 'disabled')),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (organization_id, project_id, principal_id),
    FOREIGN KEY (organization_id, project_id)
      REFERENCES projects(organization_id, project_id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, principal_id)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, created_by)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT
) STRICT;

CREATE TABLE project_loadouts (
    organization_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    loadout_name TEXT NOT NULL CHECK(length(trim(loadout_name)) > 0),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (organization_id, project_id),
    FOREIGN KEY (organization_id, project_id)
      REFERENCES projects(organization_id, project_id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, created_by)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT
) STRICT;

CREATE TABLE access_audit (
    event_id TEXT PRIMARY KEY,
    occurred_at INTEGER NOT NULL,
    correlation_id TEXT,
    actor_principal_id TEXT NOT NULL,
    organization_id TEXT NOT NULL,
    project_id TEXT,
    action TEXT NOT NULL CHECK(length(trim(action)) > 0),
    target_kind TEXT NOT NULL CHECK(length(trim(target_kind)) > 0),
    target_fingerprint TEXT NOT NULL CHECK(length(trim(target_fingerprint)) > 0),
    decision TEXT NOT NULL CHECK(decision IN ('allow', 'deny')),
    reason_code TEXT NOT NULL CHECK(length(trim(reason_code)) > 0),
    policy_epoch INTEGER NOT NULL CHECK(policy_epoch >= 0),
    metadata_json TEXT NOT NULL DEFAULT '{}',
    FOREIGN KEY (organization_id) REFERENCES organizations(organization_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, actor_principal_id)
      REFERENCES principals(organization_id, principal_id) ON DELETE RESTRICT,
    FOREIGN KEY (organization_id, project_id)
      REFERENCES projects(organization_id, project_id) ON DELETE RESTRICT
) STRICT;

";

#[cfg(test)]
mod credential_migration_tests;
