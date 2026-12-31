//! Process-owned persistence foundation for the principal-scoped File Stash.
mod artifacts;
mod blob;
mod runtime;
mod schema;
mod store;
#[cfg(feature = "gateway")]
mod watches;
#[allow(unused_imports)]
pub(crate) use crate::access::AccessPrincipalId as PrincipalId;
#[allow(unused_imports)]
pub(crate) use artifacts::{NewArtifact, StashArtifact, StashVersion, name_key};
#[allow(unused_imports)]
pub(crate) use blob::{BlobStore, DownloadRelease, OpenedBlob, UploadAdmission};
#[allow(unused_imports)]
pub(crate) use runtime::{FileStashBlockedReason, FileStashRuntime, FileStashStatus};
#[allow(unused_imports)]
pub(crate) use schema::SCHEMA_VERSION;
#[allow(unused_imports)]
pub(crate) use store::{
    FileStashStore, FileStashStoreError, LinkTarget, ListFilter, MetadataMutation, MetadataReceipt,
    Reader, StashCursor, StashFile, StashGrant, StashLink, StashUsage, UploadMetadata,
    UploadReservation, is_temp_folder,
};
#[cfg(feature = "gateway")]
pub(crate) use watches::{WatchRefused, covers};
