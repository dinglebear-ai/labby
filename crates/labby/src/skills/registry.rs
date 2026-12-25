//! Atomic, process-owned generations of first-party Skills.

use std::collections::{BTreeMap, VecDeque};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::Weak;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use arc_swap::ArcSwap;
use labby_runtime::artifacts::{ArtifactError, ArtifactStore, LibraryMutation, LibrarySnapshot};
#[cfg(test)]
use labby_runtime::skills::limits;
use labby_runtime::skills::{
    ResourceDigest, SKILL_MD_FILE, SkillProviderKind, first_party_skill_uri,
};

pub(crate) use super::admission::AdmissionLimits as GenerationLimits;
use super::admission::{AdmissionTotals, AdmissionViolation};
#[cfg(test)]
use super::local::load_local_skills_bounded;
use super::local::{
    LocalLoadCounters, LocalLoadLimit, LocalLoadLimits, LocalSkill, LocalSkillRejection, SkillRoot,
    load_skill_roots_bounded,
};
#[cfg(test)]
use super::providers::CollisionRejection;
use super::providers::{ArtifactSkillAccess, FirstPartySkillProviders};

/// Restart-stable identity supplied by the persisted Artifact library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GenerationSeed {
    pub(crate) version: u64,
    pub(crate) active_digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessGenerationInitialization {
    Initialized,
    AlreadyInitialized,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessGenerationConflict {
    pub(crate) requested: GenerationSeed,
    pub(crate) initialized: GenerationSeed,
}

#[derive(Debug)]
pub(crate) struct FirstPartyGeneration {
    pub(crate) id: u64,
    pub(crate) digest: String,
    pub(crate) active_digest: String,
    pub(crate) providers: FirstPartySkillProviders,
    pub(crate) rejected: Vec<LocalSkillRejection>,
    /// Which scan of the operator skills directory this generation serves.
    /// Publication rebases any generation built from an older scan onto the
    /// current one, so an Artifact activation prepared before a rescan cannot
    /// put removed or stale directory skills back.
    pub(crate) local_epoch: u64,
    /// Active Artifacts excluded while reconstructing at startup. Kept apart
    /// from directory rejections so a rescan replaces only the latter.
    pub(crate) artifact_rejected: Vec<LocalSkillRejection>,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "retained generation admission diagnostics")
    )]
    pub(crate) bytes: usize,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "retained generation admission diagnostics")
    )]
    pub(crate) resources: usize,
    #[expect(dead_code, reason = "retained startup degradation diagnostics")]
    pub(crate) degraded: Option<RefreshRejection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RefreshRejection {
    #[cfg(test)]
    Stale {
        expected: u64,
        actual: u64,
    },
    Limit {
        kind: &'static str,
        limit: usize,
        actual: usize,
    },
    Verification,
}

impl std::fmt::Display for RefreshRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(test)]
            Self::Stale { expected, actual } => {
                write!(f, "generation {expected} was expected, {actual} is live")
            }
            Self::Limit {
                kind,
                limit,
                actual,
            } => write!(
                f,
                "the {kind} limit would be exceeded: {limit} allowed, at least {actual} needed"
            ),
            Self::Verification => f.write_str("the skill listing could not be verified"),
        }
    }
}

