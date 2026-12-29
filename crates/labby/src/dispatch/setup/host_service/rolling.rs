//! Canonical Linux service adapter for the single-master update controller.
//! It is reachable only after the verified release advertises the full rolling
//! capability and the old daemon provides an authoritative, committed fence.
use super::*;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};

use crate::self_update::handoff::{self, Backend, Outcome, Phase};
use crate::self_update::rolling::{ControlRequest, Observation, control};
use crate::self_update::staging::{self, StagedRelease};

const JOURNAL_ROOT: &str = "/var/lib/labby/rolling-update-journal";
const GUARD_FILE: &str = "/usr/local/bin/.labby-install/rolling-update-pending";
const MARKER: &str = "rolling-update-quarantine.json";
const BACKUP_HOME: &str = "/home/labby";
const RUNUSER: &str = "/usr/sbin/runuser";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
const STATE_TIMEOUT: Duration = Duration::from_mins(10);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    id: String,
    phase: Phase,
    old_pid: u32,
    previous_sha256: String,
    candidate_sha256: String,
    candidate: PathBuf,
    backup: PathBuf,
    #[serde(default)]
    backup_manifest_sha256: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u8,
    id: String,
    expected_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<crate::durable_state::CandidateRecoveryReference>,
}

#[derive(Debug, Deserialize)]
struct StateProof {
    operation: String,
    committed: bool,
    entries_verified: usize,
    manifest_version: u32,
    undid_interrupted_restore: bool,
    maintenance_warning: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReadyProof {
    status: String,
    pid: Option<u32>,
    mode: Option<String>,
    capability_profile: Option<String>,
    degraded: Option<Vec<String>>,
    pending: Option<Vec<String>>,
}

struct SystemdBackend<'a> {
    stage: &'a StagedRelease,
    directory: &'a Path,
    root: PathBuf,
    address: LocalAddress,
    old_pid: u32,
    previous_sha256: String,
    recovery_key_path: PathBuf,
    _bridge_admission: crate::installation::bridge_lock::TransitionLease,
    uid: nix::unistd::Uid,
    gid: nix::unistd::Gid,
    id: String,
    backup: Option<PathBuf>,
    backup_manifest_sha256: Option<String>,
    ready_pid: Option<u32>,
}

fn deferred(reason: &'static str) -> Outcome {
    Outcome::Deferred { reason }
}

/// The ordinary host-service mutation path must not bypass an unfinished
/// rolling transition. A corrupt/unknown journal also requires recovery.
pub(super) fn pending_journal() -> bool {
    pending_journal_at(Path::new(JOURNAL_ROOT), Path::new(GUARD_FILE))
}

/// The read-only status projection distinguishes a private journal that this
/// caller cannot inspect from a confirmed pending transaction. Mutations keep
/// the stricter fail-closed predicate above.
pub(super) fn journal_status() -> Option<String> {
    if nix::unistd::Uid::effective().is_root() {
        return pending_journal().then(|| "rolling_update_recovery_required".to_owned());
    }
    unprivileged_journal_status(
        fs::symlink_metadata(JOURNAL_ROOT).map(|_| ()),
        fs::symlink_metadata(GUARD_FILE).map(|_| ()),
    )
    .map(str::to_owned)
}

fn unprivileged_journal_status(
    journal: std::io::Result<()>,
    guard: std::io::Result<()>,
) -> Option<&'static str> {
    if guard.is_ok() {
        return Some("rolling_update_recovery_required");
    }
    // The controller creates the journal before the guard. An absent journal
    // is normal, and an unprivileged status caller may not traverse the
    // legacy install metadata directory. This is not mutation authorization.
    if journal.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
        return None;
    }
    Some("rolling_update_journal_unverified")
}

