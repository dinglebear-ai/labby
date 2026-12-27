use super::*;
use std::io::Write as _;
use std::time::SystemTime;

fn put(directory: &Path, name: &str, content: &[u8], age: Duration) {
    let mut file = File::create(directory.join(name)).unwrap();
    file.write_all(content).unwrap();
    file.set_modified(SystemTime::now() - age).unwrap();
}

const NOW: Duration = Duration::ZERO;
const DAY: Duration = Duration::from_hours(25);

#[test]
fn a_live_write_is_kept_and_an_ended_one_is_removed() {
    let directory = tempfile::tempdir().unwrap();
    let mut live = new_in(directory.path()).unwrap();
    live.write_all(b"pending").unwrap();
    live.as_file()
        .set_modified(SystemTime::now() - DAY)
        .unwrap();
    assert_eq!(
        remove_abandoned(directory.path()).unwrap(),
        Cleanup::default()
    );
    // Closing the file without the usual removal is what a kill does.
    let (file, path) = live.keep().unwrap();
    assert_eq!(
        remove_abandoned(directory.path()).unwrap(),
        Cleanup::default()
    );
    drop(file);
    assert_eq!(remove_abandoned(directory.path()).unwrap().removed, 1);
    assert!(!path.exists());
}

#[test]
fn a_published_file_keeps_its_content_mode_and_no_lock() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("config.toml");
    let mut file = new_in(directory.path()).unwrap();
    file.write_all(b"saved").unwrap();
    file.persist(&target).unwrap();
    assert_eq!(
        remove_abandoned(directory.path()).unwrap(),
        Cleanup::default()
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"saved");
    let published = File::open(&target).unwrap();
    assert_eq!(
        published.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    published.try_lock().unwrap();
}

#[test]
fn a_file_with_no_proof_that_its_writer_ended_waits_a_day() {
    let directory = tempfile::tempdir().unwrap();
    let key = format!(".auth-jwt.pem.tmp-{}-0", "a-_Z".repeat(8));
    let names = [
        ".labby-tmp-empty1",
        ".codemode-catalog.json.AbC123",
        ".execution-loadouts.json.AbC123",
        ".restore-journal-01ARZ3NDEKTSV4RRFFQ69G5FAV.tmp",
        &key,
    ];
    for name in names {
        let content: &[u8] = if name == names[0] { b"" } else { b"x" };
        put(directory.path(), name, content, NOW);
    }
    assert_eq!(
        remove_abandoned(directory.path()).unwrap(),
        Cleanup::default()
    );
    for name in names {
        let file = File::options()
            .write(true)
            .open(directory.path().join(name))
            .unwrap();
        file.set_modified(SystemTime::now() - DAY).unwrap();
    }
    assert_eq!(
        remove_abandoned(directory.path()).unwrap().removed,
        names.len()
    );
}

#[test]
fn other_names_kinds_and_folders_are_left_alone() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let names = [
        "config.toml",
        "config.toml.last-good",
        "config.toml.bak.1.2",
        ".env",
        ".env.draft",
        ".env.tmpABC",
        ".labby-tmp-",
        ".labby-tmp-notes12",
        ".labby-tmp-ab-123",
        "labby-tmp-abc123",
        ".auth-jwt.pem.tmp-short-0",
        ".restore-journal-notes.tmp",
        ".tmp",
        ".tmpfiles",
        ".tmux.conf",
    ];
    for name in names {
        put(root, name, b"mine", DAY);
    }
    // A name Labby could have given, on something that is no plain file here.
    std::os::unix::fs::symlink(root.join("config.toml"), root.join(".labby-tmp-link01")).unwrap();
    std::fs::create_dir(root.join(".labby-tmp-dir001")).unwrap();
    std::fs::create_dir(root.join("cli-sessions")).unwrap();
    put(&root.join("cli-sessions"), ".labby-tmp-abc123", b"x", DAY);
    // The default name of the `tempfile` crate.
    put(root, ".tmpAbC123", b"whose", DAY);

    assert_eq!(
        remove_abandoned(root).unwrap(),
        Cleanup {
            unattributed: 1,
            ..Cleanup::default()
        }
    );
    assert_eq!(std::fs::read_dir(root).unwrap().count(), names.len() + 4);
    assert!(root.join("cli-sessions/.labby-tmp-abc123").exists());
    assert_eq!(std::fs::read(root.join("config.toml")).unwrap(), b"mine");
}
