use super::*;

#[test]
fn a_usable_chosen_installation_keeps_its_own_log() {
    let temp = tempfile::tempdir().unwrap();
    let home = Path::new("made-up-home");
    let chosen = InstallationPaths::from_root(temp.path().join("chosen")).unwrap();
    let default = || default_log_dir_from(Some(&chosen), Some(home), temp.path());
    let shared = home.join(".local/share/labby/logs");
    assert_eq!(default(), shared, "missing");

    chosen.prepare_root().unwrap();
    assert_eq!(default(), chosen.root().join("logs"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(chosen.root(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(default(), shared, "refused");
    }
}

#[test]
fn a_missing_or_empty_home_uses_the_temporary_directory() {
    let temp = Path::new("made-up-temp");
    for home in [None, Some(Path::new(""))] {
        assert_eq!(
            default_log_dir_from(None, home, temp),
            temp.join("labby").join("logs")
        );
    }
}
