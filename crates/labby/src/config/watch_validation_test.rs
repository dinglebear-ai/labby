use super::{WatchState, check_config, validation_failure_message};
use std::io::{Error, ErrorKind};

#[test]
fn missing_unreadable_and_invalid_config_have_distinct_diagnostics() {
    let cases = [
        (
            Error::from(ErrorKind::NotFound).into(),
            "config.toml is gone",
        ),
        (
            Error::from(ErrorKind::PermissionDenied).into(),
            "config.toml could not be read",
        ),
        (
            anyhow::anyhow!("synthetic invalid config"),
            "config.toml is invalid",
        ),
    ];
    for (error, reason) in cases {
        assert_eq!(
            validation_failure_message(&error),
            format!("{reason}; nothing was reloaded and the running config stays in force")
        );
    }
}

#[test]
fn an_optional_config_that_never_existed_does_not_block_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let env = dir.path().join(".env");
    let state = WatchState::new(&config, &env);
    assert!(!state.config_seen);
    check_config(&config, state.config_seen).unwrap();

    std::fs::write(&config, "[mcp]\nport = \"x\"\n").unwrap();
    assert!(check_config(&config, false).is_err(), "invalid");

    std::fs::write(&config, "[mcp]\nport = 9876\n").unwrap();
    let state = WatchState::new(&config, &env);
    check_config(&config, state.config_seen).unwrap();
    std::fs::remove_file(&config).unwrap();
    let error = check_config(&config, state.config_seen).unwrap_err();
    assert!(validation_failure_message(&error).starts_with("config.toml is gone"));
}
