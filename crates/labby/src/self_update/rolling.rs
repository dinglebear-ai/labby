//! Local-only update preparation. The running installation owns admission.
//! Never turn an unsupported or unverified observation into a stop request.
use super::handoff::Outcome as HandoffOutcome;
use super::staging::{self, StagedRelease};
use super::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[cfg(unix)]
#[derive(Debug, Serialize)]
pub(crate) struct ControlRequest<'a> {
    pub action: &'a str,
    pub id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_sha256: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Observation {
    pub version: u32,
    pub id: String,
    pub phase: String,
    pub active_work: String,
    #[serde(default)]
    pub baseline_known: Option<bool>,
    #[serde(default)]
    pub bridge_excluded: Option<bool>,
    #[serde(default)]
    pub external_local_clear: Option<bool>,
    #[serde(default)]
    pub accounted_sources: Vec<crate::update_drain::DrainSource>,
    #[serde(default)]
    pub unaccounted_sources: Vec<crate::update_drain::DrainSource>,
    pub http_requests: Option<usize>,
    pub upgraded_connections: Option<usize>,
    pub pid: u32,
    #[serde(default)]
    pub binary_sha256: Option<String>,
    #[serde(default)]
    pub application_ready: Option<bool>,
    #[serde(default)]
    pub recovery_precondition: Option<bool>,
    #[serde(default)]
    pub storage_precondition: Option<bool>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub handoff_ready: Option<bool>,
    #[serde(default)]
    pub candidate_sha256: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Preparation {
    pub stage: StagedRelease,
    pub observation: Option<Observation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffOutcome>,
    pub reason: &'static str,
}

#[cfg(unix)]
pub(crate) async fn control(root: &Path, request: &ControlRequest<'_>) -> Result<Observation> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let socket = root.join("rolling-update.sock");
    let root_meta = fs::symlink_metadata(root)?;
    let socket_meta = fs::symlink_metadata(&socket)?;
    if !root_meta.is_dir()
        || root_meta.file_type().is_symlink()
        || root_meta.mode() & 0o077 != 0
        || !socket_meta.file_type().is_socket()
        || socket_meta.mode() & 0o077 != 0
        || socket_meta.uid() != root_meta.uid()
    {
        bail!("Update control socket is not private to the installation");
    }
    let mut stream = tokio::net::UnixStream::connect(&socket).await?;
    if stream.peer_cred()?.uid() != root_meta.uid() {
        bail!("Update control peer does not own the installation");
    }
    let mut wire = serde_json::to_vec(request)?;
    wire.push(b'\n');
    stream.write_all(&wire).await?;
    let reader = BufReader::new(stream);
    let mut response = Vec::new();
    use tokio::io::AsyncReadExt as _;
    reader.take(4097).read_until(b'\n', &mut response).await?;
    if response.len() > 4096 || !response.ends_with(b"\n") {
        bail!("Invalid update control response");
    }
    let response: Observation = serde_json::from_slice(&response)?;
    if response.version != 1
        || response.id != request.id
        || response.pid == 0
        || !matches!(
            response.phase.as_str(),
            "open" | "draining" | "drained" | "committed" | "quarantined" | "unsupported"
        )
        || !matches!(response.active_work.as_str(), "unknown" | "zero" | "busy")
    {
        bail!("Unrecognized update control observation");
    }
    Ok(response)
}

#[cfg(unix)]
async fn prepare_control(
    root: &Path,
    stage: &StagedRelease,
    id: &str,
    budget: Duration,
) -> (Option<Observation>, &'static str) {
    let status = ControlRequest {
        action: "status",
        id,
        candidate_sha256: None,
        timeout_ms: None,
    };
    let Some(initial) = tokio::time::timeout(Duration::from_secs(2), control(root, &status))
        .await
        .ok()
        .and_then(Result::ok)
    else {
        return (
            None,
            "No authenticated update control observation; activation deferred",
        );
    };
    // An update for a different binary (e.g. another install directory) must not
    // even close the selected daemon's admission gate.
    if stage.previous_sha256.is_none() || initial.binary_sha256 != stage.previous_sha256 {
        return (
            Some(initial),
            "Running binary generation cannot be matched to the staged update; activation deferred",
        );
    }
    if initial.phase == "unsupported" {
        return (
            Some(initial),
            "The running gateway cannot prove every active work source is fenced; activation deferred",
        );
    }
    if initial.phase != "open" || initial.active_work == "unknown" {
        return (
            Some(initial),
            "Gateway admission or work state is unverified; activation deferred",
        );
    }

    let expected_pid = initial.pid;
    let same_generation = |report: &Observation| {
        report.pid == expected_pid && report.binary_sha256 == stage.previous_sha256
    };
    let request = ControlRequest {
        action: "prepare",
        id,
        candidate_sha256: Some(&stage.sha256),
        timeout_ms: Some(u64::try_from(budget.as_millis()).unwrap_or(30_000)),
    };
    let deadline = tokio::time::Instant::now() + budget;
    let observation = tokio::time::timeout_at(deadline, async {
        let mut report = control(root, &request).await.ok()?;
        loop {
            if !same_generation(&report) {
                return None;
            }
            if report.phase != "draining" {
                return Some(report);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            report = control(root, &status).await.ok()?;
        }
    })
    .await
    .ok()
    .flatten();

    // Preparation is reversible. Cancel the exact lease even if the response
    // was lost; a bounded daemon lease is the fallback if this client vanishes.
    let cancel = ControlRequest {
        action: "cancel",
        id,
        candidate_sha256: None,
        timeout_ms: None,
    };
    drop(tokio::time::timeout(Duration::from_secs(2), control(root, &cancel)).await);

    let reason = match &observation {
        Some(report) if report.phase == "unsupported" => {
            "The running gateway cannot prove every active work source is fenced; activation deferred"
        }
        Some(report) if report.active_work != "zero" || report.phase != "drained" => {
            "Gateway work is busy or unverified; activation deferred"
        }
        Some(_) => {
            "No verified application quarantine and durable rollback contract; activation deferred"
        }
        None => "Drain deadline elapsed or generation could not be verified; activation deferred",
    };
    (observation, reason)
}
/// Explicit protocol advertisement of the running build, not a schema-version
/// guess. It remains false until the owning runtime fences, actual candidate
/// readiness quarantine, and verified pre-admission rollback are qualified.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capability {
    pub protocol: u32,
    pub complete_work_fence: bool,
    pub application_ready_quarantine: bool,
    pub pre_admission_recovery: bool,
}

impl Capability {
    pub(crate) fn supports_handoff(&self) -> bool {
        self.protocol == 1
            && self.complete_work_fence
            && self.application_ready_quarantine
            && self.pre_admission_recovery
    }
}

pub(crate) fn local_capability() -> Capability {
    // Do not turn on a controller's real stop/release path merely because the
    // protocol types exist. This is an explicit capability qualification gate.
    Capability {
        protocol: 1,
        complete_work_fence: false,
        application_ready_quarantine: false,
        pre_admission_recovery: false,
    }
}

#[cfg(target_os = "linux")]
pub(crate) async fn candidate_capability(stage: &StagedRelease) -> Result<Capability> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut builder = tempfile::Builder::new();
    builder.permissions(fs::Permissions::from_mode(0o700));
    let isolated = builder.tempdir()?;
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(&stage.candidate)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", isolated.path())
            .env("LABBY_HOME", isolated.path())
            .current_dir(isolated.path())
            .args(["--json", "host", "update", "--rolling-capabilities"])
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    if !output.status.success() || output.stdout.len() > 4096 {
        bail!("Candidate rolling capability unavailable");
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Request a reversible prepare from the local daemon. A current installation
/// may report authenticated ingress observations but cannot yet prove every
/// detached runtime is fenced, a ready candidate is quarantined, or restore
/// compatibility. Consequently this command does not commit a handoff.
pub(crate) async fn prepare(
    directory: &Path,
    tag: &str,
    channel: Option<UpdateChannel>,
    activate: bool,
) -> Result<Preparation> {
    let stage = staging::requested(directory, tag, channel).await?;
    if activate {
        #[cfg(target_os = "linux")]
        {
            if local_capability().supports_handoff() {
                let mut stage = stage;
                let outcome =
                    crate::dispatch::setup::host_service::rolling_activate(directory, &stage).await;
                let reason = match &outcome {
                    HandoffOutcome::Committed => {
                        stage.installed = true;
                        stage.deferred = false;
                        "Verified candidate committed and admitted"
                    }
                    HandoffOutcome::Deferred { reason }
                    | HandoffOutcome::RolledBack { reason }
                    | HandoffOutcome::RecoveryRequired { reason, .. } => *reason,
                };
                return Ok(Preparation {
                    stage,
                    observation: None,
                    handoff: Some(outcome),
                    reason,
                });
            }
        }
        let reason = "Complete old/candidate runtime, readiness and recovery capability not established; no activation attempted";
        return Ok(Preparation {
            stage,
            observation: None,
            handoff: Some(HandoffOutcome::Deferred { reason }),
            reason,
        });
    }
    #[cfg(unix)]
    {
        let paths = crate::installation::InstallationPaths::resolve()?;
        let id = uuid::Uuid::new_v4().to_string();
        let (observation, reason) =
            prepare_control(paths.root(), &stage, &id, Duration::from_secs(30)).await;
        Ok(Preparation {
            stage,
            observation,
            handoff: None,
            reason,
        })
    }
    #[cfg(not(unix))]
    {
        Ok(Preparation {
            stage,
            observation: None,
            handoff: None,
            reason: "Local rolling update control is unsupported on this platform",
        })
    }
}

#[cfg(all(test, unix))]
mod tests;
