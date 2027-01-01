use super::*;
use tempfile::tempdir;

#[test]
fn reject_symlink_accepts_regular_file() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("regular.txt");
    std::fs::write(&file, b"hi").unwrap();
    assert!(reject_symlink(&file).is_ok());
}

#[cfg(unix)]
#[test]
fn open_beneath_no_follow_refuses_links_and_escapes() {
    use std::io::Read as _;
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::write(root.join("a/b/file.txt"), b"inside").unwrap();
    std::fs::write(dir.path().join("secret.txt"), b"outside").unwrap();
    symlink(dir.path(), root.join("a/out")).unwrap();
    symlink(dir.path().join("secret.txt"), root.join("a/link.txt")).unwrap();
    symlink(&root, dir.path().join("root-link")).unwrap();

    let mut body = String::new();
    open_beneath_no_follow(&root, Path::new("a/b/file.txt"))
        .unwrap()
        .read_to_string(&mut body)
        .unwrap();
    assert_eq!(body, "inside");
    for refused in [
        "a/link.txt",
        "a/out/secret.txt",
        "../secret.txt",
        "a/../../secret.txt",
        "/etc/hostname",
        "",
    ] {
        assert!(
            open_beneath_no_follow(&root, Path::new(refused)).is_err(),
            "{refused}"
        );
    }
    assert!(
        open_beneath_no_follow(&dir.path().join("root-link"), Path::new("a/b/file.txt")).is_err()
    );
}

#[test]
fn rel_to_unix_string_joins_components_with_forward_slash() {
    // Multi-component relative path renders with `/` on every platform —
    // this is what keeps artifact keys stable across the Windows runner and
    // Linux. Build via `join` so the input uses the platform separator.
    let path = Path::new("skills").join("demo").join("SKILL.md");
    assert_eq!(rel_to_unix_string(&path), "skills/demo/SKILL.md");
}

#[cfg(unix)]
#[test]
fn rel_to_unix_string_preserves_backslash_in_unix_filename() {
    // On Unix a `\` is an ordinary filename byte, not a separator, so it must
    // survive as part of a single component rather than being rewritten.
    assert_eq!(
        rel_to_unix_string(Path::new(r"weird\name.txt")),
        r"weird\name.txt"
    );
}

#[test]
fn reject_symlink_accepts_directory() {
    let dir = tempdir().unwrap();
    assert!(reject_symlink(dir.path()).is_ok());
}

#[test]
fn symlink_path_check_accepts_canonical_root_and_missing_descendants() {
    let directory = tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let file = root.join("regular.txt");
    std::fs::write(&file, b"contents").unwrap();
    for path in [&root, &file, &root.join("new").join("nested.txt")] {
        reject_existing_symlinks_in_path(path).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn symlink_path_check_rejects_drive_relative_paths() {
    for path in [r"C:", r"C:relative\file.txt"] {
        assert_eq!(
            reject_existing_symlinks_in_path(Path::new(path))
                .unwrap_err()
                .kind(),
            "path_traversal"
        );
    }
}

#[cfg(windows)]
#[test]
fn symlink_path_checks_reject_windows_directory_junctions() {
    let directory = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let link = root.join("junction");
    let sentinel = outside.path().join("sentinel.txt");
    std::fs::write(&sentinel, b"unchanged").unwrap();
    let output = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(directory.path().join("junction"))
        .arg(outside.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "create test junction: {output:?}");

    let results = [
        reject_symlink(&link),
        reject_existing_symlinks_in_path(&link.join("new.txt")),
        reject_existing_symlink_ancestors(&root, &link.join("new.txt")),
    ];
    std::fs::remove_dir(&link).unwrap();
    for result in results {
        assert_eq!(result.unwrap_err().kind(), "symlink_rejected");
    }
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"unchanged");
}

#[test]
fn reject_symlink_rejects_missing_path() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("missing");
    let err = reject_symlink(&missing).unwrap_err();
    assert_eq!(err.kind(), "not_found");
}

#[cfg(unix)]
#[test]
fn reject_symlink_rejects_symlink() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("target.txt");
    std::fs::write(&target, b"hi").unwrap();
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let err = reject_symlink(&link).unwrap_err();
    assert_eq!(err.kind(), "symlink_rejected");
}

#[test]
fn reject_path_traversal_rejects_dotdot() {
    let err = reject_path_traversal("../escape").unwrap_err();
    // Canonical path-escape kind, shared with this module's
    // `canonicalize_and_reject_read_path` guard (see docs/dev/ERRORS.md).
    assert_eq!(err.kind(), "path_traversal");
}

#[test]
fn reject_path_traversal_accepts_relative_normal() {
    assert!(reject_path_traversal("sub/path.txt").is_ok());
}

// Unix-only: asserts unix-absolute operator paths (`/workspace`, `/home`,
// `/tmp`) are allowed. These are unix filesystem locations; the denylist
// logic itself is cross-platform.
#[cfg(unix)]
#[test]
fn system_path_check_allows_operator_workspace_paths() {
    assert!(canonicalize_and_reject_read_path(Path::new("/workspace")).is_ok());
    assert!(canonicalize_and_reject_read_path(Path::new("/home/stash-src")).is_ok());
    assert!(canonicalize_and_reject_read_path(Path::new("/tmp/stash-src")).is_ok());
}

