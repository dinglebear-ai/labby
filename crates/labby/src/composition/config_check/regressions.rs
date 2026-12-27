use super::*;

#[cfg(unix)]
#[test]
fn installation_root_problems_name_the_directory_and_the_fix() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("home");
    assert_eq!(installation_root_problem(&root), None, "serve creates it");
    std::fs::create_dir(&root).unwrap();
    for (mode, refused) in [(0o700, false), (0o755, false), (0o775, true), (0o777, true)] {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        let problem = installation_root_problem(&root);
        assert_eq!(problem.is_some(), refused, "{mode:o}: {problem:?}");
        if let Some(problem) = problem {
            assert!(problem.fatal);
            assert!(
                problem.message.contains("chmod go-w"),
                "{}",
                problem.message
            );
        }
    }
    let system = installation_root_problem(Path::new("/etc/labby-missing")).unwrap();
    assert!(system.fatal);
    assert!(system.message.contains("`/etc`"), "{}", system.message);
}

#[cfg(feature = "gateway")]
#[test]
fn a_config_the_gateway_would_refuse_is_fatal() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    for (raw, expected) in [
        (
            "[[upstream]]\nname = \"fix\"\ncommand = \"/opt/x/my-mcp\"\n",
            "/opt/x/my-mcp",
        ),
        ("[[openapi.specs]]\nlabel = \"no-url\"\n", "base_url"),
    ] {
        std::fs::write(&path, raw).unwrap();
        let problems = check_config_candidates(std::slice::from_ref(&path));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].fatal);
        assert!(
            problems[0].message.contains(expected),
            "{}",
            problems[0].message
        );
    }
}

#[test]
fn retired_config_section_is_reported_non_fatal() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let raw = "[phoenix]\nenabled = true\n";
    std::fs::write(&path, raw).unwrap();

    let problems = check_config_candidates(std::slice::from_ref(&path));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].code, "config_key_ignored");
    assert!(!problems[0].fatal);
    assert_eq!(
        problems[0].message,
        "config.toml section `phoenix` was removed and is ignored"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
}
