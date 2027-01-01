//! Stash files as a filesystem of MCP resources: one file or folder's state,
//! a folder's children, a search below a folder, and writes that name the state
//! they start from.
//!
//! The MCP filesystems extension is the caller. Nothing here speaks its wire
//! format, and nothing here decides who may see a file: every lookup goes
//! through this service's [`Reader`], so a file that is off for agents, or not on
//! a loadout's list, is missing from every answer.
//!
//! Addresses:
//!
//! - `stash://me` holds `tree` and `shared`.
//! - `stash://me/tree/<folder>/<name>` is the caller's own Stash by folder and
//!   name. A folder is there while a file that the caller sees is below it.
//! - `stash://me/shared` lists what others shared with the caller.
//! - `stash://me/files/<id>` is one file, wherever it is moved to.

use super::*;
use crate::file_stash::{TreePosition, TreeQuery, UploadMetadata, is_temp_folder, unix_now};
use base64::Engine as _;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

const ROOT: &str = "stash://me";
const TREE: &str = "stash://me/tree";
const SHARED: &str = "stash://me/shared";
const FILES_PREFIX: &str = "stash://me/files/";
/// What stays readable in a path segment (RFC 3986 `unreserved`).
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const MAX_URI_BYTES: usize = 8 * 1024;
const MAX_CURSOR_BYTES: usize = 8 * 1024;
const MAX_GLOB_BYTES: usize = 512;
/// A new file's name can be held for a moment by a save that is under way.
const NAME_ATTEMPTS: u32 = 5;
const NAME_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

/// What a Stash address names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceTarget {
    Root,
    /// A folder or file of the caller's own, by its path; empty is the top.
    Tree(String),
    Shared,
    /// One file by its ID.
    File(String),
}

/// Why an operation was not done.
#[derive(Debug)]
pub(crate) enum ResourceOpError {
    /// The address is malformed, or not of the kind the operation needs.
    InvalidUri,
    NotFound,
    /// The resource is at another revision than the caller named.
    RevisionMismatch {
        current: String,
    },
    AlreadyExists {
        current: String,
    },
    NotSupported(String),
    InvalidParams(String),
    Failed(ToolError),
}

impl From<ToolError> for ResourceOpError {
    fn from(error: ToolError) -> Self {
        if error.kind() == "not_found" {
            Self::NotFound
        } else {
            Self::Failed(error)
        }
    }
}

type OpResult<T> = Result<T, ResourceOpError>;

/// A file or folder as a resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ResourceEntry {
    pub(crate) uri: String,
    pub(crate) name: String,
    /// `None` for a folder.
    pub(crate) file: Option<FileFacts>,
    /// Absent on folders in a listing, which would each need their own read.
    pub(crate) revision: Option<String>,
    pub(crate) snippet: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileFacts {
    pub(crate) content_type: String,
    pub(crate) size_bytes: u64,
    /// When it last changed, in Unix seconds.
    pub(crate) modified_at: i64,
    /// Its lasting address, whatever its folder and name become.
    pub(crate) file_uri: String,
    /// When it deletes itself, in Unix seconds.
    pub(crate) expires_at: Option<i64>,
}

#[derive(Debug)]
pub(crate) struct ResourcePage {
    pub(crate) entries: Vec<ResourceEntry>,
    pub(crate) next_cursor: Option<String>,
}

/// What a write stores.
#[derive(Debug)]
pub(crate) struct NewContents {
    pub(crate) bytes: Vec<u8>,
    pub(crate) content_type: Option<String>,
    /// Whether the caller sent text and not encoded bytes.
    pub(crate) text: bool,
}

/// What must be true of the resource for a write to happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Precondition {
    /// It is at this revision.
    Revision(String),
    /// Nothing is there.
    Absent,
}

