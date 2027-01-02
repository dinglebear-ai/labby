//! Process-boundary tests for target selection and operator workflows.

use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::process::Command;
#[cfg(feature = "gateway")]
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method, path},
};

fn command(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_labby"));
    cmd.args(args)
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| {
            cfg!(windows)
                && (name.to_str().is_some_and(|name| {
                    name.eq_ignore_ascii_case("SystemRoot") || name.eq_ignore_ascii_case("WINDIR")
                }))
        }))
        .env("HOME", home)
        .env("LABBY_HOME", home.join(".labby"))
        .env("XDG_CONFIG_HOME", home)
        .env("NO_COLOR", "1")
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn run(home: &Path, args: &[&str]) -> Output {
    tokio::time::timeout(Duration::from_secs(30), command(home, args).output())
        .await
        .expect("command must terminate without an interactive prompt")
        .unwrap()
}

fn success(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("one JSON result")
}

/// The command edits both databases, so it never runs beside a gateway, and a
/// script has to notice when it wrote nothing.
#[tokio::test]
async fn identity_move_needs_a_stopped_gateway_and_fails_when_it_is_blocked() {
    use labby::installation::{InstallationLifecycleLock, InstallationPaths};

    let home = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(home.path().join(".labby")).unwrap();
    let daemon = InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
    labby_auth::sqlite::SqliteStore::open(paths.root().join("auth.db"))
        .await
        .unwrap();
    let move_identities = async || {
        let args = [
            "--json",
            "auth",
            "identity",
            "move",
            "--confirm",
            "--skip",
            "nobody",
        ];
        let mut command = command(home.path(), &args);
        command.envs([
            ("LABBY_AUTH_MODE", "oauth"),
            ("LABBY_AUTH_PROVIDER", "oidc"),
            ("LABBY_PUBLIC_URL", "https://lab.example.test"),
            ("LABBY_AUTH_ADMIN_EMAIL", "admin@corp.example"),
            ("LABBY_OIDC_ISSUER_URL", "https://login.example.test"),
            ("LABBY_OIDC_CLIENT_ID", "labby"),
            (
                "LABBY_TOKEN_ENCRYPTION_KEY",
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
            ),
        ]);
        tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .expect("command must terminate")
            .unwrap()
    };

    let running = move_identities().await;
    let stderr = String::from_utf8_lossy(&running.stderr);
    assert!(!running.status.success());
    assert!(stderr.contains("stop the gateway"), "{stderr}");

    drop(daemon);
    let blocked = move_identities().await;
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(!blocked.status.success(), "{stderr}");
    let report: Value = serde_json::from_slice(&blocked.stdout).expect("one JSON report");
    assert_eq!(report["applied"], false);
    assert_eq!(report["unknown_principals"], json!(["nobody"]));
}

