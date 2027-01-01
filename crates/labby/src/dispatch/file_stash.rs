//! Surface-neutral operations and action metadata for principal-scoped File Stash.
// Transport adapters are wired in dependent beads; keep this shared service
// independently reviewable until those callers land.
#![allow(dead_code)]
mod artifacts;
mod changes;
mod compare;
mod confirm;
mod documents;
mod encoded;
mod files;
mod links;
mod pictures;
mod public_links;
mod recipients;
mod resource_ops;
mod search;
mod spaces;
mod versions;
mod visiting;
mod watch;
pub(crate) use artifacts::ArtifactFile;
pub(crate) use changes::{StashCaller, StashListener, StashNews};
pub(crate) use confirm::Question;
pub(crate) use documents::{MAX_DOCUMENT_BYTES, normalize_folder};
pub(crate) use files::{
    MAX_INLINE_FILE_BYTES, lifetime, saver, stored_type, uploaded_type, with_artifact,
};
pub(crate) use links::TakenLink;
pub(crate) use pictures::{shows_pictures, take_pictures};
#[cfg(feature = "gateway")]
pub(crate) use resource_ops::{
    MAX_CURSOR_BYTES, decode_cursor, digest, encode_cursor, path_pattern,
};
pub(crate) use resource_ops::{
    NewContents, Precondition, ResourceEntry, ResourceOpError, ResourcePage, ResourceTarget,
    SearchRequest, WrittenResource,
};
pub(crate) use search::SearchIn;
pub(crate) use spaces::in_agents_space;
#[cfg(feature = "gateway")]
pub(crate) use spaces::{AGENTS_SECONDS, agents_place};
pub(crate) use versions::SavedContent;
pub(crate) use visiting::{PASSED_SECONDS, Passed, USE_SECONDS, Visited};

use crate::dispatch::helpers::{action_schema, help_payload, require_known_action, require_str};
use crate::{
    access::AccessRuntime,
    dispatch::error::ToolError,
    file_stash::{
        FileStashRuntime, FileStashStoreError, ListFilter, OpenedBlob, PrincipalId, Reader,
        StashArtifact, StashCursor, StashFile, StashGrant, StashUsage, UploadAdmission,
        UploadReservation, name_key as search_key,
    },
};
use labby_primitives::action::{ActionSpec, ParamSpec};
use serde::Serialize;
use serde_json::Value;
use std::{
    future::Future,
    sync::{Arc, Mutex},
};
use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;

pub const META: (&str, &str, &str) = (
    "stash",
    "A person's files in Labby, which their agents share with them and with each other: save, find, read, version, and share them, or move one between machines. Most used: stash.upload_link (send a file from a disk; never paste base64), stash.save_text, stash.save_file (from a Code Mode artifact), stash.list, stash.search, stash.read_text, stash.view, stash.public_links.create, stash.recipients (find a person to share with). `help` lists every action by group",
    "bootstrap",
);

#[derive(Clone, Debug, Default)]
pub(crate) struct ObservationDetails {
    pub(crate) object_id: Option<String>,
    pub(crate) grant_id: Option<String>,
    pub(crate) byte_count: Option<u64>,
}

tokio::task_local! {
    static OBSERVATION_DETAILS: Arc<Mutex<ObservationDetails>>;
}

pub(crate) async fn collect_observation_details<T>(
    future: impl Future<Output = T>,
) -> (T, ObservationDetails) {
    let details = Arc::new(Mutex::new(ObservationDetails::default()));
    let result = OBSERVATION_DETAILS
        .scope(Arc::clone(&details), future)
        .await;
    let captured = details
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    (result, captured)
}

pub(crate) fn observe_operation(
    surface: &'static str,
    action: &str,
    result: &'static str,
    object_id: Option<&str>,
    grant_id: Option<&str>,
    byte_count: Option<u64>,
    destructive: bool,
    elapsed_ms: u64,
    kind: Option<&str>,
) {
    let event = || {
        tracing::info!(
            surface,
            service = "stash",
            action,
            result,
            object_id,
            grant_id,
            byte_count,
            destructive,
            elapsed_ms,
            kind,
            "file stash operation"
        )
    };
    if result == "success" {
        event()
    } else {
        tracing::warn!(
            surface,
            service = "stash",
            action,
            result,
            object_id,
            grant_id,
            byte_count,
            destructive,
            elapsed_ms,
            kind,
            "file stash operation"
        )
    }
}

pub(crate) fn capture_observation_details(
    object_id: Option<&str>,
    grant_id: Option<&str>,
    byte_count: Option<u64>,
) {
    let _ = OBSERVATION_DETAILS.try_with(|details| {
        let mut details = details
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(value) = object_id {
            details.object_id = Some(value.to_owned());
        }
        if let Some(value) = grant_id {
            details.grant_id = Some(value.to_owned());
        }
        if byte_count.is_some() {
            details.byte_count = byte_count;
        }
    });
}

pub(crate) async fn observe_result<T>(
    surface: &'static str,
    action: &str,
    object_id: Option<&str>,
    grant_id: Option<&str>,
    byte_count: Option<u64>,
    destructive: bool,
    future: impl Future<Output = Result<T, ToolError>>,
) -> Result<T, ToolError> {
    // HTTP observes at its outer adapter boundary so validation, identity
    // resolution, response construction, and error mapping contribute to the
    // one terminal event. Keep this helper for MCP resources, whose resource
    // handlers do not pass through the generic tool dispatcher.
    if surface == "api" {
        return future.await;
    }
    let started = std::time::Instant::now();
    let (result, details) = collect_observation_details(future).await;
    observe_operation(
        surface,
        action,
        if result.is_ok() { "success" } else { "error" },
        details.object_id.as_deref().or(object_id),
        details.grant_id.as_deref().or(grant_id),
        details.byte_count.or(byte_count),
        destructive,
        u64::try_from(started.elapsed().as_millis())
            .unwrap_or(u64::MAX)
            .max(1),
        result.as_ref().err().map(ToolError::kind),
    );
    result
}

