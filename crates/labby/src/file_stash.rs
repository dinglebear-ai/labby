//! Process-owned persistence foundation for the principal-scoped File Stash.
mod blob;
mod runtime;
mod schema;
mod store;
#[allow(unused_imports)]
pub(crate) use crate::access::AccessPrincipalId as PrincipalId;
#[allow(unused_imports)]
pub(crate) use blob::{BlobStore, DownloadRelease, OpenedBlob, UploadAdmission};
#[allow(unused_imports)]
pub(crate) use runtime::{FileStashBlockedReason, FileStashRuntime, FileStashStatus};
#[allow(unused_imports)]
pub(crate) use schema::SCHEMA_VERSION;
#[allow(unused_imports)]
pub(crate) use store::{
    FileStashStore, FileStashStoreError, LinkTarget, MetadataMutation, MetadataReceipt,
    StashCursor, StashFile, StashGrant, StashLink, StashUsage, UploadMetadata, UploadReservation,
    is_temp_folder,
};
