//! Artifacts of agents: one Stash item each, with its versions.
//!
//! An artifact is known by an ID that stays the same when its agent makes a new
//! version, so the version replaces what the item holds and the one before it is
//! kept beside it. The item keeps its file ID, name, folder, grants, and whether
//! agents may use it.

use rusqlite::{Connection, OptionalExtension as _, params};
use unicode_casefold::UnicodeCaseFold as _;
use unicode_normalization::UnicodeNormalization as _;

use super::store::{
    Committed, FileStashStore, FileStashStoreError, LIVE, Result, map_constraint, unix_now,
};

/// The folder a new artifact goes to. Its owner can move it.
pub(crate) const FOLDER: &str = "artifacts";
/// Most versions an item has, the newest one included. The oldest goes first.
pub(crate) const MAX_VERSIONS: i64 = 10;
const MAX_NAME_BYTES: usize = 255;

/// What is known of an artifact when it is saved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NewArtifact {
    pub(crate) artifact_id: String,
    pub(crate) title: String,
    pub(crate) agent: String,
    /// `ahp-session:` URI of the session that has the chat.
    pub(crate) session: String,
    /// `ahp-chat:` URI of the chat it was made in.
    pub(crate) chat: String,
    /// SHA-256 of its content.
    pub(crate) digest: String,
}

/// The artifact that an item holds.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub(crate) struct StashArtifact {
    pub(crate) artifact_id: String,
    pub(crate) title: String,
    pub(crate) agent: String,
    pub(crate) session: String,
    pub(crate) chat: String,
    /// The newest version, from 1.
    pub(crate) version: i64,
    /// When that was saved.
    pub(crate) saved_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StashVersion {
    pub(crate) version: i64,
    pub(crate) size_bytes: u64,
    pub(crate) content_type: String,
    pub(crate) created_at: i64,
    pub(crate) blob_key: String,
}

/// A finished upload.
pub(super) struct Upload<'a> {
    pub(super) blob_key: &'a str,
    pub(super) owner: &'a str,
    pub(super) name: &'a str,
    pub(super) size: i64,
    pub(super) folder: &'a str,
    pub(super) content_type: &'a str,
}

/// What two names that count as the same share.
pub(crate) fn name_key(value: &str) -> String {
    value.nfc().case_fold().collect::<String>().nfc().collect()
}

/// The name that an artifact's upload holds until it is committed. No file can
/// have it, so a new version does not collide with the item it belongs to.
pub(super) fn pending_name_key(id: &str) -> String {
    format!("\u{1}artifact/{id}")
}

impl StashArtifact {
    /// Reads the artifact columns that start at `first`.
    pub(super) fn from_row(
        row: &rusqlite::Row<'_>,
        first: usize,
    ) -> rusqlite::Result<Option<Self>> {
        let Some(artifact_id) = row.get(first)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            artifact_id,
            title: row.get(first + 1)?,
            agent: row.get(first + 2)?,
            session: row.get(first + 3)?,
            chat: row.get(first + 4)?,
            version: row.get(first + 5)?,
            saved_at: row.get(first + 6)?,
        }))
    }
}

impl NewArtifact {
    pub(super) fn of_upload(c: &Connection, upload_id: &str) -> Result<Option<Self>> {
        c.query_row(
            "SELECT artifact_id,title,agent,session,chat,digest FROM pending_artifacts WHERE upload_id=?1",
            [upload_id],
            |row| {
                Ok(Self {
                    artifact_id: row.get(0)?,
                    title: row.get(1)?,
                    agent: row.get(2)?,
                    session: row.get(3)?,
                    chat: row.get(4)?,
                    digest: row.get(5)?,
                })
            },
        )
        .optional()
        .map_err(FileStashStoreError::sqlite)
    }
}

