use super::store::{FileStashStoreError, Result};
use rusqlite::{Connection, TransactionBehavior, params};
pub(super) const APPLICATION_ID: i64 = 0x4c_46_53_31;
pub(crate) const SCHEMA_VERSION: i64 = 7;
pub(super) const SCHEMA_FINGERPRINT: &str = "labby-file-stash-v7-public-links";
const V2_FINGERPRINT: &str = "labby-file-stash-v2-20260906-quota-counters";
const V3_FINGERPRINT: &str = "labby-file-stash-v3-context-folders";
const V4_FINGERPRINT: &str = "labby-file-stash-v4-expiry-links";
const V5_FINGERPRINT: &str = "labby-file-stash-v5-artifacts";
const V6_FINGERPRINT: &str = "labby-file-stash-v6-replace-text";
pub(super) fn migrate(connection: &mut Connection, snapshot_id: &str) -> Result<()> {
    let found: i64 = connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(FileStashStoreError::sqlite)?;
    if found > SCHEMA_VERSION {
        return Err(FileStashStoreError::NewerSchema(found));
    }
    if found == 0 {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(FileStashStoreError::sqlite)?;
        tx.execute_batch(SCHEMA)
            .map_err(FileStashStoreError::sqlite)?;
        for step in [MIGRATE_V4_TO_V5, MIGRATE_V5_TO_V6, MIGRATE_V6_TO_V7] {
            tx.execute_batch(step)
                .map_err(FileStashStoreError::sqlite)?;
        }
        tx.execute(
            "INSERT INTO stash_metadata VALUES(1,?1,?2,?3,unixepoch())",
            params![SCHEMA_VERSION, SCHEMA_FINGERPRINT, snapshot_id],
        )
        .map_err(FileStashStoreError::sqlite)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(FileStashStoreError::sqlite)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(FileStashStoreError::sqlite)?;
        tx.commit().map_err(FileStashStoreError::sqlite)?;
    } else if found < SCHEMA_VERSION {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(FileStashStoreError::sqlite)?;
        match found {
            2 => validate_generation(&tx, snapshot_id, 2, V2_FINGERPRINT)?,
            3 => validate_generation(&tx, snapshot_id, 3, V3_FINGERPRINT)?,
            4 => validate_generation(&tx, snapshot_id, 4, V4_FINGERPRINT)?,
            5 => validate_generation(&tx, snapshot_id, 5, V5_FINGERPRINT)?,
            6 => validate_generation(&tx, snapshot_id, 6, V6_FINGERPRINT)?,
            // v1 databases carry several fingerprints; the checks after the
            // upgrade still reject a foreign or damaged one.
            _ => {}
        }
        for (from, step) in [
            (1, MIGRATE_V1_TO_V2),
            (2, MIGRATE_V2_TO_V3),
            (3, MIGRATE_V3_TO_V4),
            (4, MIGRATE_V4_TO_V5),
            (5, MIGRATE_V5_TO_V6),
            (6, MIGRATE_V6_TO_V7),
        ] {
            if found <= from {
                tx.execute_batch(step)
                    .map_err(FileStashStoreError::sqlite)?;
            }
        }
        tx.execute(
            "UPDATE stash_metadata SET schema_version=?1,schema_fingerprint=?2,updated_at=unixepoch() WHERE singleton=1",
            params![SCHEMA_VERSION, SCHEMA_FINGERPRINT],
        )
        .map_err(FileStashStoreError::sqlite)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(FileStashStoreError::sqlite)?;
        validate(&tx, snapshot_id)?;
        tx.commit().map_err(FileStashStoreError::sqlite)?;
    }
    validate(connection, snapshot_id)
}
fn validate(c: &Connection, snapshot_id: &str) -> Result<()> {
    validate_generation(c, snapshot_id, SCHEMA_VERSION, SCHEMA_FINGERPRINT)
}
fn validate_generation(
    c: &Connection,
    snapshot_id: &str,
    version: i64,
    fingerprint: &str,
) -> Result<()> {
    let app: i64 = c
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(FileStashStoreError::sqlite)?;
    if app != APPLICATION_ID {
        return Err(FileStashStoreError::Corrupt);
    }
    let m:(i64,String,String)=c.query_row("SELECT schema_version,schema_fingerprint,snapshot_id FROM stash_metadata WHERE singleton=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(FileStashStoreError::sqlite)?;
    if m.0 != version || m.1 != fingerprint {
        return Err(FileStashStoreError::Corrupt);
    }
    if m.2 != snapshot_id {
        return Err(FileStashStoreError::BackupMismatch);
    }
    // Full integrity_check at open: File Stash metadata is small and a
    // missed index corruption would otherwise surface as inconsistent
    // listings rather than a Blocked(Corrupt) verdict.
    let check: String = c
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(FileStashStoreError::sqlite)?;
    if check == "ok" {
        Ok(())
    } else {
        Err(FileStashStoreError::Corrupt)
    }
}
/// Schema v3. A new database takes this and then the steps after it.
/// Schema v4. A new database gets it and then the steps after it.
const SCHEMA: &str = r"
CREATE TABLE stash_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version IN(1,2,3,4)),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
CREATE TABLE name_claims(owner_principal_id TEXT NOT NULL,collision_key TEXT NOT NULL,record_kind TEXT NOT NULL CHECK(record_kind IN('pending','file')),record_id TEXT NOT NULL,PRIMARY KEY(owner_principal_id,collision_key),UNIQUE(record_kind,record_id)) STRICT;
CREATE TABLE pending_uploads(upload_id TEXT PRIMARY KEY,owner_principal_id TEXT NOT NULL CHECK(length(trim(owner_principal_id))>0),display_name TEXT NOT NULL,collision_key TEXT NOT NULL,reserved_bytes INTEGER NOT NULL CHECK(reserved_bytes>=0),state TEXT NOT NULL CHECK(state IN('pending','blob_published')),expires_at INTEGER NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,folder TEXT NOT NULL DEFAULT '',content_type TEXT NOT NULL DEFAULT 'application/octet-stream',retain_seconds INTEGER CHECK(retain_seconds>0),saved_by TEXT) STRICT;
CREATE UNIQUE INDEX stash_pending_owner_name ON pending_uploads(owner_principal_id,collision_key); CREATE INDEX stash_pending_janitor ON pending_uploads(expires_at,upload_id);
CREATE TRIGGER stash_pending_claim_insert AFTER INSERT ON pending_uploads BEGIN INSERT INTO name_claims VALUES(NEW.owner_principal_id,NEW.collision_key,'pending',NEW.upload_id); END;
CREATE TRIGGER stash_pending_claim_delete AFTER DELETE ON pending_uploads BEGIN DELETE FROM name_claims WHERE record_kind='pending' AND record_id=OLD.upload_id; END;
CREATE TABLE files(file_id TEXT PRIMARY KEY,owner_principal_id TEXT NOT NULL CHECK(length(trim(owner_principal_id))>0),display_name TEXT NOT NULL,collision_key TEXT NOT NULL,size_bytes INTEGER NOT NULL CHECK(size_bytes>=0),blob_key TEXT NOT NULL UNIQUE,ready INTEGER NOT NULL CHECK(ready IN(0,1)),created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,folder TEXT NOT NULL DEFAULT '',content_type TEXT NOT NULL DEFAULT 'application/octet-stream',expires_at INTEGER,saved_by TEXT) STRICT;
CREATE UNIQUE INDEX stash_files_owner_name ON files(owner_principal_id,collision_key); CREATE INDEX stash_files_owner_list ON files(owner_principal_id,ready,created_at DESC,file_id DESC);
CREATE TRIGGER stash_file_claim_insert AFTER INSERT ON files BEGIN INSERT INTO name_claims VALUES(NEW.owner_principal_id,NEW.collision_key,'file',NEW.file_id); END;
CREATE TRIGGER stash_file_claim_delete AFTER DELETE ON files BEGIN DELETE FROM name_claims WHERE record_kind='file' AND record_id=OLD.file_id; END;
CREATE TRIGGER stash_file_claim_update AFTER UPDATE OF collision_key ON files BEGIN UPDATE name_claims SET collision_key=NEW.collision_key WHERE record_kind='file' AND record_id=OLD.file_id; END;
CREATE TABLE grants(grant_id TEXT PRIMARY KEY,file_id TEXT NOT NULL REFERENCES files(file_id) ON DELETE CASCADE,grantee_principal_id TEXT NOT NULL CHECK(length(trim(grantee_principal_id))>0),state TEXT NOT NULL CHECK(state IN('active','revoked')),created_at INTEGER NOT NULL,revoked_at INTEGER,CHECK((state='active' AND revoked_at IS NULL)OR(state='revoked' AND revoked_at IS NOT NULL))) STRICT;
CREATE UNIQUE INDEX stash_grants_active_unique ON grants(file_id,grantee_principal_id) WHERE state='active'; CREATE INDEX stash_grants_file_grantee ON grants(file_id,grantee_principal_id,state);
CREATE INDEX stash_grants_active_page ON grants(file_id,grant_id) WHERE state='active';
CREATE INDEX stash_grants_grantee_files ON grants(grantee_principal_id,state,file_id);
CREATE INDEX stash_files_expiry ON files(expires_at,file_id) WHERE expires_at IS NOT NULL;
CREATE TABLE links(token_hash TEXT PRIMARY KEY,kind TEXT NOT NULL CHECK(kind IN('upload','download')),owner_principal_id TEXT NOT NULL CHECK(length(trim(owner_principal_id))>0),file_id TEXT REFERENCES files(file_id) ON DELETE CASCADE,display_name TEXT NOT NULL,folder TEXT NOT NULL,content_type TEXT,retain_seconds INTEGER CHECK(retain_seconds>0),max_bytes INTEGER CHECK(max_bytes>=0),expires_at INTEGER NOT NULL,created_at INTEGER NOT NULL,saved_by TEXT,CHECK((kind='download')=(file_id IS NOT NULL))) STRICT;
CREATE INDEX stash_links_owner ON links(owner_principal_id,expires_at); CREATE INDEX stash_links_expiry ON links(expires_at); CREATE INDEX stash_links_file ON links(file_id);
CREATE TRIGGER stash_grant_not_owner BEFORE INSERT ON grants WHEN EXISTS(SELECT 1 FROM files WHERE file_id=NEW.file_id AND owner_principal_id=NEW.grantee_principal_id) BEGIN SELECT RAISE(ABORT,'owner cannot be grantee'); END;
CREATE TRIGGER stash_grant_update_not_owner BEFORE UPDATE OF file_id,grantee_principal_id ON grants WHEN EXISTS(SELECT 1 FROM files WHERE file_id=NEW.file_id AND owner_principal_id=NEW.grantee_principal_id) BEGIN SELECT RAISE(ABORT,'owner cannot be grantee'); END;
CREATE TABLE stash_usage(owner_principal_id TEXT PRIMARY KEY,committed_bytes INTEGER NOT NULL DEFAULT 0 CHECK(committed_bytes>=0),reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK(reserved_bytes>=0),live_files INTEGER NOT NULL DEFAULT 0 CHECK(live_files>=0),pending_files INTEGER NOT NULL DEFAULT 0 CHECK(pending_files>=0)) STRICT;
CREATE TABLE stash_instance_usage(singleton INTEGER PRIMARY KEY CHECK(singleton=1),committed_bytes INTEGER NOT NULL DEFAULT 0 CHECK(committed_bytes>=0),reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK(reserved_bytes>=0),live_files INTEGER NOT NULL DEFAULT 0 CHECK(live_files>=0),pending_files INTEGER NOT NULL DEFAULT 0 CHECK(pending_files>=0)) STRICT;
INSERT INTO stash_instance_usage VALUES(1,0,0,0,0);
CREATE TABLE stash_recovery(singleton INTEGER PRIMARY KEY CHECK(singleton=1),phase TEXT NOT NULL CHECK(phase IN('pending','complete')),cursor TEXT NOT NULL,updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_recovery VALUES(1,'complete','',unixepoch());
CREATE TRIGGER stash_pending_usage_insert AFTER INSERT ON pending_uploads BEGIN INSERT INTO stash_usage(owner_principal_id,reserved_bytes,pending_files) VALUES(NEW.owner_principal_id,NEW.reserved_bytes,1) ON CONFLICT(owner_principal_id) DO UPDATE SET reserved_bytes=reserved_bytes+NEW.reserved_bytes,pending_files=pending_files+1; UPDATE stash_instance_usage SET reserved_bytes=reserved_bytes+NEW.reserved_bytes,pending_files=pending_files+1 WHERE singleton=1; END;
CREATE TRIGGER stash_pending_usage_delete AFTER DELETE ON pending_uploads BEGIN UPDATE stash_usage SET reserved_bytes=reserved_bytes-OLD.reserved_bytes,pending_files=pending_files-1 WHERE owner_principal_id=OLD.owner_principal_id; UPDATE stash_instance_usage SET reserved_bytes=reserved_bytes-OLD.reserved_bytes,pending_files=pending_files-1 WHERE singleton=1; END;
CREATE TRIGGER stash_file_usage_insert AFTER INSERT ON files WHEN NEW.ready=1 BEGIN INSERT INTO stash_usage(owner_principal_id,committed_bytes,live_files) VALUES(NEW.owner_principal_id,NEW.size_bytes,1) ON CONFLICT(owner_principal_id) DO UPDATE SET committed_bytes=committed_bytes+NEW.size_bytes,live_files=live_files+1; UPDATE stash_instance_usage SET committed_bytes=committed_bytes+NEW.size_bytes,live_files=live_files+1 WHERE singleton=1; END;
CREATE TRIGGER stash_file_usage_delete AFTER DELETE ON files WHEN OLD.ready=1 BEGIN UPDATE stash_usage SET committed_bytes=committed_bytes-OLD.size_bytes,live_files=live_files-1 WHERE owner_principal_id=OLD.owner_principal_id; UPDATE stash_instance_usage SET committed_bytes=committed_bytes-OLD.size_bytes,live_files=live_files-1 WHERE singleton=1; END;
";

// The original v1 metadata table permits only schema_version=1. Rebuild it
// within the same transaction before updating the version, retaining the
// snapshot identity and timestamp verbatim until the migration is validated.
const MIGRATE_V1_TO_V2: &str = r"
CREATE TABLE stash_metadata_v2(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version IN(1,2)),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_metadata_v2 SELECT singleton,schema_version,schema_fingerprint,snapshot_id,updated_at FROM stash_metadata;
DROP TABLE stash_metadata;
ALTER TABLE stash_metadata_v2 RENAME TO stash_metadata;
CREATE TABLE stash_usage(owner_principal_id TEXT PRIMARY KEY,committed_bytes INTEGER NOT NULL DEFAULT 0 CHECK(committed_bytes>=0),reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK(reserved_bytes>=0),live_files INTEGER NOT NULL DEFAULT 0 CHECK(live_files>=0),pending_files INTEGER NOT NULL DEFAULT 0 CHECK(pending_files>=0)) STRICT;
INSERT INTO stash_usage(owner_principal_id,committed_bytes,reserved_bytes,live_files,pending_files) SELECT owner_principal_id,SUM(committed_bytes),SUM(reserved_bytes),SUM(live_files),SUM(pending_files) FROM (SELECT owner_principal_id,SUM(size_bytes) committed_bytes,0 reserved_bytes,COUNT(*) live_files,0 pending_files FROM files WHERE ready=1 GROUP BY owner_principal_id UNION ALL SELECT owner_principal_id,0,SUM(reserved_bytes),0,COUNT(*) FROM pending_uploads GROUP BY owner_principal_id) GROUP BY owner_principal_id;
CREATE TABLE stash_instance_usage(singleton INTEGER PRIMARY KEY CHECK(singleton=1),committed_bytes INTEGER NOT NULL DEFAULT 0 CHECK(committed_bytes>=0),reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK(reserved_bytes>=0),live_files INTEGER NOT NULL DEFAULT 0 CHECK(live_files>=0),pending_files INTEGER NOT NULL DEFAULT 0 CHECK(pending_files>=0)) STRICT;
INSERT INTO stash_instance_usage SELECT 1,COALESCE(SUM(size_bytes),0),(SELECT COALESCE(SUM(reserved_bytes),0) FROM pending_uploads),COUNT(*),(SELECT COUNT(*) FROM pending_uploads) FROM files WHERE ready=1;
CREATE TABLE stash_recovery(singleton INTEGER PRIMARY KEY CHECK(singleton=1),phase TEXT NOT NULL CHECK(phase IN('pending','complete')),cursor TEXT NOT NULL,updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_recovery VALUES(1,'complete','',unixepoch());
CREATE TRIGGER stash_pending_usage_insert AFTER INSERT ON pending_uploads BEGIN INSERT INTO stash_usage(owner_principal_id,reserved_bytes,pending_files) VALUES(NEW.owner_principal_id,NEW.reserved_bytes,1) ON CONFLICT(owner_principal_id) DO UPDATE SET reserved_bytes=reserved_bytes+NEW.reserved_bytes,pending_files=pending_files+1; UPDATE stash_instance_usage SET reserved_bytes=reserved_bytes+NEW.reserved_bytes,pending_files=pending_files+1 WHERE singleton=1; END;
CREATE TRIGGER stash_pending_usage_delete AFTER DELETE ON pending_uploads BEGIN UPDATE stash_usage SET reserved_bytes=reserved_bytes-OLD.reserved_bytes,pending_files=pending_files-1 WHERE owner_principal_id=OLD.owner_principal_id; UPDATE stash_instance_usage SET reserved_bytes=reserved_bytes-OLD.reserved_bytes,pending_files=pending_files-1 WHERE singleton=1; END;
CREATE TRIGGER stash_file_usage_insert AFTER INSERT ON files WHEN NEW.ready=1 BEGIN INSERT INTO stash_usage(owner_principal_id,committed_bytes,live_files) VALUES(NEW.owner_principal_id,NEW.size_bytes,1) ON CONFLICT(owner_principal_id) DO UPDATE SET committed_bytes=committed_bytes+NEW.size_bytes,live_files=live_files+1; UPDATE stash_instance_usage SET committed_bytes=committed_bytes+NEW.size_bytes,live_files=live_files+1 WHERE singleton=1; END;
CREATE TRIGGER stash_file_usage_delete AFTER DELETE ON files WHEN OLD.ready=1 BEGIN UPDATE stash_usage SET committed_bytes=committed_bytes-OLD.size_bytes,live_files=live_files-1 WHERE owner_principal_id=OLD.owner_principal_id; UPDATE stash_instance_usage SET committed_bytes=committed_bytes-OLD.size_bytes,live_files=live_files-1 WHERE singleton=1; END;
";

const MIGRATE_V2_TO_V3: &str = r"
ALTER TABLE stash_metadata RENAME TO stash_metadata_v2;
CREATE TABLE stash_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version IN(1,2,3)),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_metadata SELECT * FROM stash_metadata_v2;
DROP TABLE stash_metadata_v2;
ALTER TABLE files ADD COLUMN folder TEXT NOT NULL DEFAULT '';
ALTER TABLE files ADD COLUMN content_type TEXT NOT NULL DEFAULT 'application/octet-stream';
ALTER TABLE pending_uploads ADD COLUMN folder TEXT NOT NULL DEFAULT '';
ALTER TABLE pending_uploads ADD COLUMN content_type TEXT NOT NULL DEFAULT 'application/octet-stream';
";

// Files can delete themselves (`files.expires_at`, set at commit from
// `pending_uploads.retain_seconds`), say who saved them (`saved_by`), and move
// through one-time links (`links`).
const MIGRATE_V3_TO_V4: &str = r"
ALTER TABLE stash_metadata RENAME TO stash_metadata_v3;
CREATE TABLE stash_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version IN(1,2,3,4)),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_metadata SELECT * FROM stash_metadata_v3;
DROP TABLE stash_metadata_v3;
ALTER TABLE pending_uploads ADD COLUMN retain_seconds INTEGER CHECK(retain_seconds>0);
ALTER TABLE files ADD COLUMN expires_at INTEGER;
ALTER TABLE pending_uploads ADD COLUMN saved_by TEXT;
ALTER TABLE files ADD COLUMN saved_by TEXT;
CREATE INDEX stash_files_expiry ON files(expires_at,file_id) WHERE expires_at IS NOT NULL;
CREATE TABLE links(token_hash TEXT PRIMARY KEY,kind TEXT NOT NULL CHECK(kind IN('upload','download')),owner_principal_id TEXT NOT NULL CHECK(length(trim(owner_principal_id))>0),file_id TEXT REFERENCES files(file_id) ON DELETE CASCADE,display_name TEXT NOT NULL,folder TEXT NOT NULL,content_type TEXT,retain_seconds INTEGER CHECK(retain_seconds>0),max_bytes INTEGER CHECK(max_bytes>=0),expires_at INTEGER NOT NULL,created_at INTEGER NOT NULL,saved_by TEXT,CHECK((kind='download')=(file_id IS NOT NULL))) STRICT;
CREATE INDEX stash_links_owner ON links(owner_principal_id,expires_at); CREATE INDEX stash_links_expiry ON links(expires_at); CREATE INDEX stash_links_file ON links(file_id);
";

