//! Process contract of the stdio MCP server a client starts with `labby mcp`.
//!
//! - it answers an MCP `initialize` request on stdout;
//! - it exits when its client closes the pipes.
//!
//! The other direction, the stdio servers Labby itself starts, is tested where
//! it lives, in `labby-gateway`: `upstream::pool::connect_stdio_tests` for the
//! environment they get, `upstream::process_guard` and
//! `upstream::pool::recovery` for how they are ended.

#![allow(clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Covers a cold start on a loaded machine as well as the exit.
const EXIT_DEADLINE: Duration = Duration::from_secs(30);

/// `labby mcp` on pipes, ended with the test whatever its outcome.
struct StdioServer {
    child: Child,
    _home: tempfile::TempDir,
}

impl StdioServer {
    fn start() -> Self {
        let home = tempfile::tempdir().expect("isolated home");
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_labby"))
            .arg("mcp")
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("LABBY_HOME", home.path())
            // Serve here rather than through an installed Labby.
            .env("LABBY_SERVER_URL", "")
            .env("CLAUDE_PLUGIN_OPTION_SERVER_URL", "")
            .env("LABBY_MCP_HTTP_PORT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start labby mcp");
        Self { child, _home: home }
    }

    /// The server's exit status, reaped here. An exited child that nobody has
    /// waited for still has its PID, so a signal-0 probe cannot tell.
    fn exit_status(&mut self) -> ExitStatus {
        let deadline = Instant::now() + EXIT_DEADLINE;
        loop {
            if let Some(status) = self.child.try_wait().expect("wait for labby mcp") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "labby mcp still runs {EXIT_DEADLINE:?} after its pipes were closed"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for StdioServer {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

#[test]
fn stdio_server_exits_after_its_pipes_close() {
    let mut server = StdioServer::start();
    drop(server.child.stdin.take());
    drop(server.child.stdout.take());
    // No session was opened, so the status may report that.
    server.exit_status();
}

#[test]
fn stdio_server_answers_initialize_and_exits_with_its_client() {
    let mut server = StdioServer::start();
    let mut stdin = server.child.stdin.take().expect("piped stdin");
    let stdout = server.child.stdout.take().expect("piped stdout");

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "0.0.1" }
        }
    });
    writeln!(stdin, "{request}").expect("send initialize");

    // Read on a thread, so that a silent server fails the test by its deadline.
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        let read = BufReader::new(stdout).read_line(&mut line);
        drop(sender.send(read.map(|_| line)));
    });
    let line = receiver
        .recv_timeout(EXIT_DEADLINE)
        .expect("an answer to initialize in time")
        .expect("read the answer");
    let response: serde_json::Value = serde_json::from_str(&line).expect("one JSON line");
    assert_eq!(response["jsonrpc"], "2.0", "{response}");
    assert_eq!(response["id"], 1, "{response}");
    assert_eq!(
        response["result"]["protocolVersion"], "2025-06-18",
        "{response}"
    );
    assert!(response["result"]["serverInfo"].is_object(), "{response}");
    assert!(response["result"]["capabilities"].is_object(), "{response}");

    let initialized = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    writeln!(stdin, "{initialized}").expect("send initialized");
    drop(stdin);
    reader.join().expect("reader thread");
    let status = server.exit_status();
    assert!(status.success(), "a closed session is no error: {status}");
}