/// Make an upload the newest version of its artifact's item, or a new item that
/// is off for agents.
pub(super) fn commit(c: &Connection, upload: Upload<'_>, new: &NewArtifact) -> Result<Committed> {
    let now = unix_now();
    let known: Option<(String, i64)> = c
        .query_row(
            "SELECT file_id,version FROM artifacts WHERE owner_principal_id=?1 AND artifact_id=?2",
            params![upload.owner, new.artifact_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(FileStashStoreError::sqlite)?;
    let Some((file_id, version)) = known else {
        let (name, key) = free_name(c, &upload)?;
        c.execute(
            "INSERT INTO files(file_id,owner_principal_id,display_name,collision_key,size_bytes,blob_key,ready,created_at,updated_at,folder,content_type,saved_by,agent_access) VALUES(?1,?2,?3,?4,?5,?1,1,?6,?6,?7,?8,?9,0)",
            params![upload.blob_key, upload.owner, name, key, upload.size, now, upload.folder, upload.content_type, new.agent],
        )
        .map_err(map_constraint)?;
        c.execute(
            "INSERT INTO artifacts(file_id,owner_principal_id,artifact_id,title,agent,session,chat,digest,version,saved_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1,?9)",
            params![upload.blob_key, upload.owner, new.artifact_id, new.title, new.agent, new.session, new.chat, new.digest, now],
        )
        .map_err(map_constraint)?;
        return Ok(Committed {
            file_id: upload.blob_key.to_owned(),
            pruned: Vec::new(),
        });
    };
    c.execute(
        "INSERT INTO file_versions(blob_key,file_id,owner_principal_id,version,size_bytes,content_type,created_at) SELECT f.blob_key,f.file_id,f.owner_principal_id,a.version,f.size_bytes,f.content_type,a.saved_at FROM files f JOIN artifacts a ON a.file_id=f.file_id WHERE f.file_id=?1",
        [&file_id],
    )
    .map_err(FileStashStoreError::sqlite)?;
    c.execute(
        "UPDATE files SET blob_key=?2,size_bytes=?3,content_type=?4,updated_at=?5,saved_by=?6 WHERE file_id=?1",
        params![
            file_id,
            upload.blob_key,
            upload.size,
            upload.content_type,
            now,
            new.agent
        ],
    )
    .map_err(FileStashStoreError::sqlite)?;
    let version = version + 1;
    c.execute(
        "UPDATE artifacts SET title=?2,agent=?3,session=?4,chat=?5,digest=?6,version=?7,saved_at=?8 WHERE file_id=?1",
        params![file_id, new.title, new.agent, new.session, new.chat, new.digest, version, now],
    )
    .map_err(FileStashStoreError::sqlite)?;
    let pruned = {
        let mut statement = c
            .prepare(
                "DELETE FROM file_versions WHERE file_id=?1 AND version<=?2 RETURNING blob_key",
            )
            .map_err(FileStashStoreError::sqlite)?;
        let rows = statement
            .query_map(params![file_id, version - MAX_VERSIONS], |row| row.get(0))
            .map_err(FileStashStoreError::sqlite)?;
        rows.collect::<std::result::Result<Vec<String>, _>>()
            .map_err(FileStashStoreError::sqlite)?
    };
    Ok(Committed { file_id, pruned })
}

/// A name that is free in the folder, and its key: two chats can both make a
/// `report.html`.
fn free_name(c: &Connection, upload: &Upload<'_>) -> Result<(String, String)> {
    let mut number = 1_u32;
    loop {
        let name = numbered(upload.name, number);
        let mut key = name_key(&name);
        if !upload.folder.is_empty() {
            key = format!("{}/{key}", upload.folder);
        }
        let taken: bool = c
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM name_claims WHERE owner_principal_id=?1 AND collision_key=?2)",
                params![upload.owner, key],
                |row| row.get(0),
            )
            .map_err(FileStashStoreError::sqlite)?;
        if !taken {
            return Ok((name, key));
        }
        // An owner has a bounded number of files, so one is free.
        number += 1;
    }
}