impl From<&LocalLoadLimit> for RefreshRejection {
    fn from(limit: &LocalLoadLimit) -> Self {
        Self::Limit {
            kind: limit.kind,
            limit: limit.limit,
            actual: limit.actual,
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone)]
#[expect(
    dead_code,
    reason = "test diagnostics expose the complete refresh snapshot"
)]
pub(crate) struct RefreshDiagnostics {
    pub(crate) generation: u64,
    pub(crate) changed: bool,
    pub(crate) digest: String,
    pub(crate) rejected_skills: Vec<LocalSkillRejection>,
    pub(crate) collision_rejections: Vec<CollisionRejection>,
    pub(crate) skill_count: usize,
    pub(crate) resource_count: usize,
    pub(crate) bytes: usize,
    pub(crate) build_elapsed: Duration,
    pub(crate) coalesced: bool,
    pub(crate) counters: GenerationCounters,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GenerationCounters {
    pub(crate) builds: u64,
    pub(crate) scans: u64,
    pub(crate) files_scanned: u64,
    pub(crate) files_read: u64,
    pub(crate) bytes_read: u64,
    pub(crate) scan_nanos: u64,
    pub(crate) read_nanos: u64,
    pub(crate) hash_nanos: u64,
    pub(crate) validate_nanos: u64,
    pub(crate) index_nanos: u64,
    pub(crate) swap_nanos: u64,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RefreshTicket {
    generation: u64,
    epoch: u64,
    request: u64,
}

#[cfg(test)]
impl RefreshTicket {
    fn key(self, expected: Option<u64>) -> RefreshKey {
        RefreshKey {
            generation: self.generation,
            epoch: self.epoch,
            expected,
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RefreshKey {
    generation: u64,
    epoch: u64,
    expected: Option<u64>,
}

#[cfg(test)]
#[derive(Default)]
struct RefreshState {
    cached: BTreeMap<RefreshKey, Result<RefreshDiagnostics, RefreshRejection>>,
}

#[cfg(test)]
const MAX_CACHED_REFRESH_OUTCOMES: usize = 64;

#[cfg(test)]
impl RefreshState {
    fn cache(&mut self, key: RefreshKey, result: Result<RefreshDiagnostics, RefreshRejection>) {
        self.cached.insert(key, result);
        while self.cached.len() > MAX_CACHED_REFRESH_OUTCOMES {
            let Some(oldest) = self.cached.keys().next().copied() else {
                break;
            };
            self.cached.remove(&oldest);
        }
    }
}

#[cfg(test)]
#[derive(Default)]
struct AtomicGenerationCounters {
    builds: AtomicU64,
    scans: AtomicU64,
    files_scanned: AtomicU64,
    files_read: AtomicU64,
    bytes_read: AtomicU64,
    scan_nanos: AtomicU64,
    read_nanos: AtomicU64,
    hash_nanos: AtomicU64,
    validate_nanos: AtomicU64,
    index_nanos: AtomicU64,
    swap_nanos: AtomicU64,
}

pub(crate) struct FirstPartyGenerationManager {
    current: Arc<ArcSwap<FirstPartyGeneration>>,
    local: Arc<LocalSkillPublication>,
    #[cfg(test)]
    refresh: Mutex<RefreshState>,
    root: PathBuf,
    /// Git skill source checkouts scanned after `root`, in precedence order.
    source_roots: ArcSwap<Vec<SkillRoot>>,
    /// Serializes rescans so a scan that read an older root set cannot
    /// publish after one that read the newer set.
    rescan: Mutex<()>,
    /// See [`Self::stalled`].
    stalled: Mutex<Option<RefreshRejection>>,
    limits: GenerationLimits,
    initial_seed: GenerationSeed,
    #[cfg(test)]
    completed_build_epoch: AtomicU64,
    #[cfg(test)]
    counters: AtomicGenerationCounters,
    #[cfg(test)]
    next_ticket: AtomicU64,
    #[cfg(test)]
    live_generations: Mutex<Vec<Weak<FirstPartyGeneration>>>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GenerationObservability {
    pub(crate) current: u64,
    pub(crate) live_generations: usize,
    pub(crate) pinned_generations: usize,
}

impl FirstPartyGenerationManager {
    pub(crate) fn load() -> Self {
        Self::new(
            labby_runtime::lab_home().join("skills"),
            GenerationLimits::default(),
        )
    }

    pub(crate) fn new(root: PathBuf, limits: GenerationLimits) -> Self {
        Self::new_seeded(
            root,
            limits,
            GenerationSeed {
                version: 1,
                active_digest: String::new(),
            },
        )
    }

    pub(crate) fn new_seeded(
        root: PathBuf,
        limits: GenerationLimits,
        seed: GenerationSeed,
    ) -> Self {
        let initial_id = seed.version.max(1);
        let initial_seed = seed.clone();
        let (mut initial, _initial_load) = Self::build(
            &[SkillRoot::operator(root.clone())],
            limits,
            initial_id,
        )
        .unwrap_or_else(|(rejection, counters)| {
            tracing::error!(reason = ?rejection, "first-party Skill generation is degraded");
            let providers = FirstPartySkillProviders::from_local_skills([]);
            let (_, bytes, _, resources) = providers.admission_totals();
            (
                Arc::new(FirstPartyGeneration {
                    id: initial_id,
                    digest: if seed.active_digest.is_empty() {
                        ResourceDigest::of_bytes(b"degraded").to_wire()
                    } else {
                        seed.active_digest.clone()
                    },
                    active_digest: seed.active_digest.clone(),
                    providers,
                    rejected: Vec::new(),
                    local_epoch: 0,
                    artifact_rejected: Vec::new(),
                    bytes,
                    resources,
                    degraded: Some(rejection),
                }),
                counters,
            )
        });
        if !seed.active_digest.is_empty() {
            Arc::get_mut(&mut initial)
                .expect("new generation is not yet shared")
                .active_digest = seed.active_digest;
        }
        #[cfg(test)]
        let counters = {
            let counters = AtomicGenerationCounters::default();
            counters.builds.store(1, Ordering::Relaxed);
            counters
                .scans
                .store(_initial_load.directories_scanned as u64, Ordering::Relaxed);
            counters
                .files_scanned
                .store(_initial_load.files_scanned as u64, Ordering::Relaxed);
            counters
                .files_read
                .store(_initial_load.files_read as u64, Ordering::Relaxed);
            counters
                .bytes_read
                .store(_initial_load.bytes_read as u64, Ordering::Relaxed);
            counters
                .scan_nanos
                .store(_initial_load.scan_nanos, Ordering::Relaxed);
            counters
                .read_nanos
                .store(_initial_load.read_nanos, Ordering::Relaxed);
            counters
                .hash_nanos
                .store(_initial_load.hash_nanos, Ordering::Relaxed);
            counters
                .validate_nanos
                .store(_initial_load.validate_nanos, Ordering::Relaxed);
            counters
                .index_nanos
                .store(_initial_load.index_nanos, Ordering::Relaxed);
            counters
        };
        #[cfg(test)]
        let live_generations = Mutex::new(vec![Arc::downgrade(&initial)]);
        let layer = LocalSkillLayer {
            epoch: initial.local_epoch,
            digest: initial.digest.clone(),
            providers: initial.providers.clone(),
            rejected: initial.rejected.clone(),
        };
        let current = Arc::new(ArcSwap::from(initial));
        Self {
            local: Arc::new(LocalSkillPublication {
                activation: Arc::new(Mutex::new(())),
                publish: Mutex::new(()),
                layer: ArcSwap::from_pointee(layer),
                cell: Arc::clone(&current),
            }),
            current,
            #[cfg(test)]
            refresh: Mutex::new(RefreshState::default()),
            root,
            source_roots: ArcSwap::from_pointee(Vec::new()),
            rescan: Mutex::new(()),
            stalled: Mutex::new(None),
            limits,
            initial_seed,
            #[cfg(test)]
            completed_build_epoch: AtomicU64::new(1),
            #[cfg(test)]
            counters,
            #[cfg(test)]
            next_ticket: AtomicU64::new(1),
            #[cfg(test)]
            live_generations,
        }
    }

    pub(crate) fn generation(&self) -> Arc<FirstPartyGeneration> {
        self.current.load_full()
    }

    pub(crate) fn activation_coordinator(
        &self,
        version: u64,
    ) -> crate::dispatch::skill_library::dispatch::ActivationCoordinator<FirstPartyGeneration> {
        let publisher = Arc::clone(&self.local);
        let admission = Arc::clone(&self.local);
        crate::dispatch::skill_library::dispatch::ActivationCoordinator::from_cell(
            Arc::clone(&self.current),
            version,
        )
        .with_shared_publication(
            Arc::clone(&self.local.activation),
            Arc::new(move |candidate| publisher.publish(candidate)),
            // A candidate prepared before a rescan was admitted against the old
            // directory skills; its combined limits and collisions no longer
            // hold, so it must be re-prepared rather than merged after commit.
            Arc::new(move |candidate: &FirstPartyGeneration| {
                candidate.local_epoch == admission.layer.load().epoch
            }),
        )
    }

    /// The exact generation publication would install for `candidate`: its
    /// Artifacts over the current directory scan. When `enforce` is set (a
    /// library mutation, not startup or repair), the result must also fit the
    /// generation limits, because restoring a directory skill an Artifact was
    /// shadowing can grow it past what the projection admitted.
    pub(crate) fn finalize_candidate(
        &self,
        candidate: Arc<FirstPartyGeneration>,
        enforce: bool,
    ) -> Result<Arc<FirstPartyGeneration>, ArtifactError> {
        let layer = self.local.layer.load();
        let finalized = rebase_onto_layer(&layer, candidate);
        if enforce {
            let (skills, bytes, max_skill_bytes, resources) =
                finalized.providers.admission_totals();
            if let Some(violation) = self.limits.first_violation(AdmissionTotals {
                skills,
                bytes,
                max_skill_bytes,
                resources,
            }) {
                return Err(ArtifactError::LimitExceeded {
                    what: violation.kind,
                    limit: violation.limit as u64,
                });
            }
        }
        Ok(finalized)
    }

    /// Rescan the operator skills directory and git source checkouts and
    /// publish what changed.
    ///
    /// Blocking: reads the directories. Call it off the async runtime. The
    /// scan runs outside the publication lock; only the cheap merge and swap
    /// hold it. Rescans run one at a time.
    ///
    /// Git sources are admitted in order after the operator directory and the
    /// active Artifacts. One that breaks a limit is refused whole and listed in
    /// the generation's rejections; the rest is published.
    pub(crate) fn rescan_local_skills(&self) -> LocalRescanOutcome {
        let _serial = self.serialize_rescans();
        self.rescan_serialized(None)
    }

    /// Scan `roots` in place of the current git source checkouts and publish
    /// the result only if `source` itself is admitted. Otherwise the previous
    /// checkouts stay installed and nothing is published, so a new commit that
    /// does not fit never takes the skills of the old one away.
    pub(crate) fn publish_source_update(
        &self,
        roots: Vec<SkillRoot>,
        source: &str,
    ) -> LocalRescanOutcome {
        let _serial = self.serialize_rescans();
        let previous = self.source_roots.swap(Arc::new(roots));
        let outcome = self.rescan_serialized(Some(source));
        if matches!(outcome, LocalRescanOutcome::Rejected(_)) {
            self.source_roots.store(previous);
        }
        outcome
    }

    fn serialize_rescans(&self) -> std::sync::MutexGuard<'_, ()> {
        self.rescan
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Why the latest scan published nothing, when it was refused for a reason
    /// other than a git source: the live skills may then lag every directory.
    pub(crate) fn stalled(&self) -> Option<RefreshRejection> {
        self.stalled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_stalled(&self, rejection: Option<RefreshRejection>) {
        *self
            .stalled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = rejection;
    }

    fn rescan_serialized(&self, required: Option<&str>) -> LocalRescanOutcome {
        // Sources that fit the scan but not beside the active Artifacts. Each
        // round adds at least one, so the loop ends. Scanning again lets a
        // later source provide a name the refused one had taken.
        let mut refused = BTreeMap::<String, LocalLoadLimit>::new();
        loop {
            let mut roots = self.roots();
            roots.retain(|root| {
                root.source
                    .as_ref()
                    .is_none_or(|source| !refused.contains_key(source))
            });
            let mut loaded = match scan_local_skills(&roots, self.limits) {
                Ok(loaded) => loaded,
                Err((rejection, _)) => {
                    self.set_stalled(Some(rejection.clone()));
                    return LocalRescanOutcome::Rejected(rejection);
                }
            };
            for (source, limit) in &refused {
                loaded.refuse_source(source, limit.clone());
            }
            if let Some(limit) = required.and_then(|source| loaded.refused.get(source)) {
                return LocalRescanOutcome::Rejected(limit.into());
            }
            match self.local.republish(loaded, &roots, self.limits) {
                Republished::Done(outcome) => {
                    self.set_stalled(match &outcome {
                        LocalRescanOutcome::Rejected(rejection) => Some(rejection.clone()),
                        _ => None,
                    });
                    return outcome;
                }
                Republished::Refuse(sources) => refused.extend(sources),
            }
        }
    }

    // Directory-only refresh is intentionally test-only. Production publication
    // is owned exclusively by the Skill Library activation composer so a local
    // directory scan can never replace a generation containing active Artifact
    // skills. Re-enable through that composer, not by writing this cell directly.
    #[cfg(test)]
    pub(crate) fn refresh(
        &self,
        expected: Option<u64>,
    ) -> Result<RefreshDiagnostics, RefreshRejection> {
        self.refresh_with_ticket(self.begin_refresh(), expected)
    }

    #[cfg(test)]
    pub(crate) fn begin_refresh(&self) -> RefreshTicket {
        RefreshTicket {
            generation: self.generation().id,
            epoch: self.completed_build_epoch.load(Ordering::Acquire),
            request: self.next_ticket.fetch_add(1, Ordering::Relaxed),
        }
    }

    #[cfg(test)]
    pub(crate) fn refresh_with_ticket(
        &self,
        ticket: RefreshTicket,
        expected: Option<u64>,
    ) -> Result<RefreshDiagnostics, RefreshRejection> {
        let mut state = self
            .refresh
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = ticket.key(expected);
        if let Some(cached) = state.cached.get(&key) {
            return match cached.clone() {
                Ok(mut diagnostics) => {
                    diagnostics.changed = false;
                    diagnostics.coalesced = true;
                    Ok(diagnostics)
                }
                rejection => rejection,
            };
        }
        let old = self.generation();
        if let Some(expected) = expected
            && expected != old.id
        {
            let result = Err(RefreshRejection::Stale {
                expected,
                actual: old.id,
            });
            state.cache(key, result.clone());
            return result;
        }
        if ticket.generation != old.id
            || ticket.epoch != self.completed_build_epoch.load(Ordering::Acquire)
        {
            let result = Ok(self.diagnostics(&old, false, true, Vec::new(), Duration::ZERO));
            state.cache(key, result.clone());
            return result;
        }
        let started = Instant::now();
        self.counters.builds.fetch_add(1, Ordering::Relaxed);
        let attempt = Self::build(&self.roots(), self.limits, old.id + 1);
        let (candidate, load_counters) = match attempt {
            Ok(success) => success,
            Err((rejection, load_counters)) => {
                self.record_load(load_counters);
                self.completed_build_epoch.fetch_add(1, Ordering::Release);
                let result = Err(rejection);
                state.cache(key, result.clone());
                return result;
            }
        };
        self.record_load(load_counters);
        self.completed_build_epoch.fetch_add(1, Ordering::Release);
        let changed = candidate.digest != old.digest;
        let rejected_skills = candidate.rejected.clone();
        let swap_started = Instant::now();
        let published = if changed {
            self.current.store(Arc::clone(&candidate));
            let mut live_generations = self
                .live_generations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            live_generations.retain(|generation| generation.strong_count() > 0);
            live_generations.push(Arc::downgrade(&candidate));
            candidate
        } else {
            old
        };
        self.counters
            .swap_nanos
            .fetch_add(swap_started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        let result = Ok(self.diagnostics(
            &published,
            changed,
            false,
            rejected_skills,
            started.elapsed(),
        ));
        state.cache(key, result.clone());
        result
    }

    #[cfg(test)]
    fn diagnostics(
        &self,
        generation: &FirstPartyGeneration,
        changed: bool,
        coalesced: bool,
        rejected_skills: Vec<LocalSkillRejection>,
        build_elapsed: Duration,
    ) -> RefreshDiagnostics {
        RefreshDiagnostics {
            generation: generation.id,
            changed,
            digest: generation.digest.clone(),
            rejected_skills,
            collision_rejections: generation.providers.collision_rejections().to_vec(),
            skill_count: generation.providers.discover().len(),
            resource_count: generation.resources,
            bytes: generation.bytes,
            build_elapsed,
            coalesced,
            counters: self.counters(),
        }
    }

    #[cfg(test)]
    pub(crate) fn counters(&self) -> GenerationCounters {
        GenerationCounters {
            builds: self.counters.builds.load(Ordering::Relaxed),
            scans: self.counters.scans.load(Ordering::Relaxed),
            files_scanned: self.counters.files_scanned.load(Ordering::Relaxed),
            files_read: self.counters.files_read.load(Ordering::Relaxed),
            bytes_read: self.counters.bytes_read.load(Ordering::Relaxed),
            scan_nanos: self.counters.scan_nanos.load(Ordering::Relaxed),
            read_nanos: self.counters.read_nanos.load(Ordering::Relaxed),
            hash_nanos: self.counters.hash_nanos.load(Ordering::Relaxed),
            validate_nanos: self.counters.validate_nanos.load(Ordering::Relaxed),
            index_nanos: self.counters.index_nanos.load(Ordering::Relaxed),
            swap_nanos: self.counters.swap_nanos.load(Ordering::Relaxed),
        }
    }

    /// Raw length of the weak-generation vec, without the reaping pass that
    /// `generation_observability` performs. A test asserting the vec stays
    /// bounded must not read it through an accessor that does the reaping.
    #[cfg(test)]
    pub(crate) fn tracked_generation_slots(&self) -> usize {
        self.live_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Test-only for now: no production surface reports generation liveness yet.
    /// Un-gate this the moment one does.
    #[cfg(test)]
    pub(crate) fn generation_observability(&self) -> GenerationObservability {
        let current = self.generation();
        let mut tracked = self
            .live_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tracked.retain(|generation| generation.strong_count() > 0);
        let pinned_generations = tracked
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|generation| !Arc::ptr_eq(generation, &current))
            .count();
        GenerationObservability {
            current: current.id,
            live_generations: tracked.len(),
            pinned_generations,
        }
    }

    #[cfg(test)]
    fn record_load(&self, counters: LocalLoadCounters) {
        self.counters
            .scans
            .fetch_add(counters.directories_scanned as u64, Ordering::Relaxed);
        self.counters
            .files_scanned
            .fetch_add(counters.files_scanned as u64, Ordering::Relaxed);
        self.counters
            .files_read
            .fetch_add(counters.files_read as u64, Ordering::Relaxed);
        self.counters
            .bytes_read
            .fetch_add(counters.bytes_read as u64, Ordering::Relaxed);
        self.counters
            .scan_nanos
            .fetch_add(counters.scan_nanos, Ordering::Relaxed);
        self.counters
            .read_nanos
            .fetch_add(counters.read_nanos, Ordering::Relaxed);
        self.counters
            .hash_nanos
            .fetch_add(counters.hash_nanos, Ordering::Relaxed);
        self.counters
            .validate_nanos
            .fetch_add(counters.validate_nanos, Ordering::Relaxed);
        self.counters
            .index_nanos
            .fetch_add(counters.index_nanos, Ordering::Relaxed);
    }

    /// Every scanned skill root: the operator directory, then git sources.
    fn roots(&self) -> Vec<SkillRoot> {
        let mut roots = vec![SkillRoot::operator(self.root.clone())];
        roots.extend(self.source_roots.load().iter().cloned());
        roots
    }

    /// Replace the git skill source checkouts scanned after the operator
    /// directory. Takes effect on the next rescan; returns whether the set
    /// changed. Blocking: waits for a running rescan, which may put back the
    /// roots it started from.
    pub(crate) fn set_source_roots(&self, roots: Vec<SkillRoot>) -> bool {
        let _serial = self.serialize_rescans();
        if **self.source_roots.load() == roots {
            return false;
        }
        self.source_roots.store(Arc::new(roots));
        true
    }

    fn build(
        roots: &[SkillRoot],
        caps: GenerationLimits,
        id: u64,
    ) -> Result<(Arc<FirstPartyGeneration>, LocalLoadCounters), (RefreshRejection, LocalLoadCounters)>
    {
        let loaded = scan_local_skills(roots, caps)?;
        let mut load_counters = loaded.counters;
        let index_started = Instant::now();
        let providers = FirstPartySkillProviders::from_local_skills(loaded.skills.into_values());
        load_counters.index_nanos = load_counters
            .index_nanos
            .saturating_add(index_started.elapsed().as_nanos() as u64);
        let (skills, bytes, max_skill_bytes, resources) = providers.admission_totals();
        if let Some(violation) = caps.first_violation(AdmissionTotals {
            skills,
            bytes,
            max_skill_bytes,
            resources,
        }) {
            return Err((
                RefreshRejection::Limit {
                    kind: violation.kind,
                    limit: violation.limit,
                    actual: violation.actual,
                },
                load_counters,
            ));
        }
        let hash_started = Instant::now();
        let digest =
            listing_digest(&providers).ok_or((RefreshRejection::Verification, load_counters))?;
        load_counters.hash_nanos = load_counters
            .hash_nanos
            .saturating_add(hash_started.elapsed().as_nanos() as u64);
        Ok((
            Arc::new(FirstPartyGeneration {
                id,
                digest: digest.clone(),
                active_digest: digest.clone(),
                providers,
                rejected: loaded.rejections,
                local_epoch: 0,
                artifact_rejected: Vec::new(),
                bytes,
                resources,
                degraded: None,
            }),
            load_counters,
        ))
    }
}

/// Read the operator skills directory under the generation caps, counting the
/// bundled skills against them.
fn scan_local_skills(
    roots: &[SkillRoot],
    caps: GenerationLimits,
) -> Result<super::local::LocalSkillLoad, (RefreshRejection, LocalLoadCounters)> {
    let bundled = FirstPartySkillProviders::from_local_skills([]);
    let (bundled_skills, bundled_bytes, _, bundled_resources) = bundled.admission_totals();
    load_skill_roots_bounded(
        roots,
        Some(LocalLoadLimits {
            active_skills: caps.active_skills,
            aggregate_bytes: caps.aggregate_bytes,
            per_skill_bytes: caps.per_skill_bytes,
            total_resources: caps.total_resources,
            live_candidate_bytes: caps.live_candidate_bytes,
            bundled_skills,
            bundled_bytes,
            bundled_resources,
        }),
    )
    .map_err(|limit| (RefreshRejection::from(&limit), limit.counters))
}

/// Digest of the exact entries a generation publishes.
fn listing_digest(providers: &FirstPartySkillProviders) -> Option<String> {
    let encoded = serde_json::to_vec(
        &providers
            .discover()
            .iter()
            .map(|entry| &entry.validated().entry)
            .collect::<Vec<_>>(),
    )
    .ok()?;
    Some(ResourceDigest::of_bytes(&encoded).to_wire())
}

/// One admitted scan of the operator skills directory, merged with the
/// bundled skills but without any Artifact skills.
#[derive(Debug)]
struct LocalSkillLayer {
    epoch: u64,
    digest: String,
    providers: FirstPartySkillProviders,
    rejected: Vec<LocalSkillRejection>,
}

/// What a rescan of the operator skills directory did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalRescanOutcome {
    /// The directory serves the same skills as before; nothing was published.
    Unchanged,
    /// A new generation with the rescanned skills is live.
    Published { skills: usize, rejected: usize },
    /// The scan broke a limit; the previous skills stay live.
    Rejected(RefreshRejection),
}

/// What became of one scan handed to [`LocalSkillPublication::republish`].
enum Republished {
    Done(LocalRescanOutcome),
    /// Nothing was published: these git sources do not fit beside the active
    /// Artifacts and must be left out of the scan.
    Refuse(BTreeMap<String, LocalLoadLimit>),
}

/// The single place a first-party generation becomes visible to readers.
///
/// Artifact activations and directory rescans both publish through here, under
/// one lock, so neither can overwrite the other's newer state.
struct LocalSkillPublication {
    /// The Artifact activation transaction lock. A rescan holds it so it never
    /// lands between an activation's admission check and its publication.
    activation: Arc<Mutex<()>>,
    publish: Mutex<()>,
    layer: ArcSwap<LocalSkillLayer>,
    cell: Arc<ArcSwap<FirstPartyGeneration>>,
}

impl LocalSkillPublication {
    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.publish
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Publish an Artifact-library candidate, rebased onto the current scan.
    fn publish(&self, candidate: Arc<FirstPartyGeneration>) {
        let _publish = self.lock();
        let layer = self.layer.load();
        self.cell.store(rebase_onto_layer(&layer, candidate));
    }

    fn republish(
        &self,
        loaded: super::local::LocalSkillLoad,
        roots: &[SkillRoot],
        caps: GenerationLimits,
    ) -> Republished {
        let _activation = self
            .activation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _publish = self.lock();
        let current = self.cell.load_full();
        let previous = self.layer.load_full();
        // The layer keeps every directory skill, including any shadowed by an
        // active Artifact of the same name: shadowing is decided at publication
        // against the generation's Artifact set, so a directory skill comes back
        // when that Artifact is deactivated.
        let rejected = loaded.rejections;
        let providers =
            FirstPartySkillProviders::from_local_skills(loaded.skills.values().cloned());
        let Some(digest) = listing_digest(&providers) else {
            return Republished::Done(LocalRescanOutcome::Rejected(RefreshRejection::Verification));
        };
        if digest == previous.digest && rejected == previous.rejected {
            return Republished::Done(LocalRescanOutcome::Unchanged);
        }
        let layer = LocalSkillLayer {
            epoch: previous.epoch + 1,
            digest,
            providers,
            rejected,
        };
        let candidate = rebase_onto_layer(&layer, Arc::clone(&current));
        if let Some(violation) = violation_of(&candidate.providers, caps) {
            let refused =
                sources_over_limit(&loaded.skills, &loaded.skill_sources, roots, |skills| {
                    violation_of(&beside_artifacts(&current.providers, skills), caps)
                });
            if refused.is_empty() {
                // The operator directory itself does not fit.
                return Republished::Done(LocalRescanOutcome::Rejected(RefreshRejection::Limit {
                    kind: violation.kind,
                    limit: violation.limit,
                    actual: violation.actual,
                }));
            }
            return Republished::Refuse(refused);
        }
        let outcome = LocalRescanOutcome::Published {
            skills: layer.providers.discover().len(),
            rejected: candidate.rejected.len(),
        };
        for rejection in &layer.rejected {
            if let Some(source) = &rejection.source
                && loaded.refused.contains_key(source)
                && !previous.rejected.contains(rejection)
            {
                tracing::warn!(
                    source = %source,
                    reason = %rejection.reason,
                    "refused a git skill source"
                );
            }
        }
        self.layer.store(Arc::new(layer));
        self.cell.store(candidate);
        Republished::Done(outcome)
    }
}

fn violation_of(
    providers: &FirstPartySkillProviders,
    caps: GenerationLimits,
) -> Option<AdmissionViolation> {
    let (skills, bytes, max_skill_bytes, resources) = providers.admission_totals();
    caps.first_violation(AdmissionTotals {
        skills,
        bytes,
        max_skill_bytes,
        resources,
    })
}

/// What would be published for `skills` beside the Artifacts in `active`. A
/// skill with an Artifact's name is left out, as it is when published.
fn beside_artifacts(
    active: &FirstPartySkillProviders,
    skills: Vec<LocalSkill>,
) -> FirstPartySkillProviders {
    let artifacts = active.artifact_skills();
    let manifests = artifacts
        .iter()
        .map(|(skill, _)| skill.entry.uri.clone())
        .collect::<std::collections::BTreeSet<_>>();
    FirstPartySkillProviders::from_local_skills(
        skills
            .into_iter()
            .filter(|skill| !manifests.contains(&skill.entry.uri)),
    )
    .with_artifact_skills(artifacts)
}

/// Admit git sources one by one, in root order, on top of the operator's own
/// skills and return those that break a limit. Empty when the operator's own
/// skills already do.
fn sources_over_limit(
    skills: &BTreeMap<String, LocalSkill>,
    skill_sources: &BTreeMap<String, String>,
    roots: &[SkillRoot],
    violation: impl Fn(Vec<LocalSkill>) -> Option<AdmissionViolation>,
) -> BTreeMap<String, LocalLoadLimit> {
    let from = |source: Option<&String>| {
        skills
            .iter()
            .filter(|(name, _)| skill_sources.get(*name) == source)
            .map(|(_, skill)| skill.clone())
            .collect::<Vec<_>>()
    };
    let mut refused = BTreeMap::new();
    let mut admitted = from(None);
    if violation(admitted.clone()).is_some() {
        return refused;
    }
    for source in roots.iter().filter_map(|root| root.source.as_ref()) {
        let mut next = admitted.clone();
        next.extend(from(Some(source)));
        match violation(next.clone()) {
            None => admitted = next,
            Some(violation) => {
                refused.insert(
                    source.clone(),
                    LocalLoadLimit {
                        kind: violation.kind,
                        limit: violation.limit,
                        actual: violation.actual,
                        counters: LocalLoadCounters::default(),
                    },
                );
            }
        }
    }
    refused
}

/// Rebuild a generation's directory skills from the layer, keeping its
/// Artifact skills, access policy, and identity. A directory skill with the
/// same manifest URI as one of its Artifacts is left out while that Artifact
/// is active.
fn rebase_onto_layer(
    layer: &LocalSkillLayer,
    generation: Arc<FirstPartyGeneration>,
) -> Arc<FirstPartyGeneration> {
    // Always rebuilt, even for a candidate from the current scan: which
    // directory skills an Artifact shadows depends on the candidate's Artifact
    // set, and a deactivation must let a shadowed directory skill back in.
    let mut rejected = layer.rejected.clone();
    let providers = if generation.providers.has_artifact_skills() {
        let artifacts = generation.providers.artifact_skills();
        // The candidate's Artifact set was admitted (and may already be
        // committed) against an older scan, so a directory skill that has since
        // taken one of its names must yield: an Artifact is never displaced by
        // a directory entry, and merging both under one URI would serve one
        // skill's bytes under the other's digest.
        let artifact_manifests = artifacts
            .iter()
            .map(|(skill, _)| skill.entry.uri.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let shadowed_entries = layer
            .providers
            .discover()
            .iter()
            .filter(|entry| {
                *entry.descriptor().id.provider().kind() == SkillProviderKind::OperatorLocal
                    && artifact_manifests.contains(entry.descriptor().id.source_id())
            })
            .collect::<Vec<_>>();
        let shadowed = shadowed_entries
            .iter()
            .map(|entry| entry.descriptor().id.source_id().to_owned())
            .collect::<std::collections::BTreeSet<_>>();
        let base = if shadowed.is_empty() {
            std::borrow::Cow::Borrowed(&layer.providers)
        } else {
            for entry in &shadowed_entries {
                // Same key as a rescan's rejection: the skill name.
                let name = super::providers::skill_name(&entry.validated().entry);
                tracing::warn!(
                    skill = %name,
                    "a skills directory entry has the same name as an active Artifact skill — keeping the Artifact"
                );
                let rejection = LocalSkillRejection {
                    skill: name,
                    reason: "active_skill_collision".into(),
                    source: None,
                };
                if !rejected.contains(&rejection) {
                    rejected.push(rejection);
                }
            }
            std::borrow::Cow::Owned(layer.providers.without_operator_skills(&shadowed))
        };
        base.with_artifact_skills(artifacts)
    } else {
        layer.providers.clone()
    };
    for rejection in &generation.artifact_rejected {
        if !rejected.contains(rejection) {
            rejected.push(rejection.clone());
        }
    }
    let (_, bytes, _, resources) = providers.admission_totals();
    let digest = listing_digest(&providers).unwrap_or_else(|| layer.digest.clone());
    Arc::new(FirstPartyGeneration {
        id: generation.id,
        digest,
        active_digest: generation.active_digest.clone(),
        providers,
        rejected,
        local_epoch: layer.epoch,
        artifact_rejected: generation.artifact_rejected.clone(),
        bytes,
        resources,
        degraded: None,
    })
}

const ARTIFACT_MATERIALIZATION_CACHE_MAX: usize = 1024;
type ArtifactRevisionKey = (String, String);

#[derive(Default)]
pub(crate) struct ArtifactSkillMaterializationCache {
    state: Mutex<ArtifactSkillMaterializationState>,
}

#[derive(Default)]
struct ArtifactSkillMaterializationState {
    retained_bytes: usize,
    entries: BTreeMap<ArtifactRevisionKey, Arc<LocalSkill>>,
    recency: VecDeque<ArtifactRevisionKey>,
}

impl ArtifactSkillMaterializationCache {
    fn get(&self, key: &ArtifactRevisionKey) -> Option<Arc<LocalSkill>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let skill = Arc::clone(state.entries.get(key)?);
        state.recency.retain(|candidate| candidate != key);
        state.recency.push_back(key.clone());
        Some(skill)
    }

    fn insert(&self, key: ArtifactRevisionKey, skill: Arc<LocalSkill>) -> Arc<LocalSkill> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = state.entries.get(&key).cloned() {
            state.recency.retain(|candidate| candidate != &key);
            state.recency.push_back(key);
            return existing;
        }
        state.recency.push_back(key.clone());
        state.retained_bytes += skill.byte_len();
        state.entries.insert(key, Arc::clone(&skill));
        while state.entries.len() > ARTIFACT_MATERIALIZATION_CACHE_MAX
            || state.retained_bytes > GenerationLimits::default().aggregate_bytes
        {
            let Some(oldest) = state.recency.pop_front() else {
                break;
            };
            if let Some(evicted) = state.entries.remove(&oldest) {
                state.retained_bytes -= evicted.byte_len();
            }
        }
        skill
    }

    fn materialize(
        &self,
        store: &ArtifactStore,
        artifact_id: &str,
        name: &str,
        revision_id: &str,
    ) -> Result<Arc<LocalSkill>, ArtifactError> {
        let key = (artifact_id.to_owned(), revision_id.to_owned());
        if let Some(skill) = self.get(&key) {
            return Ok(skill);
        }
        let materialized = store.materialize_skill_revision(artifact_id, revision_id, name)?;
        let text_files = materialized
            .resources
            .into_iter()
            .map(|(uri, bytes)| {
                String::from_utf8(bytes)
                    .map(|text| (uri, text))
                    .map_err(|_| ArtifactError::SkillVerification)
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(self.insert(
            key,
            Arc::new(LocalSkill {
                entry: materialized.skill.entry,
                files: Arc::new(text_files),
            }),
        ))
    }
}

/// Build one exact immutable first-party generation from committed Artifact revisions.
#[cfg(test)]
pub(crate) fn project_artifact_generation(
    store: &ArtifactStore,
    snapshot: &LibrarySnapshot,
    mutation: Option<&LibraryMutation>,
    base: &FirstPartyGeneration,
) -> Result<Arc<FirstPartyGeneration>, ArtifactError> {
    project_artifact_generation_cached(
        store,
        snapshot,
        mutation,
        base,
        &ArtifactSkillMaterializationCache::default(),
    )
}

pub(crate) fn project_artifact_generation_cached(
    store: &ArtifactStore,
    snapshot: &LibrarySnapshot,
    mutation: Option<&LibraryMutation>,
    base: &FirstPartyGeneration,
    materializations: &ArtifactSkillMaterializationCache,
) -> Result<Arc<FirstPartyGeneration>, ArtifactError> {
    let mut active = snapshot
        .records
        .values()
        .filter_map(|record| {
            record.active_revision_id.as_ref().map(|revision| {
                (
                    record.artifact_id.clone(),
                    (record.name.clone(), revision.clone()),
                )
            })
        })
        .collect::<BTreeMap<_, _>>();
    if let Some(mutation) = mutation {
        match mutation {
            LibraryMutation::Activate {
                artifact_id,
                revision_id,
                ..
            }
            | LibraryMutation::Rollback {
                artifact_id,
                revision_id,
                ..
            } => {
                let record = snapshot
                    .records
                    .get(artifact_id)
                    .ok_or(ArtifactError::NotFound("library_record"))?;
                snapshot.check_activation_capacity(record)?;
                active.insert(
                    artifact_id.clone(),
                    (record.name.clone(), revision_id.clone()),
                );
            }
            LibraryMutation::Deactivate { artifact_id, .. }
            | LibraryMutation::Archive { artifact_id, .. } => {
                active.remove(artifact_id);
            }
            LibraryMutation::Create { .. }
            | LibraryMutation::Save { .. }
            | LibraryMutation::SetVisibility { .. }
            | LibraryMutation::Refresh { .. } => {}
        }
    }

    // During startup reconstruct the serving subset from the durable active
    // records. Mutations still require a complete, admissible candidate.
    let mut rejected = base.rejected.clone();
    let mut artifact_rejected = base.artifact_rejected.clone();
    let mut reject = |skill: &str, reason: &str| {
        tracing::warn!(skill, reason, "excluding active artifact during startup");
        let rejection = LocalSkillRejection {
            skill: skill.into(),
            reason: reason.into(),
            source: None,
        };
        if !rejected.contains(&rejection) {
            rejected.push(rejection.clone());
        }
        if !artifact_rejected.contains(&rejection) {
            artifact_rejected.push(rejection);
        }
    };
    let mut startup = mutation.is_none().then(|| {
        let legacy = base.providers.with_artifact_skills([]);
        let (skills, bytes, max_skill_bytes, resources) = legacy.admission_totals();
        let mut names = BTreeMap::new();
        for (name, _) in active.values() {
            *names.entry(name.as_str()).or_insert(0usize) += 1;
        }
        (
            legacy,
            names,
            AdmissionTotals {
                skills,
                bytes,
                max_skill_bytes,
                resources,
            },
        )
    });
    let mut accepted_per_tenant = BTreeMap::<&str, usize>::new();
    let mut local = Vec::with_capacity(active.len());
    for (artifact_id, (name, revision_id)) in &active {
        let record = snapshot
            .records
            .get(artifact_id)
            .ok_or(ArtifactError::NotFound("library_record"))?;
        let visibility = match mutation {
            Some(LibraryMutation::SetVisibility {
                artifact_id: changed,
                visibility,
                ..
            }) if changed == artifact_id => *visibility,
            _ => record.visibility,
        };
        let manifest = first_party_skill_uri(name, SKILL_MD_FILE);
        if let Some((legacy, names, _)) = &startup
            && (names[name.as_str()] > 1
                || legacy
                    .find(&manifest)
                    .is_some_and(|owner| owner.descriptor().id.source_id() == manifest))
        {
            reject(name, "active_skill_collision");
            continue;
        }
        if startup.is_some()
            && accepted_per_tenant
                .get(record.ownership.tenant_id.as_str())
                .copied()
                .unwrap_or_default()
                >= labby_runtime::artifacts::library::MAX_ACTIVE_SKILLS_PER_TENANT
        {
            reject(name, "tenant_active_skills");
            continue;
        }
        let materialized = match materializations.materialize(store, artifact_id, name, revision_id)
        {
            Ok(skill) => skill,
            Err(_) if startup.is_some() => {
                reject(name, "artifact_materialization_failed");
                continue;
            }
            Err(error) => return Err(error),
        };
        if let Some((_, _, totals)) = &mut startup {
            let bytes = materialized.files.values().map(String::len).sum::<usize>();
            let candidate = AdmissionTotals {
                skills: totals.skills + 1,
                bytes: totals.bytes + bytes,
                max_skill_bytes: totals.max_skill_bytes.max(bytes),
                resources: totals.resources + materialized.files.len(),
            };
            if let Some(violation) = GenerationLimits::default().first_violation(candidate) {
                reject(name, violation.kind);
                continue;
            }
            *totals = candidate;
            *accepted_per_tenant
                .entry(record.ownership.tenant_id.as_str())
                .or_default() += 1;
        }
        local.push((
            (*materialized).clone(),
            ArtifactSkillAccess {
                ownership: record.ownership.clone(),
                visibility,
            },
        ));
    }
    let baseline_collisions = base.providers.collision_rejections().len();
    let providers = base.providers.with_artifact_skills(local);
    if providers.collision_rejections().len() > baseline_collisions {
        return Err(ArtifactError::Conflict("active_skill_collision"));
    }
    let (skills, bytes, max_skill_bytes, resources) = providers.admission_totals();
    if let Some(violation) = GenerationLimits::default().first_violation(AdmissionTotals {
        skills,
        bytes,
        max_skill_bytes,
        resources,
    }) {
        return Err(ArtifactError::LimitExceeded {
            what: violation.kind,
            limit: violation.limit as u64,
        });
    }
    let active_digest = labby_runtime::artifacts::canonical_json::digest(&active)?;
    let encoded = serde_json::to_vec(
        &providers
            .discover()
            .iter()
            .map(|entry| &entry.validated().entry)
            .collect::<Vec<_>>(),
    )
    .map_err(|_| ArtifactError::SkillVerification)?;
    let digest = ResourceDigest::of_bytes(&encoded).to_wire();
    Ok(Arc::new(FirstPartyGeneration {
        id: (snapshot.version + u64::from(mutation.is_some())).max(1),
        digest: digest.clone(),
        active_digest,
        providers,
        rejected,
        local_epoch: base.local_epoch,
        artifact_rejected,
        bytes,
        resources,
        degraded: None,
    }))
}

static FIRST_PARTY_GENERATION_MANAGER: OnceLock<FirstPartyGenerationManager> = OnceLock::new();

fn initialize_generation_manager(
    manager: &OnceLock<FirstPartyGenerationManager>,
    root: PathBuf,
    limits: GenerationLimits,
    seed: GenerationSeed,
) -> Result<ProcessGenerationInitialization, ProcessGenerationConflict> {
    if let Some(initialized) = manager.get() {
        return compare_initialized_seed(initialized, seed);
    }
    let candidate = FirstPartyGenerationManager::new_seeded(root, limits, seed.clone());
    match manager.set(candidate) {
        Ok(()) => Ok(ProcessGenerationInitialization::Initialized),
        Err(_) => compare_initialized_seed(
            manager
                .get()
                .expect("another initializer published before set returned"),
            seed,
        ),
    }
}

fn compare_initialized_seed(
    manager: &FirstPartyGenerationManager,
    requested: GenerationSeed,
) -> Result<ProcessGenerationInitialization, ProcessGenerationConflict> {
    if manager.initial_seed == requested {
        Ok(ProcessGenerationInitialization::AlreadyInitialized)
    } else {
        Err(ProcessGenerationConflict {
            requested,
            initialized: manager.initial_seed.clone(),
        })
    }
}

/// Publishes the persisted library identity into the process-global manager.
///
/// This must run before a request first accesses [`first_party_generation_manager`].
/// Repeating the same seed is safe; attempting to replace an initialized identity
/// is rejected so request readers cannot silently change generation lineage.
pub(crate) fn initialize_first_party_generation_manager(
    seed: GenerationSeed,
) -> Result<ProcessGenerationInitialization, ProcessGenerationConflict> {
    initialize_generation_manager(
        &FIRST_PARTY_GENERATION_MANAGER,
        labby_runtime::lab_home().join("skills"),
        GenerationLimits::default(),
        seed,
    )
}

pub(crate) fn first_party_generation_manager() -> &'static FirstPartyGenerationManager {
    FIRST_PARTY_GENERATION_MANAGER.get_or_init(FirstPartyGenerationManager::load)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Barrier;
    use std::thread;

    fn write_skill(root: &Path, name: &str, suffix: &str) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: test {suffix}\n---\n\n{suffix}\n"),
        )
        .unwrap();
    }

    fn write_skill_with_max_resources(root: &Path, name: &str) {
        write_skill(root, name, "scale");
        let dir = root.join(name);
        for index in 1..limits::MAX_RESOURCES_PER_SKILL {
            fs::write(dir.join(format!("resource-{index:02}.txt")), b"scale").unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    fn resident_set_bytes() -> Option<u64> {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
        let kibibytes = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
        Some(kibibytes.saturating_mul(1024))
    }

    #[test]
    fn seeded_manager_initialization_is_idempotent_and_rejects_conflicts() {
        let temp = tempfile::tempdir().unwrap();
        let manager = OnceLock::new();
        let seed = GenerationSeed {
            version: 42,
            active_digest: "blake3:stable".to_string(),
        };
        assert_eq!(
            initialize_generation_manager(
                &manager,
                temp.path().to_path_buf(),
                GenerationLimits::default(),
                seed.clone(),
            ),
            Ok(ProcessGenerationInitialization::Initialized)
        );
        assert_eq!(
            initialize_generation_manager(
                &manager,
                temp.path().to_path_buf(),
                GenerationLimits::default(),
                seed.clone(),
            ),
            Ok(ProcessGenerationInitialization::AlreadyInitialized)
        );
        let requested = GenerationSeed {
            version: 43,
            active_digest: "blake3:different".to_string(),
        };
        assert_eq!(
            initialize_generation_manager(
                &manager,
                temp.path().to_path_buf(),
                GenerationLimits::default(),
                requested.clone(),
            ),
            Err(ProcessGenerationConflict {
                requested,
                initialized: seed,
            })
        );
        let generation = manager.get().unwrap().generation();
        assert_eq!(generation.id, 42);
        assert_eq!(generation.active_digest, "blake3:stable");
    }

    #[test]
    fn refreshing_without_a_live_reader_does_not_grow_the_generation_vec() {
        // `live_generations` is a `Vec<Weak<_>>` appended to on every changed
        // refresh. Without the `retain`, a long-running server that reloads
        // skills repeatedly accumulates one dead `Weak` per reload forever.
        let temp = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        for revision in 0..8 {
            write_skill(temp.path(), "churn", &format!("v{revision}"));
            let report = manager
                .refresh(Some(manager.generation().id))
                .expect("refresh succeeds");
            assert!(report.changed, "revision {revision} must change the digest");
        }

        // Read the raw vec: `generation_observability` reaps on the way out, so
        // it would report a healthy number whether or not the refresh path reaps.
        //
        // Steady state is 2, not 1: the reaping pass runs before the new
        // generation is pushed, and at that moment the outgoing generation is
        // still strongly held by the swap itself. The property that matters is
        // that the count does not track the number of refreshes — without the
        // reap this would be 9 after eight reloads, and unbounded after a day.
        let slots = manager.tracked_generation_slots();
        assert!(
            slots <= 2,
            "dead generations must be reaped on refresh rather than accumulated; \
             8 refreshes left {slots} tracked slots"
        );
    }

    #[test]
    fn refresh_adds_a_local_skill_without_restart_and_pins_old_readers() {
        let temp = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let pinned = manager.generation();
        assert!(
            pinned
                .providers
                .find("skill://labby/late/SKILL.md")
                .is_none()
        );
        write_skill(temp.path(), "late", "v1");
        let report = manager.refresh(Some(pinned.id)).unwrap();
        assert!(report.changed);
        assert_eq!(report.generation, pinned.id + 1);
        let observed = manager.generation_observability();
        assert_eq!(observed.live_generations, 2);
        assert_eq!(observed.pinned_generations, 1);
        assert!(
            manager
                .generation()
                .providers
                .find("skill://labby/late/SKILL.md")
                .is_some()
        );
        assert!(
            pinned
                .providers
                .find("skill://labby/late/SKILL.md")
                .is_none()
        );
    }

    #[test]
    fn persisted_seed_restores_version_and_active_digest() {
        let temp = tempfile::tempdir().unwrap();
        let seed = GenerationSeed {
            version: 41,
            active_digest: "sha256:persisted-active-set".to_string(),
        };
        let manager = FirstPartyGenerationManager::new_seeded(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
            seed.clone(),
        );
        let generation = manager.generation();
        assert_eq!(generation.id, seed.version);
        assert_eq!(generation.active_digest, seed.active_digest);
    }

    #[test]
    fn generation_admits_a_second_tenant_after_the_first_fills_its_allowance() {
        use labby_runtime::artifacts::library::MAX_ACTIVE_SKILLS_PER_TENANT;
        use labby_runtime::artifacts::{
            LibraryActorId, LibraryOwnership, LibraryTenantId, LibraryTimestamp,
            SkillLibraryRecord, SkillVisibility,
        };
        let temp = tempfile::tempdir().unwrap();
        let managed = temp.path().join("managed");
        let store = ArtifactStore::new(temp.path().join("artifacts")).unwrap();
        let cache = ArtifactSkillMaterializationCache::default();
        let manager = FirstPartyGenerationManager::new(
            temp.path().join("operator"),
            GenerationLimits::default(),
        );
        let base = manager.generation();
        let mut snapshot = LibrarySnapshot::default();
        let now = LibraryTimestamp::parse("2026-08-26T00:00:00Z").unwrap();
        for i in 0..=MAX_ACTIVE_SKILLS_PER_TENANT {
            let name = format!("skill-{i:03}");
            write_skill(&managed, &name, "active");
            let last = i == MAX_ACTIVE_SKILLS_PER_TENANT;
            let record = SkillLibraryRecord {
                artifact_id: name.clone(),
                name: name.clone(),
                ownership: LibraryOwnership::canonical(
                    LibraryTenantId::from_canonical_projection(if last { "b" } else { "a" })
                        .unwrap(),
                    LibraryActorId::from_canonical_projection("owner").unwrap(),
                ),
                visibility: SkillVisibility::Private,
                archived: false,
                active_revision_id: (!last).then(|| "revision".into()),
                latest_revision_id: "revision".into(),
                latest_revision_files: vec![],
                search_metadata: vec![],
                provenance_provider: None,
                materialized: true,
                created_at: now.clone(),
                updated_at: now.clone(),
            };
            snapshot.records.insert(name, record);
        }
        for (name, skill) in load_local_skills_bounded(&managed, None).unwrap().skills {
            cache.insert((name, "revision".into()), Arc::new(skill));
        }
        let last = format!("skill-{MAX_ACTIVE_SKILLS_PER_TENANT:03}");
        let mutation = LibraryMutation::Activate {
            artifact_id: last.clone(),
            revision_id: "revision".into(),
            updated_at: now,
        };
        let accepted =
            project_artifact_generation_cached(&store, &snapshot, Some(&mutation), &base, &cache)
                .unwrap();
        assert_eq!(
            accepted.providers.discover().len(),
            base.providers.discover().len() + MAX_ACTIVE_SKILLS_PER_TENANT + 1
        );
        assert!(
            accepted
                .providers
                .find(&first_party_skill_uri(&last, SKILL_MD_FILE))
                .is_some()
        );
    }

    #[test]
    fn artifact_startup_reconcile_preserves_the_loaded_operator_snapshot() {
        let local_root = tempfile::tempdir().unwrap();
        write_skill(local_root.path(), "legacy-survives", "operator");
        let manager = FirstPartyGenerationManager::new(
            local_root.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let base = manager.generation();
        let artifacts_root = tempfile::tempdir().unwrap();
        let store = ArtifactStore::new(artifacts_root.path().join("artifacts")).unwrap();
        let snapshot = store.library_snapshot().unwrap();

        let reconciled = project_artifact_generation(&store, &snapshot, None, &base).unwrap();
        let repeated = project_artifact_generation(&store, &snapshot, None, &reconciled).unwrap();

        assert!(
            reconciled
                .providers
                .find("skill://labby/legacy-survives/SKILL.md")
                .is_some()
        );
        assert!(
            reconciled
                .providers
                .artifact_access("skill://labby/legacy-survives/SKILL.md")
                .is_none()
        );
        assert_eq!(repeated.digest, reconciled.digest);
        assert!(
            repeated
                .providers
                .find("skill://labby/legacy-survives/SKILL.md")
                .is_some()
        );
    }

    #[test]
    fn invalid_and_noop_refreshes_preserve_the_last_good_generation() {
        let temp = tempfile::tempdir().unwrap();
        write_skill(temp.path(), "good", "v1");
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let initial = manager.generation();
        let noop = manager.refresh(Some(initial.id)).unwrap();
        assert!(!noop.changed);
        assert_eq!(noop.generation, initial.id);

        write_skill(temp.path(), "broken", "v1");
        fs::write(temp.path().join("broken/SKILL.md"), "not frontmatter").unwrap();
        let isolated = manager.refresh(Some(initial.id)).unwrap();
        assert!(!isolated.changed);
        assert_eq!(isolated.generation, initial.id);
        assert_eq!(isolated.rejected_skills.len(), 1);

        let rejection = manager.refresh(Some(initial.id + 10)).unwrap_err();
        assert!(matches!(rejection, RefreshRejection::Stale { .. }));
        assert!(Arc::ptr_eq(&initial, &manager.generation()));
    }

    #[test]
    fn rejected_candidate_leaves_the_published_bytes_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let mut caps = GenerationLimits::default();
        let manager = FirstPartyGenerationManager::new(temp.path().to_path_buf(), caps);
        let initial = manager.generation();
        write_skill(temp.path(), "late", "v1");
        caps.active_skills = initial.providers.discover().len();
        let constrained = FirstPartyGenerationManager {
            current: Arc::new(ArcSwap::from(Arc::clone(&initial))),
            local: Arc::clone(&manager.local),
            refresh: Mutex::new(RefreshState::default()),
            root: temp.path().to_path_buf(),
            source_roots: ArcSwap::from_pointee(Vec::new()),
            rescan: Mutex::new(()),
            stalled: Mutex::new(None),
            limits: caps,
            initial_seed: GenerationSeed::default(),
            completed_build_epoch: AtomicU64::new(1),
            counters: AtomicGenerationCounters::default(),
            next_ticket: AtomicU64::new(1),
            live_generations: Mutex::new(vec![Arc::downgrade(&initial)]),
        };
        assert!(matches!(
            constrained.refresh(Some(initial.id)),
            Err(RefreshRejection::Limit {
                kind: "active_skills",
                ..
            })
        ));
        assert!(Arc::ptr_eq(&initial, &constrained.generation()));
    }

    #[test]
    fn every_aggregate_bound_accepts_cap_and_rejects_cap_plus_one() {
        let check = |kind, actual, limit| {
            let mut limits = GenerationLimits::default();
            let mut totals = AdmissionTotals {
                skills: 0,
                bytes: 0,
                max_skill_bytes: 0,
                resources: 0,
            };
            match kind {
                "active_skills" => {
                    limits.active_skills = limit;
                    totals.skills = actual;
                }
                "aggregate_bytes" => {
                    limits.aggregate_bytes = limit;
                    totals.bytes = actual;
                }
                "per_skill_bytes" => {
                    limits.per_skill_bytes = limit;
                    totals.max_skill_bytes = actual;
                }
                "total_resources" => {
                    limits.total_resources = limit;
                    totals.resources = actual;
                }
                "live_candidate_bytes" => {
                    limits.live_candidate_bytes = limit;
                    totals.bytes = actual;
                }
                _ => unreachable!("unknown admission limit"),
            }
            limits
                .first_violation(totals)
                .map(|violation| RefreshRejection::Limit {
                    kind: violation.kind,
                    limit: violation.limit,
                    actual: violation.actual,
                })
                .map_or(Ok(()), Err)
        };
        for kind in [
            "active_skills",
            "aggregate_bytes",
            "per_skill_bytes",
            "total_resources",
            "live_candidate_bytes",
        ] {
            assert_eq!(check(kind, 7, 7), Ok(()));
            assert_eq!(
                check(kind, 8, 7),
                Err(RefreshRejection::Limit {
                    kind,
                    limit: 7,
                    actual: 8
                })
            );
        }
    }

    #[test]
    fn concurrent_refreshes_are_serialized_monotonic_and_do_not_lose_updates() {
        let temp = tempfile::tempdir().unwrap();
        let manager = Arc::new(FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        ));
        write_skill(temp.path(), "late", "v1");
        let start = Arc::new(Barrier::new(11));
        let tickets = (0..10).map(|_| manager.begin_refresh()).collect::<Vec<_>>();
        let threads = (0..10)
            .zip(tickets)
            .map(|(_, ticket)| {
                let manager = Arc::clone(&manager);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    manager.refresh_with_ticket(ticket, None).unwrap()
                })
            })
            .collect::<Vec<_>>();
        start.wait();
        let reports = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(reports.iter().filter(|report| report.changed).count(), 1);
        assert_eq!(reports.iter().filter(|report| report.coalesced).count(), 9);
        assert!(reports.iter().all(|report| report.generation == 2));
        assert!(
            reports
                .iter()
                .all(|report| report.digest == reports[0].digest)
        );
        assert_eq!(manager.counters().builds, 2);
        assert_eq!(manager.generation().id, 2);
        assert!(
            manager
                .generation()
                .providers
                .find("skill://labby/late/SKILL.md")
                .is_some()
        );
    }

    #[test]
    fn same_generation_epoch_failed_burst_builds_and_scans_once() {
        let temp = tempfile::tempdir().unwrap();
        let mut caps = GenerationLimits::default();
        let manager = Arc::new(FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            caps,
        ));
        let initial = manager.generation();
        write_skill(temp.path(), "too-many", "v1");
        caps.active_skills = initial.providers.discover().len();
        let constrained = Arc::new(FirstPartyGenerationManager {
            current: Arc::new(ArcSwap::from(Arc::clone(&initial))),
            local: Arc::clone(&manager.local),
            refresh: Mutex::new(RefreshState::default()),
            root: temp.path().to_path_buf(),
            source_roots: ArcSwap::from_pointee(Vec::new()),
            rescan: Mutex::new(()),
            stalled: Mutex::new(None),
            limits: caps,
            initial_seed: GenerationSeed::default(),
            completed_build_epoch: AtomicU64::new(1),
            counters: AtomicGenerationCounters::default(),
            next_ticket: AtomicU64::new(1),
            live_generations: Mutex::new(vec![Arc::downgrade(&initial)]),
        });
        let tickets = (0..10)
            .map(|_| constrained.begin_refresh())
            .collect::<Vec<_>>();
        assert!(
            tickets
                .windows(2)
                .all(|pair| pair[0].request != pair[1].request)
        );
        assert!(
            tickets
                .windows(2)
                .all(|pair| pair[0].key(None) == pair[1].key(None))
        );
        let expected_id = initial.id;
        let start = Arc::new(Barrier::new(11));
        let threads = tickets
            .into_iter()
            .map(|ticket| {
                let manager = Arc::clone(&constrained);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    manager.refresh_with_ticket(ticket, Some(expected_id))
                })
            })
            .collect::<Vec<_>>();
        start.wait();
        let results = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>();
        let first_error = results[0].as_ref().unwrap_err();
        assert!(
            results
                .iter()
                .all(|result| result.as_ref().unwrap_err() == first_error)
        );
        assert!(matches!(
            results[0],
            Err(RefreshRejection::Limit {
                kind: "active_skills",
                ..
            })
        ));
        assert_eq!(constrained.counters().builds, 1);
        assert_eq!(constrained.counters().scans, 1);
        assert_eq!(constrained.counters().files_read, 0);
    }

    #[test]
    fn expected_preconditions_are_isolated_in_both_completion_orders() {
        for stale_first in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let manager = FirstPartyGenerationManager::new(
                temp.path().to_path_buf(),
                GenerationLimits::default(),
            );
            let current = manager.generation().id;
            let stale = manager.begin_refresh();
            let valid = manager.begin_refresh();
            let (first, second) = if stale_first {
                (
                    manager.refresh_with_ticket(stale, Some(999)),
                    manager.refresh_with_ticket(valid, Some(current)),
                )
            } else {
                (
                    manager.refresh_with_ticket(valid, Some(current)),
                    manager.refresh_with_ticket(stale, Some(999)),
                )
            };
            let outcomes: [_; 2] = (first, second).into();
            assert_eq!(
                outcomes
                    .iter()
                    .filter(|result| matches!(
                        result,
                        Err(RefreshRejection::Stale { expected: 999, .. })
                    ))
                    .count(),
                1
            );
            assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
            assert_eq!(manager.counters().builds, 2);
        }
    }

