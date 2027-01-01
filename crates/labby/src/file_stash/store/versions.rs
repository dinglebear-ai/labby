//! Saving over a file: what it held before becomes an older version, and an
//! older version can become the newest one again.

use super::super::artifacts::MAX_VERSIONS;
use super::{FileStashStore, FileStashStoreError, LIVE, Reader, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Starts the suffix of a replacing upload's reserved name. Names and folders
/// hold no control characters, so no real name contains it.
const REPLACE_MARK: char = '\u{1}';
const UNASKED: &str = "unasked:";

/// The number of the newest version of file `f`, whose artifact is `a`.
pub(in crate::file_stash) const CURRENT_VERSION: &str =
    "COALESCE(a.version,(SELECT MAX(version)+1 FROM file_versions WHERE file_id=f.file_id),1)";
/// When the newest version of file `f`, whose artifact is `a`, was saved.
pub(in crate::file_stash) const CURRENT_SAVED_AT: &str =
    "COALESCE(a.saved_at,f.content_saved_at,f.created_at)";

/// What a replacing upload makes current.
pub(super) struct Content<'a> {
    pub(super) blob_key: &'a str,
    pub(super) size_bytes: i64,
    pub(super) content_type: &'a str,
    pub(super) saved_by: Option<&'a str>,
    pub(super) retain_seconds: Option<i64>,
}

/// The name a replacing upload reserves while the file keeps `collision_key`.
/// An `unasked` one says so, as the file may no longer be one to change when
/// the upload is complete. `expected` is the blob the file must still hold when
/// the upload is stored. It is kept in the reservation, so finishing the upload
/// after a restart checks it too.
pub(super) fn replacing_key(
    collision_key: &str,
    upload_id: &str,
    unasked: bool,
    expected: Option<&str>,
) -> String {
    let how = if unasked { UNASKED } else { "replace:" };
    let mut key = format!("{collision_key}{REPLACE_MARK}{how}{upload_id}");
    if let Some(expected) = expected {
        key.push(':');
        key.push_str(expected);
    }
    key
}

/// Whether nobody asked for the upload that reserved this name.
pub(super) fn is_unasked(reserved: &str) -> bool {
    reserved
        .split_once(REPLACE_MARK)
        .is_some_and(|(_, how)| how.starts_with(UNASKED))
}

/// The blob that the file this upload replaces must still hold, if it named one.
pub(super) fn expected_blob(reserved: &str) -> Option<&str> {
    let (_, mark) = reserved.split_once(REPLACE_MARK)?;
    mark.strip_prefix("replace:")?
        .split_once(':')
        .map(|(_, blob)| blob)
}

/// Whether the file holds exactly this blob now.
pub(super) fn holds(c: &Connection, file_id: &str, blob_key: &str) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM files WHERE file_id=?1 AND blob_key=?2)",
        params![file_id, blob_key],
        |row| row.get(0),
    )
    .map_err(FileStashStoreError::sqlite)
}

/// The name an upload is for, whatever name it reserved.
pub(super) fn real_key(reserved: &str) -> &str {
    reserved
        .split_once(REPLACE_MARK)
        .map_or(reserved, |(real, _)| real)
}

/// The owner's stored file with exactly this name in its folder, if `reader`
/// may save over it. An agent's artifact gets its versions from its agent and
/// from its owner, so its name is taken for every other agent.
pub(super) fn replaceable_file(
    c: &Connection,
    owner: &str,
    collision_key: &str,
    reader: Reader,
) -> Result<Option<String>> {
    c.query_row(
        &format!(
            "SELECT file_id FROM files WHERE owner_principal_id=?1 AND collision_key=?2 AND {LIVE} AND {visible} AND (?3 IS NULL OR NOT EXISTS(SELECT 1 FROM artifacts WHERE artifacts.file_id=files.file_id))",
            visible = super::visible_to("", 3)
        ),
        params![owner, collision_key, reader.filter()],
        |row| row.get(0),
    )
    .optional()
    .map_err(FileStashStoreError::sqlite)
}

