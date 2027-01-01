use super::*;

#[test]
fn first_install_journal_covers_watchdog_crash_phases() {
    for phase in ["watchdog-units", "watchdog-enable"] {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let snapshot = HostServiceSnapshot {
            unit: None,
            watchdog_service: None,
            watchdog_timer: None,
            watchdog_escalation: None,
            active: CapturedActiveState::Inactive,
            enabled: CapturedUnitFileState::Disabled,
            watchdog_active: CapturedActiveState::Inactive,
            watchdog_enabled: CapturedUnitFileState::Disabled,
            dropins: DirectorySnapshot {
                existed: false,
                files: Vec::new(),
            },
        };
        persist_full_recovery_journal(&journal, None, &snapshot).unwrap();
        std::fs::write(dir.path().join(phase), b"candidate mutation").unwrap();
        let (retained, recovery) = load_full_recovery_snapshot_at(&journal).unwrap();
        assert!(retained.binary.is_none() && recovery.unit.is_none());
        assert!(recovery.watchdog_service.is_none());
        assert!(recovery.watchdog_timer.is_none());
        assert!(recovery.watchdog_escalation.is_none());
    }
}

/// Settles an unfinished change with `journaled`, `installed` and
/// `retained` as binaries; reports the outcome and the retained binary.
fn settle_fixture(
    journaled: Option<&[u8]>,
    installed: Option<&[u8]>,
    retained: Option<&[u8]>,
    restore_started: bool,
) -> (UnfinishedChange, Option<Vec<u8>>) {
    settle_fixture_of(journaled, installed, retained, restore_started, false)
}

fn settle_fixture_of(
    journaled: Option<&[u8]>,
    installed: Option<&[u8]>,
    retained: Option<&[u8]>,
    restore_started: bool,
    updating: bool,
) -> (UnfinishedChange, Option<Vec<u8>>) {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let snapshot = HostServiceSnapshot {
        unit: Some(b"journaled unit".to_vec()),
        watchdog_service: None,
        watchdog_timer: None,
        watchdog_escalation: None,
        active: CapturedActiveState::Active,
        enabled: CapturedUnitFileState::Enabled,
        watchdog_active: CapturedActiveState::Inactive,
        watchdog_enabled: CapturedUnitFileState::Disabled,
        dropins: DirectorySnapshot {
            existed: false,
            files: Vec::new(),
        },
    };
    persist_full_recovery_journal(&path("journal"), journaled, &snapshot).unwrap();
    if restore_started {
        std::fs::write(path("journal").join(RESTORE_STARTED_MARKER), b"x").unwrap();
    }
    if let Some(retained) = retained {
        persist_full_recovery_journal(&path("previous"), Some(retained), &snapshot).unwrap();
    }
    if let Some(installed) = installed {
        // As left by a cut before the mode change.
        std::fs::write(path("labby"), installed).unwrap();
    }
    assert!(unfinished_change_at(&path("journal")).is_some());
    let change = settle_unfinished_change_at(
        &path("journal"),
        &path("restored-garbage"),
        &path("previous"),
        &path("previous-garbage"),
        &path("labby"),
        updating,
    )
    .unwrap();
    assert_eq!(
        read_optional(&path("labby")).unwrap().as_deref(),
        installed,
        "settling must not replace the installed binary"
    );
    assert_eq!(
        unfinished_change_at(&path("journal")).is_some(),
        matches!(change, UnfinishedChange::RestoreDue(_)),
        "only a due restore keeps its journal"
    );
    #[cfg(unix)]
    if matches!(change, UnfinishedChange::Kept) && installed.is_some() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(path("labby")).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o755);
    }
    let retained = path("previous")
        .exists()
        .then(|| load_previous_host_release_at(&path("previous")).unwrap())
        .and_then(|release| release.binary);
    (change, retained)
}