#[tokio::test]
async fn context_name_completion_only_suggests_names_at_valid_operand_positions() {
    let home = tempfile::tempdir().unwrap();
    success(
        &run(
            home.path(),
            &[
                "--json",
                "context",
                "add",
                "alpha",
                "--server",
                "https://example.invalid",
            ],
        )
        .await,
    );
    let path = home.path().join(".labby/config.toml");
    let before = std::fs::read(&path).unwrap();
    for (words, expected) in [
        (vec!["context", "use", "al"], json!(["alpha"])),
        (vec!["--context", "al"], json!(["alpha"])),
        (vec!["context", "al"], json!([])),
        (vec!["context", "list", "al"], json!([])),
        (vec!["context", "get", "alpha", "al"], json!([])),
    ] {
        let args = [vec!["--json", "completions", "query", "--"], words.clone()].concat();
        let result = success(&run(home.path(), &args).await);
        assert_eq!(
            result, expected,
            "invalid context completion position: {words:?}"
        );
    }
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn configuration_inspection_and_context_reads_are_nonmutating_and_redacted() {
    let home = tempfile::tempdir().unwrap();
    let empty = success(&run(home.path(), &["--json", "context", "list"]).await);
    assert!(empty["contexts"].as_object().unwrap().is_empty());
    assert!(
        !home.path().join(".labby").exists(),
        "metadata read created an installation"
    );
    let root = home.path().join(".labby");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("config.toml");
    let content = r#"
[custom]
token = "do-not-print-config-secret"

[[upstream]]
name = "secret-fixture"
url = "https://user:url-password@example.invalid/mcp?api_key=query-secret"
headers = { X_Arbitrary_Credential = "header-secret" }
env = { STRANGE_PRIVATE_VALUE = "env-secret" }

[[upstream]]
name = "postgres"
command = "npx"
args = ["-y", "server-postgres", "postgres://reader:database-password@db.invalid/app", "sk-ant-api03-provider-key", "ghp_repository_token"]

[[upstream_pending]]
name = "socket"
url = "wss://user:socket-password@example.invalid/mcp?token=socket-token"
"#;
    std::fs::write(&path, content).unwrap();
    let before = std::fs::read(&path).unwrap();
    let shown = run(home.path(), &["--json", "config", "show"]).await;
    let snapshot = success(&shown);
    assert_eq!(
        snapshot["config"]["upstream"][1]["args"],
        json!([
            "-y",
            "server-postgres",
            "[REDACTED]db.invalid/app",
            "[REDACTED]",
            "[REDACTED]"
        ])
    );
    let text = run(home.path(), &["config", "show"]).await;
    assert!(text.status.success());
    assert!(!String::from_utf8_lossy(&shown.stdout).contains("do-not-print-config-secret"));
    for secret in [
        "url-password",
        "query-secret",
        "header-secret",
        "env-secret",
        "database-password",
        "provider-key",
        "repository_token",
        "socket-password",
        "socket-token",
    ] {
        for output in [&shown.stdout, &text.stdout] {
            assert!(
                !String::from_utf8_lossy(output).contains(secret),
                "config show leaked a credential fixture"
            );
        }
    }
    assert_eq!(
        success(&run(home.path(), &["--json", "config", "check"]).await)["valid"],
        true
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        1,
        "metadata inspection created locks or logs"
    );
    std::fs::write(&path, "[broken").unwrap();
    let invalid = run(home.path(), &["--json", "config", "check"]).await;
    assert!(!invalid.status.success());
    let error: Value = serde_json::from_slice(&invalid.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "invalid_param");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[broken");
}

#[tokio::test]
async fn auth_status_reports_saved_presence_without_claiming_online_authentication() {
    let home = tempfile::tempdir().unwrap();
    let value = success(
        &run(
            home.path(),
            &[
                "--json",
                "--server",
                "https://unreachable.example.invalid",
                "auth",
                "status",
            ],
        )
        .await,
    );
    assert_eq!(value["saved_session"], false);
    assert_eq!(value["verified_online"], false);
    let logout = success(
        &run(
            home.path(),
            &[
                "--json",
                "--server",
                "https://unreachable.example.invalid",
                "auth",
                "logout",
            ],
        )
        .await,
    );
    assert_eq!(logout["changed"], false);
    assert_eq!(logout["provider_revoked"], false);
    assert!(!home.path().join(".labby/cli-sessions").exists());
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn guided_inputs_are_never_requested_by_json_or_noninteractive_commands() {
    let home = tempfile::tempdir().unwrap();
    let gateway = MockServer::start().await;
    for args in [
        vec!["--json", "server", "add"],
        vec!["--json", "--no-input", "server", "add", "missing-transport"],
    ] {
        let output = run(home.path(), &args).await;
        assert!(!output.status.success());
        assert_eq!(output.stdout, Vec::<u8>::new());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["kind"], "invalid_param");
        assert_eq!(error["error"]["side_effects"], "none_expected");
    }
    let output = command(
        home.path(),
        &[
            "--json",
            "--server",
            &gateway.uri(),
            "server",
            "add",
            "preview",
            "--url",
            "https://example.com/mcp",
            "--dry-run",
        ],
    )
    .output()
    .await
    .unwrap();
    let value = success(&output);
    assert_eq!(value["executed"], false);
    assert_eq!(value["action"], "gateway.add");
    assert!(gateway.received_requests().await.unwrap().is_empty());
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn oauth_wait_json_is_single_document_url_is_stderr_and_timeout_fails() {
    let home = tempfile::tempdir().unwrap();
    let gateway = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&gateway)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/gateway/actions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"name":"gateway.reload"},
            {"name":"gateway.oauth.start"},
            {"name":"gateway.oauth.wait"}
        ])))
        .mount(&gateway)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .and(body_partial_json(json!({"action":"gateway.oauth.start"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authorization_url":"https://authorize.example.test/session"
        })))
        .mount(&gateway)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .and(body_partial_json(json!({"action":"gateway.oauth.wait"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"authenticated":false})))
        .mount(&gateway)
        .await;

    let output = run(
        home.path(),
        &[
            "--json",
            "--server",
            &gateway.uri(),
            "server",
            "auth",
            "login",
            "fixture",
            "--no-browser",
            "--wait",
            "--timeout",
            "1s",
        ],
    )
    .await;
    assert!(!output.status.success());
    let parsed = serde_json::from_slice(&output.stdout);
    assert!(
        parsed.is_ok(),
        "stdout is one JSON document; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = parsed.unwrap();
    assert_eq!(value["authenticated"], false);
    assert_eq!(value["timed_out"], true);
    assert_eq!(
        value["authorization_url"],
        "https://authorize.example.test/session"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("https://authorize.example.test/session"));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches('\n')
            .count(),
        1
    );
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn discovery_and_import_flags_reach_the_shared_gateway_actions() {
    let home = tempfile::tempdir().unwrap();
    let gateway = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&gateway)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/gateway/actions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"name":"gateway.reload"},
            {"name":"gateway.discover"},
            {"name":"gateway.import"}
        ])))
        .mount(&gateway)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .and(body_partial_json(json!({
            "action":"gateway.discover",
            "params":{"clients":["cursor"],"include_existing":false,"explain":true}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "servers":[],
            "explanation":{"scanned_clients":["cursor"],"matched_paths":[],"discovered_by_client":{"cursor":0},"duplicates_omitted":0}
        })))
        .expect(1)
        .mount(&gateway)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .and(body_partial_json(json!({
            "action":"gateway.import",
            "params":{"all":true,"names":[],"clients":["cursor"],"dry_run":true}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "imported":[],"planned":[]
        })))
        .expect(1)
        .mount(&gateway)
        .await;

    let discovered = success(
        &run(
            home.path(),
            &[
                "--json",
                "--server",
                &gateway.uri(),
                "server",
                "discover",
                "--clients",
                "cursor",
                "--explain",
            ],
        )
        .await,
    );
    assert_eq!(
        discovered["explanation"]["scanned_clients"],
        json!(["cursor"])
    );

    let preview = success(
        &run(
            home.path(),
            &[
                "--json",
                "--server",
                &gateway.uri(),
                "server",
                "import",
                "--all",
                "--clients",
                "cursor",
                "--dry-run",
            ],
        )
        .await,
    );
    assert_eq!(preview["imported"], json!([]));
}

