use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock as StdRwLock};

use tokio::sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore};

use super::policy::{PUBLIC_GLOBAL_CONCURRENCY, PUBLIC_PER_MACHINE_CONCURRENCY};
use super::store::PublicRelayRegistryStore;
use super::types::{
    ImportReport, MachineId, PublicRelayEntry, PublicRelayError, PublicRelayMachineView,
    PublicRelaySnapshot, RegistryWriteOutcome, RelayTarget,
};

pub const MAX_PROBE_TARGETS: usize = 256;
pub const MAX_PROBE_TARGET_BYTES: usize = 1024 * 1024;

pub struct ProbeTargetBatch {
    pub targets: Vec<(MachineId, Result<RelayTarget, PublicRelayError>)>,
    pub truncated: bool,
}

#[derive(Clone)]
pub struct PublicRelayRegistryManager {
    store: PublicRelayRegistryStore,
    snapshot: Arc<RwLock<PublicRelaySnapshot>>,
    mutation_lock: Arc<Mutex<()>>,
    /// Whether a registry was ever written. An installation that never set up
    /// the relay has a manager too, so that the first machine can be added
    /// without a restart, but reports itself as not configured.
    configured: Arc<AtomicBool>,
    global_limit: Arc<Semaphore>,
    per_machine_limits: Arc<RwLock<BTreeMap<MachineId, Arc<Semaphore>>>>,
}

pub struct PublicRelayForwardPermit {
    _global: OwnedSemaphorePermit,
    _machine: OwnedSemaphorePermit,
}

static PUBLIC_RELAY_MANAGER: OnceLock<StdRwLock<Option<Arc<PublicRelayRegistryManager>>>> =
    OnceLock::new();

pub fn install_public_relay_manager(manager: Arc<PublicRelayRegistryManager>) {
    set_public_relay_manager(Some(manager));
}

pub fn set_public_relay_manager(manager: Option<Arc<PublicRelayRegistryManager>>) {
    let lock = PUBLIC_RELAY_MANAGER.get_or_init(|| StdRwLock::new(None));
    // Recover from poisoning instead of propagating it: a single panic
    // anywhere else while this lock is held must not permanently brick
    // every future `doctor` dispatch and relay lookup process-wide.
    let mut guard = lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = manager;
}