/// Artifacts that Labby saves by itself. `artifact_id` names one artifact of a
/// chat across its versions; `files` holds the newest version and
/// `file_versions` the ones before it, which count toward the owner's bytes but
/// are no files of their own. `agent_access` says whether agents may use a file:
/// everything that was there before stays as it was.
const MIGRATE_V4_TO_V5: &str = r"
ALTER TABLE stash_metadata RENAME TO stash_metadata_v4;
CREATE TABLE stash_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version IN(1,2,3,4,5)),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_metadata SELECT * FROM stash_metadata_v4;
DROP TABLE stash_metadata_v4;
ALTER TABLE files ADD COLUMN agent_access INTEGER NOT NULL DEFAULT 1 CHECK(agent_access IN(0,1));
CREATE TABLE artifacts(file_id TEXT PRIMARY KEY REFERENCES files(file_id) ON DELETE CASCADE,owner_principal_id TEXT NOT NULL,artifact_id TEXT NOT NULL CHECK(length(artifact_id)>0),title TEXT NOT NULL,agent TEXT NOT NULL,session TEXT NOT NULL,chat TEXT NOT NULL,digest TEXT NOT NULL,version INTEGER NOT NULL CHECK(version>=1),saved_at INTEGER NOT NULL,UNIQUE(owner_principal_id,artifact_id)) STRICT;
CREATE TABLE pending_artifacts(upload_id TEXT PRIMARY KEY REFERENCES pending_uploads(upload_id) ON DELETE CASCADE,artifact_id TEXT NOT NULL CHECK(length(artifact_id)>0),title TEXT NOT NULL,agent TEXT NOT NULL,session TEXT NOT NULL,chat TEXT NOT NULL,digest TEXT NOT NULL) STRICT;
CREATE TABLE file_versions(blob_key TEXT PRIMARY KEY,file_id TEXT NOT NULL REFERENCES files(file_id) ON DELETE CASCADE,owner_principal_id TEXT NOT NULL,version INTEGER NOT NULL CHECK(version>=1),size_bytes INTEGER NOT NULL CHECK(size_bytes>=0),content_type TEXT NOT NULL,created_at INTEGER NOT NULL,UNIQUE(file_id,version)) STRICT;
CREATE INDEX stash_versions_owner ON file_versions(owner_principal_id);
CREATE TRIGGER stash_version_usage_insert AFTER INSERT ON file_versions BEGIN UPDATE stash_usage SET committed_bytes=committed_bytes+NEW.size_bytes WHERE owner_principal_id=NEW.owner_principal_id; UPDATE stash_instance_usage SET committed_bytes=committed_bytes+NEW.size_bytes WHERE singleton=1; END;
CREATE TRIGGER stash_version_usage_delete AFTER DELETE ON file_versions BEGIN UPDATE stash_usage SET committed_bytes=committed_bytes-OLD.size_bytes WHERE owner_principal_id=OLD.owner_principal_id; UPDATE stash_instance_usage SET committed_bytes=committed_bytes-OLD.size_bytes WHERE singleton=1; END;
CREATE TRIGGER stash_file_usage_resize AFTER UPDATE OF size_bytes ON files WHEN NEW.ready=1 BEGIN UPDATE stash_usage SET committed_bytes=committed_bytes+NEW.size_bytes-OLD.size_bytes WHERE owner_principal_id=NEW.owner_principal_id; UPDATE stash_instance_usage SET committed_bytes=committed_bytes+NEW.size_bytes-OLD.size_bytes WHERE singleton=1; END;
";

