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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
        LibraryActorId, LibraryOwnership, LibraryTenantId, LibraryTimestamp, SkillLibraryRecord,
        SkillVisibility,
    };
    let temp = tempfile::tempdir().unwrap();
    let managed = temp.path().join("managed");
    let store = ArtifactStore::new(temp.path().join("artifacts")).unwrap();
    let cache = ArtifactSkillMaterializationCache::default();
    let manager =
        FirstPartyGenerationManager::new(temp.path().join("operator"), GenerationLimits::default());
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
                LibraryTenantId::from_canonical_projection(if last { "b" } else { "a" }).unwrap(),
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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
            unlisted: false,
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
            files: Arc::new(BTreeMap::from([(manifest, body.into_bytes())])),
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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
    let body =
        futures::executor::block_on(generation.providers.read(entry, manifest, 1 << 20)).unwrap();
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

    let roots = vec![git_root(checkout.path(), "team")];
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
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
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
    let body =
        futures::executor::block_on(generation.providers.read(entry, manifest, 1 << 20)).unwrap();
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
    SkillRoot::checkout(path.to_path_buf(), source, ".")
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

#[test]
fn an_extra_folder_gives_way_to_artifacts_without_its_source() {
    let operator = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    write_skill(&checkout.path().join("skills"), "main", "x");
    write_skill(&checkout.path().join("more"), "more-a", "x");
    write_skill(&checkout.path().join("more"), "more-b", "x");
    let manager = manager_with_room(operator.path(), 3);
    let coordinator = manager.activation_coordinator(0);
    assert!(coordinator.reconcile(with_artifact(&manager.generation(), "active"), 0));
    let roots = vec![
        SkillRoot::checkout(checkout.path().join("skills"), "team", "skills"),
        SkillRoot {
            extra: true,
            ..SkillRoot::checkout(checkout.path().join("more"), "team", "more")
        },
    ];
    // The scan alone fits; beside the Artifact the extra folder does not.
    assert!(matches!(
        manager.publish_source_update(roots, "team"),
        LocalRescanOutcome::Published { .. }
    ));
    assert!(serves(&manager, "main") && serves(&manager, "active"));
    assert!(!serves(&manager, "more-a") && !serves(&manager, "more-b"));
    let generation = manager.generation();
    let refusal = generation
        .rejected
        .iter()
        .find(|rejection| rejection.skill == "<source:team>")
        .expect("the folder is reported");
    assert_eq!(refusal.folder.as_deref(), Some("more"));
}
