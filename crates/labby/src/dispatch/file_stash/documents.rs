//! Passive context documents and virtual folders over the canonical Stash store.

use super::*;
use crate::file_stash::{UploadMetadata, is_temp_folder};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt as _;

pub(crate) const MAX_DOCUMENT_BYTES: usize = 512 * 1024;
const TEXT_CHUNK_BYTES: usize = 16 * 1024;

pub(crate) const FOLDER_PARAM: ParamSpec = ParamSpec {
    name: "folder",
    ty: "string",
    required: false,
    description: "Virtual folder, such as dinglebear-ai/labby; empty selects Unfiled",
};
pub(crate) const SAVE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "filename",
        ty: "string",
        required: true,
        description: "Display filename; existing names in the same folder conflict",
    },
    ParamSpec {
        name: "content",
        ty: "string",
        required: true,
        description: "Exact UTF-8 document, at most 512 KiB",
    },
    ParamSpec {
        name: "format",
        ty: "markdown|text",
        required: false,
        description: "Document format; defaults to markdown",
    },
    FOLDER_PARAM,
    files::EXPIRES_IN_PARAM,
    files::SAVED_BY_PARAM,
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
pub(crate) const READ_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "uri",
        ty: "string",
        required: true,
        description: "Stable stash://me/files/{id} resource URI",
    },
    ParamSpec {
        name: "cursor",
        ty: "string",
        required: false,
        description: "Continuation from the preceding text read",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
pub(crate) const MOVE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque file ID; moving preserves its resource URI",
    },
    ParamSpec {
        name: "folder",
        ty: "string",
        required: true,
        description: "Destination virtual folder; empty moves to Unfiled. A file moved out of a temp folder is kept",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
pub(crate) const FOLDERS_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "cursor",
        ty: "string",
        required: false,
        description: "Folder continuation from the preceding folder page",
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

#[derive(Serialize)]
pub(crate) struct FolderView {
    pub folder: String,
    pub file_count: u64,
}
#[derive(Serialize)]
pub(crate) struct FolderPage {
    pub folders: Vec<FolderView>,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Serialize)]
pub(crate) struct TextPage {
    pub file: FileView,
    pub content: String,
    pub next_cursor: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TextCursor {
    file_id: String,
    offset: usize,
}

/// Whether a stored type marks a UTF-8 document that `stash.read_text` reads.
pub(super) fn is_document_type(content_type: &str) -> bool {
    matches!(content_type, "text/markdown" | "text/plain")
}

/// Folder paths are display metadata, never filesystem paths or URI segments.
pub(crate) fn normalize_folder(raw: &str) -> Result<String, ToolError> {
    let folder: String = raw.nfc().collect();
    if folder.len() > 1024
        || folder.chars().any(|c| c.is_control() || c == '\\')
        || (!folder.is_empty()
            && folder
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == ".." || part.len() > 255))
    {
        return Err(invalid("folder"));
    }
    Ok(folder)
}

impl FileStashService {
    pub(crate) async fn reserve_document_upload(
        &self,
        principal: &PrincipalId,
        name: &str,
        bytes: u64,
        mut metadata: UploadMetadata,
    ) -> Result<(UploadReservation, UploadAdmission), ToolError> {
        metadata.folder = normalize_folder(&metadata.folder)?;
        if metadata.retain_seconds.is_none() && is_temp_folder(&metadata.folder) {
            metadata.retain_seconds = Some(files::TEMP_FOLDER_SECONDS);
        }
        let (name, key) = normalize_name(name)?;
        let key = if metadata.folder.is_empty() {
            key
        } else {
            format!("{}/{key}", metadata.folder)
        };
        let (store, blobs) = self.stores().await?;
        let (reservation, admission) = blobs
            .reserve(principal, name, key, bytes)
            .await
            .map_err(map_error)?;
        if let Err(error) = store
            .set_upload_metadata(reservation.upload_id.clone(), metadata)
            .await
        {
            // No bytes have been published, and the admission guard still owns
            // this reservation. A failed cancellation remains recoverable.
            let _ = store.cancel_upload(reservation.upload_id.clone()).await;
            return Err(map_error(error));
        }
        Ok((reservation, admission))
    }

    pub(crate) async fn save_text(
        &self,
        principal: &PrincipalId,
        filename: &str,
        content: &str,
        format: Option<&str>,
        folder: Option<&str>,
    ) -> Result<FileView, ToolError> {
        let filing = UploadMetadata {
            folder: folder.unwrap_or_default().to_owned(),
            ..UploadMetadata::default()
        };
        self.save_document(principal, filename, content, format, filing)
            .await
    }