fn pending_journal_at(journal: &Path, guard: &Path) -> bool {
    match fs::symlink_metadata(guard) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return true,
    }
    match fs::symlink_metadata(journal) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Ok(metadata)
            if metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == nix::unistd::Uid::effective().as_raw()
                && metadata.mode() & 0o077 == 0 => {}
        _ => return true,
    }
    let record_path = journal.join("transaction.json");
    let Ok(metadata) = fs::symlink_metadata(&record_path) else {
        return true;
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.uid() != nix::unistd::Uid::effective().as_raw()
        || metadata.mode() & 0o077 != 0
        || metadata.len() > CAPTURE_BYTES as u64
    {
        return true;
    }
    let record = fs::read(record_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Journal>(&bytes).ok());
    !record.is_some_and(|record| {
        record.version == 1
            && !record.id.is_empty()
            && matches!(record.phase, Phase::Committed | Phase::RolledBack)
    })
}

pub(super) async fn activate(directory: &Path, stage: &StagedRelease) -> Outcome {
    if !nix::unistd::Uid::effective().is_root()
        || Path::new(SYSTEM_BINARY).parent() != Some(directory)
    {
        return deferred(
            "Rolling activation requires the explicit root-owned canonical Linux system service",
        );
    }
    let paths = match crate::installation::InstallationPaths::resolve() {
        Ok(paths) if paths.root() == Path::new(SERVICE_INSTALLATION_ROOT) => paths,
        _ => {
            return deferred(
                "Select the canonical system service LABBY_HOME before rolling activation",
            );
        }
    };
    if fs::symlink_metadata(JOURNAL_ROOT).is_ok()
        || pending_journal()
        || Path::new(HOST_SERVICE_ROLLBACK_JOURNAL).exists()
        || directory.join(".labby-install/activation-journal").exists()
        || directory.join(".labby-install/receipt").exists()
        || paths.root().join(MARKER).exists()
    {
        return deferred(
            "Existing install receipt, quarantine or recovery transaction requires explicit operator maintenance",
        );
    }
    // The locks remain held through release/rollback. A concurrent service or
    // standalone installer cannot replace the running executable.
    let _locks = match acquire_binary_transaction_locks() {
        Ok(locks) => locks,
        Err(_) => return deferred("An installation or host service transaction is already active"),
    };
    let backend = SystemdBackend::preflight(directory, stage, paths.root().to_path_buf()).await;
    match backend {
        Ok(mut backend) => handoff::execute(&mut backend).await,
        Err(_) => deferred(
            "Canonical service, exact running image, or safe supervisor topology could not be verified",
        ),
    }
}

