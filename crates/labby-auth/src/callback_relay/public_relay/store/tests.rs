use super::*;

const LIVE_REGISTRY_JSON: &str = r#"{
  "devhost": "http://100.99.0.1:38935/callback/devhost",
  "backuphost": "http://100.99.0.4:38935/callback/backuphost",
  "edgehost": "http://100.99.0.3:38935/callback/edgehost",
  "winhost": "http://100.99.0.5:38935/callback/winhost",
  "winhost-wsl": "http://100.99.0.6:38935/callback/winhost-wsl",
  "nashost": "http://100.99.0.2:38935/callback/nashost",
  "laptophost-wsl": "http://100.99.0.7:38935/callback/laptophost-wsl"
}"#;

#[test]
fn public_relay_store_imports_live_registry_json() {
    let report = PublicRelayRegistryStore::parse_standalone_registry(LIVE_REGISTRY_JSON)
        .expect("registry should parse");
    assert_eq!(report.accepted.len(), 7);
    assert!(report.quarantined.is_empty());
}

#[test]
fn public_relay_store_imports_live_object_registry_json() {
    let raw = r#"{
            "devhost": {
                "machine_id": "devhost",
                "target_url": "http://100.99.0.1:38935/callback/devhost",
                "description": "devhost codex callback tailscale"
            },
            "winhost-wsl": {
                "machine_id": "winhost-wsl",
                "target_url": "http://100.99.0.6:38935/callback/winhost-wsl",
                "description": "winhost-wsl codex callback tailscale"
            }
        }"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw)
        .expect("object registry should parse");
    assert_eq!(report.accepted, vec!["devhost", "winhost-wsl"]);
    assert!(report.quarantined.is_empty());
}

#[test]
fn public_relay_store_quarantines_object_registry_key_mismatch() {
    let raw = r#"{
            "devhost": {
                "machine_id": "nashost",
                "target_url": "http://100.99.0.2:38935/callback/nashost"
            }
        }"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw)
        .expect("object registry should parse");
    assert_eq!(report.accepted, Vec::<String>::new());
    assert_eq!(report.quarantined.len(), 1);
    assert_eq!(report.quarantined[0].machine_id, "devhost");
}

#[test]
fn public_relay_store_quarantines_invalid_entries() {
    let raw = r#"{
            "devhost": "http://100.99.0.1:38935/callback/devhost",
            "bad": "http://127.0.0.1:38935/callback/bad"
        }"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw).expect("registry parses");
    assert_eq!(report.accepted, vec!["devhost"]);
    assert_eq!(report.quarantined.len(), 1);
}

#[test]
fn public_relay_store_quarantines_duplicate_machine_ids() {
    let raw = r#"[
            {
                "machine_id": "devhost",
                "target_url": "http://100.99.0.1:38935/callback/devhost"
            },
            {
                "machine_id": "devhost",
                "target_url": "http://100.99.0.1:38935/callback/devhost",
                "description": "duplicate"
            }
        ]"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw).expect("registry parses");

    assert_eq!(report.accepted, vec!["devhost"]);
    assert_eq!(report.entries.len(), 1);
    assert_eq!(report.quarantined.len(), 1);
    assert_eq!(report.quarantined[0].machine_id, "devhost");
    assert!(report.quarantined[0].reason.contains("duplicate"));
}

#[test]
fn public_relay_store_rejects_unsupported_registry_version() {
    let raw = r#"{
            "version": 2,
            "entries": [
                {
                    "machine_id": "devhost",
                    "target_url": "http://100.99.0.1:38935/callback/devhost"
                }
            ]
        }"#;
    let error = PublicRelayRegistryStore::parse_standalone_registry(raw)
        .expect_err("future registry versions must be rejected");

    assert_eq!(error.kind(), "invalid_param");
    assert!(error.to_string().contains("unsupported registry version"));
}

#[test]
fn public_relay_store_quarantines_invalid_machine_ids() {
    let raw = r#"{
            "bad/machine": "http://100.99.0.1:38935/callback/bad-machine"
        }"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw).expect("registry parses");

    assert_eq!(report.accepted, Vec::<String>::new());
    assert_eq!(report.quarantined.len(), 1);
    assert_eq!(report.quarantined[0].machine_id, "bad/machine");
}

// lab-021l8: an invalid `machine_id` inside an array-shaped registry must
// quarantine just that entry with a clear, entry-specific reason — not
// fail the whole array and fall through to a wrong-shape parser that
// produces a misleading `invalid type: sequence, expected a map` error.
#[test]
fn public_relay_store_quarantines_invalid_machine_id_inside_array_shape() {
    let raw = r#"[
            {
                "machine_id": "devhost",
                "target_url": "http://100.99.0.1:38935/callback/devhost"
            },
            {
                "machine_id": "bad/machine",
                "target_url": "http://100.99.0.1:38935/callback/bad-machine"
            }
        ]"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw).expect("registry parses");

    assert_eq!(report.accepted, vec!["devhost"]);
    assert_eq!(report.quarantined.len(), 1);
    assert_eq!(report.quarantined[0].machine_id, "bad/machine");
    assert!(
        !report.quarantined[0].reason.contains("expected a map"),
        "quarantine reason should describe the invalid machine_id, not a wrong-shape parser error: {}",
        report.quarantined[0].reason
    );
}

