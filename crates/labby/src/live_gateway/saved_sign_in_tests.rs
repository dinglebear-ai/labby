//! Which credential a CLI command uses for the Labby on this computer. The
//! environment is process-wide, so each case runs in a child of its own.

#![cfg(target_os = "linux")]

use super::*;
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CASE: &str = "LABBY_SAVED_SIGN_IN_CASE";
const TEST: &str =
    "live_gateway::saved_sign_in_tests::one_sign_in_is_enough_for_the_labby_on_this_computer";
/// What `seed_bridge_test_profile` saves.
const SIGN_IN: &str = "bridge-initial-token";

#[tokio::test]
async fn one_sign_in_is_enough_for_the_labby_on_this_computer() {
    if let Some(case) = std::env::var_os(CASE) {
        return run_case(case.to_str().unwrap()).await;
    }
    let cases = [
        "found",
        "named",
        "exported",
        "mcp-client",
        "ended",
        "signed-out",
    ];
    let children = cases.map(|case| async move {
        let home = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child
            .kill_on_drop(true)
            .args(["--exact", TEST, "--nocapture"])
            .env(CASE, case)
            .env("LABBY_HOME", home.path().join("installation"))
            // Nothing listens there: a proxy does not get to see the credential.
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("http_proxy", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("LABBY_SERVER_URL")
            .env_remove("LABBY_MCP_HTTP_TOKEN")
            .env_remove("CLAUDE_PLUGIN_OPTION_SERVER_URL")
            .env_remove("CLAUDE_PLUGIN_OPTION_API_TOKEN");
        if case == "exported" {
            child.env("LABBY_MCP_HTTP_TOKEN", "exported-token");
        }
        let output = child.output().await.unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{case}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    });
    futures::future::join_all(children).await;
}

/// A Labby that asks nobody to sign in stays usable after a sign-in to it was
/// ended, or never finished: both leave the folder without a sign-in.
async fn signed_out(server: &MockServer) {
    let origin = server.uri().replace("127.0.0.1", "localhost");
    Mock::given(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .mount(server)
        .await;
    Mock::given(path("/v1/gateway/actions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"name": "gateway.reload"}])))
        .mount(server)
        .await;
    let paths = crate::installation::InstallationPaths::resolve().unwrap();
    paths.prepare_root().unwrap();
    labby_runtime::secure_atomic_file::write_secure_atomic(
        &paths.root().join(".env"),
        format!("LABBY_SERVER_URL={origin}\n").as_bytes(),
    )
    .unwrap();
    crate::config::load_dotenv().unwrap();
    let url = Url::parse(&origin).unwrap();
    crate::oauth::cli_session::test_support::seed_bridge_test_profile(paths.root(), &url)
        .await
        .unwrap();
    assert!(crate::oauth::cli_session::logout(&url).await.unwrap());
    let left = std::fs::read_dir(paths.root().join("cli-sessions")).unwrap();
    assert_eq!(left.count(), 1, "the folder stays");
    let found = detect(&LabConfig::default(), "cli").await.unwrap().unwrap();
    assert_eq!((found.token, found.saved_cli_session), (None, None));
    let bound = detect_bound_saved_cli_target(paths.root(), &origin).await;
    assert_eq!(bound.err().unwrap().kind(), "auth_required");
}

async fn run_case(case: &str) {
    drop(rustls::crypto::ring::default_provider().install_default());
    let server = MockServer::start().await;
    if case == "signed-out" {
        return signed_out(&server).await;
    }
    let origin = server.uri();
    let get = |at: &'static str, body: Value| {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
    };
    get("/health", json!({"status": "ok"})).await;
    get(
        "/.well-known/oauth-authorization-server",
        json!({
            "issuer": origin, "authorization_endpoint": format!("{origin}/authorize"),
            "token_endpoint": format!("{origin}/token"), "code_challenge_methods_supported": ["S256"]
        }),
    )
    .await;
    for token in [SIGN_IN, "saved-token", "exported-token"] {
        Mock::given(path("/v1/gateway/actions"))
            .and(header("authorization", format!("Bearer {token}")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!([{"name": "gateway.reload"}])),
            )
            .mount(&server)
            .await;
    }
    // As a gateway answers the shared token of an installation whose owner signs in.
    Mock::given(method("POST"))
        .and(path("/v1/gateway"))
        .respond_with(ResponseTemplate::new(403).set_body_json(
            json!({"kind": "forbidden", "message": "Gateway operation is not authorized"}),
        ))
        .mount(&server)
        .await;

    let paths = crate::installation::InstallationPaths::resolve().unwrap();
    let url = Url::parse(&origin).unwrap();
    // `labby setup` leaves the address in the same file as the token.
    let named = if case == "found" || case == "mcp-client" {
        String::new()
    } else {
        format!("LABBY_SERVER_URL={origin}\n")
    };
    paths.prepare_root().unwrap();
    labby_runtime::secure_atomic_file::write_secure_atomic(
        &paths.root().join(".env"),
        format!("LABBY_MCP_HTTP_TOKEN=saved-token\n{named}").as_bytes(),
    )
    .unwrap();
    crate::config::load_dotenv().unwrap();
    let mut config = LabConfig::default();
    config.mcp.port = url.port();

    let without = detect(&config, "cli").await.unwrap().unwrap();
    let expected = if case == "exported" {
        "exported-token"
    } else {
        "saved-token"
    };
    assert_eq!(without.token.as_deref(), Some(expected));
    let refused = without
        .dispatch_action("gateway.list", json!({}))
        .await
        .unwrap_err();
    let told = refused.to_agent_value();
    assert_eq!(told["kind"], "forbidden");
    let next = told["recovery"]["guidance"].as_str().unwrap();
    assert!(
        next.contains(&format!("labby auth login --server {origin}")),
        "{next}"
    );
    assert_eq!(next.contains("unset"), case == "exported", "{next}");
    assert!(!told.to_string().contains(expected));

    crate::oauth::cli_session::test_support::seed_bridge_test_profile(paths.root(), &url)
        .await
        .unwrap();
    if case == "ended" {
        let saved = std::fs::read_dir(paths.root().join("cli-sessions"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        std::fs::remove_file(saved.path().join("encryption.key")).unwrap();
    }
    let surface = if case == "mcp-client" { "mcp" } else { "cli" };
    let signed_in = detect(&config, surface).await.unwrap().unwrap();
    let uses_sign_in = matches!(case, "found" | "named");
    assert_eq!(
        signed_in.token.as_deref(),
        Some(if uses_sign_in { SIGN_IN } else { expected })
    );
    assert_eq!(signed_in.saved_cli_session.is_some(), uses_sign_in);
}
