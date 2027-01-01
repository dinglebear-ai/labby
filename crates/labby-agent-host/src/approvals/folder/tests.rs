use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::{Machine, holds, is_bare_repository, is_tame, real};

/// A made-up disk: `home`, with a project in it, and Labby's own folder.
struct Disk {
    _keep: tempfile::TempDir,
    root: PathBuf,
    machine: Machine,
}

fn disk() -> Disk {
    let keep = tempfile::tempdir().unwrap();
    let root = keep.path().canonicalize().unwrap();
    for folder in ["home/me/code/app/src", "home/me/.labby/agent-host", "away"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    let machine = Machine {
        home: Some(root.join("home/me")),
        private: Some(root.join("home/me/.labby")),
    };
    Disk {
        _keep: keep,
        root,
        machine,
    }
}

impl Disk {
    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn refuses(&self, path: &Path, why: &str) {
        let said = self.machine.trustable(path).unwrap_err();
        assert!(said.contains(why), "{}: {said}", path.display());
        // A list from elsewhere could hold it all the same.
        assert!(!self.machine.covers(path, &path.join("a.txt")), "{said}");
    }

    fn covers(&self, path: &str) -> bool {
        self.machine
            .covers(&self.at("home/me/code/app"), &self.at(path))
    }
}

#[test]
fn the_root_folder_home_and_what_is_around_them_are_never_trusted() {
    let disk = disk();
    for wide in ["/", "/usr", "/etc", "/TMP"] {
        disk.refuses(Path::new(wide), "too wide");
    }
    for wide in ["home/me", "home", "", "home/me/code/.."] {
        disk.refuses(&disk.at(wide), "too wide");
    }
    // As written on a disk that does not tell capitals apart.
    disk.refuses(&disk.at("home/ME"), "too wide");
    symlink(disk.at("home/me"), disk.at("link")).unwrap();
    disk.refuses(&disk.at("link"), "too wide");
    assert!(disk.machine.trustable(&disk.at("home/me/code/app")).is_ok());
}

#[test]
fn no_folder_is_trusted_where_home_is_not_known() {
    let disk = disk();
    let lost = Machine {
        home: None,
        ..disk.machine.clone()
    };
    assert!(lost.trustable(&disk.at("home/me/code/app")).is_err());
}

#[test]
fn a_folder_of_settings_or_keys_is_never_trusted() {
    let disk = disk();
    let app = disk.at("home/me/code/app");
    for folder in [
        ".git",
        ".git/hooks",
        ".GIT/hooks",
        ".git/worktrees/one",
        ".claude",
        ".codex",
        ".vscode",
        ".ssh",
        ".claude/worktrees",
    ] {
        std::fs::create_dir_all(app.join(folder)).unwrap();
        disk.refuses(&app.join(folder), "can't be trusted");
    }
    symlink(app.join(".git"), app.join("g")).unwrap();
    disk.refuses(&app.join("g"), "can't be trusted");
    // A project that an agent keeps in its own folder is one.
    let worktree = app.join(".claude/worktrees/one");
    std::fs::create_dir_all(&worktree).unwrap();
    assert!(disk.machine.trustable(&worktree).is_ok());
    assert!(disk.machine.covers(&worktree, &worktree.join("a.rs")));
}

#[test]
fn labbys_own_folder_and_those_around_it_are_never_trusted() {
    let disk = disk();
    disk.refuses(&disk.at("home/me/.labby/agent-host"), "Labby's own");
    let around = Machine {
        private: Some(disk.at("home/me/code/app/data")),
        ..disk.machine.clone()
    };
    assert!(around.trustable(&disk.at("home/me/code/app")).is_err());
}

#[test]
fn a_trusted_folder_covers_its_files_and_not_its_siblings() {
    let disk = disk();
    assert!(disk.covers("home/me/code/app/src/a.rs"));
    assert!(disk.covers("home/me/code/app/new/folder/a.rs"));
    assert!(!disk.covers("home/me/code/app2/a.rs"));
    assert!(!disk.covers("home/me/code/app/../other/a.rs"));
    let app = disk.at("home/me/code/app");
    assert!(!disk.machine.covers(&app, Path::new("src/a.rs")));
    assert!(!disk.machine.covers(&app, Path::new("~/code/app/a.rs")));
}

#[test]
fn a_trusted_folder_never_covers_settings_in_it() {
    let disk = disk();
    for file in [
        ".git/hooks/pre-commit",
        ".GIT/config",
        ".claude/settings.json",
        ".Claude/x",
        ".codex/config.toml",
        ".vscode/tasks.json",
        ".husky/pre-commit",
        ".mcp.json",
        ".bashrc",
        "deep/er/.git/config",
        ".envrc",
        ".env",
        ".env.local",
        "deep/id_rsa",
        "server.pem",
        "tls.key",
        ".kube/config",
        ".docker/config.json",
        ".config/gh/hosts.yml",
        ".v\u{17f}code/tasks.json",
    ] {
        assert!(!disk.covers(&format!("home/me/code/app/{file}")), "{file}");
    }
    let app = disk.at("home/me/code/app");
    std::fs::create_dir(app.join(".git")).unwrap();
    symlink(app.join(".git"), app.join("g")).unwrap();
    assert!(!disk.covers("home/me/code/app/g/hooks/pre-commit"));
}

#[test]
fn a_link_out_of_a_trusted_folder_is_not_in_it() {
    let disk = disk();
    let app = disk.at("home/me/code/app");
    symlink(disk.at("away"), app.join("out")).unwrap();
    symlink("../../../../away/not-there", app.join("notes")).unwrap();
    symlink("loop", app.join("loop")).unwrap();
    symlink("src/not-there", app.join("own")).unwrap();
    assert!(!disk.covers("home/me/code/app/out/a.txt"));
    assert!(!disk.covers("home/me/code/app/out/new/a.txt"));
    assert!(!disk.covers("home/me/code/app/notes"));
    assert!(!disk.covers("home/me/code/app/loop"));
    assert!(disk.covers("home/me/code/app/own"));
}

#[test]
fn a_trusted_folder_that_became_a_link_to_home_covers_nothing() {
    let disk = disk();
    let app = disk.at("home/me/code/app");
    std::fs::remove_dir_all(&app).unwrap();
    symlink(disk.at("home/me"), &app).unwrap();
    assert!(!disk.covers("home/me/code/app/a.txt"));
}

#[test]
fn a_trusted_folder_that_became_a_link_elsewhere_covers_nothing() {
    let disk = disk();
    let app = disk.at("home/me/code/app");
    std::fs::rename(&app, disk.at("home/me/code/app2")).unwrap();
    symlink(disk.at("away"), &app).unwrap();
    assert!(!disk.covers("home/me/code/app/a.txt"));
    assert!(!disk.covers("home/me/code/APP/a.txt"));
    assert!(!disk.machine.covers(&app, &disk.at("away/a.txt")));
}

#[test]
fn a_word_of_a_command_is_judged_where_it_leads() {
    let disk = disk();
    let app = disk.at("home/me/code/app");
    std::fs::create_dir(app.join(".git")).unwrap();
    symlink(app.join(".git"), app.join("g")).unwrap();
    for word in [
        ".git/hooks/x",
        "g/hooks/x",
        "~/.ssh/id",
        "~/.bashrc",
        "../../.labby/x",
        "src/../.claude/a",
        "~",
        "../..",
        "/",
        "~/.config/gh/hosts.yml",
        "~/.kube/config",
        "~/.docker/config.json",
        "~/.git-credentials",
        "~me/.labby/x",
        ".env",
        "config/prod.env",
        "prod.env.local",
    ] {
        assert!(disk.machine.is_sensitive(&app, word), "{word}");
    }
    for word in ["src/a.rs", "--release", "HEAD~1", "origin", "~/code"] {
        assert!(!disk.machine.is_sensitive(&app, word), "{word}");
    }
    // A chat without a folder has one in Labby's own.
    let chat = disk.at("home/me/.labby/agent-host/workspaces/one");
    std::fs::create_dir_all(&chat).unwrap();
    assert!(!disk.machine.is_sensitive(&chat, "a.txt"));
    assert!(disk.machine.is_sensitive(&chat, "../two/a.txt"));
}

#[test]
fn a_pattern_stays_in_its_folder() {
    for pattern in [
        "src/**/*.rs",
        "*.{ts,tsx}",
        "a b",
        "**",
        "*",
        "src/*",
        "*.json",
    ] {
        assert!(is_tame(pattern), "{pattern}");
    }
    for pattern in [
        "../../etc/*",
        "/etc/**",
        "{/etc,src}/*",
        "{..,src}/*",
        ".git/**",
        ".GIT/**",
        "{.git,src}/*",
        "**/.claude/*",
        ".*/config",
        ".g?t/x/../y",
        "[.]git/*",
        ".?it/*",
        "~/x",
        ".{git,x}/*",
        "?git/config",
        "*git/config",
        "[!a]git/config",
        "src/?claude/*",
        "**/.g*",
        ".g?t/config",
        "*it/config",
        "?gi?/config",
        ".{g}it/x",
        "[]x.]git/config",
        "[!]x]git/config",
        "*.env",
    ] {
        assert!(!is_tame(pattern), "{pattern}");
    }
}

#[test]
fn a_long_or_slow_pattern_is_answered_at_once() {
    let started = std::time::Instant::now();
    for pattern in ["*".repeat(300) + "x", "*?".repeat(400), "*a".repeat(499)] {
        is_tame(&pattern);
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(!is_tame(&"a".repeat(1001)));
    assert!(is_tame(&"a".repeat(1000)));
}

#[test]
fn a_folder_is_known_by_what_it_is_and_not_by_its_name() {
    let disk = disk();
    let inner = disk.at("home/one/src");
    std::fs::create_dir_all(&inner).unwrap();
    assert!(holds(&disk.at("home"), &inner));
    assert!(holds(&inner, &inner));
    assert!(!holds(&inner, &disk.at("home")));
    assert!(!holds(&disk.at("nowhere"), &inner));
}

#[test]
fn a_folder_that_is_a_repository_itself_is_told_from_one_with_a_git_folder() {
    let disk = disk();
    let app = disk.at("home/made-up");
    std::fs::create_dir_all(app.join("sub")).unwrap();
    assert!(!is_bare_repository(&app));
    symlink("refs/heads/main", app.join("HEAD")).unwrap();
    assert!(is_bare_repository(&app));
    assert!(is_bare_repository(&app.join("sub")));
    // An empty `.git` is none to git.
    std::fs::create_dir(app.join(".git")).unwrap();
    assert!(is_bare_repository(&app));
    std::fs::write(app.join(".git/HEAD"), "").unwrap();
    assert!(!is_bare_repository(&app.join("sub")));
}

#[test]
fn a_path_that_is_not_there_is_judged_by_the_part_that_is() {
    let disk = disk();
    symlink(disk.at("away"), disk.at("out")).unwrap();
    assert_eq!(real(&disk.at("out/new/a")), Some(disk.at("away/new/a")));
    assert_eq!(real(Path::new("a")), None);
}