impl<'a> SystemdBackend<'a> {
    async fn preflight(
        directory: &'a Path,
        stage: &'a StagedRelease,
        root: PathBuf,
    ) -> Result<Self> {
        ensure!(
            unit_file_is_current(&unit_path()),
            "unsupported service unit"
        );
        let snapshot = HostServiceSnapshot::capture(&unit_path()).await?;
        ensure!(
            snapshot.active == CapturedActiveState::Active
                && snapshot.dropins.files.is_empty()
                && snapshot.watchdog_active == CapturedActiveState::Inactive
                && snapshot.watchdog_timer.is_none()
                && snapshot.watchdog_service.is_none()
                && snapshot.watchdog_escalation.is_none(),
            "unsupported service overrides or watchdog"
        );
        ensure!(Path::new(RUNUSER).is_file(), "runuser unavailable");
        ensure!(
            !pending_journal()
                && fs::symlink_metadata(JOURNAL_ROOT).is_err()
                && !Path::new(HOST_SERVICE_ROLLBACK_JOURNAL).exists()
                && !directory.join(".labby-install/activation-journal").exists()
                && !directory.join(".labby-install/receipt").exists()
                && fs::symlink_metadata(root.join(MARKER)).is_err(),
            "another recovery transition exists"
        );
        staging::revalidate(directory, stage).await?;
        // The controller holds both canonical installation transaction locks.
        // Verify the exact staged generation before executing even its
        // isolated read-only capability probe.
        ensure!(
            crate::self_update::rolling::candidate_capability(stage)
                .await?
                .supports_handoff(),
            "candidate rolling capability unavailable"
        );
        let user = nix::unistd::User::from_name("labby")?.context("service user unavailable")?;
        let metadata = fs::symlink_metadata(&root)?;
        ensure!(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == user.uid.as_raw()
                && metadata.mode() & 0o077 == 0,
            "installation owner or privacy unverified"
        );
        // The service user prepared this lock during normal startup. If
        // any local messaging bridge is alive, defer before Prepare. Hold
        // through the complete transition; offline child takes a distinct
        // store lock, so it cannot deadlock on this admission owner.
        let bridge_admission =
            crate::installation::bridge_lock::TransitionLease::acquire(&root, user.uid)?;
        // State CLI intentionally does not load dotenv. Carry only the
        // resolved external key path into the exact same service-user
        // environment used by offline export/verify/restore. Check before
        // admission changes or the old daemon stops.
        let recovery_key_path = std::env::var_os(crate::durable_state::RECOVERY_KEY_ENV)
            .map(PathBuf::from)
            .context("recovery authentication key path unavailable")?;
        let status = tokio::time::timeout(
            Duration::from_secs(5),
            service_user_command(&root, &recovery_key_path)
                .args(["internal", "recovery-key-check"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await??;
        ensure!(
            status.success(),
            "service-user recovery key preflight failed"
        );
        let previous_sha256 = stage
            .previous_sha256
            .clone()
            .context("no prior image digest")?;
        let address = configured_local_address()?;
        let (state, old_pid) = systemctl_service_identity().await?;
        let old_pid = old_pid.context("old service process unknown")?;
        ensure!(
            state.as_deref() == Some("active")
                && image_digest(old_pid).await? == previous_sha256
                && readiness_owner_matches(Some(old_pid), address.port).await?,
            "old image or owner mismatch"
        );
        verify_ready(&address, old_pid).await?;
        Ok(Self {
            stage,
            directory,
            root,
            address,
            old_pid,
            previous_sha256,
            recovery_key_path,
            _bridge_admission: bridge_admission,
            uid: user.uid,
            gid: user.gid,
            id: uuid::Uuid::new_v4().to_string(),
            backup: None,
            backup_manifest_sha256: None,
            ready_pid: None,
        })
    }

    async fn observation(
        &self,
        action: &str,
        candidate: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Observation> {
        let request = ControlRequest {
            action,
            id: &self.id,
            candidate_sha256: candidate,
            timeout_ms,
        };
        tokio::time::timeout(CONTROL_TIMEOUT, control(&self.root, &request)).await?
    }

    fn old_generation(&self, report: &Observation) -> bool {
        report.pid == self.old_pid
            && report.binary_sha256.as_deref() == Some(self.previous_sha256.as_str())
    }

    fn drained(&self, report: &Observation, phase: &str) -> bool {
        self.old_generation(report)
            && report.phase == phase
            && report.application_ready == Some(true)
            && report.handoff_ready == Some(true)
            && report.external_local_clear == Some(true)
            && report.active_work == "zero"
            && report.http_requests == Some(0)
            && report.upgraded_connections == Some(0)
            && report.candidate_sha256.as_deref() == Some(self.stage.sha256.as_str())
    }

    fn marker(&self) -> Result<Option<Marker>> {
        let path = self.root.join(MARKER);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == self.uid.as_raw()
                && metadata.mode() & 0o077 == 0
                && metadata.nlink() == 1
                && metadata.len() <= 4096,
            "quarantine marker unverified"
        );
        let marker: Marker = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            marker.id == self.id
                && matches!((marker.version, &marker.recovery), (1, None) | (2, Some(_))),
            "foreign quarantine marker"
        );
        Ok(Some(marker))
    }

    fn write_marker(&self, expected: &str) -> Result<()> {
        // Existing markers are accepted only for this exact transaction.
        self.marker()?;
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600))?;
        nix::unistd::chown(file.path(), Some(self.uid), Some(self.gid))?;
        let recovery = self
            .backup_manifest_sha256
            .as_ref()
            .map(|digest| {
                Ok::<_, anyhow::Error>(crate::durable_state::CandidateRecoveryReference {
                    bundle: self.backup.clone().context("backup path missing")?,
                    manifest_sha256: digest.clone(),
                    key_path: self.recovery_key_path.clone(),
                })
            })
            .transpose()?;
        serde_json::to_writer(
            &mut file,
            &Marker {
                version: if recovery.is_some() { 2 } else { 1 },
                id: self.id.clone(),
                expected_sha256: expected.to_owned(),
                recovery,
            },
        )?;
        file.as_file_mut().sync_all()?;
        file.persist(self.root.join(MARKER))
            .map_err(|error| error.error)?;
        sync_parent_directory(&self.root)?;
        Ok(())
    }

