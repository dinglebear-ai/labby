mod artifact_distribution;
mod authority;
mod authorization;
mod bootstrap;
mod credential_schema;
mod credential_store;
mod credential_verifier;
mod domain;
mod durable_delegation;
pub(crate) use durable_delegation::DurableIdentityReference;
mod error;
#[cfg(feature = "gateway")]
mod gateway_authority;
#[cfg(feature = "gateway")]
mod gateway_credential;
#[cfg(feature = "gateway")]
mod gateway_loadout;
mod health;
pub(crate) mod identity_move;
mod integrity;
mod loadout;
mod migrations;
pub(crate) mod offline_migration;
pub(crate) use migrations::MigrationEvidenceSource;
pub(crate) mod owner_link;
#[cfg(test)]
pub(crate) mod migration_fixture {
    pub(crate) const APPLICATION_ID: i64 = super::migrations::APPLICATION_ID;
    pub(crate) const DOMAIN_SCHEMA: &str = super::migrations::DOMAIN_SCHEMA;
    pub(crate) const V1_METADATA_SCHEMA: &str = super::migrations::V1_METADATA_SCHEMA;
    pub(crate) const V1_SCHEMA_FINGERPRINT: &str = super::migrations::V1_SCHEMA_FINGERPRINT;
    pub(crate) const V1_SCHEMA_VERSION: i64 = super::migrations::V1_SCHEMA_VERSION;

    /// Model the operator flow that follows a same-major backup restore: the
    /// restored legacy store is checkpointed and the resulting artifact is
    /// approved for activation. Returns the evidence source the next open must
    /// present, so a restore never migrates a legacy store implicitly.
    pub(crate) fn approve_restored_store(
        database: &std::path::Path,
        checkpoint: &std::path::Path,
        evidence: &std::path::Path,
    ) -> super::migrations::MigrationEvidenceSource {
        let source = rusqlite::Connection::open(database).expect("open restored access store");
        let found: i64 = source
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("restored schema version");
        source
            .execute("VACUUM INTO ?1", [checkpoint.to_string_lossy().as_ref()])
            .expect("checkpoint the restored store");
        drop(source);
        let digest = super::migrations::sha256_file(checkpoint).expect("checkpoint digest");
        std::fs::write(
            evidence,
            serde_json::to_vec(&serde_json::json!({
                "schema_version": "labby.access-migration-approval/v1",
                "operation_id": format!("restore-{found}-to-{}", super::migrations::SCHEMA_VERSION),
                "source_version": found,
                "target_version": super::migrations::SCHEMA_VERSION,
                "target_fingerprint": super::migrations::SCHEMA_FINGERPRINT,
                "checkpoint_path": checkpoint,
                "checkpoint_sha256": digest,
                "activate": true
            }))
            .expect("serialize approval"),
        )
        .expect("write approval");
        super::migrations::MigrationEvidenceSource::Path(evidence.to_path_buf())
    }
}
mod read;
mod runtime;
mod store;
mod team;
mod team_provision;
#[cfg(test)]
pub(crate) mod test_support;
mod workflow;

/// Durable principal identity resolved from a live [`labby_auth::PrincipalLink`]
/// by AccessStore. The private field prevents storage services from inventing
/// identities from actor keys or presentation metadata.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct AccessPrincipalId(String);

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct FileStashRecipient {
    pub(crate) principal_id: String,
    pub(crate) display_name: String,
}

