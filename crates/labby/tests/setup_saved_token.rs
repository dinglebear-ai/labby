//! A bearer token saved in an installation `.env` stays bound to its server.
//!
//! These tests drive the real binary because the binding depends on where a
//! value came from: the caller's environment or the `.env` loaded at startup.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const TOKEN: &str = "LABBY_MCP_HTTP_TOKEN";
const SERVER_URL: &str = "LABBY_SERVER_URL";

struct Home {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("state");
        Self { _temp: temp, root }
    }

    fn with_env(body: &str) -> Self {
        let home = Self::new();
        let created = home.run(&["--json", "setup", "repair"]);
        assert!(created.status.success(), "{}", text(&created));
        std::fs::write(home.env_path(), body).unwrap();
        home
    }

    fn env_path(&self) -> PathBuf {
        self.root.join(".env")
    }

    fn env_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.env_path()).ok()
    }

    fn saved(&self, key: &str) -> Option<String> {
        dotenvy::from_path_iter(self.env_path())
            .ok()?
            .filter_map(Result::ok)
            .find_map(|(name, value)| (name == key).then_some(value))
    }

    /// The binary with none of the test runner's own environment.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", self.root.parent().unwrap())
            .env("LABBY_HOME", &self.root)
            .current_dir(self.root.parent().unwrap())
            .stdin(Stdio::null());
        // Windows processes need these to open sockets and temporary files.
        for name in ["SystemRoot", "TEMP", "TMP", "USERPROFILE"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn connect(&self, server: &str, oauth: &str) -> Output {
        self.run(&[
            "--json",
            "setup",
            "--role",
            "client",
            "--server-url",
            server,
            "--oauth",
            oauth,
            "--yes",
        ])
    }

    fn connect_with_token(&self, server: &str, token: &str) -> Output {
        self.command(&[
            "--json",
            "setup",
            "--role",
            "client",
            "--server-url",
            server,
            "--yes",
        ])
        .env(TOKEN, token)
        .output()
        .unwrap()
    }

    fn configure_server(&self, extra: &[&str]) -> Output {
        let mut args = vec!["--json", "setup", "--role", "server", "--yes"];
        args.extend(extra);
        self.run(&args)
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn unused_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// An HTTPS origin nothing listens on, so sign-in fails without any network.
fn unreachable_server() -> String {
    format!("https://127.0.0.1:{}", unused_port())
}

struct Serving(std::process::Child);

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// Start `labby serve` and wait until it listens on `port`.
async fn serve(home: &Home, args: &[&str], port: u16) -> Serving {
    let log_path = home.root.parent().unwrap().join("serve.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut serving = Serving(
        home.command(args)
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap(),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return serving;
        }
        let exited = serving.0.try_wait().unwrap();
        assert!(
            exited.is_none() && std::time::Instant::now() < deadline,
            "serve did not listen on {port} (exit {exited:?}): {}",
            std::fs::read_to_string(&log_path).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn initialize_status(port: u16, token: Option<&str>) -> u16 {
    drop(rustls::crypto::ring::default_provider().install_default());
    let mut request = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        );
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap().status().as_u16()
}

#[test]
fn client_setup_never_carries_a_saved_token_to_another_server() {
    // The token this computer's own server accepts.
    let server = Home::new();
    assert!(server.configure_server(&[]).status.success());
    let before = server.env_bytes().unwrap();
    let refused = server.connect("https://gateway-a.example", "none");
    assert!(!refused.status.success(), "{}", text(&refused));
    assert_eq!(server.env_bytes().unwrap(), before);

    // The token of a previously selected gateway.
    let client = Home::new();
    let first = client.connect_with_token("https://gateway-a.example", "token-a");
    assert!(first.status.success(), "{}", text(&first));
    let before = client.env_bytes().unwrap();
    let refused = client.connect("https://gateway-b.example", "none");
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(text(&refused).contains(TOKEN), "{}", text(&refused));
    assert_eq!(client.env_bytes().unwrap(), before);

    // Returning to the same gateway may use its own saved token.
    let again = client.connect("https://gateway-a.example/", "none");
    assert!(again.status.success(), "{}", text(&again));
    assert_eq!(client.saved(TOKEN).as_deref(), Some("token-a"));

    // A token the caller supplies now is accepted for the new gateway.
    let moved = client.connect_with_token("https://gateway-b.example", "token-b");
    assert!(moved.status.success(), "{}", text(&moved));
    assert_eq!(
        client.saved(SERVER_URL).as_deref(),
        Some("https://gateway-b.example")
    );
    assert_eq!(client.saved(TOKEN).as_deref(), Some("token-b"));
}

#[test]
fn a_failed_sign_in_leaves_the_saved_connection_unchanged() {
    let client = Home::new();
    let first = client.connect_with_token("https://gateway-a.example", "token-a");
    assert!(first.status.success(), "{}", text(&first));
    let before = client.env_bytes().unwrap();
    let failed = client.connect(&unreachable_server(), "google");
    assert!(!failed.status.success(), "{}", text(&failed));
    assert_eq!(client.env_bytes().unwrap(), before);

    let fresh = Home::new();
    let failed = fresh.connect(&unreachable_server(), "google");
    assert!(!failed.status.success(), "{}", text(&failed));
    assert!(fresh.env_bytes().is_none());
}

#[test]
fn client_setup_never_replaces_a_local_servers_token() {
    let home = Home::new();
    assert!(home.configure_server(&[]).status.success());
    let before = home.env_bytes().unwrap();
    for output in [
        home.connect(&unreachable_server(), "google"),
        home.connect_with_token("https://gateway-a.example", "token-a"),
    ] {
        assert!(!output.status.success(), "{}", text(&output));
        assert!(text(&output).contains("LABBY_HOME"), "{}", text(&output));
        assert_eq!(home.env_bytes().unwrap(), before);
    }
}

#[test]
fn server_setup_never_shares_a_token_with_a_connected_gateway() {
    for connection in [
        "LABBY_SERVER_URL=https://gateway-a.example\nLABBY_MCP_HTTP_TOKEN=token-a\n",
        "LABBY_SERVER_URL=https://gateway-a.example\nLABBY_MCP_HTTP_TOKEN=\n",
    ] {
        let home = Home::with_env(connection);
        let refused = home.configure_server(&[]);
        assert!(!refused.status.success(), "{}", text(&refused));
        assert!(text(&refused).contains("LABBY_HOME"), "{}", text(&refused));
        assert_eq!(home.env_bytes().unwrap(), connection.as_bytes());
    }
}

#[test]
fn bearer_server_setup_validates_the_public_url_before_writing() {
    for invalid in [
        "labby.example.com",
        "ht tp://junk",
        "ftp://labby.example.com",
        "https://user:secret@labby.example.com",
        "",
    ] {
        let home = Home::new();
        let refused = home.configure_server(&["--public-url", invalid]);
        assert!(!refused.status.success(), "{invalid:?}: {}", text(&refused));
        assert!(home.env_bytes().is_none(), "{invalid:?}");
    }

    // A bearer server on a private network may use plain HTTP, and a later run
    // accepts what this one saved.
    let home = Home::new();
    let accepted = home.configure_server(&["--public-url", "http://labby.internal:8765/"]);
    assert!(accepted.status.success(), "{}", text(&accepted));
    assert_eq!(
        home.saved("LABBY_PUBLIC_URL").as_deref(),
        Some("http://labby.internal:8765")
    );
    let again = home.configure_server(&[]);
    assert!(again.status.success(), "{}", text(&again));
}

#[test]
fn an_invalid_saved_public_url_is_reported_with_its_key_and_file() {
    let home = Home::with_env("LABBY_PUBLIC_URL=labby.example.com\n");
    let refused = home.configure_server(&[]);
    let message = text(&refused);
    assert!(!refused.status.success(), "{message}");
    assert!(message.contains("LABBY_PUBLIC_URL"), "{message}");
    assert!(
        message.contains(home.env_path().to_str().unwrap()),
        "{message}"
    );
}

#[tokio::test]
async fn serve_generates_a_token_when_the_existing_env_has_none() {
    for body in [
        "",
        "# kept\nAPPRISE_URL=http://localhost\n",
        "LABBY_MCP_HTTP_TOKEN=\n",
    ] {
        let home = Home::with_env(body);
        let port = unused_port();
        let flag = port.to_string();
        let args = ["serve", "--host", "127.0.0.1", "--port", flag.as_str()];
        let serving = serve(&home, &args, port).await;
        assert_eq!(initialize_status(port, None).await, 401, "{body:?}");
        let token = home.saved(TOKEN).expect("generated token");
        assert_eq!(token.len(), 64);
        assert_eq!(initialize_status(port, Some(&token)).await, 200, "{body:?}");
        if body.contains("APPRISE_URL") {
            let raw = std::fs::read_to_string(home.env_path()).unwrap();
            assert!(raw.starts_with(body), "{raw}");
        }
        drop(serving);

        // The next start keeps the same token.
        let _serving = serve(&home, &args, port).await;
        assert_eq!(home.saved(TOKEN).as_deref(), Some(token.as_str()));
        assert_eq!(initialize_status(port, None).await, 401, "{body:?}");
    }
}

#[test]
fn serve_refuses_to_save_a_token_beside_another_servers_address() {
    let connection = "LABBY_SERVER_URL=https://gateway-a.example\nLABBY_MCP_HTTP_TOKEN=\n";
    let home = Home::with_env(connection);
    let port = unused_port().to_string();
    let mut child = home
        .command(&["serve", "--host", "127.0.0.1", "--port", &port])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    while child.try_wait().unwrap().is_none() {
        let started = std::time::Instant::now() > deadline || listens(&port);
        if started {
            child.kill().ok();
            child.wait().ok();
        }
        assert!(
            !started,
            "serve must refuse to start without authentication"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains(SERVER_URL), "{}", text(&output));
    assert_eq!(home.env_bytes().unwrap(), connection.as_bytes());
}

fn listens(port: &str) -> bool {
    std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_ok()
}

#[tokio::test]
async fn first_run_keeps_the_listener_that_config_toml_selects() {
    let home = Home::with_env("");
    std::fs::remove_file(home.env_path()).unwrap();
    let port = unused_port();
    write_config(
        &home.root,
        &format!("[mcp]\ntransport = \"http\"\nhost = \"127.0.0.1\"\nport = {port}\n"),
    );
    drop(serve(&home, &["serve"], port).await);
    let token = home.saved(TOKEN).expect("generated token");
    for key in [
        "LABBY_MCP_TRANSPORT",
        "LABBY_MCP_HTTP_HOST",
        "LABBY_MCP_HTTP_PORT",
    ] {
        assert_eq!(home.saved(key), None, "{key}");
    }
    let _serving = serve(&home, &["serve"], port).await;
    assert_eq!(initialize_status(port, None).await, 401);
    assert_eq!(initialize_status(port, Some(&token)).await, 200);
}

fn write_config(root: &Path, body: &str) {
    std::fs::write(root.join("config.toml"), body).unwrap();
}