    #[test]
    #[ignore = "scale/RSS regression harness; run explicitly on a quiet host"]
    fn builds_deterministic_10_100_256_skill_corpora() {
        for count in [10usize, 100, 256] {
            let temp = tempfile::tempdir().unwrap();
            for index in 0..count {
                write_skill_with_max_resources(temp.path(), &format!("skill-{index:03}"));
            }
            let (_, bundled_bytes, _, bundled_resources) =
                FirstPartySkillProviders::from_local_skills([]).admission_totals();
            let limits = GenerationLimits {
                active_skills: 300,
                aggregate_bytes: 128 * 1024 * 1024,
                total_resources: 300 * limits::MAX_RESOURCES_PER_SKILL,
                live_candidate_bytes: 128 * 1024 * 1024,
                ..GenerationLimits::default()
            };
            #[cfg(target_os = "linux")]
            let rss_before = resident_set_bytes();
            let started = Instant::now();
            let manager = FirstPartyGenerationManager::new(temp.path().to_path_buf(), limits);
            let initial = manager.generation();
            assert_eq!(initial.providers.discover().len(), count + 2);
            assert_eq!(
                initial.resources,
                bundled_resources + count * limits::MAX_RESOURCES_PER_SKILL
            );
            assert!(initial.bytes >= bundled_bytes);
            // The unchanged rescan is the deterministic baseline: identical bytes
            // retain the digest and generation rather than publishing a new Arc.
            let baseline_digest = initial.digest.clone();
            let baseline_generation = initial.id;
            let refresh = manager.refresh(None).unwrap();
            assert!(!refresh.changed);
            assert_eq!(refresh.digest, baseline_digest);
            assert_eq!(refresh.generation, baseline_generation);
            assert!(started.elapsed() < Duration::from_secs(30));
            #[cfg(target_os = "linux")]
            if let (Some(before), Some(after)) = (rss_before, resident_set_bytes()) {
                // Allow the configured retained candidate plus a fixed allocator,
                // embedded-provider, and test-runner overhead ceiling.
                const RSS_OVERHEAD_BYTES: u64 = 128 * 1024 * 1024;
                assert!(
                    after.saturating_sub(before)
                        <= limits.live_candidate_bytes as u64 + RSS_OVERHEAD_BYTES,
                    "{count}-skill corpus exceeded the deterministic RSS ceiling"
                );
            }
        }
    }

