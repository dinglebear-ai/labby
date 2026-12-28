//! The update controller's single-master transaction boundary.
//!
//! An admission observation is not a commit. Until a candidate has been
//! verified ready while quarantined, every failure is either a pre-release
//! rollback or an explicitly unsettled recovery. Once release might have been
//! attempted, restoring an old snapshot is unsafe even if its acknowledgement
//! was lost.
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Prepared,
    StopIntent,
    OldStopped,
    BackupVerified,
    CandidateInstallIntent,
    CandidateStarted,
    CandidateReady,
    ReleaseIntent,
    Committed,
    RollbackIntent,
    OldReady,
    OldReleaseIntent,
    RolledBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecoveryPolicy {
    /// No replacement was attempted; examine the old generation before
    /// cancelling its prepare/stop fence. Do not restore absent backup state.
    InspectOld,
    /// A verified backup exists and no admission release was attempted.
    RestoreBeforeRelease,
    /// Either generation might have accepted writes. Never automatically
    /// restore the old durable state, even when the acknowledgement was lost.
    InspectPossibleWrites,
}

impl Phase {
    pub(crate) fn recovery_policy(self) -> RecoveryPolicy {
        match self {
            Self::Prepared | Self::StopIntent | Self::OldStopped => RecoveryPolicy::InspectOld,
            Self::BackupVerified
            | Self::CandidateInstallIntent
            | Self::CandidateStarted
            | Self::CandidateReady
            | Self::RollbackIntent
            | Self::OldReady => RecoveryPolicy::RestoreBeforeRelease,
            Self::ReleaseIntent | Self::Committed | Self::OldReleaseIntent | Self::RolledBack => {
                RecoveryPolicy::InspectPossibleWrites
            }
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Deferred {
        reason: &'static str,
    },
    Committed,
    RolledBack {
        reason: &'static str,
    },
    RecoveryRequired {
        phase: Phase,
        /// Advisory for this last confirmed phase, never permission to restore.
        /// Recovery must reread the actual journal and verify current generation
        /// and admission; a failed write may have advanced the durable phase.
        recovery_policy: RecoveryPolicy,
        reason: &'static str,
    },
}

/// The backend owns the exact generation, supervisor, durable journal and
/// backup. Methods that return proof must fail closed on unknown outcomes;
/// they are not notifications or optimistic acknowledgements.
pub(crate) trait Backend {
    async fn prepare(&mut self) -> Result<bool>;
    async fn cancel_prepare(&mut self) -> Result<()>;
    async fn persist(&mut self, phase: Phase) -> Result<()>;
    /// Publish the old-image quarantine fence and commit its drained gate.
    async fn commit_stop_fence(&mut self) -> Result<()>;
    /// Stop only the exact committed old generation and prove it is stopped.
    async fn stop_old(&mut self) -> Result<()>;
    /// Export and verify the offline durable state, retaining the old image.
    async fn backup(&mut self) -> Result<()>;
    /// Install the exact verified candidate and start with its admission closed.
    async fn start_candidate(&mut self) -> Result<()>;
    /// Confirm actual application readiness and the exact quarantined process.
    async fn ready_candidate(&mut self) -> Result<()>;
    /// Open candidate admission once, then verify public readiness. A lost
    /// response or post-release readiness failure is not permission to restore.
    async fn release_candidate(&mut self) -> Result<()>;
    /// Stop the quarantined candidate, restore verified old state/image, and
    /// prove the old process is application-ready with admission still closed.
    async fn restore_old_quarantined(&mut self) -> Result<()>;
    async fn release_old(&mut self) -> Result<()>;
}

fn recovery(phase: Phase, reason: &'static str) -> Outcome {
    Outcome::RecoveryRequired {
        phase,
        recovery_policy: phase.recovery_policy(),
        reason,
    }
}

async fn rollback<B: Backend>(backend: &mut B, phase: Phase, reason: &'static str) -> Outcome {
    if backend.persist(Phase::RollbackIntent).await.is_err() {
        return recovery(
            phase,
            "Could not persist rollback intent; no admission release attempted",
        );
    }
    if backend.restore_old_quarantined().await.is_err() {
        return recovery(
            Phase::RollbackIntent,
            "Verified pre-admission rollback is incomplete",
        );
    }
    if backend.persist(Phase::OldReady).await.is_err() {
        return recovery(
            Phase::RollbackIntent,
            "Old generation ready but its journal update failed",
        );
    }
    if backend.persist(Phase::OldReleaseIntent).await.is_err() {
        return recovery(
            Phase::OldReady,
            "Old admission remains closed; release intent not durable",
        );
    }
    if backend.release_old().await.is_err() {
        return recovery(
            Phase::OldReleaseIntent,
            "Old admission release unconfirmed; do not restore over possible new writes",
        );
    }
    if backend.persist(Phase::RolledBack).await.is_err() {
        return recovery(
            Phase::OldReleaseIntent,
            "Old admission may be open; final journal update failed",
        );
    }
    Outcome::RolledBack { reason }
}

/// The only route to irreversible activation. Unknown work never reaches stop.
/// Each irreversible action follows a durable intent; a failed candidate may
/// roll back only before a release could have admitted new writes.
pub(crate) async fn execute<B: Backend>(backend: &mut B) -> Outcome {
    match backend.prepare().await {
        Ok(true) => {}
        Ok(false) | Err(_) => {
            // A lost prepare acknowledgement may still have acquired a
            // reversible lease. Cancel our exact transaction; expiry is the
            // second line of defence before commit.
            drop(backend.cancel_prepare().await);
            return Outcome::Deferred {
                reason: "Complete active-work proof unavailable; no stop attempted",
            };
        }
    }
    if backend.persist(Phase::Prepared).await.is_err() {
        drop(backend.cancel_prepare().await);
        return recovery(
            Phase::Prepared,
            "Could not persist prepare; retained recovery state may exist; no stop attempted",
        );
    }
    if backend.persist(Phase::StopIntent).await.is_err() {
        drop(backend.cancel_prepare().await);
        return recovery(
            Phase::Prepared,
            "Could not persist stop intent; no stop attempted",
        );
    }
    if backend.commit_stop_fence().await.is_err() {
        // The acknowledgement can be lost after the gate committed. Never
        // race it with a stop request on an unconfirmed fence.
        return recovery(
            Phase::StopIntent,
            "Committed stop fence unconfirmed; no stop attempted",
        );
    }
    if backend.stop_old().await.is_err() {
        return recovery(
            Phase::StopIntent,
            "Old generation stop unconfirmed; no backup or candidate activation attempted",
        );
    }
    if backend.persist(Phase::OldStopped).await.is_err() {
        return recovery(
            Phase::StopIntent,
            "Old generation stopped; journal update failed",
        );
    }
    if backend.backup().await.is_err() {
        return recovery(
            Phase::OldStopped,
            "Offline backup or its verification failed; no candidate activated",
        );
    }
    if backend.persist(Phase::BackupVerified).await.is_err() {
        return recovery(
            Phase::OldStopped,
            "Verified backup exists but its journal update failed",
        );
    }
    if backend
        .persist(Phase::CandidateInstallIntent)
        .await
        .is_err()
    {
        return recovery(
            Phase::BackupVerified,
            "Candidate install intent not durable; no candidate activated",
        );
    }
    if backend.start_candidate().await.is_err() {
        return rollback(
            backend,
            Phase::CandidateInstallIntent,
            "Candidate installation or start failed",
        )
        .await;
    }
    if backend.persist(Phase::CandidateStarted).await.is_err() {
        return rollback(
            backend,
            Phase::CandidateInstallIntent,
            "Candidate journal update failed",
        )
        .await;
    }
    if backend.ready_candidate().await.is_err() {
        return rollback(
            backend,
            Phase::CandidateStarted,
            "Candidate application readiness unverified",
        )
        .await;
    }
    if backend.persist(Phase::CandidateReady).await.is_err() {
        return rollback(
            backend,
            Phase::CandidateStarted,
            "Candidate readiness journal update failed",
        )
        .await;
    }
    if backend.persist(Phase::ReleaseIntent).await.is_err() {
        // No release call was made. The backend may have persisted the phase
        // before returning an error, so leave the candidate quarantined for an
        // operator rather than writing over ambiguous recovery evidence.
        return recovery(
            Phase::CandidateReady,
            "Release intent not confirmed durable; candidate remains quarantined",
        );
    }
    if backend.release_candidate().await.is_err() {
        return recovery(
            Phase::ReleaseIntent,
            "Candidate admission release unconfirmed; never restore over possible new writes",
        );
    }
    if backend.persist(Phase::Committed).await.is_err() {
        return recovery(
            Phase::ReleaseIntent,
            "Candidate admission may be open; final journal update failed",
        );
    }
    Outcome::Committed
}

#[cfg(test)]
mod tests;