    async fn stopped(&self) -> Result<()> {
        let (state, pid) = systemctl_service_identity().await?;
        ensure!(
            matches!(state.as_deref(), Some("inactive" | "failed")) && pid.is_none(),
            "service stop not proven"
        );
        Ok(())
    }

    async fn ready_image(&self, expected: &str) -> Result<u32> {
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        loop {
            if tokio::time::Instant::now() >= deadline {
                bail!("quarantined application readiness deadline");
            }
            if let Ok((Some(state), Some(pid))) = systemctl_service_identity().await
                && state == "active"
                && image_digest(pid).await.ok().as_deref() == Some(expected)
                && let Ok(report) = self.observation("status", None, None).await
                && quarantined_readiness_proof(&report, pid, expected)
                && readiness_owner_matches(Some(pid), self.address.port)
                    .await
                    .unwrap_or(false)
            {
                return Ok(pid);
            }
            tokio::time::sleep(READY_POLL_INTERVAL).await;
        }
    }

    async fn release_image(&self, expected: &str) -> Result<()> {
        let pid = self
            .ready_pid
            .context("candidate readiness was not proven")?;
        let (state, actual_pid) = systemctl_service_identity().await?;
        ensure!(
            state.as_deref() == Some("active")
                && actual_pid == Some(pid)
                && image_digest(pid).await? == expected,
            "ready generation changed before release"
        );
        let report = self.observation("release", Some(expected), None).await?;
        ensure!(
            report.phase == "open"
                && report.application_ready == Some(true)
                && report.pid == pid
                && report.binary_sha256.as_deref() == Some(expected)
                && report.candidate_sha256.as_deref() == Some(expected),
            "release acknowledgement unverified"
        );
        // The candidate owns marker retirement before admission opens, not the
        // controller after receiving the response. Unknown retirement is a
        // release uncertainty, never a signal to restore an old snapshot.
        ensure!(
            fs::symlink_metadata(self.root.join(MARKER))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "quarantine marker retirement unconfirmed"
        );
        // Ingress is admitted now. Public readiness must be verified after
        // release, not through the closed HTTP gate. Failure here is a
        // post-release uncertainty; handoff must never restore over writes.
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        loop {
            self.verify_released_generation(pid, expected).await?;
            if verify_ready(&self.address, pid).await.is_ok() {
                // Public health and ready are separate requests. Recheck
                // exact ownership after both, not just before the probe.
                self.verify_released_generation(pid, expected).await?;
                return Ok(());
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "released public readiness unconfirmed"
            );
            tokio::time::sleep(READY_POLL_INTERVAL).await;
        }
    }

    async fn verify_released_generation(&self, pid: u32, expected: &str) -> Result<()> {
        let (state, actual_pid) = systemctl_service_identity().await?;
        ensure!(
            state.as_deref() == Some("active")
                && actual_pid == Some(pid)
                && image_digest(pid).await? == expected
                && readiness_owner_matches(Some(pid), self.address.port).await?,
            "released generation ownership unverified"
        );
        Ok(())
    }