/// Only the shared action metadata decides which removals ask first: a server
/// removal does, and the route and Loadout removals beside it do not.
#[cfg(feature = "gateway")]
#[tokio::test]
async fn server_removal_waits_for_confirmation_and_previews_without_dispatch() {
    let home = tempfile::tempdir().unwrap();
    let gateway = daemon().await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"removed":true})))
        .mount(&gateway)
        .await;
    let uri = gateway.uri();
    let invoke = async |args: &[&str]| {
        let args = [&["--json", "--server", uri.as_str()], args].concat();
        run(home.path(), &args).await
    };
    let dispatched = async || {
        gateway
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.url.path() == "/v1/gateway")
            .map(|request| request.body_json::<Value>().unwrap())
            .collect::<Vec<_>>()
    };

    let unconfirmed = invoke(&["server", "remove", "docs"]).await;
    assert_eq!(dispatched().await, Vec::<Value>::new());
    assert!(!unconfirmed.status.success());
    assert_eq!(unconfirmed.stdout, Vec::<u8>::new());
    let error: Value = serde_json::from_slice(&unconfirmed.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "confirmation_required");
    assert!(error.to_string().contains("--yes"), "{error}");

    for args in [
        &["server", "remove", "docs", "--dry-run"][..],
        &["server", "remove", "docs", "--dry-run", "--yes"],
    ] {
        let preview = success(&invoke(args).await);
        assert_eq!(preview["dry_run"], true);
        assert_eq!(preview["executed"], false);
        assert_eq!(preview["action"], "gateway.remove");
        assert_eq!(preview["params"]["name"], "docs");
    }
    assert_eq!(dispatched().await, Vec::<Value>::new());

    for (args, action) in [
        (&["server", "remove", "docs", "--yes"][..], "gateway.remove"),
        (&["server", "remove", "docs", "-y"], "gateway.remove"),
        (
            &["server", "remove", "docs", "--no-confirm"],
            "gateway.remove",
        ),
        (
            &["route", "remove", "docs"],
            "gateway.protected_route.remove",
        ),
        (
            &["route", "remove", "docs", "--stage-for-restart"],
            "gateway.protected_route.stage_remove",
        ),
        (&["loadout", "remove", "docs"], "gateway.loadout.remove"),
        (
            &["loadout", "remove", "docs", "--stage-for-restart"],
            "gateway.loadout.stage_remove",
        ),
    ] {
        let before = dispatched().await.len();
        assert_eq!(success(&invoke(args).await)["removed"], true);
        let requests = dispatched().await;
        assert_eq!(requests.len(), before + 1, "{args:?}");
        assert_eq!(requests[before]["action"], action);
        assert_eq!(requests[before]["params"]["name"], "docs");
    }
}