/// Whether this account may look below `path`; only root can read `/root`.
#[cfg(unix)]
fn searchable(path: &str) -> bool {
    !std::fs::symlink_metadata(Path::new(path).join("labby-missing"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
}

#[cfg(unix)]
#[test]
fn store_root_accepts_the_usual_homes_for_persistent_state() {
    for root in [
        "/root/.labby/artifacts",
        "/mnt/user/appdata/labby/.labby/artifacts",
        "/var/lib/labby/artifacts",
        "/opt/labby/artifacts",
        "/srv/labby/artifacts",
        "/data/artifacts",
        "/config/labby/artifacts",
        "/home/someone/.labby/artifacts",
        "/var/home/someone/.labby/artifacts",
    ] {
        if root.starts_with("/root/") && !searchable("/root") {
            continue;
        }
        let resolved = resolve_store_root(Path::new(root));
        assert!(resolved.is_ok(), "{root}: {resolved:?}");
    }
}

#[cfg(unix)]
#[test]
fn store_root_resolves_links_and_redundant_separators() {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let actual = base.join("actual");
    std::fs::create_dir(&actual).unwrap();
    let link = base.join("link");
    std::os::unix::fs::symlink(&actual, &link).unwrap();
    for (root, expected) in [
        (format!("{}/", actual.display()), actual.clone()),
        (format!("{}//./new/", actual.display()), actual.join("new")),
        (
            format!("{}/new/artifacts", link.display()),
            actual.join("new/artifacts"),
        ),
    ] {
        assert_eq!(resolve_store_root(Path::new(&root)).unwrap(), expected);
    }
}

/// The policy for Labby's own store never loosens the one for paths that
/// callers name.
#[cfg(unix)]
#[test]
fn exports_refuse_the_shared_roots_a_store_may_live_below() {
    for root in ["/root", "/mnt", "/var", "/opt", "/srv", "/data", "/config"] {
        assert!(
            !searchable(root)
                || resolve_store_root(&Path::new(root).join("labby/artifacts")).is_ok()
        );
        assert!(
            reject_path_against_denylist(
                &Path::new(root).join("labby/artifacts"),
                Path::new(root),
                SENSITIVE_WRITE_PATH_DENYLIST,
            )
            .is_err(),
            "{root}"
        );
    }
}

#[cfg(unix)]
#[test]
fn store_root_refuses_system_and_shared_directories() {
    for root in [
        "/",
        "/etc",
        "/etc/labby",
        "/usr/local/labby",
        "/bin/x",
        "/boot/labby",
        "/dev/shm/x",
        "/proc/self/x",
        "/sys/x",
        "/run/labby",
        "/var/run/labby/artifacts",
        // Homes that are themselves directories the whole system shares.
        "/artifacts",
        "/home/artifacts",
        "/var/home/artifacts",
        "/var/artifacts",
        "/var/lib/artifacts",
        "/var/log/artifacts",
        "/opt/artifacts",
        "/srv/artifacts",
        "/mnt/artifacts",
        "/media/artifacts",
        "/var",
        "/root",
        "/mnt",
        "/opt",
        "/data",
        ".",
        "relative/labby",
        "/var/lib/../../etc/labby",
        "/labby-missing/../etc/labby",
    ] {
        // macOS keeps homes in `/Users`.
        if cfg!(target_os = "macos") && root == "/home/artifacts" {
            continue;
        }
        let error = resolve_store_root(Path::new(root)).unwrap_err();
        assert_eq!(error.kind(), "path_traversal", "{root}");
        assert!(error.to_string().contains(root), "{root}: {error}");
    }

    // A link is judged by where it leads, also for a store not created yet.
    let dir = tempdir().unwrap();
    let link = dir.path().join("state");
    std::os::unix::fs::symlink("/etc", &link).unwrap();
    assert!(resolve_store_root(&link).is_err());
    assert!(resolve_store_root(&link.join("labby/artifacts")).is_err());

    // What cannot be resolved is refused, never taken for a missing name.
    let dangling = dir.path().join("dangling");
    std::os::unix::fs::symlink("/etc/labby-missing", &dangling).unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    for root in [
        &dangling,
        &dangling.join("artifacts"),
        &file.join("artifacts"),
    ] {
        let error = resolve_store_root(root).unwrap_err().to_string();
        assert!(error.contains("cannot be resolved"), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn symlink_ancestor_check_rejects_redirected_parent() {
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let root = dir.path().join("out");
    std::fs::create_dir_all(&root).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();

    let err = reject_existing_symlink_ancestors(&root, &link.join("file.txt")).unwrap_err();
    assert_eq!(err.kind(), "symlink_rejected");
}

#[cfg(unix)]
#[test]
fn symlink_path_check_rejects_redirected_parent_before_root_exists() {
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();

    let err = reject_existing_symlinks_in_path(&link.join("out")).unwrap_err();
    assert_eq!(err.kind(), "symlink_rejected");
}
