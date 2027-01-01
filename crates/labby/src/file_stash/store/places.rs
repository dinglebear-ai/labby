//! A name for what nobody asked to save.

use super::super::artifacts::{name_key, numbered};
use super::{FileStashStoreError, LIVE, Result};
use rusqlite::{Connection, params};

/// The name and collision key to save `name` by without asking, beside
/// `collision_key`: `name`, or the first of `name (2)`, `name (3)`, … that is
/// free or is such a copy itself. A file that others can open, that stays, or
/// that agents may not use is never the one, as nobody decided to change it.
pub(super) fn unasked_name(
    c: &Connection,
    owner: &str,
    collision_key: &str,
    name: &str,
) -> Result<(String, String)> {
    let mut statement = c
        .prepare(&format!(
            "SELECT NOT EXISTS(SELECT 1 FROM name_claims WHERE owner_principal_id=?1 AND collision_key=?2) \
             OR EXISTS(SELECT 1 FROM files f WHERE owner_principal_id=?1 AND collision_key=?2 AND expires_at IS NOT NULL AND ({LIVE} AND agent_access=1 \
             AND NOT EXISTS(SELECT 1 FROM artifacts a WHERE a.file_id=f.file_id) \
             AND NOT EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.state='active') \
             AND NOT EXISTS(SELECT 1 FROM public_links l WHERE l.file_id=f.file_id AND (l.expires_at IS NULL OR l.expires_at>unixepoch())) \
             OR expires_at<=unixepoch()))"
        ))
        .map_err(FileStashStoreError::sqlite)?;
    // No name has a slash in it.
    let folder = collision_key.rsplit_once('/').map(|(folder, _)| folder);
    let mut number = 1_u32;
    loop {
        let name = numbered(name, number);
        let mut key = name_key(&name);
        if let Some(folder) = folder {
            key = format!("{folder}/{key}");
        }
        let fits: bool = statement
            .query_row(params![owner, key], |row| row.get(0))
            .map_err(FileStashStoreError::sqlite)?;
        if fits {
            return Ok((name, key));
        }
        // An owner has a bounded number of files, so one is free.
        number += 1;
    }
}
