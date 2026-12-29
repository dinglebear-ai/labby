//! Real-process negative qualification on an isolated configured installation.
//! This is not release-pair qualification: the same compiled image is used
//! for two process generations and automatic handoff is currently unsupported.
#![cfg(all(target_os = "linux", feature = "gateway", feature = "proxy-testkit"))]
#![allow(dead_code, clippy::panic)]

#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_labby.rs"]
mod live_labby;
#[cfg(feature = "skills")]
#[path = "support/mcp_primitives_qualification.rs"]
mod primitives;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::Path,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

const TRANSACTION: &str = "owned-rolling-fixture";

fn private_file(path: &Path, data: &[u8]) {
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

async fn control(home: &Path, request: Value) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        let socket = home.join("rolling-update.sock");
        let metadata = fs::symlink_metadata(&socket).unwrap();
        assert_eq!(metadata.mode() & 0o077, 0);
        let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let peer = stream.peer_cred().unwrap();
        assert_eq!(peer.uid(), fs::metadata(home).unwrap().uid());
        let mut line = serde_json::to_vec(&request).unwrap();
        line.push(b'\n');
        stream.write_all(&line).await.unwrap();
        let mut response = Vec::new();
        BufReader::new(stream)
            .take(4097)
            .read_until(b'\n', &mut response)
            .await
            .unwrap();
        assert!(response.len() <= 4096 && response.ends_with(b"\n"));
        let value: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["id"], request["id"]);
        assert_eq!(value["pid"].as_u64(), peer.pid().map(|pid| pid as u64));
        value
    })
    .await
    .expect("owned control deadline")
}