    fn names(generation: &FirstPartyGeneration) -> Vec<String> {
        generation
            .providers
            .discover()
            .iter()
            .map(|entry| entry.descriptor().id.source_id().to_owned())
            .collect()
    }

    fn artifact_skill(name: &str) -> (LocalSkill, ArtifactSkillAccess) {
        use labby_runtime::artifacts::{
            LibraryActorId, LibraryOwnership, LibraryTenantId, SkillVisibility,
        };
        use labby_runtime::skills::wire::{SkillEntry, SkillResource};
        let manifest = format!("skill://labby/{name}/SKILL.md");
        let body = format!("---\nname: {name}\ndescription: artifact\n---\n\nbody\n");
        (
            LocalSkill {
                entry: SkillEntry {
                    uri: manifest.clone(),
                    frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(&body).unwrap(),
                    resources: Some(vec![SkillResource {
                        uri: manifest.clone(),
                        digest: ResourceDigest::of_bytes(body.as_bytes()).to_wire(),
                        size: body.len() as u64,
                    }]),
                    meta: None,
                },
                files: Arc::new(BTreeMap::from([(manifest, body)])),
            },
            ArtifactSkillAccess {
                ownership: LibraryOwnership::canonical(
                    LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
                    LibraryActorId::from_canonical_projection("owner").unwrap(),
                ),
                visibility: SkillVisibility::Tenant,
            },
        )
    }

