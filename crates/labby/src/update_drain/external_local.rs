//! Durable ownership for independent local CLI managers. The transition
//! exclusion covers the process-global manager even after a caller is
//! cancelled. The receipt records uncertainty across process exit; only a
//! scoped manager owner with actual terminal evidence may settle its own ID.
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
    lease: bridge_lock::BridgeLease,
    // Keep the exact installation and registration alive for the process.
    installation: String,
    id: Option<String>,
    operation_starts: usize,
}

#[cfg(feature = "gateway")]
impl LocalOwner {
    fn acquire(paths: &InstallationPaths) -> Result<Self> {
        // The controller holds admission exclusively from before prepare
        // through handoff. Recovery holds the distinct store lock. Neither
        // may overlap the lifetime of an admitted local manager.
        let lease = bridge_lock::BridgeLease::acquire(paths)
            .context("local CLI ownership deferred; no local operation was started")?;
        let installation = identity::installation_id(paths)
            .context("cannot identify local CLI installation; no local operation was started")?;
        let mut owner = Self {
            lease,
            installation,
            id: None,
            operation_starts: 0,
        };
        owner.register(paths)?;
        Ok(owner)
    }

    fn matches(&self, paths: &InstallationPaths) -> Result<()> {
        ensure!(
            self.lease.root() == paths.root()
                && identity::existing_installation_id(paths)? == self.installation,
            "local CLI installation changed; no new local operation was started"
        );
        Ok(())
    }

    fn register(&mut self, paths: &InstallationPaths) -> Result<()> {
        self.matches(paths)?;
        if self.id.is_some() {
            // A second builder in this process shares the lifetime lock but
            // invalidates single-manager terminal proof, even before it
            // publishes an Arc. Never let one scope settle another.
            self.operation_starts = self.operation_starts.saturating_add(1);
            return Ok(());
        }
        let id = bridge_lock::with_local_cli_journal(paths, || {
            let id = ulid::Ulid::new().to_string();
            let mut record = read(paths.root(), &self.installation)?.unwrap_or_else(|| {
                let mut record = Record::empty(&self.installation);
                // A local manager is not entitled to declare older missing
                // installation history clean, even if it later settles.
                record.unresolved = true;
                record
            });
            record.register(id.clone())?;
            write(paths, &record)?;
            Ok(id)
        })
        .context("cannot durably register local CLI work; no local operation was started")?;
        self.id = Some(id);
        self.operation_starts = 1;
        Ok(())
    }

    /// Invoked only by an exact local-only terminal owner, after it
    /// has actually disposed of its exclusive manager or completed its scoped
    /// local store operation and all admitted work.
    /// A record of any other owner is never cleared by this operation.
    fn settle(&mut self, paths: &InstallationPaths) -> Result<()> {
        self.matches(paths)?;
        ensure!(
            self.operation_starts == 1,
            "multiple local operation starts lack a single terminal receipt"
        );
        let id = self.id.as_ref().context("local CLI receipt not active")?;
        bridge_lock::with_local_cli_journal(paths, || {
            let mut record =
                read(paths.root(), &self.installation)?.context("local CLI receipt missing")?;
            let index = record
                .pending
                .iter()
                .position(|other| other == id)
                .context("local CLI receipt no longer exact")?;
            record.pending.remove(index);
            write(paths, &record)
        })?;
        self.id = None;
        self.operation_starts = 0;
        Ok(())
    }
}

#[cfg(feature = "gateway")]
static OWNER: std::sync::Mutex<Option<LocalOwner>> = std::sync::Mutex::new(None);

/// Direct manager construction and scoped direct store operations converge here; the manager is global and
/// may outlive the command future. Do not clear the receipt on successful
/// return, cancellation, or process exit without its actual terminal proof.
#[cfg(feature = "gateway")]
pub(crate) fn ensure_owner(paths: &InstallationPaths) -> Result<()> {
    let mut owner = OWNER
        .lock()
        .map_err(|_| anyhow::anyhow!("local CLI owner unavailable"))?;
    if let Some(existing) = owner.as_mut() {
        existing.register(paths)?;
    } else {
        *owner = Some(LocalOwner::acquire(paths)?);
    }
    Ok(())
}

/// Terminal receipt belongs to the exact local command owner. Keep the
/// transition exclusion through process exit even after durable settlement.
#[cfg(feature = "gateway")]
pub(crate) fn settle_local_owner(paths: &InstallationPaths) -> Result<()> {
    OWNER
        .lock()
        .map_err(|_| anyhow::anyhow!("local CLI owner unavailable"))?
        .as_mut()
        .context("local CLI owner was never registered")?
        .settle(paths)
}

#[cfg(all(test, feature = "gateway"))]
mod tests;