async fn cli(server: &live_labby::LiveLabbyGuard, args: &[&str]) -> Value {
    let home = server.root().join("client-home");
    fs::create_dir_all(home.join("tmp")).unwrap();
    let mut command = tokio::process::Command::from(live_labby::isolated_command(&home));
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .args(args)
        .arg("--json");
    if args.first() == Some(&"snippet") {
        server.authorize_unscoped_cli(&mut command);
    } else {
        server.authorize_cli(&mut command);
    }
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .expect("CLI deadline")
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        evidence::sanitize(&String::from_utf8_lossy(&output.stderr))
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

async fn state_output(root: &Path, args: &[&str]) -> std::process::Output {
    let mut command =
        tokio::process::Command::from(live_labby::isolated_command(&root.join("home")));
    command
        .env("LABBY_HOME", root.join("labby-home"))
        .env("LABBY_RECOVERY_KEY_PATH", root.join("recovery.key"))
        .env("TMPDIR", root.join("tmp"))
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .arg("--json")
        .arg("state")
        .args(args);
    tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .expect("state deadline")
        .unwrap()
}

async fn state(root: &Path, args: &[&str]) -> Value {
    let output = state_output(root, args).await;
    assert!(
        output.status.success(),
        "state {args:?}: {}",
        evidence::sanitize(&String::from_utf8_lossy(&output.stderr))
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

async fn call_fixture(server: &live_labby::LiveLabbyGuard, calls: &AtomicUsize, phase: &str) {
    let before = calls.load(Ordering::SeqCst);
    let code = format!(
        "return await callTool('owned-rolling::echo', {{probe: {}}});",
        serde_json::to_string(phase).unwrap()
    );
    let result = cli(server, &["code", "run", "--code", &code]).await;
    assert_eq!(result["result"], json!({"reply": phase}));
    assert_eq!(calls.load(Ordering::SeqCst), before + 1);
}

const OAUTH_FIXTURE_ENV: [(&str, &str); 6] = [
    ("LABBY_AUTH_MODE", "oauth"),
    ("LABBY_PUBLIC_URL", "http://127.0.0.1:7777"),
    ("LABBY_AUTH_ADMIN_EMAIL", "owner@fixture.example"),
    ("LABBY_GOOGLE_CLIENT_ID", "owned-rolling-fixture-client"),
    (
        "LABBY_GOOGLE_CLIENT_SECRET",
        "owned-rolling-synthetic-secret",
    ),
    (
        "LABBY_TOKEN_ENCRYPTION_KEY",
        "1111111111111111111111111111111111111111111111111111111111111111",
    ),
];

#[tokio::test]
async fn configured_gateway_preserves_state_and_refuses_unqualified_handoff() {
    configured_gateway_candidate(false).await;
}

#[tokio::test]
async fn configured_oauth_gateway_initializes_same_provider_while_fenced() {
    configured_gateway_candidate(true).await;
}

/// Real ordinary CLI on the same live, isolated installation. This is a
/// positive terminal receipt for a genuinely local-only manager, not an
/// activation or release-pair qualification.
#[cfg(feature = "skills")]
#[tokio::test]
async fn actual_local_skill_catalog_settles_exact_owner_with_daemon_running() {
    let owned_parent = std::env::temp_dir().join("labby-live-e2e");
    fs::create_dir_all(&owned_parent).unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("rolling-local-cli-")
        .tempdir_in(&owned_parent)
        .unwrap();
    let root = fixture.path();
    let home = root.join("labby-home");
    let daemon = live_labby::LiveLabbyBuilder::new()
        .existing_root(root)
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .config("gateway_import_mode = \"off\"\n[gateway]\nauto_reconnect = false\n")
        .start()
        .await
        .expect("owned local-only gateway");
    let before = control(&home, json!({"action":"status","id":TRANSACTION})).await;
    assert_eq!(before["baseline_known"], true);
    assert_eq!(before["external_local_clear"], true);
    for args in [vec!["skill", "list"], vec!["skill", "search", "fixture"]] {
        let mut command =
            tokio::process::Command::from(live_labby::isolated_command(&root.join("home")));
        command
            .env("LABBY_HOME", &home)
            .env("TMPDIR", root.join("tmp"))
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .args(&args)
            .arg("--json");
        let output = tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .expect("local skill CLI deadline")
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            evidence::sanitize(&String::from_utf8_lossy(&output.stderr))
        );
        let _result: Value = serde_json::from_slice(&output.stdout).unwrap();
        let receipt: Value =
            serde_json::from_slice(&fs::read(home.join("rolling-local-cli.json")).unwrap())
                .unwrap();
        assert_eq!(receipt["pending"], json!([]));
        assert_eq!(receipt["unresolved"], false);
        let after = control(&home, json!({"action":"status","id":TRANSACTION})).await;
        assert_eq!(after["external_local_clear"], true);
        assert_eq!(after["baseline_known"], true);
        assert_eq!(after["pid"], before["pid"]);
        assert_eq!(after["handoff_ready"], false);
    }
    assert!(daemon.finish().await.is_clean());
}

/// Ordinary direct snippet-store CLI does not construct a gateway manager.
/// Its exact scoped receipt must settle without an implicit remote reroute.
#[tokio::test]
async fn actual_direct_snippet_store_cli_settles_local_owner() {
    let daemon = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .config("gateway_import_mode = \"off\"\n[gateway]\nauto_reconnect = false\n")
        .start()
        .await
        .expect("disposable owner daemon");
    let root = daemon.root();
    let home = root.join("labby-home");
    let before = control(&home, json!({"action":"status","id":TRANSACTION})).await;
    assert_eq!(before["baseline_known"], true);
    assert_eq!(before["external_local_clear"], true);
    for args in [
        vec![
            "snippet",
            "add",
            "rolling-local-direct",
            "--code",
            "async () => ({ value: 'local' })",
        ],
        vec!["snippet", "get", "rolling-local-direct"],
        vec!["snippet", "list"],
        vec!["snippet", "remove", "rolling-local-direct", "--dry-run"],
        vec!["snippet", "remove", "rolling-local-direct", "--yes"],
    ] {
        let previous = fs::read(home.join("rolling-local-cli.json")).unwrap();
        let mut command =
            tokio::process::Command::from(live_labby::isolated_command(&root.join("home")));
        command
            .env("LABBY_HOME", &home)
            .env("TMPDIR", root.join("tmp"))
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .args(&args)
            .arg("--json");
        let output = tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .expect("direct local CLI deadline")
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            evidence::sanitize(&String::from_utf8_lossy(&output.stderr))
        );
        let actual = fs::read(home.join("rolling-local-cli.json")).unwrap();
        if args.contains(&"--dry-run") {
            assert_eq!(actual, previous, "dry run must not register an owner");
        }
        let receipt: Value = serde_json::from_slice(&actual).unwrap();
        assert_eq!(receipt["pending"], json!([]), "{args:?}");
        assert_eq!(receipt["unresolved"], false, "{args:?}");
        let after = control(&home, json!({"action":"status","id":TRANSACTION})).await;
        assert_eq!(after["external_local_clear"], true);
        assert_eq!(after["pid"], before["pid"]);
    }
    // A successful unsupported direct operation must not silently clear
    // its registration or prevent a subsequent ordinary metadata mutation.
    let schemas = root.join("empty-schemas.json");
    fs::write(&schemas, b"{}").unwrap();
    let execute = |args: Vec<&str>| {
        let mut command =
            tokio::process::Command::from(live_labby::isolated_command(&root.join("home")));
        command
            .env("LABBY_HOME", &home)
            .env("TMPDIR", root.join("tmp"))
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .args(args)
            .arg("--json");
        async move {
            let output = tokio::time::timeout(Duration::from_secs(30), command.output())
                .await
                .unwrap()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                evidence::sanitize(&String::from_utf8_lossy(&output.stderr))
            );
        }
    };
    execute(vec![
        "snippet",
        "add",
        "rolling-unknown-fixture",
        "--code",
        "async () => ({ value: 'local' })",
    ])
    .await;
    execute(vec![
        "snippet",
        "fixture",
        "rolling-unknown-fixture",
        "--schemas",
        schemas.to_str().unwrap(),
    ])
    .await;
    let pending: Value =
        serde_json::from_slice(&fs::read(home.join("rolling-local-cli.json")).unwrap()).unwrap();
    assert_eq!(pending["pending"].as_array().unwrap().len(), 1);
    let status = control(&home, json!({"action":"status","id":TRANSACTION})).await;
    assert_eq!(status["external_local_clear"], false);
    assert_eq!(status["reason"], "local_cli_ownership_unsettled");
    execute(vec![
        "snippet",
        "remove",
        "rolling-unknown-fixture",
        "--yes",
    ])
    .await;
    let after: Value =
        serde_json::from_slice(&fs::read(home.join("rolling-local-cli.json")).unwrap()).unwrap();
    assert_eq!(after["pending"], pending["pending"]);
    assert!(daemon.finish().await.is_clean());
}

