use super::*;

#[test]
fn outcome_names_both_versions() {
    let mut outcome = UpdateOutcome {
        channel: crate::self_update::UpdateChannel::Dev,
        version: "latest".into(),
        release: None,
        previous_version: Some("3.0.0-dev.2".into()),
        installed_version: Some("3.0.0-dev.3".into()),
        install_dir: "/bin".into(),
        binary: "/bin/labby".into(),
        dry_run: false,
        installed: true,
    };
    assert_eq!(
        outcome_text(&outcome),
        "updated labby from 3.0.0-dev.2 to 3.0.0-dev.3: /bin/labby"
    );
    outcome.previous_version = outcome.installed_version.clone();
    assert_eq!(
        outcome_text(&outcome),
        "reinstalled labby 3.0.0-dev.3: /bin/labby"
    );
    outcome.previous_version = None;
    assert_eq!(
        outcome_text(&outcome),
        "installed labby 3.0.0-dev.3: /bin/labby"
    );
}