    pub(crate) async fn save_document(
        &self,
        principal: &PrincipalId,
        filename: &str,
        content: &str,
        format: Option<&str>,
        filing: UploadMetadata,
    ) -> Result<FileView, ToolError> {
        if content.len() > MAX_DOCUMENT_BYTES {
            return Err(service_error(
                "quota_exceeded",
                "Context documents are limited to 512 KiB",
            ));
        }
        let content_type = match format.unwrap_or("markdown") {
            "markdown" => "text/markdown",
            "text" => "text/plain",
            _ => return Err(invalid("format")),
        };
        let (reservation, admission) = self
            .reserve_document_upload(
                principal,
                filename,
                content.len() as u64,
                UploadMetadata {
                    content_type: content_type.to_owned(),
                    ..filing
                },
            )
            .await?;
        let file_id = self
            .finalize_upload(
                reservation,
                admission,
                content.as_bytes(),
                CancellationToken::new(),
            )
            .await?;
        self.metadata(principal, &file_id).await
    }

    pub(crate) async fn read_text(
        &self,
        principal: &PrincipalId,
        uri: &str,
        cursor: Option<&str>,
    ) -> Result<TextPage, ToolError> {
        let file_id = parse_stash_uri(uri)?;
        let offset = match cursor {
            None => 0,
            Some(value) => {
                if value.len() > 256 {
                    return Err(invalid("cursor"));
                }
                let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(value)
                    .map_err(|_| invalid("cursor"))?;
                let decoded: TextCursor =
                    serde_json::from_slice(&bytes).map_err(|_| invalid("cursor"))?;
                if decoded.file_id != file_id {
                    return Err(invalid("cursor"));
                }
                decoded.offset
            }
        };
        let (file, mut blob) = self.open_download(principal, &file_id, true).await?;
        if !is_document_type(&file.content_type) {
            return Err(invalid_because(
                "uri",
                "is not a text document; look at a picture with stash.view, or read any file with codemode.readResource(uri)",
            ));
        }
        if file.size_bytes > MAX_DOCUMENT_BYTES as u64 {
            return Err(service_error(
                "quota_exceeded",
                "Context document exceeds the text limit",
            ));
        }
        let mut bytes = Vec::with_capacity(file.size_bytes as usize);
        (&mut blob)
            .take(file.size_bytes + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| {
                service_error("service_unavailable", "Context document could not be read")
            })?;
        if bytes.len() != file.size_bytes as usize {
            return Err(service_error(
                "integrity_error",
                "Context document size mismatch",
            ));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| service_error("integrity_error", "Context document is not UTF-8"))?;
        if !text.is_char_boundary(offset) {
            return Err(invalid("cursor"));
        }
        let mut end = offset.saturating_add(TEXT_CHUNK_BYTES).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let next_cursor = if end < text.len() {
            let encoded = serde_json::to_vec(&TextCursor {
                file_id,
                offset: end,
            })
            .map_err(|_| service_error("internal_error", "Context cursor failed"))?;
            Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(encoded))
        } else {
            None
        };
        Ok(TextPage {
            file,
            content: text[offset..end].to_owned(),
            next_cursor,
        })
    }

    pub(crate) async fn folders(
        &self,
        principal: &PrincipalId,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<FolderPage, ToolError> {
        let limit = validated_limit(limit, self.page_limit)?;
        let after = cursor.map(normalize_folder).transpose()?;
        let (store, _) = self.stores().await?;
        let mut rows = store
            .list_folders(principal.as_str().to_owned(), after, limit + 1)
            .await
            .map_err(map_error)?;
        let next_cursor = if rows.len() > limit {
            rows.truncate(limit);
            rows.last().map(|row| row.0.clone())
        } else {
            None
        };
        Ok(FolderPage {
            folders: rows
                .into_iter()
                .map(|(folder, file_count)| FolderView { folder, file_count })
                .collect(),
            next_cursor,
        })
    }

    pub(crate) async fn move_file(
        &self,
        principal: &PrincipalId,
        file_id: &str,
        folder: &str,
    ) -> Result<FileView, ToolError> {
        validate_id(file_id, "file_id")?;
        let folder = normalize_folder(folder)?;
        let (store, _) = self.stores().await?;
        store
            .move_file(principal.as_str().to_owned(), file_id.to_owned(), folder)
            .await
            .map(Into::into)
            .map_err(map_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_folder_paths_are_normalized_and_bounded() {
        assert_eq!(
            normalize_folder("dinglebear-ai/labby").unwrap(),
            "dinglebear-ai/labby"
        );
        assert_eq!(normalize_folder("cafe\u{301}/notes").unwrap(), "café/notes");
        assert_eq!(normalize_folder("").unwrap(), "");
        for folder in ["/absolute", "a/../b", "a/./b", "a//b", "a/", "a\\b", "a\0b"] {
            assert!(normalize_folder(folder).is_err(), "{folder:?}");
        }
        assert!(normalize_folder(&"x".repeat(256)).is_err());
    }

    #[cfg(target_os = "linux")]
    async fn fixture() -> (FileStashService, Arc<FileStashRuntime>, tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = Arc::new(FileStashRuntime::initialize(temp.path().join("stash")).await);
        runtime.wait_for_recovery().await;
        let service = FileStashService::new(
            runtime.clone(),
            Arc::new(AccessRuntime::blocked_unavailable()),
            50,
            128,
        );
        (service, runtime, temp)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn documents_persist_with_private_folders_and_stable_uris() {
        let (service, runtime, temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let stranger = PrincipalId::for_test("stranger");
        let content = "# Handoff\nKeep café and 🦀 exactly.\n";
        let first = service
            .save_text(
                &owner,
                "plan.md",
                content,
                None,
                Some("dinglebear-ai/labby"),
            )
            .await
            .unwrap();
        let second = service
            .save_text(
                &owner,
                "plan.md",
                "another repo",
                None,
                Some("dinglebear-ai/cortex"),
            )
            .await
            .unwrap();
        assert_eq!(first.folder, "dinglebear-ai/labby");
        assert_eq!(first.content_type, "text/markdown");
        assert_eq!(
            service
                .save_text(
                    &owner,
                    "PLAN.md",
                    "collision",
                    None,
                    Some("dinglebear-ai/labby")
                )
                .await
                .unwrap_err()
                .kind(),
            "conflict"
        );
        assert!(
            service
                .list_in_folder(&stranger, None, None, None, Some("dinglebear-ai/labby"))
                .await
                .unwrap()
                .files
                .is_empty()
        );
        assert!(
            service
                .folders(&stranger, None, None)
                .await
                .unwrap()
                .folders
                .is_empty()
        );
        assert_eq!(
            service
                .read_text(&stranger, &first.uri, None)
                .await
                .unwrap_err()
                .kind(),
            "not_found"
        );
        let found = service
            .list_in_folder(&owner, None, None, Some(1), Some("dinglebear-ai/labby"))
            .await
            .unwrap();
        assert_eq!(found.files.len(), 1);
        assert_eq!(found.files[0].file_id, first.file_id);
        assert!(found.next_cursor.is_none());
        assert_eq!(
            service
                .move_file(&owner, &first.file_id, "dinglebear-ai/cortex")
                .await
                .unwrap_err()
                .kind(),
            "conflict"
        );
        service.delete(&owner, &second.file_id).await.unwrap();
        let moved = service
            .move_file(&owner, &first.file_id, "dinglebear-ai/cortex")
            .await
            .unwrap();
        assert_eq!(moved.uri, first.uri);
        let renamed = service
            .rename(&owner, &first.file_id, "handoff.md")
            .await
            .unwrap();
        assert_eq!(renamed.folder, "dinglebear-ai/cortex");
        assert_eq!(renamed.uri, first.uri);
        assert_eq!(
            service
                .read_text(&owner, &first.uri, None)
                .await
                .unwrap()
                .content,
            content
        );
        runtime.shutdown().await;
        drop(service);
        drop(runtime);
        let runtime = Arc::new(FileStashRuntime::initialize(temp.path().join("stash")).await);
        runtime.wait_for_recovery().await;
        let service = FileStashService::new(
            runtime.clone(),
            Arc::new(AccessRuntime::blocked_unavailable()),
            50,
            128,
        );
        let read = service.read_text(&owner, &first.uri, None).await.unwrap();
        assert_eq!(read.content, content);
        assert_eq!(read.file.folder, "dinglebear-ai/cortex");
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn unfiled_pagination_and_unicode_moves_preserve_name_claims() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        service
            .save_text(&owner, "root.md", "root", None, None)
            .await
            .unwrap();
        let file = service
            .save_text(&owner, "CAFÉ.md", "text", None, Some("café/notes"))
            .await
            .unwrap();
        let first = service.folders(&owner, None, Some(1)).await.unwrap();
        assert_eq!(first.folders[0].folder, "");
        assert_eq!(first.next_cursor.as_deref(), Some(""));
        let second = service
            .folders(&owner, first.next_cursor.as_deref(), Some(1))
            .await
            .unwrap();
        assert_eq!(second.folders[0].folder, "café/notes");
        assert!(second.next_cursor.is_none());
        service.move_file(&owner, &file.file_id, "").await.unwrap();
        assert_eq!(
            service
                .save_text(&owner, "café.md", "collision", None, None)
                .await
                .unwrap_err()
                .kind(),
            "conflict"
        );
        service
            .move_file(&owner, &file.file_id, "🦀/context")
            .await
            .unwrap();
        assert_eq!(
            service
                .save_text(&owner, "café.md", "collision", None, Some("🦀/context"))
                .await
                .unwrap_err()
                .kind(),
            "conflict"
        );
        assert_eq!(
            service
                .list_in_folder(&owner, None, None, None, Some(""))
                .await
                .unwrap()
                .files
                .len(),
            1
        );
        assert_eq!(
            service
                .read_text(&owner, &file.uri, None)
                .await
                .unwrap()
                .content,
            "text"
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn text_continuation_preserves_unicode_and_revalidates_access() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let reader = PrincipalId::for_test("reader");
        let content = format!(
            "{}🦀{}",
            "a".repeat(TEXT_CHUNK_BYTES - 1),
            "café".repeat(5000)
        );
        let saved = service
            .save_text(&owner, "large.md", &content, None, None)
            .await
            .unwrap();
        let other = service
            .save_text(&owner, "other.md", "other", None, None)
            .await
            .unwrap();
        let grant = service
            .create_grant_validated(&owner, &saved.file_id, &reader)
            .await
            .unwrap();
        let mut page = service.read_text(&reader, &saved.uri, None).await.unwrap();
        assert!(page.content.len() <= TEXT_CHUNK_BYTES);
        let cursor = page.next_cursor.clone().unwrap();
        assert_eq!(
            service
                .read_text(&owner, &other.uri, Some(&cursor))
                .await
                .unwrap_err()
                .kind(),
            "invalid_param"
        );
        let mut assembled = page.content;
        while let Some(cursor) = page.next_cursor {
            page = service
                .read_text(&reader, &saved.uri, Some(&cursor))
                .await
                .unwrap();
            assembled.push_str(&page.content);
        }
        assert_eq!(assembled, content);
        service
            .revoke_grant(&owner, &saved.file_id, &grant.grant_id)
            .await
            .unwrap();
        assert_eq!(
            service
                .read_text(&reader, &saved.uri, Some(&cursor))
                .await
                .unwrap_err()
                .kind(),
            "not_found"
        );
        let invalid_cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&TextCursor {
                file_id: saved.file_id,
                offset: TEXT_CHUNK_BYTES,
            })
            .unwrap(),
        );
        assert_eq!(
            service
                .read_text(&owner, &saved.uri, Some(&invalid_cursor))
                .await
                .unwrap_err()
                .kind(),
            "invalid_param"
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    async fn assert_rejected_metadata_mutation_is_rolled_back(action: &str) {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let reader = PrincipalId::for_test("reader");
        let new_reader = PrincipalId::for_test("new-reader");
        let saved = service
            .save_text(&owner, "private.md", "private", None, Some("original"))
            .await
            .unwrap();
        let grant = service
            .create_grant_validated(&owner, &saved.file_id, &reader)
            .await
            .unwrap();
        let mut params = serde_json::json!({"file_id":saved.file_id,"display_name":"renamed.md","grant_id":grant.grant_id});
        if action == "stash.move" {
            params["folder"] = "moved".into();
        }
        let error = dispatch_with_final_check(
            &service,
            &owner,
            "mcp",
            action,
            params,
            Some(&new_reader),
            async { Err::<(), _>(service_error("not_found", "authority revoked")) },
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "not_found");
        let current = service.metadata(&owner, &saved.file_id).await.unwrap();
        assert_eq!(current.folder, "original", "{action}");
        assert_eq!(current.display_name, "private.md", "{action}");
        assert_eq!(
            service
                .read_text(&owner, &saved.uri, None)
                .await
                .unwrap()
                .content,
            "private"
        );
        assert_eq!(
            service
                .read_text(&reader, &saved.uri, None)
                .await
                .unwrap()
                .content,
            "private"
        );
        assert!(
            service
                .read_text(&new_reader, &saved.uri, None)
                .await
                .is_err()
        );
        assert_eq!(
            service
                .grants(&owner, &saved.file_id, None, None)
                .await
                .unwrap()
                .grants
                .len(),
            1
        );
        assert_eq!(
            service.stats(&owner).await.unwrap().owned_committed_bytes,
            7
        );
        assert_eq!(
            service
                .save_text(&owner, "PRIVATE.md", "collision", None, Some("original"))
                .await
                .unwrap_err()
                .kind(),
            "conflict"
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejected_move_authority_preserves_metadata_and_name_claims() {
        assert_rejected_metadata_mutation_is_rolled_back("stash.move").await;
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejected_rename_authority_preserves_metadata_and_name_claims() {
        assert_rejected_metadata_mutation_is_rolled_back("stash.rename").await;
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejected_delete_authority_preserves_file_bytes_and_quota() {
        assert_rejected_metadata_mutation_is_rolled_back("stash.delete").await;
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejected_grant_creation_authority_preserves_private_access() {
        assert_rejected_metadata_mutation_is_rolled_back("stash.grants.create").await;
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejected_grant_revocation_authority_preserves_existing_access() {
        assert_rejected_metadata_mutation_is_rolled_back("stash.grants.revoke").await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn canceled_metadata_request_retains_rollback_until_authority_gate_finishes() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let saved = service
            .save_text(&owner, "private.md", "private", None, Some("original"))
            .await
            .unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(tokio::sync::Notify::new());
        let task_service = service.clone();
        let task_owner = owner.clone();
        let file_id = saved.file_id.clone();
        let gate_entered = entered.clone();
        let gate_release = release.clone();
        let gate_finished = finished.clone();
        let request = tokio::spawn(async move {
            dispatch_with_final_check(
                &task_service,
                &task_owner,
                "api",
                "stash.move",
                serde_json::json!({"file_id":file_id,"folder":"moved"}),
                None,
                async move {
                    gate_entered.notify_one();
                    gate_release.notified().await;
                    gate_finished.notify_one();
                    Err::<(), _>(service_error("not_found", "authority revoked"))
                },
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        // A parallel caller cannot observe a staged folder change.
        assert_eq!(
            service
                .metadata(&owner, &saved.file_id)
                .await
                .unwrap()
                .folder,
            "original"
        );
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), finished.notified())
            .await
            .unwrap();
        // This writer is a barrier behind the denied transaction; renaming to
        // the same name does not repair or hide a mistakenly committed folder.
        let after = service
            .rename(&owner, &saved.file_id, &saved.display_name)
            .await
            .unwrap();
        assert_eq!(after.folder, "original");
        assert_eq!(
            service
                .read_text(&owner, &saved.uri, None)
                .await
                .unwrap()
                .content,
            "private"
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timed_out_metadata_authority_rolls_back_and_releases_writer() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let saved = service
            .save_text(&owner, "private.md", "private", None, Some("original"))
            .await
            .unwrap();
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            dispatch_with_final_check(
                &service,
                &owner,
                "api",
                "stash.move",
                serde_json::json!({"file_id":saved.file_id,"folder":"moved"}),
                None,
                std::future::pending::<Result<(), ToolError>>(),
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(error.kind(), "busy");
        let after = service
            .rename(&owner, &saved.file_id, &saved.display_name)
            .await
            .unwrap();
        assert_eq!(after.folder, "original");
        assert_eq!(
            service.stats(&owner).await.unwrap().owned_committed_bytes,
            7
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn owner_refs_tell_apart_people_and_teams_sharing_into_one_folder() {
        let (service, runtime, _temp) = fixture().await;
        let viewer = PrincipalId::for_test("viewer");
        let author = PrincipalId::for_test("author");
        let stranger = PrincipalId::for_test("stranger");
        // A Team scope reaches the service as the Team's own key.
        let team = PrincipalId::for_test("team:stash-team");
        for (owner, name) in [
            (&author, "v1.md"),
            (&author, "v2.md"),
            (&stranger, "v9.md"),
            (&team, "team.md"),
        ] {
            let file = service
                .save_text(owner, name, name, None, Some("artifacts/plan"))
                .await
                .unwrap();
            service
                .create_grant_validated(owner, &file.file_id, &viewer)
                .await
                .unwrap();
        }
        let own = service
            .save_text(&viewer, "own.md", "own", None, Some("artifacts/plan"))
            .await
            .unwrap();
        let listed = service
            .list_in_folder(&viewer, None, None, None, Some("artifacts/plan"))
            .await
            .unwrap()
            .files;
        assert_eq!(listed.len(), 5);
        let code = |name: &str| {
            let file = listed.iter().find(|file| file.display_name == name);
            file.unwrap().owner_ref.clone()
        };
        assert_eq!(code("v1.md"), code("v2.md"));
        let distinct = ["v1.md", "v9.md", "team.md", "own.md"]
            .map(code)
            .into_iter()
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(distinct.len(), 4);
        assert_eq!(code("own.md"), own.owner_ref);
        for file in &listed {
            let metadata = service.metadata(&viewer, &file.file_id).await.unwrap();
            assert_eq!(metadata.owner_ref, file.owner_ref);
            let found = service
                .search(&viewer, &file.display_name, None, None)
                .await
                .unwrap();
            assert_eq!(found.files.len(), 1);
            assert_eq!(found.files[0].owner_ref, file.owner_ref);
        }
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn folder_counts_include_active_shared_files_and_exclude_private_or_revoked_files() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let stranger = PrincipalId::for_test("stranger");
        service
            .save_text(&owner, "owned.md", "owned", None, Some("repo"))
            .await
            .unwrap();
        service
            .save_text(&owner, "root.md", "root", None, None)
            .await
            .unwrap();
        let shared = service
            .save_text(&stranger, "shared.md", "shared", None, Some("repo"))
            .await
            .unwrap();
        service
            .create_grant_validated(&stranger, &shared.file_id, &owner)
            .await
            .unwrap();
        service
            .save_text(&stranger, "private.md", "private", None, Some("secret"))
            .await
            .unwrap();
        let revoked = service
            .save_text(&stranger, "revoked.md", "revoked", None, Some("hidden"))
            .await
            .unwrap();
        let grant = service
            .create_grant_validated(&stranger, &revoked.file_id, &owner)
            .await
            .unwrap();
        service
            .revoke_grant(&stranger, &revoked.file_id, &grant.grant_id)
            .await
            .unwrap();
        let first = service.folders(&owner, None, Some(1)).await.unwrap();
        assert_eq!(first.folders.len(), 1);
        assert_eq!(first.folders[0].folder, "");
        assert_eq!(first.folders[0].file_count, 1);
        assert_eq!(first.next_cursor.as_deref(), Some(""));
        let second = service
            .folders(&owner, first.next_cursor.as_deref(), Some(1))
            .await
            .unwrap();
        assert_eq!(second.folders.len(), 1);
        assert_eq!(second.folders[0].folder, "repo");
        assert_eq!(second.folders[0].file_count, 2);
        assert!(second.next_cursor.is_none());
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejected_final_authority_removes_new_document_and_releases_quota() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let result = dispatch_with_final_check(
            &service,
            &owner,
            "mcp",
            "stash.save_text",
            serde_json::json!({"filename":"private.md","content":"private","folder":"labby"}),
            None,
            async { Err::<(), _>(service_error("not_found", "authority revoked")) },
        )
        .await;
        assert_eq!(result.unwrap_err().kind(), "not_found");
        assert_eq!(
            service.stats(&owner).await.unwrap().owned_committed_bytes,
            0
        );
        assert!(
            service
                .list(&owner, None, None)
                .await
                .unwrap()
                .files
                .is_empty()
        );
        assert_eq!(
            service
                .save_text(
                    &owner,
                    "large.md",
                    &"x".repeat(MAX_DOCUMENT_BYTES + 1),
                    None,
                    None
                )
                .await
                .unwrap_err()
                .kind(),
            "quota_exceeded"
        );
        assert_eq!(
            service
                .save_text(&owner, "a.md", "a", Some("html"), None)
                .await
                .unwrap_err()
                .kind(),
            "invalid_param"
        );
        let (reservation, admission) = service
            .reserve_upload(&owner, "binary.md", 2)
            .await
            .unwrap();
        let id = service
            .finalize_upload(
                reservation,
                admission,
                &[0xff, 0x00][..],
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let binary = service.metadata(&owner, &id).await.unwrap();
        assert_eq!(binary.content_type, "application/octet-stream");
        assert_eq!(
            service
                .read_text(&owner, &binary.uri, None)
                .await
                .unwrap_err()
                .kind(),
            "invalid_param"
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    async fn call(
        service: &FileStashService,
        owner: &PrincipalId,
        action: &str,
        params: Value,
    ) -> Result<Value, ToolError> {
        let allow = async { Ok::<(), ToolError>(()) };
        dispatch_with_final_check(service, owner, "mcp", action, params, None, allow).await
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_picture_is_saved_as_it_is_with_its_own_type() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let png = [0x89, b'P', b'N', b'G', 0xff, 0x00];
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        let save = |params: Value| call(&service, &owner, "stash.save_file", params);
        let saved = save(serde_json::json!({
            "filename":"ta.png","folder":"triage","data":data,"expires_in_seconds":3600
        }))
        .await
        .unwrap();
        assert_eq!(saved["content_type"], "image/png");
        assert_eq!(saved["size_bytes"], 6);
        assert_eq!(
            saved["expires_at"].as_i64().unwrap(),
            saved["created_at"].as_i64().unwrap() + 3600
        );
        let id = saved["file_id"].as_str().unwrap();
        let (_, mut blob) = service.open_download(&owner, id, true).await.unwrap();
        let mut read = Vec::new();
        blob.read_to_end(&mut read).await.unwrap();
        assert_eq!(read, png);

        // Only checked text becomes a document that can be paged through.
        for (name, content_type, bytes, stored) in [
            ("notes.md", None, &b"# Notes"[..], "text/markdown"),
            (
                "notes2.md",
                None,
                &b"\xff\xfe"[..],
                "application/octet-stream",
            ),
            ("raw", Some("text/plain"), &b"plain"[..], "text/plain"),
            ("odd", None, &b"x"[..], "application/octet-stream"),
            (
                "data",
                Some("Application/JSON; charset=utf-8"),
                &b"{}"[..],
                "application/json",
            ),
        ] {
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            let mut params = serde_json::json!({"filename":name,"data":data});
            if let Some(content_type) = content_type {
                params["content_type"] = content_type.into();
            }
            let saved = save(params).await.unwrap();
            assert_eq!(saved["content_type"], stored, "{name}");
            assert!(saved.get("expires_at").is_none());
        }
        for (params, wrong) in [
            (
                serde_json::json!({"filename":"a.png","data":"not base64!"}),
                "data",
            ),
            (
                serde_json::json!({"filename":"a.png","data":data,"content_type":"png"}),
                "content_type",
            ),
            (
                serde_json::json!({"filename":"a.png","data":data,"expires_in_seconds":59}),
                "expires_in_seconds",
            ),
            (
                serde_json::json!({"filename":"a.png","artifact":"x:y"}),
                "artifact",
            ),
        ] {
            let error = save(params).await.unwrap_err();
            assert!(
                matches!(&error, ToolError::InvalidParam { param, .. } if param == wrong),
                "{wrong}: {error:?}"
            );
        }
        let rejected = dispatch_with_final_check(
            &service,
            &owner,
            "mcp",
            "stash.save_file",
            serde_json::json!({"filename":"late.png","data":data}),
            None,
            async { Err::<(), _>(service_error("not_found", "authority revoked")) },
        )
        .await;
        assert!(rejected.is_err());
        assert!(
            service
                .search(&owner, "late", None, None)
                .await
                .unwrap()
                .files
                .is_empty()
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn temporary_files_and_their_bytes_go_by_themselves() {
        let (service, runtime, temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let saved = call(
            &service,
            &owner,
            "stash.save_text",
            serde_json::json!({"filename":"a.md","content":"brief","expires_in_seconds":60}),
        )
        .await
        .unwrap();
        let id = saved["file_id"].as_str().unwrap().to_owned();
        let blob = temp.path().join("stash/blobs").join(&id);
        assert!(blob.exists());
        let store = runtime.store().await.unwrap();
        let blobs = runtime.blob_store().await.unwrap();
        blobs.cleanup_expired().await.unwrap();
        assert!(blob.exists());
        store.expire_file_now(id.clone()).await;
        assert_eq!(
            service.metadata(&owner, &id).await.unwrap_err().kind(),
            "not_found"
        );
        blobs.cleanup_expired().await.unwrap();
        assert!(!blob.exists());
        assert_eq!(service.stats(&owner).await.unwrap().owned_file_count, 0);
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn files_in_a_temp_folder_go_after_a_week_unless_their_saver_said_otherwise() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        for (name, folder, asked, lasts) in [
            ("a.md", "triage-temp", None, Some(604_800)),
            ("b.md", "vml/temp", None, Some(604_800)),
            ("c.md", "triage-temp", Some(3_600), Some(3_600)),
            ("d.md", "triage-temp", Some(31_536_000), Some(31_536_000)),
            ("e.md", "attempts", None, None),
        ] {
            let mut params = serde_json::json!({
                "filename":name,"folder":folder,"content":"x","saved_by":" triage "
            });
            if let Some(asked) = asked {
                params["expires_in_seconds"] = asked.into();
            }
            let saved = call(&service, &owner, "stash.save_text", params)
                .await
                .unwrap();
            let left = saved["expires_at"]
                .as_i64()
                .map(|at| at - saved["created_at"].as_i64().unwrap());
            assert_eq!(left, lasts, "{name}");
            assert_eq!(saved["saved_by"], "triage");
        }
        let stats = service.stats(&owner).await.unwrap();
        assert!(stats.quota_used_bytes > stats.owned_committed_bytes);
        assert_eq!(stats.quota_bytes, runtime.principal_quota_bytes());
        runtime.shutdown().await;
    }

    #[test]
    fn a_saver_is_a_short_label_with_its_app() {
        let label = |named, app| saver(named, app).unwrap();
        assert_eq!(label(None, None), None);
        assert_eq!(label(Some(" "), Some("app")).as_deref(), Some("app"));
        let both = label(Some("triage"), Some("app"));
        assert_eq!(both.as_deref(), Some("triage (app)"));
        let long = "x".repeat(200);
        assert_eq!(label(Some(&long), Some("app")), Some(long.clone()));
        assert_eq!(label(None, Some("a\nb")), None);
        for wrong in ["a\nb".to_owned(), long + "x"] {
            assert_eq!(
                saver(Some(&wrong), None).unwrap_err().kind(),
                "invalid_param"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn only_a_real_picture_can_be_looked_at() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        for (name, bytes, seen) in [
            // What a file is called or was said to be does not count.
            ("a.bin", &b"\x89PNG\r\n\x1a\n.."[..], Some("image/png")),
            ("b.jpg", &b"\xff\xd8\xff\xe0"[..], Some("image/jpeg")),
            ("c.gif", &b"GIF89a.."[..], Some("image/gif")),
            ("d.webp", &b"RIFF\0\0\0\0WEBPVP8 "[..], Some("image/webp")),
            ("e.png", &b"<svg/>"[..], None),
            ("f.png", &b""[..], None),
        ] {
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            let params = serde_json::json!({"filename":name,"data":data});
            let saved = call(&service, &owner, "stash.save_file", params)
                .await
                .unwrap();
            let look = serde_json::json!({"file_id":saved["file_id"]});
            match (call(&service, &owner, "stash.view", look).await, seen) {
                (Ok(view), Some(seen)) => {
                    assert_eq!(view["mime_type"], seen);
                    assert_eq!(view["data"], data);
                    assert_eq!(view["file"]["display_name"], name);
                }
                (Err(error), None) => assert_eq!(error.kind(), "invalid_param", "{name}"),
                (view, _) => panic!("{name}: {view:?}"),
            }
        }
        let big = [&b"\x89PNG\r\n\x1a\n"[..], &vec![0; 3_750_000]].concat();
        let filing = UploadMetadata::default();
        let big = service
            .save_bytes(&owner, "big.png", &big, None, filing)
            .await
            .unwrap();
        let look = serde_json::json!({"file_id":big.file_id});
        let refused = call(&service, &owner, "stash.view", look).await;
        assert_eq!(refused.unwrap_err().kind(), "quota_exceeded");
        let stranger = PrincipalId::for_test("stranger");
        let look = serde_json::json!({"file_id":big.file_id});
        let refused = call(&service, &stranger, "stash.view", look).await;
        assert_eq!(refused.unwrap_err().kind(), "not_found");
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn one_delete_covers_a_folder_or_a_list_and_nothing_else() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let mut ids = Vec::new();
        for (name, folder) in [
            ("a.md", "triage"),
            ("b.md", "triage"),
            ("deep.md", "triage/keep"),
            ("c.md", "other"),
            ("d.md", "other"),
        ] {
            let file = service
                .save_text(&owner, name, name, None, Some(folder))
                .await
                .unwrap();
            ids.push(file.file_id);
        }
        let delete = |params: Value| call(&service, &owner, "stash.delete", params);
        for params in [
            serde_json::json!({}),
            serde_json::json!({"file_id":ids[0],"folder":"triage"}),
            serde_json::json!({"file_ids":[]}),
            serde_json::json!({"file_ids":[1]}),
            serde_json::json!({"file_ids":["short"]}),
        ] {
            assert_eq!(delete(params).await.unwrap_err().kind(), "invalid_param");
        }
        let unknown = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let error = delete(serde_json::json!({"file_ids":[ids[3], unknown]}))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "not_found");
        assert!(error.user_message().contains(unknown));
        assert!(!error.user_message().contains(&ids[3]));

        let question = service
            .delete_question(&owner, serde_json::json!({"folder":"triage"}))
            .await
            .unwrap();
        assert_eq!(
            question.text,
            "Delete 2 files (8 bytes) in the stash folder \"triage\": \"a.md\", \"b.md\"? This can't be undone."
        );
        // A file added after the question stays.
        service
            .save_text(&owner, "late.md", "late", None, Some("triage"))
            .await
            .unwrap();
        assert_eq!(
            delete(question.params).await.unwrap(),
            serde_json::json!({"deleted":true,"deleted_count":2})
        );
        let left = |folder: &'static str| {
            let (service, owner) = (&service, &owner);
            async move {
                let page = service
                    .list_in_folder(owner, None, None, None, Some(folder))
                    .await;
                page.unwrap().files.len()
            }
        };
        assert_eq!((left("triage").await, left("triage/keep").await), (1, 1));
        let gone = delete(serde_json::json!({"file_ids":[ids[3], ids[4], ids[3]]})).await;
        assert_eq!(gone.unwrap()["deleted_count"], 2);
        let gone = delete(serde_json::json!({"folder":"triage"})).await;
        assert_eq!(gone.unwrap()["deleted_count"], 1);
        let empty = delete(serde_json::json!({"folder":"triage"})).await;
        assert_eq!(empty.unwrap_err().kind(), "not_found");
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_page_size_that_is_too_large_is_told_the_most() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        for action in ["stash.list", "stash.folders"] {
            let error = call(&service, &owner, action, serde_json::json!({"limit":200}))
                .await
                .unwrap_err();
            assert_eq!(error.user_message(), "must be from 1 to 50");
        }
        runtime.shutdown().await;
    }
}