pub fn current_public_relay_manager() -> Option<Arc<PublicRelayRegistryManager>> {
    PUBLIC_RELAY_MANAGER
        .get_or_init(|| StdRwLock::new(None))
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

impl PublicRelayRegistryManager {
    pub async fn load(store: PublicRelayRegistryStore) -> Result<Self, PublicRelayError> {
        let configured = store.path().exists();
        let snapshot = store.load_snapshot().await?;
        let manager = Self {
            store,
            configured: Arc::new(AtomicBool::new(configured)),
            snapshot: Arc::new(RwLock::new(snapshot)),
            mutation_lock: Arc::new(Mutex::new(())),
            global_limit: Arc::new(Semaphore::new(PUBLIC_GLOBAL_CONCURRENCY)),
            per_machine_limits: Arc::new(RwLock::new(BTreeMap::new())),
        };
        manager.rebuild_machine_limits().await;
        Ok(manager)
    }

    pub fn store(&self) -> &PublicRelayRegistryStore {
        &self.store
    }

    /// Whether a registry file was loaded or has been written since.
    pub fn is_configured(&self) -> bool {
        self.configured.load(Ordering::Acquire)
    }

    pub async fn resolve(&self, machine_id: &MachineId) -> Result<RelayTarget, PublicRelayError> {
        let snapshot = self.snapshot.read().await;
        let entry = snapshot
            .entries
            .get(machine_id)
            .ok_or(PublicRelayError::UnknownMachine)?;
        if entry.disabled {
            return Err(PublicRelayError::DisabledMachine);
        }
        entry.target()
    }

    pub async fn list(&self) -> Vec<PublicRelayMachineView> {
        let snapshot = self.snapshot.read().await;
        snapshot
            .entries
            .values()
            .map(PublicRelayMachineView::from_entry)
            .collect()
    }

    pub async fn entry(&self, machine_id: &MachineId) -> Option<PublicRelayEntry> {
        self.snapshot.read().await.entries.get(machine_id).cloned()
    }

    pub async fn probe_targets(&self) -> ProbeTargetBatch {
        let snapshot = self.snapshot.read().await;
        let mut targets = Vec::with_capacity(snapshot.entries.len().min(MAX_PROBE_TARGETS));
        let mut bytes = 0usize;
        let mut truncated = false;
        for entry in snapshot.entries.values() {
            let entry_bytes = entry
                .machine_id
                .as_str()
                .len()
                .saturating_add(entry.target_url().len());
            if targets.len() == MAX_PROBE_TARGETS
                || bytes.saturating_add(entry_bytes) > MAX_PROBE_TARGET_BYTES
            {
                truncated = true;
                break;
            }
            bytes = bytes.saturating_add(entry_bytes);
            let machine_id = entry.machine_id.clone();
            let target = if entry.disabled {
                Err(PublicRelayError::DisabledMachine)
            } else {
                entry.target()
            };
            targets.push((machine_id, target));
        }
        ProbeTargetBatch { targets, truncated }
    }

    pub async fn count(&self) -> usize {
        self.snapshot.read().await.entries.len()
    }

    /// Clone of the current in-memory (live) snapshot.
    ///
    /// Used by content-based staleness checks (e.g. `doctor relay`) that
    /// need to compare machine ids + target URLs against the persisted
    /// registry, not just an entry count that can mask a same-count swap.
    pub async fn snapshot(&self) -> PublicRelaySnapshot {
        self.snapshot.read().await.clone()
    }

    pub async fn import_report(
        &self,
        report: ImportReport,
    ) -> Result<RegistryWriteOutcome, PublicRelayError> {
        report.ensure_complete_import()?;
        let _mutation = self.mutation_lock.lock().await;
        self.validate_and_install(report.entries).await
    }

    pub async fn upsert(
        &self,
        entry: PublicRelayEntry,
    ) -> Result<RegistryWriteOutcome, PublicRelayError> {
        let _mutation = self.mutation_lock.lock().await;
        let mut entries = self.persisted_entries().await?;
        entries.insert(entry.machine_id.clone(), entry);
        self.validate_and_install(entries.into_values().collect())
            .await
    }

    /// Register a machine that is not registered yet. Unlike [`Self::upsert`]
    /// this never replaces one.
    pub async fn insert(
        &self,
        entry: PublicRelayEntry,
    ) -> Result<RegistryWriteOutcome, PublicRelayError> {
        let _mutation = self.mutation_lock.lock().await;
        let mut entries = self.persisted_entries().await?;
        if entries.contains_key(&entry.machine_id) {
            return Err(PublicRelayError::DuplicateMachine);
        }
        entries.insert(entry.machine_id.clone(), entry);
        self.validate_and_install(entries.into_values().collect())
            .await
    }

    /// Change a machine's target or description and leave the rest as it is,
    /// whether it is on or off above all. `None` keeps a value, and an inner
    /// `None` clears the description.
    pub async fn edit(
        &self,
        machine_id: &MachineId,
        target_url: Option<String>,
        description: Option<Option<String>>,
    ) -> Result<RegistryWriteOutcome, PublicRelayError> {
        let _mutation = self.mutation_lock.lock().await;
        let mut entries = self.persisted_entries().await?;
        let entry = entries
            .get_mut(machine_id)
            .ok_or(PublicRelayError::UnknownMachine)?;
        *entry = PublicRelayEntry::new(
            machine_id.clone(),
            target_url.unwrap_or_else(|| entry.target_url().to_string()),
            description.unwrap_or_else(|| entry.description.clone()),
            entry.disabled,
        );
        self.validate_and_install(entries.into_values().collect())
            .await
    }

    pub async fn remove(
        &self,
        machine_id: &MachineId,
    ) -> Result<RegistryWriteOutcome, PublicRelayError> {
        let _mutation = self.mutation_lock.lock().await;
        let mut entries = self.persisted_entries().await?;
        if entries.remove(machine_id).is_none() {
            return Err(PublicRelayError::UnknownMachine);
        }
        self.validate_and_install(entries.into_values().collect())
            .await
    }

    pub async fn set_disabled(
        &self,
        machine_id: &MachineId,
        disabled: bool,
    ) -> Result<RegistryWriteOutcome, PublicRelayError> {
        let _mutation = self.mutation_lock.lock().await;
        let mut entries = self.persisted_entries().await?;
        let entry = entries
            .get_mut(machine_id)
            .ok_or(PublicRelayError::UnknownMachine)?;
        entry.disabled = disabled;
        self.validate_and_install(entries.into_values().collect())
            .await
    }

    pub async fn acquire_forward_permit(
        &self,
        machine_id: &MachineId,
    ) -> Result<PublicRelayForwardPermit, PublicRelayError> {
        let global = self
            .global_limit
            .clone()
            .try_acquire_owned()
            .map_err(|_| PublicRelayError::Overloaded)?;
        let machine = self.machine_limit(machine_id).await;
        let machine = machine
            .try_acquire_owned()
            .map_err(|_| PublicRelayError::Overloaded)?;
        Ok(PublicRelayForwardPermit {
            _global: global,
            _machine: machine,
        })
    }

    /// Single source of truth for validating and persisting a candidate
    /// entry set. Every mutation method (`upsert`, `remove`, `set_disabled`,
    /// `import_report`) builds its candidate `entries` and routes through
    /// this one helper instead of validating (`entry.target()`) redundantly
    /// itself -- so there is exactly one place that decides whether a
    /// mutation is allowed to reach the live snapshot and the persisted
    /// store.
    async fn validate_and_install(
        &self,
        entries: Vec<PublicRelayEntry>,
    ) -> Result<RegistryWriteOutcome, PublicRelayError> {
        let snapshot = snapshot_from_entries(entries.clone())?;
        let outcome = self.store.save_entries(entries).await?;
        self.configured.store(true, Ordering::Release);
        *self.snapshot.write().await = snapshot;
        self.rebuild_machine_limits().await;
        Ok(outcome)
    }

    /// What a mutation starts from: the registry file as it is now. The
    /// command line writes that file too, and a change based on an older
    /// in-memory copy would drop what it registered. Without a file, the live
    /// entries stand.
    async fn persisted_entries(
        &self,
    ) -> Result<BTreeMap<MachineId, PublicRelayEntry>, PublicRelayError> {
        if self.store.path().exists() {
            return Ok(self.store.load_snapshot().await?.entries);
        }
        Ok(self.snapshot.read().await.entries.clone())
    }

    async fn machine_limit(&self, machine_id: &MachineId) -> Arc<Semaphore> {
        if let Some(limit) = self
            .per_machine_limits
            .read()
            .await
            .get(machine_id)
            .cloned()
        {
            return limit;
        }
        let mut limits = self.per_machine_limits.write().await;
        limits
            .entry(machine_id.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(PUBLIC_PER_MACHINE_CONCURRENCY)))
            .clone()
    }

    async fn rebuild_machine_limits(&self) {
        let snapshot = self.snapshot.read().await;
        let mut limits = self.per_machine_limits.write().await;
        limits.retain(|machine, _| snapshot.entries.contains_key(machine));
        for machine in snapshot.entries.keys() {
            limits
                .entry(machine.clone())
                .or_insert_with(|| Arc::new(Semaphore::new(PUBLIC_PER_MACHINE_CONCURRENCY)));
        }
    }
}

fn snapshot_from_entries(
    entries: Vec<PublicRelayEntry>,
) -> Result<PublicRelaySnapshot, PublicRelayError> {
    let mut snapshot = PublicRelaySnapshot::default();
    for entry in entries {
        entry.target()?;
        snapshot.entries.insert(entry.machine_id.clone(), entry);
    }
    Ok(snapshot)
}

#[cfg(test)]
mod edit_tests;

#[cfg(test)]
mod tests;