/// On a terminal the removal asks, and only a yes sends it. A no is reported as
/// the person's own cancellation, not as a failure with unknown effects.
#[cfg(all(feature = "gateway", target_os = "linux"))]
#[tokio::test]
async fn declining_the_server_removal_prompt_is_a_cancellation() {
    const TERMINAL: &str = r#"
import os, pty, sys
pid, fd = pty.fork()
if pid == 0:
    os.execv(sys.argv[2], sys.argv[2:])
seen = b""
answered = False
while True:
    try:
        chunk = os.read(fd, 4096)
    except OSError:
        break
    if not chunk:
        break
    seen += chunk
    if not answered and b"Continue?" in seen:
        os.write(fd, sys.argv[1].encode())
        answered = True
sys.stdout.buffer.write(seen)
sys.stdout.flush()
sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) if answered else 99)
"#;
    let home = tempfile::tempdir().unwrap();
    let gateway = daemon().await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"removed":true})))
        .mount(&gateway)
        .await;
    let answer = async |keys: &str| {
        let mut terminal = Command::new("python3");
        terminal
            .args(["-c", TERMINAL, keys, env!("CARGO_BIN_EXE_labby")])
            .args(["--server", &gateway.uri(), "server", "remove", "docs"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TERM", "xterm")
            .env("HOME", home.path())
            .env("LABBY_HOME", home.path().join(".labby"))
            .env("XDG_CONFIG_HOME", home.path())
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(30), terminal.output())
            .await
            .expect("the prompt must accept the answer")
            .unwrap();
        let removals = gateway
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == "/v1/gateway")
            .count();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            removals,
        )
    };

    for keys in ["n", "\r"] {
        let (code, screen, removals) = answer(keys).await;
        assert_eq!((code, removals), (Some(1), 0), "{screen}");
        for expected in [
            "Error [cancelled]: You cancelled `gateway.remove`. Nothing was changed.",
            "No operation side effects are expected.",
            "Run the command again only if you still want it.",
        ] {
            assert!(screen.contains(expected), "{screen}");
        }
    }
    let (code, screen, removals) = answer("y").await;
    assert_eq!((code, removals), (Some(0), 1), "{screen}");
}