pub const ACTIONS: &[ActionSpec] = &[
    action(
        "stash.save_text",
        "Save a text or Markdown document that you wrote; for a file on a disk use stash.upload_link",
        false,
        documents::SAVE_PARAMS,
        "StashFile",
    ),
    action(
        "stash.save_file",
        "Save a picture or any other file made in a script, from a Code Mode artifact or base64; for a file on a disk use stash.upload_link",
        false,
        files::SAVE_FILE_PARAMS,
        "StashFile",
    ),
    action(
        "stash.upload_link",
        "Send a file from a disk, of any size: makes a one-time address that stores what is sent to it, such as with curl -T",
        false,
        links::UPLOAD_LINK_PARAMS,
        "StashLink",
    ),
    action(
        "stash.download_link",
        "Get a file onto a disk: makes a one-time address that downloads it without signing in",
        false,
        links::DOWNLOAD_LINK_PARAMS,
        "StashLink",
    ),
    action(
        "stash.public_links.create",
        "Make a link that opens one file for whoever has it, with optional end, password, email domains, number of uses, and address",
        false,
        public_links::CREATE_PARAMS,
        "PublicLink",
    ),
    action(
        "stash.public_links.list",
        "List your public links that still work, newest first",
        false,
        public_links::LIST_PARAMS,
        "PublicLinkList",
    ),
    action(
        "stash.public_links.revoke",
        "Turn a public link off for good; its address then opens nothing",
        false,
        public_links::REVOKE_PARAMS,
        "Revoked",
    ),
    action(
        "stash.read_text",
        "Read a saved context document by URI with bounded text continuation",
        false,
        documents::READ_PARAMS,
        "TextPage",
    ),
    action(
        "stash.view",
        "Look at a saved PNG, JPEG, GIF, or WebP picture; it arrives as a picture beside the result",
        false,
        FILE_PARAM,
        "StashPicture",
    ),
    action(
        "stash.compare",
        "Look at two saved pictures side by side, before and after; both arrive as pictures beside the result",
        false,
        compare::COMPARE_PARAMS,
        "StashComparison",
    ),
    action(
        "stash.watch",
        "Get a notice in your notification inbox when a file lands in a folder, instead of checking over and over",
        false,
        watch::WATCH_PARAMS,
        "StashWatch",
    ),
    action(
        "stash.folders",
        "List caller-visible virtual folders with file counts",
        false,
        documents::FOLDERS_PARAMS,
        "FolderPage",
    ),
    action(
        "stash.move",
        "Move an owned file to a virtual folder without changing its URI",
        false,
        documents::MOVE_PARAMS,
        "StashFile",
    ),
    action(
        "stash.list",
        "List files you can use, newest first; space=agents shows only what agents made",
        false,
        LIST_PARAMS,
        "FilePage",
    ),
    action(
        "stash.search",
        "Search every available file by display name, or inside documents with in=content",
        false,
        SEARCH_PARAMS,
        "FilePage",
    ),
    action(
        "stash.stats",
        "Read authoritative owned-file usage",
        false,
        OWNER_PARAMS,
        "StashStats",
    ),
    action(
        "stash.metadata",
        "Read metadata for an available file",
        false,
        FILE_PARAM,
        "StashFile",
    ),
    action(
        "stash.rename",
        "Rename an owned file",
        false,
        RENAME_PARAMS,
        "StashFile",
    ),
    action(
        "stash.versions",
        "List the versions of an owned file, newest first; the first one is what the file holds now",
        false,
        FILE_PARAM,
        "StashVersion[]",
    ),
    action(
        "stash.restore_version",
        "Make an older version of an owned file the newest one again; what it holds now becomes an older version",
        false,
        versions::RESTORE_PARAMS,
        "StashFile",
    ),
    action(
        "stash.set_agent_access",
        "Turn an owned file on or off for agents; while it is off, they cannot find or read it",
        false,
        artifacts::ACCESS_PARAMS,
        "StashFile",
    ),
    action(
        "stash.delete",
        "Permanently delete one owned file, several, or a whole folder of them",
        true,
        confirm::DELETE_PARAMS,
        "Deleted",
    ),
    ActionSpec {
        requires_admin: true,
        ..action(
            "stash.recipients",
            "Find people to share a file with by their name",
            false,
            recipients::PARAMS,
            "StashRecipientList",
        )
    },
    action(
        "stash.grants.create",
        "Share an owned file with one person, by the principal_id that stash.recipients finds",
        false,
        GRANT_CREATE_PARAMS,
        "StashGrant",
    ),
    action(
        "stash.grants.list",
        "List active grants for an owned file",
        false,
        GRANT_LIST_PARAMS,
        "GrantPage",
    ),
    action(
        "stash.grants.revoke",
        "Revoke an active grant on an owned file",
        false,
        GRANT_REVOKE_PARAMS,
        "Revoked",
    ),
];

