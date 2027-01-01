//! Which stored files change, for whoever shows them.
//!
//! The store notes each change of a file's row or of who may read it, in the
//! transaction that makes it, so every way to change a file is covered and one
//! that is rolled back tells nobody. Nothing is kept: who was not listening
//! reads the Stash again.

use std::sync::Arc;

use rusqlite::Connection;
use tokio::sync::broadcast;

use super::Reader;

/// Changes that wait for a listener that is behind. One that falls further
/// behind is told that it missed some.
const WAITING: usize = 256;

/// Triggers of the writing connection alone; the stored schema has none of it.
/// A file's readers are noted with the change, since a delete or a revoked
/// grant takes away what says who they were.
const NOTE_CHANGES: &str = r"
PRAGMA temp_store=MEMORY;
CREATE TEMP TABLE stash_changes(file_id TEXT NOT NULL,reader TEXT NOT NULL,relisted INTEGER NOT NULL,agents INTEGER NOT NULL) STRICT;
CREATE TEMP TABLE stash_places(file_id TEXT NOT NULL,owner TEXT NOT NULL,folder TEXT NOT NULL,name TEXT NOT NULL) STRICT;
CREATE TEMP TRIGGER stash_change_added AFTER INSERT ON main.files WHEN NEW.ready=1 BEGIN
  INSERT INTO stash_changes VALUES(NEW.file_id,NEW.owner_principal_id,1,NEW.agent_access);
  INSERT INTO stash_places VALUES(NEW.file_id,NEW.owner_principal_id,NEW.folder,NEW.display_name);
END;
CREATE TEMP TRIGGER stash_change_edited AFTER UPDATE OF blob_key,display_name,folder,content_type,agent_access ON main.files
WHEN NEW.ready=1 AND (NEW.blob_key,NEW.display_name,NEW.folder,NEW.content_type,NEW.agent_access)<>(OLD.blob_key,OLD.display_name,OLD.folder,OLD.content_type,OLD.agent_access) BEGIN
  INSERT INTO stash_changes SELECT NEW.file_id,reader,(NEW.display_name,NEW.folder,NEW.content_type,NEW.agent_access)<>(OLD.display_name,OLD.folder,OLD.content_type,OLD.agent_access),MAX(NEW.agent_access,OLD.agent_access)
  FROM (SELECT NEW.owner_principal_id AS reader UNION ALL SELECT grantee_principal_id FROM grants WHERE file_id=NEW.file_id AND state='active');
  INSERT INTO stash_places VALUES(NEW.file_id,NEW.owner_principal_id,OLD.folder,OLD.display_name),(NEW.file_id,NEW.owner_principal_id,NEW.folder,NEW.display_name);
END;
CREATE TEMP TRIGGER stash_change_removed BEFORE DELETE ON main.files WHEN OLD.ready=1 BEGIN
  INSERT INTO stash_changes SELECT OLD.file_id,reader,1,OLD.agent_access
  FROM (SELECT OLD.owner_principal_id AS reader UNION ALL SELECT grantee_principal_id FROM grants WHERE file_id=OLD.file_id AND state='active');
  INSERT INTO stash_places VALUES(OLD.file_id,OLD.owner_principal_id,OLD.folder,OLD.display_name);
END;
CREATE TEMP TRIGGER stash_change_shared AFTER INSERT ON main.grants WHEN NEW.state='active' BEGIN
  INSERT INTO stash_changes SELECT file_id,NEW.grantee_principal_id,1,agent_access FROM files WHERE file_id=NEW.file_id;
END;
CREATE TEMP TRIGGER stash_change_unshared AFTER UPDATE OF state ON main.grants WHEN OLD.state='active' AND NEW.state<>'active' BEGIN
  INSERT INTO stash_changes SELECT file_id,NEW.grantee_principal_id,1,agent_access FROM files WHERE file_id=NEW.file_id;
END;
CREATE TEMP TRIGGER stash_change_titled AFTER UPDATE OF title ON main.artifacts WHEN NEW.title<>OLD.title BEGIN
  INSERT INTO stash_changes SELECT file_id,reader,1,agent_access
  FROM (SELECT file_id,agent_access,owner_principal_id AS reader FROM files WHERE file_id=NEW.file_id UNION ALL SELECT f.file_id,f.agent_access,g.grantee_principal_id FROM files f JOIN grants g ON g.file_id=f.file_id AND g.state='active' WHERE f.file_id=NEW.file_id);
  INSERT INTO stash_places SELECT file_id,owner_principal_id,folder,display_name FROM files WHERE file_id=NEW.file_id;
END;
";

