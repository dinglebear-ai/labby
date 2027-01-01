//! What one person's memory holds, in a database of its own.
//!
//! Each owner has their own file, named after a hash of their id. A reader can
//! only open the file of the owner it was given, so one person's facts cannot
//! turn up in another's search, nor change how theirs are ranked.
//!
//! The functions here block. [`super::Memory`] runs them away from the
//! server's threads.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use super::secrets::holds_secret;
use super::{MAX_FACTS, MAX_TEXT, MemoryError, PAGE};

/// How many facts the words bring into a search, and how many the meaning.
const CANDIDATES: usize = 20;
const SCHEMA_VERSION: i64 = 1;
/// How long a write waits for another program that has the file.
const WAIT: Duration = Duration::from_secs(5);

/// One thing to remember.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Fact {
    /// Never used again, also after the fact is forgotten.
    #[serde(serialize_with = "as_text")]
    pub(crate) id: i64,
    pub(crate) text: String,
    /// When it was saved or last edited.
    pub(crate) at: String,
}

/// Ids go out as text, so that no client rounds them.
fn as_text<S: serde::Serializer>(id: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(id)
}

/// Facts from the newest to the oldest.
#[derive(Debug, Serialize)]
pub(crate) struct Page {
    pub(crate) facts: Vec<Fact>,
    /// Pass it as `before` to get the next page.
    pub(crate) next_before: Option<String>,
}

pub(crate) struct Store {
    connection: Connection,
}

fn fact(row: &rusqlite::Row<'_>) -> rusqlite::Result<Fact> {
    Ok(Fact {
        id: row.get(0)?,
        text: row.get(1)?,
        at: row.get(2)?,
    })
}

/// Fail when memory was turned off since the caller looked, perhaps in another
/// program.
fn still_on(connection: &Connection) -> Result<(), MemoryError> {
    if is_on(connection)? {
        Ok(())
    } else {
        Err(MemoryError::Off)
    }
}

fn is_on(connection: &Connection) -> Result<bool, MemoryError> {
    Ok(connection
        .query_row("SELECT is_on FROM settings", [], |row| row.get(0))
        .optional()?
        .unwrap_or(true))
}

fn now() -> String {
    written(jiff::Timestamp::now())
}

pub(crate) fn written(at: jiff::Timestamp) -> String {
    format!("{at:.3}")
}

/// A fact as it is kept, or why it is not.
pub(crate) fn checked(text: &str) -> Result<&str, MemoryError> {
    let text = text.trim();
    if text.is_empty() || text.chars().nth(MAX_TEXT).is_some() {
        return Err(MemoryError::Length);
    }
    if holds_secret(text) {
        return Err(MemoryError::Secret);
    }
    Ok(text)
}

impl Store {
    pub(crate) fn path(root: &Path, owner: &str) -> PathBuf {
        let name = hex::encode(&Sha256::digest(owner.as_bytes())[..16]);
        root.join("memory").join(format!("{name}.db"))
    }

    /// Open what `owner` has, or nothing when they never saved anything.
    pub(crate) fn open(root: &Path, owner: &str) -> Result<Option<Self>, MemoryError> {
        let path = Self::path(root, owner);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => Self::connect(&path).map(Some),
            Ok(_) => Err(MemoryError::Store(
                "its file is not a plain file".to_owned(),
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(MemoryError::Store(error.kind().to_string())),
        }
    }

    pub(crate) fn open_or_create(root: &Path, owner: &str) -> Result<Self, MemoryError> {
        if let Some(store) = Self::open(root, owner)? {
            return Ok(store);
        }
        let path = Self::path(root, owner);
        let failed = |error: std::io::Error| MemoryError::Store(error.kind().to_string());
        if let Some(folder) = path.parent() {
            crate::installation::secure_file::create_private_dir(folder).map_err(failed)?;
        }
        match crate::installation::secure_file::publish_new(&path, &[]) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(failed(error)),
        }
        Self::connect(&path)
    }