// lab-021l8: same fix, applied to the object-of-entries shape — one
// invalid machine_id in one entry must not abort parsing of the whole map.
#[test]
fn public_relay_store_quarantines_invalid_machine_id_inside_object_entries_shape() {
    let raw = r#"{
            "devhost": {
                "machine_id": "devhost",
                "target_url": "http://100.99.0.1:38935/callback/devhost"
            },
            "bad/machine": {
                "machine_id": "bad/machine",
                "target_url": "http://100.99.0.1:38935/callback/bad-machine"
            }
        }"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw).expect("registry parses");

    assert_eq!(report.accepted, vec!["devhost"]);
    assert_eq!(report.quarantined.len(), 1);
    assert_eq!(report.quarantined[0].machine_id, "bad/machine");
    assert!(
        !report.quarantined[0].reason.contains("expected a map"),
        "quarantine reason should describe the invalid machine_id, not a wrong-shape parser error: {}",
        report.quarantined[0].reason
    );
}

// lab-021l8: a versioned-file registry with a machine literally named
// `entries`/`version` must not be misdetected as the versioned-file
// shape purely by key presence — only `version: <number>` + `entries:
// <array>` value *types* select that shape.
#[test]
fn public_relay_store_does_not_misdetect_flat_map_keys_named_like_versioned_file() {
    let raw = r#"{
            "version": "http://100.99.0.1:38935/callback/version",
            "entries": "http://100.99.0.2:38935/callback/entries"
        }"#;
    let report = PublicRelayRegistryStore::parse_standalone_registry(raw).expect("registry parses");

    let mut accepted = report.accepted.clone();
    accepted.sort();
    assert_eq!(accepted, vec!["entries", "version"]);
    assert!(report.quarantined.is_empty());
}

#[tokio::test]
async fn public_relay_store_writes_backup_before_replacement() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    fs::write(&path, "not json").expect("seed corrupt registry");
    let store = PublicRelayRegistryStore::new(path.clone());
    let report = PublicRelayRegistryStore::parse_standalone_registry(LIVE_REGISTRY_JSON)
        .expect("registry should parse");

    let outcome = store
        .save_entries(report.entries)
        .await
        .expect("save should succeed");

    assert!(
        outcome
            .backup_path
            .as_ref()
            .is_some_and(|path| path.exists())
    );
    assert!(fs::read_to_string(&path).unwrap().contains("\"version\""));
}

#[cfg(unix)]
#[tokio::test]
async fn public_relay_store_backup_is_owner_only_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    fs::write(&path, "not json").expect("seed corrupt registry");
    let store = PublicRelayRegistryStore::new(path.clone());
    let report = PublicRelayRegistryStore::parse_standalone_registry(LIVE_REGISTRY_JSON)
        .expect("registry should parse");

    let outcome = store
        .save_entries(report.entries)
        .await
        .expect("save should succeed");

    let backup_path = outcome.backup_path.expect("backup should be written");
    let mode = fs::metadata(&backup_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "backup file must be owner-only (0o600), got {mode:o}"
    );
}

#[test]
fn public_relay_store_backup_names_are_unique_within_one_millisecond() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    fs::write(&path, b"first").expect("seed registry");

    let first = create_backup_at(&path, 1_700_000_000_123).expect("first backup");
    fs::write(&path, b"second").expect("replace registry");
    let second = create_backup_at(&path, 1_700_000_000_123).expect("second backup");

    assert_ne!(first, second, "same-millisecond backups must not collide");
    assert_eq!(fs::read(first).expect("read first backup"), b"first");
    assert_eq!(fs::read(second).expect("read second backup"), b"second");
}

#[test]
fn public_relay_store_backup_creation_is_exclusive_under_concurrency() {
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};

    const WRITERS: usize = 8;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    fs::write(&path, b"registry").expect("seed registry");
    let barrier = Arc::new(Barrier::new(WRITERS));

    let threads: Vec<_> = (0..WRITERS)
        .map(|_| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                create_backup_at(&path, 1_700_000_000_123).expect("create backup")
            })
        })
        .collect();
    let backups: HashSet<_> = threads
        .into_iter()
        .map(|thread| thread.join().expect("backup thread"))
        .collect();

    assert_eq!(backups.len(), WRITERS);
    assert!(
        backups
            .iter()
            .all(|backup| fs::read(backup).unwrap() == b"registry")
    );

    prune_old_backups(&path, MAX_REGISTRY_BACKUPS);
    assert_eq!(list_backup_paths(&path).len(), MAX_REGISTRY_BACKUPS);
}

