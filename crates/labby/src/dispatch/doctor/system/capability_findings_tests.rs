//! Findings of the capability checks that share a check id.
use super::{Finding, Severity, merge_capability_findings};

fn finding(check: &str, message: &str) -> Finding {
    Finding {
        service: "lab".into(),
        check: check.into(),
        severity: Severity::Warn,
        message: message.into(),
    }
}

#[test]
fn every_ignored_setting_is_reported_and_a_recorded_failure_replaces_its_prediction() {
    let merged = merge_capability_findings(
        vec![
            finding("capability:unknown_key", "`first` is ignored"),
            finding("capability:unknown_key", "`second` is ignored"),
            finding("capability:artifacts", "would not start"),
        ],
        vec![finding("capability:artifacts", "did not start")],
    );
    let read: Vec<_> = merged
        .iter()
        .map(|finding| (finding.check.as_str(), finding.message.as_str()))
        .collect();
    assert_eq!(
        read,
        [
            ("capability:artifacts", "did not start"),
            ("capability:unknown_key", "`first` is ignored"),
            ("capability:unknown_key", "`second` is ignored"),
        ]
    );
}

/// Two misplaced settings in a real file, read as `labby doctor` reads it.
#[test]
fn a_file_with_two_ignored_settings_gives_two_findings() {
    const HOME: &str = "LABBY_IGNORED_SETTINGS_TEST_CHILD";
    if std::env::var_os(HOME).is_none() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "[gateway]\nupstream_request_timeout_ms = 300000\nupstream_relay_timeout_ms = 300000\n",
        )
        .unwrap();
        let name = "dispatch::doctor::system::capability_findings_tests::a_file_with_two_ignored_settings_gives_two_findings";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("HOME", home.path())
            .env("LABBY_HOME", home.path())
            .env(HOME, "1")
            .current_dir(home.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let findings = super::run_capability_checks();
    for setting in ["upstream_request_timeout_ms", "upstream_relay_timeout_ms"] {
        assert!(
            findings
                .iter()
                .any(|finding| finding.message.contains(setting)),
            "{setting} in {findings:?}"
        );
    }
}