fn numbered(name: &str, number: u32) -> String {
    if number == 1 {
        return name.to_owned();
    }
    let (stem, ending) = match name.find('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    let suffix = format!(" ({number})");
    // An ending that leaves no room is no ending.
    let (stem, ending) = if suffix.len() + ending.len() < MAX_NAME_BYTES {
        (stem, ending)
    } else {
        (name, "")
    };
    let room = MAX_NAME_BYTES - suffix.len() - ending.len();
    let stem = &stem[..stem.floor_char_boundary(room)];
    format!("{stem}{suffix}{ending}")
}

/// The blobs of the versions before the newest one.
pub(super) fn version_blobs(c: &Connection, file_id: &str) -> Result<Vec<String>> {
    let mut statement = c
        .prepare("SELECT blob_key FROM file_versions WHERE file_id=?1")
        .map_err(FileStashStoreError::sqlite)?;
    let rows = statement
        .query_map([file_id], |row| row.get(0))
        .map_err(FileStashStoreError::sqlite)?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(FileStashStoreError::sqlite)
}

impl FileStashStore {
    /// Say what a reserved upload is, before its bytes are written.
    pub(super) async fn set_upload_artifact(
        &self,
        upload_id: String,
        content_type: String,
        new: NewArtifact,
    ) -> Result<()> {
        self.with_settling_connection(move |connection| {
            let tx = connection.transaction().map_err(FileStashStoreError::sqlite)?;
            let changed = tx
                .execute(
                    "UPDATE pending_uploads SET folder=?2,content_type=?3 WHERE upload_id=?1 AND state='pending'",
                    params![upload_id, FOLDER, content_type],
                )
                .map_err(FileStashStoreError::sqlite)?;
            if changed != 1 {
                return Err(FileStashStoreError::Integrity);
            }
            tx.execute(
                "INSERT INTO pending_artifacts(upload_id,artifact_id,title,agent,session,chat,digest) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![upload_id, new.artifact_id, new.title, new.agent, new.session, new.chat, new.digest],
            )
            .map_err(FileStashStoreError::sqlite)?;
            tx.commit().map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Whether the newest version of this artifact already has this content.
    pub(crate) async fn has_artifact(&self, owner: String, new: NewArtifact) -> Result<bool> {
        self.with_read_connection(move |connection| {
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM artifacts WHERE owner_principal_id=?1 AND artifact_id=?2 AND digest=?3)",
                    params![owner, new.artifact_id, new.digest],
                    |row| row.get(0),
                )
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Let the title follow, where the content is the same and no version is
    /// made for it.
    pub(crate) async fn retitle_artifact(&self, owner: String, new: NewArtifact) -> Result<()> {
        self.with_connection(move |connection| {
            connection
                .execute(
                    "UPDATE artifacts SET title=?4 WHERE owner_principal_id=?1 AND artifact_id=?2 AND digest=?3",
                    params![owner, new.artifact_id, new.digest, new.title],
                )
                .map(|_| ())
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// The versions of the owner's item, newest first. A file that is no
    /// artifact has one.
    pub(crate) async fn versions(
        &self,
        owner: String,
        file_id: String,
        reader: super::Reader,
    ) -> Result<Vec<StashVersion>> {
        self.with_read_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT COALESCE(a.version,1),f.size_bytes,f.content_type,COALESCE(a.saved_at,f.created_at),f.blob_key FROM files f LEFT JOIN artifacts a ON a.file_id=f.file_id WHERE f.file_id=?2 AND f.owner_principal_id=?1 AND {LIVE} AND (?3=0 OR f.agent_access=1) \
                     UNION ALL SELECT v.version,v.size_bytes,v.content_type,v.created_at,v.blob_key FROM file_versions v JOIN files f ON f.file_id=v.file_id WHERE v.file_id=?2 AND f.owner_principal_id=?1 AND {LIVE} AND (?3=0 OR f.agent_access=1) ORDER BY 1 DESC",
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(
                    params![owner, file_id, reader == super::Reader::Agent],
                    |row| {
                        Ok(StashVersion {
                            version: row.get(0)?,
                            size_bytes: row.get::<_, i64>(1)? as u64,
                            content_type: row.get(2)?,
                            created_at: row.get(3)?,
                            blob_key: row.get(4)?,
                        })
                    },
                )
                .map_err(FileStashStoreError::sqlite)?;
            let versions = rows
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(FileStashStoreError::sqlite)?;
            if versions.is_empty() {
                return Err(FileStashStoreError::NotFound);
            }
            Ok(versions)
        })
        .await
    }

    /// The file that has this blob, as any of its versions.
    pub(super) async fn file_of_blob(&self, blob_key: String) -> Result<Option<String>> {
        self.with_read_connection(move |connection| {
            connection
                .query_row(
                    "SELECT file_id FROM files WHERE blob_key=?1 UNION ALL SELECT file_id FROM file_versions WHERE blob_key=?1",
                    [&blob_key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