/// Saving over a file, and searching inside files. An upload remembers the file
/// it replaces (`pending_uploads.replaces`). An older version keeps what the
/// file's row said while it was the newest one (`saved_by`, `file_updated_at`,
/// `file_expires_at`), so that a refused save can be undone exactly, and
/// `files.content_saved_at` is when the newest one was saved, unset for a file
/// that was saved once. `file_text` indexes the text of small documents, and
/// `file_text_state` says from which blob of which file each indexed row is; a
/// row without `text_rowid` is a file that was looked at and holds no text.
const MIGRATE_V5_TO_V6: &str = r"
ALTER TABLE stash_metadata RENAME TO stash_metadata_v5;
CREATE TABLE stash_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version IN(1,2,3,4,5,6)),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_metadata SELECT * FROM stash_metadata_v5;
DROP TABLE stash_metadata_v5;
ALTER TABLE pending_uploads ADD COLUMN replaces TEXT;
ALTER TABLE files ADD COLUMN content_saved_at INTEGER;
ALTER TABLE file_versions ADD COLUMN saved_by TEXT;
ALTER TABLE file_versions ADD COLUMN file_updated_at INTEGER;
ALTER TABLE file_versions ADD COLUMN file_expires_at INTEGER;
CREATE VIRTUAL TABLE file_text USING fts5(body,tokenize='unicode61');
CREATE TABLE file_text_state(file_id TEXT PRIMARY KEY REFERENCES files(file_id) ON DELETE CASCADE,text_rowid INTEGER UNIQUE,blob_key TEXT NOT NULL) STRICT;
CREATE TRIGGER stash_text_state_delete AFTER DELETE ON file_text_state WHEN OLD.text_rowid IS NOT NULL BEGIN DELETE FROM file_text WHERE rowid=OLD.text_rowid; END;
";

