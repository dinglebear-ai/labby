//! Reading stored files into the text index. Everything here is best effort:
//! a file that cannot be indexed now is tried again by the next janitor pass,
//! and no save, read or delete waits for it or fails because of it.

use super::{BlobStore, FileStashStoreError, Result, open_regular, validate_blob_key};
use crate::file_stash::store::{TEXT_INDEX_MAX_BYTES, TextCandidate};
use std::io::Read as _;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Batches one janitor pass indexes at most, so that a large backlog is spread
/// over several passes instead of holding the janitor.
const MAX_BATCHES_PER_PASS: usize = 20;

/// The text of a stored blob, or `None` when it is too large or is not UTF-8
/// text. An error means it could not be read as the size it should have.
fn read_text(blobs: &std::fs::File, blob_key: &str, size_bytes: u64) -> Result<Option<String>> {
    if size_bytes > TEXT_INDEX_MAX_BYTES {
        return Ok(None);
    }
    validate_blob_key(blob_key)?;
    let mut bytes = Vec::new();
    open_regular(blobs, blob_key)?
        .take(TEXT_INDEX_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FileStashStoreError::Unavailable)?;
    if bytes.len() as u64 != size_bytes {
        return Err(FileStashStoreError::Integrity);
    }
    if bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}

impl BlobStore {
    /// Index one file's current content, or note that it holds no text.
    pub(super) async fn index_text_of(&self, file_id: String, blob_key: String, size_bytes: u64) {
        let candidate = TextCandidate {
            file_id,
            blob_key,
            size_bytes,
        };
        if let Err(error) = self.index_candidate(candidate).await {
            tracing::debug!(error_kind = %error, "file stash text indexing deferred");
        }
    }

    /// Index a file that was changed outside an upload, such as by restoring
    /// an older copy.
    pub(crate) async fn reindex_text(&self, file_id: String, blob_key: String, size_bytes: u64) {
        self.index_text_of(file_id, blob_key, size_bytes).await;
    }

    async fn index_candidate(&self, candidate: TextCandidate) -> Result<()> {
        let blobs = Arc::clone(&self.blobs);
        let (blob_key, size_bytes) = (candidate.blob_key.clone(), candidate.size_bytes);
        let text = tokio::task::spawn_blocking(move || read_text(&blobs, &blob_key, size_bytes))
            .await
            .map_err(|_| FileStashStoreError::Unavailable)??;
        self.store
            .set_file_text(candidate.file_id, candidate.blob_key, text)
            .await
    }

    /// Index files that are not indexed yet, a few batches at most. Returns
    /// how many were indexed.
    pub(crate) async fn index_missing_text(&self, cancel: &CancellationToken) -> Result<usize> {
        let batch_size = self.limits.janitor_batch_size;
        let mut indexed = 0;
        let mut after = String::new();
        for _ in 0..MAX_BATCHES_PER_PASS {
            let batch = self
                .store
                .files_without_text(after.clone(), batch_size)
                .await?;
            let full = batch.len() >= batch_size;
            for candidate in batch {
                if cancel.is_cancelled() {
                    return Ok(indexed);
                }
                after.clone_from(&candidate.file_id);
                // One that fails is passed over and tried again next time.
                match self.index_candidate(candidate).await {
                    Ok(()) => indexed += 1,
                    Err(error) => {
                        tracing::debug!(error_kind = %error, file_id = %after, "file stash text indexing deferred");
                    }
                }
            }
            if !full {
                break;
            }
            tokio::task::yield_now().await;
        }
        Ok(indexed)
    }
}
