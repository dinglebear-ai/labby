use super::*;

/// Runs the `labby-user` action against a temporary root with stub account
/// commands. Returns the account commands it called, one per line.
#[cfg(unix)]
fn run_labby_user_action(shells: &[&str], passwd: Option<&str>) -> String {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write_program = |path: PathBuf, body: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    for shell in shells {
        write_program(root.join(&shell[1..]), "#!/bin/sh\n");
    }
    for name in ["useradd", "usermod", "chown"] {
        write_program(
            root.join("stubs").join(name),
            "#!/bin/sh\nprintf '%s %s\\n' \"${0##*/}\" \"$*\" >> \"$CALLS\"\n",
        );
    }
    let id = if passwd.is_some() { "exit 0" } else { "exit 1" };
    write_program(root.join("stubs/id"), &format!("#!/bin/sh\n{id}\n"));
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(root.join("etc/passwd"), passwd.unwrap_or_default()).unwrap();

    // The passwd entry keeps the real shell path, so only the checks for
    // existing files move into the temporary root.
    let at_root = |path: &str| format!("{}{path}", root.display());
    let script = provision_action_script("labby-user")
        .unwrap()
        .replace("[ -x \"$candidate\" ]", "[ -x \"$ROOT$candidate\" ]")
        .replace("[ ! -x /usr/bin/zsh ]", "[ ! -x \"$ROOT/usr/bin/zsh\" ]")
        .replace("/etc/passwd", &at_root("/etc/passwd"))
        .replace("/home/labby", &at_root("/home/labby"));
    let calls = root.join("calls");
    let output = std::process::Command::new("bash")
        .args(["--noprofile", "--norc", "-c", &script])
        .env("PATH", format!("{}:/usr/bin:/bin", at_root("/stubs")))
        .env("ROOT", root)
        .env("CALLS", &calls)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(root.join("home/labby/.zprofile").is_file());
    std::fs::read_to_string(calls)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("chown "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(unix)]
#[test]
fn labby_user_is_created_with_a_login_shell_that_exists() {
    for (shells, expected) in [
        (
            &["/usr/bin/zsh", "/bin/bash", "/bin/sh"][..],
            "/usr/bin/zsh",
        ),
        (&["/bin/bash", "/bin/sh"][..], "/bin/bash"),
        (&["/bin/sh"][..], "/bin/sh"),
    ] {
        assert_eq!(
            run_labby_user_action(shells, None),
            format!("useradd --create-home --shell {expected} labby"),
            "{shells:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn labby_user_keeps_its_login_shell_unless_that_is_a_missing_zsh() {
    let entry = |shell: &str| {
        format!(
            "root:x:0:0::/root:/bin/bash\nlabby:x:1001:1001::/home/labby:{shell}\nlabby2:x:1002:1002::/home/labby2:/usr/bin/zsh\n"
        )
    };
    let without_zsh = &["/bin/bash", "/bin/sh"][..];
    let with_zsh = &["/usr/bin/zsh", "/bin/bash", "/bin/sh"][..];
    for (shells, shell, expected) in [
        (
            without_zsh,
            "/usr/bin/zsh",
            "usermod --shell /bin/bash labby",
        ),
        (with_zsh, "/usr/bin/zsh", ""),
        (with_zsh, "/bin/bash", ""),
        (without_zsh, "/usr/sbin/nologin", ""),
        (without_zsh, "/opt/custom/shell", ""),
        (without_zsh, "", ""),
    ] {
        assert_eq!(
            run_labby_user_action(shells, Some(&entry(shell))),
            expected,
            "{shells:?} {shell}"
        );
    }
    // An account from another user database has no local entry to change.
    assert_eq!(run_labby_user_action(without_zsh, Some("")), "");
}

#[test]
fn labby_user_is_not_ready_while_its_zsh_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let present = dir.path().join("zsh");
    std::fs::write(&present, "").unwrap();
    let missing = dir.path().join("missing");
    let entry = |shell: &str| format!("labby:x:1001:1001::/home/labby:{shell}\n");

    assert!(zsh_login_shell_missing(&entry("/usr/bin/zsh"), &missing));
    assert!(!zsh_login_shell_missing(&entry("/usr/bin/zsh"), &present));
    assert!(!zsh_login_shell_missing(&entry("/bin/bash"), &missing));
    assert!(!zsh_login_shell_missing(
        &entry("/usr/sbin/nologin"),
        &missing
    ));
    assert!(!zsh_login_shell_missing(
        "labby2:x:1002:1002::/home/labby2:/usr/bin/zsh\n",
        &missing
    ));
    assert!(!zsh_login_shell_missing("", &missing));
}

/// The plan alone decides whether the Android step runs, so its script must
/// install without `LABBY_ENABLE_ANDROID_SDK` in the environment.
#[cfg(unix)]
#[test]
fn android_sdk_action_installs_without_the_environment_variable() {
    let script = provision_action_script("android-sdk").unwrap();
    // A function shadows apt-get, and an empty PATH leaves no other command.
    let empty_path = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("/bin/bash")
        .args(["--noprofile", "--norc", "-c"])
        .arg(format!(
            "apt-get() {{ printf 'apt-get %s\\n' \"$*\"; }}\n{script}"
        ))
        .env_clear()
        .env("PATH", empty_path.path())
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let calls = stdout.lines().collect::<Vec<_>>();
    assert_eq!(calls.len(), 2, "{stdout}");
    assert_eq!(calls[0], "apt-get update");
    assert!(calls[1].starts_with("apt-get install -y adb android-sdk "));
}
