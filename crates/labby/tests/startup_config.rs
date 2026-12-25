use std::process::Command;

fn write_invalid_config(root: &std::path::Path, command: &str) {
    std::fs::create_dir_all(root).expect("create config root");
    std::fs::write(
        root.join("config.toml"),
        format!(
            r#"
[[upstream]]
name = "invalid-fixture"
command = "{command}"
"#
        ),
    )
    .expect("write invalid gateway config");
}

fn run_serve(labby_home: &std::path::Path, user_home: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env("LABBY_HOME", labby_home)
        .env("HOME", user_home)
        .env("LABBY_AUTH_MODE", "bearer")
        .env("LABBY_MCP_HTTP_TOKEN", "invalid-config-test-token")
        .output()
        .expect("run labby serve")
}

fn run_setup(labby_home: &std::path::Path, user_home: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_labby"))
        .args([
            "--json", "config", "proxy", "set", "--yes", "--auth", "bearer",
        ])
        .env("LABBY_HOME", labby_home)
        .env("HOME", user_home)
        .output()
        .expect("run labby config proxy set")
}

#[test]
fn labby_home_controls_config_secrets_and_durable_stores() {
    let labby_home = tempfile::tempdir().expect("labby home");
    let user_home = tempfile::tempdir().expect("user home");
    let legacy_home = user_home.path().join(".labby");

    let setup = run_setup(labby_home.path(), user_home.path());
    assert!(
        setup.status.success(),
        "setup must succeed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );
    for name in ["config.toml", ".env"] {
        assert!(
            labby_home.path().join(name).is_file(),
            "setup must create {name} under LABBY_HOME"
        );
        assert!(
            !legacy_home.join(name).exists(),
            "setup must not create {name} under HOME when LABBY_HOME is explicit"
        );
    }

    write_invalid_config(labby_home.path(), "/labby-home-command");
    write_invalid_config(&legacy_home, "/legacy-home-command");

    let output = run_serve(labby_home.path(), user_home.path());
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "invalid config must fail startup");
    assert!(
        stderr.contains("/labby-home-command"),
        "LABBY_HOME config must win over HOME: {stderr}"
    );
    assert!(!stderr.contains("/legacy-home-command"));
    for name in ["usage.db", "codemode_journal.db"] {
        assert!(
            labby_home.path().join(name).is_file(),
            "{name} must be created under LABBY_HOME"
        );
        assert!(
            !legacy_home.join(name).exists(),
            "{name} must not be created under HOME when LABBY_HOME is explicit"
        );
    }
}

#[test]
fn present_invalid_labby_home_never_falls_back_to_home_for_config_or_state() {
    let user_home = tempfile::tempdir().expect("user home");
    let legacy_home = user_home.path().join(".labby");
    write_invalid_config(&legacy_home, "/must-not-be-read");
    let output = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env("LABBY_HOME", "relative/is/invalid")
        .env("HOME", user_home.path())
        .output()
        .expect("run labby serve");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("absolute"), "unexpected error: {stderr}");
    assert!(!stderr.contains("/must-not-be-read"));
    assert!(!legacy_home.join("usage.db").exists());
    assert!(!legacy_home.join("codemode_journal.db").exists());
}

/// Starts a daemon that stops at its invalid upstream, after startup cleanup.
#[cfg(unix)]
#[test]
fn serve_removes_only_its_own_abandoned_temporary_files() {
    let labby_home = tempfile::tempdir().expect("labby home");
    let user_home = tempfile::tempdir().expect("user home");
    let root = labby_home.path();
    write_invalid_config(root, "/labby-home-command");
    let abandoned = root.join(".labby-tmp-AbC123");
    std::fs::write(&abandoned, "TOKEN=copy").expect("write abandoned file");
    let unattributed = root.join(".tmpAbC123");
    std::fs::write(&unattributed, "whose").expect("write unattributed file");
    let live_path = root.join(".labby-tmp-AbC124");
    std::fs::write(&live_path, "in progress").expect("write live file");
    let live = std::fs::File::open(&live_path).expect("open live file");
    live.lock().expect("lock live file");

    let output = run_serve(root, user_home.path());

    assert!(!output.status.success(), "invalid config must fail startup");
    assert!(!abandoned.exists(), "an ended write must be cleaned up");
    assert!(live_path.exists(), "a write in progress must be kept");
    assert!(
        unattributed.exists(),
        "a file of unknown origin must be kept"
    );
}
