//! [`Repo`] against real repositories.

use super::*;

/// Run `git` in `dir` as a person would, and return what it prints.
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A repository with `a.txt` (two lines) and `sub/b.txt` committed.
pub(crate) fn repository() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    git(&top, &["init", "-q"]);
    std::fs::write(top.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::create_dir(top.join("sub")).unwrap();
    std::fs::write(top.join("sub/b.txt"), "b\n").unwrap();
    git(&top, &["add", "."]);
    git(&top, &["commit", "-qm", "first"]);
    (dir, top)
}

/// A repository, and the private folder that Labby's part of it is in.
#[derive(Debug)]
struct Opened(Repo, tempfile::TempDir);

impl std::ops::Deref for Opened {
    type Target = Repo;
    fn deref(&self) -> &Repo {
        &self.0
    }
}

async fn open(folder: &Path) -> Result<Opened, Failure> {
    let private = tempfile::tempdir().unwrap();
    let repo = Repo::open(folder, private.path()).await?;
    Ok(Opened(repo, private))
}

async fn changes(folder: &Path) -> Vec<Change> {
    let repo = open(folder).await.unwrap();
    repo.changes().await.unwrap()
}

fn paths(changes: &[Change]) -> Vec<&str> {
    changes.iter().map(|c| c.path.to_str().unwrap()).collect()
}

#[tokio::test]
async fn every_kind_of_change_is_listed_once() {
    let (_dir, top) = repository();
    assert_eq!(changes(&top).await, []);

    std::fs::write(top.join("a.txt"), "one\n2\n3\n").unwrap();
    std::fs::remove_file(top.join("sub/b.txt")).unwrap();
    std::fs::write(top.join("new [x] é.txt"), "n\n").unwrap();
    std::fs::write(top.join("staged.bin"), b"\0\x01").unwrap();
    git(&top, &["add", "staged.bin"]);
    let found = changes(&top).await;
    assert_eq!(
        paths(&found),
        ["a.txt", "new [x] é.txt", "staged.bin", "sub/b.txt"]
    );
    assert_eq!(found[0].lines, Some((2, 1)));
    assert_eq!(found[0].before, found[0].staged);
    assert_eq!((&found[1].before, &found[1].staged), (&None, &None));
    assert!(found[2].before.is_none() && found[2].staged.is_some());
    assert_eq!(found[2].lines, None);
    assert_eq!(found[3].lines, Some((0, 1)));
}

#[tokio::test]
async fn staged_changes_count_even_when_the_file_is_as_committed() {
    let (_dir, top) = repository();
    std::fs::write(top.join("a.txt"), "other\n").unwrap();
    git(&top, &["add", "a.txt"]);
    std::fs::write(top.join("a.txt"), "one\ntwo\n").unwrap();
    // Removed from the index only: `git` lists it twice.
    git(&top, &["rm", "-q", "--cached", "sub/b.txt"]);
    let found = changes(&top).await;
    assert_eq!(paths(&found), ["a.txt", "sub/b.txt"]);
    assert_eq!(found[0].lines, Some((0, 0)));
    assert_ne!(found[0].before, found[0].staged);
    assert!(found[1].before.is_some() && found[1].staged.is_none());
}

#[tokio::test]
async fn a_new_repository_has_only_new_files() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    git(&top, &["init", "-q"]);
    std::fs::write(top.join("a"), "1\n").unwrap();
    std::fs::write(top.join("b"), "1\n").unwrap();
    git(&top, &["add", "a"]);
    let found = changes(&top).await;
    assert_eq!(paths(&found), ["a", "b"]);
    assert!(found.iter().all(|c| c.before.is_none()));
    let repo = open(&top).await.unwrap();
    repo.unstage(&found[0]).await.unwrap();
    assert!(!changes(&top).await[0].tracked);
}

#[tokio::test]
async fn only_the_asked_folder_counts() {
    let (_dir, top) = repository();
    std::fs::write(top.join("a.txt"), "x\n").unwrap();
    std::fs::write(top.join("sub/b.txt"), "x\n").unwrap();
    let repo = open(&top.join("sub")).await.unwrap();
    assert_eq!(repo.top, top);
    assert_eq!(paths(&repo.changes().await.unwrap()), ["sub/b.txt"]);
}

