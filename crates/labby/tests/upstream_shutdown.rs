//! A stopping Labby takes its stdio upstream processes with it, including one
//! that ignores both the end of its input and `SIGTERM`, and what it started.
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
/// A stop on a signal waits for a running script only for a moment.
const CUT_DEADLINE: Duration = Duration::from_secs(15);
/// Runs for minutes when nothing cuts it.
const LONG_CALL: &str = "for (let i = 0; i < 30; i++) \
                         await callTool('stubborn::forge.pending', {}); return 1;";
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
                "#!/bin/sh\ntrap '' TERM\nsleep 300 &\necho \"$$ $PPID $!\" > '{pids}.tmp'\n\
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

    /// The process ids of the upstream, the Labby that started it and the
    /// upstream's own child.
    fn pids(&self) -> (i32, i32, i32) {
        let pids = std::fs::read_to_string(&self.pids).expect("upstream was started");
        let mut pids = pids.split_whitespace().map(|pid| pid.parse().unwrap());
        let mut next = || pids.next().expect("three process ids");
        (next(), next(), next())
    }

    async fn assert_stopped(&self) {
        let (own, _, child) = self.pids();
        // The process table may lag the kill by a moment.
        for _ in 0..40 {
            if !running(own) && !running(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("upstream {own} or its child {child} is still running after Labby stopped");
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

/// Run CALL and, with LONG, leave a second script running when the server stops.
async fn hosted_server_stops_upstream(long: bool, deadline: Duration) {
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
    let run = |script: &str| {
        let mut command = tokio::process::Command::from(live_labby::isolated_command(&home));
        command
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .args(["code", "run", "--code", script, "--json"]);
        server.authorize_cli(&mut command);
        command
    };
    let output = tokio::time::timeout(Duration::from_secs(60), run(CALL).output())
        .await
        .expect("CLI deadline")
        .expect("CLI starts");
    assert!(
        output.status.success(),
        "{}",
        evidence::sanitize(&String::from_utf8_lossy(&output.stderr))
    );

    let (own, daemon, _) = upstream.pids();
    assert!(running(own));
    let mut long_run = long.then(|| {
        run(LONG_CALL)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("CLI starts")
    });
    if let Some(run) = &mut long_run {
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(run.try_wait().expect("CLI status").is_none());
    }
    kill(Pid::from_raw(daemon), Signal::SIGTERM).expect("stop the owned daemon");
    tokio::time::timeout(deadline, async {
        while running(daemon) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon exits in bounded time");
    upstream.assert_stopped().await;
    drop(server.finish().await);
}

#[tokio::test]
async fn hosted_server_stops_a_stubborn_stdio_upstream_when_it_exits() {
    hosted_server_stops_upstream(false, EXIT_DEADLINE).await;
}

/// A running call gets 30 seconds; after that nothing waits for its script.
#[tokio::test]
async fn hosted_server_cuts_a_script_that_outlasts_the_shutdown_grace() {
    hosted_server_stops_upstream(true, Duration::from_secs(30) + CUT_DEADLINE).await;
}

/// A `labby mcp` with its client, after one call to the upstream.
struct StdioServer {
    upstream: StubbornUpstream,
    _home: tempfile::TempDir,
    child: tokio::process::Child,
    client: rmcp::service::RunningService<rmcp::RoleClient, ()>,
}

fn code(script: &str) -> CallToolRequestParams {
    let arguments = serde_json::json!({ "code": script });
    CallToolRequestParams::new("codemode").with_arguments(arguments.as_object().unwrap().clone())
}

impl StdioServer {
    async fn start() -> Self {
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
        let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let client = tokio::time::timeout(Duration::from_secs(60), ().serve(transport))
            .await
            .expect("handshake deadline")
            .expect("handshake");
        let result = tokio::time::timeout(Duration::from_secs(60), client.call_tool(code(CALL)))
            .await
            .expect("call deadline")
            .expect("call");
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert!(running(upstream.pids().0), "{result:?}");
        Self {
            upstream,
            _home: home,
            child,
            client,
        }
    }

    /// Leave a script running that calls the upstream for minutes.
    async fn start_long_call(&self) {
        let peer = self.client.peer().clone();
        let call = tokio::spawn(async move { peer.call_tool(code(LONG_CALL)).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!call.is_finished(), "{:?}", call.await);
    }

    fn signal(&self, signal: Signal) {
        let pid = self.child.id().expect("pid").cast_signed();
        kill(Pid::from_raw(pid), signal).expect("signal the owned server");
    }

    async fn assert_clean_stop(mut self, deadline: Duration) {
        let status = tokio::time::timeout(deadline, self.child.wait())
            .await
            .expect("the server exits in bounded time")
            .expect("exit status");
        assert!(
            status.success(),
            "a requested stop is not a failure: {status}"
        );
        self.upstream.assert_stopped().await;
    }
}

#[tokio::test]
async fn stdio_server_stops_a_stubborn_upstream_when_its_client_leaves() {
    let mut server = StdioServer::start().await;
    server.client.close().await.expect("close client");
    // Clients follow the closed input with SIGTERM when a server lingers.
    tokio::time::sleep(Duration::from_millis(500)).await;
    server.signal(Signal::SIGTERM);
    server.assert_clean_stop(EXIT_DEADLINE).await;
}

#[tokio::test]
async fn stdio_server_stops_a_stubborn_upstream_on_sigterm() {
    let server = StdioServer::start().await;
    server.signal(Signal::SIGTERM);
    server.assert_clean_stop(EXIT_DEADLINE).await;
}

#[tokio::test]
async fn stdio_server_stops_a_stubborn_upstream_on_repeated_ctrl_c() {
    let server = StdioServer::start().await;
    server.signal(Signal::SIGINT);
    tokio::time::sleep(Duration::from_millis(500)).await;
    server.signal(Signal::SIGINT);
    server.assert_clean_stop(EXIT_DEADLINE).await;
}

#[tokio::test]
async fn stdio_server_does_not_wait_for_a_running_script_on_sigterm() {
    let server = StdioServer::start().await;
    server.start_long_call().await;
    server.signal(Signal::SIGTERM);
    server.assert_clean_stop(CUT_DEADLINE).await;
}

#[tokio::test]
async fn stdio_server_does_not_wait_for_a_running_script_when_told_to_stop_after_its_client_left() {
    let mut server = StdioServer::start().await;
    server.start_long_call().await;
    server.client.close().await.expect("close client");
    tokio::time::sleep(Duration::from_secs(2)).await;
    server.signal(Signal::SIGTERM);
    server.assert_clean_stop(CUT_DEADLINE).await;
}
