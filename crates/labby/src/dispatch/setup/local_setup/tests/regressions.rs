use super::*;

#[cfg(unix)]
#[test]
fn a_root_that_serve_refuses_is_reported_and_never_created() {
    let home = PathBuf::from("/dev/labby-setup-check");
    for mode in [Mode::Check, Mode::Repair] {
        let report = run_for_paths(
            mode,
            home.clone(),
            home.join(".env"),
            home.join("access.db"),
        )
        .expect("report");
        let check = &report.checks[0];
        assert!(!check.ok);
        assert_eq!(check.severity, SetupSeverity::Blocking);
        let message = check.message.as_deref().expect("reason");
        assert!(
            message.contains("/dev/labby-setup-check/artifacts")
                && message.contains("system directory `/dev`"),
            "{message}"
        );
        assert!(!report.changed);
        assert!(!home.exists());
    }
}

#[test]
fn a_file_in_place_of_the_root_keeps_its_own_message() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("lab-home");
    fs::write(&home, "").expect("file");
    let check = check_lab_home(Mode::Repair, &home, &mut false).expect("lab_home check");
    assert_eq!(
        check.message.as_deref(),
        Some("path exists but is not a directory")
    );
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[cfg(unix)]
fn env_check(report: &SetupReport) -> &SetupCheck {
    report
        .checks
        .iter()
        .find(|check| check.name == "env_file")
        .expect("env_file check")
}

#[test]
#[cfg(unix)]
fn repair_creates_an_owner_only_env_file_in_an_open_home() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("lab-home");
    let env = home.join(".env");
    fs::create_dir_all(&home).expect("lab home");
    secure(&home, 0o755);
    let report = run_for_paths(
        Mode::Repair,
        home.clone(),
        env.clone(),
        home.join("access.db"),
    )
    .expect("repair report");
    assert!(report.changed);
    assert!(env_check(&report).ok);
    assert_eq!(mode_of(&env), 0o600);
}

#[test]
#[cfg(unix)]
fn an_env_file_open_to_other_users_is_an_advisory_failure() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("lab-home");
    let env = home.join(".env");
    fs::create_dir_all(&home).expect("lab home");
    fs::write(&env, "TOKEN=value\n").expect("env file");
    for run_mode in [Mode::Check, Mode::Repair] {
        for mode in [0o640, 0o620, 0o604, 0o602, 0o666] {
            secure(&env, mode);
            let report = run_for_paths(run_mode, home.clone(), env.clone(), home.join("access.db"))
                .expect("report");
            let check = env_check(&report);
            assert!(!check.ok, "{mode:o}");
            assert_eq!(check.severity, SetupSeverity::Advisory);
            let message = check.message.as_deref().expect("message");
            assert!(message.contains(&format!("{mode:04o}")), "{message}");
            assert!(message.contains("chmod 600"), "{message}");
            assert!(report.ok, "an open file must not block setup");
            assert!(report.advisory_failures.contains(&"env_file".to_string()));
            assert!(!report.changed);
            assert_eq!(mode_of(&env), mode, "the existing file keeps its mode");
        }
        for mode in [0o600, 0o400] {
            secure(&env, mode);
            let report = run_for_paths(run_mode, home.clone(), env.clone(), home.join("access.db"))
                .expect("report");
            assert!(env_check(&report).ok, "{mode:o}");
        }
    }
}