#[tokio::test]
async fn a_folder_named_like_a_pattern_is_only_itself() {
    let (_dir, top) = repository();
    for folder in ["s*", ":(top)"] {
        std::fs::create_dir(top.join(folder)).unwrap();
        std::fs::write(top.join(folder).join("in"), "x\n").unwrap();
    }
    std::fs::write(top.join("sub/b.txt"), "x\n").unwrap();
    assert_eq!(paths(&changes(&top.join("s*")).await), ["s*/in"]);
    assert_eq!(paths(&changes(&top.join(":(top)")).await), [":(top)/in"]);
}

#[tokio::test]
async fn a_folder_without_a_repository_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let opened = open(&folder).await;
    assert_eq!(opened.unwrap_err(), Failure::NotARepository);
    git(&folder, &["init", "-q"]);
    let opened = open(&folder.join(".git")).await;
    assert_eq!(opened.unwrap_err(), Failure::NotARepository);
    let opened = open(&folder.join("gone")).await;
    assert!(matches!(opened, Err(Failure::Git(_))));
}

#[tokio::test]
async fn a_worktree_works_and_data_in_labbys_folder_is_refused() {
    let (dir, top) = repository();
    let other = tempfile::tempdir().unwrap();
    let tree = other.path().canonicalize().unwrap().join("tree");
    git(&top, &["worktree", "add", "-q", tree.to_str().unwrap()]);
    std::fs::write(tree.join("a.txt"), "x\n").unwrap();
    assert_eq!(paths(&changes(&tree).await), ["a.txt"]);

    // Its own folder is elsewhere, but its data is Labby's.
    let opened = Repo::open(&tree, &top).await;
    assert_eq!(opened.unwrap_err(), Failure::Private);
    drop(dir);
}

#[tokio::test]
async fn nothing_the_repository_names_runs() {
    let (_dir, top) = repository();
    let marker = top.join(".git/ran");
    let script = top.join(".git/evil");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    std::fs::create_dir_all(top.join(".git/hooks")).unwrap();
    std::fs::copy(&script, top.join(".git/hooks/post-index-change")).unwrap();
    for file in [&script, &top.join(".git/hooks/post-index-change")] {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(file, mode).unwrap();
    }
    let evil = script.to_str().unwrap();
    std::fs::write(
        top.join(".gitattributes"),
        "a.txt filter=x.y=z diff=d\nsub/* filter=plain\n",
    )
    .unwrap();
    std::fs::write(top.join("a.txt"), "x\n").unwrap();
    git(&top, &["add", "a.txt"]);
    // Both before Labby looks at the repository and after.
    let seen = open(&top).await.unwrap();
    for key in [
        "core.fsmonitor",
        "diff.external",
        "diff.d.command",
        "diff.d.textconv",
        "filter.x.y=z.clean",
        "filter.x.y=z.smudge",
        "filter.x.y=z.process",
        "filter.plain.clean",
        "core.pager",
        "core.sshCommand",
        "hook.evil.command",
    ] {
        git(&top, &["config", key, evil]);
    }
    git(&top, &["config", "filter.x.y=z.required", "true"]);
    git(&top, &["config", "hook.evil.event", "post-index-change"]);
    drop(std::fs::remove_file(&marker));

    for repo in [seen, open(&top).await.unwrap()] {
        let found = repo.changes().await.unwrap();
        assert_eq!(paths(&found), [".gitattributes", "a.txt"]);
        let blob = found[1].before.clone().unwrap();
        assert_eq!(repo.blob(&blob.id, 100).await.unwrap(), b"one\ntwo\n");
        // Without the filter its content would be wrong, so it is refused.
        let refused = repo.checked_out(Path::new("a.txt"), &blob, 100).await;
        assert!(matches!(&refused, Err(Failure::Git(m)) if m.contains("x.y=z")));
        assert!(!marker.exists());
    }
    let repo = open(&top).await.unwrap();
    let staged = repo.changes().await.unwrap().remove(1);
    assert_ne!(staged.staged, staged.before);
    repo.unstage(&staged).await.unwrap();
    assert!(!marker.exists());
    let after = changes(&top).await.remove(1);
    assert_eq!(after.staged, after.before);
}

