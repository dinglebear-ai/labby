use super::*;

const HOME: &str = "/home/somebody";

fn of(program: &str, private: &Path) -> Option<Integration> {
    Integration::of(Path::new(program), Path::new(HOME), private)
}

#[test]
fn bash_and_zsh_get_a_file_that_only_this_user_can_change() {
    let private = tempfile::tempdir().unwrap();
    let folders = private.path().join(FOLDERS);
    let mut secrets = std::collections::HashSet::new();
    for (program, name, variable) in [
        ("/usr/bin/bash", "bash.sh", "ENV"),
        ("/opt/zsh", ".zshenv", "ZDOTDIR"),
    ] {
        let given = of(program, private.path()).unwrap();
        let (_, value) = given.env.iter().find(|(key, _)| *key == variable).unwrap();
        let file = Path::new(value);
        let file = if name == ".zshenv" {
            file.join(name)
        } else {
            file.to_owned()
        };
        assert!(file.starts_with(&folders) && file.ends_with(name));
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        let folder = file.parent().unwrap().to_owned();
        assert_eq!(folder.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(folders.metadata().unwrap().mode() & 0o777, 0o700);
        // The secret is in no file.
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains(&given.secret)
        );
        assert!(secrets.insert(given.secret.clone()));
        drop(given);
        assert!(!folder.exists());
    }
}

#[test]
fn where_anything_is_odd_the_shell_starts_plain() {
    let private = tempfile::tempdir().unwrap();
    for other in ["/bin/sh", "/usr/bin/fish", "/bin/dash", "/bin/rbash", "/"] {
        assert!(of(other, private.path()).is_none(), "{other}");
    }
    assert!(!private.path().join(FOLDERS).exists());

    // Bash would run what is in the name.
    let odd = private.path().join("$(touch x)");
    std::fs::create_dir(&odd).unwrap();
    assert!(of("/usr/bin/bash", &odd).is_none());
    assert!(of("/usr/bin/zsh", &odd).is_some());

    // Others can put a file of theirs there.
    let folders = private.path().join(FOLDERS);
    std::fs::create_dir_all(&folders).unwrap();
    std::fs::set_permissions(&folders, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(of("/usr/bin/zsh", private.path()).is_none());
    std::fs::remove_dir(&folders).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &folders).unwrap();
    assert!(of("/usr/bin/zsh", private.path()).is_none());
    std::fs::remove_file(&folders).unwrap();
    std::fs::write(&folders, "").unwrap();
    assert!(of("/usr/bin/zsh", private.path()).is_none());
}

/// Zsh reads the system's file first, and one that sends it elsewhere keeps it
/// from ever reading Labby's.
#[test]
fn a_zsh_that_the_system_sends_elsewhere_starts_plain() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("zshenv");
    let file = file.to_str().unwrap();
    assert!(!goes_elsewhere(&[file]));
    for (text, elsewhere) in [
        ("export PATH=/bin\n# ZDOTDIR=/a\n", false),
        ("ZDOTDIR=/a\n", true),
        ("x=1\n  export ZDOTDIR=\"$HOME/.zsh\"\n", true),
        (": ${ZDOTDIR:=$HOME/.zsh}\n", true),
    ] {
        std::fs::write(file, text).unwrap();
        assert_eq!(goes_elsewhere(&["/none", file]), elsewhere, "{text}");
    }
}