const fn action(
    name: &'static str,
    description: &'static str,
    destructive: bool,
    params: &'static [ParamSpec],
    returns: &'static str,
) -> ActionSpec {
    ActionSpec {
        name,
        description,
        destructive,
        requires_admin: false,
        params,
        returns,
        output_schema: None,
    }
}
const PAGE_SIZE: &str = "Page size from 1 to the configured maximum, 50 unless changed";
const OWNER_KIND_PARAM: ParamSpec = ParamSpec {
    name: "owner_kind",
    ty: "personal|team",
    required: false,
    description: "Explicit owner scope; defaults to personal",
};
const OWNER_ID_PARAM: ParamSpec = ParamSpec {
    name: "owner_id",
    ty: "string",
    required: false,
    description: "Required with Team ownership",
};
const OWNER_PARAMS: &[ParamSpec] = &[OWNER_KIND_PARAM, OWNER_ID_PARAM];
const FILE_PARAM: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
const LIST_PARAMS: &[ParamSpec] = &[
    documents::FOLDER_PARAM,
    spaces::SPACE_PARAM,
    artifacts::ARTIFACT_PARAM,
    ParamSpec {
        name: "cursor",
        ty: "string",
        required: false,
        description: "Opaque continuation cursor",
    },
    ParamSpec {
        name: "limit",
        ty: "integer",
        required: false,
        description: PAGE_SIZE,
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
const SEARCH_PARAMS: &[ParamSpec] = &[
    documents::FOLDER_PARAM,
    ParamSpec {
        name: "query",
        ty: "string",
        required: true,
        description: "Case-insensitive display-name substring, or words to find with in=content",
    },
    search::IN_PARAM,
    ParamSpec {
        name: "cursor",
        ty: "string",
        required: false,
        description: "Opaque continuation cursor",
    },
    ParamSpec {
        name: "limit",
        ty: "integer",
        required: false,
        description: PAGE_SIZE,
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
const RENAME_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    ParamSpec {
        name: "display_name",
        ty: "string",
        required: true,
        description: "New display filename",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
const GRANT_CREATE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    ParamSpec {
        name: "grantee_principal_id",
        ty: "string",
        required: true,
        description: "The person's principal_id, from stash.recipients",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
const GRANT_LIST_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    ParamSpec {
        name: "cursor",
        ty: "string",
        required: false,
        description: "Opaque continuation cursor",
    },
    ParamSpec {
        name: "limit",
        ty: "integer",
        required: false,
        description: PAGE_SIZE,
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
const GRANT_REVOKE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    ParamSpec {
        name: "grant_id",
        ty: "string",
        required: true,
        description: "Opaque grant ID",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

#[derive(Clone)]
pub(crate) struct FileStashService {
    runtime: Arc<FileStashRuntime>,
    access_runtime: Arc<AccessRuntime>,
    page_limit: usize,
    max_query_bytes: usize,
    reader: Reader,
    /// Whether what it saves was not asked for.
    unasked: bool,
    /// Where notices about landed files go, and the caller's own inbox.
    #[cfg(feature = "gateway")]
    notices: watch::Notices,
}

#[derive(Debug, Serialize)]
pub(crate) struct FileView {
    pub folder: String,
    pub content_type: String,
    pub file_id: String,
    pub uri: String,
    pub display_name: String,
    pub size_bytes: u64,
    pub created_at: i64,
    pub updated_at: i64,
    /// When the file deletes itself; absent for a file that stays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// The agent or task the file is from, for its owner only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_by: Option<String>,
    /// How many older versions the file has; 0 on a file shared with the caller.
    pub version_count: u64,
    /// An excerpt around the first match, on a file found by its content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    /// `base64` when a save got a whole file as base64 text and stored the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub converted_from: Option<&'static str>,
    /// What the saver could do better next time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
    /// Set only by the save that answers with this file; never shown.
    #[serde(skip)]
    pub(crate) saved_content: Option<SavedContent>,
    pub owned: bool,
    /// Same code on every file of one owner, as this caller sees them. It
    /// never says who the owner is.
    pub owner_ref: String,
    /// Changes with each version of its content.
    #[serde(skip)]
    pub(crate) blob_key: String,
    /// Whether agents may find and read it.
    pub agent_access: bool,
    /// Set for an artifact that Labby saved for the caller.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<StashArtifact>,
}
#[derive(Debug, Serialize)]
pub(crate) struct FilePage {
    pub files: Vec<FileView>,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Serialize)]
pub(crate) struct GrantView {
    pub grant_id: String,
    pub file_id: String,
    pub grantee_principal_id: String,
    pub created_at: i64,
}
#[derive(Debug, Serialize)]
pub(crate) struct GrantPage {
    pub grants: Vec<GrantView>,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Serialize)]
pub(crate) struct StatsView {
    pub owned_file_count: u64,
    pub owned_shared_file_count: u64,
    pub owned_committed_bytes: u64,
    pub owned_reserved_bytes: u64,
    /// What counts against the owner's quota, the files' overhead included.
    pub quota_used_bytes: u64,
    pub quota_bytes: u64,
}

impl From<StashFile> for FileView {
    fn from(file: StashFile) -> Self {
        Self {
            uri: file.uri(),
            folder: file.folder,
            content_type: file.content_type,
            file_id: file.file_id,
            display_name: file.display_name,
            size_bytes: file.size_bytes,
            created_at: file.created_at,
            updated_at: file.updated_at,
            expires_at: file.expires_at,
            saved_by: file.saved_by,
            version_count: file.version_count,
            snippet: None,
            converted_from: None,
            hint: None,
            saved_content: None,
            owned: file.owned,
            owner_ref: file.owner_ref,
            blob_key: file.blob_key,
            agent_access: file.agent_access,
            artifact: file.artifact,
        }
    }
}
impl From<StashGrant> for GrantView {
    fn from(g: StashGrant) -> Self {
        Self {
            grant_id: g.grant_id,
            file_id: g.file_id,
            grantee_principal_id: g.grantee_principal_id,
            created_at: g.created_at,
        }
    }
}
impl StatsView {
    fn new(s: StashUsage, quota_bytes: u64) -> Self {
        Self {
            quota_used_bytes: s.charged_bytes(),
            quota_bytes,
            owned_file_count: s.live_files,
            owned_shared_file_count: s.owned_shared_file_count,
            owned_committed_bytes: s.committed_bytes,
            owned_reserved_bytes: s.reserved_bytes,
        }
    }
}

impl FileStashService {
    pub(crate) fn new(
        runtime: Arc<FileStashRuntime>,
        access_runtime: Arc<AccessRuntime>,
        page_limit: usize,
        max_query_bytes: usize,
    ) -> Self {
        Self {
            runtime,
            access_runtime,
            page_limit: page_limit.clamp(1, 200),
            max_query_bytes: max_query_bytes.clamp(1, 1_024),
            reader: Reader::Person,
            unasked: false,
            #[cfg(feature = "gateway")]
            notices: watch::Notices::default(),
        }
    }
    /// The same Stash as agents have it: a file that is off is not there.
    pub(crate) fn for_agents(mut self) -> Self {
        self.reader = Reader::Agent;
        self
    }
    /// The same Stash for a save that nobody asked for, which changes no file
    /// that others can open or that was made to stay.
    #[cfg(any(feature = "gateway", test))]
    pub(crate) fn unasked(mut self) -> Self {
        self.unasked = true;
        self
    }
    /// The same Stash for an agent whose loadout lists its files: the others
    /// are not there.
    pub(crate) fn holding_only(mut self, file_ids: &std::collections::BTreeSet<String>) -> Self {
        self.reader = Reader::loadout(file_ids);
        self
    }
    /// Refuse what a list of files cannot cover: a new file is on no list, so
    /// the agent that saved it, or heard of it, could not open it.
    pub(crate) fn check_loadout(&self, action: &str) -> Result<(), ToolError> {
        let new_files = saves_a_file(action)
            || matches!(action, "stash.upload" | "stash.upload_link" | "stash.watch");
        if new_files && matches!(self.reader, Reader::Loadout(_)) {
            return Err(ToolError::Forbidden {
                message: "this connection holds only the Stash files its loadout lists, so it cannot save or watch for new ones".into(),
                required_scopes: Vec::new(),
            });
        }
        Ok(())
    }
    async fn stores(
        &self,
    ) -> Result<
        (
            crate::file_stash::FileStashStore,
            crate::file_stash::BlobStore,
        ),
        ToolError,
    > {
        Ok((
            self.runtime
                .store()
                .await
                .map_err(|_| service_error("service_unavailable", "File Stash is unavailable"))?,
            self.runtime
                .blob_store()
                .await
                .map_err(|_| service_error("service_unavailable", "File Stash is unavailable"))?,
        ))
    }
    pub(crate) async fn list(
        &self,
        principal: &PrincipalId,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<FilePage, ToolError> {
        self.list_inner(principal, None, cursor, limit, None, None, None)
            .await
    }
    pub(crate) async fn search(
        &self,
        principal: &PrincipalId,
        query: &str,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<FilePage, ToolError> {
        if query.is_empty() || query.len() > self.max_query_bytes {
            return Err(invalid("query"));
        }
        self.list_inner(
            principal,
            Some(search_key(query)),
            cursor,
            limit,
            None,
            None,
            None,
        )
        .await
    }
    pub(crate) async fn list_in_folder(
        &self,
        principal: &PrincipalId,
        query: Option<&str>,
        cursor: Option<&str>,
        limit: Option<usize>,
        folder: Option<&str>,
    ) -> Result<FilePage, ToolError> {
        if let Some(query) = query
            && (query.is_empty() || query.len() > self.max_query_bytes)
        {
            return Err(invalid("query"));
        }
        self.list_inner(
            principal,
            query.map(search_key),
            cursor,
            limit,
            folder,
            None,
            None,
        )
        .await
    }
    async fn list_inner(
        &self,
        principal: &PrincipalId,
        query: Option<String>,
        cursor: Option<&str>,
        limit: Option<usize>,
        folder: Option<&str>,
        artifact_id: Option<&str>,
        in_agents_space: Option<bool>,
    ) -> Result<FilePage, ToolError> {
        let limit = validated_limit(limit, self.page_limit)?;
        let cursor = cursor.map(parse_cursor).transpose()?;
        let (store, _) = self.stores().await?;
        let rows = store
            .list_matching_files(
                principal.as_str().to_owned(),
                cursor,
                limit + 1,
                ListFilter {
                    reader: self.reader.clone(),
                    folder: folder.map(normalize_folder).transpose()?,
                    artifact_id: artifact_id.map(str::to_owned),
                    search: query,
                    in_agents_space,
                },
            )
            .await
            .map_err(map_error)?;
        Ok(file_page(rows, limit))
    }
    pub(crate) async fn stats(&self, principal: &PrincipalId) -> Result<StatsView, ToolError> {
        let (store, _) = self.stores().await?;
        store
            .usage(principal.as_str().to_owned())
            .await
            .map(|usage| StatsView::new(usage, self.runtime.principal_quota_bytes()))
            .map_err(map_error)
    }
    pub(crate) async fn metadata(
        &self,
        principal: &PrincipalId,
        file_id: &str,
    ) -> Result<FileView, ToolError> {
        validate_id(file_id, "file_id")?;
        let (store, _) = self.stores().await?;
        store
            .authorized_file_for(
                principal.as_str().to_owned(),
                file_id.to_owned(),
                self.reader.clone(),
            )
            .await
            .map(Into::into)
            .map_err(map_error)
    }
    pub(crate) async fn rename(
        &self,
        principal: &PrincipalId,
        file_id: &str,
        name: &str,
    ) -> Result<FileView, ToolError> {
        validate_id(file_id, "file_id")?;
        let (name, key) = normalize_name(name)?;
        let (store, _) = self.stores().await?;
        store
            .rename_file(principal.as_str().to_owned(), file_id.to_owned(), name, key)
            .await
            .map(Into::into)
            .map_err(map_error)
    }
    pub(crate) async fn delete(
        &self,
        principal: &PrincipalId,
        file_id: &str,
    ) -> Result<(), ToolError> {
        validate_id(file_id, "file_id")?;
        let (store, blobs) = self.stores().await?;
        let keys = store
            .delete_file(principal.as_str().to_owned(), file_id.to_owned())
            .await
            .map_err(map_error)?;
        blobs.remove_blobs(keys).await;
        Ok(())
    }
    pub(crate) async fn create_grant_validated(
        &self,
        owner: &PrincipalId,
        file_id: &str,
        grantee: &PrincipalId,
    ) -> Result<GrantView, ToolError> {
        validate_id(file_id, "file_id")?;
        let (store, _) = self.stores().await?;
        store
            .create_grant(
                owner.as_str().to_owned(),
                file_id.to_owned(),
                grantee.as_str().to_owned(),
            )
            .await
            .map(Into::into)
            .map_err(map_error)
    }
    pub(crate) async fn revoke_grant(
        &self,
        owner: &PrincipalId,
        file_id: &str,
        grant_id: &str,
    ) -> Result<(), ToolError> {
        validate_id(file_id, "file_id")?;
        validate_id(grant_id, "grant_id")?;
        let (store, _) = self.stores().await?;
        store
            .revoke_grant(
                owner.as_str().to_owned(),
                file_id.to_owned(),
                grant_id.to_owned(),
            )
            .await
            .map_err(map_error)
    }
    pub(crate) async fn grants(
        &self,
        owner: &PrincipalId,
        file_id: &str,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<GrantPage, ToolError> {
        validate_id(file_id, "file_id")?;
        let limit = validated_limit(limit, self.page_limit)?;
        let after = cursor.unwrap_or_default();
        if !after.is_empty() {
            validate_id(after, "cursor")?
        };
        let (store, _) = self.stores().await?;
        if self.reader != Reader::Person {
            self.metadata(owner, file_id).await?;
        }
        let mut rows = store
            .list_grants(
                owner.as_str().to_owned(),
                file_id.to_owned(),
                after.to_owned(),
                limit + 1,
            )
            .await
            .map_err(map_error)?;
        let next_cursor = if rows.len() > limit {
            rows.truncate(limit);
            rows.last().map(|g| g.grant_id.clone())
        } else {
            None
        };
        Ok(GrantPage {
            grants: rows.into_iter().map(Into::into).collect(),
            next_cursor,
        })
    }
    pub(crate) async fn reserve_upload(
        &self,
        owner: &PrincipalId,
        name: &str,
        bytes: u64,
    ) -> Result<(UploadReservation, UploadAdmission), ToolError> {
        let (name, key) = normalize_name(name)?;
        let (_, blobs) = self.stores().await?;
        blobs
            .reserve(owner, name, key, bytes)
            .await
            .map_err(map_error)
    }
    pub(crate) async fn finalize_upload<R: AsyncRead + Unpin>(
        &self,
        reservation: UploadReservation,
        admission: UploadAdmission,
        reader: R,
        cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        let (_, blobs) = self.stores().await?;
        blobs
            .write_reserved(reservation, admission, reader, cancel)
            .await
            .map_err(map_error)
    }
    pub(crate) async fn open_download(
        &self,
        principal: &PrincipalId,
        file_id: &str,
        mcp: bool,
    ) -> Result<(FileView, OpenedBlob), ToolError> {
        self.open_version(principal, file_id, None, mcp).await
    }
    /// Open a file, or one of its owner's older versions of it.
    pub(crate) async fn open_version(
        &self,
        principal: &PrincipalId,
        file_id: &str,
        version: Option<i64>,
        mcp: bool,
    ) -> Result<(FileView, OpenedBlob), ToolError> {
        self.open_as(principal, file_id, version, mcp, principal.as_str())
            .await
    }
    /// `counted_as` is whose downloads this one counts among.
    async fn open_as(
        &self,
        principal: &PrincipalId,
        file_id: &str,
        version: Option<i64>,
        mcp: bool,
        counted_as: &str,
    ) -> Result<(FileView, OpenedBlob), ToolError> {
        validate_id(file_id, "file_id")?;
        let (store, blobs) = self.stores().await?;
        let mut file = store
            .authorized_file_for(
                principal.as_str().to_owned(),
                file_id.to_owned(),
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?;
        if let Some(version) = version {
            let known = store
                .versions(
                    principal.as_str().to_owned(),
                    file_id.to_owned(),
                    self.reader.clone(),
                )
                .await
                .map_err(map_error)?;
            let found = known.into_iter().find(|one| one.version == version);
            let found = found.ok_or_else(|| map_error(FileStashStoreError::NotFound))?;
            file.blob_key = found.blob_key;
            file.size_bytes = found.size_bytes;
            file.content_type = found.content_type;
        }
        let opened = blobs
            .open_blob_as(counted_as, &file.blob_key, file.size_bytes, mcp)
            .await
            .map_err(map_error)?;
        // Authorization after the regular-file handle is open is the
        // linearization point. If revoke/delete won, this second read denies
        // and `opened` is dropped; otherwise the snapshot may finish.
        store
            .authorized_file_for(
                principal.as_str().to_owned(),
                file_id.to_owned(),
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?;
        // What describes the opened bytes: a new version can be there by now.
        Ok((file.into(), opened))
    }
}

/// Capability each Stash action requires against its selected owner scope.
/// Every surface must consult this table instead of keeping its own copy so a
/// new action cannot authorize at different levels on different transports.
pub(crate) fn required_capability(action: &str) -> Option<labby_primitives::access::Capability> {
    use labby_primitives::access::Capability;
    Some(match action {
        "stash.list"
        | "stash.search"
        | "stash.stats"
        | "stash.metadata"
        | "stash.download"
        | "stash.resources.read"
        | "stash.read_text"
        | "stash.view"
        | "stash.versions"
        | "stash.compare"
        | "stash.watch"
        | "stash.folders"
        | "stash.download_link" => Capability::ScopeRead,
        "stash.upload" | "stash.save_text" | "stash.save_file" | "stash.upload_link" => {
            Capability::ScopeCreate
        }
        "stash.delete" => Capability::ScopeDelete,
        "stash.rename"
        | "stash.move"
        | "stash.set_agent_access"
        | "stash.restore_version"
        | "stash.grants.create"
        | "stash.grants.list"
        | "stash.grants.revoke"
        | "stash.public_links.create"
        | "stash.public_links.list"
        | "stash.public_links.revoke" => Capability::ScopeManage,
        // It tells who uses this Labby, also those who shared nothing.
        "stash.recipients" => Capability::PlatformManage,
        _ => return None,
    })
}

/// Whether `action` stores a file and answers with it, so that adapters let it
/// finish, or undo it, after the caller has gone.
pub(crate) fn saves_a_file(action: &str) -> bool {
    matches!(action, "stash.save_text" | "stash.save_file")
}

pub(crate) fn unix_millis() -> Result<u64, ToolError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "service_unavailable".to_owned(),
            message: "File Stash operation failed".to_owned(),
        })
}

pub(crate) fn map_principal_resolution(
    error: crate::access::FileStashPrincipalResolutionError,
) -> ToolError {
    use crate::access::FileStashPrincipalResolutionError as E;
    match error {
        // Setup is a deterministic operator gate, not a transient outage.
        // Reuse the shared mapping, including its safe recovery guidance.
        E::Runtime(error) => crate::dispatch::access_errors::map_runtime_error("stash", error),
        E::IdentityUnavailable | E::StoreUnavailable => ToolError::Sdk {
            sdk_kind: if matches!(error, E::IdentityUnavailable) {
                "not_found"
            } else {
                "service_unavailable"
            }
            .to_owned(),
            message: "File Stash operation failed".to_owned(),
        },
    }
}

/// Turn a caller-supplied owner selection into a typed scope. The selection
/// chooses a scope only; `authorize_owner` decides whether the verified caller
/// may act in it. Personal remains the default and always resolves to the
/// caller's own durable principal.
pub(crate) async fn selected_owner(
    runtime: &AccessRuntime,
    identity: &labby_auth::VerifiedIdentity,
    kind: Option<&str>,
    owner_id: Option<&str>,
) -> Result<labby_primitives::access::OwnerScope, ToolError> {
    use labby_primitives::access::{OwnerScope, PrincipalId, TeamId};
    let invalid = |param: &str| ToolError::InvalidParam {
        param: param.to_owned(),
        message: "invalid File Stash owner selection".to_owned(),
    };
    match kind {
        None | Some("personal") => {
            if owner_id.is_some() {
                return Err(invalid("owner_id"));
            }
            let principal = runtime
                .resolve_file_stash_principal(identity.clone())
                .await
                .map_err(map_principal_resolution)?;
            Ok(OwnerScope::Personal(
                PrincipalId::new(principal.as_str()).map_err(|_| invalid("owner_kind"))?,
            ))
        }
        Some("team") => Ok(OwnerScope::Team(
            TeamId::new(owner_id.ok_or_else(|| invalid("owner_id"))?)
                .map_err(|_| invalid("owner_id"))?,
        )),
        Some(_) => Err(invalid("owner_kind")),
    }
}

/// Authorize the verified caller for `action` inside the selected owner scope.
/// Shared by the HTTP and MCP adapters so both surfaces derive the same
/// capability, ceiling, and lease semantics.
pub(crate) async fn authorize_owner(
    runtime: &AccessRuntime,
    identity: labby_auth::VerifiedIdentity,
    ceiling: crate::access::AuthorityCeiling,
    kind: Option<&str>,
    owner_id: Option<&str>,
    action: &str,
) -> Result<crate::access::FileStashOwnerAuthorization, ToolError> {
    let Some(capability) = required_capability(action) else {
        require_known_action("stash", ACTIONS, action)?;
        return Err(invalid("action"));
    };
    let owner = selected_owner(runtime, &identity, kind, owner_id).await?;
    runtime
        .authorize_file_stash_owner(identity, ceiling, owner, action, capability, unix_millis()?)
        .await
        .map_err(map_principal_resolution)
}

/// Ask [`authorize_owner`] the same again at any later time.
#[cfg(feature = "gateway")]
pub(crate) fn still_allowed(
    runtime: &Arc<AccessRuntime>,
    identity: labby_auth::VerifiedIdentity,
    ceiling: crate::access::AuthorityCeiling,
    kind: Option<&str>,
    owner_id: Option<&str>,
    action: &'static str,
) -> crate::file_stash::StillAllowed {
    let (runtime, kind, owner_id) = (
        Arc::clone(runtime),
        kind.map(str::to_owned),
        owner_id.map(str::to_owned),
    );
    Arc::new(move || {
        let (runtime, identity, ceiling) =
            (Arc::clone(&runtime), identity.clone(), ceiling.clone());
        let (kind, owner_id) = (kind.clone(), owner_id.clone());
        Box::pin(async move {
            authorize_owner(
                &runtime,
                identity,
                ceiling,
                kind.as_deref(),
                owner_id.as_deref(),
                action,
            )
            .await
            .is_ok()
        })
    })
}

pub(crate) async fn dispatch_for_principal(
    service: &FileStashService,
    principal: &PrincipalId,
    surface: &'static str,
    action: &str,
    params: Value,
    validated_grantee: Option<&PrincipalId>,
) -> Result<Value, ToolError> {
    let mut saved = None;
    dispatch_noting_save(
        service,
        principal,
        surface,
        action,
        params,
        validated_grantee,
        &mut saved,
    )
    .await
}

/// Like [`dispatch_for_principal`]; a save also notes in `saved` which stored
/// content is its own, so that exactly that can be taken back.
async fn dispatch_noting_save(
    service: &FileStashService,
    principal: &PrincipalId,
    surface: &'static str,
    action: &str,
    params: Value,
    validated_grantee: Option<&PrincipalId>,
    saved: &mut Option<SavedContent>,
) -> Result<Value, ToolError> {
    let object = params.as_object();
    let string = |name: &str| {
        object
            .and_then(|value| value.get(name))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::MissingParam {
                message: format!("missing required parameter `{name}`"),
                param: name.to_owned(),
            })
    };
    let optional_string = |name: &str| {
        object
            .and_then(|value| value.get(name))
            .map(|value| value.as_str().ok_or_else(|| invalid(name)))
            .transpose()
    };
    let optional_number = |name: &str| {
        object
            .and_then(|value| value.get(name))
            .map(|value| value.as_u64().ok_or_else(|| invalid(name)))
            .transpose()
    };
    let optional_flag = |name: &str| {
        object
            .and_then(|value| value.get(name))
            .map(|value| value.as_bool().ok_or_else(|| invalid(name)))
            .transpose()
    };
    let optional_limit = || {
        optional_number("limit")?
            .map(|value| usize::try_from(value).map_err(|_| invalid("limit")))
            .transpose()
    };
    // How a save files what it stores; the save itself finds the type.
    let filing = || {
        Ok::<_, ToolError>(crate::file_stash::UploadMetadata {
            folder: optional_string("folder")?.unwrap_or_default().to_owned(),
            content_type: String::new(),
            retain_seconds: lifetime(optional_number("expires_in_seconds")?, "expires_in_seconds")?,
            saved_by: saver(optional_string("saved_by")?, None)?,
            replace: optional_flag("replace")?
                // Saving a name again is how an agent revises a file, and what
                // the file held stays as an older version, so nothing is lost.
                .unwrap_or(true),
        })
    };
    // Observation belongs to the transport adapter. MCP's generic tool
    // dispatcher already emits one terminal dispatch event after formatting
    // and notification delivery, while HTTP must also include adapter-level
    // validation and response mapping in its elapsed time. Logging here would
    // therefore be both premature and a duplicate for MCP calls.
    let value = match action {
        "stash.save_text" => {
            let file = service
                .save_given_text(
                    principal,
                    string("filename")?,
                    string("content")?,
                    optional_string("format")?,
                    optional_flag("keep_base64")?.unwrap_or(false),
                    filing()?,
                )
                .await?;
            *saved = file.saved_content.clone();
            serde_json::to_value(file)
        }
        "stash.save_file" => {
            if object.is_some_and(|params| params.contains_key("artifact")) {
                // The MCP adapter replaces an artifact it could open with data.
                return Err(invalid_because(
                    "artifact",
                    "an artifact can be saved only from inside Code Mode; give data instead, or use stash.upload_link",
                ));
            }
            let file = service
                .save_file(
                    principal,
                    string("filename")?,
                    string("data")?,
                    optional_string("content_type")?,
                    filing()?,
                )
                .await?;
            *saved = file.saved_content.clone();
            serde_json::to_value(file)
        }
        "stash.upload_link" => serde_json::to_value(
            service
                .upload_link(
                    principal,
                    string("filename")?,
                    optional_string("content_type")?,
                    filing()?,
                    optional_number("max_bytes")?,
                    optional_number("valid_for_seconds")?,
                )
                .await?,
        ),
        "stash.download_link" => serde_json::to_value(
            service
                .download_link(
                    principal,
                    string("file_id")?,
                    optional_number("valid_for_seconds")?,
                )
                .await?,
        ),
        "stash.view" => serde_json::to_value(service.view(principal, string("file_id")?).await?),
        "stash.compare" => serde_json::to_value(
            service
                .compare(
                    principal,
                    string("file_id")?,
                    string("other_file_id")?,
                    // Only MCP can hand pictures to an agent as pictures.
                    surface == "mcp",
                )
                .await?,
        ),
        "stash.watch" => serde_json::to_value(service.watch(
            principal,
            string("folder")?,
            optional_number("valid_for_seconds")?,
        )?),
        "stash.read_text" => serde_json::to_value(
            service
                .read_text(principal, string("uri")?, optional_string("cursor")?)
                .await?,
        ),
        "stash.folders" => serde_json::to_value(
            service
                .folders(principal, optional_string("cursor")?, optional_limit()?)
                .await?,
        ),
        "stash.move" => serde_json::to_value(
            service
                .move_file(principal, string("file_id")?, string("folder")?)
                .await?,
        ),
        "stash.versions" => {
            serde_json::to_value(service.versions(principal, string("file_id")?).await?)
        }
        "stash.list" => serde_json::to_value(
            service
                .list_inner(
                    principal,
                    None,
                    optional_string("cursor")?,
                    optional_limit()?,
                    optional_string("folder")?,
                    optional_string("artifact_id")?,
                    in_agents_space(optional_string("space")?)?,
                )
                .await?,
        ),
        "stash.search" => serde_json::to_value(
            service
                .search_in_folder(
                    principal,
                    string("query")?,
                    SearchIn::parse(optional_string("in")?)?,
                    optional_string("cursor")?,
                    optional_limit()?,
                    optional_string("folder")?,
                )
                .await?,
        ),
        "stash.stats" => serde_json::to_value(service.stats(principal).await?),
        "stash.metadata" => {
            serde_json::to_value(service.metadata(principal, string("file_id")?).await?)
        }
        "stash.public_links.list" => serde_json::to_value(serde_json::json!({
            "links": service
                .public_links(principal, optional_string("file_id")?)
                .await?,
        })),
        "stash.rename" => serde_json::to_value(
            service
                .rename(principal, string("file_id")?, string("display_name")?)
                .await?,
        ),
        "stash.restore_version" => serde_json::to_value(
            service
                .restore_version(
                    principal,
                    string("file_id")?,
                    versions::version_param(&params)?,
                )
                .await?,
        ),
        "stash.recipients" => serde_json::to_value(serde_json::json!({
            "recipients": service
                .recipients(principal, string("query")?)
                .await?,
        })),
        "stash.grants.create" => serde_json::to_value(
            service
                .create_grant_validated(
                    principal,
                    string("file_id")?,
                    validated_grantee
                        .ok_or_else(|| service_error("not_found", "File Stash operation failed"))?,
                )
                .await?,
        ),
        "stash.grants.list" => serde_json::to_value(
            service
                .grants(
                    principal,
                    string("file_id")?,
                    optional_string("cursor")?,
                    optional_limit()?,
                )
                .await?,
        ),
        "stash.grants.revoke" => {
            service
                .revoke_grant(principal, string("file_id")?, string("grant_id")?)
                .await?;
            Ok(serde_json::json!({"revoked": true}))
        }
        _ => {
            return Err(ToolError::UnknownAction {
                message: format!("unknown File Stash action `{action}`"),
                valid: ACTIONS.iter().map(|item| item.name.to_owned()).collect(),
                hint: None,
            });
        }
    };
    value.map_err(|_| service_error("internal_error", "File Stash response failed"))
}

fn mutation_task_failed() -> ToolError {
    service_error(
        "service_unavailable",
        "File Stash mutation task failed; check Stash before retrying",
    )
}

const AUTHORITY_GATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

async fn check_final_authority<G>(
    check: impl Future<Output = Result<G, ToolError>>,
) -> Result<G, ToolError> {
    tokio::time::timeout(AUTHORITY_GATE_TIMEOUT, check)
        .await
        .map_err(|_| service_error("busy", "File Stash authority check timed out"))?
}

/// [`dispatch_checked`], with the address that opens it beside each file.
pub(crate) async fn dispatch_with_final_check<G: Send + 'static>(
    service: &FileStashService,
    principal: &PrincipalId,
    surface: &'static str,
    action: &str,
    params: Value,
    validated_grantee: Option<&PrincipalId>,
    check: impl Future<Output = Result<G, ToolError>> + Send + 'static,
) -> Result<Value, ToolError> {
    dispatch_checked(
        service,
        principal,
        surface,
        action,
        params,
        validated_grantee,
        check,
    )
    .await
    .map(|answer| service.with_addresses(principal, answer))
}

/// Keep metadata unpublished until current authority passes its commit gate.
/// The owned task retains caller/recipient leases and completes rollback or
/// delete reclamation even after its awaiting transport request disappears.
async fn dispatch_checked<G: Send + 'static>(
    service: &FileStashService,
    principal: &PrincipalId,
    surface: &'static str,
    action: &str,
    params: Value,
    validated_grantee: Option<&PrincipalId>,
    check: impl Future<Output = Result<G, ToolError>> + Send + 'static,
) -> Result<Value, ToolError> {
    if action == "stash.delete" {
        let service = service.clone();
        let owner = principal.clone();
        return tokio::spawn(async move {
            let files = service.files_to_delete(&owner, &params).await?;
            let exact = confirm::revision_wanted(&params)?.is_some();
            let (store, blobs) = service.stores().await?;
            let runtime = tokio::runtime::Handle::current();
            let ids: Vec<(String, Option<String>)> = files
                .into_iter()
                .map(|file| (file.file_id, exact.then_some(file.blob_key)))
                .collect();
            // Older copies go too, so the blobs outnumber the files.
            let count = ids.len();
            let deleted = store
                .delete_files_checked(
                    owner.as_str().to_owned(),
                    ids,
                    service.reader.clone(),
                    move || runtime.block_on(check_final_authority(check)),
                )
                .await
                .map_err(|error| match error {
                    FileStashStoreError::Conflict => confirm::changed_since(),
                    error => map_error(error),
                })??;
            // Reclaim only after the authorized database commit. A denied
            // delete leaves both metadata and bytes untouched.
            blobs.remove_blobs(deleted).await;
            Ok(serde_json::json!({"deleted": true, "deleted_count": count}))
        })
        .await
        .map_err(|_| mutation_task_failed())?;
    }
    if matches!(
        action,
        "stash.move"
            | "stash.rename"
            | "stash.set_agent_access"
            | "stash.restore_version"
            | "stash.grants.create"
            | "stash.grants.revoke"
            | "stash.public_links.create"
            | "stash.public_links.revoke"
    ) {
        use crate::file_stash::{MetadataMutation, MetadataReceipt};
        let file_id = require_str(&params, "file_id")?.to_owned();
        validate_id(&file_id, "file_id")?;
        let mutation = match action {
            "stash.move" => MetadataMutation::Move {
                folder: normalize_folder(require_str(&params, "folder")?)?,
            },
            "stash.rename" => {
                let (display_name, collision_key) =
                    normalize_name(require_str(&params, "display_name")?)?;
                MetadataMutation::Rename {
                    display_name,
                    collision_key,
                }
            }
            "stash.set_agent_access" => MetadataMutation::SetAgentAccess {
                allowed: params
                    .get("allowed")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| invalid("allowed"))?,
            },
            "stash.restore_version" => MetadataMutation::RestoreVersion {
                version: versions::version_param(&params)?,
            },
            "stash.grants.create" => MetadataMutation::CreateGrant {
                grantee: validated_grantee
                    .ok_or_else(|| service_error("not_found", "File Stash operation failed"))?
                    .as_str()
                    .to_owned(),
            },
            "stash.public_links.create" => MetadataMutation::CreatePublicLink {
                link: Box::new(service.new_public_link(principal, &params).await?),
            },
            "stash.public_links.revoke" => {
                let link_id = require_str(&params, "link_id")?.to_owned();
                validate_id(&link_id, "link_id")?;
                MetadataMutation::RevokePublicLink { link_id }
            }
            "stash.grants.revoke" => {
                let grant_id = require_str(&params, "grant_id")?.to_owned();
                validate_id(&grant_id, "grant_id")?;
                MetadataMutation::RevokeGrant { grant_id }
            }
            _ => return Err(invalid("action")),
        };
        let service = service.clone();
        let owner = principal.as_str().to_owned();
        let restores = action == "stash.restore_version";
        let watched = principal.clone();
        let moves = action == "stash.move";
        return tokio::spawn(async move {
            let (store, _) = service.stores().await?;
            let runtime = tokio::runtime::Handle::current();
            let moved_from = if moves {
                service.folder_before_move(&watched, &file_id).await
            } else {
                None
            };
            let landed = moves.then(|| file_id.clone());
            let receipt = store
                .mutate_metadata_checked(
                    owner,
                    file_id,
                    service.reader.clone(),
                    mutation,
                    move || runtime.block_on(check_final_authority(check)),
                )
                .await
                .map_err(map_error)??;
            if let (true, MetadataReceipt::File(file)) = (restores, &receipt) {
                service.reindex_text(file).await;
            }
            // The move is committed and stays; tell whoever watches where it went.
            if let Some(file_id) = landed {
                service.announce_moved(&watched, &file_id, moved_from);
            }
            match receipt {
                MetadataReceipt::File(file) => serde_json::to_value(FileView::from(*file)),
                MetadataReceipt::Grant(grant) => serde_json::to_value(GrantView::from(grant)),
                MetadataReceipt::PublicLink(link) => {
                    serde_json::to_value(service.public_link_view(*link)?)
                }
                MetadataReceipt::Revoked => Ok(serde_json::json!({"revoked":true})),
            }
            .map_err(|_| service_error("internal_error", "File Stash response failed"))
        })
        .await
        .map_err(|_| mutation_task_failed())?;
    }
    if action == "stash.watch" {
        // A watch changes nothing that is stored, so there is nothing to undo:
        // authority is checked first, and a refused caller leaves no watch.
        check_final_authority(check).await?;
        return dispatch_for_principal(
            service,
            principal,
            surface,
            action,
            params,
            validated_grantee,
        )
        .await;
    }
    let mut saved = None;
    let response = dispatch_noting_save(
        service,
        principal,
        surface,
        action,
        params,
        validated_grantee,
        &mut saved,
    )
    .await?;
    if let Err(error) = check_final_authority(check).await {
        // A link made meanwhile needs no undoing: its address was never given
        // out, and it runs out by itself.
        if saves_a_file(action) {
            let saved = saved.ok_or_else(|| {
                service_error("integrity_error", "Context save receipt is unavailable")
            })?;
            service.undo_save(principal, &saved).await?;
        }
        return Err(error);
    }
    // The save passed its last check and stays; tell whoever watches its folder.
    if saves_a_file(action)
        && let Some(file_id) = response.get("file_id").and_then(Value::as_str)
    {
        service.announce_landed(principal, file_id);
    }
    Ok(response)
}

/// What each group of actions is for, and the actions in it. Every action is in
/// one of them.
const GROUPS: &[(&str, &[&str])] = &[
    (
        "Put a file in",
        &["stash.upload_link", "stash.save_text", "stash.save_file"],
    ),
    (
        "Find files",
        &[
            "stash.list",
            "stash.search",
            "stash.folders",
            "stash.metadata",
            "stash.stats",
            "stash.watch",
        ],
    ),
    (
        "Open a file",
        &[
            "stash.read_text",
            "stash.view",
            "stash.compare",
            "stash.download_link",
        ],
    ),
    (
        "Share a file",
        &[
            "stash.public_links.create",
            "stash.public_links.list",
            "stash.public_links.revoke",
            "stash.recipients",
            "stash.grants.create",
            "stash.grants.list",
            "stash.grants.revoke",
        ],
    ),
    (
        "Look after files",
        &[
            "stash.move",
            "stash.rename",
            "stash.versions",
            "stash.restore_version",
            "stash.set_agent_access",
            "stash.delete",
        ],
    ),
];

/// The actions, with the groups they belong to first.
fn help() -> Value {
    let groups: Vec<Value> = GROUPS
        .iter()
        .map(|(group, actions)| serde_json::json!({"group": group, "actions": actions}))
        .collect();
    let mut help = help_payload("stash", ACTIONS);
    help["groups"] = groups.into();
    help
}

/// Context-free entrypoint used by catalog machinery. Caller-bound actions are
/// deliberately unavailable here and are routed by the MCP/HTTP adapters only
/// after they resolve an AccessStore principal.
pub(crate) async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help()),
        "schema" => action_schema(ACTIONS, require_str(&params, "action")?),
        _ => require_known_action("stash", ACTIONS, action).and(Err(ToolError::Forbidden {
            message: "File Stash requires a resolved caller identity".to_owned(),
            required_scopes: vec![
                "lab:read".to_owned(),
                "lab".to_owned(),
                "lab:admin".to_owned(),
            ],
        })),
    }
}

fn validated_limit(limit: Option<usize>, max: usize) -> Result<usize, ToolError> {
    let n = limit.unwrap_or(max);
    if n == 0 || n > max {
        Err(invalid_because("limit", format!("must be from 1 to {max}")))
    } else {
        Ok(n)
    }
}
fn validate_id(value: &str, param: &str) -> Result<(), ToolError> {
    if value.len() == 26 && value.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(())
    } else {
        Err(invalid(param))
    }
}
fn normalize_name(raw: &str) -> Result<(String, String), ToolError> {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = leaf.nfc().collect();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 255
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '\0'))
    {
        return Err(invalid("display_name"));
    }
    let key = search_key(&name);
    Ok((name, key))
}