    /// A candidate as the Artifact projection would build it from `base`.
    fn with_artifact(base: &FirstPartyGeneration, name: &str) -> Arc<FirstPartyGeneration> {
        let providers = base.providers.with_artifact_skills([artifact_skill(name)]);
        Arc::new(FirstPartyGeneration {
            id: base.id + 1,
            digest: listing_digest(&providers).unwrap(),
            active_digest: "active".into(),
            providers,
            rejected: base.rejected.clone(),
            local_epoch: base.local_epoch,
            artifact_rejected: Vec::new(),
            bytes: 0,
            resources: 0,
            degraded: None,
        })
    }

    #[test]
    fn rescan_publishes_added_edited_and_removed_directory_skills() {
        let temp = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let added = "skill://labby/dropped-in/SKILL.md";
        assert!(!names(&manager.generation()).contains(&added.to_owned()));
        assert_eq!(manager.rescan_local_skills(), LocalRescanOutcome::Unchanged);

        write_skill(temp.path(), "dropped-in", "one");
        let before = manager.generation();
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        let after = manager.generation();
        assert!(names(&after).contains(&added.to_owned()));
        assert_ne!(before.digest, after.digest);
        assert_eq!(
            before.id, after.id,
            "library identity is not a scan counter"
        );
        assert_eq!(manager.rescan_local_skills(), LocalRescanOutcome::Unchanged);

        write_skill(temp.path(), "dropped-in", "two");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert_ne!(after.digest, manager.generation().digest);

        fs::remove_dir_all(temp.path().join("dropped-in")).unwrap();
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(!names(&manager.generation()).contains(&added.to_owned()));
    }

