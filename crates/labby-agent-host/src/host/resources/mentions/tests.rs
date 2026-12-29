//! Which names a folder has for a mention, and which of them fit best.

use super::super::changesets::git::tests::{git, repository};
use super::*;

/// The names below `folder`, sorted, as `git` or a walk lists them.
async fn names(folder: &Path, private: Option<&Path>) -> Vec<String> {
    names_in(folder, private, false).await
}

async fn names_in(folder: &Path, private: Option<&Path>, is_own: bool) -> Vec<String> {
    let folder = folder.canonicalize().unwrap();
    let fence = Fence::new(Vec::new(), private).unwrap();
    let top = Top {
        dir: Dir::open_ambient_dir(&folder, cap_std::ambient_authority()).unwrap(),
        path: folder,
        closed: fence.closed(),
        private: private.map(|private| private.canonicalize().unwrap()),
        is_own,
    };
    let names = list(top).await;
    let mut all: Vec<String> = (0..names.ends.len())
        .map(|at| names.get(at).to_owned())
        .collect();
    all.sort();
    all
}

#[tokio::test]
async fn a_repository_lists_what_it_does_not_ignore_and_its_folders() {
    let private = tempfile::tempdir().unwrap();
    let (_dir, top) = repository();
    std::fs::write(top.join(".gitignore"), "target/\n*.log\n").unwrap();
    for file in [
        "target/debug/app",
        "sub/deep/new é.rs",
        "sub/x.log",
        "sub/.hidden",
    ] {
        std::fs::create_dir_all(top.join(file).parent().unwrap()).unwrap();
        std::fs::write(top.join(file), "").unwrap();
    }
    let all = [
        ".gitignore",
        "a.txt",
        "sub",
        "sub/.hidden",
        "sub/b.txt",
        "sub/deep",
        "sub/deep/new é.rs",
    ];
    assert_eq!(names(&top, Some(private.path())).await, all);
    // Only what is below the chat's folder, by the names it has there.
    assert_eq!(
        names(&top.join("sub"), Some(private.path())).await,
        [".hidden", "b.txt", "deep", "deep/new é.rs"]
    );
}

#[tokio::test]
async fn repositories_in_a_folder_keep_their_own_ignore_lists() {
    let private = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for project in ["one", "two/three"] {
        let folder = dir.path().join(project);
        std::fs::create_dir_all(folder.join("out")).unwrap();
        git(&folder, &["init", "-q"]);
        std::fs::write(folder.join(".gitignore"), "out\n").unwrap();
        std::fs::write(folder.join("out/built"), "").unwrap();
        std::fs::write(folder.join("main.c"), "").unwrap();
    }
    std::fs::write(dir.path().join("notes"), "").unwrap();
    let all = [
        "notes",
        "one",
        "one/.gitignore",
        "one/main.c",
        "two",
        "two/three",
        "two/three/.gitignore",
        "two/three/main.c",
    ];
    assert_eq!(names(dir.path(), Some(private.path())).await, all);
    // The same when the folder is a repository itself.
    git(dir.path(), &["init", "-q"]);
    assert_eq!(names(dir.path(), Some(private.path())).await, all);
}

/// A session that names no folder works in one that Labby made in its own
/// state. What its agent clones there is the agent's.
#[tokio::test]
async fn a_repository_cloned_into_a_sessions_own_folder_is_listed() {
    let labby = tempfile::tempdir().unwrap();
    let own = labby.path().join("workspaces/s1");
    let project = own.join("project");
    std::fs::create_dir_all(project.join("out")).unwrap();
    git(&project, &["init", "-q"]);
    std::fs::write(project.join(".gitignore"), "out\n").unwrap();
    std::fs::write(project.join("out/built"), "").unwrap();
    std::fs::write(project.join("main.c"), "").unwrap();
    // One that says that its data is another's.
    let other = labby.path().join("workspaces/s2");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    std::fs::write(other.join("theirs"), "").unwrap();
    git(&other, &["add", "."]);
    std::fs::create_dir(own.join("sly")).unwrap();
    let points = format!("gitdir: {}/.git\n", other.display());
    std::fs::write(own.join("sly/.git"), points).unwrap();
    assert_eq!(
        names_in(&own, Some(labby.path()), true).await,
        ["project", "project/.gitignore", "project/main.c", "sly"]
    );
}

/// Without `git` for it, a folder has the names that a walk finds. When `git`
/// fails, those could be ones that the person ignores.
#[tokio::test]
async fn a_failing_repository_offers_nothing_and_an_empty_one_is_walked() {
    let private = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for project in ["broken", "hollow"] {
        std::fs::create_dir_all(dir.path().join(project)).unwrap();
        std::fs::write(dir.path().join(project).join("secret.env"), "").unwrap();
    }
    let broken = dir.path().join("broken");
    std::fs::create_dir(dir.path().join("hollow/.git")).unwrap();
    git(&broken, &["init", "-q"]);
    std::fs::write(broken.join(".gitignore"), "*.env\n").unwrap();
    // As a list of borrowed objects, that is one Labby does not follow.
    std::fs::write(broken.join(".git/objects/info/alternates"), "\"odd\"\n").unwrap();
    assert_eq!(
        names(dir.path(), Some(private.path())).await,
        ["broken", "hollow", "hollow/secret.env"]
    );
    assert_eq!(
        names(&broken, Some(private.path())).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_walk_stays_out_of_labbys_own_folder_and_links() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "").unwrap();
    std::fs::create_dir_all(dir.path().join("labby/deep")).unwrap();
    std::fs::write(dir.path().join("labby/auth.db"), "").unwrap();
    std::fs::write(dir.path().join("a"), "").unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("away")).unwrap();
    let private = dir.path().join("labby");
    // With Labby's folder in it, `git` is not asked even in a repository.
    git(dir.path(), &["init", "-q"]);
    // The names of a link and of that folder are only hints; they are never
    // shown, since the fence does not open them.
    assert_eq!(
        names(dir.path(), Some(&private)).await,
        ["a", "away", "labby"]
    );
}

