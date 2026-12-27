//! A bearer token saved in an installation `.env` stays bound to its server.
//!
//! These tests drive the real binary because the binding depends on where a
//! value came from: the caller's environment or the `.env` loaded at startup.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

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
