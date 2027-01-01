//! Saving a name again, and bringing back what a file held before.

use super::*;

pub(super) const REPLACE_PARAM: ParamSpec = ParamSpec {
    name: "replace",
    ty: "boolean",
    required: false,
    description: "Whether a name you already have in this folder is saved over; defaults to true. The file keeps its ID and URI, and what it held stays as an older version (the last 10 versions are kept, this one included). With false an existing name conflicts. An agent's saved artifact is never saved over",
};
pub(super) const RESTORE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    ParamSpec {
        name: "version",
        ty: "integer",
        required: true,
        description: "Number of the older version, from stash.versions",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

/// Which stored content one save made, and the file that holds it.
#[derive(Clone, Debug)]
pub(crate) struct SavedContent {
    pub(crate) file_id: String,
    pub(crate) blob_key: String,
}

/// The `version` to restore, a number from `stash.versions`.
pub(super) fn version_param(params: &Value) -> Result<i64, ToolError> {
    params
        .get("version")
        .and_then(Value::as_i64)
        .filter(|version| *version >= 1)
        .ok_or_else(|| invalid("version"))
}

impl FileStashService {
    /// Make an older version the newest one again. What the file held becomes
    /// an older version.
    pub(crate) async fn restore_version(
        &self,
        owner: &PrincipalId,
        file_id: &str,
        version: i64,
    ) -> Result<FileView, ToolError> {
        validate_id(file_id, "file_id")?;
        let (store, _) = self.stores().await?;
        let receipt = store
            .mutate_metadata_checked(
                owner.as_str().to_owned(),
                file_id.to_owned(),
                self.reader.clone(),
                crate::file_stash::MetadataMutation::RestoreVersion { version },
                || Ok::<(), ToolError>(()),
            )
            .await
            .map_err(map_error)??;
        match receipt {
            crate::file_stash::MetadataReceipt::File(file) => {
                self.reindex_text(&file).await;
                Ok((*file).into())
            }
            _ => Err(map_error(FileStashStoreError::Integrity)),
        }
    }

    /// Let a search find the text a file holds after its content changed
    /// without an upload. Best effort; the janitor catches up otherwise.
    pub(super) async fn reindex_text(&self, file: &StashFile) {
        if let Ok((_, blobs)) = self.stores().await {
            blobs
                .reindex_text(file.file_id.clone(), file.blob_key.clone(), file.size_bytes)
                .await;
        }
    }

    /// Take back a save that was stored and then refused by the final
    /// authority check. A new file is deleted. A file that the save replaced
    /// is not: it gets back what it held, and only the refused content goes.
    /// Whatever another save stored in the meantime stays.
    pub(crate) async fn undo_save(
        &self,
        owner: &PrincipalId,
        saved: &SavedContent,
    ) -> Result<(), ToolError> {
        let (store, blobs) = self.stores().await?;
        let refused = store
            .undo_save(
                owner.as_str().to_owned(),
                saved.file_id.clone(),
                saved.blob_key.clone(),
            )
            .await
            .map_err(map_error)?;
        blobs.remove_blobs(refused).await;
        if let Some(restored) = store
            .owned_files(
                owner.as_str().to_owned(),
                vec![saved.file_id.clone()],
                Reader::Person,
            )
            .await
            .ok()
            .and_then(|mut files| files.pop().flatten())
        {
            self.reindex_text(&restored).await;
        }
        Ok(())
    }
}

/// How a delete question mentions the older copies that go with the files.
pub(super) fn older_copies(files: &[StashFile]) -> String {
    let copies: u64 = files.iter().map(|file| file.version_count).sum();
    match (copies, files.len()) {
        (0, _) => String::new(),
        (1, 1) => " and its older copy".to_owned(),
        (copies, 1) => format!(" and its {copies} older copies"),
        (1, _) => ", and 1 older copy".to_owned(),
        (copies, _) => format!(", and their {copies} older copies"),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
