use std::os::unix::fs::symlink;

use super::*;

/// Every path under `root`, with what it holds and its mode.
fn all(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    let mut found = BTreeMap::new();
    let mut due = vec![root.to_path_buf()];
    while let Some(folder) = due.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.starts_with(root.join(FOLDER)) {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).unwrap();
            let holds = if metadata.is_symlink() {
                fs::read_link(&path)
                    .unwrap()
                    .into_os_string()
                    .into_encoded_bytes()
            } else if metadata.is_dir() {
                due.push(path.clone());
                Vec::new()
            } else {
                fs::read(&path).unwrap()
            };
            found.insert(path, (holds, metadata.mode()));
        }
    }
    found
}

fn write(path: PathBuf, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_file_is_copied_whole_whether_it_is_old_or_new() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("root");
    let text = "0123456789".repeat(100_000);
    for name in ["old.db", "new.db", "from-the-future.db"] {
        write(root.join(name), &text, 0o600);
    }
    let now = SystemTime::now();
    for (name, at) in [
        ("old.db", now - SETTLED * 2),
        ("from-the-future.db", now + SETTLED * 2),
    ] {
        let file = fs::File::options().write(true).open(root.join(name));
        file.unwrap().set_modified(at).unwrap();
    }
    take(&root, "one", &[]).unwrap();
    for at in 0..3 {
        let copy = fs::read(copy_of(&root.join(FOLDER), at)).unwrap();
        assert_eq!(copy, text.as_bytes());
    }
}

#[test]
fn whatever_the_new_version_did_is_undone() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("root");
    let outside = home.path().join("outside.db");
    write(root.join("a.db"), "old", 0o600);
    write(root.join("same.db"), "same", 0o600);
    write(root.join("deep/er/b.db"), "old b", 0o640);
    write(root.join("becomes-a-folder"), "file", 0o600);
    write(root.join("logs/a.log"), "old log", 0o600);
    write(outside.clone(), "old outside", 0o600);
    fs::create_dir(root.join("empty")).unwrap();
    symlink("a.db", root.join("link")).unwrap();
    symlink("nowhere", root.join("removed-link")).unwrap();
    let before = all(&root);

    let copied = take(&root, "one", std::slice::from_ref(&outside)).unwrap();
    assert_eq!((copied.files, copied.reused), (5, false));
    assert!(take(&root, "one", &[]).unwrap().reused);

    write(root.join("a.db"), "new", 0o644);
    fs::remove_dir_all(root.join("deep")).unwrap();
    fs::remove_dir(root.join("empty")).unwrap();
    write(root.join("a.db-wal"), "new wal", 0o600);
    write(root.join("new/folder/c.db"), "new", 0o600);
    fs::remove_file(root.join("becomes-a-folder")).unwrap();
    write(root.join("becomes-a-folder/d"), "d", 0o600);
    fs::remove_file(root.join("link")).unwrap();
    symlink("elsewhere", root.join("link")).unwrap();
    fs::remove_file(root.join("removed-link")).unwrap();
    write(outside.clone(), "new outside", 0o600);

    assert!(!put_back(&root, "two").unwrap());
    assert!(put_back(&root, "one").unwrap());
    assert_eq!(all(&root), before);
    assert_eq!(fs::read(&outside).unwrap(), b"old outside");
    assert!(put_back(&root, "one").unwrap());
    assert_eq!(all(&root), before);
}

#[test]
fn a_process_with_the_newer_database_open_cannot_reach_the_older_one() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root.join("a.db"), "old", 0o600);
    write(root.join("b"), "no database", 0o600);
    take(root, "one", &[]).unwrap();
    // Its changes are still in the log only.
    write(root.join("a.db-wal"), "new", 0o600);
    let mut open = fs::OpenOptions::new()
        .write(true)
        .open(root.join("a.db"))
        .unwrap();
    let untouched = fs::metadata(root.join("b")).unwrap().ino();
    put_back(root, "one").unwrap();
    open.write_all(b"new").unwrap();
    assert_eq!(fs::read(root.join("a.db")).unwrap(), b"old");
    assert_eq!(fs::metadata(root.join("b")).unwrap().ino(), untouched);
}

#[test]
fn a_file_in_place_of_a_folder_is_undone() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root.join("folder/a"), "a", 0o600);
    let before = all(root);
    take(root, "one", &[]).unwrap();
    fs::remove_dir_all(root.join("folder")).unwrap();
    write(root.join("folder"), "now a file", 0o600);
    put_back(root, "one").unwrap();
    assert_eq!(all(root), before);
}