#[cfg(feature = "gateway")]
#[test]
fn duration_flags_use_explicit_units_and_preserve_backend_units() {
    use clap::Parser;
    use labby::cli::{
        Cli, Command,
        gateway::{GatewayCommand, GatewayEnrichArgs},
    };
    let cli =
        Cli::try_parse_from(["labby", "code", "hints", "preview", "--timeout", "2m"]).unwrap();
    let Command::Gateway(args) = cli.command.into_operation() else {
        unreachable!()
    };
    let GatewayCommand::Enrich(GatewayEnrichArgs { timeout_ms, .. }) = args.command else {
        unreachable!()
    };
    assert_eq!(timeout_ms, Some(120_000));
    for raw in ["30", "0s", "-1s", "999999999999999999999s", "25h"] {
        assert!(
            Cli::try_parse_from(["labby", "code", "hints", "preview", "--timeout", raw]).is_err()
        );
    }
    assert!(
        Cli::try_parse_from([
            "labby",
            "server",
            "auth",
            "login",
            "one",
            "--timeout",
            "500ms"
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from(["labby", "server", "auth", "login", "one", "--timeout", "2m"]).is_ok()
    );
}

#[tokio::test]
async fn contexts_persist_in_existing_config_and_preserve_unrelated_content() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".labby");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("config.toml");
    std::fs::write(&config, "# keep this comment\n[log]\ncolor = \"plain\"\n").unwrap();
    success(
        &run(
            home.path(),
            &[
                "--json",
                "context",
                "add",
                "homelab",
                "--server",
                "https://EXAMPLE.com:443/mcp",
                "--team-id",
                "team-one",
            ],
        )
        .await,
    );
    let first = std::fs::read_to_string(&config).unwrap();
    assert!(first.contains("# keep this comment"));
    assert!(first.contains("[log]"));
    let value: toml::Value = toml::from_str(&first).unwrap();
    assert_eq!(
        value["cli"]["contexts"]["homelab"]["server"].as_str(),
        Some("https://example.com/")
    );
    assert_eq!(
        value["cli"]["contexts"]["homelab"]["team_id"].as_str(),
        Some("team-one")
    );
    let duplicate = run(
        home.path(),
        &[
            "--json",
            "context",
            "add",
            "homelab",
            "--server",
            "https://other.example",
        ],
    )
    .await;
    assert!(!duplicate.status.success());
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        first,
        "duplicate add must not replace an existing context"
    );
    success(&run(home.path(), &["--json", "context", "use", "homelab"]).await);
    let selected = success(&run(home.path(), &["--json", "context", "get"]).await);
    assert_eq!(selected["name"], "homelab");
    assert_eq!(selected["server"], "https://example.com/");
    let blocked = run(home.path(), &["--json", "context", "remove", "homelab"]).await;
    assert!(
        !blocked.status.success(),
        "removing the active context must require an explicit selection change"
    );
    success(&run(home.path(), &["--json", "context", "clear"]).await);
    success(&run(home.path(), &["--json", "context", "remove", "homelab"]).await);
    let listed = success(&run(home.path(), &["--json", "context", "list"]).await);
    assert!(listed["contexts"].as_object().unwrap().is_empty());
}

#[tokio::test]
async fn invalid_context_urls_do_not_persist_credentials_or_select_a_target() {
    let home = tempfile::tempdir().unwrap();
    for raw in [
        "https://user:super-secret@example.com",
        "https://example.com?token=super-secret",
        "http://example.com",
        "file:///tmp/example",
    ] {
        let output = run(
            home.path(),
            &["--json", "context", "add", "unsafe", "--server", raw],
        )
        .await;
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("super-secret"));
        assert!(!home.path().join(".labby/config.toml").exists());
    }
}

#[cfg(feature = "gateway")]
async fn daemon() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/gateway/actions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"name":"gateway.reload"}])))
        .mount(&server)
        .await;
    server
}