    async fn state_command(&self, operation: &str) -> Result<StateProof> {
        self.stopped().await?;
        let backup = self.backup.as_ref().context("backup path missing")?;
        let mut command = service_user_command(&self.root, &self.recovery_key_path);
        command
            .args(["--json", "state", operation])
            .arg(if operation == "export" {
                "--output"
            } else {
                "--bundle"
            })
            .arg(backup)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        if operation == "restore" {
            command.arg("--yes");
        }
        let output = tokio::time::timeout(STATE_TIMEOUT, command.output()).await??;
        ensure!(
            output.status.success() && output.stdout.len() <= CAPTURE_BYTES,
            "offline state command failed"
        );
        state_proof(operation, &output.stdout)
    }
}

/// Exactly the same narrowly scoped environment for key preflight and
/// authenticated offline state operations. No recovery key bytes enter argv.
fn service_user_command(root: &Path, recovery_key_path: &Path) -> Command {
    let mut command = Command::new(RUNUSER);
    command
        .env_clear()
        .env("HOME", BACKUP_HOME)
        .env("LABBY_HOME", root)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("XDG_CACHE_HOME", "/home/labby/.cache")
        .env("XDG_CONFIG_HOME", "/home/labby/.config")
        .env("XDG_DATA_HOME", "/home/labby/.local/share")
        .env(crate::durable_state::RECOVERY_KEY_ENV, recovery_key_path)
        .args(["-u", "labby", "--", SYSTEM_BINARY])
        .kill_on_drop(true)
        .stdin(Stdio::null());
    command
}

fn quarantined_readiness_proof(report: &Observation, pid: u32, expected: &str) -> bool {
    report.pid == pid
        && report.binary_sha256.as_deref() == Some(expected)
        && report.candidate_sha256.as_deref() == Some(expected)
        && report.phase == "quarantined"
        && report.application_ready == Some(true)
        && report.recovery_precondition == Some(true)
        && report.storage_precondition == Some(true)
        && report.baseline_known == Some(true)
        && report.bridge_excluded == Some(true)
        && report.external_local_clear == Some(true)
        && report.active_work == "zero"
        && report.http_requests == Some(0)
        && report.upgraded_connections == Some(0)
}

