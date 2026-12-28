//! Local-only update preparation. The running installation owns admission.
//! Never turn an unsupported or unverified observation into a stop request.
use super::staging::{self, StagedRelease};
use super::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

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
        let request = ControlRequest {
            action: "prepare",
            id: &id,
            candidate_sha256: Some(&stage.sha256),
            timeout_ms: Some(30_000),
        };
        let observation =
            tokio::time::timeout(Duration::from_secs(35), control(paths.root(), &request))
                .await
                .ok()
                .and_then(Result::ok);
        // Preparation is reversible. Always send cancel for our exact ID, even
        // if the observation was lost; the daemon's bounded lease is the
        // fallback if this controller vanishes or the socket becomes unavailable.
        let cancel = ControlRequest {
            action: "cancel",
            id: &id,
            candidate_sha256: None,
            timeout_ms: None,
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), control(paths.root(), &cancel)).await;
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
            None => "No authenticated update control observation; activation deferred",
        };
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
