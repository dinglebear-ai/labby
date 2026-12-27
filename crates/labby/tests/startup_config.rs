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

fn labby(home: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
    command
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("LABBY_HOME", home)
        .env("HOME", home)
        .env("LABBY_AUTH_MODE", "bearer")
        .env("LABBY_MCP_HTTP_TOKEN", "startup-config-test-token");
    command
}

fn output_text(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A `labby serve` that accepts connections, stopped when dropped.
struct Served {
    child: std::process::Child,
    log: std::path::PathBuf,
}

impl Served {
    /// Start serve on `home`, and fail with its output if it exits instead.
    fn start(home: &std::path::Path) -> Result<Self, String> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let log = home.join("serve-test.log");
        let file = std::fs::File::create(&log).expect("serve log");
        let child = labby(
            home,
            &["serve", "--host", "127.0.0.1", "--port", &port.to_string()],
        )
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().expect("clone log"))
        .stderr(file)
        .spawn()
        .expect("spawn labby serve");
        let mut served = Self { child, log };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            if served.child.try_wait().expect("poll serve").is_some() {
                return Err(served.log());
            }
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Ok(served);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "serve neither started nor exited: {}",
                served.log()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

const GOOD_CONFIG: &str = "upstream_request_timeout_ms = 41000\n";

/// A home that already served [`GOOD_CONFIG`] once.
fn served_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("labby home");
    std::fs::write(home.path().join("config.toml"), GOOD_CONFIG).expect("config");
    drop(Served::start(home.path()).expect("serve starts on a good config"));
    assert_eq!(last_good(home.path()), GOOD_CONFIG);
    home
}

fn last_good(home: &std::path::Path) -> String {
    std::fs::read_to_string(home.join("config.toml.last-good")).expect("last good copy")
}

#[cfg(target_os = "linux")]
#[test]
fn serve_starts_with_its_home_below_a_shared_root() {
    let shared = tempfile::tempdir_in("/var/tmp").expect("home below /var");
    let home = shared.path().join("appdata/labby/.labby");
    std::fs::create_dir_all(&home).expect("nested home");
    Served::start(&home).expect("serve must start");
    assert!(home.join("artifacts/library").is_dir());
}

/// `/dev/shm` stands in for a system directory: it is refused for state, and an
/// unprivileged test can create a home there.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_home_is_named_with_its_reason_by_serve_and_setup_check() {
    let home = tempfile::tempdir_in("/dev/shm").expect("home below /dev");
    let store = home.path().join("artifacts");

    let serve = labby(
        home.path(),
        &["serve", "--host", "127.0.0.1", "--port", "0"],
    )
    .output()
    .expect("run serve");
    let check = labby(home.path(), &["--json", "setup", "check"])
        .output()
        .expect("run setup check");

    assert!(!serve.status.success(), "{}", output_text(&serve));
    for output in [&serve, &check] {
        let text = output_text(output);
        assert!(text.contains(store.to_str().unwrap()), "{text}");
        assert!(
            text.contains("inside the system directory `/dev`"),
            "{text}"
        );
    }
    // `setup check` states its verdict in the report itself.
    let report = output_text(&check);
    assert!(report.contains("blocking_failure"), "{report}");
    assert!(!store.exists());
}

#[test]
fn serve_falls_back_when_the_gateway_would_refuse_the_config_and_keeps_the_copy() {
    let home = served_home();
    let refused = format!(
        "{GOOD_CONFIG}[[upstream]]\nname = \"b\"\ntransport = \"stdio\"\ncommand = \"bash\"\nenabled = false\n"
    );
    std::fs::write(home.path().join("config.toml"), &refused).expect("bad edit");

    let served = Served::start(home.path()).expect("serve must start on the last good copy");
    assert!(served.log().contains("last good copy"), "{}", served.log());
    // Longer than the watcher's quiet period, so its first pass has run too.
    std::thread::sleep(std::time::Duration::from_secs(2));
    drop(served);
    assert_eq!(last_good(home.path()), GOOD_CONFIG);
    assert_eq!(
        std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
        refused
    );
}

