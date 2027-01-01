//! A name for what nobody asked to save.

use super::super::artifacts::{name_key, numbered};
use super::{FileStashStore, FileStashStoreError, LIVE, Result};
use rusqlite::params;

impl FileStashStore {
    /// The name to save `name` by in `folder` without asking: `name`, or the
    /// first of `name (2)`, `name (3)`, … that is free or is such a copy itself.
    /// A file that others can open, that stays, or that agents may not use is
    /// never the one, as nobody decided to change it.
    pub(crate) async fn unasked_name(
        &self,
        owner: String,
        folder: String,
        name: String,
    ) -> Result<String> {
        self.with_read_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT NOT EXISTS(SELECT 1 FROM name_claims WHERE owner_principal_id=?1 AND collision_key=?2) \
                     OR EXISTS(SELECT 1 FROM files f WHERE owner_principal_id=?1 AND collision_key=?2 AND expires_at IS NOT NULL AND ({LIVE} AND agent_access=1 \
                     AND NOT EXISTS(SELECT 1 FROM artifacts a WHERE a.file_id=f.file_id) \
                     AND NOT EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.state='active') \
                     AND NOT EXISTS(SELECT 1 FROM public_links l WHERE l.file_id=f.file_id AND (l.expires_at IS NULL OR l.expires_at>unixepoch())) \
                     OR expires_at<=unixepoch()))"
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let mut number = 1_u32;
            loop {
                let name = numbered(&name, number);
                let mut key = name_key(&name);
                if !folder.is_empty() {
                    key = format!("{folder}/{key}");
                }
                let fits: bool = statement
                    .query_row(params![owner, key], |row| row.get(0))
                    .map_err(FileStashStoreError::sqlite)?;
                if fits {
                    return Ok(name);
                }
                // An owner has a bounded number of files, so one is free.
                number += 1;
            }
        })
        .await
    }
}
