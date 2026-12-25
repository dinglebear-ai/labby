use std::process::Command;

fn write_invalid_config(root: &std::path::Path, command: &str) {
    std::fs::create_dir_all(root).expect("create config root");
    std::fs::write(
        root.join("config.toml"),
        format!(
            r#"
[[upstream]]
name = "invalid-fixture"
command = "{command}"
"#
        ),
    )
    .expect("write invalid gateway config");
}

fn run_serve(labby_home: &std::path::Path, user_home: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env("LABBY_HOME", labby_home)
        .env("HOME", user_home)
        .env("LABBY_AUTH_MODE", "bearer")
        .env("LABBY_MCP_HTTP_TOKEN", "invalid-config-test-token")
        .output()
        .expect("run labby serve")
}

fn run_setup(labby_home: &std::path::Path, user_home: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_labby"))
        .args([
            "--json", "config", "proxy", "set", "--yes", "--auth", "bearer",
        ])
        .env("LABBY_HOME", labby_home)
        .env("HOME", user_home)
        .output()
        .expect("run labby config proxy set")
}

#[test]
fn labby_home_controls_config_secrets_and_durable_stores() {
    let labby_home = tempfile::tempdir().expect("labby home");
    let user_home = tempfile::tempdir().expect("user home");
    let legacy_home = user_home.path().join(".labby");

    let setup = run_setup(labby_home.path(), user_home.path());
    assert!(
        setup.status.success(),
        "setup must succeed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );
    for name in ["config.toml", ".env"] {
        assert!(
            labby_home.path().join(name).is_file(),
            "setup must create {name} under LABBY_HOME"
        );
        assert!(
            !legacy_home.join(name).exists(),
            "setup must not create {name} under HOME when LABBY_HOME is explicit"
        );
    }

    write_invalid_config(labby_home.path(), "/labby-home-command");
    write_invalid_config(&legacy_home, "/legacy-home-command");

    let output = run_serve(labby_home.path(), user_home.path());
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "invalid config must fail startup");
    assert!(
        stderr.contains("/labby-home-command"),
        "LABBY_HOME config must win over HOME: {stderr}"
    );
    assert!(!stderr.contains("/legacy-home-command"));
    for name in ["usage.db", "codemode_journal.db"] {
        assert!(
            labby_home.path().join(name).is_file(),
            "{name} must be created under LABBY_HOME"
        );
        assert!(
            !legacy_home.join(name).exists(),
            "{name} must not be created under HOME when LABBY_HOME is explicit"
        );
    }
}

#[test]
fn present_invalid_labby_home_never_falls_back_to_home_for_config_or_state() {
    let user_home = tempfile::tempdir().expect("user home");
    let legacy_home = user_home.path().join(".labby");
    write_invalid_config(&legacy_home, "/must-not-be-read");
    let output = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env("LABBY_HOME", "relative/is/invalid")
        .env("HOME", user_home.path())
        .output()
        .expect("run labby serve");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("absolute"), "unexpected error: {stderr}");
    assert!(!stderr.contains("/must-not-be-read"));
    assert!(!legacy_home.join("usage.db").exists());
    assert!(!legacy_home.join("codemode_journal.db").exists());
}

/// Kills the daemon when a test ends early.
#[cfg(unix)]
struct RunningServe(std::process::Child);

#[cfg(unix)]
impl Drop for RunningServe {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// A named pipe in place of `.env` holds the daemon at a known point of its
/// start, so the signals always arrive before it is ready.
#[cfg(unix)]
#[test]
#[allow(clippy::panic)]
fn a_reload_signal_during_start_is_applied_once_serve_is_ready() {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::process::ExitStatusExt as _;
    use std::time::{Duration, Instant};

    use nix::sys::signal::{Signal, kill};

    let labby_home = tempfile::tempdir().expect("labby home");
    let user_home = tempfile::tempdir().expect("user home");
    let env_file = labby_home.path().join(".env");
    let log_path = user_home.path().join("serve.log");
    nix::unistd::mkfifo(&env_file, nix::sys::stat::Mode::S_IRWXU).expect("create .env pipe");
    let log = std::fs::File::create(&log_path).expect("create log");
    let mut serve = RunningServe(
        Command::new(env!("CARGO_BIN_EXE_labby"))
            .args(["serve", "--host", "127.0.0.1", "--port", "0"])
            .env("LABBY_HOME", labby_home.path())
            .env("HOME", user_home.path())
            .env("LABBY_AUTH_MODE", "bearer")
            .env("LABBY_MCP_HTTP_TOKEN", "reload-during-start-token")
            .env("LABBY_CONFIG_WATCH", "0")
            .env_remove("LABBY_LOG")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone().expect("clone log"))
            .stderr(log)
            .spawn()
            .expect("start labby serve"),
    );
    let pid = nix::unistd::Pid::from_raw(i32::try_from(serve.0.id()).expect("pid"));
    let read_log = || std::fs::read_to_string(&log_path).expect("read log");
    let deadline = Instant::now() + Duration::from_secs(60);

    // Opening the write end succeeds only once the daemon is reading `.env`.
    let mut pipe = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
            .open(&env_file)
        {
            Ok(pipe) => break pipe,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => panic!("labby never read .env: {error}\n{}", read_log()),
        }
    };
    // Later reads of `.env` find an ordinary file.
    let plain = labby_home.path().join("env.plain");
    std::fs::write(&plain, "# empty\n").expect("write .env");
    std::fs::rename(&plain, &env_file).expect("replace .env");

    for _ in 0..3 {
        kill(pid, Signal::SIGUSR1).expect("send SIGUSR1");
    }
    // The daemon may already be gone; its exit status is checked below.
    pipe.write_all(b"# empty\n").ok();
    drop(pipe);

    loop {
        if let Some(status) = serve.0.try_wait().expect("check labby") {
            panic!(
                "a reload signal ended the start: signal {:?}\n{}",
                status.signal(),
                read_log()
            );
        }
        let log = read_log();
        if log.contains("SIGUSR1 reload applied") {
            assert!(log.contains("labby serve ready"), "{log}");
            break;
        }
        assert!(Instant::now() < deadline, "reload was not applied: {log}");
        std::thread::sleep(Duration::from_millis(20));
    }

    kill(pid, Signal::SIGTERM).expect("send SIGTERM");
    let status = serve.0.wait().expect("wait for labby");
    assert!(status.success(), "{status}: {}", read_log());
}
