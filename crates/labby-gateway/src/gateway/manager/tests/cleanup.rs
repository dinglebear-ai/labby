#![allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
//! Upstream process cleanup: only processes the runtime journal proves this
//! installation started may be signalled.
#![allow(clippy::panic)]

use super::*;

fn stdio_upstream(name: &str, command: &str, args: Vec<&str>) -> UpstreamConfig {
    UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: name.to_string(),
        url: None,
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
        command: Some(command.to_string()),
        args: args.into_iter().map(str::to_string).collect(),
        env: BTreeMap::new(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    }
}

#[tokio::test]
async fn cleanup_upstream_processes_invalidates_cached_upstream_catalog() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let manager = GatewayManager::new(path, runtime.clone());
    let upstream = UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: "cleanup-cached-catalog".to_string(),
        url: None,
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
        command: Some("cleanup-cached-catalog-command".to_string()),
        args: Vec::new(),
        env: BTreeMap::new(),
        proxy_resources: true,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    };
    manager
        .replace_config_for_tests(vec![upstream.clone()])
        .await;

    let pool = Arc::new(UpstreamPool::new());
    pool.install_test_tools_for_upstream(
        &upstream,
        vec![rmcp::model::Tool::new(
            "open_quick_shell",
            "cached tool metadata",
            Arc::new(serde_json::Map::new()),
        )],
    )
    .await
    .expect("install cached tool");
    runtime.swap(Some(Arc::clone(&pool))).await;
    assert_eq!(pool.healthy_tools().await.len(), 1);

    manager
        .cleanup_upstream_processes(&upstream.name, false, false)
        .await
        .expect("cleanup");

    assert!(pool.healthy_tools().await.is_empty());
}

#[cfg(target_os = "linux")]
mod ownership {
    use super::*;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const NAME: &str = "owned-cleanup";
    const SLEEP: &str = "import time; time.sleep(120)";

    /// Fields after `comm` in `/proc/<pid>/stat`; `None` once the process is
    /// gone or only its zombie is left.
    fn stat(pid: u32) -> Option<Vec<String>> {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let fields: Vec<_> = raw
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        (fields[0] != "Z").then_some(fields)
    }

    fn alive(pid: u32) -> bool {
        stat(pid).is_some()
    }

    async fn eventually(what: &str, check: impl Fn() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{what}");
    }

    /// A process that outlived the parent that started it.
    struct Leftover {
        pid: u32,
        parent: u32,
    }

    impl Leftover {
        async fn spawn(script: &str) -> Self {
            let launcher = Command::new("sh")
                .args([
                    "-c",
                    "setsid python3 -c \"$1\" >/dev/null 2>&1 & echo $!",
                    "sh",
                    script,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn launcher");
            let parent = launcher.id();
            let output = launcher.wait_with_output().expect("launcher exits");
            let pid = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse()
                .expect("leftover pid");
            let leftover = Self { pid, parent };
            eventually("leftover leads its own group", || {
                stat(pid).is_some_and(|fields| fields[2] == pid.to_string())
            })
            .await;
            leftover
        }

        fn row(&self, upstream: &str) -> serde_json::Value {
            let ticks: u64 = stat(self.pid).expect("alive")[19].parse().expect("ticks");
            serde_json::json!({
                "upstream": upstream,
                "pid": self.pid,
                "pgid": self.pid,
                "process_start_ticks": ticks,
                "gateway_pid": self.parent,
            })
        }
    }

    impl Drop for Leftover {
        fn drop(&mut self) {
            // Usually already gone; the test decided the outcome.
            let _gone = crate::process::unix::terminate_process_group_sigkill(self.pid);
        }
    }

    async fn manager(dir: &std::path::Path, rows: Vec<serde_json::Value>) -> GatewayManager {
        std::fs::write(
            dir.join("config.runtime.json"),
            serde_json::json!({ "entries": rows }).to_string(),
        )
        .expect("write journal");
        let manager = GatewayManager::new(dir.join("config.toml"), GatewayRuntimeHandle::default());
        manager
            .replace_config_for_tests(vec![
                stdio_upstream(NAME, "python3", vec!["-c", SLEEP]),
                fixture_http_upstream("web"),
            ])
            .await;
        manager
    }

    #[tokio::test]
    async fn programs_the_gateway_did_not_start_are_never_signalled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = manager(dir.path(), Vec::new()).await;
        // One names Labby and the upstream in its arguments, the other runs the
        // upstream's exact command; each leads its own process group.
        let mut bystanders =
            [vec!["-c", SLEEP, "labby mcp", NAME], vec!["-c", SLEEP]].map(|args| {
                Command::new("python3")
                    .args(args)
                    .stdin(Stdio::null())
                    .process_group(0)
                    .spawn()
                    .expect("spawn bystander")
            });
        tokio::time::sleep(Duration::from_millis(200)).await;

        for name in ["web", NAME] {
            for aggressive in [false, true] {
                let view = manager
                    .cleanup_upstream_processes(name, aggressive, false)
                    .await
                    .expect("cleanup");
                assert_eq!(
                    (
                        view.gateway_matched,
                        view.local_matched,
                        view.aggressive_matched,
                        view.gateway_killed + view.local_killed + view.aggressive_killed,
                    ),
                    (0, 0, 0, 0),
                    "{view:?}"
                );
            }
        }
        for bystander in &mut bystanders {
            assert!(
                bystander.try_wait().expect("try_wait").is_none(),
                "an unrelated program must survive cleanup"
            );
            bystander.kill().expect("stop bystander");
            bystander.wait().expect("reap bystander");
        }
    }

