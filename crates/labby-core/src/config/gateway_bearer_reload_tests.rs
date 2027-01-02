#[test]
fn dotenv_bearer_reload_preserves_external_env_authority() {
    #[cfg(target_os = "macos")]
    let dir = tempfile::tempdir_in("/private/tmp").unwrap();
    #[cfg(not(target_os = "macos"))]
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    std::fs::write(&path, "LABBY_DOTENV_RELOAD_MANAGED=original-file\nLABBY_DOTENV_RELOAD_EXTERNAL=ignored-file\nLABBY_PUBLIC_URL=https://old.example.ts.net:8443\nLABBY_DOTENV_PRELOADED=same\n").unwrap();
    // A subprocess exercises the real startup loader without modifying the
    // environment of ordinary cargo-test threads or other test managers.
    let external_name = if cfg!(windows) {
        "Labby_Dotenv_Reload_External"
    } else {
        "LABBY_DOTENV_RELOAD_EXTERNAL"
    };
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "config::gateway_bearer_reload_tests::startup_dotenv_reload_child",
            "--ignored",
            "--nocapture",
        ])
        .env("LABBY_HOME", dir.path())
        .env(external_name, "external-authority")
        .env("LABBY_DOTENV_PRELOADED", "same")
        .env_remove("LABBY_DOTENV_RELOAD_MANAGED")
        .env_remove("LABBY_PUBLIC_URL")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated startup regression failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "child fixture must actually execute"
    );
}

#[test]
#[ignore = "subprocess fixture for dotenv_bearer_reload_preserves_external_env_authority"]
fn startup_dotenv_reload_child() {
    super::load_dotenv().unwrap();
    assert!(super::env_key_set_outside_dotenv(
        "LABBY_DOTENV_RELOAD_EXTERNAL"
    ));
    assert!(!super::env_key_set_outside_dotenv(
        "LABBY_DOTENV_RELOAD_MANAGED"
    ));
    // As with systemd's `EnvironmentFile=`: set before, and to the same.
    assert!(super::env_key_set_outside_dotenv("LABBY_DOTENV_PRELOADED"));
    assert!(!super::env_key_overrides_dotenv("LABBY_DOTENV_PRELOADED"));
    assert!(super::env_key_overrides_dotenv(
        "LABBY_DOTENV_RELOAD_EXTERNAL"
    ));
    assert_eq!(
        labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_MANAGED")
            .as_deref(),
        Some("original-file")
    );
    let path = super::dotenv_path().unwrap();
    std::fs::write(&path, "LABBY_DOTENV_RELOAD_MANAGED=replacement-file\nLABBY_DOTENV_RELOAD_EXTERNAL=replacement-file\nLABBY_PUBLIC_URL=https://new.example.ts.net\n").unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args([
        "--exact",
        "config::gateway_bearer_reload_tests::fresh_child_reloads_file_environment",
        "--ignored",
        "--nocapture",
    ]);
    super::remove_dotenv_from_child_environment(&mut command);
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    assert_eq!(
        std::env::var("LABBY_DOTENV_RELOAD_MANAGED").unwrap(),
        "original-file"
    );
    assert_eq!(
        labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_MANAGED")
            .as_deref(),
        Some("replacement-file"),
        "initial dotenv process snapshot must not mask changed installation credentials"
    );
    assert_eq!(
        labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_EXTERNAL")
            .as_deref(),
        Some("external-authority")
    );
    std::fs::write(&path, "LABBY_DOTENV_RELOAD_EXTERNAL=replacement-file\n").unwrap();
    assert!(
        labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_MANAGED")
            .is_none(),
        "deleting a file-managed key must not resurrect its startup snapshot"
    );
}

#[test]
#[ignore = "subprocess fixture for startup_dotenv_reload_child"]
fn fresh_child_reloads_file_environment() {
    assert!(std::env::var_os("LABBY_DOTENV_RELOAD_MANAGED").is_none());
    assert!(std::env::var_os("LABBY_PUBLIC_URL").is_none());
    super::load_dotenv().unwrap();
    assert_eq!(
        std::env::var("LABBY_PUBLIC_URL").unwrap(),
        "https://new.example.ts.net"
    );
    assert_eq!(
        std::env::var("LABBY_DOTENV_RELOAD_MANAGED").unwrap(),
        "replacement-file"
    );
    assert_eq!(
        std::env::var("LABBY_DOTENV_RELOAD_EXTERNAL").unwrap(),
        "external-authority"
    );
}
