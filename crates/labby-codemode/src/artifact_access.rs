//! Owner-bound retrieval of persisted Code Mode outputs. Legacy files are not enrolled.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use ulid::Ulid;

use crate::artifacts::CodeModeArtifactReceipt;
use crate::error::ToolError;
use crate::{CodeModeCaller, ToolScope};
use labby_runtime::path_safety::reject_existing_symlink_ancestors;

#[path = "artifact_access_cache.rs"]
mod cache;
pub(crate) use cache::FileIdentity;
#[path = "artifact_access_files.rs"]
mod files;
pub(crate) use files::opened_file;
use files::{Body, base64_slice};

#[path = "artifact_access_listing.rs"]
mod listing;
pub(crate) use listing::holds_deliberate;
use listing::list;

pub(crate) const METADATA_DIR: &str = ".labby-artifact-metadata";
/// Ends the name of the empty file beside the record of an automatic artifact.
/// A listing reads it from the directory, without opening a record.
pub(crate) const AUTOMATIC_ENDING: &str = ".auto";
/// The empty file that a run has once an artifact was saved in it on purpose.
pub(crate) const DELIBERATE_MARKER: &str = "deliberate";

/// Whose idea an artifact was.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Made {
    /// A script saved it, or a tool returned it as a file.
    Deliberately,
    /// Labby kept a copy of a result that was too long to show.
    Automatically,
}

#[cfg(test)]
#[path = "artifact_access_tests.rs"]
mod tests;

#[derive(Serialize, Deserialize)]
struct Record {
    owner: String,
    receipt: CodeModeArtifactReceipt,
}

pub(crate) fn unavailable() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "not_found".into(),
        message: "artifact is unavailable or not owned by this caller".into(),
    }
}

/// An admin or trusted-local caller that no namespace or tool filter narrows.
pub(crate) fn unscoped_admin(caller: &CodeModeCaller, scope: &ToolScope) -> bool {
    caller.is_admin()
        && caller.can_use_snippets()
        && scope.allowed_namespaces().is_none()
        && scope.allowed_tools().is_none()
}

pub(crate) fn owner(caller: &CodeModeCaller, scope: &ToolScope) -> Result<String, ToolError> {
    // A subject several people share (a Team-bound route's credential
    // subject) identifies no one caller, so it owns nothing retrievable;
    // otherwise one member could read another's artifacts.
    if caller
        .host_context()
        .is_some_and(|host| host.shared_subject)
    {
        return Err(ToolError::Forbidden {
            message: "artifact retrieval is not available on a shared team route".into(),
            required_scopes: vec!["lab".into()],
        });
    }
    let unscoped_admin = unscoped_admin(caller, scope);
    let identity =
        match caller.without_authority() {
            CodeModeCaller::TrustedLocal if unscoped_admin => "trusted-local".to_owned(),
            _ => {
                // Team/route identity is not part of the kernel caller contract, so
                // ownership needs a verified subject; an anonymous caller owns
                // nothing it could retrieve later.
                let subject = caller.subject().filter(|s| !s.is_empty()).ok_or_else(|| {
                    ToolError::Forbidden {
                        message: "artifact retrieval requires an authenticated caller".into(),
                        required_scopes: vec!["lab".into()],
                    }
                })?;
                if unscoped_admin {
                    format!("subject:{subject}")
                } else {
                    // A scoped or non-admin caller owns its artifacts apart from
                    // the same subject's unscoped runs and from every other scope
                    // or capability set: the whole scope fingerprint (allowlists,
                    // access mode, resource visibility) and the caller's own
                    // capabilities, so a narrower run never reads what a wider
                    // one wrote.
                    let fingerprint = serde_json::to_string(&(
                        caller.is_admin(),
                        caller.can_use_snippets(),
                        caller.can_execute(),
                        caller.can_read(),
                        scope.fingerprint(),
                    ))
                    .map_err(|_| unavailable())?;
                    format!(
                        "scoped:{subject}:{}",
                        hex::encode(Sha256::digest(fingerprint.as_bytes()))
                    )
                }
            }
        };
    Ok(hex::encode(Sha256::digest(identity.as_bytes())))
}

