use super::*;

#[derive(Default)]
struct Fixture {
    ready: bool,
    fail: Vec<&'static str>,
    fail_phase: Option<Phase>,
    calls: Vec<&'static str>,
    phases: Vec<Phase>,
}

impl Fixture {
    fn ready() -> Self {
        Self {
            ready: true,
            ..Self::default()
        }
    }
    fn step(&mut self, name: &'static str) -> Result<()> {
        self.calls.push(name);
        if self.fail.contains(&name) {
            anyhow::bail!("synthetic operation failure");
        }
        Ok(())
    }
}

impl Backend for Fixture {
    async fn prepare(&mut self) -> Result<bool> {
        self.step("prepare")?;
        Ok(self.ready)
    }
    async fn cancel_prepare(&mut self) -> Result<()> {
        self.step("cancel")
    }
    async fn persist(&mut self, phase: Phase) -> Result<()> {
        self.phases.push(phase);
        if self.fail_phase == Some(phase) {
            anyhow::bail!("synthetic journal failure");
        }
        Ok(())
    }
    async fn commit_stop_fence(&mut self) -> Result<()> {
        self.step("commit_fence")
    }
    async fn stop_old(&mut self) -> Result<()> {
        self.step("stop_old")
    }
    async fn backup(&mut self) -> Result<()> {
        self.step("backup")
    }
    async fn start_candidate(&mut self) -> Result<()> {
        self.step("start_candidate")
    }
    async fn ready_candidate(&mut self) -> Result<()> {
        self.step("ready_candidate")
    }
    async fn release_candidate(&mut self) -> Result<()> {
        self.step("release_candidate")
    }
    async fn restore_old_quarantined(&mut self) -> Result<()> {
        self.step("restore_old")
    }
    async fn release_old(&mut self) -> Result<()> {
        self.step("release_old")
    }
}

#[tokio::test]
async fn verified_handoff_requires_exact_order_and_durable_release_intent() {
    let mut backend = Fixture::ready();
    assert!(matches!(execute(&mut backend).await, Outcome::Committed));
    assert_eq!(
        backend.calls,
        [
            "prepare",
            "commit_fence",
            "stop_old",
            "backup",
            "start_candidate",
            "ready_candidate",
            "release_candidate"
        ]
    );
    assert_eq!(
        backend.phases,
        [
            Phase::Prepared,
            Phase::StopIntent,
            Phase::OldStopped,
            Phase::BackupVerified,
            Phase::CandidateInstallIntent,
            Phase::CandidateStarted,
            Phase::CandidateReady,
            Phase::ReleaseIntent,
            Phase::Committed
        ]
    );
}

#[tokio::test]
async fn unknown_prepare_cannot_reach_stop_or_candidate() {
    for lost_ack in [false, true] {
        let mut backend = Fixture {
            fail: if lost_ack { vec!["prepare"] } else { vec![] },
            ..Fixture::default()
        };
        assert!(matches!(
            execute(&mut backend).await,
            Outcome::Deferred { .. }
        ));
        assert_eq!(backend.calls, ["prepare", "cancel"]);
        assert!(backend.phases.is_empty());
    }
}

#[tokio::test]
async fn unconfirmed_stop_commit_or_backup_never_installs_candidate() {
    for (fail, calls, phase) in [
        (
            "commit_fence",
            vec!["prepare", "commit_fence"],
            Phase::StopIntent,
        ),
        (
            "stop_old",
            vec!["prepare", "commit_fence", "stop_old"],
            Phase::StopIntent,
        ),
        (
            "backup",
            vec!["prepare", "commit_fence", "stop_old", "backup"],
            Phase::OldStopped,
        ),
    ] {
        let mut backend = Fixture {
            fail: vec![fail],
            ..Fixture::ready()
        };
        assert!(
            matches!(execute(&mut backend).await, Outcome::RecoveryRequired { phase: actual, .. } if actual == phase)
        );
        assert_eq!(backend.calls, calls);
    }
}

