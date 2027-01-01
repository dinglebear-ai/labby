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
#[allow(unused_imports)]
pub(crate) use crate::access::AccessPrincipalId as PrincipalId;
pub(crate) use approvals::{Asked, StashApprovals};
#[allow(unused_imports)]
pub(crate) use artifacts::{NewArtifact, StashArtifact, StashVersion, name_key};
#[allow(unused_imports)]
pub(crate) use blob::{BlobStore, DownloadRelease, OpenedBlob, UploadAdmission};
pub(crate) use changes::{StashChange, StashChanges, StashTold};
#[allow(unused_imports)]
pub(crate) use runtime::{FileStashBlockedReason, FileStashRuntime, FileStashStatus};
#[allow(unused_imports)]
pub(crate) use schema::SCHEMA_VERSION;
#[allow(unused_imports)]
pub(crate) use store::{
    DirectoryRows, FileStashStore, FileStashStoreError, LinkTarget, ListFilter, MetadataMutation,
    MetadataReceipt, NewPublicLink, PublicLink, Reader, StashCursor, StashFile, StashGrant,
    StashLink, StashUsage, TreeMatch, TreePosition, TreeQuery, UploadMetadata, UploadReservation,
    Visit, is_temp_folder, unix_now,
};
pub(crate) use visits::{LinkVisits, PendingVisit};
#[cfg(feature = "gateway")]
pub(crate) use watches::{StillAllowed, WatchRefused, covers};