impl Backend for SystemdBackend<'_> {
    async fn prepare(&mut self) -> Result<bool> {
        let initial = self.observation("status", None, None).await?;
        if !self.old_generation(&initial)
            || initial.phase != "open"
            || initial.application_ready != Some(true)
            || initial.external_local_clear != Some(true)
            || initial.active_work == "unknown"
        {
            return Ok(false);
        }
        let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;
        let mut report = self
            .observation("prepare", Some(&self.stage.sha256), Some(30_000))
            .await?;
        loop {
            if self.drained(&report, "drained") {
                return Ok(true);
            }
            if !self.old_generation(&report)
                || report.phase != "draining"
                || report.active_work == "unknown"
                || tokio::time::Instant::now() >= deadline
            {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            report = self.observation("status", None, None).await?;
        }
    }

    async fn cancel_prepare(&mut self) -> Result<()> {
        self.observation("cancel", None, None).await?;
        Ok(())
    }

    async fn persist(&mut self, phase: Phase) -> Result<()> {
        let journal = Path::new(JOURNAL_ROOT);
        if phase == Phase::Prepared {
            fs::DirBuilder::new().mode(0o700).create(journal)?;
            fs::copy(SYSTEM_BINARY, journal.join("prior-labby"))?;
            fs::set_permissions(
                journal.join("prior-labby"),
                fs::Permissions::from_mode(0o700),
            )?;
            fs::File::open(journal.join("prior-labby"))?.sync_all()?;
            ensure!(
                staging::digest_async(journal.join("prior-labby")).await? == self.previous_sha256,
                "retained prior binary digest mismatch"
            );
            let mut builder = tempfile::Builder::new();
            builder
                .prefix(".labby-rolling-recovery-")
                .permissions(fs::Permissions::from_mode(0o700));
            let parent = builder.tempdir_in(BACKUP_HOME)?;
            nix::unistd::chown(parent.path(), Some(self.uid), Some(self.gid))?;
            let parent = parent.keep();
            self.backup = Some(parent.join("backup"));
            sync_parent_directory(journal.parent().context("journal parent")?)?;
        }
        let backup = self.backup.clone().context("backup path not recorded")?;
        let record = Journal {
            version: 1,
            id: self.id.clone(),
            phase,
            old_pid: self.old_pid,
            previous_sha256: self.previous_sha256.clone(),
            candidate_sha256: self.stage.sha256.clone(),
            candidate: self.stage.candidate.clone(),
            backup,
            backup_manifest_sha256: self.backup_manifest_sha256.clone(),
        };
        atomic_write(
            &journal.join("transaction.json"),
            &serde_json::to_vec(&record)?,
        )?;
        if phase == Phase::StopIntent {
            atomic_write(Path::new(GUARD_FILE), self.id.as_bytes())?;
        }
        if matches!(phase, Phase::Committed | Phase::RolledBack) {
            fs::remove_file(GUARD_FILE)?;
            sync_parent_directory(Path::new(GUARD_FILE).parent().context("guard parent")?)?;
        }
        Ok(())
    }

    async fn commit_stop_fence(&mut self) -> Result<()> {
        let status = self.observation("status", None, None).await?;
        ensure!(
            self.drained(&status, "drained"),
            "reversible drain no longer established"
        );
        self.write_marker(&self.previous_sha256)?;
        let report = self
            .observation("commit", Some(&self.stage.sha256), None)
            .await?;
        ensure!(
            self.drained(&report, "committed"),
            "commit fence acknowledgement unverified"
        );
        Ok(())
    }

    async fn stop_old(&mut self) -> Result<()> {
        let report = self.observation("status", None, None).await?;
        let (state, pid) = systemctl_service_identity().await?;
        ensure!(
            self.drained(&report, "committed")
                && state.as_deref() == Some("active")
                && pid == Some(self.old_pid)
                && image_digest(self.old_pid).await? == self.previous_sha256,
            "old committed generation changed"
        );
        run_systemctl(&["stop", SERVICE_NAME]).await?;
        self.stopped().await?;
        crate::update_drain::generation::verify_stopped_generation(
            &self.root,
            self.uid,
            &self.id,
            &self.previous_sha256,
            &self.stage.sha256,
        )
    }

    async fn backup(&mut self) -> Result<()> {
        let exported = self.state_command("export").await?;
        let verified = self.state_command("verify").await?;
        ensure!(
            exported.entries_verified == verified.entries_verified
                && exported.manifest_version == verified.manifest_version,
            "backup verification mismatch"
        );
        let bundle = self.backup.as_ref().context("backup path missing")?;
        self.backup_manifest_sha256 =
            Some(staging::digest_async(bundle.join("manifest.json")).await?);
        Ok(())
    }

    async fn start_candidate(&mut self) -> Result<()> {
        self.stopped().await?;
        staging::revalidate(self.directory, self.stage).await?;
        ensure!(
            self.backup_manifest_sha256.is_some(),
            "verified backup manifest reference unavailable"
        );
        self.write_marker(&self.stage.sha256)?;
        install_executable(&self.stage.candidate, Path::new(SYSTEM_BINARY))?;
        ensure!(
            staging::digest_async(PathBuf::from(SYSTEM_BINARY)).await? == self.stage.sha256,
            "installed candidate image mismatch"
        );
        run_systemctl(&["start", SERVICE_NAME]).await?;
        Ok(())
    }

    async fn ready_candidate(&mut self) -> Result<()> {
        self.ready_pid = Some(self.ready_image(&self.stage.sha256).await?);
        Ok(())
    }

    async fn release_candidate(&mut self) -> Result<()> {
        self.release_image(&self.stage.sha256).await
    }

    async fn restore_old_quarantined(&mut self) -> Result<()> {
        // A candidate might have started before a failed command response. Only
        // stop an exact *still-quarantined* generation, never an admitted one.
        let (state, pid) = systemctl_service_identity().await?;
        match (state.as_deref(), pid) {
            (Some("inactive" | "failed"), None) => {}
            (Some("active"), Some(pid)) => {
                let marker = self.marker()?.context("quarantine fence missing")?;
                let expected = marker.expected_sha256;
                let report = self.observation("status", None, None).await?;
                ensure!(
                    report.phase == "quarantined"
                        && report.pid == pid
                        && report.binary_sha256.as_deref() == Some(expected.as_str())
                        && report.candidate_sha256.as_deref() == Some(expected.as_str())
                        && image_digest(pid).await? == expected,
                    "failed generation not proven quarantined"
                );
                run_systemctl(&["stop", SERVICE_NAME]).await?;
            }
            _ => bail!("failed generation stop ownership unknown"),
        }
        self.stopped().await?;
        let prior = Path::new(JOURNAL_ROOT).join("prior-labby");
        ensure!(
            staging::digest_async(prior.clone()).await? == self.previous_sha256,
            "prior image digest mismatch"
        );
        self.write_marker(&self.previous_sha256)?;
        install_executable(&prior, Path::new(SYSTEM_BINARY))?;
        ensure!(
            staging::digest_async(PathBuf::from(SYSTEM_BINARY)).await? == self.previous_sha256,
            "restored old image mismatch"
        );
        let verified = self.state_command("verify").await?;
        let restored = self.state_command("restore").await?;
        ensure!(
            verified.entries_verified == restored.entries_verified
                && verified.manifest_version == restored.manifest_version,
            "restore evidence mismatch"
        );
        run_systemctl(&["start", SERVICE_NAME]).await?;
        self.ready_pid = Some(self.ready_image(&self.previous_sha256).await?);
        Ok(())
    }

    async fn release_old(&mut self) -> Result<()> {
        self.release_image(&self.previous_sha256).await
    }
}