#[tokio::test]
async fn candidate_failure_rolls_back_only_before_any_release() {
    for failure in ["start_candidate", "ready_candidate"] {
        let mut backend = Fixture {
            fail: vec![failure],
            ..Fixture::ready()
        };
        assert!(matches!(
            execute(&mut backend).await,
            Outcome::RolledBack { .. }
        ));
        assert!(!backend.calls.contains(&"release_candidate"));
        assert!(backend.calls.ends_with(&["restore_old", "release_old"]));
        assert!(backend.phases.ends_with(&[
            Phase::RollbackIntent,
            Phase::OldReady,
            Phase::OldReleaseIntent,
            Phase::RolledBack
        ]));
    }
}

#[tokio::test]
async fn release_uncertainty_and_journal_failure_never_restore_over_new_writes() {
    for (failure, phase_failure, expected_phase) in [
        (Some("release_candidate"), None, Phase::ReleaseIntent),
        (None, Some(Phase::Committed), Phase::ReleaseIntent),
        (None, Some(Phase::ReleaseIntent), Phase::CandidateReady),
    ] {
        let mut backend = Fixture {
            fail: failure.into_iter().collect(),
            fail_phase: phase_failure,
            ..Fixture::ready()
        };
        assert!(
            matches!(execute(&mut backend).await, Outcome::RecoveryRequired { phase, .. } if phase == expected_phase)
        );
        assert!(!backend.calls.contains(&"restore_old"));
        assert!(!backend.calls.contains(&"release_old"));
        if phase_failure == Some(Phase::ReleaseIntent) {
            assert!(!backend.calls.contains(&"release_candidate"));
        }
    }
}

#[tokio::test]
async fn rollback_uncertainty_keeps_admission_fenced_or_refuses_second_restore() {
    for (failure, expected_phase) in [
        ("restore_old", Phase::RollbackIntent),
        ("release_old", Phase::OldReleaseIntent),
    ] {
        let mut backend = Fixture {
            fail: vec!["ready_candidate", failure],
            ..Fixture::ready()
        };
        assert!(
            matches!(execute(&mut backend).await, Outcome::RecoveryRequired { phase, .. } if phase == expected_phase)
        );
        assert_eq!(
            backend
                .calls
                .iter()
                .filter(|&&call| call == "restore_old")
                .count(),
            1
        );
        assert!(!backend.calls.contains(&"release_candidate"));
    }
}

#[test]
fn recovery_after_either_release_intent_never_authorizes_snapshot_restore() {
    for phase in [
        Phase::ReleaseIntent,
        Phase::Committed,
        Phase::OldReleaseIntent,
        Phase::RolledBack,
    ] {
        assert_eq!(
            phase.recovery_policy(),
            RecoveryPolicy::InspectPossibleWrites
        );
    }
    for phase in [Phase::Prepared, Phase::StopIntent, Phase::OldStopped] {
        assert_eq!(phase.recovery_policy(), RecoveryPolicy::InspectOld);
    }
    for phase in [
        Phase::BackupVerified,
        Phase::CandidateInstallIntent,
        Phase::CandidateStarted,
        Phase::CandidateReady,
        Phase::RollbackIntent,
        Phase::OldReady,
    ] {
        assert_eq!(
            phase.recovery_policy(),
            RecoveryPolicy::RestoreBeforeRelease
        );
    }
}

#[tokio::test]
async fn uncertain_prepare_persistence_requires_recovery_without_stop() {
    let mut backend = Fixture {
        fail_phase: Some(Phase::Prepared),
        ..Fixture::ready()
    };
    assert!(matches!(
        execute(&mut backend).await,
        Outcome::RecoveryRequired {
            phase: Phase::Prepared,
            ..
        }
    ));
    assert_eq!(backend.calls, ["prepare", "cancel"]);
}