impl AccessPrincipalId {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    #[cfg(test)]
    pub(crate) fn for_test(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Keeps AccessStore mutation admission leased after a fresh active-principal
/// read, so a grant commit can linearize ahead of recipient deactivation.
pub(crate) struct ActiveFileStashPrincipalLease {
    _guards: Vec<tokio::sync::OwnedRwLockReadGuard<()>>,
}

#[cfg(test)]
pub(crate) use artifact_distribution::{
    ArtifactAssignmentDistributionRecord, ArtifactDistributionCeiling, ArtifactSourcePolicyRecord,
};
pub(crate) use artifact_distribution::{
    ArtifactAuthorityRecord, ArtifactAuthorityStatus, ArtifactDestinationPolicy,
    ArtifactDistributionAuthoritySnapshot, ArtifactDistributionGrants,
    ArtifactSubscriptionUpdatePolicy, ArtifactTransferDenyReason, ArtifactTransferMode,
    BeginManagedArtifactMirrorUpdate, ManagedArtifactMirror, ManagedArtifactMirrorMode,
    ManagedArtifactMirrorStatus, ManagedArtifactSubscription, StageArtifactAuthority,
    StageManagedArtifactMirror,
};
pub(crate) use authority::{
    ActionAuthoritySpec, AuthorityCeiling, AuthorityRequest, authorize_action,
    refresh_authority_epochs, resolve_personal_owner,
};
pub(crate) use authorization::{
    AuthorizeProjectInput, LibraryAccessSnapshot, ProjectPermissionSnapshot,
};
pub(crate) use bootstrap::{BootstrapOutcome, BootstrapOwnerInput};
pub(crate) use credential_store::{
    ActivateProofInput, ConsumeBootstrapInput, CredentialSnapshot, IssueCredentialInput,
    MutationOutcome,
};
pub(crate) use credential_verifier::{
    AccessCredentialAdapter, LiveAuthority, LiveAuthorityError, LiveAuthorityFuture,
    LiveAuthoritySnapshot, PeriodicRevalidator, ProtectedCredentialRequirements, SecurityAdmission,
    StoredBinding, admit_credential_issue_attempt, credential_generation_sql, scopes_within,
};
pub(crate) use domain::{Permission, ProjectRole, TeamRole};
pub(crate) use error::AccessStoreError;
#[cfg(feature = "gateway")]
pub(crate) use gateway_authority::{
    GatewayActionAuthorization, authorize_gateway_action, filter_team_gateway_projection,
    gateway_denial_message, gateway_runtime_subject, gateway_transport_requires_admin,
    prepare_gateway_action_params,
};
#[cfg(feature = "gateway")]
pub(crate) use gateway_credential::PutTeamCredentialBinding;
#[cfg(feature = "gateway")]
pub(crate) use gateway_loadout::{
    ProjectRuntimeMcpCatalogContext, ProjectRuntimeMcpCatalogError,
    project_runtime_mcp_catalog_context,
};
pub(crate) use health::{AccessHealth, AccessHealthStatus, inspect_health, migration_guidance};
pub(crate) use labby_auth::AllowedUserRole;
pub(crate) use loadout::{AssignProjectLoadoutInput, AssignProjectLoadoutOutcome};
pub(crate) use read::SessionAuthoritySnapshot;
pub(crate) use runtime::{
    AccessBlockedReason, AccessRuntime, AccessRuntimeError, AccessRuntimeStatus, AccessSetupReason,
    OwnerBootstrapOffer,
};
pub(crate) use runtime::{
    AllowlistProvisionError, AllowlistRevocation, CredentialLifecycleError,
    TeamMemberProvisionError,
};
pub(crate) use runtime::{FileStashOwnerAuthorization, FileStashPrincipalResolutionError};
pub(crate) use store::AccessStore;
pub(crate) use team::{
    AcceptTeamInvitationInput, AddTeamMemberInput, AssignTeamProjectInput, CreateTeamInput,
    CreateTeamInvitationInput, PlatformAdministratorInput, TeamMembershipInput,
    TeamMembershipSnapshot, TeamSnapshot,
};
pub(crate) use team_provision::{
    AllowlistAdmission, AllowlistRevocationOutcome, TeamMemberProvisionOutcome,
};
pub(crate) use workflow::{
    OwnerBootstrapCaller, OwnerBootstrapError, bootstrap_owner, owner_bootstrap_admission,
};

#[cfg(test)]
mod facade_tests {
    #[test]
    fn bootstrap_facade_is_crate_private_callable() {
        fn accepts(_: super::BootstrapOwnerInput) {}
        fn returns(_: super::BootstrapOutcome) {}
        fn workflow_errors(_: super::OwnerBootstrapError) {}
        let _ = (accepts, returns, workflow_errors);
    }
}