/// Links that open a file for anyone who has the address, until they are turned
/// off. The slug is kept as it is, so that the owner can copy the address again;
/// whoever can read this database can read the files next to it anyway.
/// `email_domains` is a JSON list, empty for no limit.
const MIGRATE_V6_TO_V7: &str = r"
ALTER TABLE stash_metadata RENAME TO stash_metadata_v6;
CREATE TABLE stash_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version IN(1,2,3,4,5,6,7)),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_metadata SELECT * FROM stash_metadata_v6;
DROP TABLE stash_metadata_v6;
CREATE TABLE public_links(link_id TEXT PRIMARY KEY,slug TEXT NOT NULL UNIQUE CHECK(length(slug)>0),file_id TEXT NOT NULL REFERENCES files(file_id) ON DELETE CASCADE,owner_principal_id TEXT NOT NULL CHECK(length(trim(owner_principal_id))>0),password_hash TEXT,email_domains TEXT NOT NULL DEFAULT '[]',max_uses INTEGER CHECK(max_uses>0),uses INTEGER NOT NULL DEFAULT 0 CHECK(uses>=0),show_name INTEGER NOT NULL DEFAULT 0 CHECK(show_name IN(0,1)),expires_at INTEGER,created_at INTEGER NOT NULL) STRICT;
CREATE INDEX stash_public_links_owner ON public_links(owner_principal_id,created_at); CREATE INDEX stash_public_links_file ON public_links(file_id); CREATE INDEX stash_public_links_expiry ON public_links(expires_at) WHERE expires_at IS NOT NULL;
";