#[test]
fn an_unfinished_upgrade_keeps_the_installed_release() {
    for (installed, retained) in [
        (Some(b"newer".as_slice()), None),
        (Some(b"newer".as_slice()), Some(b"oldest".as_slice())),
        // Replaced by hand since, or removed.
        (Some(b"other".as_slice()), None),
        (None, None),
    ] {
        let (change, retained) = settle_fixture(Some(b"older"), installed, retained, false);
        assert!(matches!(change, UnfinishedChange::Kept));
        assert_eq!(retained.as_deref(), Some(b"older".as_slice()));
    }
    // First installation: there was no release before it.
    let (change, retained) = settle_fixture(None, Some(b"first"), None, false);
    assert!(matches!(change, UnfinishedChange::Kept));
    assert_eq!(retained, None);
}

#[test]
fn an_unfinished_change_that_replaced_nothing_is_dropped() {
    let (change, retained) = settle_fixture(Some(b"older"), Some(b"older"), Some(b"oldest"), false);
    assert!(matches!(change, UnfinishedChange::NotStarted));
    assert_eq!(retained.as_deref(), Some(b"oldest".as_slice()));
}

#[test]
fn an_unfinished_rollback_can_be_finished() {
    let (change, retained) = settle_fixture(Some(b"newer"), Some(b"older"), Some(b"older"), false);
    assert!(matches!(change, UnfinishedChange::Kept));
    assert_eq!(retained.as_deref(), Some(b"older".as_slice()));
}

#[test]
fn an_unfinished_update_to_the_retained_release_can_be_undone() {
    let (change, retained) =
        settle_fixture_of(Some(b"newer"), Some(b"older"), Some(b"older"), false, true);
    assert!(matches!(change, UnfinishedChange::Kept));
    assert_eq!(retained.as_deref(), Some(b"newer".as_slice()));
}

#[test]
fn a_failed_change_finishes_its_restore() {
    let (change, _) = settle_fixture(Some(b"older"), Some(b"older"), None, true);
    let UnfinishedChange::RestoreDue(snapshot) = change else {
        panic!("the restore had put the binary back and is still due");
    };
    assert_eq!(snapshot.unit.as_deref(), Some(b"journaled unit".as_slice()));
    // The binary was never put back, or was replaced since.
    let (change, retained) = settle_fixture(Some(b"older"), Some(b"newer"), None, true);
    assert!(matches!(change, UnfinishedChange::Kept));
    assert_eq!(retained.as_deref(), Some(b"older".as_slice()));
}

/// Records each systemctl call that changes state.
/// `failed` units report a retained failed state; `deny` fails that call.
async fn uninstall_recorded(
    dir: &Path,
    failed: &str,
    deny: &str,
) -> (Result<HostServiceOutcome, ToolError>, Vec<String>) {
    use std::os::unix::process::ExitStatusExt as _;
    let mut calls = Vec::new();
    let result = uninstall_units_with(dir, |args| {
        let call = args.join(" ");
        let output = if deny == call {
            Err(io_error(std::io::Error::other(format!("{call} denied"))))
        } else {
            Ok(CommandCapture {
                status: ExitStatus::from_raw(0),
                stdout: match args[0].as_str() {
                    "show" if args[1] == failed => "failed\n".into(),
                    "show" => "inactive\n".into(),
                    _ => String::new(),
                },
                stderr: String::new(),
            })
        };
        if args[0] != "show" {
            calls.push(call);
        }
        std::future::ready(output)
    })
    .await;
    (result, calls)
}

fn write_units(dir: &Path, units: &[&str]) {
    for unit in units {
        std::fs::write(dir.join(unit), "unit").unwrap();
    }
}

#[tokio::test]
async fn uninstall_removes_the_watchdog_units_before_the_service() {
    let root = tempfile::tempdir().unwrap();
    write_units(root.path(), &ALL_UNITS);
    write_units(root.path(), &["unrelated.timer"]);
    let (outcome, calls) = uninstall_recorded(root.path(), WATCHDOG_SERVICE_NAME, "").await;
    let outcome = outcome.unwrap();
    let left: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, ["unrelated.timer"]);
    assert_eq!(
        calls,
        [
            "stop labby-watchdog.timer",
            "disable labby-watchdog.timer",
            "daemon-reload",
            "stop labby-watchdog-escalation.service",
            "disable labby-watchdog-escalation.service",
            "daemon-reload",
            "stop labby-watchdog.service",
            "reset-failed labby-watchdog.service",
            "disable labby-watchdog.service",
            "daemon-reload",
            "disable --now labby.service",
            "daemon-reload",
        ]
    );
    assert!(outcome.changed);
    assert_eq!(
        outcome.message,
        "labby.service disabled and removed; also removed labby-watchdog.timer, \
             labby-watchdog-escalation.service, labby-watchdog.service"
    );
}