/// Ordinary configured HTTP resource traffic while Code Mode remains
/// available but unused. Real upstream replies are not treated as external
/// application completion; the source owner reports its actual census.
#[cfg(feature = "skills")]
#[tokio::test]
async fn configured_typed_resource_rpc_keeps_unused_codemode_owner_known() {
    use labby_gateway::upstream::http_client::BodyCappedHttpClient;
    use rmcp::model::{ProtocolVersion, ReadResourceRequestParams, ResourceContents};
    use rmcp::service::{ClientLifecycleMode, ClientServiceExt};
    use rmcp::transport::streamable_http_client::{
        StreamableHttpClientTransportConfig, StreamableHttpClientWorker,
    };
    const TOKEN: &str = "owned-rolling-typed-resource-fixture";
    let fixture =
        primitives::PrimitiveFixture::start("rolling-origin", primitives::FixtureMode::Normal)
            .await
            .expect("synthetic upstream");
    let config = format!(
        "gateway_import_mode = \"off\"\n[gateway]\nauto_reconnect = false\n[code_mode]\nenabled = true\n[[upstream]]\nname = \"rolling-origin\"\nenabled = true\nurl = {}\nproxy_resources = true\n",
        serde_json::to_string(&fixture.url()).unwrap(),
    );
    let daemon = live_labby::LiveLabbyBuilder::new()
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .env("LABBY_MCP_HTTP_TOKEN", TOKEN)
        .config(config)
        .start()
        .await
        .expect("configured real gateway");
    let home = daemon.root().join("labby-home");
    let before = control(&home, json!({"action":"status","id":TRANSACTION})).await;
    assert_eq!(before["baseline_known"], true);
    assert!(
        before["accounted_sources"]
            .as_array()
            .unwrap()
            .contains(&json!("code_mode"))
    );
    let mut client_config = StreamableHttpClientTransportConfig::with_uri(format!(
        "{}/mcp",
        daemon.connection().base_url
    ));
    client_config.auth_header = Some(TOKEN.to_owned());
    let worker = StreamableHttpClientWorker::new(
        BodyCappedHttpClient::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            12 * 1024 * 1024,
        ),
        client_config,
    );
    let client = tokio::time::timeout(
        Duration::from_secs(20),
        primitives::PrimitiveClient::default().serve_with_lifecycle(
            worker,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        ),
    )
    .await
    .unwrap()
    .expect("authenticated MCP client");
    let listed = client
        .list_resources(None)
        .await
        .expect("typed resources/list");
    let resource = listed
        .resources
        .iter()
        .find(|resource| resource.uri.ends_with("fixture://text"))
        .expect("configured upstream resource");
    let response = client
        .read_resource(ReadResourceRequestParams::new(resource.uri.clone()))
        .await
        .expect("typed resources/read");
    assert!(matches!(response.contents.as_slice(),
        [ResourceContents::TextResourceContents { text, .. }] if text == "rolling-origin:exact-text"));
    assert!(fixture.resource_lists() > 0);
    client.cancel().await.expect("local client closed");
    let after = control(&home, json!({"action":"status","id":TRANSACTION})).await;
    assert!(
        after["accounted_sources"]
            .as_array()
            .unwrap()
            .contains(&json!("code_mode"))
    );
    assert_eq!(after["handoff_ready"], false);
    assert!(daemon.finish().await.is_clean());
    fixture.finish().await.expect("synthetic upstream stopped");
}