    #[test]
    fn rescan_keeps_artifact_skills_and_never_displaces_them() {
        let temp = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let coordinator = manager.activation_coordinator(0);
        assert!(coordinator.reconcile(with_artifact(&manager.generation(), "from-library"), 0));
        let library = "skill://labby/from-library/SKILL.md".to_owned();

        write_skill(temp.path(), "from-disk", "x");
        // Same name as the active Artifact: the Artifact must stay.
        write_skill(temp.path(), "from-library", "shadow");
        match manager.rescan_local_skills() {
            LocalRescanOutcome::Published { rejected, .. } => assert_eq!(rejected, 1),
            other => panic!("expected a publication, got {other:?}"),
        }
        let generation = manager.generation();
        assert!(names(&generation).contains(&"skill://labby/from-disk/SKILL.md".to_owned()));
        assert!(names(&generation).contains(&library));
        assert!(generation.providers.artifact_access(&library).is_some());
        assert_eq!(generation.active_digest, "active");
    }

    #[test]
    fn activation_prepared_before_a_rescan_is_rebased_onto_it() {
        let temp = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let coordinator = manager.activation_coordinator(0);
        // Prepared from the pre-rescan base, published after the rescan.
        let stale = with_artifact(&manager.generation(), "from-library");
        write_skill(temp.path(), "from-disk", "x");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        // A durable activation commit of this candidate is refused; the
        // caller re-prepares against the new scan.
        assert!(!coordinator.admits(&stale));
        assert!(coordinator.admits(&with_artifact(&manager.generation(), "from-library")));
        // Repair/startup reconciliation refuses it too, and rebuilds under
        // the lock instead, so its limits and names are checked against the
        // current directory skills.
        assert!(!coordinator.reconcile(Arc::clone(&stale), 0));
        assert!(
            coordinator
                .reconcile_prepared(0, || {
                    Ok::<_, std::convert::Infallible>(with_artifact(
                        &manager.generation(),
                        "from-library",
                    ))
                })
                .unwrap()
        );
        let generation = manager.generation();
        assert!(names(&generation).contains(&"skill://labby/from-disk/SKILL.md".to_owned()));
        assert!(names(&generation).contains(&"skill://labby/from-library/SKILL.md".to_owned()));
    }

