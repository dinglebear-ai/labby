//! The Stash read as a tree of folders, for the MCP filesystems extension.
//!
//! Folders are display metadata, so a directory exists for as long as a file
//! that its reader sees is in it or below it. Every query here keeps only the
//! rows that [`visible_to`] lets the reader see, which makes a folder that holds
//! nothing but hidden files as absent as the files.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension as _, params};

use super::{
    FILE_COLUMNS, FILE_ROWS, FileStashStore, FileStashStoreError, LIVE, Reader, Result, StashFile,
    visible_to,
};

/// Most rows one search looks at before it answers with what it has.
const SCAN_ROWS: usize = 2_000;

/// Files other people shared with `?1`.
const GRANTED: &str = "(f.owner_principal_id<>?1 AND EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.grantee_principal_id=?1 AND g.state='active'))";

/// The path of file `f` from the top of its owner's Stash.
const PATH: &str =
    "(CASE WHEN f.folder='' THEN f.display_name ELSE f.folder||'/'||f.display_name END)";

/// One page of a directory: its folders, then its files, each by name.
#[derive(Debug, Default)]
pub(crate) struct DirectoryRows {
    pub(crate) folders: Vec<String>,
    /// Each file, and whether a folder has the same path.
    pub(crate) files: Vec<(StashFile, bool)>,
}

/// Where a search goes on: after the entry with this path and ID.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct TreePosition {
    pub(crate) shared: bool,
    pub(crate) path: String,
    pub(crate) file_id: String,
}

/// What a search looks through.
#[derive(Clone, Debug)]
pub(crate) struct TreeQuery {
    /// The reader's own files in this folder and below it; empty is all of them.
    pub(crate) own_folder: Option<String>,
    /// Files other people shared with the reader.
    pub(crate) shared: bool,
    /// An FTS5 expression the text of a file must match.
    pub(crate) terms: Option<String>,
    pub(crate) after: Option<TreePosition>,
    pub(crate) limit: usize,
}

/// A file that a search found, where it is, and an excerpt if its text was
/// searched.
#[derive(Debug)]
pub(crate) struct TreeMatch {
    pub(crate) position: TreePosition,
    pub(crate) file: StashFile,
    /// Whether a folder has the same path.
    pub(crate) shadowed: bool,
    pub(crate) snippet: Option<String>,
}

/// The folder as the start of what is below it.
fn below(folder: &str) -> String {
    if folder.is_empty() {
        String::new()
    } else {
        format!("{folder}/")
    }
}

