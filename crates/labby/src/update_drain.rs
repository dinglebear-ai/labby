//! Reversible admission and local rolling-update control.
//!
//! Ingress leases and the gate are one lock domain. A zero ingress count is
//! not a proof that the full daemon is idle: detached runners, automations,
//! terminals, and startup workers need their own admission/settlement proof.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Open,
    Draining,
    Drained,
    Quarantined,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum ActiveWork {
    Unknown,
    Busy,
    Zero,
}

#[derive(Debug)]
struct Transaction {
    id: String,
    candidate_sha256: String,
    deadline: Instant,
}

#[derive(Debug, Default)]
struct Inner {
    requests: usize,
    upgraded: usize,
    transaction: Option<Transaction>,
    drained: bool,
}

#[derive(Debug)]
pub(crate) struct DrainGate {
    inner: Mutex<Inner>,
    /// True only when the topology has proved that all work is covered by
    /// the ingress leases. A full Labby gateway has no such proof today.
    request_only_proven: bool,
    quarantine: Option<Quarantine>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Quarantine {
    version: u8,
    id: String,
    expected_sha256: String,
}

#[derive(Debug, serde::Serialize)]
struct Observation {
    version: u8,
    id: String,
    phase: Phase,
    http_requests: Option<usize>,
    upgraded_connections: Option<usize>,
    active_work: ActiveWork,
    application_ready: bool,
    reason: Option<&'static str>,
    pid: u32,
    binary_sha256: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Prepare {
        id: String,
        candidate_sha256: String,
        timeout_ms: u64,
    },
    Status {
        id: String,
    },
    Cancel {
        id: String,
    },
    Release {
        id: String,
    },
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl DrainGate {
    pub(crate) fn unsupported() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::default(),
            request_only_proven: false,
            quarantine: None,
        })
    }

    fn quarantined(marker: Quarantine) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::default(),
            request_only_proven: false,
            quarantine: Some(marker),
        })
    }

    fn expire(inner: &mut Inner) {
        if inner
            .transaction
            .as_ref()
            .is_some_and(|t| Instant::now() >= t.deadline)
        {
            // Drained is a reversible observation, not a committed handoff.
            // A lost controller must not keep admissions closed forever.
            inner.transaction = None;
            inner.drained = false;
        }
    }

    /// A lease lasts through response body completion, not just handler return.
    pub(crate) fn enter(self: &Arc<Self>) -> Option<WorkLease> {
        let mut inner = self.inner.lock().ok()?;
        Self::expire(&mut inner);
        if self.quarantine.is_some() || inner.transaction.is_some() {
            return None;
        }
        inner.requests = inner.requests.checked_add(1)?;
        Some(WorkLease {
            gate: Arc::clone(self),
            upgraded: false,
        })
    }

    /// Mark the upgraded connection before dropping the request lease. No gap
    /// may look idle between a successful upgrade and the connection ending.
    fn upgrade(self: &Arc<Self>) -> Option<WorkLease> {
        let mut inner = self.inner.lock().ok()?;
        inner.upgraded = inner.upgraded.checked_add(1)?;
        Some(WorkLease {
            gate: Arc::clone(self),
            upgraded: true,
        })
    }

    fn observe(&self, command: Command, binary_sha256: Option<String>) -> Observation {
        let id = match &command {
            Command::Prepare { id, .. }
            | Command::Status { id }
            | Command::Cancel { id }
            | Command::Release { id } => id.clone(),
        };
        let mut result = Observation {
            version: 1,
            id: id.clone(),
            phase: Phase::Unsupported,
            http_requests: None,
            upgraded_connections: None,
            active_work: ActiveWork::Unknown,
            application_ready: false,
            reason: Some("work_proof_unavailable"),
            pid: std::process::id(),
            binary_sha256,
        };
        if !valid_id(&id) {
            result.reason = Some("invalid_transaction");
            return result;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return result;
        };
        result.http_requests = Some(inner.requests);
        result.upgraded_connections = Some(inner.upgraded);
        Self::expire(&mut inner);
        if let Some(marker) = &self.quarantine {
            if marker.id == id {
                result.phase = Phase::Quarantined;
                result.reason = Some("candidate_application_readiness_unproven");
            } else {
                result.reason = Some("transaction_mismatch");
            }
            // Until all startup/background workers have a quarantine contract,
            // a candidate may attest only its binary identity, never readiness.
            return result;
        }
        if !self.request_only_proven {
            return result;
        }
        match command {
            Command::Prepare {
                candidate_sha256,
                timeout_ms,
                ..
            } => {
                if !valid_digest(&candidate_sha256) || !(1..=300_000).contains(&timeout_ms) {
                    result.reason = Some("invalid_transaction");
                    return result;
                }
                if let Some(transaction) = &inner.transaction {
                    if transaction.id != id || transaction.candidate_sha256 != candidate_sha256 {
                        result.reason = Some("transaction_mismatch");
                        return result;
                    }
                } else {
                    inner.transaction = Some(Transaction {
                        id: id.clone(),
                        candidate_sha256,
                        deadline: Instant::now() + Duration::from_millis(timeout_ms),
                    });
                }
            }
            Command::Cancel { .. } => {
                if inner.transaction.as_ref().is_some_and(|t| t.id != id) {
                    result.reason = Some("transaction_mismatch");
                    return result;
                }
                inner.transaction = None;
                inner.drained = false;
            }
            Command::Status { .. } => {
                if inner.transaction.as_ref().is_some_and(|t| t.id != id) {
                    result.reason = Some("transaction_mismatch");
                    return result;
                }
            }
            Command::Release { .. } => {
                result.reason = Some("not_quarantined");
                return result;
            }
        }
        let busy = inner.requests != 0 || inner.upgraded != 0;
        result.active_work = if busy {
            ActiveWork::Busy
        } else {
            ActiveWork::Zero
        };
        result.reason = None;
        result.phase = if inner.transaction.is_none() {
            Phase::Open
        } else if busy {
            Phase::Draining
        } else {
            // Drained is a reversible, bounded observation. Admission may
            // reopen on cancel or lease expiry; no committed handoff exists.
            inner.drained = true;
            Phase::Drained
        };
        result
    }
}