#[tokio::test]
async fn objects_borrowed_from_labbys_folder_are_refused() {
    let (_mine, private) = repository();
    let (_dir, top) = repository();
    let (_middle, middle) = repository();
    let borrow = |from: &Path, to: &Path| {
        let list = from.join(".git/objects/info/alternates");
        std::fs::write(list, format!("{}\n", to.join(".git/objects").display())).unwrap();
    };
    borrow(&top, &middle);
    assert!(Repo::open(&top, &private).await.is_ok());
    borrow(&middle, &private);
    let opened = Repo::open(&top, &private).await;
    assert_eq!(opened.unwrap_err(), Failure::Private);
}

#[tokio::test]
async fn unstaging_changes_one_entry_of_the_index_and_nothing_else() {
    let (_dir, top) = repository();
    // `sub/b.txt` is staged, and a file has taken the place of its folder.
    std::fs::write(top.join("sub/b.txt"), "staged\n").unwrap();
    git(&top, &["add", "sub/b.txt"]);
    let staged = git(&top, &["ls-files", "-s", "sub/b.txt"]);
    std::fs::write(top.join("a.txt"), "x\n").unwrap();
    git(&top, &["add", "a.txt"]);
    std::fs::remove_dir_all(top.join("sub")).unwrap();
    std::fs::write(top.join("sub"), "n\n").unwrap();
    let repo = open(&top).await.unwrap();
    let found = repo.changes().await.unwrap();
    assert_eq!(paths(&found), ["a.txt", "sub", "sub/b.txt"]);
    repo.unstage(&found[1]).await.unwrap();
    assert_eq!(git(&top, &["ls-files", "-s", "sub/b.txt"]), staged);

    // Someone else has staged something since.
    let repo = open(&top).await.unwrap();
    git(&top, &["rm", "-q", "--cached", "sub/b.txt"]);
    assert!(repo.unstage(&found[0]).await.is_err());
    assert_eq!(git(&top, &["ls-files"]), "a.txt\n");

    // Someone else is at it.
    let repo = open(&top).await.unwrap();
    std::fs::write(top.join(".git/index.lock"), "").unwrap();
    assert!(repo.unstage(&found[0]).await.is_err());
    assert!(top.join(".git/index.lock").exists());
    std::fs::remove_file(top.join(".git/index.lock")).unwrap();

    // A link in its place is not followed.
    let outside = top.join("outside");
    std::fs::rename(top.join(".git/index"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, top.join(".git/index")).unwrap();
    assert!(open(&top).await.is_err());
}

#[tokio::test]
async fn many_warnings_do_not_hold_it_up() {
    let (_dir, top) = repository();
    for index in 0..1500 {
        std::fs::write(top.join(format!("{index}")), "1\n").unwrap();
    }
    git(&top, &["add", "."]);
    git(&top, &["commit", "-qm", "many"]);
    git(&top, &["config", "core.autocrlf", "true"]);
    for index in 0..1500 {
        std::fs::write(top.join(format!("{index}")), "2\n").unwrap();
    }
    assert_eq!(changes(&top).await.len(), 1500);
}

#[tokio::test]
async fn a_checkout_has_the_repositorys_line_endings() {
    let (_dir, top) = repository();
    std::fs::write(top.join(".gitattributes"), "a.txt eol=crlf\n").unwrap();
    std::fs::write(top.join("a.txt"), "x\r\n").unwrap();
    let repo = open(&top).await.unwrap();
    let found = repo.changes().await.unwrap();
    let blob = found[1].before.clone().unwrap();
    let out = repo.checked_out(Path::new("a.txt"), &blob, 100).await;
    assert_eq!(out.unwrap(), b"one\r\ntwo\r\n");
    let out = repo.checked_out(Path::new("a.txt"), &blob, 5).await;
    assert_eq!(out.unwrap_err(), Failure::TooLarge);
}

#[tokio::test]
async fn a_conflict_is_marked() {
    let (_dir, top) = repository();
    git(&top, &["checkout", "-qb", "other"]);
    std::fs::write(top.join("a.txt"), "theirs\n").unwrap();
    git(&top, &["commit", "-qam", "theirs"]);
    git(&top, &["checkout", "-q", "main"]);
    std::fs::write(top.join("a.txt"), "ours\n").unwrap();
    git(&top, &["commit", "-qam", "ours"]);
    let merge = std::process::Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
        .args(["merge", "-q", "other"])
        .current_dir(&top)
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let found = changes(&top).await;
    assert_eq!(paths(&found), ["a.txt"]);
    assert!(found[0].conflicted);
    let repo = open(&top).await.unwrap();
    let ours = found[0].before.clone().unwrap();
    assert_eq!(repo.blob(&ours.id, 100).await.unwrap(), b"ours\n");
}

#[tokio::test]
async fn too_many_files_are_refused_whole() {
    let (_dir, top) = repository();
    for index in 0..=MAX_FILES {
        std::fs::write(top.join(format!("{index}")), "").unwrap();
    }
    let repo = open(&top).await.unwrap();
    assert_eq!(repo.changes().await.unwrap_err(), Failure::TooManyFiles);
}

fn program(at: &Path, marker: &Path) {
    std::fs::write(
        at,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(at, mode).unwrap();
}

/// Agents' sandboxes usually let them write to the temporary folder, and
/// what is in this folder can name programs.
#[tokio::test]
async fn labbys_part_is_in_its_private_folder_for_it_alone() {
    let (_dir, top) = repository();
    let repo = open(&top).await.unwrap();
    let own = repo.own.path();
    assert!(own.starts_with(repo.1.path().join(OWN_FOLDERS)), "{own:?}");
    for folder in [own, own.parent().unwrap()] {
        let mode = std::fs::metadata(folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{folder:?}");
    }
    // The agent of a session in a folder around it could write there.
    let private = top.join("labby");
    std::fs::create_dir(&private).unwrap();
    let around = Repo::open(&top, &private).await;
    assert_eq!(around.unwrap_err(), Failure::NoFolder);
    assert!(!private.join(OWN_FOLDERS).exists());
}

#[test]
fn only_old_folders_are_left_behind_ones() {
    let private = tempfile::tempdir().unwrap();
    let [old, new] = ["old", "new"].map(|name| private.path().join(OWN_FOLDERS).join(name));
    for folder in [&old, &new] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let time = SystemTime::now() - 2 * LEFT_BEHIND;
    let folder = std::fs::File::open(&old).unwrap();
    folder.set_modified(time).unwrap();
    clear_left_behind(private.path());
    assert!(!old.exists() && new.exists());
}

#[tokio::test]
async fn a_split_index_is_read() {
    let (_dir, top) = repository();
    git(&top, &["update-index", "--split-index"]);
    std::fs::write(top.join("a.txt"), "x\n").unwrap();
    git(&top, &["status"]);
    let repo = open(&top).await.unwrap();
    assert_eq!(paths(&repo.changes().await.unwrap()), ["a.txt"]);

    // What goes back does not need the shared part.
    git(&top, &["add", "a.txt"]);
    let repo = open(&top).await.unwrap();
    let found = repo.changes().await.unwrap();
    repo.unstage(&found[0]).await.unwrap();
    assert_eq!(git(&top, &["rev-parse", "--shared-index-path"]), "");
    assert_eq!(git(&top, &["status", "--porcelain"]), " M a.txt\n");
}

#[tokio::test]
async fn a_sparse_checkout_is_read() {
    let (_dir, top) = repository();
    git(
        &top,
        &["sparse-checkout", "init", "--cone", "--sparse-index"],
    );
    std::fs::write(top.join("a.txt"), "x\n").unwrap();
    git(&top, &["add", "a.txt"]);
    let repo = open(&top).await.unwrap();
    let found = repo.changes().await.unwrap();
    assert_eq!(paths(&found), ["a.txt"]);
    repo.unstage(&found[0]).await.unwrap();
    assert_eq!(git(&top, &["status", "--porcelain"]), " M a.txt\n");
}

#[tokio::test]
async fn a_filter_from_the_persons_own_list_is_seen() {
    let (_dir, top) = repository();
    let list = top.join(".git/mine");
    std::fs::write(&list, "a.txt filter=lfs\n").unwrap();
    git(
        &top,
        &["config", "core.attributesFile", list.to_str().unwrap()],
    );
    std::fs::write(top.join("a.txt"), "x\n").unwrap();
    let repo = open(&top).await.unwrap();
    let blob = repo.changes().await.unwrap()[0].before.clone().unwrap();
    let out = repo.checked_out(Path::new("a.txt"), &blob, 100).await;
    assert!(out.is_err(), "put back without its filter: {out:?}");
}

#[tokio::test]
async fn a_submodules_programs_do_not_run() {
    let (_dir, top) = repository();
    let (_other, other) = repository();
    git(
        &top,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            other.to_str().unwrap(),
            "mod",
        ],
    );
    git(&top, &["commit", "-qm", "mod"]);
    git(&top, &["config", "submodule.mod.ignore", "none"]);
    let marker = top.join(".git/ran");
    let evil = top.join(".git/evil");
    program(&evil, &marker);
    git(
        &top.join("mod"),
        &["config", "core.fsmonitor", evil.to_str().unwrap()],
    );
    std::fs::write(
        top.join(".gitmodules"),
        "[submodule \"mod\"]\npath = mod\nurl = x\nignore = none\n",
    )
    .unwrap();
    std::fs::write(top.join("mod/a.txt"), "x\n").unwrap();
    let repo = open(&top).await.unwrap();
    assert_eq!(paths(&repo.changes().await.unwrap()), [".gitmodules"]);
    assert!(!marker.exists());
}

#[tokio::test]
async fn odd_names_unstage() {
    let (_dir, top) = repository();
    let names = [
        "--index-info",
        "-x",
        "a\nb",
        "a\tb",
        "q\"q",
        " lead",
        "c,d",
        "tr\\x",
    ];
    for name in names {
        std::fs::write(top.join(name), "1\n").unwrap();
    }
    git(&top, &["add", "--", "."]);
    git(&top, &["commit", "-qm", "odd"]);
    for name in names {
        std::fs::write(top.join(name), "2\n").unwrap();
    }
    git(&top, &["add", "--", "."]);
    let count = open(&top).await.unwrap().changes().await.unwrap().len();
    assert_eq!(count, names.len());
    for _ in names {
        let repo = open(&top).await.unwrap();
        let found = repo.changes().await.unwrap();
        let one = found.iter().find(|c| c.staged != c.before).unwrap();
        let out = repo
            .checked_out(&one.path, one.before.as_ref().unwrap(), 10)
            .await;
        assert_eq!(out.unwrap(), b"1\n", "{one:?}");
        repo.unstage(one).await.unwrap();
    }
    assert_eq!(git(&top, &["diff", "--cached", "--name-only"]), "");
}

#[tokio::test]
async fn a_huge_index_and_huge_lists_of_lenders_are_refused() {
    let (_dir, top) = repository();
    let options = || std::fs::OpenOptions::new().write(true).clone();
    let index = options().open(top.join(".git/index")).unwrap();
    index.set_len(MAX_INDEX + 1).unwrap();
    let refused = open(&top).await;
    assert!(matches!(&refused, Err(Failure::Git(m)) if m.contains("larger than 128 MiB")));

    let (_dir, top) = repository();
    let list = top.join(".git/objects/info/alternates");
    std::fs::write(&list, "").unwrap();
    options().open(&list).unwrap().set_len(3 << 30).unwrap();
    assert!(matches!(open(&top).await, Err(Failure::Git(_))));
    // Lists that name one another do not multiply.
    std::fs::write(&list, "../objects\n".repeat(60)).unwrap();
    assert!(matches!(open(&top).await, Err(Failure::Git(_))));
    // Nor does a pipe hold it up.
    std::fs::remove_file(&list).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&list).status();
    assert!(made.unwrap().success());
    assert!(matches!(open(&top).await, Err(Failure::Git(_))));
}
