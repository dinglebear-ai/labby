//! The text of small stored files, indexed so that a search can look inside
//! them. The index is a convenience beside the files: it is filled after the
//! fact, never charged to a quota, and a file missing from it is only not
//! found by its content yet.

use super::{
    FILE_COLUMNS, FileStashStore, FileStashStoreError, LIVE, Reader, Result, StashCursor, StashFile,
};
use rusqlite::{TransactionBehavior, params};

/// Largest file whose text is indexed; the size limit of a context document.
pub(crate) const TEXT_INDEX_MAX_BYTES: u64 = 512 * 1024;

/// A stored file whose current content the index has not looked at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TextCandidate {
    pub(crate) file_id: String,
    pub(crate) blob_key: String,
    pub(crate) size_bytes: u64,
}

impl FileStashStore {
    /// Up to `limit` files after `after` that are not indexed, or were indexed
    /// from content they no longer hold, in order of their IDs.
    pub(crate) async fn files_without_text(
        &self,
        after: String,
        limit: usize,
    ) -> Result<Vec<TextCandidate>> {
        self.with_read_connection(move |connection| {
            connection
                .prepare("SELECT f.file_id,f.blob_key,f.size_bytes FROM files f LEFT JOIN file_text_state s ON s.file_id=f.file_id WHERE f.file_id>?1 AND f.ready=1 AND (s.file_id IS NULL OR s.blob_key<>f.blob_key) ORDER BY f.file_id LIMIT ?2")
                .and_then(|mut statement| {
                    statement
                        .query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                            Ok(TextCandidate {
                                file_id: row.get(0)?,
                                blob_key: row.get(1)?,
                                size_bytes: row.get::<_, i64>(2)?.unsigned_abs(),
                            })
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Record what the file's content `blob_key` holds: its text, or `None`
    /// for content that is not text and need not be looked at again. Does
    /// nothing if the file is gone or holds other content by now.
    pub(crate) async fn set_file_text(
        &self,
        file_id: String,
        blob_key: String,
        text: Option<String>,
    ) -> Result<()> {
        self.with_connection(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(FileStashStoreError::sqlite)?;
            let current: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM files WHERE file_id=?1 AND blob_key=?2)",
                    params![file_id, blob_key],
                    |row| row.get(0),
                )
                .map_err(FileStashStoreError::sqlite)?;
            if !current {
                return Ok(());
            }
            // The trigger on this table removes the text indexed before.
            tx.execute("DELETE FROM file_text_state WHERE file_id=?1", [&file_id])
                .map_err(FileStashStoreError::sqlite)?;
            let text_rowid = match text {
                Some(text) => {
                    tx.execute("INSERT INTO file_text(body) VALUES(?1)", [&text])
                        .map_err(FileStashStoreError::sqlite)?;
                    Some(tx.last_insert_rowid())
                }
                None => None,
            };
            tx.execute(
                "INSERT INTO file_text_state(file_id,text_rowid,blob_key) VALUES(?1,?2,?3)",
                params![file_id, text_rowid, blob_key],
            )
            .map_err(FileStashStoreError::sqlite)?;
            tx.commit().map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Empty the index, as it is for files stored before it existed.
    #[cfg(test)]
    pub(crate) async fn forget_text_for_test(&self) {
        self.with_connection(|connection| {
            connection
                .execute("DELETE FROM file_text_state", [])
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
    }

    /// Files the caller may read whose indexed text matches `terms`, an FTS5
    /// expression the caller built, each with an excerpt around its first
    /// match. Ordered and paged like a listing. Text indexed from content a
    /// file no longer holds never matches.
    pub(crate) async fn search_text(
        &self,
        principal: String,
        after: Option<StashCursor>,
        limit: usize,
        folder: Option<String>,
        terms: String,
        reader: Reader,
    ) -> Result<Vec<(StashFile, String)>> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            let (after_created, after_id) = after
                .map(|cursor| (cursor.created_at, cursor.id))
                .unwrap_or((i64::MAX, String::new()));
            let mut statement = connection
                .prepare(&format!(
                    "SELECT {FILE_COLUMNS},snippet(file_text,0,'','','…',32) \
                     FROM file_text JOIN file_text_state s ON s.text_rowid=file_text.rowid \
                     JOIN files f ON f.file_id=s.file_id AND f.blob_key=s.blob_key \
                     LEFT JOIN artifacts a ON a.file_id=f.file_id \
                     WHERE file_text MATCH ?6 AND {LIVE} \
                     AND (f.owner_principal_id=?1 OR EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.grantee_principal_id=?1 AND g.state='active')) \
                     AND (f.created_at<?2 OR (f.created_at=?2 AND (?3='' OR f.file_id<?3))) \
                     AND (?5 IS NULL OR f.folder=?5) \
                     AND {visible_f} \
                     ORDER BY f.created_at DESC,f.file_id DESC LIMIT ?4",visible_f=super::visible_to("f.",7)
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(
                    params![
                        principal,
                        after_created,
                        after_id,
                        i64::try_from(limit).unwrap_or(i64::MAX),
                        folder,
                        terms,
                        reader.filter()
                    ],
                    |row| Ok((owner_refs.file(&principal, row)?, row.get(20)?)),
                )
                .map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }
}