    fn connect(path: &Path) -> Result<Self, MemoryError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut connection = Connection::open_with_flags(path, flags)?;
        connection.busy_timeout(WAIT)?;
        // What a person has Labby forget is overwritten in the file.
        connection.execute_batch("PRAGMA secure_delete = ON")?;
        let version = |connection: &Connection| {
            connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        };
        if version(&connection)? == 0 {
            let change = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Another program may have made them while this one waited.
            if version(&change)? == 0 {
                change.execute_batch(
                    "CREATE TABLE facts (
                         id INTEGER PRIMARY KEY AUTOINCREMENT,
                         text TEXT NOT NULL UNIQUE,
                         at TEXT NOT NULL
                     );
                     CREATE VIRTUAL TABLE words USING fts5(text, tokenize='porter');
                     INSERT INTO words(words, rank) VALUES ('secure-delete', 1);
                     CREATE TABLE vectors (
                         id INTEGER PRIMARY KEY,
                         maker TEXT NOT NULL,
                         vector BLOB NOT NULL
                     );
                     CREATE TABLE settings (
                         one INTEGER PRIMARY KEY CHECK (one = 1),
                         is_on INTEGER NOT NULL
                     );
                     PRAGMA user_version = 1;",
                )?;
            }
            change.commit()?;
        }
        if version(&connection)? != SCHEMA_VERSION {
            return Err(MemoryError::Store("a newer Labby made its file".to_owned()));
        }
        Ok(Self { connection })
    }

    /// Memory is on until its owner turns it off.
    pub(crate) fn is_on(&self) -> Result<bool, MemoryError> {
        is_on(&self.connection)
    }

    pub(crate) fn turn(&self, on: bool) -> Result<(), MemoryError> {
        self.connection.execute(
            "INSERT INTO settings (one, is_on) VALUES (1, ?1)
             ON CONFLICT (one) DO UPDATE SET is_on = excluded.is_on",
            [on],
        )?;
        Ok(())
    }

    pub(crate) fn count(&self) -> Result<u32, MemoryError> {
        Ok(self
            .connection
            .query_row("SELECT count(*) FROM facts", [], |row| row.get(0))?)
    }

    /// Keep each text once, in order. Nothing is kept when this fails.
    /// Says for each whether it is new, or why it is not kept.
    pub(crate) fn save(
        &mut self,
        facts: &[(&str, Option<String>)],
    ) -> Result<Vec<Result<(Fact, bool), MemoryError>>, MemoryError> {
        let change = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        still_on(&change)?;
        let mut count: u32 =
            change.query_row("SELECT count(*) FROM facts", [], |row| row.get(0))?;
        let mut kept = Vec::with_capacity(facts.len());
        for (text, at) in facts {
            let text = match checked(text) {
                Ok(text) => text,
                Err(error) => {
                    kept.push(Err(error));
                    continue;
                }
            };
            let known = change
                .query_row(
                    "SELECT id, text, at FROM facts WHERE text = ?1",
                    [text],
                    fact,
                )
                .optional()?;
            if let Some(known) = known {
                kept.push(Ok((known, false)));
                continue;
            }
            if count >= MAX_FACTS {
                kept.push(Err(MemoryError::Full));
                continue;
            }
            let at = at.clone().unwrap_or_else(now);
            change.execute("INSERT INTO facts (text, at) VALUES (?1, ?2)", [text, &at])?;
            let id = change.last_insert_rowid();
            change.execute(
                "INSERT INTO words (rowid, text) VALUES (?1, ?2)",
                params![id, text],
            )?;
            count += 1;
            kept.push(Ok((
                Fact {
                    id,
                    text: text.to_owned(),
                    at,
                },
                true,
            )));
        }
        change.commit()?;
        Ok(kept)
    }

    pub(crate) fn list(&self, before: Option<i64>) -> Result<Page, MemoryError> {
        let mut facts = self
            .connection
            .prepare(&format!(
                "SELECT id, text, at FROM facts WHERE id < ?1 ORDER BY id DESC LIMIT {PAGE} + 1"
            ))?
            .query_map([before.unwrap_or(i64::MAX)], fact)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = facts.len() > PAGE;
        facts.truncate(PAGE);
        Ok(Page {
            next_before: facts
                .last()
                .filter(|_| more)
                .map(|oldest| oldest.id.to_string()),
            facts,
        })
    }

    /// Change a fact that still reads `previous`. It keeps its id.
    pub(crate) fn edit(
        &mut self,
        id: i64,
        previous: &str,
        text: &str,
    ) -> Result<Fact, MemoryError> {
        let text = checked(text)?;
        let change = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        still_on(&change)?;
        let Some(current) = change
            .query_row("SELECT id, text, at FROM facts WHERE id = ?1", [id], fact)
            .optional()?
        else {
            return Err(MemoryError::Gone);
        };
        if current.text != previous {
            return Err(MemoryError::Changed);
        }
        if current.text == text {
            return Ok(current);
        }
        let twin: Option<i64> = change
            .query_row("SELECT id FROM facts WHERE text = ?1", [text], |row| {
                row.get(0)
            })
            .optional()?;
        if twin.is_some() {
            return Err(MemoryError::Duplicate);
        }
        let at = now();
        change.execute(
            "UPDATE facts SET text = ?2, at = ?3 WHERE id = ?1",
            params![id, text, at],
        )?;
        change.execute(
            "UPDATE words SET text = ?2 WHERE rowid = ?1",
            params![id, text],
        )?;
        change.execute("DELETE FROM vectors WHERE id = ?1", [id])?;
        change.commit()?;
        Ok(Fact {
            id,
            text: text.to_owned(),
            at,
        })
    }

    /// Forget a fact that still reads `previous`. Says whether it was there.
    pub(crate) fn forget(&mut self, id: i64, previous: &str) -> Result<bool, MemoryError> {
        let change = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<String> = change
            .query_row("SELECT text FROM facts WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(current) = current else {
            return Ok(false);
        };
        if current != previous {
            return Err(MemoryError::Changed);
        }
        change.execute("DELETE FROM vectors WHERE id = ?1", [id])?;
        change.execute("DELETE FROM words WHERE rowid = ?1", [id])?;
        change.execute("DELETE FROM facts WHERE id = ?1", [id])?;
        change.commit()?;
        Ok(true)
    }

    pub(crate) fn fact(&self, id: i64) -> Result<Option<Fact>, MemoryError> {
        Ok(self
            .connection
            .query_row("SELECT id, text, at FROM facts WHERE id = ?1", [id], fact)
            .optional()?)
    }

    pub(crate) fn all(&self) -> Result<Vec<Fact>, MemoryError> {
        let facts = self
            .connection
            .prepare("SELECT id, text, at FROM facts ORDER BY id")?
            .query_map([], fact)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(facts)
    }

    /// Facts that share a word with `words`, the best first.
    pub(crate) fn with_words(&self, words: &[String]) -> Result<Vec<i64>, MemoryError> {
        let any: Vec<String> = words.iter().map(|word| format!("\"{word}\"")).collect();
        let ids = self
            .connection
            .prepare(&format!(
                "SELECT rowid FROM words WHERE words MATCH ?1 ORDER BY rank LIMIT {CANDIDATES}"
            ))?
            .query_map([any.join(" OR ")], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// How many different parts of fact `id` the words hit, counted up to
    /// `enough`. "Widget" and "widgets" hit the same part, and count once.
    pub(crate) fn hits(
        &self,
        id: i64,
        words: &[String],
        enough: usize,
    ) -> Result<usize, MemoryError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT highlight(words, 0, char(2), char(3)) FROM words WHERE rowid = ?1 AND words MATCH ?2",
        )?;
        let mut hits = std::collections::HashSet::new();
        for word in words {
            if hits.len() >= enough {
                break;
            }
            let hit: Option<String> = statement
                .query_row(params![id, format!("\"{word}\"")], |row| row.get(0))
                .optional()?;
            hits.extend(hit);
        }
        Ok(hits.len())
    }

    /// Facts whose vector is at least `floor` near `vector`, the nearest first.
    pub(crate) fn near(
        &self,
        maker: &str,
        vector: &[f32],
        floor: f32,
    ) -> Result<Vec<(i64, f32)>, MemoryError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, vector FROM vectors WHERE maker = ?1")?;
        let mut rows = statement.query([maker])?;
        let mut near = Vec::new();
        while let Some(row) = rows.next()? {
            let (parts, rest) = row
                .get_ref(1)?
                .as_blob()
                .unwrap_or_default()
                .as_chunks::<4>();
            if parts.len() != vector.len() || !rest.is_empty() {
                continue;
            }
            let cosine: f32 = parts
                .iter()
                .zip(vector)
                .map(|(part, other)| f32::from_le_bytes(*part) * other)
                .sum();
            if cosine >= floor {
                near.push((row.get(0)?, cosine));
            }
        }
        near.sort_by(|a: &(i64, f32), b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        near.truncate(CANDIDATES);
        Ok(near)
    }

    /// The next facts after id `after` that `maker` has made no vector for.
    pub(crate) fn without_vector(&self, maker: &str, after: i64) -> Result<Vec<Fact>, MemoryError> {
        let facts = self
            .connection
            .prepare(
                "SELECT id, text, at FROM facts WHERE id > ?2 AND id NOT IN
                     (SELECT id FROM vectors WHERE maker = ?1)
                 ORDER BY id LIMIT 50",
            )?
            .query_map(params![maker, after], fact)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(facts)
    }

    /// Keep the vector of a fact, unless it was edited or forgotten meanwhile.
    pub(crate) fn keep_vector(
        &self,
        fact: &Fact,
        maker: &str,
        vector: &[f32],
    ) -> Result<(), MemoryError> {
        let bytes: Vec<u8> = vector.iter().flat_map(|part| part.to_le_bytes()).collect();
        self.connection.execute(
            "INSERT OR REPLACE INTO vectors (id, maker, vector)
             SELECT id, ?3, ?4 FROM facts WHERE id = ?1 AND text = ?2",
            params![fact.id, fact.text, maker, bytes],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
