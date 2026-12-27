#[cfg(unix)]
use super::*;

#[test]
#[cfg(unix)]
fn env_permissions_finding_reports_the_mode_of_the_file_that_holds_the_secrets() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().expect("tempdir");
    let env = root.path().join(".env");
    assert!(env_permissions_finding(&env).is_none(), "missing file");

    // The mode that counts is the target's, not the link's own 0777.
    let target = root.path().join("secrets");
    std::fs::write(&target, "TOKEN=value\n").expect("secrets");
    std::os::unix::fs::symlink(&target, &env).expect("symlink");
    for (mode, shared) in [(0o600, false), (0o400, false), (0o640, true), (0o602, true)] {
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).expect("chmod");
        let finding = env_permissions_finding(&env).expect("finding");
        assert_eq!(finding.check, "config:installation-root/.env:permissions");
        assert_eq!(
            matches!(finding.severity, Severity::Warn),
            shared,
            "{mode:o}"
        );
        assert_eq!(
            matches!(finding.severity, Severity::Ok),
            !shared,
            "{mode:o}"
        );
        assert_eq!(finding.message.contains(&format!("{mode:04o}")), shared);
    }

    std::fs::remove_file(&env).expect("remove link");
    std::fs::create_dir(&env).expect("directory");
    assert!(env_permissions_finding(&env).is_none(), "not a file");
}
