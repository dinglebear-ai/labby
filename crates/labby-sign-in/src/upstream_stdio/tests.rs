use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use labby_auth::at_rest::TokenEncryptionKey;
use labby_auth::sqlite::SqliteStore;
use labby_auth::types::UpstreamOauthStateRow;

use super::{
    CALLBACK_PATH, PendingFlow, PendingFlowGuard, StdioOauthCoordinator, authorization_state,
    unix_now,
};

fn test_theme() -> super::CliTheme {
    use labby_output::theme::{ColorPolicy, RenderContext, RenderEnv};
    super::CliTheme::from_context(RenderContext::from_policy(
        ColorPolicy::Auto,
        RenderEnv::stderr(),
    ))
}

#[test]
fn missing_browser_provides_manual_authorization_and_ssh_callback_guidance() {
    let url = "https://issuer.example/authorize?state=test&redirect_uri=http%3A%2F%2F127.0.0.1%3A37811%2Fauth%2Fupstream%2Fcallback";
    let mut output = Vec::new();
    let error = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "browser executable missing",
    ))
    .context("launch browser command");
    super::present_browser_result(url, Err(error), &mut output, test_theme()).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains(url));
    assert!(output.contains("37811:127.0.0.1:37811"));
    assert!(!output.contains("browser executable missing"));
    assert!(output.contains("Waiting"));
}

#[test]
fn manual_authorization_uses_cli_colors_and_respects_plain_output() {
    use labby_output::theme::{CliTheme, ColorPolicy, OutputFormat, RenderEnv};
    let url = "https://issuer.example/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A37811%2Fauth%2Fupstream%2Fcallback";
    for (policy, json, colored) in [
        (ColorPolicy::Color, false, true),
        (ColorPolicy::Plain, false, false),
        (ColorPolicy::Color, true, false),
    ] {
        let format = OutputFormat::from_json_flag(
            json,
            policy,
            RenderEnv {
                stream_is_tty: true,
                no_color: false,
                term: Some("xterm-256color".into()),
                colorterm: Some("truecolor".into()),
                lang: Some("en_US.UTF-8".into()),
                lab_symbols: None,
                columns: Some(100),
                ci: false,
            },
        );
        let theme = CliTheme::from_context(format.render_context());
        let mut output = Vec::new();
        super::present_browser_result(
            url,
            Err(anyhow::anyhow!("missing browser")),
            &mut output,
            theme,
        )
        .unwrap();
        let output = String::from_utf8(output).unwrap();
        assert_eq!(output.contains("\x1b["), colored, "{policy:?} json={json}");
        let plain = strip_ansi_escapes::strip_str(&output);
        assert!(plain.contains(url));
        assert!(plain.contains("ssh -N -L 37811:127.0.0.1:37811"));
        assert!(
            !plain.contains("missing browser"),
            "raw browser diagnostics belong in verbose logs"
        );
    }
}

#[test]
fn successful_browser_launch_does_not_print_authorization_url() {
    let mut output = Vec::new();
    super::present_browser_result(
        "https://issuer.example/authorize?state=private",
        Ok(()),
        &mut output,
        test_theme(),
    )
    .unwrap();
    assert_eq!(output, Vec::<u8>::new());
}

#[tokio::test]
async fn callback_pages_preserve_outcome_and_escape_messages() {
    for (status, heading) in [
        (axum::http::StatusCode::OK, "Authorization Complete"),
        (axum::http::StatusCode::BAD_GATEWAY, "Authorization Failed"),
    ] {
        let response = super::callback_response(status, "<script>untrusted</script>");
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "no-store"
        );
        let body = axum::body::to_bytes(response.into_body(), 512 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(html.contains(heading));
        assert!(html.contains("&lt;script&gt;untrusted&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
    }
}

#[test]
fn callback_path_is_loopback_only_surface() {
    assert_eq!(CALLBACK_PATH, "/auth/upstream/callback");
}

#[test]
fn authorization_state_is_extracted_without_logging_url() {
    let state = authorization_state(
        "https://issuer.example/authorize?client_id=client&state=csrf-value&code_challenge=x",
    )
    .expect("state");
    assert_eq!(state, "csrf-value");
}

#[test]
fn authorization_state_is_required() {
    assert!(authorization_state("https://issuer.example/authorize?client_id=client").is_err());
}

#[tokio::test]
async fn aborting_native_flow_removes_pending_memory_and_durable_state() {
    let directory = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open_with_key(
        directory.path().join("oauth.db"),
        Some(
            TokenEncryptionKey::from_encoded(
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
            )
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    let now = unix_now();
    sqlite
        .save_upstream_oauth_state(UpstreamOauthStateRow {
            upstream_name: "cancelled-upstream".to_string(),
            subject: "gateway".to_string(),
            csrf_token: "cancelled-state".to_string(),
            pkce_verifier: "cancelled-verifier".to_string(),
            expected_issuer: None,
            require_issuer: false,
            requested_scopes: Vec::new(),
            token_endpoint: None,
            redirect_uri: None,
            created_at: now,
            expires_at: now + 300,
        })
        .await
        .unwrap();
    let coordinator =
        StdioOauthCoordinator::new(Arc::new(DashMap::new()), sqlite.clone(), test_theme());
    let task_coordinator = Arc::clone(&coordinator);
    let task = tokio::spawn(async move {
        task_coordinator.pending.insert(
            "cancelled-state".to_string(),
            PendingFlow {
                upstream: "cancelled-upstream".to_string(),
                notify: Arc::new(tokio::sync::Notify::new()),
            },
        );
        let _guard = PendingFlowGuard::new(&task_coordinator, "cancelled-state".to_string());
        std::future::pending::<()>().await;
    });
    tokio::task::yield_now().await;
    assert!(coordinator.pending.contains_key("cancelled-state"));

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if sqlite
                .find_upstream_oauth_state_owner("cancelled-state", now)
                .await
                .unwrap()
                .is_none()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancellation cleanup");

    assert!(!coordinator.pending.contains_key("cancelled-state"));
    assert!(!coordinator.outcomes.contains_key("cancelled-state"));
}
