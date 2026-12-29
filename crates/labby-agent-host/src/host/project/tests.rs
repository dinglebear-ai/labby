use super::*;

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

struct Disk {
    _keep: tempfile::TempDir,
    /// Free of links.
    root: PathBuf,
}

impl Disk {
    fn new() -> Self {
        let keep = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(keep.path()).unwrap();
        Self { _keep: keep, root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn is(&self, folder: &str, project: &str, name: &str) {
        std::fs::create_dir_all(self.at(folder)).unwrap();
        let found = project_of(&self.at(folder), None);
        assert_eq!(found.uri, file_uri(&self.at(project)), "{folder}");
        assert_eq!(found.display_name, name, "{folder}");
    }

    /// A worktree of the repository whose own folder is `common`.
    fn worktree(&self, common: &str, name: &str, at: &str) {
        let own = self.at(common).join("worktrees").join(name);
        put(&own.join("commondir"), "../..\n");
        put(
            &self.at(at).join(".git"),
            &format!("gitdir: {}\n", own.display()),
        );
    }
}

#[test]
fn a_project_is_the_repository_around_the_folder() {
    let disk = Disk::new();
    put(&disk.at("app/.git/HEAD"), "ref: refs/heads/main\n");
    disk.is("app", "app", "app");
    disk.is("app/src/deep", "app", "app");
    // A submodule is a project of its own.
    put(&disk.at("app/.git/modules/lib/HEAD"), "x\n");
    put(&disk.at("app/lib/.git"), "gitdir: ../.git/modules/lib\n");
    disk.is("app/lib/src", "app/lib", "lib");
    // A folder that only has the name is none.
    std::fs::create_dir_all(disk.at("app/odd/.git")).unwrap();
    disk.is("app/odd", "app", "app");
}

#[test]
fn a_linked_worktree_counts_as_its_repository() {
    let disk = Disk::new();
    put(&disk.at("app/.git/HEAD"), "x\n");
    disk.worktree("app/.git", "fix", "trees/fix");
    disk.is("trees/fix/src", "app", "app");
    // Worktrees beside a hidden repository without files of its own.
    put(&disk.at("all/.bare/HEAD"), "x\n");
    disk.worktree("all/.bare", "main", "all/main");
    disk.is("all/main", "all", "all");
    put(&disk.at("srv/tool.git/HEAD"), "x\n");
    disk.worktree("srv/tool.git", "main", "tool-main");
    disk.is("tool-main", "srv/tool.git", "tool");
}

#[test]
fn without_a_repository_it_is_the_folder() {
    let disk = Disk::new();
    disk.is("notes", "notes", "notes");
    let gone = project_of(&disk.at("gone"), None);
    assert_eq!(gone.uri, file_uri(&disk.at("gone")));
    assert_eq!(project_of(Path::new("/"), None).display_name, "/");
    // What names no repository, or forges one, is not followed.
    for (at, link) in [
        ("a", "nonsense"),
        ("b", "gitdir: /no/such/folder"),
        ("c", "gitdir: ../forged"),
    ] {
        put(&disk.at("forged/commondir"), "/etc\n");
        put(&disk.at(at).join(".git"), link);
        disk.is(at, at, at);
    }
}

#[test]
fn labbys_own_folder_is_no_project() {
    let disk = Disk::new();
    put(&disk.at("labby/.git/HEAD"), "x\n");
    std::fs::create_dir_all(disk.at("labby/workspaces/one")).unwrap();
    let own = disk.at("labby/workspaces/one");
    let found = project_of(&own, Some(&disk.at("labby")));
    assert_eq!(found.uri, file_uri(&own));
}