pub(crate) fn parse_stash_uri(uri: &str) -> Result<String, ToolError> {
    const PREFIX: &str = "stash://me/files/";
    let Some(file_id) = uri.strip_prefix(PREFIX) else {
        return Err(invalid("uri"));
    };
    validate_id(file_id, "uri")?;
    let parsed = ulid::Ulid::from_string(file_id).map_err(|_| invalid("uri"))?;
    if parsed.to_string() != file_id {
        return Err(invalid("uri"));
    }
    Ok(file_id.to_owned())
}
fn cursor_for(f: &StashFile) -> String {
    format!("{}.{}", f.created_at, f.file_id)
}
/// One page of `rows`, which hold one more than `limit` when there is a next.
fn file_page(mut rows: Vec<StashFile>, limit: usize) -> FilePage {
    let next_cursor = if rows.len() > limit {
        rows.truncate(limit);
        rows.last().map(cursor_for)
    } else {
        None
    };
    FilePage {
        files: rows.into_iter().map(Into::into).collect(),
        next_cursor,
    }
}
fn parse_cursor(raw: &str) -> Result<StashCursor, ToolError> {
    let Some((created, id)) = raw.split_once('.') else {
        return Err(invalid("cursor"));
    };
    validate_id(id, "cursor")?;
    Ok(StashCursor {
        created_at: created.parse().map_err(|_| invalid("cursor"))?,
        id: id.to_owned(),
    })
}
fn invalid(param: &str) -> ToolError {
    invalid_because(param, "invalid File Stash parameter")
}
fn invalid_because(param: &str, message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        param: param.to_owned(),
        message: message.into(),
    }
}
fn service_error(kind: &str, message: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message: message.to_owned(),
    }
}
fn map_error(error: FileStashStoreError) -> ToolError {
    let kind = match error {
        FileStashStoreError::DiskLow => {
            return service_error(
                "quota_exceeded",
                "Not stored: the disk that holds the Stash is almost full. Free space on it, or delete files from the Stash",
            );
        }
        FileStashStoreError::NotFound => "not_found",
        FileStashStoreError::Conflict => "conflict",
        FileStashStoreError::QuotaExceeded => "quota_exceeded",
        FileStashStoreError::LengthMismatch => "invalid_param",
        FileStashStoreError::Busy => "busy",
        FileStashStoreError::Integrity
        | FileStashStoreError::Corrupt
        | FileStashStoreError::BackupMismatch => "integrity_error",
        FileStashStoreError::NewerSchema(_) | FileStashStoreError::Unavailable => {
            "service_unavailable"
        }
    };
    service_error(kind, "File Stash operation failed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::prelude::*;
    #[test]
    fn action_metadata_classifies_only_delete_as_destructive() {
        assert_eq!(
            ACTIONS
                .iter()
                .filter(|a| a.destructive)
                .map(|a| a.name)
                .collect::<Vec<_>>(),
            vec!["stash.delete"]
        )
    }

    #[test]
    fn transfer_length_mismatch_is_not_reported_as_quota_exhaustion() {
        assert_eq!(
            map_error(FileStashStoreError::LengthMismatch).kind(),
            "invalid_param"
        );
        assert_eq!(
            map_error(FileStashStoreError::QuotaExceeded).kind(),
            "quota_exceeded"
        );
    }
    #[test]
    fn canonical_uri_is_id_based() {
        let f = StashFile {
            folder: String::new(),
            content_type: "application/octet-stream".into(),
            file_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
            display_name: "a".into(),
            size_bytes: 1,
            blob_key: "x".into(),
            created_at: 1,
            updated_at: 1,
            expires_at: None,
            saved_by: None,
            version_count: 0,
            owned: true,
            owner_ref: "owner".into(),
            agent_access: true,
            artifact: None,
        };
        assert_eq!(f.uri(), "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV")
    }
    #[test]
    fn filenames_are_leaf_normalized() {
        assert_eq!(
            normalize_name(r"C:\\fakepath\\Report.txt").unwrap().0,
            "Report.txt"
        );
        assert!(normalize_name("../").is_err())
    }
    #[test]
    fn search_keys_are_unicode_normalized_and_case_folded_for_accents() {
        assert_eq!(search_key("CAFÉ"), search_key("cafe\u{301}"));
        assert_eq!(search_key("Straße"), search_key("STRASSE"));
        assert_eq!(search_key("ΟΣ"), search_key("ος"));
        assert_eq!(search_key("ΟΣ"), search_key("οσ"));
    }
    #[tokio::test]
    async fn search_honors_the_configured_query_byte_limit() {
        let service = FileStashService::new(
            Arc::new(FileStashRuntime::blocked()),
            Arc::new(AccessRuntime::blocked_unavailable()),
            50,
            4,
        );
        let principal = PrincipalId::for_test("principal");
        assert!(matches!(
            service.search(&principal, "12345", None, None).await,
            Err(ToolError::InvalidParam { .. })
        ));
        assert_eq!(
            service
                .search(&principal, "1234", None, None)
                .await
                .unwrap_err()
                .kind(),
            "service_unavailable"
        );
    }

    #[tokio::test]
    async fn operation_event_is_structured_and_does_not_log_sensitive_params() {
        let _lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let logs = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_ansi(false)
                .without_time()
                .with_writer(logs.clone()),
        );
        let dispatch = tracing::Dispatch::new(subscriber);
        let service = FileStashService::new(
            Arc::new(FileStashRuntime::blocked()),
            Arc::new(AccessRuntime::blocked_unavailable()),
            50,
            128,
        );
        let principal = PrincipalId::for_test("principal-secret");
        let secret_name = "payroll-secret-name.txt";
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        crate::test_support::rebuild_tracing_interest_cache();
        let request = tracing::info_span!("http.request", request_id = "request-correlation-123");
        let _request = request.enter();
        let result = observe_result(
            "mcp",
            "stash.rename",
            Some("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            None,
            None,
            false,
            dispatch_for_principal(
                &service,
                &principal,
                "mcp",
                "stash.rename",
                serde_json::json!({"file_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","display_name":secret_name}),
                None,
            ),
        )
        .await;
        assert!(result.is_err());
        let output = crate::test_support::captured_logs(&logs);
        assert!(output.contains("\"surface\":\"mcp\""));
        assert!(output.contains("\"service\":\"stash\""));
        assert!(output.contains("\"action\":\"stash.rename\""));
        assert!(output.contains("\"result\":\"error\""));
        assert!(output.contains("\"elapsed_ms\":"));
        assert!(output.contains("\"kind\":\"service_unavailable\""));
        assert!(output.contains("request-correlation-123"));
        assert!(output.contains("\"object_id\":\"01ARZ3NDEKTSV4RRFFQ69G5FAV\""));
        assert!(output.contains("\"destructive\":false"));
        assert!(!output.contains(secret_name));
        assert!(!output.contains("principal-secret"));
    }
    #[test]
    fn stash_uri_parser_accepts_only_the_canonical_shape() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert_eq!(
            parse_stash_uri(&format!("stash://me/files/{id}")).unwrap(),
            id
        );
        for invalid_uri in [
            "http://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "stash://you/files/01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "stash://me/file/01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV/extra",
            "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV?q=1",
            "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV#fragment",
            "stash://me/files/01arz3ndektsv4rrffq69g5fav",
        ] {
            assert!(parse_stash_uri(invalid_uri).is_err(), "{invalid_uri}");
        }
    }
}
