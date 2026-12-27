use super::*;

const SMALL: Limits = Limits {
    segment_bytes: 100,
    total_bytes: 500,
    days: 3,
};

fn log_in(dir: &Path, today: fn() -> Date) -> RollingLog {
    RollingLog {
        dir: dir.to_path_buf(),
        limits: SMALL,
        today,
        open: None,
        failing: false,
        warned: false,
        warn_on_console: false,
        health: Arc::default(),
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut logs = stored_logs(dir).unwrap();
    logs.sort_by_key(|log| log.key);
    logs.iter()
        .map(|log| log.path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect()
}

fn christmas() -> Date {
    Date::constant(2026, 12, 25)
}

#[test]
fn only_labbys_own_names_are_recognized() {
    assert_eq!(parse_log_name("lab.2026-12-25.log"), Some((christmas(), 0)));
    assert_eq!(
        parse_log_name("lab.2026-12-25.12.log"),
        Some((christmas(), 12))
    );
    for other in [
        "lab.log",
        "lab.2026-12-25.0.log",
        "lab.2026-13-25.log",
        "lab.2026-12-25.1.2.log",
        "lab.2026-12-25.log.gz",
        "labels.2026-12-25.log",
    ] {
        assert_eq!(parse_log_name(other), None, "{other}");
    }
}

#[cfg(unix)]
#[test]
fn new_files_are_owner_only_and_existing_ones_keep_their_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let path = |dir: &tempfile::TempDir| dir.path().join(log_name(christmas(), 0));

    let created = tempfile::tempdir().unwrap();
    let mut log = log_in(created.path(), christmas);
    log.write_all(&[b'x'; 100]).unwrap();
    log.write_all(b"in the next file\n").unwrap();
    let logs = stored_logs(created.path()).unwrap();
    assert_eq!(logs.len(), 2);
    assert!(logs.iter().all(|log| mode(&log.path) == 0o600));

    let kept = tempfile::tempdir().unwrap();
    std::fs::write(path(&kept), "kept\n").unwrap();
    std::fs::set_permissions(path(&kept), std::fs::Permissions::from_mode(0o640)).unwrap();
    log_in(kept.path(), christmas).write_all(b"line\n").unwrap();
    assert_eq!(mode(&path(&kept)), 0o640);
    assert_eq!(
        std::fs::read_to_string(path(&kept)).unwrap(),
        "kept\nline\n"
    );
}

#[test]
fn a_flood_stays_under_the_total_limit_and_keeps_the_newest_lines() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("other.log"), [0; 1000]).unwrap();
    std::fs::write(dir.path().join("lab.2026-12-24.log"), [b'x'; 90]).unwrap();
    let mut log = log_in(dir.path(), christmas);
    for index in 0..200 {
        log.write_all(format!("{index:019}\n").as_bytes()).unwrap();
        let total = stored_logs(dir.path())
            .unwrap()
            .iter()
            .map(|log| log.bytes)
            .sum::<u64>();
        assert!(total <= SMALL.total_bytes, "{total}");
    }
    let kept = names(dir.path());
    assert_eq!(kept.last().unwrap(), "lab.2026-12-25.39.log");
    assert!(!kept.contains(&"lab.2026-12-24.log".to_owned()));
    let newest = std::fs::read_to_string(dir.path().join(kept.last().unwrap())).unwrap();
    assert!(newest.ends_with("199\n"));
    assert!(dir.path().join("other.log").exists());
}

#[test]
fn old_days_are_removed_and_a_restart_continues_the_last_file() {
    let dir = tempfile::tempdir().unwrap();
    for day in ["2026-12-20", "2026-12-22", "2026-12-24"] {
        std::fs::write(dir.path().join(format!("lab.{day}.log")), "x\n").unwrap();
    }
    std::fs::write(dir.path().join("lab.2026-12-25.log"), [b'x'; 100]).unwrap();
    std::fs::write(dir.path().join("lab.2026-12-25.1.log"), "first\n").unwrap();
    log_in(dir.path(), christmas)
        .write_all(b"second\n")
        .unwrap();
    assert_eq!(
        names(dir.path()),
        [
            "lab.2026-12-22.log",
            "lab.2026-12-24.log",
            "lab.2026-12-25.log",
            "lab.2026-12-25.1.log",
        ]
    );
    let last = std::fs::read_to_string(dir.path().join("lab.2026-12-25.1.log")).unwrap();
    assert_eq!(last, "first\nsecond\n");
}

#[cfg(unix)]
#[test]
fn two_writers_share_a_directory_and_survive_each_others_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let mut idle = log_in(dir.path(), christmas);
    idle.write_all(b"idle\n").unwrap();
    let mut busy = log_in(dir.path(), christmas);
    for _ in 0..100 {
        busy.write_all(&[b'x'; 50]).unwrap();
    }
    assert!(!dir.path().join("lab.2026-12-25.log").exists());
    idle.write_all(b"after pruning\n").unwrap();
    let last = names(dir.path()).pop().unwrap();
    let last = std::fs::read_to_string(dir.path().join(last)).unwrap();
    assert!(last.contains("after pruning"));
}

#[test]
fn failed_writes_are_a_degradation_until_a_line_is_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("logs");
    let mut log = log_in(&missing, christmas);
    assert!(log.write_all(b"lost\n").is_err());
    assert_eq!(log.health.degraded_codes(), [LOG_FILE_UNAVAILABLE]);
    std::fs::create_dir(&missing).unwrap();
    log.write_all(b"kept\n").unwrap();
    assert_eq!(log.health.degraded_codes(), Vec::<&str>::new());
    let text = std::fs::read_to_string(missing.join("lab.2026-12-25.log")).unwrap();
    assert_eq!(text, "\nkept\n");
}

/// `/dev/full` accepts opens and fails every write with `ENOSPC`.
#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = log_in(dir.path(), christmas);
    log.open = Some(OpenLog {
        day: christmas(),
        file: OpenOptions::new().append(true).open("/dev/full").unwrap(),
    });
    let error = log.write_all(b"lost\n").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    assert_eq!(log.health.degraded_codes(), [LOG_FILE_UNAVAILABLE]);
}
