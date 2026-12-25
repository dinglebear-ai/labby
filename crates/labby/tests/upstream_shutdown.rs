//! A stopping Labby takes its stdio upstream processes with it, including one
//! that ignores both the end of its input and `SIGTERM`.
#![cfg(all(unix, feature = "gateway", feature = "proxy-testkit"))]
#![allow(dead_code, clippy::panic)]

#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_labby.rs"]
mod live_labby;

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::Duration;

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use rmcp::{ServiceExt as _, model::CallToolRequestParams};

/// Longer than the bounded upstream drain plus the runtime's own shutdown.
const EXIT_DEADLINE: Duration = Duration::from_secs(30);
const CALL: &str = "return await callTool('stubborn::forge.safe', {query: 'shutdown'});";

/// An MCP server that keeps running after its input ends and ignores SIGTERM.
struct StubbornUpstream {
    _root: tempfile::TempDir,
    command: PathBuf,
    pids: PathBuf,
}

impl StubbornUpstream {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("fixture root");
        let command = root.path().join("stubborn-upstream");
        let pids = root.path().join("pids");
        std::fs::write(
            &command,
            format!(
                "#!/bin/sh\ntrap '' TERM\necho \"$$ $PPID\" > '{pids}.tmp'\n\
                 mv '{pids}.tmp' '{pids}'\n'{fixture}' --forge\nexec sleep 300\n",
                pids = pids.display(),
                fixture = env!("CARGO_BIN_EXE_stdio-mcp-fixture"),
            ),
        )
        .expect("write fixture");
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Self {
            _root: root,
            command,
            pids,
        }
    }

    fn config(&self) -> String {
        let command = serde_json::to_string(&self.command).expect("quoted command");
        format!(
            "[gateway]\nextra_stdio_commands = [{command}]\n[code_mode]\nenabled = true\n\
             [[upstream]]\nname = \"stubborn\"\nenabled = true\ncommand = {command}\n"
        )
    }

    /// The upstream's own process id and that of the Labby which started it.
    fn pids(&self) -> (i32, i32) {
        let pids = std::fs::read_to_string(&self.pids).expect("upstream was started");
        let (own, parent) = pids.trim().split_once(' ').expect("two process ids");
        (own.parse().unwrap(), parent.parse().unwrap())
    }

    async fn assert_stopped(&self) {
        let (own, _) = self.pids();
        // The process table may lag the kill by a moment.
        for _ in 0..40 {
            if !running(own) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("upstream {own} is still running after Labby stopped");
    }
}

impl Drop for StubbornUpstream {
    fn drop(&mut self) {
        if self.pids.exists() {
            let _ = killpg(Pid::from_raw(self.pids().0), Signal::SIGKILL);
        }
    }
}

/// Whether PID runs; an exited process nobody has collected yet does not count.
fn running(pid: i32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    let state = String::from_utf8_lossy(&output.stdout);
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

#[tokio::test]
async fn hosted_server_stops_a_stubborn_stdio_upstream_when_it_exits() {
    let upstream = StubbornUpstream::new();
    let server = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .config(upstream.config())
        .start()
        .await
        .expect("isolated gateway starts");
    server
        .bind_team_gateway_credential("stubborn")
        .await
        .expect("team binding");
    let home = server.root().join("client-home");
    std::fs::create_dir_all(home.join("tmp")).expect("client home");
    let mut command = tokio::process::Command::from(live_labby::isolated_command(&home));
    command
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args(["code", "run", "--code", CALL, "--json"]);
    server.authorize_cli(&mut command);
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("CLI deadline")
        .expect("CLI starts");
    assert!(
        output.status.success(),
        "{}",
        evidence::sanitize(&String::from_utf8_lossy(&output.stderr))
    );

    let (own, daemon) = upstream.pids();
    assert!(running(own));
    kill(Pid::from_raw(daemon), Signal::SIGTERM).expect("stop the owned daemon");
    tokio::time::timeout(EXIT_DEADLINE, async {
        while running(daemon) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon exits in bounded time");
    upstream.assert_stopped().await;
    drop(server.finish().await);
}

/// Start `labby mcp`, use the upstream once, then stop Labby with STOP.
async fn stdio_server_stops_upstream(signal: Option<Signal>) {
    let upstream = StubbornUpstream::new();
    let home = tempfile::tempdir().expect("home");
    let labby_home = home.path().join(".labby");
    std::fs::create_dir_all(&labby_home).expect("LABBY_HOME");
    std::fs::create_dir_all(home.path().join("tmp")).expect("TMPDIR");
    std::fs::write(labby_home.join("config.toml"), upstream.config()).expect("config");
    let mut command = tokio::process::Command::from(live_labby::isolated_command(home.path()));
    let mut child = command
        .arg("mcp")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("labby mcp starts");
    let pid = Pid::from_raw(child.id().expect("pid").cast_signed());
    let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let client = tokio::time::timeout(Duration::from_secs(60), ().serve(transport))
        .await
        .expect("handshake deadline")
        .expect("handshake");
    let arguments = serde_json::json!({ "code": CALL });
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        client.call_tool(
            CallToolRequestParams::new("codemode")
                .with_arguments(arguments.as_object().unwrap().clone()),
        ),
    )
    .await
    .expect("call deadline")
    .expect("call");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert!(running(upstream.pids().0), "{result:?}");

    let mut client = Some(client);
    if let Some(signal) = signal {
        kill(pid, signal).expect("signal the owned server");
    } else {
        client.take().unwrap().cancel().await.expect("close client");
        // Clients follow the closed input with SIGTERM when a server lingers.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = kill(pid, Signal::SIGTERM);
    }
    let status = tokio::time::timeout(EXIT_DEADLINE, child.wait())
        .await
        .expect("the server exits in bounded time")
        .expect("exit status");
    assert!(
        status.success(),
        "a requested stop is not a failure: {status}"
    );
    upstream.assert_stopped().await;
}

#[tokio::test]
async fn stdio_server_stops_a_stubborn_upstream_when_its_client_leaves() {
    stdio_server_stops_upstream(None).await;
}

#[tokio::test]
async fn stdio_server_stops_a_stubborn_upstream_on_sigterm() {
    stdio_server_stops_upstream(Some(Signal::SIGTERM)).await;
}

#[tokio::test]
async fn stdio_server_stops_a_stubborn_upstream_on_ctrl_c() {
    stdio_server_stops_upstream(Some(Signal::SIGINT)).await;
}