#[test]
fn what_is_built_again_is_neither_copied_nor_put_back() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root.join("a.db"), "old", 0o600);
    write(root.join("logs/a.log"), "old", 0o600);
    write(root.join("labby.lock"), "old", 0o600);
    assert_eq!(take(root, "one", &[]).unwrap().files, 1);
    write(root.join("logs/a.log"), "new", 0o600);
    write(root.join("labby.lock"), "new", 0o600);
    assert!(put_back(root, "one").unwrap());
    assert_eq!(fs::read(root.join("logs/a.log")).unwrap(), b"new");
    assert_eq!(fs::read(root.join("labby.lock")).unwrap(), b"new");
}

#[test]
fn an_unfinished_copy_is_none_and_the_next_update_replaces_it() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root.join("a.db"), "old", 0o600);
    take(root, "one", &[]).unwrap();
    fs::remove_file(root.join(FOLDER).join(LIST)).unwrap();
    write(root.join("a.db"), "still used", 0o600);
    assert!(!put_back(root, "one").unwrap());
    take(root, "two", &[]).unwrap();
    write(root.join("a.db"), "new", 0o600);
    assert!(put_back(root, "two").unwrap());
    assert_eq!(fs::read(root.join("a.db")).unwrap(), b"still used");
}

#[test]
fn files_that_vanish_meanwhile_leave_no_gap() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["a", "b", "c", "d"] {
        write(root.join(name), name, 0o600);
    }
    let folder = root.join(FOLDER);
    let mut list = look(root, &[root.to_path_buf()]).unwrap();
    fs::create_dir_all(folder.join(FILES)).unwrap();
    let gone = list.files[1].from.clone();
    fs::remove_file(&gone).unwrap();
    copy_files(&folder, &mut list).unwrap();
    assert_eq!(list.files.len(), 3);
    for (at, file) in list.files.iter().enumerate() {
        let name = file.from.file_name().unwrap().to_string_lossy();
        assert_eq!(fs::read_to_string(copy_of(&folder, at)).unwrap(), name);
    }
}

#[test]
fn every_file_system_is_written_out_once() {
    let root = tempfile::tempdir().unwrap();
    write(root.path().join("a"), "a", 0o600);
    let file = root.path().join("a");
    // Another one that is there on every Linux.
    let paths = [root.path(), &file, Path::new("/proc")];
    assert_eq!(write_out(paths.into_iter()).unwrap(), 2);
}

#[test]
fn a_database_with_two_names_is_put_back_once() {
    let home = tempfile::tempdir().unwrap();
    let real = home.path().canonicalize().unwrap();
    let (root, folder, alias) = (real.join("root"), real.join("folder"), real.join("alias"));
    write(root.join("a"), "a", 0o600);
    write(folder.join("auth.db"), "old", 0o600);
    symlink(&folder, &alias).unwrap();
    symlink(&root, real.join("inside")).unwrap();
    let names = [
        "alias/auth.db",
        "alias/auth.db-wal",
        "folder/auth.db",
        "folder/auth.db-wal",
        "inside/a",
    ];
    let extra = names.map(|name| real.join(name));
    assert_eq!(
        each_once(&root, &extra).unwrap(),
        [
            root.clone(),
            folder.join("auth.db"),
            folder.join("auth.db-wal")
        ]
    );
    take(&root, "one", &extra).unwrap();
    write(folder.join("auth.db"), "new", 0o600);
    write(folder.join("auth.db-wal"), "new", 0o600);
    put_back(&root, "one").unwrap();
    assert_eq!(fs::read(alias.join("auth.db")).unwrap(), b"old");
    assert!(!folder.join("auth.db-wal").exists());
}

#[test]
fn what_lies_in_a_folder_that_could_not_be_read_is_left_alone() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("root");
    write(root.join("a.db"), "old", 0o600);
    take(&root, "one", &[]).unwrap();
    // As when the folder was there then and closed to Labby. A test that runs
    // as root can read every folder.
    let at = root.join(FOLDER).join(LIST);
    let mut list = read(&root.join(FOLDER)).unwrap().unwrap();
    list.unread.insert(root.join("closed"));
    fs::write(at, serde_json::to_vec(&list).unwrap()).unwrap();
    write(root.join("closed/deep/b.db"), "theirs", 0o600);
    symlink("b.db", root.join("closed/deep/link")).unwrap();
    fs::create_dir(root.join("closed/empty")).unwrap();
    let theirs = all(&root.join("closed"));
    write(root.join("closed-not/c.db"), "new", 0o600);

    assert!(put_back(&root, "one").unwrap());
    assert_eq!(all(&root.join("closed")), theirs);
    assert!(!root.join("closed-not").exists());
}