#[cfg(test)]
#[path = "schema"]
mod tests {
    mod v3;
    mod v5;
    mod v6;
    mod v7;

    use super::*;

    // Literal legacy contract, including the constraint observed in deployed
    // v1 databases. Do not derive this fixture from the current schema.
    const LEGACY_V1: &str = r"
CREATE TABLE stash_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL CHECK(schema_version=1),schema_fingerprint TEXT NOT NULL,snapshot_id TEXT NOT NULL CHECK(length(snapshot_id)>0),updated_at INTEGER NOT NULL) STRICT;
INSERT INTO stash_metadata VALUES(1,1,'labby-file-stash-v1-20260905-service-3','legacy-snapshot',1234);
CREATE TABLE files(file_id TEXT PRIMARY KEY,owner_principal_id TEXT NOT NULL,size_bytes INTEGER NOT NULL,ready INTEGER NOT NULL) STRICT;
INSERT INTO files VALUES('file-one','owner-one',17,1);
CREATE TABLE pending_uploads(upload_id TEXT PRIMARY KEY,owner_principal_id TEXT NOT NULL,reserved_bytes INTEGER NOT NULL) STRICT;
INSERT INTO pending_uploads VALUES('upload-one','owner-one',23);
PRAGMA application_id=1279677233;
PRAGMA user_version=1;
";

    fn legacy() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(LEGACY_V1).unwrap();
        connection
    }

    fn legacy_v2() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        let schema = v3::schema_v3()
            .replace(",folder TEXT NOT NULL DEFAULT '',content_type TEXT NOT NULL DEFAULT 'application/octet-stream'", "")
            .replace("IN(1,2,3)", "IN(1,2)");
        connection.execute_batch(&schema).unwrap();
        connection.execute_batch("INSERT INTO stash_metadata VALUES(1,2,'labby-file-stash-v2-20260906-quota-counters','legacy-snapshot',1234);
INSERT INTO files VALUES('file-one','owner-one','notes.md','notes.md',17,'blob-one',1,1,1);
INSERT INTO pending_uploads VALUES('upload-one','owner-one','draft.md','draft.md',23,'pending',9999999999,1,1);
PRAGMA application_id=1279677233; PRAGMA user_version=2;").unwrap();
        connection
    }

    #[test]
    fn v2_migration_preserves_binary_files_reservations_and_name_claims() {
        let mut connection = legacy_v2();
        migrate(&mut connection, "legacy-snapshot").unwrap();
        for table in ["files", "pending_uploads"] {
            let metadata: (String, String) = connection
                .query_row(
                    &format!("SELECT folder,content_type FROM {table}"),
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(metadata, (String::new(), "application/octet-stream".into()));
        }
        let usage: (i64, i64) = connection
            .query_row(
                "SELECT committed_bytes,reserved_bytes FROM stash_instance_usage",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(usage, (17, 23));
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM name_claims", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        migrate(&mut connection, "legacy-snapshot").unwrap();
    }

    #[test]
    fn rejected_v2_snapshot_rolls_back_added_columns_and_version() {
        let mut connection = legacy_v2();
        assert!(matches!(
            migrate(&mut connection, "wrong"),
            Err(FileStashStoreError::BackupMismatch)
        ));
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert!(connection.prepare("SELECT folder FROM files").is_err());
        assert!(
            connection
                .prepare("SELECT content_type FROM pending_uploads")
                .is_err()
        );
        assert_eq!(
            connection
                .query_row("SELECT updated_at FROM stash_metadata", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1234
        );
        migrate(&mut connection, "legacy-snapshot").unwrap();
    }

    #[test]
    fn corrupt_v2_fingerprint_is_rejected_without_upgrading() {
        let mut connection = legacy_v2();
        connection
            .execute("UPDATE stash_metadata SET schema_fingerprint='invalid'", [])
            .unwrap();
        assert!(matches!(
            migrate(&mut connection, "legacy-snapshot"),
            Err(FileStashStoreError::Corrupt)
        ));
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert!(connection.prepare("SELECT folder FROM files").is_err());
    }

    #[test]
    fn legacy_v1_constraint_migrates_and_preserves_snapshot_and_usage() {
        let mut connection = legacy();
        migrate(&mut connection, "legacy-snapshot").unwrap();
        let metadata: (i64, String, String) = connection
            .query_row(
                "SELECT schema_version,schema_fingerprint,snapshot_id FROM stash_metadata",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            metadata,
            (
                SCHEMA_VERSION,
                SCHEMA_FINGERPRINT.into(),
                "legacy-snapshot".into()
            )
        );
        let usage: (i64, i64, i64, i64) = connection.query_row(
            "SELECT committed_bytes,reserved_bytes,live_files,pending_files FROM stash_instance_usage",
            [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        ).unwrap();
        assert_eq!(usage, (17, 23, 1, 1));
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        migrate(&mut connection, "legacy-snapshot").unwrap();
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM files", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn rejected_v1_snapshot_rolls_back_metadata_rebuild_and_new_tables() {
        let mut connection = legacy();
        assert!(matches!(
            migrate(&mut connection, "wrong-snapshot"),
            Err(FileStashStoreError::BackupMismatch)
        ));
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        let metadata: (i64, String, i64) = connection
            .query_row(
                "SELECT schema_version,snapshot_id,updated_at FROM stash_metadata",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(metadata, (1, "legacy-snapshot".into(), 1234));
        assert!(
            connection
                .execute("UPDATE stash_metadata SET schema_version=2", [])
                .is_err()
        );
        assert_eq!(connection.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('stash_metadata_v2','stash_usage','stash_instance_usage','stash_recovery')", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        migrate(&mut connection, "legacy-snapshot").unwrap();
    }
}