/// The names of the folders directly in `folder`, after `after`.
fn subfolders(
    c: &Connection,
    owner: &str,
    folder: &str,
    reader: &Reader,
    after: &str,
    limit: usize,
) -> Result<Vec<String>> {
    let mut statement = c
        .prepare(&format!(
            "SELECT DISTINCT CASE instr(rest,'/') WHEN 0 THEN rest ELSE substr(rest,1,instr(rest,'/')-1) END AS name \
             FROM (SELECT substr(f.folder,length(?2)+1) AS rest FROM files f WHERE f.owner_principal_id=?1 AND substr(f.folder,1,length(?2))=?2 AND {LIVE} AND {visible}) \
             WHERE rest<>'' AND name>?4 ORDER BY name LIMIT ?5",
            visible = visible_to("f.", 3)
        ))
        .map_err(FileStashStoreError::sqlite)?;
    let rows = statement
        .query_map(
            params![
                owner,
                below(folder),
                reader.filter(),
                after,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            |row| row.get(0),
        )
        .map_err(FileStashStoreError::sqlite)?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(FileStashStoreError::sqlite)
}

/// Whether any of the owner's files that `reader` sees is in this folder or
/// below it.
fn has_folder(c: &Connection, owner: &str, folder: &str, reader: &Reader) -> Result<bool> {
    c.prepare_cached(&format!(
        "SELECT EXISTS(SELECT 1 FROM files f WHERE f.owner_principal_id=?1 AND (f.folder=?2 OR substr(f.folder,1,length(?3))=?3) AND {LIVE} AND {visible})",
        visible = visible_to("f.", 4)
    ))
    .and_then(|mut statement| {
        statement.query_row(params![owner, folder, below(folder), reader.filter()], |row| {
            row.get(0)
        })
    })
    .map_err(FileStashStoreError::sqlite)
}

/// Every folder that holds a file `reader` sees, in it or below it.
fn all_folders(c: &Connection, owner: &str, reader: &Reader) -> Result<HashSet<String>> {
    let mut statement = c
        .prepare(&format!(
            "SELECT DISTINCT f.folder FROM files f WHERE f.owner_principal_id=?1 AND f.folder<>'' AND {LIVE} AND {visible}",
            visible = visible_to("f.", 2)
        ))
        .map_err(FileStashStoreError::sqlite)?;
    let rows = statement
        .query_map(params![owner, reader.filter()], |row| {
            row.get::<_, String>(0)
        })
        .map_err(FileStashStoreError::sqlite)?;
    let mut folders = HashSet::new();
    for folder in rows {
        let folder = folder.map_err(FileStashStoreError::sqlite)?;
        let mut path = folder.as_str();
        while folders.insert(path.to_owned()) {
            match path.rsplit_once('/') {
                Some((parent, _)) => path = parent,
                None => break,
            }
        }
    }
    Ok(folders)
}

impl FileStashStore {
    /// Whether an upload that is under way holds this name.
    pub(crate) async fn upload_holds_name(
        &self,
        owner: String,
        collision_key: String,
    ) -> Result<bool> {
        self.with_read_connection(move |connection| {
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pending_uploads WHERE owner_principal_id=?1 AND collision_key=?2)",
                    params![owner, collision_key],
                    |row| row.get(0),
                )
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// The owner's own file with this folder and name, as `reader` sees it.
    pub(crate) async fn owned_file_named(
        &self,
        owner: String,
        collision_key: String,
        reader: Reader,
    ) -> Result<Option<StashFile>> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            connection
                .query_row(
                    &format!(
                        "SELECT {FILE_COLUMNS} FROM {FILE_ROWS} WHERE f.owner_principal_id=?1 AND f.collision_key=?2 AND {LIVE} AND {visible}",
                        visible = visible_to("f.", 3)
                    ),
                    params![owner, collision_key, reader.filter()],
                    |row| owner_refs.file(&owner, row),
                )
                .optional()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Whether any of the owner's files that `reader` sees is in this folder or
    /// below it.
    pub(crate) async fn folder_exists(
        &self,
        owner: String,
        folder: String,
        reader: Reader,
    ) -> Result<bool> {
        self.with_read_connection(move |connection| {
            has_folder(connection, &owner, &folder, &reader)
        })
        .await
    }

    /// The direct children of one of the owner's folders, from one snapshot.
    /// Folders come first. `after_folder` is the last folder already listed and
    /// `after_file` the last file; once a file was listed, no folder follows.
    pub(crate) async fn directory_children(
        &self,
        owner: String,
        folder: String,
        reader: Reader,
        after_folder: Option<String>,
        after_file: Option<String>,
        limit: usize,
    ) -> Result<DirectoryRows> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            let tx = connection
                .unchecked_transaction()
                .map_err(FileStashStoreError::sqlite)?;
            let folders = if after_file.is_some() {
                Vec::new()
            } else {
                subfolders(
                    &tx,
                    &owner,
                    &folder,
                    &reader,
                    after_folder.as_deref().unwrap_or_default(),
                    limit,
                )?
            };
            let room = limit.saturating_sub(folders.len());
            let mut statement = tx
                .prepare(&format!(
                    "SELECT {FILE_COLUMNS} FROM {FILE_ROWS} WHERE f.owner_principal_id=?1 AND f.folder=?2 AND {LIVE} AND {visible} AND f.display_name>?4 ORDER BY f.display_name LIMIT ?5",
                    visible = visible_to("f.", 3)
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let files = statement
                .query_map(
                    params![
                        owner,
                        folder,
                        reader.filter(),
                        after_file.unwrap_or_default(),
                        i64::try_from(room).unwrap_or(i64::MAX)
                    ],
                    |row| owner_refs.file(&owner, row),
                )
                .map_err(FileStashStoreError::sqlite)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(FileStashStoreError::sqlite)?;
            let siblings: HashSet<String> = if files.is_empty() {
                HashSet::new()
            } else {
                subfolders(&tx, &owner, &folder, &reader, "", usize::MAX)?
                    .into_iter()
                    .collect()
            };
            let files = files
                .into_iter()
                .map(|file| {
                    let shadowed = siblings.contains(&file.display_name);
                    (file, shadowed)
                })
                .collect();
            Ok(DirectoryRows { folders, files })
        })
        .await
    }

    /// Files other people shared with `principal`, by name, after this name and
    /// ID.
    pub(crate) async fn shared_files(
        &self,
        principal: String,
        reader: Reader,
        after: Option<(String, String)>,
        limit: usize,
    ) -> Result<Vec<StashFile>> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            let (name, file_id) = after.unwrap_or_default();
            let mut statement = connection
                .prepare(&format!(
                    "SELECT {FILE_COLUMNS} FROM {FILE_ROWS} WHERE {GRANTED} AND {LIVE} AND {visible} AND (f.display_name,f.file_id)>(?3,?4) ORDER BY f.display_name,f.file_id LIMIT ?5",
                    visible = visible_to("f.", 2)
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(
                    params![
                        principal,
                        reader.filter(),
                        name,
                        file_id,
                        i64::try_from(limit).unwrap_or(i64::MAX)
                    ],
                    |row| owner_refs.file(&principal, row),
                )
                .map_err(FileStashStoreError::sqlite)?;
            rows.collect::<rusqlite::Result<_>>()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Files whose path `keep` accepts, in the order of their paths, the
    /// reader's own before those shared with them. `keep` gets the path and
    /// whether the file is shared. Looks at a bounded number of files: the
    /// second value is where to go on, or `None` once all were looked at.
    pub(crate) async fn search_tree(
        &self,
        principal: String,
        reader: Reader,
        query: TreeQuery,
        keep: impl Fn(&str, bool) -> bool + Send + 'static,
    ) -> Result<(Vec<TreeMatch>, Option<TreePosition>)> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            let (source, snippet, matches) = if query.terms.is_some() {
                (
                    "file_text JOIN file_text_state s ON s.text_rowid=file_text.rowid JOIN files f ON f.file_id=s.file_id AND f.blob_key=s.blob_key LEFT JOIN artifacts a ON a.file_id=f.file_id",
                    "snippet(file_text,0,'','','…',32)",
                    "file_text MATCH ?8",
                )
            } else {
                (FILE_ROWS, "NULL", "?8 IS NULL")
            };
            let own = query.own_folder.is_some();
            let folder = query.own_folder.unwrap_or_default();
            let after = query.after;
            let mut statement = connection
                .prepare(&format!(
                    "SELECT {FILE_COLUMNS},{snippet},{PATH} AS path,(f.owner_principal_id<>?1) AS shared FROM {source} \
                     WHERE {matches} AND {LIVE} AND {visible} \
                     AND ((?3 AND f.owner_principal_id=?1 AND (f.folder=?4 OR substr(f.folder,1,length(?5))=?5)) OR (?6 AND {GRANTED})) \
                     AND (?7 IS NULL OR (shared,CASE WHEN shared THEN f.display_name ELSE path END,f.file_id)>(?7,?9,?10)) \
                     ORDER BY shared,CASE WHEN shared THEN f.display_name ELSE path END,f.file_id LIMIT ?11",
                    visible = visible_to("f.", 2)
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let mut rows = statement
                .query(params![
                    principal,
                    reader.filter(),
                    own,
                    folder,
                    below(&folder),
                    query.shared,
                    after.as_ref().map(|at| at.shared),
                    query.terms,
                    after.as_ref().map(|at| at.path.as_str()),
                    after.as_ref().map(|at| at.file_id.as_str()),
                    SCAN_ROWS as i64 + 1,
                ])
                .map_err(FileStashStoreError::sqlite)?;
            let mut found = Vec::new();
            let mut last = None;
            let mut looked_at = 0;
            let mut folders = None;
            while let Some(row) = rows.next().map_err(FileStashStoreError::sqlite)? {
                // One more row than is used shows that there is more to see.
                if looked_at == SCAN_ROWS || found.len() == query.limit {
                    return Ok((found, last));
                }
                looked_at += 1;
                let file = owner_refs
                    .file(&principal, row)
                    .map_err(FileStashStoreError::sqlite)?;
                let shared = !file.owned;
                let path = if shared {
                    // Where its owner keeps it is the owner's business.
                    file.display_name.clone()
                } else {
                    row.get(21).map_err(FileStashStoreError::sqlite)?
                };
                let position = TreePosition {
                    shared,
                    path,
                    file_id: file.file_id.clone(),
                };
                last = Some(position.clone());
                if keep(&position.path, shared) {
                    let shadowed = !shared
                        && match &mut folders {
                            Some(folders) => folders,
                            none => none.insert(all_folders(connection, &principal, &reader)?),
                        }
                        .contains(&position.path);
                    found.push(TreeMatch {
                        shadowed,
                        position,
                        file,
                        snippet: row.get(20).map_err(FileStashStoreError::sqlite)?,
                    });
                }
            }
            Ok((found, None))
        })
        .await
    }

    /// The names and contents of a folder's direct children that `reader` sees,
    /// one line each in a fixed order, for telling one state of it from another.
    pub(crate) async fn folder_state(
        &self,
        owner: String,
        folder: String,
        reader: Reader,
    ) -> Result<Vec<String>> {
        self.with_read_connection(move |connection| {
            let mut state: Vec<String> =
                subfolders(connection, &owner, &folder, &reader, "", usize::MAX)?
                    .into_iter()
                    .map(|name| format!("d/{name}"))
                    .collect();
            let mut statement = connection
                .prepare(&format!(
                    "SELECT 'f/'||f.display_name||'/'||f.file_id FROM files f WHERE f.owner_principal_id=?1 AND f.folder=?2 AND {LIVE} AND {visible} ORDER BY f.display_name",
                    visible = visible_to("f.", 3)
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let files = statement
                .query_map(params![owner, folder, reader.filter()], |row| row.get(0))
                .map_err(FileStashStoreError::sqlite)?;
            for line in files {
                state.push(line.map_err(FileStashStoreError::sqlite)?);
            }
            Ok(state)
        })
        .await
    }
}
