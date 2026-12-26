use super::validation_failure_message;
use std::io::{Error, ErrorKind};

#[test]
fn absent_unreadable_and_invalid_config_have_distinct_diagnostics() {
    let cases = [
        (
            Error::from(ErrorKind::NotFound).into(),
            "config.toml is absent",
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