async fn configured_gateway_candidate(oauth: bool) {
    let owned_parent = std::env::temp_dir().join("labby-live-e2e");
    fs::create_dir_all(&owned_parent).unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("rolling-")
        .tempdir_in(&owned_parent)
        .unwrap();
    let root = fixture.path();
    let home = root.join("labby-home");
    let upstream = wiremock::MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let invocation_count = calls.clone();
    let request_count = requests.clone();
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            request_count.fetch_add(1, Ordering::SeqCst);
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let result = match body["method"].as_str().unwrap_or_default() {
                "server/discover" => json!({"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"serverInfo":{"name":"owned-rolling","version":"1"},"ttlMs":0,"cacheScope":"private"}),
                "initialize" => json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"owned-rolling","version":"1"}}),
                "notifications/initialized" => return wiremock::ResponseTemplate::new(202),
                "tools/list" => json!({"tools":[{"name":"echo","description":"synthetic read-only echo","inputSchema":{"type":"object","properties":{"probe":{"type":"string"}},"required":["probe"]},"annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true}}]}),
                "tools/call" => {
                    assert_eq!(body["params"]["name"], "echo");
                    invocation_count.fetch_add(1, Ordering::SeqCst);
                    let probe = body["params"]["arguments"]["probe"].as_str().unwrap();
                    json!({"content":[{"type":"text","text":probe}],"structuredContent":{"reply":probe},"isError":false})
                }
                _ => return wiremock::ResponseTemplate::new(500),
            };
            wiremock::ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":body["id"],"result":result}))
        }).mount(&upstream).await;
    let config = format!(
        "gateway_import_mode = \"off\"\n[gateway]\nauto_reconnect = false\n[code_mode]\nenabled = true\n[[upstream]]\nname = \"owned-rolling\"\nenabled = true\nurl = \"{}/mcp\"\n",
        upstream.uri()
    );
    let mut old_builder = live_labby::LiveLabbyBuilder::new()
        .existing_root(root)
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .config(config);
    if oauth {
        for (key, value) in OAUTH_FIXTURE_ENV {
            old_builder = old_builder.env(key, value);
        }
        old_builder = old_builder
            .env("LABBY_AUTH_SQLITE_PATH", home.join("auth-fixture.db"))
            .env("LABBY_AUTH_KEY_PATH", home.join("auth-fixture.pem"));
    }
    let old = old_builder.start().await.expect("owned old generation");
    old.bind_team_gateway_credential("owned-rolling")
        .await
        .unwrap();
    call_fixture(&old, &calls, "before-prepare").await;
    cli(
        &old,
        &[
            "snippet",
            "add",
            "rolling-owned-state",
            "--code",
            "async () => ({ value: 'preserved' })",
        ],
    )
    .await;
    assert!(
        cli(&old, &["snippet", "get", "rolling-owned-state"])
            .await
            .to_string()
            .contains("preserved")
    );
    let digest = old.identity().binary_sha256.clone();
    let port = reqwest::Url::parse(&old.connection().base_url)
        .unwrap()
        .port()
        .unwrap();
    let before_bridge = control(&home, json!({"action":"status","id":TRANSACTION})).await;
    assert_eq!(before_bridge["bridge_excluded"], false);
    // Actual fixture-owned controller admission file, held exclusively across
    // drain/backup/candidate. No live service or privileged controller used.
    let mut bridge_admission = fd_lock::RwLock::new(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(home.join("bridge-admission.lock"))
            .unwrap(),
    );
    let bridge_exclusive = bridge_admission.try_write().unwrap();
    let refused = control(
        &home,
        json!({"action":"prepare","id":TRANSACTION,"candidate_sha256":digest,"timeout_ms":1000}),
    )
    .await;
    assert_eq!(refused["phase"], "unsupported");
    assert_eq!(refused["active_work"], "unknown");
    assert_eq!(refused["baseline_known"], true);
    assert_eq!(refused["bridge_excluded"], true);
    assert_eq!(refused["external_local_clear"], true);
    assert!(
        refused["accounted_sources"]
            .as_array()
            .unwrap()
            .contains(&json!("agent_events"))
    );
    assert_eq!(refused["handoff_ready"], false);
    assert_eq!(refused["binary_sha256"], digest);
    call_fixture(&old, &calls, "after-refusal").await;
    private_file(&root.join("recovery.key"), &[7; 32]);
    let busy_bundle = root.join("busy-backup");
    let busy = state_output(root, &["export", "--output", busy_bundle.to_str().unwrap()]).await;
    assert!(
        !busy.status.success(),
        "backup must refuse while the old generation owns the installation"
    );
    assert!(!busy_bundle.exists());

    // The fixture owner explicitly stops its own disposable process for
    // offline backup. This is not a committed rolling stop.
    // Keep the exact harness-owned bearer across process generations without
    // printing or exporting its value.
    let mut candidate =
        tokio::process::Command::from(live_labby::isolated_command(&root.join("home")));
    old.authorize_unscoped_cli(&mut candidate);
    candidate.env_remove("LABBY_SERVER_URL");
    let cleanup = old.finish().await;
    assert!(cleanup.is_clean(), "owned old cleanup: {cleanup:?}");
    let bundle = root.join("backup");
    let bundle_arg = bundle.to_str().unwrap();
    assert_eq!(
        state(root, &["export", "--output", bundle_arg]).await["committed"],
        true
    );
    let verified = state(root, &["verify", "--bundle", bundle_arg]).await;
    assert_eq!(verified["operation"], "verify");
    assert!(verified["entries_verified"].as_u64().unwrap() > 0);
    let config_before = fs::read(home.join("config.toml")).unwrap();
    let marker = home.join("rolling-update-quarantine.json");
    private_file(
        &marker,
        &serde_json::to_vec(&json!({"version":2,"id":TRANSACTION,"expected_sha256":digest,
            "recovery":{"bundle":fs::canonicalize(&bundle).unwrap(),
                "manifest_sha256":hex::encode(Sha256::digest(fs::read(bundle.join("manifest.json")).unwrap())),
                "key_path":root.join("recovery.key")}}))
            .unwrap(),
    );
    let before = requests.load(Ordering::SeqCst);

    candidate
        .env("LABBY_HOME", &home)
        .env("TMPDIR", root.join("tmp"))
        .env("LABBY_AUTH_MODE", "bearer")
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if oauth {
        candidate
            .envs(OAUTH_FIXTURE_ENV)
            .env("LABBY_AUTH_SQLITE_PATH", home.join("auth-fixture.db"))
            .env("LABBY_AUTH_KEY_PATH", home.join("auth-fixture.pem"));
    }
    let mut candidate = candidate.spawn().unwrap();
    let candidate_pid = candidate.id().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            assert!(
                candidate.try_wait().unwrap().is_none(),
                "quarantined fixture exited"
            );
            if tokio::net::UnixStream::connect(home.join("rolling-update.sock"))
                .await
                .is_ok()
            {
                let report = control(&home, json!({"action":"status","id":TRANSACTION})).await;
                if report["recovery_precondition"] == true
                    && report["storage_precondition"] == true
                    && report["application_ready"] == true
                {
                    break report;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("candidate private control");
    assert_eq!(status["pid"], candidate_pid);
    assert_eq!(status["binary_sha256"], digest);
    assert_eq!(status["phase"], "quarantined");
    assert_eq!(status["application_ready"], true);
    assert_eq!(status["active_work"], "unknown");
    assert_eq!(status["baseline_known"], false);
    assert_eq!(status["bridge_excluded"], true);
    assert_eq!(status["external_local_clear"], true);
    assert!(status["accounted_sources"].as_array().unwrap().is_empty());
    assert_eq!(status["recovery_precondition"], true);
    let release = control(
        &home,
        json!({"action":"release","id":TRANSACTION,"candidate_sha256":digest}),
    )
    .await;
    assert_eq!(release["phase"], "quarantined");
    assert_eq!(release["application_ready"], true);
    assert_eq!(release["active_work"], "unknown");
    assert!(marker.exists());
    // A reload signal must not bypass closed candidate admission.
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(candidate_pid as i32),
        nix::sys::signal::Signal::SIGUSR1,
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(requests.load(Ordering::SeqCst), before);
    assert_eq!(fs::read(home.join("config.toml")).unwrap(), config_before);
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}/ready"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE,
        "candidate listener must refuse even readiness requests before release"
    );

    // This process is still fenced and has admitted no requests. Stop only
    // the exact owned child and exercise offline maintenance restoration.
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(candidate_pid as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), candidate.wait())
        .await
        .expect("candidate exits")
        .unwrap();
    assert_eq!(
        state(root, &["verify", "--bundle", bundle_arg]).await["operation"],
        "verify"
    );
    // Inject a known offline fixture-only edit to prove that restoration
    // actually recovers the verified prior bytes, not only reports success.
    let mut changed_config = config_before.clone();
    changed_config.extend_from_slice(b"\n# synthetic pre-admission offline change\n");
    private_file(&home.join("config.toml"), &changed_config);
    assert_ne!(fs::read(home.join("config.toml")).unwrap(), config_before);
    assert_eq!(
        state(root, &["restore", "--bundle", bundle_arg, "--yes"]).await["committed"],
        true
    );
    assert_eq!(fs::read(home.join("config.toml")).unwrap(), config_before);
    assert!(
        marker.exists(),
        "offline restore must not remove the controller marker"
    );
    // Explicit fixture-owner maintenance, not automated rollback/release.
    fs::remove_file(marker).unwrap();
    drop(bridge_exclusive);
    let mut restored_builder = live_labby::LiveLabbyBuilder::new()
        .existing_root(root)
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1");
    if oauth {
        for (key, value) in OAUTH_FIXTURE_ENV {
            restored_builder = restored_builder.env(key, value);
        }
        restored_builder = restored_builder
            .env("LABBY_AUTH_SQLITE_PATH", home.join("auth-fixture.db"))
            .env("LABBY_AUTH_KEY_PATH", home.join("auth-fixture.pem"));
    }
    let restored = restored_builder
        .start()
        .await
        .expect("owned maintenance restart");
    assert!(
        cli(&restored, &["snippet", "get", "rolling-owned-state"])
            .await
            .to_string()
            .contains("preserved")
    );
    call_fixture(&restored, &calls, "after-maintenance-restore").await;
    let cleanup = restored.finish().await;
    assert!(cleanup.is_clean(), "owned restored cleanup: {cleanup:?}");
}