#[tokio::test]
async fn uninstall_removes_watchdog_units_left_without_the_service() {
    let root = tempfile::tempdir().unwrap();
    write_units(root.path(), &ALL_UNITS[1..]);
    let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
    let outcome = outcome.unwrap();
    assert!(outcome.changed);
    assert!(
        outcome
            .message
            .starts_with("labby.service is not installed; also removed")
    );
    assert!(!calls.iter().any(|call| call.ends_with(" labby.service")));
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);

    let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
    let outcome = outcome.unwrap();
    assert!(!outcome.changed);
    assert_eq!(outcome.message, "labby.service is not installed");
    assert_eq!(calls, Vec::<String>::new());
}

#[tokio::test]
async fn uninstall_without_a_watchdog_touches_only_the_service() {
    let root = tempfile::tempdir().unwrap();
    write_units(root.path(), &[SERVICE_NAME]);
    let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
    assert_eq!(
        outcome.unwrap().message,
        "labby.service disabled and removed"
    );
    assert_eq!(calls, ["disable --now labby.service", "daemon-reload"]);
    assert!(!root.path().join(SERVICE_NAME).exists());
}

#[tokio::test]
async fn uninstall_can_be_repeated_after_a_watchdog_step_fails() {
    for deny in [
        "stop labby-watchdog.timer",
        "disable labby-watchdog.timer",
        "stop labby-watchdog.service",
        "daemon-reload",
    ] {
        let root = tempfile::tempdir().unwrap();
        write_units(root.path(), &ALL_UNITS);
        let (outcome, calls) = uninstall_recorded(root.path(), "", deny).await;
        let error = outcome.unwrap_err().to_string();
        assert!(error.contains(&format!("{deny} denied")), "{error}");
        assert!(
            error.contains("labby.service is still installed"),
            "{error}"
        );
        assert!(root.path().join(SERVICE_NAME).exists());
        assert!(!calls.iter().any(|call| call.ends_with(" labby.service")));
        let (outcome, _) = uninstall_recorded(root.path(), "", "").await;
        outcome.unwrap();
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn uninstall_reports_a_failed_step_without_naming_an_absent_service() {
    let root = tempfile::tempdir().unwrap();
    write_units(root.path(), &[WATCHDOG_TIMER_NAME]);
    let deny = "stop labby-watchdog.timer";
    let (outcome, calls) = uninstall_recorded(root.path(), "", deny).await;
    let error = outcome.unwrap_err().to_string();
    assert!(
        error.contains("uninstall stopped at labby-watchdog.timer; fix the cause"),
        "{error}"
    );
    assert!(!error.contains("still installed"), "{error}");
    assert!(root.path().join(WATCHDOG_TIMER_NAME).exists());
    assert!(!calls.iter().any(|call| call == "daemon-reload"));
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_accepts_unit_links_that_disable_already_removed() {
    use std::os::unix::process::ExitStatusExt as _;
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    write_units(elsewhere.path(), &ALL_UNITS);
    for unit in ALL_UNITS {
        std::os::unix::fs::symlink(elsewhere.path().join(unit), root.path().join(unit)).unwrap();
    }
    let outcome = uninstall_units_with(root.path(), |args| {
        if args[0] == "disable" {
            std::fs::remove_file(root.path().join(args.last().unwrap())).unwrap();
        }
        std::future::ready(Ok(CommandCapture {
            status: ExitStatus::from_raw(0),
            stdout: "inactive\n".into(),
            stderr: String::new(),
        }))
    })
    .await
    .unwrap();
    assert!(outcome.changed);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 4);
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_removes_masked_units_and_keeps_going_past_dangling_links() {
    let root = tempfile::tempdir().unwrap();
    write_units(root.path(), &[SERVICE_NAME]);
    std::os::unix::fs::symlink("/dev/null", root.path().join(WATCHDOG_TIMER_NAME)).unwrap();
    std::os::unix::fs::symlink("/absent/unit", root.path().join(WATCHDOG_SERVICE_NAME)).unwrap();
    let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
    assert_eq!(
        outcome.unwrap().message,
        "labby.service disabled and removed; also removed labby-watchdog.timer"
    );
    assert!(std::fs::symlink_metadata(root.path().join(WATCHDOG_TIMER_NAME)).is_err());
    assert!(
        !calls
            .iter()
            .any(|call| call.ends_with("labby-watchdog.service"))
    );
    assert!(!root.path().join(SERVICE_NAME).exists());
}

#[cfg(unix)]
#[test]
fn watchdog_probes_the_address_the_service_listens_on() {
    let probed = |unit: &str, env: &[(&str, &str)]| {
        let script = unit
            .lines()
            .find_map(|line| line.strip_prefix("ExecStart=/bin/sh -c '"))
            .and_then(|line| line.split_once("; /usr/bin/curl"))
            .unwrap()
            .0
            .replace("$$", "$");
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("{script}; printf %s \"$url\"")])
            .env_clear()
            .envs(env.iter().copied())
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    for (host, port, env, expected) in [
        ("127.0.0.1", 9321, vec![], "127.0.0.1:9321"),
        ("192.168.1.10", 8765, vec![], "192.168.1.10:8765"),
        ("0.0.0.0", 8765, vec![], "127.0.0.1:8765"),
        ("::", 8765, vec![], "127.0.0.1:8765"),
        ("[::]", 8765, vec![], "127.0.0.1:8765"),
        ("fd00::5", 8765, vec![], "[fd00::5]:8765"),
        ("[fd00::5]", 8765, vec![], "[fd00::5]:8765"),
        (
            "127.0.0.1",
            9321,
            vec![
                ("LABBY_MCP_HTTP_HOST", "192.168.1.10"),
                ("LABBY_MCP_HTTP_PORT", "9500"),
            ],
            "192.168.1.10:9500",
        ),
        (
            "192.168.1.10",
            9321,
            vec![("LABBY_MCP_HTTP_HOST", "$(id)")],
            "$(id):9321",
        ),
    ] {
        let unit = watchdog_service_text(host, port).unwrap();
        assert_eq!(probed(&unit, &env), format!("http://{expected}/ready"));
        if env.is_empty() {
            let mapped = probe_host(Some(host));
            assert_eq!(format!("{mapped}:{port}"), expected);
        }
    }
    for host in ["", "a b", "$(id)", "a'b", "a;b", "fe80::1%eth0", "a\nb"] {
        assert!(watchdog_service_text(host, 8765).is_err(), "{host:?}");
    }
}

#[test]
fn an_installed_watchdog_follows_the_configuration() {
    let units = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let service = units.path().join(WATCHDOG_SERVICE_NAME);
    let configure = |text: &str| std::fs::write(root.path().join("config.toml"), text).unwrap();
    configure("[mcp]\nport = 9321\n");
    let write = |requested| write_watchdog_units(units.path(), root.path(), requested);

    assert!(!write(false).unwrap(), "the watchdog stays opt-in");
    assert!(!service.exists());
    assert!(write(true).unwrap());
    assert!(
        std::fs::read_to_string(&service)
            .unwrap()
            .contains(":-9321}/ready")
    );
    assert!(!write(false).unwrap(), "nothing changed");
    configure("[mcp]\nport = 9400\nhost = \"192.168.1.10\"\n");
    assert!(write(false).unwrap());
    let text = std::fs::read_to_string(&service).unwrap();
    assert!(text.contains(":-9400}/ready") && text.contains(":-192.168.1.10}"));
    configure("[mcp]\nhost = \"$(id)\"\n");
    assert!(write(false).is_err());
    assert_eq!(std::fs::read_to_string(&service).unwrap(), text);
}

#[cfg(unix)]
#[test]
fn only_a_real_earlier_watchdog_record_is_handed_over() {
    use std::os::unix::fs::{MetadataExt as _, symlink};
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let record = state.join("watchdog");
    std::fs::create_dir(&state).unwrap();
    let owner = std::fs::metadata(&state).unwrap().uid();
    assert_eq!(earlier_watchdog_record(&state, owner), None);
    std::fs::create_dir(&record).unwrap();
    assert_eq!(earlier_watchdog_record(&state, owner), Some(record.clone()));
    assert_eq!(earlier_watchdog_record(&state, owner + 1), None);

    let linked_state = dir.path().join("linked");
    symlink(&state, &linked_state).unwrap();
    assert_eq!(earlier_watchdog_record(&linked_state, owner), None);
    std::fs::remove_dir(&record).unwrap();
    symlink(dir.path(), &record).unwrap();
    assert_eq!(earlier_watchdog_record(&state, owner), None);
}

#[test]
fn restoring_a_release_writes_only_its_own_units() {
    let root = tempfile::tempdir().unwrap();
    let journal = root.path().join("journal");
    let units = root.path().join("system");
    let dropins = units.join("labby.service.d");
    std::fs::create_dir_all(&dropins).unwrap();
    std::fs::write(dropins.join("10-prior.conf"), b"prior setting").unwrap();
    let snapshot = HostServiceSnapshot {
        unit: Some(b"prior unit".to_vec()),
        watchdog_service: Some(b"prior watchdog".to_vec()),
        watchdog_timer: None,
        watchdog_escalation: Some(b"prior escalation".to_vec()),
        active: CapturedActiveState::Active,
        enabled: CapturedUnitFileState::Enabled,
        watchdog_active: CapturedActiveState::Inactive,
        watchdog_enabled: CapturedUnitFileState::Disabled,
        dropins: DirectorySnapshot::capture(&dropins).unwrap(),
    };
    persist_full_recovery_journal(&journal, Some(b"prior binary"), &snapshot).unwrap();

    for name in [
        SERVICE_NAME,
        WATCHDOG_SERVICE_NAME,
        WATCHDOG_TIMER_NAME,
        WATCHDOG_ESCALATION_NAME,
        "other.service",
    ] {
        std::fs::write(units.join(name), b"current").unwrap();
    }
    std::fs::write(dropins.join("10-prior.conf"), b"current setting").unwrap();
    std::fs::write(dropins.join("20-added.conf"), b"added setting").unwrap();

    let (_, retained) = load_full_recovery_snapshot_at(&journal).unwrap();
    for restored in [&snapshot, &retained] {
        let mut failures = Vec::new();
        restored.restore_unit_files_at(&units, &mut failures);
        assert_eq!(failures, Vec::<String>::new());
        for (name, expected) in [
            (SERVICE_NAME, Some(b"prior unit".as_slice())),
            (WATCHDOG_SERVICE_NAME, Some(b"prior watchdog".as_slice())),
            (WATCHDOG_TIMER_NAME, None),
            (
                WATCHDOG_ESCALATION_NAME,
                Some(b"prior escalation".as_slice()),
            ),
            ("other.service", Some(b"current".as_slice())),
            (
                "labby.service.d/10-prior.conf",
                Some(b"current setting".as_slice()),
            ),
            (
                "labby.service.d/20-added.conf",
                Some(b"added setting".as_slice()),
            ),
        ] {
            assert_eq!(
                read_optional(&units.join(name)).unwrap().as_deref(),
                expected,
                "{name}"
            );
        }
    }
}

#[test]
fn release_rollback_reports_changed_dropins() {
    let dropins = |files: &[(&str, &str)]| DirectorySnapshot {
        existed: true,
        files: files
            .iter()
            .map(|(name, text)| (name.into(), text.as_bytes().to_vec()))
            .collect(),
    };
    let retained = dropins(&[("10-a.conf", "A"), ("20-b.conf", "B")]);
    for (current, changed) in [
        (dropins(&[("20-b.conf", "B"), ("10-a.conf", "A")]), false),
        (dropins(&[("10-a.conf", "A"), ("20-b.conf", "C")]), true),
        (dropins(&[("10-a.conf", "A")]), true),
    ] {
        let message = release_rollback_message(&retained, &current).unwrap();
        assert!(message.contains(".env, config.toml and service drop-ins were left"));
        assert_eq!(message.contains(SERVICE_DROPIN_DIR), changed);
    }
}

#[test]
fn retained_release_holds_no_service_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("journal");
    let snapshot = HostServiceSnapshot {
        unit: Some(b"prior unit".to_vec()),
        watchdog_service: None,
        watchdog_timer: None,
        watchdog_escalation: None,
        active: CapturedActiveState::Active,
        enabled: CapturedUnitFileState::Enabled,
        watchdog_active: CapturedActiveState::Inactive,
        watchdog_enabled: CapturedUnitFileState::Disabled,
        dropins: DirectorySnapshot {
            existed: false,
            files: Vec::new(),
        },
    };
    persist_full_recovery_journal(&journal, Some(b"prior binary"), &snapshot).unwrap();
    assert!(!journal.join("service.env").exists());
    assert!(!journal.join("env-backups.json").exists());

    // A release retained by an earlier Labby carries them. They are ignored.
    std::fs::write(journal.join("service.env"), b"TOKEN=earlier").unwrap();
    let manifest = std::fs::read_to_string(journal.join("full-manifest")).unwrap();
    // An earlier Labby reads an absent marker as an error, not as an
    // instruction to delete the live file.
    assert!(!manifest.contains("service_env_present"));
    std::fs::write(
        journal.join("full-manifest"),
        format!("{manifest}service_env_present=true\nservice_env_sha256=0\nenv_backups_sha256=0\n"),
    )
    .unwrap();
    let (retained, snapshot) = load_full_recovery_snapshot_at(&journal).unwrap();
    assert_eq!(retained.binary.as_deref(), Some(b"prior binary".as_slice()));
    assert_eq!(snapshot.unit.as_deref(), Some(b"prior unit".as_slice()));
}

#[test]
fn readiness_uses_the_address_the_service_listens_on() {
    for (env, toml, expected) in [
        ("", "", "127.0.0.1:8765"),
        (
            "LABBY_MCP_HTTP_HOST=192.168.1.10\n",
            "",
            "192.168.1.10:8765",
        ),
        (
            "",
            "[mcp]\nhost = \"192.168.1.10\"\nport = 9321\n",
            "192.168.1.10:9321",
        ),
        (
            "LABBY_MCP_HTTP_HOST=127.0.0.1\n",
            "[mcp]\nhost = \"192.168.1.10\"\n",
            "127.0.0.1:8765",
        ),
        ("LABBY_MCP_HTTP_HOST=0.0.0.0\n", "", "127.0.0.1:8765"),
        ("LABBY_MCP_HTTP_HOST=::\n", "", "127.0.0.1:8765"),
        ("LABBY_MCP_HTTP_HOST=::1\n", "", "[::1]:8765"),
        ("LABBY_MCP_HTTP_HOST=[fd00::5]\n", "", "[fd00::5]:8765"),
        ("LABBY_MCP_HTTP_HOST=gateway.lan\n", "", "gateway.lan:8765"),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".env"), env).unwrap();
        std::fs::write(root.path().join("config.toml"), toml).unwrap();
        let address = configured_local_address_at(root.path()).unwrap();
        assert_eq!(format!("{}:{}", address.host, address.port), expected);
    }
    for (env, toml) in [("LABBY_MCP_HTTP_HOST=\n", ""), ("", "[mcp]\nhost = \"\"\n")] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".env"), env).unwrap();
        std::fs::write(root.path().join("config.toml"), toml).unwrap();
        assert_eq!(
            configured_local_address_at(root.path()).unwrap_err().kind(),
            "invalid_param",
            "`labby serve` refuses an empty listen address"
        );
    }
}