/// Keep what the file holds now as its newest older version.
pub(in crate::file_stash) fn keep_current(c: &Connection, file_id: &str) -> Result<()> {
    c.execute(
        &format!(
            "INSERT INTO file_versions(blob_key,file_id,owner_principal_id,version,size_bytes,content_type,created_at,saved_by,file_updated_at,file_expires_at) \
             SELECT f.blob_key,f.file_id,f.owner_principal_id,{CURRENT_VERSION},f.size_bytes,f.content_type,{CURRENT_SAVED_AT},f.saved_by,f.updated_at,f.expires_at FROM files f LEFT JOIN artifacts a ON a.file_id=f.file_id WHERE f.file_id=?1"
        ),
        [file_id],
    )
    .map(|_| ())
    .map_err(FileStashStoreError::sqlite)
}

/// Count what the file holds now as the next version of its artifact, if it is
/// one. The digest is marked with the version it belongs to. No agent's content
/// has a marked one, so what the agent shows next is always a new version.
fn next_artifact_version(c: &Connection, file_id: &str) -> Result<()> {
    c.execute(
        "UPDATE artifacts SET version=version+1,digest=CASE substr(digest,1,1) WHEN char(1) THEN digest ELSE char(1)||version||':'||digest END,saved_at=unixepoch() WHERE file_id=?1",
        [file_id],
    )
    .map(|_| ())
    .map_err(FileStashStoreError::sqlite)
}

