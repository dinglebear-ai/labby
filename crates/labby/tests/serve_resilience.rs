//! What a running `labby serve` and the offline diagnostics do when a file, a
//! client or a second process misbehaves. Every process here uses a throwaway
//! home and a loopback port.
#![cfg(all(unix, feature = "gateway"))]
#![allow(clippy::panic)]

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TOKEN: &str = "serve-resilience-0123456789abcdef0123456789abcdef";

fn private_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".labby")).unwrap();
    set_mode(&home.path().join(".labby"), 0o700);
    home
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    set_mode(path, 0o600);
}

fn with_environment(mut command: Command, home: &Path) -> Command {
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("NO_COLOR", "1")
        .env("LABBY_AUTH_MODE", "bearer")
        .env("LABBY_MCP_HTTP_TOKEN", TOKEN)
        .current_dir(home);
    if let Some(profile_file) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile_file);
    }
    command
}

/// `labby ARGS` with only `HOME` set, as in the service account's own shell.
fn labby(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
    command.args(args).stdin(Stdio::null());
    with_environment(command, home)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Daemon {
    child: Child,
    port: u16,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

struct Reply {
    status: u16,
    headers: String,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| panic!("{error}: {}", self.body))
    }
}

fn request(port: u16, target: &str, headers: &[(&str, &str)]) -> std::io::Result<Reply> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut head = format!("GET {target} HTTP/1.0\r\nConnection: close\r\n");
    if !headers.iter().any(|(name, _)| *name == "Host") {
        head.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    // HTTP/1.0 keeps the body free of chunk sizes.
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let (headers, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    Ok(Reply {
        status: headers
            .split_whitespace()
            .nth(1)
            .and_then(|status| status.parse().ok())
            .unwrap_or_default(),
        headers: headers.to_owned(),
        body: body.to_owned(),
    })
}

/// Start `labby serve`, through `shell_prefix` when a limit is to be set first,
/// and wait until it answers.
fn start(home: &Path, shell_prefix: &str, environment: &[(&str, &Path)]) -> Daemon {
    let port = free_port();
    let mut command = Command::new("sh");
    command.args([
        "-c",
        &format!("{shell_prefix} exec \"$0\" serve --host 127.0.0.1 --port \"$1\""),
        env!("CARGO_BIN_EXE_labby"),
        &port.to_string(),
    ]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(home.join("serve.stderr")).unwrap());
    let mut command = with_environment(command, home);
    for (name, value) in environment {
        command.env(name, value);
    }
    let mut daemon = Daemon {
        child: command.spawn().unwrap(),
        port,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if request(port, "/health", &[]).is_ok_and(|reply| reply.status == 200) {
            return daemon;
        }
        let exited = daemon.child.try_wait().unwrap();
        assert!(
            exited.is_none() && Instant::now() < deadline,
            "labby serve did not start ({exited:?}): {}",
            std::fs::read_to_string(home.join("serve.stderr")).unwrap()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log_bytes(directory: &Path) -> u64 {
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum()
}

fn logs_contain(directory: &Path, text: &str) -> bool {
    std::fs::read_dir(directory).unwrap().any(|entry| {
        std::fs::read_to_string(entry.unwrap().path())
            .unwrap()
            .contains(text)
    })
}

/// The non-ok findings of one doctor run, as `service check: message`. Disk use
/// depends on the machine that runs the test, so it is left out.
fn doctor_problems(output: &Output) -> Vec<String> {
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["severity"] != "ok")
        .filter(|finding| {
            !finding["check"]
                .as_str()
                .is_some_and(|check| check.starts_with("disk:"))
        })
        .map(|finding| {
            format!(
                "{} {} {}: {}",
                finding["severity"].as_str().unwrap(),
                finding["service"].as_str().unwrap(),
                finding["check"].as_str().unwrap(),
                finding["message"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn client_request_ids_and_paths_stay_short_in_the_log() {
    let home = private_home();
    let logs = home.path().join("logs");
    let daemon = start(home.path(), "", &[("LABBY_LOG_DIR", &logs)]);

    let accepted = request(daemon.port, "/health", &[("X-Request-Id", "probe-1.a:b_c")]).unwrap();
    assert_eq!(accepted.header("x-request-id"), Some("probe-1.a:b_c"));

    std::thread::sleep(Duration::from_millis(300));
    let before = log_bytes(&logs);
    let oversized = "\"".repeat(100_000);
    let replaced = request(daemon.port, "/health", &[("X-Request-Id", &oversized)]).unwrap();
    assert_eq!(replaced.status, 200);
    let id = replaced.header("x-request-id").expect("a generated id");
    assert_eq!(id.len(), 36, "{}", &id[..id.len().min(80)]);
    let path = format!("/{}", "a".repeat(60_000));
    request(daemon.port, &path, &[]).unwrap();
    // MCP requests log their path and headers too.
    request(daemon.port, &format!("/mcp{path}"), &[]).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let grown = log_bytes(&logs) - before;
    assert!(grown < 20_000, "three requests wrote {grown} bytes");
}

#[test]
fn health_probes_do_not_fill_the_default_log() {
    let home = private_home();
    let logs = home.path().join("logs");
    let daemon = start(home.path(), "", &[("LABBY_LOG_DIR", &logs)]);
    std::thread::sleep(Duration::from_millis(500));
    for (target, id) in [
        ("/health", "probe-health"),
        ("/ready", "probe-ready"),
        ("/nope", "x"),
    ] {
        request(daemon.port, target, &[("X-Request-Id", id)]).unwrap();
    }
    // An ordinary route is still recorded.
    request(
        daemon.port,
        "/v1/gateway/actions",
        &[("X-Request-Id", "probe-route")],
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !logs_contain(&logs, "probe-route") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(logs_contain(&logs, "probe-route"));
    assert!(!logs_contain(&logs, "probe-health"));
    assert!(!logs_contain(&logs, "probe-ready"));
}

#[test]
fn idle_connections_do_not_lock_out_other_clients() {
    let home = private_home();
    let logs = home.path().join("logs");
    let daemon = start(home.path(), "ulimit -n 256;", &[("LABBY_LOG_DIR", &logs)]);
    let address = SocketAddr::from(([127, 0, 0, 1], daemon.port));
    let idle = (0..400)
        .map_while(|_| TcpStream::connect_timeout(&address, Duration::from_secs(2)).ok())
        .collect::<Vec<_>>();
    assert!(idle.len() > 200, "only {} connections opened", idle.len());
    for _ in 0..3 {
        let reply = request(daemon.port, "/health", &[]).expect("answered while others idle");
        assert_eq!(reply.status, 200);
    }
    assert!(logs_contain(&logs, "connection limit reached"));
    drop(idle);
}

#[test]
fn logs_command_reads_the_log_of_a_service_in_the_same_home() {
    let home = private_home();
    let root = home.path().join(".labby");
    // The packaged unit sets LABBY_LOG_DIR to this directory.
    let daemon = start(
        home.path(),
        "",
        &[("LABBY_HOME", &root), ("LABBY_LOG_DIR", &root.join("logs"))],
    );
    request(
        daemon.port,
        "/v1/gateway/actions",
        &[("X-Request-Id", "service-line")],
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let output = labby(home.path(), &["--json", "logs", "--query", "service-line"])
        .output()
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_ne!(result["matched"], 0, "{result}");
}

#[test]
fn log_directory_from_the_installation_env_file_is_used_by_writer_and_reader() {
    let home = private_home();
    let logs = home.path().join("elsewhere");
    write_private(
        &home.path().join(".labby/.env"),
        format!("LABBY_LOG_DIR={}\n", logs.display()).as_bytes(),
    );
    let daemon = start(home.path(), "", &[]);
    request(
        daemon.port,
        "/v1/gateway/actions",
        &[("X-Request-Id", "env-file-line")],
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(logs_contain(&logs, "env-file-line"));
    let output = labby(home.path(), &["--json", "logs", "--query", "env-file-line"])
        .output()
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_ne!(result["matched"], 0, "{result}");
}

#[test]
fn bearer_gateway_serves_without_a_usable_browser_session_store() {
    let home = private_home();
    let store = home.path().join(".labby/auth.db");
    write_private(&store, &[0x5a; 20_000]);
    let daemon = start(home.path(), "", &[]);
    let ready = request(daemon.port, "/ready", &[]).unwrap();
    assert_eq!(ready.status, 200, "{}", ready.body);
    let ready = ready.json();
    assert_eq!(ready["status"], "degraded");
    assert!(
        ready["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|code| code == "browser_sessions_unavailable"),
        "{ready}"
    );
    let authorization = format!("Bearer {TOKEN}");
    let actions = request(
        daemon.port,
        "/v1/gateway/actions",
        &[("Authorization", &authorization)],
    )
    .unwrap();
    assert_eq!(actions.status, 200, "{}", actions.body);
    let refused = request(daemon.port, "/v1/gateway/actions", &[]).unwrap();
    assert_eq!(refused.status, 401);
    // The damaged file is evidence for the operator, not something to replace.
    assert_eq!(std::fs::read(&store).unwrap(), [0x5a; 20_000]);
}

/// Ubuntu gives an ordinary login umask 002. Labby's own files must still pass
/// the export's check for state that others can write.
#[test]
fn state_can_be_exported_after_serving_under_a_group_writable_umask() {
    let home = private_home();
    let root = home.path().join(".labby");
    // An older Labby left these folders and the lock group-writable.
    let left_behind = root.join(".local/state/labby");
    std::fs::create_dir_all(&left_behind).unwrap();
    std::fs::write(left_behind.join("master.lock"), b"1\n").unwrap();
    for path in [
        ".local",
        ".local/state",
        ".local/state/labby",
        ".local/state/labby/master.lock",
    ] {
        let path = root.join(path);
        set_mode(&path, if path.is_dir() { 0o775 } else { 0o664 });
    }
    drop(start(home.path(), "umask 002;", &[("LABBY_HOME", &root)]));

    let key = home.path().join("recovery.key");
    write_private(&key, &[7; 32]);
    let output = labby(home.path(), &["state", "export", "--output"])
        .arg(home.path().join("backup"))
        .env("LABBY_HOME", &root)
        .env("LABBY_RECOVERY_KEY_PATH", &key)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unusable_agent_inbox_is_a_readiness_degradation() {
    let home = private_home();
    let directory = home.path().join(".labby/agent-notifications");
    std::fs::create_dir(&directory).unwrap();
    set_mode(&directory, 0o700);
    write_private(&directory.join("inbox.sqlite3"), &[0x5a; 20_000]);
    let daemon = start(home.path(), "", &[]);
    let ready = request(daemon.port, "/ready", &[]).unwrap().json();
    assert!(
        ready["degraded"].as_array().is_some_and(|codes| codes
            .iter()
            .any(|code| code == "agent_notifications_unavailable")),
        "{ready}"
    );
    let mut command = labby(home.path(), &["--json", "doctor"]);
    command.env("LABBY_MCP_HTTP_PORT", daemon.port.to_string());
    let problems = doctor_problems(&command.output().unwrap());
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("daemon:capability:agent_notifications_unavailable")),
        "{problems:?}"
    );
}

#[test]
fn doctor_tells_a_healthy_gateway_from_a_stopped_one() {
    let home = private_home();
    let port = free_port();
    write_private(
        &home.path().join(".labby/config.toml"),
        format!("[mcp]\nport = {port}\n").as_bytes(),
    );
    write_private(&home.path().join(".labby/.env"), b"# empty\n");
    let mut command = labby(home.path(), &["serve", "--host", "127.0.0.1"]);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let daemon = Daemon {
        child: command.spawn().unwrap(),
        port,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !request(port, "/ready", &[]).is_ok_and(|reply| reply.status == 200) {
        assert!(Instant::now() < deadline, "labby serve did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
    let running = labby(home.path(), &["--json", "doctor"]).output().unwrap();
    let running = doctor_problems(&running);
    // Enabling access control is a separate, explicit owner step.
    let unexpected = running
        .iter()
        .filter(|problem| !problem.contains(" access store: "))
        .collect::<Vec<_>>();
    assert_eq!(unexpected, Vec::<&String>::new());

    drop(daemon);
    let stopped = labby(home.path(), &["--json", "doctor"]).output().unwrap();
    assert_ne!(stopped.status.code(), Some(0));
    let stopped = doctor_problems(&stopped);
    assert!(
        stopped
            .iter()
            .any(|problem| problem.contains("gateway daemon")),
        "{stopped:?}"
    );
}

#[test]
fn doctor_and_setup_check_name_damaged_startup_files() {
    let home = private_home();
    let root = home.path().join(".labby");
    // A clean start and stop writes the healthy files first.
    drop(start(home.path(), "", &[]));
    let healthy = labby(home.path(), &["--json", "doctor"]).output().unwrap();
    assert!(
        !doctor_problems(&healthy)
            .iter()
            .any(|problem| problem.contains(" state:")),
        "{:?}",
        doctor_problems(&healthy)
    );

    let targets: Vec<PathBuf> = [
        "auth.db",
        "installation-id",
        "usage.db",
        "task-routes.db",
        "agent-notifications/inbox.sqlite3",
        "file-stash/metadata.sqlite3",
    ]
    .iter()
    .map(|name| root.join(name))
    .filter(|path| cfg!(target_os = "linux") || !path.ends_with("metadata.sqlite3"))
    .collect();
    for path in &targets {
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            drop(std::fs::remove_file(sidecar));
        }
        assert!(path.exists(), "{} was not created by serve", path.display());
        std::fs::write(path, [0x5a; 20_000]).unwrap();
    }
    let output = labby(home.path(), &["--json", "doctor"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let problems = doctor_problems(&output);
    for path in &targets {
        assert!(
            problems.iter().any(|problem| problem.starts_with("fail")
                && problem.contains(&path.display().to_string())),
            "{} is not reported: {problems:#?}",
            path.display()
        );
    }
    let check = labby(home.path(), &["--json", "setup", "check"])
        .output()
        .unwrap();
    let check = String::from_utf8_lossy(&check.stdout).into_owned();
    assert!(check.contains("installation-id"), "{check}");
    assert!(check.contains("auth.db"), "{check}");

    let refused = labby(
        home.path(),
        &["serve", "--host", "127.0.0.1", "--port", "0"],
    )
    .output()
    .unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&root.join("installation-id").display().to_string()),
        "{stderr}"
    );
}

#[test]
fn a_held_lifecycle_lock_names_its_holder() {
    let home = private_home();
    let port = free_port();
    write_private(
        &home.path().join(".labby/config.toml"),
        format!("[mcp]\nport = {port}\n").as_bytes(),
    );
    let mut command = labby(home.path(), &["mcp"]);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let holder = Daemon {
        child: command.spawn().unwrap(),
        port,
    };
    let lock = home.path().join(".labby/lifecycle.lock");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !lock.exists() {
        assert!(Instant::now() < deadline, "labby mcp did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let refused = labby(home.path(), &["serve", "--host", "127.0.0.1"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!("process {}", holder.child.id())) && stderr.contains("labby mcp"),
        "{stderr}"
    );
}

/// Answer HTTP requests with `answer(target)` and collect their heads.
fn fake_backend(
    answer: impl Fn(&str) -> String + Send + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&heads);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            let target = head.split(' ').nth(1).unwrap_or_default().to_owned();
            seen.lock().unwrap().push(head);
            drop(stream.write_all(answer(&target).as_bytes()));
        }
    });
    (port, heads)
}

fn response(status: &str, header: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{header}\r\n{body}",
        body.len()
    )
}

fn published_route(backend_port: u16) -> String {
    format!(
        r#"
[[upstream]]
name = "backend"
url = "http://127.0.0.1:{backend_port}/mcp"

[[protected_mcp_routes]]
name = "published"
public_host = "mcp.example.test"
public_path = "/published"
upstream = "backend"
"#
    )
}

#[test]
fn a_protected_route_passes_mcp_routing_headers_on() {
    let (backend_port, heads) = fake_backend(|_| response("200 OK", "", "named"));
    let home = private_home();
    write_private(
        &home.path().join(".labby/config.toml"),
        published_route(backend_port).as_bytes(),
    );
    let daemon = start(home.path(), "", &[]);
    let authorization = format!("Bearer {TOKEN}");
    let reply = request(
        daemon.port,
        "/published/named",
        &[
            ("Host", "mcp.example.test"),
            ("Authorization", &authorization),
            ("MCP-Protocol-Version", "2026-07-28"),
            ("Mcp-Name", "codemode"),
            ("Mcp-Param-Region", "us-west1"),
        ],
    )
    .unwrap();
    assert_eq!((reply.status, reply.body.as_str()), (200, "named"));
    let heads = heads.lock().unwrap();
    let head = heads
        .iter()
        .find(|head| head.starts_with("get /mcp/named "))
        .unwrap();
    assert!(head.contains("\r\nmcp-name: codemode\r\n"), "{head}");
    assert!(
        head.contains("\r\nmcp-param-region: us-west1\r\n"),
        "{head}"
    );
    assert!(
        !head.contains(TOKEN),
        "the caller's credential was passed on"
    );
}

#[test]
fn a_protected_route_backend_cannot_redirect_to_another_server() {
    let (other_port, other_heads) = fake_backend(|_| response("200 OK", "", "other server"));
    let (backend_port, _) = fake_backend(move |target| match target {
        "/mcp/away" => response(
            "302 Found",
            &format!("Location: http://127.0.0.1:{other_port}/private\r\n"),
            "",
        ),
        "/mcp/moved" => response("307 Temporary Redirect", "Location: /mcp/final\r\n", ""),
        "/mcp/final" => response("200 OK", "", "final"),
        _ => response("404 Not Found", "", ""),
    });
    let home = private_home();
    write_private(
        &home.path().join(".labby/config.toml"),
        published_route(backend_port).as_bytes(),
    );
    let daemon = start(home.path(), "", &[]);
    let authorization = format!("Bearer {TOKEN}");
    let call = |path: &str| {
        let headers = [
            ("Host", "mcp.example.test"),
            ("Authorization", authorization.as_str()),
        ];
        request(daemon.port, path, &headers).unwrap()
    };
    let moved = call("/published/moved");
    assert_eq!((moved.status, moved.body.as_str()), (200, "final"));
    let away = call("/published/away");
    assert_eq!((away.status, away.body.as_str()), (302, ""));
    assert!(other_heads.lock().unwrap().is_empty());
}

/// A small MCP server with one tool named `tool`, over HTTP.
fn tool_server(tool: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            std::thread::spawn(move || {
                let Some(message) = read_json_request(&mut stream) else {
                    return;
                };
                let result = match message["method"].as_str().unwrap_or_default() {
                    "server/discover" => serde_json::json!({
                        "resultType": "complete", "supportedVersions": ["2026-07-28"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": tool, "version": "1"},
                        "ttlMs": 0, "cacheScope": "private"
                    }),
                    "tools/list" => serde_json::json!({
                        "tools": [{"name": tool, "inputSchema": {"type": "object"}}]
                    }),
                    "tools/call" => serde_json::json!({
                        "content": [{"type": "text", "text": format!("{tool} ran")}]
                    }),
                    _ => {
                        drop(stream.write_all(response("202 Accepted", "", "").as_bytes()));
                        return;
                    }
                };
                let answer =
                    serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
                let answer = response(
                    "200 OK",
                    "Content-Type: application/json\r\n",
                    &answer.to_string(),
                );
                drop(stream.write_all(answer.as_bytes()));
            });
        }
    });
    port
}

fn read_json_request(stream: &mut TcpStream) -> Option<serde_json::Value> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).ok()?;
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|length| length.trim().parse().ok())?;
    let mut body = vec![0; length];
    stream.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn call_tool(port: u16, name: &str) -> String {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": {}, "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {}
        }}
    })
    .to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let head = format!(
        "POST /mcp HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
         Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: {name}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    String::from_utf8_lossy(&reply).into_owned()
}

/// A client keeps the tool names it was given while Labby restarts.
#[test]
fn listed_tools_can_be_called_right_after_a_restart() {
    let home = private_home();
    let config = format!(
        r#"
[code_mode]
enabled = false

[[upstream]]
name = "first"
url = "http://127.0.0.1:{}/mcp"

[[upstream]]
name = "second"
url = "http://127.0.0.1:{}/mcp"
"#,
        tool_server("alpha_tool"),
        tool_server("beta_tool"),
    );
    write_private(&home.path().join(".labby/config.toml"), config.as_bytes());
    let daemon = start(home.path(), "", &[]);

    for tool in ["alpha_tool", "beta_tool"] {
        let reply = call_tool(daemon.port, tool);
        assert!(reply.contains(&format!("{tool} ran")), "{reply}");
    }
}