async fn image_digest(pid: u32) -> Result<String> {
    // /proc/PID/exe identifies the *running* kernel image, including if its
    // on-disk pathname was replaced. Do not hash that pathname as a proxy.
    tokio::task::spawn_blocking(move || {
        staging::digest_reader(fs::File::open(format!("/proc/{pid}/exe"))?)
    })
    .await?
}

fn state_proof(operation: &str, bytes: &[u8]) -> Result<StateProof> {
    let proof: StateProof = serde_json::from_slice(bytes)?;
    ensure!(
        proof.operation == operation
            && proof.entries_verified > 0
            && proof.manifest_version > 0
            && !proof.undid_interrupted_restore
            && proof.maintenance_warning.is_none(),
        "offline state evidence incomplete"
    );
    if operation != "verify" {
        ensure!(proof.committed, "offline state command did not commit");
    }
    Ok(proof)
}

fn readiness_proof(health: &[u8], ready: &[u8], pid: u32) -> Result<()> {
    let health: ReadyProof = serde_json::from_slice(health)?;
    let ready: ReadyProof = serde_json::from_slice(ready)?;
    ensure!(
        health.status == "ok"
            && health.pid == Some(pid)
            && health.mode.as_deref() == Some("gateway-host")
            && health.capability_profile.as_deref() == Some("standalone-gateway-v1"),
        "wrong or unverified application process"
    );
    ensure!(
        ready.status == "ready"
            && ready.degraded.as_ref().is_none_or(Vec::is_empty)
            && ready.pending.as_ref().is_none_or(Vec::is_empty),
        "application readiness unverified"
    );
    Ok(())
}

async fn readiness_payload(
    client: &reqwest::Client,
    address: &LocalAddress,
    path: &str,
) -> Result<Vec<u8>> {
    let mut response = client
        .get(format!("http://{}:{}{path}", address.host, address.port))
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= CAPTURE_BYTES,
            "readiness proof too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn verify_ready(address: &LocalAddress, pid: u32) -> Result<()> {
    drop(rustls::crypto::ring::default_provider().install_default());
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?;
    // /health proves exact process identity; /ready intentionally omits PID
    // and HTTP 200 can mean degraded. Both are required independently.
    let health = readiness_payload(&client, address, "/health").await?;
    let ready = readiness_payload(&client, address, "/ready").await?;
    readiness_proof(&health, &ready, pid)
}

#[cfg(test)]
mod tests;