/// Drop the oldest versions beyond the limit and return their blobs.
pub(in crate::file_stash) fn prune(c: &Connection, file_id: &str) -> Result<Vec<String>> {
    c.prepare(
        "DELETE FROM file_versions WHERE file_id=?1 AND version<=(SELECT version FROM file_versions WHERE file_id=?1 ORDER BY version DESC LIMIT 1 OFFSET ?2) RETURNING blob_key",
    )
    .and_then(|mut statement| {
        statement
            // The newest version is the file itself.
            .query_map(params![file_id, MAX_VERSIONS - 1], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
    })
    .map_err(FileStashStoreError::sqlite)
}

/// Make `content` what the owner's file holds, if the file is still stored
/// under `collision_key`. Returns the blobs of the versions this pushed out, or
/// `None` when the file is gone, renamed, or moved.
pub(super) fn replace_content(
    c: &Connection,
    owner: &str,
    file_id: &str,
    collision_key: &str,
    content: &Content<'_>,
) -> Result<Option<Vec<String>>> {
    // Whether an agent may save over it was asked when it reserved the save.
    if replaceable_file(c, owner, collision_key, Reader::Person)?.as_deref() != Some(file_id) {
        return Ok(None);
    }
    keep_current(c, file_id)?;
    // An artifact never expires by itself.
    c.execute(
        "UPDATE files SET blob_key=?2,size_bytes=?3,content_type=?4,saved_by=?5,updated_at=unixepoch(),content_saved_at=unixepoch(),expires_at=CASE WHEN EXISTS(SELECT 1 FROM artifacts WHERE file_id=?1) THEN NULL ELSE unixepoch()+?6 END WHERE file_id=?1",
        params![
            file_id,
            content.blob_key,
            content.size_bytes,
            content.content_type,
            content.saved_by,
            content.retain_seconds
        ],
    )
    .map_err(FileStashStoreError::sqlite)?;
    next_artifact_version(c, file_id)?;
    prune(c, file_id).map(Some)
}

/// Make an older version the newest one again. Nothing is lost: what was the
/// newest becomes an older version.
pub(super) fn restore(c: &Connection, owner: &str, file_id: &str, version: i64) -> Result<()> {
    let found: Option<(String, i64, String, Option<String>, Option<i64>)> = c
        .query_row(
            &format!(
                "SELECT v.blob_key,v.size_bytes,v.content_type,v.saved_by,v.file_expires_at FROM file_versions v WHERE v.version=?3 AND v.file_id=?2 AND EXISTS(SELECT 1 FROM files WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE})"
            ),
            params![owner, file_id, version],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(FileStashStoreError::sqlite)?;
    let Some((blob_key, size_bytes, content_type, saved_by, expires_at)) = found else {
        return Err(FileStashStoreError::NotFound);
    };
    keep_current(c, file_id)?;
    // The file's expiry takes every version with it, so the one that lasts
    // longer wins; MAX is NULL, which is never, when either of them is.
    c.execute(
        "UPDATE files SET blob_key=?2,size_bytes=?3,content_type=?4,saved_by=?5,updated_at=unixepoch(),content_saved_at=unixepoch(),expires_at=MAX(expires_at,?6) WHERE file_id=?1",
        params![
            file_id,
            blob_key,
            size_bytes,
            content_type,
            saved_by,
            expires_at
        ],
    )
    .map_err(FileStashStoreError::sqlite)?;
    next_artifact_version(c, file_id)?;
    c.execute("DELETE FROM file_versions WHERE blob_key=?1", [blob_key])
        .map(|_| ())
        .map_err(FileStashStoreError::sqlite)
}

impl FileStashStore {
    /// Take back one save that was refused after it was stored, and return the
    /// blobs to remove. `blob_key` names the refused content. A file that only
    /// ever held it is deleted; one that it replaced holds its newest older
    /// version again, with that version's dates. If another save has replaced
    /// the refused content meanwhile, only the older version that it became
    /// goes.
    pub(crate) async fn undo_save(
        &self,
        owner: String,
        file_id: String,
        blob_key: String,
    ) -> Result<Vec<String>> {
        self.with_settling_connection(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(FileStashStoreError::sqlite)?;
            let run = |sql: &str, values: &[&dyn rusqlite::ToSql]| {
                tx.execute(sql, values).map_err(FileStashStoreError::sqlite)
            };
            // Refused content that is an older version by now.
            let mut undone = run(
                "DELETE FROM file_versions WHERE file_id=?1 AND owner_principal_id=?2 AND blob_key=?3",
                &[&file_id, &owner, &blob_key],
            )?;
            if undone == 0 {
                undone = run(
                    "UPDATE files SET (blob_key,size_bytes,content_type,saved_by,content_saved_at,updated_at,expires_at)=(SELECT blob_key,size_bytes,content_type,saved_by,created_at,COALESCE(file_updated_at,created_at),file_expires_at FROM file_versions WHERE file_id=?1 ORDER BY version DESC LIMIT 1) WHERE file_id=?1 AND owner_principal_id=?2 AND blob_key=?3 AND EXISTS(SELECT 1 FROM file_versions WHERE file_id=?1)",
                    &[&file_id, &owner, &blob_key],
                )?;
                if undone > 0 {
                    // An artifact counts its versions itself: it is at the one it holds again.
                    run(
                        "UPDATE artifacts SET (version,saved_at)=(SELECT version,created_at FROM file_versions WHERE file_id=?1 ORDER BY version DESC LIMIT 1) WHERE file_id=?1",
                        &[&file_id],
                    )?;
                    // Its digest counts again if it belongs to that version.
                    run(
                        "UPDATE artifacts SET digest=substr(digest,length(version)+3) WHERE file_id=?1 AND substr(digest,1,length(version)+2)=char(1)||version||':'",
                        &[&file_id],
                    )?;
                    run(
                        "DELETE FROM file_versions WHERE file_id=?1 AND blob_key=(SELECT blob_key FROM files WHERE file_id=?1)",
                        &[&file_id],
                    )?;
                }
            }
            if undone == 0 {
                undone = run(
                    "DELETE FROM files WHERE file_id=?1 AND owner_principal_id=?2 AND blob_key=?3",
                    &[&file_id, &owner, &blob_key],
                )?;
            }
            tx.commit().map_err(FileStashStoreError::sqlite)?;
            // Nothing to undo: the file was deleted, its content with it.
            Ok(if undone == 0 { Vec::new() } else { vec![blob_key] })
        })
        .await
    }
}
