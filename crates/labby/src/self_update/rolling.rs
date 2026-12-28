//! Local-only update preparation. The running installation owns admission.
//! Never turn an unsupported or unverified observation into a stop request.
use super::staging::{self, StagedRelease};
use super::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[cfg(unix)]
#[derive(Debug, Serialize)]
struct ControlRequest<'a> {
    action: &'a str,
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    candidate_sha256: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Observation {
    version: u32,
    id: String,
    phase: String,
    active_work: String,
    http_requests: Option<usize>,
    upgraded_connections: Option<usize>,
    pid: u32,
    #[serde(default)]
    binary_sha256: Option<String>,
    #[serde(default)]
    application_ready: Option<bool>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Preparation {
    pub stage: StagedRelease,
    pub observation: Option<Observation>,
    pub reason: &'static str,
}

#[cfg(unix)]
async fn control(root: &Path, request: &ControlRequest<'_>) -> Result<Observation> {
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
            "open" | "draining" | "drained" | "quarantined" | "unsupported"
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
/// Request a reversible prepare from the local daemon. A current installation
/// may report authenticated ingress observations but cannot yet prove every
/// detached runtime is fenced, a ready candidate is quarantined, or restore
/// compatibility. Consequently this command does not commit a handoff.
pub(crate) async fn prepare(
    directory: &Path,
    tag: &str,
    channel: Option<UpdateChannel>,
) -> Result<Preparation> {
    let stage = staging::requested(directory, tag, channel).await?;
    #[cfg(unix)]
    {
        let paths = crate::installation::InstallationPaths::resolve()?;
        let id = uuid::Uuid::new_v4().to_string();
        let (observation, reason) =
            prepare_control(paths.root(), &stage, &id, Duration::from_secs(30)).await;
        Ok(Preparation {
            stage,
            observation,
            reason,
        })
    }
    #[cfg(not(unix))]
    {
        Ok(Preparation {
            stage,
            observation: None,
            reason: "Local rolling update control is unsupported on this platform",
        })
    }
}

#[cfg(all(test, unix))]
mod tests;
