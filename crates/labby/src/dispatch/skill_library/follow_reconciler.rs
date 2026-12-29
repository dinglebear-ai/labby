//! Durable access reconciliation for managed Artifacts.
//!
//! One process-owned loop rechecks bounded batches of managed mirrors and removes the local copy
//! once its owner or assignment no longer permits it. Durable identity references are restored
//! only from AccessStore state.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::{StreamExt, stream};
use labby_runtime::artifacts::ArtifactError;
use thiserror::Error;

use crate::access::{
    AccessRuntime, AccessRuntimeError, AccessStoreError, ArtifactTransferDenyReason,
    ArtifactTransferMode, ManagedArtifactMirror, ManagedArtifactMirrorStatus,
};
use crate::dispatch::artifact_distribution::{
    ManagedArtifactCoordinator, ManagedArtifactDistributionError,
};
use crate::dispatch::error::ToolError;

use super::ProcessSkillLibraryRuntime;
use super::audit::{
    CanonicalArtifactId, SkillLibraryAuditEvent, SkillLibraryCorrelationId,
    SkillLibraryTerminalAudit, SkillLibraryTerminalOutcome, SkillLibraryTerminalStage,
    record_terminal_mutation,
};
use super::auth::{
    SkillLibraryAction, SkillLibraryAuthorizationError, authorize_durable_distribution_at_boundary,
};
use super::import::ImportAdapterError;

const RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub(in crate::dispatch) enum FollowReconcileError {
    #[error(transparent)]
    Runtime(#[from] AccessRuntimeError),
    #[error(transparent)]
    Access(#[from] AccessStoreError),
    #[error(transparent)]
    Artifact(#[from] ArtifactError),
    #[error(transparent)]
    Import(#[from] ImportAdapterError),
    #[error(transparent)]
    Distribution(#[from] ManagedArtifactDistributionError),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error("durable Artifact follow authorization is unavailable")]
    AuthorizationUnavailable,
    #[error("managed Artifact follow state is invalid: {0}")]
    State(&'static str),
}

/// Run the process-owned Skill Library reconciler. The lifecycle owner
/// retains this future; cancellation only stops admission of another tick,
/// never an already admitted durable reconciliation.
pub(crate) async fn run_owned(
    cancel: tokio_util::sync::CancellationToken,
    access_runtime: Arc<AccessRuntime>,
    runtime: Arc<ProcessSkillLibraryRuntime>,
    drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
) {
    let weak_access = Arc::downgrade(&access_runtime);
    let weak_runtime = Arc::downgrade(&runtime);
    drop(access_runtime);
    drop(runtime);
    let tick_drain = drain.clone();
    run_ticks(cancel, drain, RECONCILE_INTERVAL, move || {
        let drain = tick_drain.clone();
        let access = weak_access.upgrade();
        let runtime = weak_runtime.upgrade();
        async move {
            let (Some(access), Some(runtime)) = (access, runtime) else {
                return false;
            };
            if let Err(error) = tick(&access, &runtime, drain.as_ref()).await {
                // A failed inventory or interrupted reconciliation is not a
                // certificate that this generation has no outstanding work.
                withdraw_for_work(drain.as_ref());
                tracing::warn!(
                    kind = reconcile_error_kind(&error),
                    "managed Artifact reconciliation tick failed"
                );
            }
            true
        }
    })
    .await;
}

async fn run_ticks<F>(
    cancel: tokio_util::sync::CancellationToken,
    drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    cadence: Duration,
    mut tick: impl FnMut() -> F,
) where
    F: std::future::Future<Output = bool>,
{
    let mut interval = tokio::time::interval(cadence);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            _ = interval.tick() => {}
        }
        let _lease = match &drain {
            Some(source) => match source.enter() {
                Some(lease) => Some(lease),
                None => continue,
            },
            None => None,
        };
        if cancel.is_cancelled() || !tick().await {
            return;
        }
    }
}

#[cfg(test)]
mod rolling_tests;

/// Before explicit owner setup there can be no authorized follow work. This
/// is a waiting state, not a failed reconciliation or permission decision.
fn reconciliation_store(
    result: Result<crate::access::AccessStore, AccessRuntimeError>,
) -> Result<Option<crate::access::AccessStore>, FollowReconcileError> {
    match result {
        Ok(store) => Ok(Some(store)),
        Err(AccessRuntimeError::SetupRequired(_)) => {
            tracing::debug!(
                kind = "access_setup_required",
                "managed Artifact reconciliation waits for owner setup"
            );
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn withdraw_for_work(drain: Option<&Arc<dyn labby_runtime::RuntimeDrainSource>>) {
    if let Some(source) = drain {
        source.mark_unknown();
    }
}

async fn tick(
    access_runtime: &AccessRuntime,
    runtime: &ProcessSkillLibraryRuntime,
    drain: Option<&Arc<dyn labby_runtime::RuntimeDrainSource>>,
) -> Result<(), FollowReconcileError> {
    let started = tokio::time::Instant::now();
    let phase_budget = RECONCILE_INTERVAL / 3;
    let now = unix_seconds()?;
    let checked_before = now.saturating_sub(
        i64::try_from(RECONCILE_INTERVAL.as_secs())
            .map_err(|_| FollowReconcileError::State("follow_interval_out_of_range"))?,
    );
    let Some(store) = reconciliation_store(access_runtime.store().await)? else {
        return Ok(());
    };

    reconcile_due_mirrors_owned(
        &store,
        access_runtime,
        &runtime.service.store,
        now,
        checked_before,
        started + phase_budget,
        drain,
    )
    .await?;

    // Restriction commits before the purge; retry any purge an earlier tick could not finish.
    for mirror in store.managed_artifact_mirrors_pending_purge(64).await? {
        if started.elapsed() >= phase_budget * 2 {
            break;
        }
        // A nonempty pending purge can have durable partial outcomes.
        // The local tick lease does not establish remote/import settlement.
        withdraw_for_work(drain);
        let mirror_id = mirror.mirror_id.clone();
        let restriction = mirror.status;
        if let Err(error) =
            restrict(&store, &runtime.service.store, &mirror, restriction, now).await
        {
            tracing::warn!(
                mirror_id,
                kind = reconcile_error_kind(&error),
                "managed Artifact purge retry failed"
            );
        }
    }

    Ok(())
}

#[cfg(test)]
pub(crate) async fn reconcile_due_mirrors(
    store: &crate::access::AccessStore,
    access_runtime: &AccessRuntime,
    artifacts: &Arc<labby_runtime::artifacts::ArtifactStore>,
    now: i64,
    checked_before: i64,
    deadline: tokio::time::Instant,
) -> Result<(), AccessStoreError> {
    reconcile_due_mirrors_owned(
        store,
        access_runtime,
        artifacts,
        now,
        checked_before,
        deadline,
        None,
    )
    .await
}

async fn reconcile_due_mirrors_owned(
    store: &crate::access::AccessStore,
    access_runtime: &AccessRuntime,
    artifacts: &Arc<labby_runtime::artifacts::ArtifactStore>,
    now: i64,
    checked_before: i64,
    deadline: tokio::time::Instant,
    drain: Option<&Arc<dyn labby_runtime::RuntimeDrainSource>>,
) -> Result<(), AccessStoreError> {
    // Drain additional batches while the authority phase has spare capacity.
    for _ in 0..10 {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let mirrors = store
            .managed_artifact_mirrors_for_reconciliation(checked_before, 64)
            .await?;
        let batch_len = mirrors.len();
        stream::iter(mirrors)
            .take_while(|_| std::future::ready(tokio::time::Instant::now() < deadline))
            .for_each_concurrent(4, |mirror| async move {
                // Before any actual nonempty work, withdraw the idle
                // generation proof. Per-mirror errors are logged and retried
                // as before, never silently converted to settlement.
                withdraw_for_work(drain);
                let mirror_id = mirror.mirror_id.clone();
                if let Err(error) =
                    reconcile_managed_authority(access_runtime, artifacts, mirror, now).await
                {
                    tracing::warn!(
                        mirror_id,
                        kind = reconcile_error_kind(&error),
                        "managed Artifact authority reconciliation failed"
                    );
                }
            })
            .await;

        if batch_len < 64 {
            break;
        }
    }

    Ok(())
}

pub(in crate::dispatch) async fn reconcile_managed_authority(
    access_runtime: &AccessRuntime,
    artifacts: &Arc<labby_runtime::artifacts::ArtifactStore>,
    mirror: ManagedArtifactMirror,
    now: i64,
) -> Result<(), FollowReconcileError> {
    let store = access_runtime.store().await?;
    let mirror = store
        .mark_managed_artifact_mirror_checked(mirror.mirror_id, now)
        .await?;
    let target = CanonicalArtifactId::parse(mirror.source_artifact_id.clone())?;
    let correlation = SkillLibraryCorrelationId::server("artifact-managed-reconcile");
    let (action, mode) = match mirror.mode {
        crate::access::ManagedArtifactMirrorMode::Pinned => {
            (SkillLibraryAction::Pin, ArtifactTransferMode::Pin)
        }
        crate::access::ManagedArtifactMirrorMode::Followed => (
            SkillLibraryAction::FollowUpdate,
            ArtifactTransferMode::Follow,
        ),
    };
    let (_, decision) = match authorize_durable_distribution_at_boundary(
        access_runtime,
        &mirror.identity_ref_json,
        &mirror.authorization_project_id,
        mirror.authorization_team_id.clone(),
        action,
        &target,
        &correlation,
    )
    .await
    {
        Ok(decision) => decision,
        Err(SkillLibraryAuthorizationError::Denied) => {
            restrict(
                &store,
                artifacts,
                &mirror,
                ManagedArtifactMirrorStatus::AccessRevoked,
                now,
            )
            .await?;
            return Ok(());
        }
        Err(SkillLibraryAuthorizationError::Unavailable) => {
            return Err(FollowReconcileError::AuthorizationUnavailable);
        }
    };
    if decision.authority.principal_id != mirror.owner_principal_id {
        return Err(FollowReconcileError::State("managed_mirror_owner_mismatch"));
    }

    let policy = store
        .managed_artifact_policy_decision(
            mirror.source_provider_authority.clone(),
            mirror.source_artifact_id.clone(),
            mirror.source_assignment_id.clone(),
            decision.authority.grants,
            mode,
        )
        .await?;
    if !policy.allowed {
        record_terminal(&decision.audit, &mirror.source_revision_id, false);
        restrict(
            &store,
            artifacts,
            &mirror,
            restriction_for_denial(policy.denied_by),
            now,
        )
        .await?;
    }
    Ok(())
}

async fn restrict(
    store: &crate::access::AccessStore,
    artifacts: &Arc<labby_runtime::artifacts::ArtifactStore>,
    mirror: &ManagedArtifactMirror,
    restriction: ManagedArtifactMirrorStatus,
    now: i64,
) -> Result<(), FollowReconcileError> {
    let coordinator = ManagedArtifactCoordinator::new(store.clone(), Arc::clone(artifacts));
    coordinator
        .restrict_and_purge_managed_mirror(mirror.mirror_id.clone(), restriction, now)
        .await?;
    Ok(())
}

fn restriction_for_denial(
    reason: Option<ArtifactTransferDenyReason>,
) -> ManagedArtifactMirrorStatus {
    match reason {
        Some(
            ArtifactTransferDenyReason::PublisherPolicy
            | ArtifactTransferDenyReason::PublicationState
            | ArtifactTransferDenyReason::LicensePolicy
            | ArtifactTransferDenyReason::Takedown,
        ) => ManagedArtifactMirrorStatus::SourceWithdrawn,
        Some(
            ArtifactTransferDenyReason::CallerPermission
            | ArtifactTransferDenyReason::AssignmentPolicy
            | ArtifactTransferDenyReason::DestinationPolicy,
        )
        | None => ManagedArtifactMirrorStatus::AccessRevoked,
    }
}

fn record_terminal(audit: &SkillLibraryAuditEvent, revision_id: &str, committed: bool) {
    let terminal = SkillLibraryTerminalAudit::new(
        if committed {
            SkillLibraryTerminalOutcome::Committed
        } else {
            SkillLibraryTerminalOutcome::Failed
        },
        SkillLibraryTerminalStage::Commit,
    )
    .with_revision_id(revision_id);
    if !record_terminal_mutation(audit, terminal) {
        tracing::warn!(
            service = "skill_library",
            action = ?audit.action,
            "terminal auto-follow Artifact audit event was not retained"
        );
    }
}

fn unix_seconds() -> Result<i64, FollowReconcileError> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| FollowReconcileError::State("system_clock_unavailable"))?
        .as_secs();
    i64::try_from(seconds).map_err(|_| FollowReconcileError::State("system_clock_out_of_range"))
}

fn reconcile_error_kind(error: &FollowReconcileError) -> &'static str {
    match error {
        FollowReconcileError::Runtime(_) => "access_runtime",
        FollowReconcileError::Access(_) => "access_store",
        FollowReconcileError::Artifact(_) => "artifact",
        FollowReconcileError::Import(_) => "source",
        FollowReconcileError::Distribution(_) => "distribution",
        FollowReconcileError::Tool(error) => match error.kind() {
            "not_found" => "not_found",
            "forbidden" => "forbidden",
            "service_unavailable" => "service_unavailable",
            "rate_limited" => "rate_limited",
            _ => "tool",
        },
        FollowReconcileError::AuthorizationUnavailable => "authorization_unavailable",
        FollowReconcileError::State(_) => "state",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coco_follow_reconciliation_waits_only_for_setup() {
        use crate::access::{AccessBlockedReason, AccessSetupReason};
        for reason in [
            AccessSetupReason::Missing,
            AccessSetupReason::Uninitialized,
            AccessSetupReason::MigrationRequired { found: 8 },
            AccessSetupReason::ProofPending,
        ] {
            assert!(
                reconciliation_store(Err(AccessRuntimeError::SetupRequired(reason)))
                    .unwrap()
                    .is_none()
            );
        }
        for reason in [
            AccessBlockedReason::Insecure,
            AccessBlockedReason::Corrupt,
            AccessBlockedReason::NewerSchema,
            AccessBlockedReason::Locked,
            AccessBlockedReason::ReadOnly,
            AccessBlockedReason::Unavailable,
        ] {
            assert!(matches!(
                reconciliation_store(Err(AccessRuntimeError::Blocked(reason))),
                Err(FollowReconcileError::Runtime(AccessRuntimeError::Blocked(
                    _
                )))
            ));
        }
    }

    #[test]
    fn denial_restriction_distinguishes_source_withdrawal_from_access_revocation() {
        for reason in [
            ArtifactTransferDenyReason::PublisherPolicy,
            ArtifactTransferDenyReason::PublicationState,
            ArtifactTransferDenyReason::LicensePolicy,
            ArtifactTransferDenyReason::Takedown,
        ] {
            assert_eq!(
                restriction_for_denial(Some(reason)),
                ManagedArtifactMirrorStatus::SourceWithdrawn
            );
        }
        for reason in [
            ArtifactTransferDenyReason::CallerPermission,
            ArtifactTransferDenyReason::AssignmentPolicy,
            ArtifactTransferDenyReason::DestinationPolicy,
        ] {
            assert_eq!(
                restriction_for_denial(Some(reason)),
                ManagedArtifactMirrorStatus::AccessRevoked
            );
        }
    }
}
