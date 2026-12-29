//! Reversible admission and local rolling-update control.
//!
//! Ingress leases and the gate are one lock domain. A zero ingress count is
//! not a proof that the full daemon is idle: detached runners, automations,
//! terminals, and startup workers need their own admission/settlement proof.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "linux")]
pub(crate) mod external_local;
#[cfg(unix)]
pub(crate) mod generation;
pub(crate) mod owned_worker;
pub(crate) mod startup_effects;
pub(crate) mod watch_admission;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Open,
    Draining,
    Drained,
    Committed,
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
    committed: bool,
    fence_recorded: bool,
    maintenance: bool,
}

#[derive(Debug, Default)]
struct Inner {
    requests: usize,
    upgraded: usize,
    transaction: Option<Transaction>,
    drained: bool,
    application_ready: bool,
    #[cfg(unix)]
    recovery_precondition: Option<std::sync::Weak<crate::durable_state::CandidateRecoveryProof>>,
    #[cfg(unix)]
    readiness_state: Option<(u64, std::sync::Weak<crate::api::state::AppState>)>,
    #[cfg(unix)]
    readiness_generation: u64,
    released: bool,
    sources: HashMap<DrainSource, SourceState>,
    #[cfg(unix)]
    generation: Option<generation::GenerationOwner>,
    #[cfg(target_os = "linux")]
    maintenance_bridge_admission: Option<crate::installation::bridge_lock::TransitionLease>,
    #[cfg(feature = "gateway")]
    event_receipts_observed: Option<bool>,
    #[cfg(test)]
    synthetic_generation: bool,
}

#[derive(Debug)]
pub(crate) struct DrainGate {
    inner: Mutex<Inner>,
    required_sources: &'static [DrainSource],
    quarantine: Option<Quarantine>,
    marker_path: Option<PathBuf>,
    initial_startup_admitted: CancellationToken,
}

/// Fixed inventory. Each owning runtime must explicitly register and account
/// for its work; missing or withdrawn evidence is never assumed to be zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DrainSource {
    CodeMode,
    AgentHost,
    Automations,
    Terminals,
    Relay,
    BackgroundWorkers,
    AgentEvents,
    UpstreamRuntime,
}

const REQUIRED_SOURCES: &[DrainSource] = &[
    DrainSource::CodeMode,
    DrainSource::AgentHost,
    DrainSource::Automations,
    DrainSource::Terminals,
    DrainSource::Relay,
    DrainSource::BackgroundWorkers,
    DrainSource::AgentEvents,
    DrainSource::UpstreamRuntime,
];

#[derive(Debug, Default)]
struct SourceState {
    registered: bool,
    accounted: bool,
    unknown: bool,
    shutdown_settled: bool,
    active: usize,
}

/// An authoritative owner keeps this registration for the runtime's lifetime.
/// Owners must account for preexisting work before declaring readiness.
#[derive(Debug)]
pub(crate) struct SourceRegistration {
    gate: Arc<DrainGate>,
    source: DrainSource,
}

/// Retain for real work lifetime, including detached execution.
#[derive(Debug)]
pub(crate) struct SourceLease {
    gate: Arc<DrainGate>,
    source: DrainSource,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Quarantine {
    version: u8,
    id: String,
    expected_sha256: String,
    #[cfg(unix)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<crate::durable_state::CandidateRecoveryReference>,
}

#[derive(Debug, serde::Serialize)]
struct Observation {
    version: u8,
    id: String,
    phase: Phase,
    http_requests: Option<usize>,
    upgraded_connections: Option<usize>,
    active_work: ActiveWork,
    baseline_known: bool,
    bridge_excluded: bool,
    external_local_clear: bool,
    accounted_sources: Vec<DrainSource>,
    unaccounted_sources: Vec<DrainSource>,
    application_ready: bool,
    #[cfg(unix)]
    recovery_precondition: bool,
    #[cfg(unix)]
    storage_precondition: bool,
    handoff_ready: bool,
    candidate_sha256: Option<String>,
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
    Commit {
        id: String,
        candidate_sha256: String,
    },
    Release {
        id: String,
        candidate_sha256: String,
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

/// A one-way initial-startup latch, not a general work lease. Normal
/// startup is already admitted; quarantined startup opens this only after
/// the exact marker is durably retired by a successful release.
fn initial_startup_admission(open: bool) -> CancellationToken {
    let admitted = CancellationToken::new();
    if open {
        admitted.cancel();
    }
    admitted
}

impl DrainGate {
    pub(crate) fn unsupported() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::default(),
            required_sources: REQUIRED_SOURCES,
            quarantine: None,
            marker_path: None,
            initial_startup_admitted: initial_startup_admission(true),
        })
    }