/// Whose inactive runs a write may reclaim. This grants no access: reads check
/// the [`owner`] in each receipt. Keep restricted writes separate from the same
/// subject's unscoped runs, but let all its scopes share one window, or runs
/// under a filter that is never used again would stay for good.
/// An anonymous execution can reclaim only files from that execution.
pub(crate) fn retention_owner(caller: &CodeModeCaller, scope: &ToolScope, root: &Path) -> String {
    if unscoped_admin(caller, scope)
        && let Ok(owner) = owner(caller, scope)
    {
        return owner;
    }
    let identity = caller.subject().filter(|s| !s.is_empty()).map_or_else(
        || format!("anonymous:{}", root.display()),
        |s| format!("restricted:{s}"),
    );
    hex::encode(Sha256::digest(identity.as_bytes()))
}

pub(crate) async fn enroll(
    root: &Path,
    receipt: &mut CodeModeArtifactReceipt,
    caller: &CodeModeCaller,
    scope: &ToolScope,
    made: Made,
) -> Result<(), ToolError> {
    let Ok(owner) = owner(caller, scope) else {
        // Preserve existing restricted write behavior without granting retrieval.
        return Ok(());
    };
    let run = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(unavailable)?;
    let id = Ulid::new().to_string();
    let metadata = root.join(METADATA_DIR);
    reject_existing_symlink_ancestors(root, &metadata)?;
    tokio::fs::create_dir_all(&metadata)
        .await
        .map_err(|_| unavailable())?;
    receipt.artifact_id = Some(format!("{run}:{id}"));
    let record = Record {
        owner,
        receipt: receipt.clone(),
    };
    let bytes = serde_json::to_vec(&record).map_err(|_| unavailable())?;
    // First, so that a record is never there without it.
    let marker = match made {
        Made::Automatically => metadata.join(format!("{id}{AUTOMATIC_ENDING}")),
        Made::Deliberately => metadata.join(DELIBERATE_MARKER),
    };
    tokio::fs::write(&marker, [])
        .await
        .map_err(|_| unavailable())?;
    crate::artifacts::publication::publish(&metadata.join(format!("{id}.json")), &bytes)
        .await
        .map_err(|_| unavailable())?;
    if let Some(store) = root.parent() {
        cache::invalidate_listing(store);
    }
    Ok(())
}

/// The run and file an artifact id names, or `None` when `id` is not one.
pub(crate) fn parse_id(id: &str) -> Option<(&str, &str)> {
    let (run, artifact) = id.split_once(':')?;
    Ulid::from_string(run).ok()?;
    Ulid::from_string(artifact).ok()?;
    // ULID parsing is case insensitive; require canonical spellings for path lookup.
    (id.len() == 53
        && id
            .bytes()
            .all(|b| b == b':' || b.is_ascii_uppercase() || b.is_ascii_digit()))
    .then_some((run, artifact))
}

fn location(store: &Path, id: &str) -> Result<(PathBuf, PathBuf), ToolError> {
    let (run, artifact) = parse_id(id).ok_or_else(unavailable)?;
    let root = store.join(run);
    let metadata = root.join(METADATA_DIR).join(format!("{artifact}.json"));
    reject_existing_symlink_ancestors(store, &metadata)?;
    Ok((root, metadata))
}

async fn record(
    store: &Path,
    id: &str,
    expected_owner: &str,
) -> Result<(PathBuf, Record), ToolError> {
    let (root, record) = read_record(store, id).await?;
    if record.owner != expected_owner {
        return Err(unavailable());
    }
    Ok((root, record))
}

