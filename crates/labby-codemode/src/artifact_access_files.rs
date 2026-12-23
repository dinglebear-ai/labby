//! Host-side file access to owned artifacts: locating one for a files
//! transfer, and paging binary content for `readArtifact`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::{owner, record, unavailable};
use crate::error::ToolError;
use crate::{CodeModeCaller, ToolScope};
use labby_runtime::path_safety::reject_existing_symlink_ancestors;

/// An owned artifact's file, located and size-checked for the host.
pub(crate) struct OpenedFile {
    pub(crate) path: PathBuf,
    pub(crate) size: u64,
    pub(crate) sha256_hex: String,
    pub(crate) content_type: String,
}

/// Locate an artifact `caller` owns under `store`, for a host-side transfer.
pub(crate) async fn opened_file(
    store: &Path,
    id: &str,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<OpenedFile, ToolError> {
    let owner = owner(caller, scope).map_err(|_| unavailable())?;
    let (root, record) = record(store, id, &owner).await?;
    labby_runtime::path_safety::reject_path_traversal(&record.receipt.path)?;
    let file = root.join(&record.receipt.path);
    reject_existing_symlink_ancestors(store, &file)?;
    let metadata = tokio::fs::metadata(&file)
        .await
        .map_err(|_| unavailable())?;
    if !metadata.is_file() || metadata.len() != record.receipt.bytes as u64 {
        return Err(unavailable());
    }
    Ok(OpenedFile {
        path: file,
        size: metadata.len(),
        sha256_hex: record.receipt.sha256,
        content_type: record.receipt.content_type,
    })
}

/// An artifact's verified bytes as read for `readArtifact`.
#[derive(Clone)]
pub(super) enum Body {
    Text(Arc<str>),
    Bytes(Arc<[u8]>),
}

impl Body {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Bytes(bytes) => bytes.len(),
        }
    }
}

/// One `readArtifact` page of binary content, base64-encoded. `offset` and
/// `length` count bytes of the file, not of the encoding.
pub(super) fn base64_slice(
    metadata: Value,
    bytes: &[u8],
    offset: usize,
    length: usize,
) -> Result<Value, ToolError> {
    use base64::Engine as _;
    if offset > bytes.len() {
        return Err(ToolError::InvalidParam {
            message: "artifact offset is past the end of the file".into(),
            param: "offset".into(),
        });
    }
    let end = offset.saturating_add(length).min(bytes.len());
    Ok(json!({
        "metadata": metadata,
        "encoding": "base64",
        "content": base64::engine::general_purpose::STANDARD.encode(&bytes[offset..end]),
        "offset": offset,
        "next_offset": if end < bytes.len() { Some(end) } else { None },
        "done": end == bytes.len(),
    }))
}

#[cfg(test)]
#[path = "artifact_access_binary_tests.rs"]
mod tests;