    #[test]
    fn rescan_over_a_limit_keeps_the_previous_skills() {
        let temp = tempfile::tempdir().unwrap();
        let bundled = FirstPartySkillProviders::from_local_skills([])
            .discover()
            .len();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits {
                active_skills: bundled + 1,
                ..GenerationLimits::default()
            },
        );
        write_skill(temp.path(), "first", "x");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        let live = manager.generation();
        write_skill(temp.path(), "second", "x");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Rejected(RefreshRejection::Limit { .. })
        ));
        assert!(Arc::ptr_eq(&live, &manager.generation()));
    }

    #[test]
    fn stale_activation_keeps_its_artifact_over_a_newer_same_name_directory_skill() {
        let temp = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let stale = with_artifact(&manager.generation(), "contested");
        write_skill(temp.path(), "contested", "directory");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        // The coordinator refuses stale candidates before this point; the
        // publisher's rebase is the backstop if one ever reaches it.
        manager.local.publish(stale);
        let generation = manager.generation();
        let manifest = "skill://labby/contested/SKILL.md";
        let entry = generation.providers.find(manifest).unwrap();
        assert!(generation.providers.artifact_access(manifest).is_some());
        let body = futures::executor::block_on(generation.providers.read(entry, manifest, 1 << 20))
            .unwrap();
        let text = String::from_utf8(body.bytes.clone()).unwrap();
        assert!(text.contains("description: artifact"), "served {text}");
        let listed = entry
            .resources()
            .find(|resource| resource.source_id == manifest)
            .unwrap()
            .digest;
        assert_eq!(listed, ResourceDigest::of_bytes(&body.bytes).to_wire());
        assert_eq!(
            generation
                .providers
                .discover()
                .iter()
                .filter(|entry| entry.descriptor().id.source_id() == manifest)
                .count(),
            1
        );
    }

    #[test]
    fn git_source_roots_publish_after_the_operator_directory() {
        const GIT_URI: &str = "skill://labby/from-git/SKILL.md";
        let operator = tempfile::tempdir().unwrap();
        let checkout = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            operator.path().to_path_buf(),
            GenerationLimits::default(),
        );
        write_skill(checkout.path(), "from-git", "v1");
        write_skill(checkout.path(), "shared", "git");
        write_skill(operator.path(), "shared", "operator");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(!names(&manager.generation()).contains(&GIT_URI.to_string()));

        let roots = vec![SkillRoot {
            path: checkout.path().to_path_buf(),
            source: Some("team".into()),
        }];
        assert!(manager.set_source_roots(roots.clone()));
        assert!(!manager.set_source_roots(roots));
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        let generation = manager.generation();
        assert!(
            names(&generation).contains(&GIT_URI.to_string()),
            "{:?} {:?}",
            names(&generation),
            generation.rejected
        );
        assert!(
            generation
                .rejected
                .iter()
                .any(|rejection| rejection.skill == "shared"),
            "the operator's same-name skill wins"
        );

        assert!(manager.set_source_roots(Vec::new()));
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(!names(&manager.generation()).contains(&GIT_URI.to_string()));
    }

    #[test]
    fn removing_the_whole_skills_directory_unpublishes_its_skills() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("skills");
        write_skill(&root, "gone-soon", "x");
        let manager = FirstPartyGenerationManager::new(root.clone(), GenerationLimits::default());
        let manifest = "skill://labby/gone-soon/SKILL.md".to_owned();
        assert!(names(&manager.generation()).contains(&manifest));
        fs::remove_dir_all(&root).unwrap();
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(!names(&manager.generation()).contains(&manifest));
        assert_eq!(manager.rescan_local_skills(), LocalRescanOutcome::Unchanged);
    }

    #[test]
    fn a_shadowed_directory_skill_returns_when_its_artifact_is_deactivated() {
        let temp = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let coordinator = manager.activation_coordinator(0);
        assert!(coordinator.reconcile(with_artifact(&manager.generation(), "contested"), 0));
        write_skill(temp.path(), "contested", "directory");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { rejected: 1, .. }
        ));
        let manifest = "skill://labby/contested/SKILL.md";
        assert!(
            manager
                .generation()
                .providers
                .artifact_access(manifest)
                .is_some()
        );

        // Deactivate: the library projects a generation with no Artifacts.
        let active = manager.generation();
        let deactivated = Arc::new(FirstPartyGeneration {
            id: active.id + 1,
            digest: active.digest.clone(),
            active_digest: String::new(),
            providers: active.providers.with_artifact_skills([]),
            rejected: Vec::new(),
            local_epoch: active.local_epoch,
            artifact_rejected: Vec::new(),
            bytes: 0,
            resources: 0,
            degraded: None,
        });
        assert!(coordinator.reconcile(deactivated, 0));
        let generation = manager.generation();
        assert!(names(&generation).contains(&manifest.to_owned()));
        assert!(generation.providers.artifact_access(manifest).is_none());
        let entry = generation.providers.find(manifest).unwrap();
        let body = futures::executor::block_on(generation.providers.read(entry, manifest, 1 << 20))
            .unwrap();
        assert!(
            String::from_utf8(body.bytes)
                .unwrap()
                .contains("test directory")
        );
    }

    #[test]
    fn deactivation_that_restores_an_oversized_directory_skill_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        write_skill(temp.path(), "contested", "directory");
        fs::write(
            temp.path().join("contested").join("big.txt"),
            "x".repeat(8192),
        )
        .unwrap();
        let directory_bytes = ["SKILL.md", "big.txt"]
            .iter()
            .map(|file| {
                fs::metadata(temp.path().join("contested").join(file))
                    .unwrap()
                    .len() as usize
            })
            .sum::<usize>();
        let (_, bundled_bytes, _, _) =
            FirstPartySkillProviders::from_local_skills([]).admission_totals();
        // Room for the directory skill alone, or for two small Artifacts, but
        // not for the directory skill plus an Artifact.
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits {
                aggregate_bytes: bundled_bytes + directory_bytes + 16,
                ..GenerationLimits::default()
            },
        );
        let coordinator = manager.activation_coordinator(0);
        let base = manager.generation();
        let providers = base
            .providers
            .with_artifact_skills([artifact_skill("contested"), artifact_skill("other")]);
        assert!(coordinator.reconcile(
            Arc::new(FirstPartyGeneration {
                id: 1,
                digest: listing_digest(&providers).unwrap(),
                active_digest: "active".into(),
                providers,
                rejected: Vec::new(),
                local_epoch: base.local_epoch,
                artifact_rejected: Vec::new(),
                bytes: 0,
                resources: 0,
                degraded: None,
            }),
            0,
        ));
        let manifest = "skill://labby/contested/SKILL.md";
        assert!(
            manager
                .generation()
                .providers
                .artifact_access(manifest)
                .is_some()
        );

        // Deactivating "contested" would restore the large directory skill
        // next to "other", past the byte limit.
        let deactivated = with_artifact(&manager.generation(), "other");
        assert!(matches!(
            manager.finalize_candidate(Arc::clone(&deactivated), true),
            Err(ArtifactError::LimitExceeded { .. })
        ));
        // Startup/repair reconstruction is not refused.
        assert!(manager.finalize_candidate(deactivated, false).is_ok());
    }

    fn git_root(path: &Path, source: &str) -> SkillRoot {
        SkillRoot {
            path: path.to_path_buf(),
            source: Some(source.into()),
        }
    }

    /// A manager that has room for `extra` skills beside the bundled ones.
    fn manager_with_room(root: &Path, extra: usize) -> FirstPartyGenerationManager {
        let bundled = FirstPartySkillProviders::from_local_skills([])
            .discover()
            .len();
        FirstPartyGenerationManager::new(
            root.to_path_buf(),
            GenerationLimits {
                active_skills: bundled + extra,
                ..GenerationLimits::default()
            },
        )
    }

    fn serves(manager: &FirstPartyGenerationManager, name: &str) -> bool {
        names(&manager.generation()).contains(&format!("skill://labby/{name}/SKILL.md"))
    }

    fn source_refused(manager: &FirstPartyGenerationManager, source: &str) -> bool {
        manager
            .generation()
            .rejected
            .iter()
            .any(|rejection| rejection.skill == format!("<source:{source}>"))
    }

    #[test]
    fn an_operator_skill_is_admitted_before_a_git_source_that_no_longer_fits() {
        let operator = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let last = tempfile::tempdir().unwrap();
        write_skill(first.path(), "first-a", "x");
        write_skill(last.path(), "last-a", "x");
        write_skill(last.path(), "last-b", "x");
        let manager = manager_with_room(operator.path(), 3);
        manager.set_source_roots(vec![
            git_root(first.path(), "first"),
            git_root(last.path(), "last"),
        ]);
        manager.rescan_local_skills();
        assert!(serves(&manager, "first-a") && serves(&manager, "last-b"));

        write_skill(operator.path(), "mine", "x");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(serves(&manager, "mine") && serves(&manager, "first-a"));
        assert!(!serves(&manager, "last-a") && !serves(&manager, "last-b"));
        assert!(source_refused(&manager, "last") && !source_refused(&manager, "first"));
        assert_eq!(manager.rescan_local_skills(), LocalRescanOutcome::Unchanged);

        // Room again: the source comes back without a new commit.
        fs::remove_dir_all(operator.path().join("mine")).unwrap();
        manager.rescan_local_skills();
        assert!(serves(&manager, "last-a") && serves(&manager, "last-b"));
        assert!(!source_refused(&manager, "last"));
    }

    #[test]
    fn active_artifacts_count_before_git_sources() {
        let operator = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let last = tempfile::tempdir().unwrap();
        for name in ["contested", "first-a", "first-b"] {
            write_skill(first.path(), name, "x");
        }
        // `contested` gives way to the Artifact, so it takes no extra room.
        write_skill(last.path(), "contested", "x");
        let manager = manager_with_room(operator.path(), 3);
        let coordinator = manager.activation_coordinator(0);
        assert!(coordinator.reconcile(with_artifact(&manager.generation(), "contested"), 0));
        manager.set_source_roots(vec![
            git_root(first.path(), "first"),
            git_root(last.path(), "last"),
        ]);
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(serves(&manager, "first-b") && !source_refused(&manager, "first"));

        write_skill(operator.path(), "mine", "x");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(serves(&manager, "mine") && serves(&manager, "contested"));
        assert!(!serves(&manager, "first-a") && !serves(&manager, "first-b"));
        assert!(source_refused(&manager, "first") && !source_refused(&manager, "last"));
        assert_eq!(manager.rescan_local_skills(), LocalRescanOutcome::Unchanged);

        // The operator's own skills over the limit still change nothing.
        let live = manager.generation();
        write_skill(operator.path(), "mine-two", "x");
        write_skill(operator.path(), "mine-three", "x");
        assert!(matches!(
            manager.rescan_local_skills(),
            LocalRescanOutcome::Rejected(RefreshRejection::Limit { .. })
        ));
        assert!(Arc::ptr_eq(&live, &manager.generation()));
    }

    #[test]
    fn a_source_update_that_does_not_fit_leaves_the_served_commit_alone() {
        let operator = tempfile::tempdir().unwrap();
        let commits = tempfile::tempdir().unwrap();
        let (old, new) = (commits.path().join("old"), commits.path().join("new"));
        let other = commits.path().join("other");
        write_skill(&old, "kept", "x");
        for name in ["kept", "new-a", "new-b"] {
            write_skill(&new, name, "x");
        }
        write_skill(&other, "neighbour", "x");
        let manager = manager_with_room(operator.path(), 2);
        let with = |path: &Path| vec![git_root(path, "team"), git_root(&other, "other")];
        assert!(matches!(
            manager.publish_source_update(with(&old), "team"),
            LocalRescanOutcome::Published { .. }
        ));
        let live = manager.generation();
        assert!(serves(&manager, "kept") && serves(&manager, "neighbour"));

        assert!(matches!(
            manager.publish_source_update(with(&new), "team"),
            LocalRescanOutcome::Rejected(RefreshRejection::Limit {
                kind: "active_skills",
                ..
            })
        ));
        assert!(Arc::ptr_eq(&live, &manager.generation()));
        // A later rescan still reads the old commit.
        assert_eq!(manager.rescan_local_skills(), LocalRescanOutcome::Unchanged);

        // An update that fits is published even when a later source has to go.
        fs::remove_dir_all(new.join("new-b")).unwrap();
        assert!(matches!(
            manager.publish_source_update(with(&new), "team"),
            LocalRescanOutcome::Published { .. }
        ));
        assert!(serves(&manager, "new-a") && !serves(&manager, "neighbour"));
        assert!(source_refused(&manager, "other"));
    }
    #[test]
    fn a_scan_the_operator_skills_do_not_fit_is_reported_until_one_does() {
        let operator = tempfile::tempdir().unwrap();
        let checkout = tempfile::tempdir().unwrap();
        write_skill(checkout.path(), "theirs", "x");
        write_skill(checkout.path(), "theirs-too", "x");
        let manager = manager_with_room(operator.path(), 1);
        manager.publish_source_update(vec![git_root(checkout.path(), "team")], "team");
        assert_eq!(manager.stalled(), None, "only the source was refused");

        write_skill(operator.path(), "mine", "x");
        write_skill(operator.path(), "mine-too", "x");
        manager.rescan_local_skills();
        assert!(matches!(
            manager.stalled(),
            Some(RefreshRejection::Limit {
                kind: "active_skills",
                ..
            })
        ));
        fs::remove_dir_all(operator.path().join("mine-too")).unwrap();
        manager.rescan_local_skills();
        assert_eq!(manager.stalled(), None);
        assert!(serves(&manager, "mine"));
    }
}
