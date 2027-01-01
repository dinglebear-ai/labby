pub const APPLICATION_ID: i64 = super::migrations::APPLICATION_ID;
pub const DOMAIN_SCHEMA: &str = super::migrations::DOMAIN_SCHEMA;
pub const V1_METADATA_SCHEMA: &str = super::migrations::V1_METADATA_SCHEMA;
pub const V1_SCHEMA_FINGERPRINT: &str = super::migrations::V1_SCHEMA_FINGERPRINT;
pub const V1_SCHEMA_VERSION: i64 = super::migrations::V1_SCHEMA_VERSION;

pub const SCHEMA_FINGERPRINT: &str = super::migrations::SCHEMA_FINGERPRINT;
pub const V5_SCHEMA_FINGERPRINT: &str = super::migrations::V5_SCHEMA_FINGERPRINT;
pub const V8_LEGACY_SCHEMA_FINGERPRINT: &str = super::migrations::V8_LEGACY_SCHEMA_FINGERPRINT;
pub const V8_SCHEMA_VERSION: i64 = super::migrations::V8_SCHEMA_VERSION;

pub fn canonical_legacy_v8_schema() -> Result<rusqlite::Connection, super::AccessStoreError> {
    super::migrations::canonical_legacy_v8_schema()
}

pub fn canonical_v5_schema() -> Result<rusqlite::Connection, super::AccessStoreError> {
    super::migrations::canonical_v5_schema()
}

/// Check a store the way opening it does.
pub fn validate(connection: &rusqlite::Connection) -> Result<(), super::AccessStoreError> {
    super::integrity::validate(connection)
}

/// Model the operator flow that follows a same-major backup restore: the
/// restored legacy store is checkpointed and the resulting artifact is
/// approved for activation. Returns the evidence source the next open must
/// present, so a restore never migrates a legacy store implicitly.
pub fn approve_restored_store(
    database: &std::path::Path,
    checkpoint: &std::path::Path,
    evidence: &std::path::Path,
) -> super::migrations::MigrationEvidenceSource {
    let source = rusqlite::Connection::open(database).expect("open restored access store");
    let found: i64 = source
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("restored schema version");
    source
        .execute("VACUUM INTO ?1", [checkpoint.to_string_lossy().as_ref()])
        .expect("checkpoint the restored store");
    drop(source);
    let digest = super::migrations::sha256_file(checkpoint).expect("checkpoint digest");
    std::fs::write(
        evidence,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": "labby.access-migration-approval/v1",
            "operation_id": format!("restore-{found}-to-{}", super::migrations::SCHEMA_VERSION),
            "source_version": found,
            "target_version": super::migrations::SCHEMA_VERSION,
            "target_fingerprint": super::migrations::SCHEMA_FINGERPRINT,
            "checkpoint_path": checkpoint,
            "checkpoint_sha256": digest,
            "activate": true
        }))
        .expect("serialize approval"),
    )
    .expect("write approval");
    super::migrations::MigrationEvidenceSource::Path(evidence.to_path_buf())
}
