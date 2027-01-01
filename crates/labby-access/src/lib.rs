//! Accounts, teams, roles and credentials, and the SQLite store that holds them.
//!
//! Nothing here knows about a surface: HTTP, MCP and CLI adapters, and the
//! gateway's own rules about who may do what, live in `labby`.

// Helpers written ahead of their callers. `labby` allowed them for these modules
// before they became a crate; the two that came from elsewhere say `warn` again.
#![allow(dead_code)]
#![cfg_attr(
    test,
    allow(
        clippy::await_holding_lock,
        clippy::bool_assert_comparison,
        clippy::err_expect,
        clippy::float_cmp,
        clippy::items_after_test_module,
        clippy::iter_on_single_items,
        clippy::manual_string_new,
        clippy::mem_replace_option_with_some,
        clippy::needless_borrows_for_generic_args,
        clippy::needless_raw_string_hashes,
        clippy::panic,
        clippy::single_char_pattern,
        clippy::single_element_loop,
        clippy::zombie_processes,
    )
)]

#[warn(dead_code)]
mod accounts_note;
pub use accounts_note::EVIDENCE_DIR;
mod artifact_distribution;
mod authority;
mod authorization;
mod bootstrap;
mod credential_schema;
mod credential_store;
mod credential_verifier;
mod domain;
mod durable_delegation;
pub use durable_delegation::DurableIdentityReference;
mod error;
mod gateway_credential;
mod health;
pub mod identity_move;
mod integrity;
mod loadout;
mod migrations;
pub use migrations::{MigrationEvidenceSource, SCHEMA_VERSION};
#[cfg(any(test, feature = "testkit"))]
pub mod migration_fixture;
pub mod owner_link;
mod read;
mod runtime;
#[warn(dead_code)]
pub mod secure_file;
mod store;
mod team;
mod team_provision;
#[cfg(any(test, feature = "testkit"))]
pub mod test_support;
mod workflow;

/// Durable principal identity resolved from a live [`labby_auth::PrincipalLink`]
/// by AccessStore. The private field prevents storage services from inventing
/// identities from actor keys or presentation metadata.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AccessPrincipalId(String);

#[derive(Clone, Debug, serde::Serialize)]
pub struct FileStashRecipient {
    pub principal_id: String,
    pub display_name: String,
}

impl AccessPrincipalId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn for_test(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Keeps AccessStore mutation admission leased after a fresh active-principal
/// read, so a grant commit can linearize ahead of recipient deactivation.
pub struct ActiveFileStashPrincipalLease {
    _guards: Vec<tokio::sync::OwnedRwLockReadGuard<()>>,
}

#[cfg(any(test, feature = "testkit"))]
pub use artifact_distribution::{
    ArtifactAssignmentDistributionRecord, ArtifactDistributionCeiling, ArtifactSourcePolicyRecord,
};
pub use artifact_distribution::{
    ArtifactAuthorityRecord, ArtifactAuthorityStatus, ArtifactDestinationPolicy,
    ArtifactDistributionAuthoritySnapshot, ArtifactDistributionGrants,
    ArtifactSubscriptionUpdatePolicy, ArtifactTransferDenyReason, ArtifactTransferMode,
    BeginManagedArtifactMirrorUpdate, ManagedArtifactMirror, ManagedArtifactMirrorMode,
    ManagedArtifactMirrorStatus, ManagedArtifactSubscription, StageArtifactAuthority,
    StageManagedArtifactMirror,
};
pub use authority::{
    ActionAuthoritySpec, AuthorityCeiling, AuthorityRequest, authorize_action,
    refresh_authority_epochs, resolve_personal_owner,
};
pub use authorization::{AuthorizeProjectInput, LibraryAccessSnapshot, ProjectPermissionSnapshot};
pub use bootstrap::{BootstrapOutcome, BootstrapOwnerInput};
pub use credential_store::{
    ActivateProofInput, ConsumeBootstrapInput, CredentialSnapshot, IssueCredentialInput,
    MutationOutcome,
};
pub use credential_verifier::{
    AccessCredentialAdapter, LiveAuthority, LiveAuthorityError, LiveAuthorityFuture,
    LiveAuthoritySnapshot, PeriodicRevalidator, ProtectedCredentialRequirements, SecurityAdmission,
    StoredBinding, admit_credential_issue_attempt, credential_generation_sql, scopes_within,
};
pub use domain::{Permission, ProjectRole, TeamRole};
pub use error::AccessStoreError;
pub use gateway_credential::PutTeamCredentialBinding;
pub use health::{AccessHealth, AccessHealthStatus, inspect_health, migration_guidance};
pub use labby_auth::AllowedUserRole;
pub use loadout::{AssignProjectLoadoutInput, AssignProjectLoadoutOutcome};
pub use read::SessionAuthoritySnapshot;
pub use runtime::{
    AccessBlockedReason, AccessRuntime, AccessRuntimeError, AccessRuntimeStatus, AccessSetupReason,
    OwnerBootstrapOffer,
};
pub use runtime::{
    AllowlistProvisionError, AllowlistRevocation, CredentialLifecycleError,
    TeamMemberProvisionError,
};
pub use runtime::{FileStashOwnerAuthorization, FileStashPrincipalResolutionError};
pub use store::{AccessStore, check_access_path, map_sqlite_error};
pub use team::{
    AcceptTeamInvitationInput, AddTeamMemberInput, AssignTeamProjectInput, CreateTeamInput,
    CreateTeamInvitationInput, PlatformAdministratorInput, TeamMembershipInput,
    TeamMembershipSnapshot, TeamSnapshot,
};
pub use team_provision::{
    AllowlistAdmission, AllowlistRevocationOutcome, TeamMemberProvisionOutcome,
};
pub use workflow::{
    OwnerBootstrapCaller, OwnerBootstrapError, bootstrap_owner, owner_bootstrap_admission,
};

#[cfg(test)]
mod facade_tests;
