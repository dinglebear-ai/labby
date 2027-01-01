//! Process-owned persistence foundation for the principal-scoped File Stash.
mod approvals;
mod artifacts;
mod blob;
mod changes;
mod runtime;
mod schema;
mod store;
mod visits;
#[cfg(feature = "gateway")]
mod watches;
pub(crate) use crate::access::AccessPrincipalId as PrincipalId;
pub(crate) use approvals::{Asked, StashApprovals};
pub(crate) use artifacts::{NewArtifact, StashArtifact, StashVersion, name_key};
pub(crate) use blob::{BlobStore, DownloadRelease, OpenedBlob, UploadAdmission};
pub(crate) use changes::{StashChange, StashChanges, StashTold};
pub(crate) use runtime::{FileStashRuntime, FileStashStatus};
#[cfg(target_os = "linux")]
pub(crate) use schema::SCHEMA_VERSION;
pub(crate) use store::{
    AGENTS_FOLDER, FileStashStore, FileStashStoreError, LinkTarget, ListFilter, MetadataMutation,
    MetadataReceipt, NewPublicLink, PublicLink, Reader, StashCursor, StashFile, StashGrant,
    StashLink, StashUsage, TreePosition, TreeQuery, UploadMetadata, UploadReservation, Visit,
    is_temp_folder, unix_now,
};
pub(crate) use visits::{LinkVisits, PendingVisit};
#[cfg(feature = "gateway")]
pub(crate) use watches::{StillAllowed, WatchRefused, covers};