    #[tokio::test]
    async fn a_journaled_leftover_and_its_group_are_reaped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = dir.path().join("member");
        let leftover = Leftover::spawn(&format!(
            "import subprocess, time\n\
             p = subprocess.Popen(['sleep', '120'])\n\
             open({member:?}, 'w').write(str(p.pid) + '.')\n\
             time.sleep(120)"
        ))
        .await;
        let read = || std::fs::read_to_string(&member).unwrap_or_default();
        eventually("group member started", || read().ends_with('.')).await;
        let member: u32 = read().trim_end_matches('.').parse().expect("member pid");
        let manager = manager(dir.path(), vec![leftover.row(NAME)]).await;

        let other = manager
            .cleanup_upstream_processes("web", true, false)
            .await
            .expect("cleanup of another upstream");
        assert_eq!(other.gateway_matched, 0);
        let preview = manager
            .cleanup_upstream_processes(NAME, false, true)
            .await
            .expect("preview");
        assert_eq!((preview.gateway_matched, preview.dry_run), (1, true));
        assert_eq!(preview.gateway_matches[0].pids, vec![leftover.pid]);
        assert!(
            alive(leftover.pid) && alive(member),
            "a preview stops nothing"
        );

        let view = manager
            .cleanup_upstream_processes(NAME, false, false)
            .await
            .expect("cleanup");
        assert_eq!((view.gateway_matched, view.gateway_killed), (1, 1));
        eventually("leftover and its group member stop", || {
            !alive(leftover.pid) && !alive(member)
        })
        .await;
        let again = manager
            .cleanup_upstream_processes(NAME, false, false)
            .await
            .expect("second cleanup");
        assert_eq!(again.gateway_matched, 0);
    }

    #[tokio::test]
    async fn detached_descendants_are_reaped_only_when_aggressive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let detached = dir.path().join("detached");
        let leftover = Leftover::spawn(&format!(
            "import subprocess, time\n\
             p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
             open({detached:?}, 'w').write(str(p.pid) + '.')\n\
             time.sleep(120)"
        ))
        .await;
        let read = || std::fs::read_to_string(&detached).unwrap_or_default();
        eventually("detached child started", || read().ends_with('.')).await;
        let detached: u32 = read().trim_end_matches('.').parse().expect("detached pid");
        let manager = manager(dir.path(), vec![leftover.row(NAME)]).await;

