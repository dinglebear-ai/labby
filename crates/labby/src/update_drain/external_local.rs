//! Durable ownership for independent local CLI managers. The transition
//! exclusion covers the process-global manager even after a caller is
//! cancelled. The receipt records uncertainty across process exit; none of
//! today's direct manager commands can establish a complete terminal proof.
use std::io::ErrorKind;
use std::path::Path;

#[cfg(feature = "gateway")]
use anyhow::Context as _;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[cfg(feature = "gateway")]
use crate::installation::identity;
use crate::installation::{InstallationPaths, bridge_lock, secure_file};

pub(crate) const RECORD_FILE: &str = "rolling-local-cli.json";
const MAX_PENDING: usize = 128;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    installation: String,
    pending: Vec<String>,
    // A bounded journal must not discard uncertainty on saturation.
    unresolved: bool,
}

impl Record {
    fn empty(installation: &str) -> Self {
        Self {
            version: 1,
            installation: installation.to_owned(),
            pending: Vec::new(),
            unresolved: false,
        }
    }

    fn valid(&self, installation: &str) -> bool {
        self.version == 1
            && self.installation == installation
            && super::valid_id(installation)
            && self.pending.len() <= MAX_PENDING
            && self.pending.iter().all(|id| super::valid_id(id))
            && self
                .pending
                .iter()
                .enumerate()
                .all(|(index, id)| !self.pending[..index].contains(id))
    }

    fn clean(&self) -> bool {
        !self.unresolved && self.pending.is_empty()
    }

    #[cfg(feature = "gateway")]
    fn register(&mut self, owner: String) -> Result<()> {
        ensure!(
            super::valid_id(&owner) && !self.pending.contains(&owner),
            "duplicate or invalid local CLI owner"
        );
        if self.pending.len() == MAX_PENDING {
            // Preserve every prior unknown outcome, without accumulating a
            // history of process information or preventing ordinary fallback.
            self.unresolved = true;
            self.pending.clear();
        }
        self.pending.push(owner);
        Ok(())
    }
}

fn read(root: &Path, installation: &str) -> Result<Option<Record>> {
    match secure_file::read_private(&root.join(RECORD_FILE)) {
        Ok(raw) => {
            let record: Record = serde_json::from_slice(&raw)?;
            ensure!(
                record.valid(installation),
                "local CLI ownership record invalid"
            );
            Ok(Some(record))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn write(paths: &InstallationPaths, record: &Record) -> Result<()> {
    secure_file::replace_journal(
        &paths.root().join(RECORD_FILE),
        &serde_json::to_vec(record)?,
    )?;
    Ok(())
}

/// A fresh daemon can establish the initial empty journal. A previously
/// existing generation with a missing record is not made clean by this call.
pub(super) fn initialize(
    paths: &InstallationPaths,
    installation: &str,
    fresh: bool,
) -> Result<bool> {
    bridge_lock::with_local_cli_journal(paths, || {
        if let Some(record) = read(paths.root(), installation)? {
            return Ok(record.clean());
        }
        let mut record = Record::empty(installation);
        record.unresolved = !fresh;
        write(paths, &record)?;
        Ok(record.clean())
    })
}

/// Controller reads the exact service-user descriptor with its existing
/// verified receipt reader; do not open as root using same-user validation.
pub(super) fn valid_clean_bytes(raw: &[u8], installation: &str) -> bool {
    serde_json::from_slice::<Record>(raw)
        .is_ok_and(|record| record.valid(installation) && record.clean())
}

/// Only use as a qualification under the exact excluded transition owner.
/// Missing/corrupt/wrong-installation/pending state is never a clean census.
pub(super) fn clean(root: &Path, installation: &str) -> bool {
    read(root, installation).is_ok_and(|record| record.is_some_and(|record| record.clean()))
}

#[cfg(feature = "gateway")]
struct LocalOwner {
    _lease: bridge_lock::BridgeLease,
    // Keep the exact installation and registration alive for the process.
    installation: String,
    _id: String,
}

#[cfg(feature = "gateway")]
impl LocalOwner {
    fn acquire(paths: &InstallationPaths) -> Result<Self> {
        // The controller holds admission exclusively from before prepare
        // through handoff. Recovery holds the distinct store lock. Neither
        // may overlap the lifetime of an admitted local manager.
        let lease = bridge_lock::BridgeLease::acquire(paths)
            .context("local CLI ownership deferred; no local manager was started")?;
        let (installation, id) = bridge_lock::with_local_cli_journal(paths, || {
            let installation = identity::installation_id(paths)?;
            let id = ulid::Ulid::new().to_string();
            let mut record =
                read(paths.root(), &installation)?.unwrap_or_else(|| Record::empty(&installation));
            record.register(id.clone())?;
            write(paths, &record)?;
            Ok((installation, id))
        })
        .context("cannot durably register local CLI work; no local manager was started")?;
        Ok(Self {
            _lease: lease,
            installation,
            _id: id,
        })
    }
}

/// All direct manager construction converges here; the manager is global and
/// may outlive the command future. Do not clear the receipt on successful
/// return, cancellation, or process exit without its actual terminal proof.
#[cfg(feature = "gateway")]
pub(crate) fn ensure_owner(paths: &InstallationPaths) -> Result<()> {
    static OWNER: std::sync::Mutex<Option<LocalOwner>> = std::sync::Mutex::new(None);
    let mut owner = OWNER
        .lock()
        .map_err(|_| anyhow::anyhow!("local CLI owner unavailable"))?;
    if let Some(existing) = owner.as_ref() {
        ensure!(
            existing._lease.root() == paths.root()
                && identity::existing_installation_id(paths)? == existing.installation,
            "local CLI installation changed; no new local manager was started"
        );
    } else {
        *owner = Some(LocalOwner::acquire(paths)?);
    }
    Ok(())
}

#[cfg(all(test, feature = "gateway"))]
mod tests;