/// It would keep its place among the few lists that are made at once.
#[tokio::test]
async fn a_walk_does_not_wait_for_a_disk_that_hangs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "").unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let (answer, disk) = std::sync::mpsc::channel::<()>();
    let ask = move || {
        disk.recv().ok();
        Ok(())
    };
    let asked = patiently(&folder, Duration::from_millis(50), ask).await;
    assert_eq!(asked.unwrap_err()["errorType"], "timedOut");
    let none: [String; 0] = [];
    assert_eq!(names(&folder, None).await, none);
    drop(answer);
    let again = async {
        while names(&folder, None).await != ["a"] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), again)
        .await
        .unwrap();
}

#[test]
fn names_that_start_with_the_text_come_first() {
    assert_eq!(rank("src/main.rs", "main"), Some(0));
    assert_eq!(rank("src/main.rs", ""), Some(0));
    assert_eq!(rank("src/main.rs", "src/ma"), Some(0));
    assert_eq!(rank("src/domain.rs", "main"), Some(1));
    assert_eq!(rank("main/lib.rs", "main"), Some(2));
    assert_eq!(rank("a/src/main.rs", "src/ma"), Some(2));
    assert_eq!(rank("src/main.rs", "mian"), None);
}

#[test]
fn letters_in_order_come_last() {
    assert_eq!(rank("src/attached_tests.rs", "attst"), Some(3));
    assert_eq!(rank("src/attached_tests.rs", "s/atts"), Some(3));
    // Without a slash they are all of the name.
    assert_eq!(rank("src/attached_tests.rs", "srcatt"), None);
    assert_eq!(rank("src/attached_tests.rs", "tsta"), None);
    assert_eq!(rank("src/größe_neu.rs", "gßn"), Some(3));
}

/// Half a million files, as in the largest repositories people have.
#[test]
fn a_huge_folder_is_searched_quickly() {
    let mut list = Vec::new();
    for at in 0..500_000 {
        list.extend_from_slice(
            format!("packages/part{}/source/File{at}.rs\0", at % 1000).as_bytes(),
        );
    }
    let began = Instant::now();
    let names = Names::of(&[(String::new(), list)]);
    assert_eq!(names.ends.len(), 502_001);
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder {
        fence: Fence::new(Vec::new(), None).unwrap(),
        grant: Grant::of_run(dir.path().to_owned()),
        below: String::new(),
        names: Arc::new(names),
    };
    // None is there, so none is shown, after no more than a few looks.
    let fits = search(std::slice::from_ref(&folder), "file4", 40);
    assert_eq!(fits.len(), 40 * SPARE);
    let fits: Vec<_> = fits.iter().map(|(_, at)| (0, *at)).collect();
    assert!(folder.look_up(&fits, 40).is_empty());
    // Far more than it takes, on a machine with much else to do.
    assert!(
        began.elapsed() < Duration::from_secs(20),
        "{:?}",
        began.elapsed()
    );
}

/// Anybody can write an index with such a path, and each of its folders is a
/// name too.
#[test]
fn deep_paths_do_not_take_all_memory() {
    let deep = "a/".repeat(20_000);
    let names = Names::of(&[(
        String::new(),
        format!("first\0{deep}b\0last\0").into_bytes(),
    )]);
    assert_eq!(names.get(0), "first");
    let bytes = names.bytes();
    assert!(
        bytes <= MOST_KEPT_BYTES && bytes > MOST_KEPT_BYTES / 2,
        "{bytes}"
    );
}

#[test]
fn lists_that_nobody_uses_go_first() {
    let now = Instant::now();
    let listed = |used: Instant| Listed {
        names: Some((Arc::default(), now, Duration::ZERO)),
        making: None,
        used,
    };
    let path = |at: usize| PathBuf::from(format!("/{at}"));
    let ago = |ms: u64| now.checked_sub(Duration::from_millis(ms)).unwrap();
    let mut all: HashMap<PathBuf, Listed> = (0..MOST_KEPT + 2)
        .map(|at| (path(at), listed(ago(at as u64))))
        .collect();
    let last = path(MOST_KEPT + 1);
    tidy(&mut all, &last);
    assert_eq!(all.len(), MOST_KEPT);
    assert!(all.contains_key(&last) && all.contains_key(&path(0)));
    assert!(!all.contains_key(&path(MOST_KEPT)));
}