#[test]
fn pruning_mtime_ties_retains_the_just_created_backup() {
    const CREATED_AT: u128 = 1_700_000_000_123;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    fs::write(&path, b"registry").expect("seed registry");

    let mut backups = Vec::new();
    for _ in 0..=MAX_REGISTRY_BACKUPS {
        backups.push(create_backup_at(&path, CREATED_AT).expect("create backup"));
    }
    let retained = backups.last().expect("newest backup").clone();
    let tied_mtime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for backup in &backups {
        OpenOptions::new()
            .write(true)
            .open(backup)
            .expect("open backup")
            .set_modified(tied_mtime)
            .expect("tie backup mtime");
    }

    prune_old_backups_except(&path, MAX_REGISTRY_BACKUPS, Some(&retained));

    assert_eq!(list_backup_paths(&path).len(), MAX_REGISTRY_BACKUPS);
    assert!(
        retained.exists(),
        "the backup returned by save must survive pruning"
    );
    assert_eq!(
        fs::read(retained).expect("read retained backup"),
        b"registry"
    );
}

#[tokio::test]
async fn public_relay_store_prunes_old_backups_keeping_most_recent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    let store = PublicRelayRegistryStore::new(path.clone());

    // Seed the registry so subsequent saves have a pre-existing file to
    // back up. The first save (file did not exist yet) writes no backup.
    store
        .save_entries(vec![PublicRelayEntry::new(
            MachineId::parse("seed").unwrap(),
            "http://100.99.0.1:38935/callback/seed",
            None,
            false,
        )])
        .await
        .expect("seed save should succeed");

    // Seven more saves each produce a backup of the prior file.
    for i in 0..=MAX_REGISTRY_BACKUPS {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        store
            .save_entries(vec![PublicRelayEntry::new(
                MachineId::parse(&format!("m{i}")).unwrap(),
                format!("http://100.99.0.1:38935/callback/m{i}"),
                None,
                false,
            )])
            .await
            .expect("save should succeed");
    }

    let backups: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains(".bak."))
        .collect();

    assert_eq!(
        backups.len(),
        MAX_REGISTRY_BACKUPS,
        "expected pruning to keep exactly {MAX_REGISTRY_BACKUPS} backups, found {}",
        backups.len()
    );
}

#[test]
fn prune_old_backups_keeps_exactly_keep_most_recent_at_multiple_counts() {
    // Precise, deterministic unit test of `prune_old_backups` directly
    // (not through `save_entries`): synthetic backup files get explicit,
    // distinct mtimes via `File::set_modified` instead of relying on
    // `tokio::time::sleep` between real saves to establish ordering.
    for total in [
        MAX_REGISTRY_BACKUPS - 1,
        MAX_REGISTRY_BACKUPS,
        MAX_REGISTRY_BACKUPS + 1,
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("registry.json");

        let mut backups = Vec::new();
        for i in 0..total {
            let backup_path = dir.path().join(format!("registry.json.bak.{i}"));
            fs::write(&backup_path, b"{}").expect("write synthetic backup");
            let mtime =
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + i as u64);
            // `File::open` only requests read access. On Windows,
            // `SetFileTime` (what `set_modified` calls under the hood)
            // needs a handle opened with write access -- a read-only
            // handle fails with `PermissionDenied`. Open for write
            // explicitly so this works cross-platform.
            OpenOptions::new()
                .write(true)
                .open(&backup_path)
                .expect("open synthetic backup for write")
                .set_modified(mtime)
                .expect("set synthetic mtime");
            backups.push(backup_path);
        }

        prune_old_backups(&path, MAX_REGISTRY_BACKUPS);

        let remaining: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".bak."))
            .collect();

        let expected_remaining = total.min(MAX_REGISTRY_BACKUPS);
        assert_eq!(
            remaining.len(),
            expected_remaining,
            "total={total}: expected {expected_remaining} backups to remain, found {}",
            remaining.len()
        );

        // The newest `expected_remaining` backups (highest index / mtime)
        // must be the ones that survive; older ones must be removed.
        let survivor_cutoff = total.saturating_sub(expected_remaining);
        for (i, backup_path) in backups.iter().enumerate() {
            let should_survive = i >= survivor_cutoff;
            assert_eq!(
                backup_path.exists(),
                should_survive,
                "total={total}, index={i}: expected exists={should_survive}"
            );
        }
    }
}

#[tokio::test]
async fn public_relay_store_rejects_quarantined_persisted_registry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    fs::write(
        &path,
        r#"{
                "devhost": "http://100.99.0.1:38935/callback/devhost",
                "bad": "http://127.0.0.1:38935/callback/bad"
            }"#,
    )
    .expect("write registry");
    let store = PublicRelayRegistryStore::new(path);

    let error = store
        .load_snapshot()
        .await
        .expect_err("invalid persisted entries must fail closed");

    assert_eq!(error.kind(), "relay_invalid_target");
    assert!(error.to_string().contains("bad"));
}