/// One file that was added, changed, or removed, or came to be readable or
/// unreadable for someone.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct StashChange {
    pub(crate) file_id: String,
    /// Whether lists of files show it differently, or not at all, or newly.
    pub(crate) relisted: bool,
    /// Whether an agent can use the file, or could until this change.
    agents: bool,
    /// The principals that can read the file, or could until this change.
    readers: Vec<String>,
    /// Whose file it is, unless only who else may read it changed.
    owner: Option<String>,
    /// Where it is in its owner's folders, and where it was until this change:
    /// the folder, which is empty at the top, and the name.
    places: Vec<(String, String)>,
}

impl StashChange {
    pub(crate) fn uri(&self) -> String {
        super::store::file_uri(&self.file_id)
    }

    /// Where the file is or was in the folders of `principal`, if it is theirs.
    pub(crate) fn places_of(&self, principal: &str) -> &[(String, String)] {
        if self.owner.as_deref() == Some(principal) {
            &self.places
        } else {
            &[]
        }
    }

    /// Whether the file is someone else's that `principal` reads.
    pub(crate) fn shared_with(&self, principal: &str) -> bool {
        self.owner.as_deref() != Some(principal)
            && self.readers.iter().any(|known| known == principal)
    }

    /// Whether `principal` can read the file as `reader`, or could until this
    /// change. Nobody else may hear that the file exists.
    pub(crate) fn concerns(&self, principal: &str, reader: &Reader) -> bool {
        let seen = match reader {
            Reader::Person => true,
            Reader::Agent => self.agents,
            // IDs hold nothing that JSON escapes.
            Reader::Loadout(files) => {
                self.agents && files.contains(&format!("\"{}\"", self.file_id))
            }
        };
        seen && self.readers.iter().any(|known| known == principal)
    }
}

/// Where the store tells its changes, and listeners hear them.
#[derive(Clone)]
pub(crate) struct StashChanges(broadcast::Sender<StashTold>);

/// A change, or `None` when anything may be different from before.
pub(crate) type StashTold = Option<Arc<StashChange>>;

impl Default for StashChanges {
    fn default() -> Self {
        Self(broadcast::channel(WAITING).0)
    }
}

impl StashChanges {
    pub(crate) fn listen(&self) -> broadcast::Receiver<StashTold> {
        self.0.subscribe()
    }

    /// Have every listener read again, for one that could read nothing yet.
    pub(super) fn tell_all(&self) {
        let _unheard = self.0.send(None);
    }

    /// Tell what the last transaction of `connection` changed. A read that
    /// fails never fails the change itself, which is stored by now.
    pub(super) fn tell(&self, connection: &Connection) {
        match take(connection) {
            Ok(changes) => {
                for change in changes {
                    // No listener is no error.
                    let _unheard = self.0.send(Some(Arc::new(change)));
                }
            }
            Err(error) => {
                tracing::warn!(%error, "file stash changes could not be read; listeners were not told");
            }
        }
    }
}

/// Have `connection` note its changes, for [`StashChanges::tell`].
pub(super) fn note_changes(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(NOTE_CHANGES)
}

fn take(connection: &Connection) -> rusqlite::Result<Vec<StashChange>> {
    let mut noted = connection
        .prepare_cached("DELETE FROM stash_changes RETURNING file_id,reader,relisted,agents")?;
    let mut changes: Vec<StashChange> = Vec::new();
    let mut rows = noted.query([])?;
    while let Some(row) = rows.next()? {
        let (file_id, reader): (String, String) = (row.get(0)?, row.get(1)?);
        let (relisted, agents): (bool, bool) = (row.get(2)?, row.get(3)?);
        // One transaction can touch a file's row more than once.
        let index = changes
            .iter()
            .position(|change| change.file_id == file_id)
            .unwrap_or_else(|| {
                changes.push(StashChange {
                    file_id,
                    ..StashChange::default()
                });
                changes.len() - 1
            });
        let change = &mut changes[index];
        change.relisted |= relisted;
        change.agents |= agents;
        if !change.readers.contains(&reader) {
            change.readers.push(reader);
        }
    }
    let mut noted = connection
        .prepare_cached("DELETE FROM stash_places RETURNING file_id,owner,folder,name")?;
    let mut rows = noted.query([])?;
    while let Some(row) = rows.next()? {
        let file_id: String = row.get(0)?;
        let place = (row.get(2)?, row.get(3)?);
        if let Some(change) = changes.iter_mut().find(|change| change.file_id == file_id) {
            change.owner = Some(row.get(1)?);
            if !change.places.contains(&place) {
                change.places.push(place);
            }
        }
    }
    Ok(changes)
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