/// A gateway that gives `answer` to `action`.
#[cfg(feature = "gateway")]
async fn daemon_answering(action: &str, answer: Value) -> MockServer {
    let gateway = daemon().await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .and(body_partial_json(json!({"action": action})))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .mount(&gateway)
        .await;
    gateway
}

#[cfg(all(unix, feature = "gateway"))]
#[tokio::test]
async fn oauth_login_shows_the_link_when_no_browser_opened() {
    const LINK: &str = "https://authorize.example.test/session";
    let gateway = daemon_answering("gateway.oauth.start", json!({"authorization_url": LINK})).await;
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let args = [
        "--server",
        &gateway.uri(),
        "server",
        "auth",
        "login",
        "fixture",
    ];
    for launcher in ["missing", "failing", "working"] {
        if launcher != "missing" {
            let exit = i32::from(launcher == "failing");
            for name in ["open", "xdg-open"] {
                use std::os::unix::fs::PermissionsExt as _;
                let script = bin.join(name);
                std::fs::write(&script, format!("#!/bin/sh\nexit {exit}\n")).unwrap();
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let output = command(home.path(), &args)
            .env("PATH", &bin)
            .output()
            .await
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{launcher}: {stderr}");
        let opened = launcher == "working";
        assert_eq!(stderr.contains(LINK), !opened, "{launcher}: {stderr}");
        assert_eq!(stderr.contains("Opened"), opened, "{launcher}: {stderr}");
    }
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn server_test_exits_nonzero_when_the_server_does_not_connect() {
    for connected in [false, true] {
        let answer = json!({"name": "docs", "connected": connected});
        let gateway = daemon_answering("gateway.test", answer.clone()).await;
        let home = tempfile::tempdir().unwrap();
        let args = [
            "--json",
            "--server",
            &gateway.uri(),
            "server",
            "test",
            "docs",
        ];
        let output = run(home.path(), &args).await;
        let printed: Value = serde_json::from_slice(&output.stdout).expect("the full result");
        assert_eq!(printed, answer);
        assert_eq!(output.status.success(), connected, "{printed}");
    }
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn server_import_exits_nonzero_when_a_name_was_not_imported() {
    let answer = json!({"imported": [], "errors": [{"name": "githbu", "message": "not found"}]});
    let gateway = daemon_answering("gateway.import", answer.clone()).await;
    let home = tempfile::tempdir().unwrap();
    let args = [
        "--json",
        "--server",
        &gateway.uri(),
        "server",
        "import",
        "--name",
        "githbu",
    ];
    let output = run(home.path(), &args).await;
    let printed: Value = serde_json::from_slice(&output.stdout).expect("the full result");
    assert_eq!(printed, answer);
    assert!(!output.status.success(), "{printed}");
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn context_pins_daemon_and_team_without_forwarding_another_targets_token() {
    let home = tempfile::tempdir().unwrap();
    let chosen = daemon().await;
    let other = daemon().await;
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&chosen)
        .await;
    success(
        &run(
            home.path(),
            &[
                "--json",
                "context",
                "add",
                "chosen",
                "--server",
                &chosen.uri(),
                "--team-id",
                "team-chosen",
            ],
        )
        .await,
    );
    let output = command(
        home.path(),
        &["--json", "--context", "chosen", "server", "list"],
    )
    .env("LABBY_SERVER_URL", other.uri())
    .env("LABBY_MCP_HTTP_TOKEN", "other-authoritys-token")
    .output()
    .await
    .unwrap();
    success(&output);
    assert!(other.received_requests().await.unwrap().is_empty());
    let requests = chosen.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.headers.contains_key("authorization"))
    );
    let action = requests
        .iter()
        .find(|request| request.method == "POST")
        .expect("selected daemon received the operation");
    assert_eq!(
        action.headers.get("x-labby-team-id").unwrap(),
        "team-chosen"
    );
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn explicitly_selected_context_never_falls_back_to_local_execution() {
    let home = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    success(
        &run(
            home.path(),
            &["--json", "context", "add", "offline", "--server", &url],
        )
        .await,
    );
    let output = run(
        home.path(),
        &[
            "--json",
            "--context",
            "offline",
            "code",
            "run",
            "--code",
            "async () => 777",
        ],
    )
    .await;
    assert!(!output.status.success());
    assert_eq!(output.stdout, Vec::<u8>::new());
    let failure: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(failure["ok"], false);
    assert!(!home.path().join(".labby/auth.db").exists());
}

#[tokio::test]
async fn explicit_remote_target_is_rejected_for_local_host_operations() {
    let home = tempfile::tempdir().unwrap();
    let output = run(
        home.path(),
        &[
            "--json",
            "--context",
            "anything",
            "host",
            "service",
            "restart",
        ],
    )
    .await;
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "invalid_param");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("this machine only")
    );
    assert_eq!(error["error"]["side_effects"], "none_expected");
}

/// A stopped installation holding one file, and what `labby state` needs.
#[cfg(unix)]
struct StateFixture {
    home: tempfile::TempDir,
}

#[cfg(unix)]
impl StateFixture {
    fn new() -> Self {
        let fixture = Self {
            home: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(fixture.path(".labby")).unwrap();
        fixture.set_mode(".labby", 0o700);
        fixture.write(".labby/.env", "A=backup\n");
        fixture
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.home.path().join(name)
    }

    fn set_mode(&self, name: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(self.path(name), std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
        self.set_mode(name, 0o600);
    }

    fn write_key(&self) {
        self.write("recovery.key", "0123456789abcdef0123456789abcdef");
    }

    /// `Ok(stdout)` or `Err(stderr)`.
    async fn run(&self, args: &[&str]) -> Result<String, String> {
        let mut command = command(self.home.path(), args);
        command.env("LABBY_RECOVERY_KEY_PATH", self.path("recovery.key"));
        let output = tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .expect("command must terminate without an interactive prompt")
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        if output.status.success() {
            Ok(text(&output.stdout))
        } else {
            Err(text(&output.stderr))
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn state_export_takes_any_path_form_and_a_failure_leaves_nothing_in_the_way() {
    let fixture = StateFixture::new();
    let first = ["state", "export", "--output", "backup"];
    let error = fixture.run(&first).await.expect_err("there is no key yet");
    assert!(!fixture.path("backup").exists(), "{error}");

    fixture.write_key();
    for name in ["backup", "slash/", "./dot", "new/nested"] {
        let args = ["state", "export", "--output", name];
        fixture.run(&args).await.expect(name);
        assert!(fixture.path(name).join("manifest.hmac").is_file(), "{name}");
    }

    let error = fixture.run(&first).await.expect_err("never overwritten");
    assert!(
        error.contains("already exists") && error.contains("backup"),
        "{error}"
    );
    assert!(fixture.path("backup/manifest.hmac").is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn state_restore_names_what_it_removes_and_waits_for_a_yes() {
    let fixture = StateFixture::new();
    fixture.write_key();
    let export = ["state", "export", "--output", "backup"];
    fixture.run(&export).await.unwrap();
    fixture.write(".labby/.env", "A=backup\nB=newer\n");
    fixture.write(".labby/newer.txt", "newer");
    let dotenv = || std::fs::read_to_string(fixture.path(".labby/.env")).unwrap();

    let mut restore = vec!["state", "restore", "--bundle", "backup"];
    let error = fixture
        .run(&restore)
        .await
        .expect_err("no terminal to ask on");
    assert!(
        error.contains("newer.txt") && error.contains("--yes"),
        "{error}"
    );
    assert!(fixture.path(".labby/newer.txt").is_file());
    assert_eq!(dotenv(), "A=backup\nB=newer\n");

    let verify = ["state", "verify", "--bundle", "backup"];
    let verified = fixture.run(&verify).await.unwrap();
    restore.push("--yes");
    let restored = fixture.run(&restore).await.unwrap();
    assert_ne!(restored, verified);
    assert!(restored.contains("removed 1"), "{restored}");
    assert!(!fixture.path(".labby/newer.txt").exists());
    assert_eq!(dotenv(), "A=backup\n");
}