#[test]
fn an_emptied_config_keeps_the_running_gateway_and_the_last_good_copy() {
    let home = served_home();
    let config = home.path().join("config.toml");
    let served = Served::start(home.path()).expect("serve");
    std::thread::sleep(std::time::Duration::from_secs(1));
    std::fs::write(&config, "").expect("failed save");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !served.log().contains("looks like a failed save") {
        assert!(
            std::time::Instant::now() < deadline && last_good(home.path()) == GOOD_CONFIG,
            "the save must be refused: {}",
            served.log()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(served);
    assert_eq!(last_good(home.path()), GOOD_CONFIG);

    // The next start recovers from the copy as well.
    drop(Served::start(home.path()).expect("serve on the last good copy"));
    assert_eq!(last_good(home.path()), GOOD_CONFIG);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "");
}

#[test]
fn a_malformed_file_is_reported_by_line_and_key_without_its_contents() {
    let home = tempfile::tempdir().expect("labby home");
    let env = "LABBY_FIRST=ok\nGITHUB_MCP_TOKEN=\"unique-one\nLABBY_GOOGLE_CLIENT_SECRET=unique-two\nMY_API=unique-three\n";
    std::fs::write(home.path().join(".env"), env).expect("env");
    for args in [
        &["server", "list"][..],
        &["setup", "check"],
        &["doctor"],
        &["serve", "--host", "127.0.0.1", "--port", "0"],
    ] {
        let output = labby(home.path(), args).output().expect("run labby");
        let text = output_text(&output);
        assert!(!output.status.success(), "{args:?}: {text}");
        assert!(!text.contains("unique-"), "{args:?}: {text}");
        assert!(
            text.contains("line 2, key `GITHUB_MCP_TOKEN`"),
            "{args:?}: {text}"
        );
    }

    std::fs::write(home.path().join(".env"), "").expect("env");
    std::fs::write(
        home.path().join("config.toml"),
        "[[upstream]]\nname = \"a\"\nheaders = { X-Api-Key = \"unique-one }\n",
    )
    .expect("config");
    for args in [
        &["server", "list"][..],
        &["config", "check"],
        &["serve", "--host", "127.0.0.1", "--port", "0"],
    ] {
        let output = labby(home.path(), args).output().expect("run labby");
        let text = output_text(&output);
        assert!(!output.status.success(), "{args:?}: {text}");
        assert!(!text.contains("unique-"), "{args:?}: {text}");
        assert!(text.contains("line 3"), "{args:?}: {text}");
    }
}

#[cfg(unix)]
#[test]
fn preflight_checks_fail_on_what_serve_refuses() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().expect("labby home");
    let check = |args: &[&str], expected: &str| {
        let output = labby(home.path(), args).output().expect("run labby");
        let text = output_text(&output);
        // `setup check` states its verdict in the report itself.
        if args == ["setup", "check"] {
            assert!(text.contains("blocking_failure"), "{args:?}: {text}");
        } else {
            assert!(!output.status.success(), "{args:?} must fail: {text}");
        }
        assert!(text.contains(expected), "{args:?}: {text}");
    };
    std::fs::write(
        home.path().join("config.toml"),
        "[[upstream]]\nname = \"fix\"\ncommand = \"/opt/x/my-mcp\"\n",
    )
    .expect("config");
    for args in [&["config", "check"][..], &["setup", "check"], &["doctor"]] {
        check(args, "/opt/x/my-mcp");
    }

    std::fs::write(home.path().join("config.toml"), GOOD_CONFIG).expect("config");
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o775)).expect("mode");
    for args in [
        &["config", "check"][..],
        &["setup", "check"],
        &["doctor"],
        &["serve", "--host", "127.0.0.1", "--port", "0"],
    ] {
        check(args, "chmod go-w");
    }
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let output = labby(home.path(), &["config", "check"])
        .output()
        .expect("run labby");
    assert!(output.status.success(), "{}", output_text(&output));

    // What guided setup saved in `.env`, read as serve reads it.
    std::fs::write(
        home.path().join(".env"),
        "LABBY_AUTH_ADMIN_EMAIL=not-an-address\nLABBY_PUBLIC_URL=http://127.0.0.1:8765\nLABBY_GOOGLE_CLIENT_ID=id\nLABBY_GOOGLE_CLIENT_SECRET=secret\n",
    )
    .expect("env");
    let output = labby(home.path(), &["setup", "check"])
        .env("LABBY_AUTH_MODE", "oauth")
        .output()
        .expect("run labby");
    let text = output_text(&output);
    assert!(text.contains("blocking_failure"), "{text}");
    assert!(text.contains("LABBY_AUTH_ADMIN_EMAIL"), "{text}");
}

