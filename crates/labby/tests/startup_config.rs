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

    for output in [&serve, &check] {
        let text = output_text(output);
        assert!(!output.status.success(), "{text}");
        assert!(text.contains(store.to_str().unwrap()), "{text}");
        assert!(
            text.contains("inside the system directory `/dev`"),
            "{text}"
        );
    }
    assert!(!store.exists());
}