        let plain = manager
            .cleanup_upstream_processes(NAME, false, true)
            .await
            .expect("preview");
        assert_eq!(plain.aggressive_matched, 0);
        let view = manager
            .cleanup_upstream_processes(NAME, true, false)
            .await
            .expect("aggressive cleanup");
        assert_eq!((view.aggressive_matched, view.aggressive_killed), (1, 1));
        assert_eq!(view.aggressive_matches[0].pids, vec![detached]);
        eventually("the whole tree stops", || {
            !alive(leftover.pid) && !alive(detached)
        })
        .await;
    }

    #[tokio::test]
    async fn a_row_that_does_not_prove_ownership_is_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let leftover = Leftover::spawn(SLEEP).await;
        let row = leftover.row(NAME);
        let with = |field: &str, value: serde_json::Value| {
            let mut row = row.clone();
            row[field] = value;
            row
        };
        let parent: u32 = stat(leftover.pid).expect("alive")[1].parse().expect("ppid");
        for (why, row) in [
            ("recycled pid", with("process_start_ticks", 1.into())),
            (
                "no start identity",
                with("process_start_ticks", serde_json::Value::Null),
            ),
            (
                "no recorded gateway",
                with("gateway_pid", serde_json::Value::Null),
            ),
            ("its gateway still runs", with("gateway_pid", parent.into())),
            ("another upstream's row", with("upstream", "web".into())),
        ] {
            let manager = manager(dir.path(), vec![row]).await;
            let view = manager
                .cleanup_upstream_processes(NAME, true, false)
                .await
                .expect("cleanup");
            assert_eq!(view.gateway_matched, 0, "{why}");
            assert!(alive(leftover.pid), "{why}");
        }
        // This test process is journaled as a runtime: never signal ourselves.
        let own = std::process::id();
        let fields = stat(own).expect("self");
        let manager = manager(
            dir.path(),
            vec![serde_json::json!({
                "upstream": NAME, "pid": own, "pgid": own, "gateway_pid": 1,
                "process_start_ticks": fields[19].parse::<u64>().expect("ticks"),
            })],
        )
        .await;
        let view = manager
            .cleanup_upstream_processes(NAME, true, true)
            .await
            .expect("cleanup");
        assert_eq!(view.gateway_matched, 0);
    }

    #[tokio::test]
    async fn status_counts_as_stale_exactly_what_cleanup_would_stop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let leftover = Leftover::spawn(SLEEP).await;
        let mut copy = Command::new("python3")
            .args(["-c", SLEEP])
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn copy of the command");
        let manager = manager(dir.path(), vec![leftover.row(NAME)]).await;
        let stale = |rows: Vec<crate::gateway::types::GatewayMcpRuntimeView>| {
            rows.into_iter()
                .find(|row| row.name == NAME)
                .expect("row")
                .likely_stale_count
        };
        let scope = crate::gateway::params::GatewayEnrichmentScope::default();
        assert_eq!(
            stale(manager.mcp_runtime_list(None, &scope).await.expect("list")),
            1
        );
        manager
            .cleanup_upstream_processes(NAME, false, false)
            .await
            .expect("cleanup");
        eventually("leftover stops", || !alive(leftover.pid)).await;
        // Outlive the one-second process snapshot cache.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(
            stale(manager.mcp_runtime_list(None, &scope).await.expect("list")),
            0
        );
        copy.kill().expect("stop copy");
        copy.wait().expect("reap copy");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cleanup_result_masks_credentials_in_the_matched_command_line() {
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().expect("tempdir");
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    );
    let name = "cleanup-masked-command-line";
    let args = vec![
        "-c",
        "import time; time.sleep(60)",
        "cleanup-masked-command-line-server",
        "postgres://reader:unique-database-password@db.invalid/app",
        "--password",
        "unique split password",
    ];
    manager
        .replace_config_for_tests(vec![stdio_upstream(name, "python3", args.clone())])
        .await;
    let mut child = Command::new("python3")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stand-in");
    wait_for_exec(child.id()).await;

    let result = manager.cleanup_upstream_processes(name, true, true).await;
    drop(child.kill());
    drop(child.wait());

    let view = result.expect("cleanup preview");
    let shown = "python3 -c import time; time.sleep(60) cleanup-masked-command-line-server \
                 [REDACTED]db.invalid/app --password [redacted]";
    assert_eq!(view.gateway_matches.len(), 1, "{view:?}");
    assert_eq!(view.gateway_matches[0].pattern, shown);
    assert_eq!(view.gateway_matches[0].pids, vec![child.id()]);
    let aggressive = view
        .aggressive_matches
        .iter()
        .map(|matched| matched.pattern.as_str())
        .collect::<Vec<_>>();
    assert_eq!(aggressive, vec![name, shown]);
    let serialized = serde_json::to_string(&view).expect("serialize");
    assert!(!serialized.contains("unique"), "{serialized}");
}

/// `spawn` can return before the child's own command line is visible in `/proc`.
#[cfg(target_os = "linux")]
async fn wait_for_exec(pid: u32) {
    for _ in 0..100 {
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        if cmdline.starts_with(b"python3\0") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("stand-in process never started");
}