#[test]
fn a_route_that_lists_a_retired_service_still_starts_and_is_reported() {
    let home = tempfile::tempdir().expect("labby home");
    std::fs::write(
        home.path().join("config.toml"),
        "[[protected_mcp_routes]]\nname = \"ops\"\nenabled = true\npublic_host = \"labby.example.invalid\"\npublic_path = \"/mcp/ops\"\nscopes = [\"lab\"]\n[protected_mcp_routes.target]\nkind = \"gateway_subset\"\nservices = [\"fs\", \"gateway\"]\n",
    )
    .expect("config");
    let output = labby(home.path(), &["config", "check"])
        .output()
        .expect("run labby");
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("no longer has: `fs`"), "{text}");
    let served = Served::start(home.path()).expect("serve must start");
    assert!(
        served.log().contains("no longer has: `fs`"),
        "{}",
        served.log()
    );
}

/// `labby serve`, held at a known point of its start: a named pipe in place of
/// `.env` keeps it waiting until [`HeldServe::release`]. Dropping it kills it.
#[cfg(unix)]
struct HeldServe {
    child: std::process::Child,
    pipe: Option<std::fs::File>,
    log: std::path::PathBuf,
    deadline: std::time::Instant,
    homes: [tempfile::TempDir; 2],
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
            homes: [labby_home, user_home],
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
        serve
    }

    fn send(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.child.id()).expect("pid"));
        nix::sys::signal::kill(pid, signal).expect("send signal");
    }

    /// Let the start go on with this content of `.env`.
    fn release(&mut self, env: &[u8]) {
        use std::io::Write as _;

        // Startup inspects the file before loading it. Both reads must see
        // the same bytes, even when the first one only checks the log path.
        let env_file = self.homes[0].path().join(".env");
        let plain = env_file.with_extension("plain");
        std::fs::write(&plain, env).expect("write .env");
        std::fs::rename(&plain, &env_file).expect("replace .env");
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
    let status = loop {
        if let Some(status) = serve.child.try_wait().expect("check labby") {
            break status;
        }
        assert!(
            std::time::Instant::now() < serve.deadline,
            "{}",
            serve.log()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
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

/// Starts a daemon that stops at its invalid upstream, after startup cleanup.
#[cfg(unix)]
#[test]
fn serve_removes_only_its_own_abandoned_temporary_files() {
    let labby_home = tempfile::tempdir().expect("labby home");
    let user_home = tempfile::tempdir().expect("user home");
    let root = labby_home.path();
    write_invalid_config(root, "/labby-home-command");
    let abandoned = root.join(".labby-tmp-AbC123");
    std::fs::write(&abandoned, "TOKEN=copy").expect("write abandoned file");
    let unattributed = root.join(".tmpAbC123");
    std::fs::write(&unattributed, "whose").expect("write unattributed file");
    let live_path = root.join(".labby-tmp-AbC124");
    std::fs::write(&live_path, "in progress").expect("write live file");
    let live = std::fs::File::open(&live_path).expect("open live file");
    live.lock().expect("lock live file");

    let output = run_serve(root, user_home.path());

    assert!(!output.status.success(), "invalid config must fail startup");
    assert!(!abandoned.exists(), "an ended write must be cleaned up");
    assert!(live_path.exists(), "a write in progress must be kept");
    assert!(
        unattributed.exists(),
        "a file of unknown origin must be kept"
    );
}
