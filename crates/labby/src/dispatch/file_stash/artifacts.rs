//! Artifacts that Labby saves for a person as their agents make them.

use super::*;
use crate::file_stash::{NewArtifact, StashVersion};

pub(super) const ARTIFACT_PARAM: ParamSpec = ParamSpec {
    name: "artifact_id",
    ty: "string",
    required: false,
    description: "Only the caller's artifact with this ID, which its canvas has as `instanceId`",
};
pub(super) const ACCESS_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    ParamSpec {
        name: "allowed",
        ty: "boolean",
        required: true,
        description: "Whether agents may find and read the file",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

#[derive(Debug, Serialize)]
pub(crate) struct VersionView {
    pub version: i64,
    pub size_bytes: u64,
    pub content_type: String,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_by: Option<String>,
}

impl From<StashVersion> for VersionView {
    fn from(one: StashVersion) -> Self {
        Self {
            version: one.version,
            size_bytes: one.size_bytes,
            content_type: one.content_type,
            created_at: one.created_at,
            saved_by: one.saved_by,
        }
    }
}

/// The content of an artifact, as it was when its agent made it.
pub(crate) struct ArtifactFile {
    pub name: String,
    pub content_type: String,
    pub file: std::fs::File,
    pub size: u64,
}

impl FileStashService {
    pub(crate) async fn versions(
        &self,
        principal: &PrincipalId,
        file_id: &str,
    ) -> Result<Vec<VersionView>, ToolError> {
        validate_id(file_id, "file_id")?;
        let (store, _) = self.stores().await?;
        let versions = store
            .versions(
                principal.as_str().to_owned(),
                file_id.to_owned(),
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?;
        Ok(versions.into_iter().map(Into::into).collect())
    }

    /// Save an artifact, as a new item or the next version of the one it has.
    /// `check` is asked last, before anything is written. Returns the item's
    /// ID, or `None` when it has this content already.
    pub(crate) async fn save_artifact<G>(
        &self,
        principal: &PrincipalId,
        artifact: NewArtifact,
        content: ArtifactFile,
        check: impl Future<Output = Result<G, ToolError>>,
    ) -> Result<Option<String>, ToolError> {
        let (name, _) = normalize_name(&content.name)?;
        let (store, blobs) = self.stores().await?;
        let owner = principal.as_str().to_owned();
        let known = store.has_artifact(owner.clone(), artifact.clone());
        if known.await.map_err(map_error)? {
            let _authority = check_final_authority(check).await?;
            let retitled = store.retitle_artifact(owner, artifact).await;
            return retitled.map(|()| None).map_err(map_error);
        }
        let (reservation, admission) = blobs
            .reserve_artifact(
                principal,
                name,
                content.content_type,
                artifact,
                content.size,
            )
            .await
            .map_err(map_error)?;
        let checked = check_final_authority(check).await;
        let cancel = CancellationToken::new();
        if checked.is_err() {
            // The upload then gives its reservation back.
            cancel.cancel();
        }
        let file = tokio::fs::File::from_std(content.file);
        let written = blobs
            .write_reserved(reservation, admission, file, cancel)
            .await;
        let _authority = checked?;
        written.map(Some).map_err(map_error)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