#[derive(Debug)]
pub(crate) struct WorkLease {
    gate: Arc<DrainGate>,
    upgraded: bool,
}

impl WorkLease {
    pub(crate) fn upgrade(&self) -> Option<Self> {
        self.gate.upgrade()
    }
}

impl Drop for WorkLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.gate.inner.lock() {
            let count = if self.upgraded {
                &mut inner.upgraded
            } else {
                &mut inner.requests
            };
            *count = count.saturating_sub(1);
        }
    }
}

#[cfg(unix)]
pub(crate) mod local {
    use super::{Command, DrainGate, Quarantine, valid_digest, valid_id};
    use anyhow::{Context, Result, bail, ensure};
    use sha2::{Digest as _, Sha256};
    use std::fs;
    #[cfg(target_os = "linux")]
    use std::io::Read as _;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{UnixListener, UnixStream};

    pub(crate) const SOCKET_NAME: &str = "rolling-update.sock";
    pub(crate) const MARKER_NAME: &str = "rolling-update-quarantine.json";

    fn executable_digest() -> Result<String> {
        #[cfg(target_os = "linux")]
        {
            // The inode actually executing, not the mutable installation path.
            let mut file =
                fs::File::open("/proc/self/exe").context("inspect running executable")?;
            let mut digest = Sha256::new();
            let mut buffer = [0; 64 * 1024];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                digest.update(&buffer[..n]);
            }
            Ok(hex::encode(digest.finalize()))
        }
        #[cfg(not(target_os = "linux"))]
        bail!("running-image identity is unavailable on this platform")
    }

    pub(crate) fn quarantine(root: &Path) -> Result<Option<Quarantine>> {
        let path = root.join(MARKER_NAME);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_file()
                && metadata.mode() & 0o077 == 0
                && metadata.nlink() == 1
                && metadata.len() <= 4096,
            "rolling-update quarantine marker is not a private regular file"
        );
        let bytes = crate::installation::secure_file::read_private(&path)
            .context("read private rolling-update quarantine marker")?;
        ensure!(
            bytes.len() <= 4096,
            "rolling-update quarantine marker is too large"
        );
        let marker: Quarantine =
            serde_json::from_slice(&bytes).context("invalid rolling-update quarantine marker")?;
        ensure!(
            marker.version == 1 && valid_id(&marker.id) && valid_digest(&marker.expected_sha256),
            "invalid rolling-update quarantine marker"
        );
        ensure!(
            executable_digest()? == marker.expected_sha256,
            "rolling-update quarantine image mismatch"
        );
        Ok(Some(marker))
    }

    pub(crate) fn gate(marker: Option<Quarantine>) -> Arc<DrainGate> {
        marker.map_or_else(DrainGate::unsupported, DrainGate::quarantined)
    }

    /// Lifecycle-locked owner socket; not mounted on HTTP or any MCP route.
    pub(crate) struct Control {
        task: tokio::task::JoinHandle<()>,
        path: PathBuf,
        identity: (u64, u64),
    }

    impl Control {
        pub(crate) async fn start(root: &Path, gate: Arc<DrainGate>) -> Result<Self> {
            let directory = fs::symlink_metadata(root)?;
            let uid = nix::unistd::Uid::effective().as_raw();
            ensure!(
                directory.is_dir() && directory.uid() == uid && directory.mode() & 0o077 == 0,
                "rolling-update control requires a private installation directory"
            );
            let path = root.join(SOCKET_NAME);
            if let Ok(old) = fs::symlink_metadata(&path) {
                ensure!(
                    old.file_type().is_socket() && old.uid() == uid && old.mode() & 0o077 == 0,
                    "rolling-update control path is not a private owned socket"
                );
                // The caller owns the exclusive installation lifecycle lock.
                fs::remove_file(&path)?;
            }
            let listener =
                UnixListener::bind(&path).context("bind local rolling-update control")?;
            if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
                drop(fs::remove_file(&path));
                return Err(error.into());
            }
            let metadata = fs::symlink_metadata(&path)?;
            let identity = (metadata.dev(), metadata.ino());
            let binary = tokio::task::spawn_blocking(executable_digest).await?.ok();
            let task = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    // A single bounded request at a time; a stalled local peer
                    // cannot hold this control task forever.
                    drop(
                        tokio::time::timeout(
                            Duration::from_secs(2),
                            handle(stream, &gate, uid, binary.clone()),
                        )
                        .await,
                    );
                }
            });
            Ok(Self {
                task,
                path,
                identity,
            })
        }
    }

    impl Drop for Control {
        fn drop(&mut self) {
            self.task.abort();
            if fs::symlink_metadata(&self.path).is_ok_and(|meta| {
                meta.file_type().is_socket() && (meta.dev(), meta.ino()) == self.identity
            }) {
                drop(fs::remove_file(&self.path));
            }
        }
    }

    async fn handle(
        mut stream: UnixStream,
        gate: &Arc<DrainGate>,
        uid: u32,
        binary: Option<String>,
    ) -> Result<()> {
        let peer = stream.peer_cred()?;
        ensure!(
            peer.uid() == uid || peer.uid() == 0,
            "rolling-update control peer refused"
        );
        let mut raw = Vec::with_capacity(256);
        while raw.len() < 4096 {
            let byte = stream.read_u8().await?;
            if byte == b'\n' {
                break;
            }
            raw.push(byte);
        }
        if raw.len() == 4096 {
            bail!("rolling-update control request too large");
        }
        let command: Command = serde_json::from_slice(&raw)?;
        let observation = gate.observe(command, binary);
        let mut response = serde_json::to_vec(&observation)?;
        response.push(b'\n');
        stream.write_all(&response).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "update_drain/tests.rs"]
mod tests;