    fn quarantined(marker: Quarantine, marker_path: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::default(),
            required_sources: REQUIRED_SOURCES,
            quarantine: Some(marker),
            marker_path,
            initial_startup_admitted: initial_startup_admission(false),
        })
    }

    fn startup_admitted(&self) -> bool {
        self.initial_startup_admitted.is_cancelled()
    }

    async fn wait_for_startup_admission(&self) {
        self.initial_startup_admitted.cancelled().await;
    }

    /// Worker stays owned by its existing cancellation/join lifecycle. Do
    /// not race an already started worker against cancellation: it must
    /// settle and join its own asynchronous operations before returning.
    #[cfg(any(feature = "gateway", test))]
    pub(crate) async fn run_owned_after_startup_admission(
        &self,
        cancel: &CancellationToken,
        worker: impl Future<Output = ()>,
    ) {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            () = self.wait_for_startup_admission() => {}
        }
        if !cancel.is_cancelled() {
            worker.await;
        }
    }

    /// Bind exact independently verified recovery precondition to the
    /// quarantined generation. It is not application readiness or work proof.
    #[cfg(unix)]
    pub(crate) fn record_candidate_recovery(
        &self,
        proof: &Arc<crate::durable_state::CandidateRecoveryProof>,
    ) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        if inner.released
            || self
                .quarantine
                .as_ref()
                .and_then(|marker| marker.recovery.as_ref())
                != Some(&proof.reference)
        {
            return false;
        }
        inner.recovery_precondition = Some(Arc::downgrade(proof));
        true
    }

    /// The exact verified recovery owner is available only while this
    /// candidate's known generation remains quarantined before admission.
    #[cfg(all(unix, feature = "gateway"))]
    pub(crate) fn candidate_idle_recovery(
        &self,
    ) -> Option<Arc<crate::durable_state::CandidateRecoveryProof>> {
        let inner = self.inner.lock().ok()?;
        if self.quarantine.is_none()
            || inner.released
            || self.startup_admitted()
            || !Self::generation_known(&inner)
        {
            return None;
        }
        let proof = inner.recovery_precondition.as_ref()?.upgrade()?;
        (proof.owners_live() && proof.storage_verified()).then_some(proof)
    }

    /// Retire the exact marker before admission opens. A failed or uncertain
    /// retirement never opens this in-memory gate.
    fn retire_marker(&self, marker: &Quarantine) -> bool {
        #[cfg(unix)]
        {
            self.marker_path
                .as_ref()
                .is_some_and(|path| local::retire_marker(path, marker).is_ok())
        }
        #[cfg(not(unix))]
        {
            let _ = (marker, &self.marker_path);
            false
        }
    }

    fn expire(inner: &mut Inner) {
        if inner
            .transaction
            .as_ref()
            .is_some_and(|t| !t.committed && Instant::now() >= t.deadline)
        {
            // Drained is a reversible observation, not a committed handoff.
            // A lost controller must not keep admissions closed forever.
            inner.transaction = None;
            inner.drained = false;
        }
    }

    /// Register exactly one owner per source. A source with unresolved prior
    /// leases cannot be replaced; dropping ownership withdraws its proof.
    pub(crate) fn register_source(
        self: &Arc<Self>,
        source: DrainSource,
    ) -> Option<SourceRegistration> {
        let mut inner = self.inner.lock().ok()?;
        Self::expire(&mut inner);
        if inner.transaction.is_some() || !self.required_sources.contains(&source) {
            return None;
        }
        let state = inner.sources.entry(source).or_default();
        if state.registered || state.active != 0 {
            return None;
        }
        state.registered = true;
        state.accounted = false;
        Some(SourceRegistration {
            gate: Arc::clone(self),
            source,
        })
    }

    /// Injection into the owning lower-layer runtime, without a product
    /// dependency from that runtime.
    pub(crate) fn runtime_source(
        self: &Arc<Self>,
        source: DrainSource,
    ) -> Option<Arc<dyn labby_runtime::RuntimeDrainSource>> {
        self.register_source(source)
            .map(|owner| -> Arc<dyn labby_runtime::RuntimeDrainSource> { Arc::new(owner) })
    }

    /// The bound standalone TCP listener owns this snapshot's lifetime. Use
    /// a weak reference so the gate cannot keep a stopped listener's application
    /// state (and its registered runtime owners) alive.
    #[cfg(unix)]
    pub(crate) fn attach_readiness_state(
        self: &Arc<Self>,
        state: &Arc<crate::api::state::AppState>,
    ) -> Option<ReadinessRegistration> {
        let mut inner = self.inner.lock().ok()?;
        inner.application_ready = false;
        inner.readiness_generation = inner.readiness_generation.checked_add(1)?;
        let generation = inner.readiness_generation;
        inner.readiness_state = Some((generation, Arc::downgrade(state)));
        Some(ReadinessRegistration {
            gate: Arc::clone(self),
            generation,
        })
    }

    /// Withdraw before ordinary shutdown begins dismantling runtime owners.
    #[cfg(unix)]
    pub(crate) fn clear_application_readiness(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.application_ready = false;
            inner.readiness_state = None;
            #[cfg(feature = "gateway")]
            {
                inner.event_receipts_observed = None;
            }
        }
    }

    /// Re-evaluate the same local application predicate as /ready for each
    /// authorized control observation, rather than treating a bound socket as
    /// healthy forever. No public route bypass or integrated provider call.
    #[cfg(unix)]
    async fn refresh_application_readiness(&self) {
        let source = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            inner.application_ready = false;
            #[cfg(feature = "gateway")]
            {
                inner.event_receipts_observed = None;
            }
            inner.readiness_state.clone()
        };
        let Some((generation, source)) = source else {
            return;
        };
        let Some(state) = source.upgrade() else {
            return;
        };
        let ready = tokio::time::timeout(
            Duration::from_millis(250),
            crate::api::health::standalone_application_ready(&state),
        )
        .await
        .unwrap_or(false);
        // An independent bridge may have touched the durable receipt state
        // between startup and drain. Read it under actual store ownership only
        // while a verified exclusive participating-bridge owner excludes new
        // bridge work. A timed-out observation never reuses an old snapshot.
        #[cfg(feature = "gateway")]
        let event_receipts = if self
            .inner
            .lock()
            .is_ok_and(|inner| Self::bridge_excluded(&inner))
            && state.agent_notifications.is_enabled()
        {
            tokio::time::timeout(
                Duration::from_millis(300),
                state.agent_notifications.event_receipt_snapshot(),
            )
            .await
            .ok()
            .and_then(Result::ok)
        } else {
            None
        };
        if let Ok(mut inner) = self.inner.lock()
            && inner
                .readiness_state
                .as_ref()
                .is_some_and(|(current, _)| *current == generation)
        {
            // Shutdown/source replacement could have invalidated the probe
            // while it awaited a local subsystem lock. Never revive that proof.
            inner.application_ready = ready;
            #[cfg(feature = "gateway")]
            if let Some(evidence) = event_receipts {
                if evidence.unknown
                    || (evidence.open
                        && inner
                            .sources
                            .get(&DrainSource::AgentEvents)
                            .is_none_or(|state| state.active == 0))
                {
                    if let Some(source) = inner.sources.get_mut(&DrainSource::AgentEvents) {
                        source.accounted = false;
                        source.unknown = true;
                        source.shutdown_settled = false;
                    }
                } else {
                    // An open receipt is locally busy until a later clean
                    // snapshot, even if its in-memory lease drops meanwhile.
                    inner.event_receipts_observed = Some(evidence.open);
                }
            }
        }
    }

    #[cfg(test)]
    fn mark_application_ready(&self) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        inner.application_ready = true;
        true
    }

    #[cfg(unix)]
    pub(crate) fn begin_generation(
        &self,
        lifecycle: &crate::installation::InstallationLifecycleLock,
        installation: &str,
        fresh: bool,
        image: Option<String>,
    ) -> anyhow::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("rolling generation gate unavailable"))?;
        anyhow::ensure!(
            inner.generation.is_none() && inner.sources.values().all(|s| !s.accounted),
            "rolling generation already initialized"
        );
        let candidate = self.quarantine.as_ref().and_then(|marker| {
            let owner = inner.recovery_precondition.as_ref()?.upgrade()?;
            (owner.owners_live()
                && owner.storage_verified()
                && owner
                    .covers_existing_file(&lifecycle.paths().root().join(generation::RECORD_FILE))
                && {
                    #[cfg(target_os = "linux")]
                    {
                        owner.covers_existing_file(
                            &lifecycle.paths().root().join(external_local::RECORD_FILE),
                        )
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        true
                    }
                })
            .then_some(generation::CandidateGeneration {
                transaction: &marker.id,
                image: &marker.expected_sha256,
            })
        });
        inner.generation = Some(generation::GenerationOwner::begin(
            lifecycle,
            installation,
            fresh && self.quarantine.is_none(),
            image,
            candidate,
        )?);
        Ok(())
    }

    fn generation_known(inner: &Inner) -> bool {
        #[cfg(test)]
        if inner.synthetic_generation {
            return true;
        }
        #[cfg(unix)]
        {
            inner
                .generation
                .as_ref()
                .is_some_and(generation::GenerationOwner::baseline_known)
        }
        #[cfg(not(unix))]
        {
            let _ = inner;
            false
        }
    }

    fn record_fence(inner: &mut Inner, id: &str, next: &str, running: &str) -> bool {
        #[cfg(test)]
        if inner.synthetic_generation {
            return true;
        }
        #[cfg(unix)]
        {
            inner
                .generation
                .as_mut()
                .is_some_and(|owner| owner.fence(id, next, running).is_ok())
        }
        #[cfg(not(unix))]
        {
            let _ = (inner, id, next, running);
            false
        }
    }

    fn reopen_generation(inner: &mut Inner) -> bool {
        #[cfg(test)]
        if inner.synthetic_generation {
            return true;
        }
        #[cfg(unix)]
        {
            inner
                .generation
                .as_mut()
                .is_some_and(|owner| owner.reopen().is_ok())
        }
        #[cfg(not(unix))]
        {
            let _ = inner;
            false
        }
    }

    /// Ordinary orderly restart may preserve a genuinely known baseline,
    /// but only if the current generation and all owners already prove idle.
    /// Busy/unknown installs continue ordinary shutdown, with no clean receipt.
    #[cfg(unix)]
    pub(crate) async fn begin_maintenance_shutdown(&self) {
        #[cfg(target_os = "linux")]
        {
            let transition = {
                let Ok(inner) = self.inner.lock() else { return };
                if inner.transaction.is_some()
                    || !self.startup_admitted()
                    || !self.local_sources_proven(&inner)
                    || Self::busy(&inner)
                {
                    return;
                }
                let Some(owner) = inner.generation.as_ref() else {
                    return;
                };
                let Ok(guard) = crate::installation::bridge_lock::TransitionLease::acquire(
                    owner.root(),
                    nix::unistd::Uid::effective(),
                ) else {
                    return;
                };
                guard
            };
            self.refresh_application_readiness().await;
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            if inner.transaction.is_some()
                || !self.startup_admitted()
                || !self.work_proven(&inner)
                || Self::busy(&inner)
            {
                return;
            }
            let Some(image) = inner
                .generation
                .as_ref()
                .and_then(generation::GenerationOwner::known_image)
            else {
                return;
            };
            let id = format!("maintenance-{}", ulid::Ulid::new());
            inner.maintenance_bridge_admission = Some(transition);
            inner.transaction = Some(Transaction {
                id: id.clone(),
                candidate_sha256: image.clone(),
                deadline: Instant::now(),
                committed: true,
                fence_recorded: false,
                maintenance: true,
            });
            let recorded = inner
                .generation
                .as_mut()
                .is_some_and(|owner| owner.maintenance_fence(&id, &image).is_ok());
            if let Some(transaction) = inner.transaction.as_mut() {
                transaction.fence_recorded = recorded;
            }
        }
    }

    /// Only the real successful shutdown path can call this. All individual
    /// owners must have explicitly reported actual shutdown settlement.
    #[cfg(unix)]
    pub(crate) fn finish_generation(&self) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        let Some(transaction) = inner.transaction.as_ref() else {
            return false;
        };
        if !transaction.committed
            || !transaction.fence_recorded
            || !Self::bridge_excluded(&inner)
            || !Self::external_local_clear(&inner)
            || Self::busy(&inner)
            || !self.required_sources.iter().all(|source| {
                inner
                    .sources
                    .get(source)
                    .is_some_and(|state| state.shutdown_settled && !state.unknown)
            })
        {
            return false;
        }
        let id = transaction.id.clone();
        let candidate = transaction.candidate_sha256.clone();
        inner
            .generation
            .as_mut()
            .is_some_and(|owner| owner.settle(&id, &candidate).is_ok())
    }

    #[cfg(test)]
    fn allow_synthetic_generation_fixture(&self) {
        self.inner.lock().unwrap().synthetic_generation = true;
    }

    fn bridge_excluded(inner: &Inner) -> bool {
        #[cfg(test)]
        if inner.synthetic_generation {
            return true;
        }
        #[cfg(target_os = "linux")]
        {
            inner.generation.as_ref().is_some_and(|owner| {
                crate::installation::bridge_lock::transition_excluded(owner.root())
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = inner;
            false
        }
    }

    fn external_local_clear(inner: &Inner) -> bool {
        #[cfg(test)]
        if inner.synthetic_generation {
            return true;
        }
        #[cfg(target_os = "linux")]
        {
            inner
                .generation
                .as_ref()
                .is_some_and(generation::GenerationOwner::external_local_clear)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = inner;
            false
        }
    }

    fn local_sources_proven(&self, inner: &Inner) -> bool {
        Self::generation_known(inner)
            && self.required_sources.iter().all(|source| {
                inner
                    .sources
                    .get(source)
                    .is_some_and(|state| state.registered && state.accounted && !state.unknown)
            })
    }

    fn event_receipts_proven(&self, inner: &Inner) -> bool {
        #[cfg(test)]
        if inner.synthetic_generation {
            return true;
        }
        #[cfg(feature = "gateway")]
        {
            !self.required_sources.contains(&DrainSource::AgentEvents)
                || inner.event_receipts_observed.is_some()
        }
        #[cfg(not(feature = "gateway"))]
        {
            let _ = inner;
            false
        }
    }

    fn work_proven(&self, inner: &Inner) -> bool {
        self.local_sources_proven(inner)
            && Self::bridge_excluded(inner)
            && Self::external_local_clear(inner)
            && self.event_receipts_proven(inner)
    }

    fn busy(inner: &Inner) -> bool {
        #[cfg(feature = "gateway")]
        if inner.event_receipts_observed == Some(true) {
            return true;
        }
        inner.requests != 0
            || inner.upgraded != 0
            || inner.sources.values().any(|source| source.active != 0)
    }

    /// A lease lasts through response body completion, not just handler return.
    pub(crate) fn enter(self: &Arc<Self>) -> Option<WorkLease> {
        let mut inner = self.inner.lock().ok()?;
        Self::expire(&mut inner);
        if self.quarantine.is_some() && !inner.released || inner.transaction.is_some() {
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
            | Command::Commit { id, .. }
            | Command::Release { id, .. } => id.clone(),
        };
        let mut result = Observation {
            version: 1,
            id: id.clone(),
            phase: Phase::Unsupported,
            http_requests: None,
            upgraded_connections: None,
            active_work: ActiveWork::Unknown,
            baseline_known: false,
            bridge_excluded: false,
            external_local_clear: false,
            accounted_sources: Vec::new(),
            unaccounted_sources: self.required_sources.to_vec(),
            application_ready: false,
            #[cfg(unix)]
            recovery_precondition: false,
            #[cfg(unix)]
            storage_precondition: false,
            handoff_ready: false,
            candidate_sha256: None,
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
        result.baseline_known = Self::generation_known(&inner);
        result.bridge_excluded = Self::bridge_excluded(&inner);
        result.external_local_clear = Self::external_local_clear(&inner);
        (result.accounted_sources, result.unaccounted_sources) =
            self.required_sources.iter().copied().partition(|source| {
                inner
                    .sources
                    .get(source)
                    .is_some_and(|state| state.registered && state.accounted && !state.unknown)
            });
        let proven = self.work_proven(&inner);
        let busy = Self::busy(&inner);
        result.application_ready = inner.application_ready;
        if let Some(marker) = &self.quarantine
            && !inner.released
        {
            if marker.id != id {
                result.reason = Some("transaction_mismatch");
                return result;
            }
            result.phase = Phase::Quarantined;
            #[cfg(unix)]
            let recovery_owner = inner
                .recovery_precondition
                .as_ref()
                .and_then(std::sync::Weak::upgrade);
            #[cfg(unix)]
            {
                result.recovery_precondition = recovery_owner
                    .as_ref()
                    .is_some_and(|proof| proof.owners_live());
                result.storage_precondition = recovery_owner
                    .as_ref()
                    .is_some_and(|proof| proof.owners_live() && proof.storage_verified());
            }
            result.candidate_sha256 = Some(marker.expected_sha256.clone());
            result.reason = Some(if result.external_local_clear {
                "candidate_application_readiness_unproven"
            } else {
                "local_cli_ownership_unsettled"
            });
            #[cfg(unix)]
            let recovery_proven = marker.recovery.is_none() || result.storage_precondition;
            #[cfg(not(unix))]
            let recovery_proven = false;
            if result.application_ready
                && recovery_proven
                && proven
                && !busy
                && result.binary_sha256.as_ref() == Some(&marker.expected_sha256)
            {
                result.reason = None;
                result.active_work = ActiveWork::Zero;
                if let Command::Release {
                    candidate_sha256, ..
                } = command
                    && candidate_sha256 == marker.expected_sha256
                {
                    if self.retire_marker(marker) {
                        #[cfg(unix)]
                        if let Some(owner) = recovery_owner.as_ref()
                            && !owner.release_owners()
                        {
                            result.reason = Some("candidate_recovery_owner_release_unconfirmed");
                            return result;
                        }
                        inner.released = true;
                        self.initial_startup_admitted.cancel();
                        result.phase = Phase::Open;
                    } else {
                        result.reason = Some("candidate_marker_retirement_unconfirmed");
                    }
                }
            }
            return result;
        }
        // A release acknowledged by the candidate remains visible to the
        // same controller if the response is lost; do not reopen on a new ID.
        if let Some(marker) = &self.quarantine
            && inner.released
            && matches!(&command, Command::Status { .. } | Command::Release { .. })
            && inner.transaction.is_none()
        {
            let matching = marker.id == id
                && match &command {
                    Command::Release {
                        candidate_sha256, ..
                    } => candidate_sha256 == &marker.expected_sha256,
                    _ => true,
                };
            if !matching {
                result.reason = Some("transaction_mismatch");
                return result;
            }
            result.phase = Phase::Open;
            result.candidate_sha256 = Some(marker.expected_sha256.clone());
            result.active_work = if !proven {
                ActiveWork::Unknown
            } else if busy {
                ActiveWork::Busy
            } else {
                ActiveWork::Zero
            };
            result.reason = None;
            return result;
        }
        // Cancel remains available even after an owner withdraws evidence.
        // A committed fence never expires; recovery explicitly cancels it.
        if (!proven || !inner.application_ready) && !matches!(command, Command::Cancel { .. }) {
            if result.baseline_known && !result.external_local_clear {
                result.reason = Some("local_cli_ownership_unsettled");
            }
            if let Some(transaction) = &inner.transaction {
                result.candidate_sha256 = Some(transaction.candidate_sha256.clone());
            }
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
                        committed: false,
                        fence_recorded: false,
                        maintenance: false,
                    });
                }
            }
            Command::Cancel { .. } => {
                if inner.transaction.as_ref().is_some_and(|t| t.id != id) {
                    result.reason = Some("transaction_mismatch");
                    return result;
                }
                if inner.transaction.as_ref().is_some_and(|t| t.maintenance) {
                    result.reason = Some("maintenance_shutdown_committed");
                    return result;
                }
                if inner.transaction.as_ref().is_some_and(|t| t.committed)
                    && !Self::reopen_generation(&mut inner)
                {
                    result.reason = Some("generation_reopen_unverified");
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
            Command::Commit {
                candidate_sha256, ..
            } => {
                let Some(transaction) = &mut inner.transaction else {
                    result.reason = Some("transaction_mismatch");
                    return result;
                };
                if transaction.id != id || transaction.candidate_sha256 != candidate_sha256 {
                    result.reason = Some("transaction_mismatch");
                    return result;
                }
                if busy || !proven || !result.application_ready || result.binary_sha256.is_none() {
                    result.reason = Some("work_proof_unavailable");
                    return result;
                }
                // Keep the gate committed even if fsync fails ambiguously.
                // No stop is acknowledged until the exact durable fence exists.
                transaction.committed = true;
                transaction.fence_recorded = false;
                let recorded = Self::record_fence(
                    &mut inner,
                    &id,
                    &candidate_sha256,
                    result.binary_sha256.as_deref().unwrap_or_default(),
                );
                if !recorded {
                    result.reason = Some("generation_commit_unverified");
                    return result;
                }
                if let Some(transaction) = inner.transaction.as_mut() {
                    transaction.fence_recorded = true;
                }
            }
            Command::Release { .. } => {
                result.reason = Some("not_quarantined");
                return result;
            }
        }
        if inner
            .transaction
            .as_ref()
            .is_some_and(|t| t.committed && !t.fence_recorded)
        {
            result.reason = Some("generation_commit_unverified");
            return result;
        }
        result.active_work = if !proven {
            ActiveWork::Unknown
        } else if busy {
            ActiveWork::Busy
        } else {
            ActiveWork::Zero
        };
        result.reason = None;
        result.candidate_sha256 = inner
            .transaction
            .as_ref()
            .map(|t| t.candidate_sha256.clone());
        result.handoff_ready = inner.transaction.is_some()
            && proven
            && result.application_ready
            && !busy
            && result.binary_sha256.is_some();
        result.phase = if inner.transaction.is_none() {
            Phase::Open
        } else if inner.transaction.as_ref().is_some_and(|t| t.committed) {
            Phase::Committed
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

/// Listener lifetime fence: even an error or cancellation withdraws the
/// readiness attachment before an in-flight local probe may report it.
#[cfg(unix)]
pub(crate) struct ReadinessRegistration {
    gate: Arc<DrainGate>,
    generation: u64,
}

#[cfg(unix)]
impl Drop for ReadinessRegistration {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.gate.inner.lock()
            && inner
                .readiness_state
                .as_ref()
                .is_some_and(|(current, _)| *current == self.generation)
        {
            inner.application_ready = false;
            inner.readiness_state = None;
            #[cfg(feature = "gateway")]
            {
                inner.event_receipts_observed = None;
            }
        }
    }
}

impl SourceRegistration {
    /// Count an admitted work item before it starts. Admission and prepare
    /// share the same lock; no newly started work can race a zero proof.
    pub(crate) fn enter(&self) -> Option<SourceLease> {
        let mut inner = self.gate.inner.lock().ok()?;
        DrainGate::expire(&mut inner);
        if self.gate.quarantine.is_some() && !inner.released || inner.transaction.is_some() {
            return None;
        }
        let state = inner.sources.get_mut(&self.source)?;
        if !state.registered {
            return None;
        }
        state.active = state.active.checked_add(1)?;
        Some(SourceLease {
            gate: Arc::clone(&self.gate),
            source: self.source,
        })
    }

    /// The actual RMCP transport can register a queued request after its
    /// higher-level caller obtained admission. During a reversible fence we
    /// cannot prove that this send belongs to that prior caller, so preserve
    /// the operation while atomically withdrawing update proof and counting
    /// actual transport work. Commit and late send share the same mutex.
    fn enter_transport(&self) -> Option<SourceLease> {
        let mut inner = self.gate.inner.lock().ok()?;
        DrainGate::expire(&mut inner);
        if self.gate.quarantine.is_some() && !inner.released
            || inner
                .transaction
                .as_ref()
                .is_some_and(|transaction| transaction.committed)
        {
            return None;
        }
        let reversible = inner.transaction.is_some();
        let state = inner.sources.get_mut(&self.source)?;
        if !state.registered {
            return None;
        }
        if reversible {
            state.accounted = false;
            state.unknown = true;
            state.shutdown_settled = false;
        }
        state.active = state.active.checked_add(1)?;
        Some(SourceLease {
            gate: Arc::clone(&self.gate),
            source: self.source,
        })
    }

    /// Withdraw proof if observation becomes incomplete. Existing leases
    /// continue to count, but absence of more work is no longer authoritative.
    pub(crate) fn mark_unknown(&self) {
        if let Ok(mut inner) = self.gate.inner.lock()
            && let Some(state) = inner.sources.get_mut(&self.source)
        {
            state.accounted = false;
            state.unknown = true;
            state.shutdown_settled = false;
        }
    }

    /// Once the owner has accounted for all preexisting activity and fenced
    /// every admission route, this source can contribute authoritative proof.
    pub(crate) fn mark_accounted(&self) -> bool {
        let Ok(mut inner) = self.gate.inner.lock() else {
            return false;
        };
        if !DrainGate::generation_known(&inner) || inner.transaction.is_some() {
            return false;
        }
        let Some(state) = inner.sources.get_mut(&self.source) else {
            return false;
        };
        if !state.registered || state.unknown {
            return false;
        }
        state.accounted = true;
        true
    }

    fn mark_shutdown_settled(&self) -> bool {
        let Ok(mut inner) = self.gate.inner.lock() else {
            return false;
        };
        if !inner
            .transaction
            .as_ref()
            .is_some_and(|t| t.committed && t.fence_recorded)
        {
            return false;
        }
        let Some(state) = inner.sources.get_mut(&self.source) else {
            return false;
        };
        if !state.registered || !state.accounted || state.unknown || state.active != 0 {
            return false;
        }
        state.shutdown_settled = true;
        true
    }
}

impl labby_runtime::RuntimeDrainLease for SourceLease {}

impl labby_runtime::RuntimeDrainSource for SourceRegistration {
    fn enter(&self) -> Option<Arc<dyn labby_runtime::RuntimeDrainLease>> {
        SourceRegistration::enter(self)
            .map(|lease| -> Arc<dyn labby_runtime::RuntimeDrainLease> { Arc::new(lease) })
    }

    fn enter_transport(&self) -> Option<Arc<dyn labby_runtime::RuntimeDrainLease>> {
        SourceRegistration::enter_transport(self)
            .map(|lease| -> Arc<dyn labby_runtime::RuntimeDrainLease> { Arc::new(lease) })
    }

    fn baseline_known(&self) -> bool {
        self.gate
            .inner
            .lock()
            .is_ok_and(|inner| DrainGate::generation_known(&inner))
    }

    fn mark_shutdown_settled(&self) -> bool {
        SourceRegistration::mark_shutdown_settled(self)
    }

    fn mark_accounted(&self) -> bool {
        SourceRegistration::mark_accounted(self)
    }

    fn mark_unknown(&self) {
        SourceRegistration::mark_unknown(self);
    }
}

impl Drop for SourceRegistration {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.gate.inner.lock()
            && let Some(state) = inner.sources.get_mut(&self.source)
        {
            if state.active != 0 || (state.accounted && !state.shutdown_settled) {
                state.unknown = true;
            }
            state.registered = false;
            state.accounted = false;
        }
    }
}

impl Drop for SourceLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.gate.inner.lock()
            && let Some(state) = inner.sources.get_mut(&self.source)
        {
            state.active = state.active.saturating_sub(1);
        }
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

    fn read_marker(path: &Path) -> Result<Option<Quarantine>> {
        let metadata = match fs::symlink_metadata(path) {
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
        let bytes = crate::installation::secure_file::read_private(path)
            .context("read private rolling-update quarantine marker")?;
        ensure!(
            bytes.len() <= 4096,
            "rolling-update quarantine marker is too large"
        );
        let marker: Quarantine =
            serde_json::from_slice(&bytes).context("invalid rolling-update quarantine marker")?;
        ensure!(
            valid_id(&marker.id)
                && valid_digest(&marker.expected_sha256)
                && match (marker.version, marker.recovery.as_ref()) {
                    (1, None) => true,
                    (2, Some(reference)) =>
                        reference.bundle.is_absolute()
                            && reference.key_path.is_absolute()
                            && valid_digest(&reference.manifest_sha256),
                    _ => false,
                },
            "invalid rolling-update quarantine marker"
        );
        Ok(Some(marker))
    }

    pub(crate) fn recovery_reference(
        marker: &Quarantine,
    ) -> Option<&crate::durable_state::CandidateRecoveryReference> {
        marker.recovery.as_ref()
    }

    pub(crate) fn quarantine(root: &Path) -> Result<Option<Quarantine>> {
        let marker = read_marker(&root.join(MARKER_NAME))?;
        if let Some(marker) = &marker {
            ensure!(
                executable_digest()? == marker.expected_sha256,
                "rolling-update quarantine image mismatch"
            );
        }
        Ok(marker)
    }

    /// Called only while the daemon owns the installation lifecycle lock and
    /// its admission mutex. Unlink is atomic; parent sync makes it durable.
    pub(super) fn retire_marker(path: &Path, expected: &Quarantine) -> Result<()> {
        ensure!(
            read_marker(path)?.as_ref() == Some(expected),
            "rolling-update quarantine marker changed"
        );
        fs::remove_file(path).context("retire rolling-update quarantine marker")?;
        fs::File::open(path.parent().context("quarantine marker parent")?)?
            .sync_all()
            .context("persist quarantine marker retirement")
    }

    pub(crate) fn gate(root: &Path, marker: Option<Quarantine>) -> Arc<DrainGate> {
        marker.map_or_else(DrainGate::unsupported, |marker| {
            DrainGate::quarantined(marker, Some(root.join(MARKER_NAME)))
        })
    }

    /// Lifecycle-locked owner socket; not mounted on HTTP or any MCP route.
    pub(crate) struct Control {
        task: tokio::task::JoinHandle<()>,
        path: PathBuf,
        identity: (u64, u64),
        binary_sha256: Option<String>,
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
            let binary_sha256 = binary.clone();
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
                binary_sha256,
            })
        }

        pub(crate) fn image_digest(&self) -> Option<String> {
            self.binary_sha256.clone()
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
        gate.refresh_application_readiness().await;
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
