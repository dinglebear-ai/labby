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

/// `labby serve`, held at a known point of its start: a named pipe in place of
/// `.env` keeps it waiting until [`HeldServe::release`]. Dropping it kills it.
#[cfg(unix)]
struct HeldServe {
    child: std::process::Child,
    pipe: Option<std::fs::File>,
    log: std::path::PathBuf,
    deadline: std::time::Instant,
    _homes: [tempfile::TempDir; 2],
}

#[cfg(unix)]
impl Drop for HeldServe {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

#[cfg(unix)]
#[allow(clippy::panic)]
impl HeldServe {
    fn start() -> Self {
        use std::os::unix::fs::OpenOptionsExt as _;
        use std::time::{Duration, Instant};

        let labby_home = tempfile::tempdir().expect("labby home");
        let user_home = tempfile::tempdir().expect("user home");
        let env_file = labby_home.path().join(".env");
        let log = user_home.path().join("serve.log");
        nix::unistd::mkfifo(&env_file, nix::sys::stat::Mode::S_IRWXU).expect("create .env pipe");
        let output = std::fs::File::create(&log).expect("create log");
        let child = Command::new(env!("CARGO_BIN_EXE_labby"))
            .args(["--color", "plain", "serve", "--host", "127.0.0.1"])
            .args(["--port", "0"])
            .env("LABBY_HOME", labby_home.path())
            .env("HOME", user_home.path())
            .env("LABBY_AUTH_MODE", "bearer")
            .env("LABBY_MCP_HTTP_TOKEN", "reload-during-start-token")
            .env("LABBY_CONFIG_WATCH", "0")
            .env_remove("LABBY_LOG")
            .stdin(std::process::Stdio::null())
            .stdout(output.try_clone().expect("clone log"))
            .stderr(output)
            .spawn()
            .expect("start labby serve");
        let mut serve = Self {
            child,
            pipe: None,
            log,
            deadline: Instant::now() + Duration::from_secs(60),
            _homes: [labby_home, user_home],
        };
        // Opening the write end succeeds only once the daemon is reading `.env`.
        serve.pipe = Some(loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
                .open(&env_file)
            {
                Ok(pipe) => break pipe,
                Err(_) if Instant::now() < serve.deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("labby never read .env: {error}\n{}", serve.log()),
            }
        });
        // Later reads of `.env` find an ordinary file.
        let plain = env_file.with_extension("plain");
        std::fs::write(&plain, "# empty\n").expect("write .env");
        std::fs::rename(&plain, &env_file).expect("replace .env");
        serve
    }

    fn send(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.child.id()).expect("pid"));
        nix::sys::signal::kill(pid, signal).expect("send signal");
    }

    /// Let the start go on with this content of `.env`.
    fn release(&mut self, env: &[u8]) {
        use std::io::Write as _;

        // The daemon may already be gone; its exit status is checked later.
        self.pipe.take().expect("held start").write_all(env).ok();
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).expect("read log")
    }

    fn reloads(&self) -> usize {
        self.log().matches("SIGUSR1 reload applied").count()
    }

    fn wait_for_reloads(&mut self, count: usize) {
        use std::os::unix::process::ExitStatusExt as _;

        while self.reloads() < count {
            if let Some(status) = self.child.try_wait().expect("check labby") {
                panic!(
                    "labby ended before reload {count}: signal {:?}\n{}",
                    status.signal(),
                    self.log()
                );
            }
            assert!(
                std::time::Instant::now() < self.deadline,
                "reload {count} was not applied: {}",
                self.log()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[cfg(unix)]
#[test]
fn a_reload_signal_during_start_is_applied_once_serve_is_ready() {
    use nix::sys::signal::Signal;

    let mut serve = HeldServe::start();
    for _ in 0..200 {
        serve.send(Signal::SIGUSR1);
    }
    serve.release(b"# empty\n");
    serve.wait_for_reloads(1);
    let log = serve.log();
    let ready = log.find("labby serve ready").expect("ready line");
    assert!(ready < log.find("SIGUSR1 received").expect("reload line"));

    // The signals above were one reload, and a later signal is another.
    serve.send(Signal::SIGUSR1);
    serve.wait_for_reloads(2);

    // A signal during the shutdown changes nothing about it.
    serve.send(Signal::SIGTERM);
    let status = loop {
        if let Some(status) = serve.child.try_wait().expect("check labby") {
            break status;
        }
        assert!(
            std::time::Instant::now() < serve.deadline,
            "{}",
            serve.log()
        );
        serve.send(Signal::SIGUSR1);
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert!(status.success(), "{status}: {}", serve.log());
}

#[cfg(unix)]
#[test]
fn a_start_that_fails_after_a_reload_signal_reports_its_own_error() {
    let mut serve = HeldServe::start();
    serve.send(nix::sys::signal::Signal::SIGUSR1);
    serve.release(b"not an assignment\n");
    let status = serve.child.wait().expect("wait for labby");
    let log = serve.log();
    assert_eq!(status.code(), Some(2), "{status}: {log}");
    assert!(log.contains("failed to load"), "{log}");
}

/// The signal is caught before the process has a second thread, thus before the
/// runtime starts and the arguments are parsed.
#[cfg(target_os = "linux")]
#[test]
fn serve_catches_the_reload_signal_before_it_starts_a_thread() {
    let home = tempfile::tempdir().expect("home");
    let sigusr1 = 1_u64 << (nix::libc::SIGUSR1 - 1);
    for _ in 0..10 {
        // `--help` ends the process by itself.
        let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
            .args(["serve", "--help"])
            .env("LABBY_HOME", home.path())
            .env("HOME", home.path())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("start labby serve");
        let status_path = format!("/proc/{}/status", child.id());
        let field = |status: &str, name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .map(|value| value.trim().to_owned())
        };
        let caught = loop {
            let status = std::fs::read_to_string(&status_path).unwrap_or_default();
            // A process that has ended has no threads and catches nothing.
            assert!(
                child.try_wait().expect("check labby").is_none(),
                "labby ended before a second thread was seen"
            );
            if field(&status, "Threads:").is_some_and(|threads| threads != "1") {
                break field(&status, "SigCgt:").expect("caught signals");
            }
        };
        child.wait().expect("wait for labby");
        let caught = u64::from_str_radix(&caught, 16).expect("signal mask");
        assert_ne!(caught & sigusr1, 0, "SIGUSR1 is not caught: {caught:x}");
    }
}
