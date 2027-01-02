#[path = "regressions.rs"]
mod regressions;

use super::*;

fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<std::ffi::OsString> + use<> {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect();
    move |name| {
        vars.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| std::ffi::OsString::from(value))
    }
}

/// The root selection is a contract every surface shares, so it is pinned
/// against literal expected paths rather than against `from_root`, which
/// would restate the implementation.
#[test]
fn resolve_with_selects_one_root_in_a_fixed_precedence() {
    let directory = tempfile::tempdir().unwrap();
    // Canonicalized once: the resolver canonicalizes its result, and on
    // macOS the system temporary directory is itself a symlink.
    let base = directory.path().canonicalize().unwrap();
    let instance = base.join("instance");
    let home = base.join("home");
    let profile = base.join("profile");
    let (instance, home, profile) = (
        instance.to_str().unwrap(),
        home.to_str().unwrap(),
        profile.to_str().unwrap(),
    );

    for (label, vars, expected) in [
        (
            "explicit LABBY_HOME wins",
            vec![
                ("LABBY_HOME", instance),
                ("HOME", home),
                ("USERPROFILE", profile),
            ],
            base.join("instance"),
        ),
        (
            "empty LABBY_HOME falls back to the user home",
            vec![("LABBY_HOME", ""), ("HOME", home)],
            base.join("home/.labby"),
        ),
        (
            "HOME precedes USERPROFILE",
            vec![("HOME", home), ("USERPROFILE", profile)],
            base.join("home/.labby"),
        ),
        (
            "USERPROFILE alone is the Windows fallback",
            vec![("USERPROFILE", profile)],
            base.join("profile/.labby"),
        ),
    ] {
        let resolved = InstallationPaths::resolve_with(lookup(&vars))
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(resolved.root(), expected, "{label}");
    }
}

#[test]
fn resolve_with_reports_a_missing_or_invalid_root() {
    assert!(matches!(
        InstallationPaths::resolve_with(lookup(&[])),
        Err(InstallationError::HomeUnavailable)
    ));
    assert!(matches!(
        InstallationPaths::resolve_with(lookup(&[("HOME", ""), ("USERPROFILE", "")])),
        Err(InstallationError::HomeUnavailable)
    ));
    assert!(matches!(
        InstallationPaths::resolve_with(lookup(&[
            ("LABBY_HOME", "relative/root"),
            ("HOME", "/Users/operator"),
        ])),
        Err(InstallationError::RelativeRoot(root)) if root == Path::new("relative/root")
    ));
}

#[cfg(unix)]
#[test]
fn resolve_with_rejects_a_symlinked_root() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let target = base.join("target");
    fs::create_dir(&target).unwrap();
    let link = base.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    assert!(matches!(
        InstallationPaths::resolve_with(lookup(&[("LABBY_HOME", link.to_str().unwrap())])),
        Err(InstallationError::InsecureRoot(root)) if root == link
    ));
}