async fn read_record(store: &Path, id: &str) -> Result<(PathBuf, Record), ToolError> {
    let (root, metadata) = location(store, id)?;
    let size = tokio::fs::metadata(&metadata)
        .await
        .map_err(|_| unavailable())?
        .len();
    if size > 16 * 1024 {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    tokio::fs::File::open(metadata)
        .await
        .map_err(|_| unavailable())?
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| unavailable())?;
    if bytes.len() > 16 * 1024 {
        return Err(unavailable());
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if record.receipt.artifact_id.as_deref() != Some(id) {
        return Err(unavailable());
    }
    Ok((root, record))
}

pub(crate) async fn dispatch(
    operation: &str,
    params: &Value,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    dispatch_at(
        &crate::util::lab_home().join("code-mode-artifacts"),
        operation,
        params,
        caller,
        scope,
    )
    .await
}

async fn dispatch_at(
    store: &Path,
    operation: &str,
    params: &Value,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    let owner = owner(caller, scope)?;
    if operation == "list_artifacts" {
        let marker = retention_owner(caller, scope, store);
        return list(store, &owner, &marker, params).await;
    }
    let id = params
        .get("artifact_id")
        .and_then(Value::as_str)
        .ok_or_else(unavailable)?;
    let (root, record) = record(store, id, &owner).await?;
    let mut metadata = serde_json::to_value(&record.receipt).map_err(|_| unavailable())?;
    metadata
        .as_object_mut()
        .ok_or_else(unavailable)?
        .remove("absolute_path");
    metadata["retention"] = json!({
        "runs":crate::artifacts::artifact_retention_runs(),
        "store_bytes":crate::artifacts::artifact_max_store_bytes(),
        "permanent":false,
    });
    if operation == "artifact_info" {
        return Ok(metadata);
    }
    labby_runtime::path_safety::reject_path_traversal(&record.receipt.path)?;
    let file = root.join(&record.receipt.path);
    reject_existing_symlink_ancestors(store, &file)?;
    let max = record.receipt.bytes;
    if max > crate::artifacts::MAX_DOWNLOAD_BYTES {
        return Err(ToolError::Sdk {
            sdk_kind: "response_too_large".into(),
            message: "Artifact exceeds the download limit".into(),
        });
    }
    let mut opened = tokio::fs::File::open(&file)
        .await
        .map_err(|_| unavailable())?;
    let before = opened.metadata().await.map_err(|_| unavailable())?;
    if before.len() != record.receipt.bytes as u64 {
        return Err(unavailable());
    }
    let identity = FileIdentity::from_metadata(&before);
    let want_base64 = params.get("encoding").and_then(Value::as_str) == Some("base64");
    let cached = identity
        .as_ref()
        .and_then(|identity| cache::content(&file, &record.receipt.sha256, identity));
    let body = if let Some(body) = cached {
        body
    } else {
        #[cfg(test)]
        cache::record_verification(&file);
        let mut bytes = Vec::new();
        (&mut opened)
            .take(max as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| unavailable())?;
        if bytes.len() != record.receipt.bytes
            || hex::encode(Sha256::digest(&bytes)) != record.receipt.sha256
        {
            return Err(unavailable());
        }
        let after = opened.metadata().await.map_err(|_| unavailable())?;
        if identity != FileIdentity::from_metadata(&after) || before.len() != after.len() {
            return Err(unavailable());
        }
        let body = match String::from_utf8(bytes) {
            Ok(text) => Body::Text(text.into()),
            // Binary content is read back as base64.
            Err(error) => Body::Bytes(error.into_bytes().into()),
        };
        if let Some(identity) = identity.clone() {
            cache::remember_content(
                file.clone(),
                record.receipt.sha256.clone(),
                identity,
                body.clone(),
            );
        }
        body
    };
    // Recheck the path as well as the open handle so cached bytes cannot conceal
    // replacement, truncation, or a symlink introduced during this request.
    reject_existing_symlink_ancestors(store, &file)?;
    let current = tokio::fs::metadata(&file)
        .await
        .map_err(|_| unavailable())?;
    if current.len() != before.len() || identity != FileIdentity::from_metadata(&current) {
        return Err(unavailable());
    }
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let length = params
        .get("length")
        .and_then(Value::as_u64)
        .unwrap_or(1024 * 1024)
        .clamp(1, 1024 * 1024) as usize;
    let content = match body {
        Body::Text(content) if !want_base64 => content,
        Body::Text(content) => return base64_slice(metadata, content.as_bytes(), offset, length),
        Body::Bytes(bytes) => return base64_slice(metadata, &bytes, offset, length),
    };
    if offset > content.len() || !content.is_char_boundary(offset) {
        return Err(ToolError::InvalidParam {
            message: "artifact offset must be a UTF-8 byte boundary within the file".into(),
            param: "offset".into(),
        });
    }
    let mut end = offset.saturating_add(length).min(content.len());
    while end > offset && !content.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset && end < content.len() {
        return Err(ToolError::InvalidParam {
            message: "artifact length must fit the next UTF-8 character".into(),
            param: "length".into(),
        });
    }
    Ok(
        json!({"metadata": metadata, "content": &content[offset..end], "offset":offset,
        "next_offset": if end < content.len() {Some(end)} else {None},"done":end == content.len()}),
    )
}