#[derive(Debug)]
pub(crate) struct WrittenResource {
    pub(crate) entry: ResourceEntry,
    pub(crate) revision: String,
    /// The revision it replaced; `None` for a new file.
    pub(crate) previous: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct SearchRequest {
    /// A path pattern relative to the folder, such as `**/*.md`.
    pub(crate) glob: Option<String>,
    /// Words the text of a file must hold.
    pub(crate) query: Option<String>,
    pub(crate) cursor: Option<String>,
}

/// What is at an address.
enum Found {
    File(Box<FileView>),
    /// A folder, by its path in the tree.
    Folder(String),
    Root,
    Shared,
}

impl ResourceTarget {
    pub(crate) fn parse(uri: &str) -> OpResult<Self> {
        if uri.len() > MAX_URI_BYTES {
            return Err(ResourceOpError::InvalidUri);
        }
        match uri {
            ROOT => return Ok(Self::Root),
            TREE => return Ok(Self::Tree(String::new())),
            SHARED => return Ok(Self::Shared),
            _ => {}
        }
        if uri.starts_with(FILES_PREFIX) {
            return parse_stash_uri(uri)
                .map(Self::File)
                .map_err(|_| ResourceOpError::InvalidUri);
        }
        let path = uri
            .strip_prefix(TREE)
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or(ResourceOpError::InvalidUri)?;
        let segments = path
            .split('/')
            .map(|segment| {
                percent_decode_str(segment)
                    .decode_utf8()
                    .ok()
                    // An encoded slash would make one segment two.
                    .filter(|segment| !segment.contains('/'))
                    .map(std::borrow::Cow::into_owned)
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(ResourceOpError::InvalidUri)?
            .join("/");
        // A file's folder may be as long as a folder gets, and its name comes
        // on top of that.
        let (folder, name) = split_path(&segments);
        match (normalize_folder(folder), normalize_folder(name)) {
            (Ok(folder), Ok(name))
                if !name.is_empty() && (!folder.is_empty() || !segments.starts_with('/')) =>
            {
                Ok(Self::Tree(joined(&folder, &name)))
            }
            _ => Err(ResourceOpError::InvalidUri),
        }
    }
}

/// The address of a path in the tree.
fn tree_uri(path: &str) -> String {
    let mut uri = TREE.to_owned();
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        uri.push('/');
        uri.extend(utf8_percent_encode(segment, SEGMENT));
    }
    uri
}

fn joined(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn digest<'a>(domain: &str, parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    for part in parts {
        // The length keeps the parts from running into each other.
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hex::encode(&hasher.finalize()[..16])
}

/// Which state of its content a file is in. Every save stores a new blob, so
/// the same value never stands for two contents. Restoring an older version
/// brings its revision back with it. It is a digest because blob
/// names are internal.
fn file_revision(file: &FileView) -> String {
    revision_of(&file.file_id, &file.blob_key, &file.content_type)
}

fn revision_of(file_id: &str, blob_key: &str, content_type: &str) -> String {
    digest(
        "labby-stash-file-revision-v1",
        [file_id, blob_key, content_type],
    )
}

fn folder_entry(uri: String, name: &str, revision: Option<String>) -> ResourceEntry {
    ResourceEntry {
        uri,
        name: name.to_owned(),
        file: None,
        revision,
        snippet: None,
    }
}

fn file_entry(uri: String, file: &FileView) -> ResourceEntry {
    ResourceEntry {
        uri,
        name: file.display_name.clone(),
        revision: Some(file_revision(file)),
        file: Some(FileFacts {
            content_type: if is_inode_type(&file.content_type) {
                "application/octet-stream".to_owned()
            } else {
                file.content_type.clone()
            },
            size_bytes: file.size_bytes,
            modified_at: file.updated_at,
            file_uri: file.uri.clone(),
            expires_at: file.expires_at,
        }),
        snippet: None,
    }
}

/// Where a listing or search goes on, tied to the request it came from.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor<T> {
    of: String,
    at: T,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TreeCursor {
    folder: Option<String>,
    file: Option<String>,
}

fn encode_cursor<T: Serialize>(of: &str, at: T) -> OpResult<String> {
    serde_json::to_vec(&Cursor {
        of: of.to_owned(),
        at,
    })
    .map(|bytes| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
    .map_err(|_| ResourceOpError::Failed(service_error("internal_error", "Stash cursor failed")))
}

fn decode_cursor<T: serde::de::DeserializeOwned>(
    of: &str,
    cursor: Option<&str>,
) -> OpResult<Option<T>> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let bad =
        || ResourceOpError::InvalidParams("the cursor does not belong to this request".into());
    if cursor.len() > MAX_CURSOR_BYTES {
        return Err(bad());
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| bad())?;
    let cursor: Cursor<T> = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    if cursor.of != of {
        return Err(bad());
    }
    Ok(Some(cursor.at))
}

/// Types that say what a path is and not what is in it. The extension marks a
/// folder with one, so a file must not have any.
fn is_inode_type(content_type: &str) -> bool {
    content_type
        .trim_start()
        .get(..6)
        .is_some_and(|kind| kind.eq_ignore_ascii_case("inode/"))
}

/// The type to store: what the caller named, else what the file had, else what
/// its name says, else plain text for text. Only checked UTF-8 is stored as a
/// document that `stash.read_text` reads.
fn type_to_store(contents: &NewContents, had: Option<&str>, filename: &str) -> OpResult<String> {
    let named = contents
        .content_type
        .as_deref()
        .map(|named| {
            uploaded_type(Some(named)).ok_or_else(|| {
                ResourceOpError::InvalidParams(
                    "mimeType must be a media type such as text/markdown".into(),
                )
            })
        })
        .transpose()?;
    if named.as_deref().is_some_and(is_inode_type) {
        return Err(ResourceOpError::InvalidParams(
            "mimeType must not be an inode type: those mark folders".into(),
        ));
    }
    let wanted = named
        .or_else(|| {
            had.filter(|had| *had != "application/octet-stream" && !is_inode_type(had))
                .map(str::to_owned)
        })
        .or_else(|| {
            mime_guess::from_path(filename)
                .first_raw()
                .and_then(|guess| uploaded_type(Some(guess)))
        })
        .or_else(|| contents.text.then(|| "text/plain".to_owned()));
    match wanted {
        Some(wanted)
            if documents::is_document_type(&wanted)
                && contents.bytes.len() <= MAX_DOCUMENT_BYTES
                && std::str::from_utf8(&contents.bytes).is_ok() =>
        {
            Ok(wanted)
        }
        wanted => Ok(stored_type(wanted.as_deref(), filename)?),
    }
}

/// How long the file lasts after a write, in seconds. A file that deletes itself
/// keeps its time when it is rewritten, but a write in a temporary folder gives it
/// at least the time a new file gets there. One that lasts goes on lasting.
fn lifetime(replaces: Option<&FileView>, folder: &str) -> Option<u32> {
    let temporary = is_temp_folder(folder).then_some(files::TEMP_FOLDER_SECONDS);
    let Some(file) = replaces else {
        return temporary;
    };
    let left = (file.expires_at? - unix_now()).max(1);
    let left = u32::try_from(left).unwrap_or(u32::MAX);
    Some(left.max(temporary.unwrap_or(0)))
}

impl FileStashService {
    /// The caller's own file with exactly this path.
    async fn own_file(&self, principal: &PrincipalId, path: &str) -> OpResult<Option<FileView>> {
        let (folder, name) = split_path(path);
        let (_, key) = normalize_name(name).map_err(|_| ResourceOpError::InvalidUri)?;
        let (store, _) = self.stores().await?;
        Ok(store
            .owned_file_named(
                principal.as_str().to_owned(),
                joined(folder, &key),
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?
            .map(Into::into))
    }

    async fn has_folder(&self, principal: &PrincipalId, path: &str) -> OpResult<bool> {
        if path.is_empty() {
            return Ok(true);
        }
        let (store, _) = self.stores().await?;
        Ok(store
            .folder_exists(
                principal.as_str().to_owned(),
                path.to_owned(),
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?)
    }

    /// What is at an address. A folder and a file can have the same path; the
    /// path is then the folder's, and the file is found by its ID.
    async fn find(&self, principal: &PrincipalId, target: &ResourceTarget) -> OpResult<Found> {
        match target {
            ResourceTarget::Root => Ok(Found::Root),
            ResourceTarget::Shared => Ok(Found::Shared),
            ResourceTarget::File(id) => {
                Ok(Found::File(Box::new(self.metadata(principal, id).await?)))
            }
            ResourceTarget::Tree(path) => {
                if self.has_folder(principal, path).await? {
                    return Ok(Found::Folder(path.clone()));
                }
                self.own_file(principal, path)
                    .await?
                    .map(|file| Found::File(Box::new(file)))
                    .ok_or(ResourceOpError::NotFound)
            }
        }
    }

    /// The ID of the file at an address, for reading it.
    pub(crate) async fn resource_file_id(
        &self,
        principal: &PrincipalId,
        target: &ResourceTarget,
    ) -> OpResult<String> {
        match target {
            ResourceTarget::File(id) => Ok(id.clone()),
            _ => match self.find(principal, target).await? {
                Found::File(file) => Ok(file.file_id),
                _ => Err(ResourceOpError::NotFound),
            },
        }
    }

    /// The revision of a file that was opened for reading.
    pub(crate) fn resource_revision(file: &FileView) -> String {
        file_revision(file)
    }

    async fn folder_revision(&self, principal: &PrincipalId, path: &str) -> OpResult<String> {
        let (store, _) = self.stores().await?;
        let state = store
            .folder_state(
                principal.as_str().to_owned(),
                path.to_owned(),
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?;
        Ok(digest(
            "labby-stash-folder-revision-v1",
            state.iter().map(String::as_str),
        ))
    }

    /// One resource and its revision, without its content.
    pub(crate) async fn stat_resource(
        &self,
        principal: &PrincipalId,
        uri: &str,
    ) -> OpResult<ResourceEntry> {
        let target = ResourceTarget::parse(uri)?;
        let uri = uri.to_owned();
        Ok(match self.find(principal, &target).await? {
            Found::File(file) => file_entry(uri, &file),
            Found::Folder(path) => {
                let revision = self.folder_revision(principal, &path).await?;
                let name = if path.is_empty() {
                    "tree"
                } else {
                    split_path(&path).1
                };
                folder_entry(uri, name, Some(revision))
            }
            Found::Root => folder_entry(
                uri,
                "stash",
                Some(digest("labby-stash-root-revision-v1", [])),
            ),
            Found::Shared => {
                let (store, _) = self.stores().await?;
                let files = store
                    .shared_files(
                        principal.as_str().to_owned(),
                        self.reader.clone(),
                        None,
                        usize::MAX,
                    )
                    .await
                    .map_err(map_error)?;
                let revision = digest(
                    "labby-stash-shared-revision-v1",
                    files
                        .iter()
                        .flat_map(|file| [&*file.file_id, &*file.display_name]),
                );
                folder_entry(uri, "shared", Some(revision))
            }
        })
    }

    /// The direct children of a folder, folders first.
    pub(crate) async fn list_resources_in(
        &self,
        principal: &PrincipalId,
        uri: &str,
        cursor: Option<&str>,
    ) -> OpResult<ResourcePage> {
        let target = ResourceTarget::parse(uri)?;
        let of = digest("labby-stash-list-v1", [uri]);
        let limit = self.page_limit;
        match self.find(principal, &target).await? {
            Found::File(_) => Err(ResourceOpError::InvalidUri),
            Found::Root => {
                decode_cursor::<TreeCursor>(&of, cursor)?;
                Ok(ResourcePage {
                    entries: vec![
                        folder_entry(TREE.to_owned(), "tree", None),
                        folder_entry(SHARED.to_owned(), "shared", None),
                    ],
                    next_cursor: None,
                })
            }
            Found::Shared => self.list_shared(principal, &of, cursor).await,
            Found::Folder(path) => {
                let at = decode_cursor::<TreeCursor>(&of, cursor)?;
                let (after_folder, after_file) = at.map_or((None, None), |at| (at.folder, at.file));
                let (store, _) = self.stores().await?;
                let rows = store
                    .directory_children(
                        principal.as_str().to_owned(),
                        path.clone(),
                        self.reader.clone(),
                        after_folder,
                        after_file,
                        limit + 1,
                    )
                    .await
                    .map_err(map_error)?;
                let more = rows.folders.len() + rows.files.len() > limit;
                let mut last = TreeCursor {
                    folder: None,
                    file: None,
                };
                let mut entries = Vec::new();
                for name in rows.folders.into_iter().take(limit) {
                    entries.push(folder_entry(tree_uri(&joined(&path, &name)), &name, None));
                    last.folder = Some(name);
                }
                let room = limit - entries.len();
                for (file, shadowed) in rows.files.into_iter().take(room) {
                    let file = FileView::from(file);
                    let uri = if shadowed {
                        file.uri.clone()
                    } else {
                        tree_uri(&joined(&path, &file.display_name))
                    };
                    entries.push(file_entry(uri, &file));
                    last.file = Some(file.display_name);
                }
                let next_cursor = more.then(|| encode_cursor(&of, last)).transpose()?;
                Ok(ResourcePage {
                    entries,
                    next_cursor,
                })
            }
        }
    }

    async fn list_shared(
        &self,
        principal: &PrincipalId,
        of: &str,
        cursor: Option<&str>,
    ) -> OpResult<ResourcePage> {
        let after = decode_cursor::<(String, String)>(of, cursor)?;
        let limit = self.page_limit;
        let (store, _) = self.stores().await?;
        let mut files = store
            .shared_files(
                principal.as_str().to_owned(),
                self.reader.clone(),
                after,
                limit + 1,
            )
            .await
            .map_err(map_error)?;
        let more = files.len() > limit;
        files.truncate(limit);
        let next_cursor = files
            .last()
            .filter(|_| more)
            .map(|last| encode_cursor(of, (&last.display_name, &last.file_id)))
            .transpose()?;
        Ok(ResourcePage {
            entries: files
                .into_iter()
                .map(|file| {
                    let file = FileView::from(file);
                    file_entry(file.uri.clone(), &file)
                })
                .collect(),
            next_cursor,
        })
    }

    /// Files below a folder whose path matches a pattern, whose text holds the
    /// words asked for, or both.
    pub(crate) async fn search_resources(
        &self,
        principal: &PrincipalId,
        uri: &str,
        request: &SearchRequest,
    ) -> OpResult<ResourcePage> {
        let target = ResourceTarget::parse(uri)?;
        if request.glob.is_none() && request.query.is_none() {
            return Err(ResourceOpError::InvalidParams(
                "give a glob, a query, or both".into(),
            ));
        }
        let glob = request
            .glob
            .as_deref()
            .map(|glob| {
                let bad =
                    || ResourceOpError::InvalidParams("the glob is not a valid pattern".into());
                if glob.is_empty() || glob.len() > MAX_GLOB_BYTES {
                    return Err(bad());
                }
                globset::GlobBuilder::new(glob)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .build()
                    .map(|glob| glob.compile_matcher())
                    .map_err(|_| bad())
            })
            .transpose()?;
        let terms = match request.query.as_deref() {
            None => None,
            Some(query) if query.trim().is_empty() || query.len() > self.max_query_bytes => {
                return Err(ResourceOpError::InvalidParams(format!(
                    "the query must be from 1 to {} bytes",
                    self.max_query_bytes
                )));
            }
            Some(query) => match search::match_expression(query) {
                Some(terms) => Some(terms),
                // Nothing a text could match.
                None => {
                    return Ok(ResourcePage {
                        entries: Vec::new(),
                        next_cursor: None,
                    });
                }
            },
        };
        let of = digest(
            "labby-stash-search-v1",
            [
                uri,
                request.glob.as_deref().unwrap_or_default(),
                request.query.as_deref().unwrap_or_default(),
            ],
        );
        let after = decode_cursor::<TreePosition>(&of, request.cursor.as_deref())?;
        // Patterns are relative to the folder that was named.
        let (own_folder, shared, strip, tree_prefix, shared_prefix) =
            match self.find(principal, &target).await? {
                Found::File(_) => return Err(ResourceOpError::InvalidUri),
                Found::Root => (Some(String::new()), true, 0, "tree/", "shared/"),
                Found::Shared => (None, true, 0, "", ""),
                Found::Folder(path) => {
                    let strip = if path.is_empty() { 0 } else { path.len() + 1 };
                    (Some(path), false, strip, "", "")
                }
            };
        let (store, _) = self.stores().await?;
        let (found, next) = store
            .search_tree(
                principal.as_str().to_owned(),
                self.reader.clone(),
                TreeQuery {
                    own_folder,
                    shared,
                    terms,
                    after,
                    limit: self.page_limit,
                },
                move |path, shared| {
                    glob.as_ref().is_none_or(|glob| {
                        let relative = if shared {
                            format!("{shared_prefix}{path}")
                        } else {
                            format!("{tree_prefix}{}", path.get(strip..).unwrap_or(path))
                        };
                        glob.is_match(relative)
                    })
                },
            )
            .await
            .map_err(map_error)?;
        Ok(ResourcePage {
            entries: found
                .into_iter()
                .map(|found| {
                    let file = FileView::from(found.file);
                    let uri = if found.shadowed || found.position.shared {
                        file.uri.clone()
                    } else {
                        tree_uri(&found.position.path)
                    };
                    ResourceEntry {
                        snippet: found.snippet.as_deref().map(search::excerpt),
                        ..file_entry(uri, &file)
                    }
                })
                .collect(),
            next_cursor: next.map(|next| encode_cursor(&of, next)).transpose()?,
        })
    }

    /// The file a write replaces, if its precondition holds now. The store
    /// checks the same again when it stores the write.
    async fn replaced_by_write(
        &self,
        principal: &PrincipalId,
        target: &ResourceTarget,
        wanted: &str,
    ) -> OpResult<FileView> {
        let file = match self.find(principal, target).await? {
            Found::File(file) => file,
            _ => {
                return Err(ResourceOpError::NotSupported(
                    "a folder has no content to write".into(),
                ));
            }
        };
        let current = file_revision(&file);
        if !file.owned {
            return Err(ResourceOpError::NotSupported(
                "this file is shared with you for reading only".into(),
            ));
        }
        if current != wanted {
            return Err(ResourceOpError::RevisionMismatch { current });
        }
        if file.artifact.is_some() && self.reader != Reader::Person {
            return Err(ResourceOpError::NotSupported(
                "this is an artifact, which gets its versions from the chat that made it; save your own copy under another name".into(),
            ));
        }
        Ok(*file)
    }

    /// Whether a new file may be made at this path, as far as the caller can
    /// see. The store makes sure that the name is free.
    async fn check_new_path(&self, principal: &PrincipalId, path: &str) -> OpResult<()> {
        if path.is_empty() || self.has_folder(principal, path).await? {
            return Err(ResourceOpError::AlreadyExists {
                current: self.folder_revision(principal, path).await?,
            });
        }
        if let Some(file) = self.own_file(principal, path).await? {
            return Err(ResourceOpError::AlreadyExists {
                current: file_revision(&file),
            });
        }
        let mut ancestor = split_path(path).0;
        while !ancestor.is_empty() {
            // A folder can share its path with a file, and takes new files then.
            if self.own_file(principal, ancestor).await?.is_some()
                && !self.has_folder(principal, ancestor).await?
            {
                return Err(ResourceOpError::NotSupported(
                    "part of this path is a file, not a folder".into(),
                ));
            }
            ancestor = split_path(ancestor).0;
        }
        Ok(())
    }

    async fn reserve_write(
        &self,
        principal: &PrincipalId,
        folder: &str,
        name: &str,
        size: u64,
        replaces: Option<&FileView>,
        metadata: UploadMetadata,
    ) -> Result<(UploadReservation, UploadAdmission), FileStashStoreError> {
        let (store, blobs) = self
            .stores()
            .await
            .map_err(|_| FileStashStoreError::Unavailable)?;
        let (name, key) = normalize_name(name).map_err(|_| FileStashStoreError::Integrity)?;
        let key = joined(folder, &key);
        let (reservation, admission) = match replaces {
            Some(file) => {
                blobs
                    .reserve_replacing_exact(
                        principal,
                        name,
                        key,
                        size,
                        self.reader.clone(),
                        file.blob_key.clone(),
                    )
                    .await?
            }
            None => blobs.reserve(principal, name, key, size).await?,
        };
        if let Err(error) = store
            .set_upload_metadata(reservation.upload_id.clone(), metadata)
            .await
        {
            // Nothing was stored yet; a failed cancellation is cleaned up later.
            let _ = store.cancel_upload(reservation.upload_id.clone()).await;
            return Err(error);
        }
        Ok((reservation, admission))
    }

    /// Create or replace a file, if `precondition` holds when it is stored.
    /// `check` is the caller's authority at that moment: a write it refuses is
    /// taken back. Run this on a task of its own, so that it finishes or is
    /// undone even when the caller goes away.
    pub(crate) async fn write_resource<G>(
        &self,
        principal: &PrincipalId,
        uri: &str,
        contents: NewContents,
        precondition: Precondition,
        saved_by: Option<String>,
        check: impl Future<Output = Result<G, ToolError>>,
    ) -> OpResult<WrittenResource> {
        let target = ResourceTarget::parse(uri)?;
        if contents.bytes.len() > MAX_INLINE_FILE_BYTES {
            return Err(ResourceOpError::Failed(service_error(
                "quota_exceeded",
                "a resource write takes at most 8 MiB; use stash.upload_link for a larger file",
            )));
        }
        if self.check_loadout("stash.save_file").is_err() {
            return Err(ResourceOpError::NotSupported(
                "this connection can only read the Stash files its loadout lists".into(),
            ));
        }
        let (mut replaces, mut folder, mut name) = match (&precondition, &target) {
            (_, ResourceTarget::Root | ResourceTarget::Shared) => {
                return Err(ResourceOpError::NotSupported(
                    "only files under stash://me/tree can be written".into(),
                ));
            }
            (Precondition::Revision(wanted), _) => {
                let file = self.replaced_by_write(principal, &target, wanted).await?;
                let (folder, name) = (file.folder.clone(), file.display_name.clone());
                (Some(file), folder, name)
            }
            (Precondition::Absent, ResourceTarget::File(id)) => {
                return Err(match self.metadata(principal, id).await {
                    Ok(file) => ResourceOpError::AlreadyExists {
                        current: file_revision(&file),
                    },
                    Err(_) => ResourceOpError::NotSupported(
                        "Labby picks file IDs; make a new file at a path under stash://me/tree"
                            .into(),
                    ),
                });
            }
            (Precondition::Absent, ResourceTarget::Tree(path)) => {
                self.check_new_path(principal, path).await?;
                let (folder, name) = split_path(path);
                (None, folder.to_owned(), name.to_owned())
            }
        };
        let content_type = type_to_store(
            &contents,
            replaces.as_ref().map(|file| &*file.content_type),
            &name,
        )?;
        let mut metadata = UploadMetadata {
            content_type: content_type.clone(),
            retain_seconds: lifetime(replaces.as_ref(), &folder),
            folder: folder.clone(),
            saved_by,
            replace: false,
        };
        let size = contents.bytes.len() as u64;
        let mut attempt = 1;
        let (reservation, admission) = loop {
            let reserved = self
                .reserve_write(
                    principal,
                    &folder,
                    &name,
                    size,
                    replaces.as_ref(),
                    metadata.clone(),
                )
                .await;
            match reserved {
                Ok(reserved) => break reserved,
                Err(FileStashStoreError::Conflict) => {
                    // A file named by its ID can have moved meanwhile.
                    if let Some(file) = self
                        .explain_conflict(principal, &target, &precondition)
                        .await?
                    {
                        folder.clone_from(&file.folder);
                        name.clone_from(&file.display_name);
                        metadata.folder.clone_from(&file.folder);
                        metadata.retain_seconds = lifetime(Some(&file), &file.folder);
                        replaces = Some(file);
                    }
                    if attempt == NAME_ATTEMPTS {
                        return Err(self.name_taken(principal, &folder, &name).await?);
                    }
                    attempt += 1;
                    tokio::time::sleep(NAME_RETRY).await;
                }
                Err(error) => return Err(map_error(error).into()),
            }
        };
        let blob_key = reservation.upload_id.clone();
        let (_, blobs) = self.stores().await?;
        let stored = blobs
            .write_reserved(
                reservation,
                admission,
                &contents.bytes[..],
                CancellationToken::new(),
            )
            .await;
        let file_id = match stored {
            Ok(file_id) => file_id,
            Err(FileStashStoreError::Conflict) => {
                self.explain_conflict(principal, &target, &precondition)
                    .await?;
                return Err(map_error(FileStashStoreError::Busy).into());
            }
            Err(error) => return Err(map_error(error).into()),
        };
        if let Err(error) = check_final_authority(check).await {
            let saved = SavedContent { file_id, blob_key };
            self.undo_save(principal, &saved).await?;
            return Err(error.into());
        }
        self.announce_landed(principal, &file_id);
        // What this write stored, even if another one followed it already. The
        // file may be gone or hidden by now, or the store busy, and none of that
        // makes the write a failure.
        let (name, modified_at, expires_at) = match self.metadata(principal, &file_id).await {
            Ok(file) => (file.display_name, file.updated_at, file.expires_at),
            Err(_) => {
                let now = unix_now();
                let expires_at = metadata.retain_seconds.map(|left| now + i64::from(left));
                (name, now, expires_at)
            }
        };
        let revision = revision_of(&file_id, &blob_key, &content_type);
        Ok(WrittenResource {
            entry: ResourceEntry {
                uri: uri.to_owned(),
                name,
                revision: Some(revision.clone()),
                file: Some(FileFacts {
                    content_type,
                    size_bytes: size,
                    modified_at,
                    file_uri: format!("{FILES_PREFIX}{file_id}"),
                    expires_at,
                }),
                snippet: None,
            },
            revision,
            previous: replaces.as_ref().map(file_revision),
        })
    }

    /// Why a name that looks free to the caller cannot be had: an upload holds
    /// it for now, or something the caller does not see has it.
    async fn name_taken(
        &self,
        principal: &PrincipalId,
        folder: &str,
        name: &str,
    ) -> OpResult<ResourceOpError> {
        let (_, key) = normalize_name(name).map_err(|_| ResourceOpError::InvalidUri)?;
        let (store, _) = self.stores().await?;
        let held = store
            .upload_holds_name(principal.as_str().to_owned(), joined(folder, &key))
            .await
            .map_err(map_error)?;
        Ok(if held {
            map_error(FileStashStoreError::Busy).into()
        } else {
            ResourceOpError::NotSupported("this name is not available".into())
        })
    }

    /// Say why the store found a write's precondition broken. `Ok` means that
    /// the caller sees no reason, and has the file to replace as it is now.
    async fn explain_conflict(
        &self,
        principal: &PrincipalId,
        target: &ResourceTarget,
        precondition: &Precondition,
    ) -> OpResult<Option<FileView>> {
        match (precondition, target) {
            (Precondition::Revision(wanted), _) => self
                .replaced_by_write(principal, target, wanted)
                .await
                .map(Some),
            (Precondition::Absent, ResourceTarget::Tree(path)) => {
                self.check_new_path(principal, path).await.map(|()| None)
            }
            (Precondition::Absent, _) => Ok(None),
        }
    }

    /// Refuse a delete: removing a file for good is asked of the person first,
    /// and only `stash.delete` can ask. A stale revision is still told apart,
    /// because the caller then has to look again whatever it does next.
    pub(crate) async fn delete_resource(
        &self,
        principal: &PrincipalId,
        uri: &str,
        wanted: &str,
    ) -> OpResult<std::convert::Infallible> {
        let target = ResourceTarget::parse(uri)?;
        let Found::File(file) = self.find(principal, &target).await? else {
            return Err(ResourceOpError::NotSupported(
                "folders cannot be deleted here".into(),
            ));
        };
        let current = file_revision(&file);
        if current != wanted {
            return Err(ResourceOpError::RevisionMismatch { current });
        }
        Err(ResourceOpError::NotSupported(if file.owned {
            format!(
                "deleting needs the person's approval; call the stash tool's stash.delete with file_id {}",
                file.file_id
            )
        } else {
            "this file is shared with you for reading only".into()
        }))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
