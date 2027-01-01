#![allow(
    clippy::await_holding_lock,
    clippy::bool_assert_comparison,
    clippy::err_expect,
    clippy::field_reassign_with_default,
    clippy::float_cmp,
    clippy::len_zero,
    clippy::manual_string_new,
    clippy::needless_raw_string_hashes,
    clippy::single_char_pattern,
    clippy::unnested_or_patterns
)]
//! Integration tests for the upstream OAuth manager.
//!
//! These tests stand up a wiremock-backed OAuth authorization server and drive
//! `UpstreamOauthManager` against it. They exist to pin the wire-level behavior
//! of our outbound OAuth client — specifically the `resource` indicator on
//! authorize, issuer binding, S256 enforcement, and CIMD registration.

use std::io;
use std::process::Command;
use std::sync::{Arc, Mutex};

use base64::Engine;
use labby::config::{
    UpstreamConfig, UpstreamOauthConfig, UpstreamOauthMode, UpstreamOauthRegistration,
    canonicalize_upstream_url,
};
use labby::oauth::upstream::encryption::load_key;
use labby::oauth::upstream::manager::UpstreamOauthManager;
use labby::oauth::upstream::types::OauthError;
use labby_auth::sqlite::SqliteStore;
use labby_auth::types::UpstreamOauthCredentialRow;
use serde_json::json;
use tempfile::TempDir;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::{EnvFilter, fmt, prelude::*};
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

static TRACING_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Where the process-wide capture subscriber writes, and which thread it
/// accepts events from.
static CAPTURE_TARGET: Mutex<Option<(std::thread::ThreadId, SharedBuf)>> = Mutex::new(None);

#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

/// Writer for the single globally-installed capture subscriber.
///
/// These tests used to install a thread-local subscriber each
/// (`tracing::subscriber::set_default`). That looks isolated but is not:
/// `tracing` keeps a *process-wide* max-level hint, and installing or dropping
/// a subscriber recomputes it. While one test held its subscriber, another
/// test's guard dropping on a different thread could flip the hint back to
/// OFF, disabling callsites globally — so the running test's own events were
/// filtered out before they ever reached its buffer, and it failed asserting
/// on logs it should have captured. It only ever reproduced under parallel
/// execution (6/10 runs; 0/8 with `--test-threads=1`).
///
/// Installing one subscriber for the whole binary keeps the hint stably on.
/// Capture stays scoped to the calling thread so a concurrent test's events
/// cannot land in this test's buffer.
struct CaptureWriter;

impl<'a> MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureSink;

    fn make_writer(&'a self) -> Self::Writer {
        CaptureSink
    }
}

struct CaptureSink;

impl io::Write for CaptureSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some((thread, target)) = CAPTURE_TARGET.lock().unwrap().as_ref()
            && *thread == std::thread::current().id()
        {
            target.0.lock().unwrap().extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Route this thread's `labby`/`labby_auth` events into a fresh buffer until
/// the returned guard drops.
fn capture_logs_for_this_thread() -> LogCapture {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("labby=info,labby_auth=info"))
            .with(
                fmt::layer()
                    .json()
                    .with_writer(CaptureWriter)
                    .with_ansi(false)
                    .without_time(),
            );
        tracing::subscriber::set_global_default(subscriber)
            .expect("install the capture subscriber once for this test binary");
    });

    let buf = SharedBuf::default();
    *CAPTURE_TARGET.lock().unwrap() = Some((std::thread::current().id(), buf.clone()));
    LogCapture { buf }
}

struct LogCapture {
    buf: SharedBuf,
}

impl LogCapture {
    fn logs(&self) -> String {
        String::from_utf8(self.buf.0.lock().unwrap().clone()).unwrap()
    }
}

impl Drop for LogCapture {
    fn drop(&mut self) {
        *CAPTURE_TARGET.lock().unwrap() = None;
    }
}

// ---------- harness ----------

struct Harness {
    mock: MockServer,
    _tmp: TempDir,
    sqlite: SqliteStore,
    key: labby::oauth::upstream::encryption::EncryptionKey,
}

impl Harness {
    async fn new() -> Self {
        let mock = MockServer::start().await;
        let tmp = TempDir::new().expect("tempdir");
        let sqlite = SqliteStore::open(tmp.path().join("auth.sqlite"))
            .await
            .expect("sqlite open");
        let key_b64 = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
        let key = load_key(&key_b64).expect("key");
        Self {
            mock,
            _tmp: tmp,
            sqlite,
            key,
        }
    }

    fn upstream_url(&self) -> String {
        self.mock.uri()
    }

    fn as_url(&self) -> String {
        self.mock.uri()
    }

    fn selected_issuer(&self) -> String {
        format!("{}/", self.mock.uri())
    }

    /// Mount an AS metadata document with the given fields. `issuer` and
    /// `code_challenge_methods_supported` are nullable so we can exercise
    /// degenerate configurations.
    async fn mount_metadata(
        &self,
        issuer: Option<&str>,
        methods: Option<&[&str]>,
        endpoint_override: Option<(&str, &str)>,
    ) {
        let (auth_ep, token_ep) = endpoint_override
            .map(|(a, t)| (a.to_string(), t.to_string()))
            .unwrap_or_else(|| {
                (
                    format!("{}/authorize", self.as_url()),
                    format!("{}/token", self.as_url()),
                )
            });
        let mut body = json!({
            "authorization_endpoint": auth_ep,
            "token_endpoint": token_ep,
        });
        if let Some(iss) = issuer {
            body["issuer"] = json!(iss);
        }
        if let Some(m) = methods {
            body["code_challenge_methods_supported"] = json!(m);
        }
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.mock)
            .await;
    }

    async fn mount_metadata_with_registration(&self) {
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": self.selected_issuer(),
                "authorization_endpoint": format!("{}/authorize", self.as_url()),
                "token_endpoint": format!("{}/token", self.as_url()),
                "registration_endpoint": format!("{}/register", self.as_url()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&self.mock)
            .await;
    }

    /// Mock the resource-metadata probe to 404 so rmcp falls through to
    /// direct AS discovery at `.well-known/oauth-authorization-server`.
    async fn mount_no_resource_metadata(&self) {
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-protected-resource"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&self.mock)
            .await;
    }

    async fn mount_token_endpoint(&self) {
        self.mount_token_endpoint_with_expires(3600).await;
    }

    async fn mount_token_endpoint_with_expires(&self, expires_in: u64) {
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "access-xyz",
                "token_type": "Bearer",
                "expires_in": expires_in,
                "refresh_token": "refresh-xyz",
                "scope": "read"
            })))
            .mount(&self.mock)
            .await;
    }

    fn upstream_cfg(&self, registration: UpstreamOauthRegistration) -> UpstreamConfig {
        UpstreamConfig {
            secret_env: Default::default(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            name: "test".into(),
            url: Some(self.upstream_url()),
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: None,
            command: None,
            args: vec![],
            env: std::collections::BTreeMap::new(),
            proxy_resources: false,
            proxy_prompts: false,
            expose_tools: None,
            expose_resources: None,
            expose_prompts: None,
            proxy_skills: false,
            proxy_apps: false,
            share_with_members: false,
            expose_skills: None,
            code_mode_hint: None,
            oauth: Some(UpstreamOauthConfig {
                mode: UpstreamOauthMode::AuthorizationCodePkce,
                registration,
                scopes: Some(vec!["read".into()]),
                credential: Default::default(),
                additional_endpoint_origins: vec![],
                prefer_client_metadata_document: None,
            }),
            imported_from: None,
            priority: 1.0,
        }
    }

    fn manager(&self, cfg: UpstreamConfig) -> UpstreamOauthManager {
        UpstreamOauthManager::new(
            self.sqlite.clone(),
            self.key.clone(),
            cfg,
            "https://lab.example/v1/gateway/oauth/callback".into(),
        )
    }
}

fn preregistered() -> UpstreamOauthRegistration {
    UpstreamOauthRegistration::Preregistered {
        client_id: "lab-client".into(),
        client_secret_env: None,
    }
}

fn dynamic() -> UpstreamOauthRegistration {
    UpstreamOauthRegistration::Dynamic
}

// ---------- tests ----------

#[tokio::test]
async fn canonical_url_strips_default_port_and_lowercases_host() {
    assert_eq!(
        canonicalize_upstream_url("https://Example.COM:443/mcp").unwrap(),
        "https://example.com/mcp"
    );
    assert_eq!(
        canonicalize_upstream_url("http://Example.COM:80/mcp/").unwrap(),
        "http://example.com/mcp/"
    );
}

#[tokio::test]
async fn missing_code_challenge_methods_returns_unsupported() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), None, None)
        .await;
    let m = h.manager(h.upstream_cfg(preregistered()));

    let err = m.begin_authorization("alice").await.unwrap_err();
    assert!(
        matches!(err, OauthError::UnsupportedMethod(_)),
        "expected UnsupportedMethod, got {err:?}"
    );
}

#[tokio::test]
async fn plain_pkce_only_returns_unsupported() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["plain"]), None)
        .await;
    let m = h.manager(h.upstream_cfg(preregistered()));

    let err = m.begin_authorization("alice").await.unwrap_err();
    assert!(
        matches!(err, OauthError::UnsupportedMethod(_)),
        "expected UnsupportedMethod, got {err:?}"
    );
}

#[tokio::test]
async fn authorize_url_carries_canonical_resource_indicator() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;
    let expected_resource = canonicalize_upstream_url(&h.upstream_url()).unwrap();
    let m = h.manager(h.upstream_cfg(preregistered()));

    let begin = m.begin_authorization("alice").await.expect("begin");
    let u = Url::parse(&begin.authorization_url).expect("authorize url parses");
    let resource = u
        .query_pairs()
        .find(|(k, _)| k == "resource")
        .map(|(_, v)| v.into_owned());
    assert_eq!(
        resource.as_deref(),
        Some(expected_resource.as_str()),
        "authorize url missing canonical resource indicator"
    );
    let method = u
        .query_pairs()
        .find(|(k, _)| k == "code_challenge_method")
        .map(|(_, v)| v.into_owned());
    assert_eq!(method.as_deref(), Some("S256"));
}

#[tokio::test]
async fn token_exchange_carries_canonical_resource_indicator() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;
    h.mount_token_endpoint().await;
    let expected_resource = canonicalize_upstream_url(&h.upstream_url()).unwrap();
    let m = h.manager(h.upstream_cfg(preregistered()));

    let begin = m.begin_authorization("alice").await.expect("begin");
    let authorize_url = Url::parse(&begin.authorization_url).unwrap();
    let state = authorize_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .expect("state");
    m.complete_authorization_callback("alice", "fake-code", &state)
        .await
        .expect("exchange");

    let recorded = h.mock.received_requests().await.expect("record enabled");
    let token_req = recorded
        .iter()
        .find(|r| r.method.as_str() == "POST" && r.url.path() == "/token")
        .expect("token request recorded");
    let body = std::str::from_utf8(&token_req.body).expect("utf8 body");
    let resource_value = url::form_urlencoded::parse(body.as_bytes())
        .find(|(k, _)| k == "resource")
        .map(|(_, v)| v.into_owned());
    assert_eq!(
        resource_value.as_deref(),
        Some(expected_resource.as_str()),
        "token exchange body missing canonical resource indicator; body was: {body}"
    );
}

/// A server whose sign-in page is on another origin than its issuer and sends
/// no `iss` works only while the administrator lists that origin.
#[tokio::test]
async fn a_listed_sign_in_origin_may_answer_without_iss() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(
        Some(&h.selected_issuer()),
        Some(&["S256"]),
        Some((
            "https://login.example/authorize",
            &format!("{}/token", h.as_url()),
        )),
    )
    .await;
    h.mount_token_endpoint().await;

    let mut cfg = h.upstream_cfg(preregistered());
    let unlisted = h.manager(cfg.clone());
    assert!(matches!(
        unlisted.begin_authorization("alice").await,
        Err(OauthError::IssuerMismatch(_))
    ));

    cfg.oauth.as_mut().unwrap().additional_endpoint_origins = vec!["https://login.example".into()];
    let begin = h
        .manager(cfg.clone())
        .begin_authorization("alice")
        .await
        .expect("begin");
    let state = Url::parse(&begin.authorization_url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .expect("state");
    // A second manager, as after a restart.
    let resumed = h.manager(cfg);
    assert!(matches!(
        resumed
            .complete_authorization_callback_with_issuer(
                "alice",
                "fake-code",
                &state,
                Some("https://other.example"),
            )
            .await,
        Err(OauthError::IssuerMismatch(_))
    ));
    resumed
        .complete_authorization_callback("alice", "fake-code", &state)
        .await
        .expect("exchange");
}

#[tokio::test]
async fn issuer_missing_returns_issuer_mismatch() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(None, Some(&["S256"]), None).await;
    let m = h.manager(h.upstream_cfg(preregistered()));

    let err = m.begin_authorization("alice").await.unwrap_err();
    assert!(
        matches!(err, OauthError::IssuerMismatch(_)),
        "expected IssuerMismatch for missing issuer, got {err:?}"
    );
}

#[tokio::test]
async fn issuer_endpoint_host_mismatch_returns_issuer_mismatch() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(
        Some("https://good.example"),
        Some(&["S256"]),
        Some((
            "https://evil.example/authorize",
            "https://evil.example/token",
        )),
    )
    .await;
    let m = h.manager(h.upstream_cfg(preregistered()));

    let err = m.begin_authorization("alice").await.unwrap_err();
    assert!(
        matches!(err, OauthError::IssuerMismatch(_)),
        "expected IssuerMismatch for endpoint host drift, got {err:?}"
    );
}

#[tokio::test]
async fn google_split_endpoint_metadata_cannot_substitute_for_selected_issuer() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(
        Some("https://accounts.google.com"),
        Some(&["S256"]),
        Some((
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://oauth2.googleapis.com/token",
        )),
    )
    .await;
    let m = h.manager(h.upstream_cfg(preregistered()));

    let error = m.begin_authorization("alice").await.unwrap_err();
    assert!(
        matches!(error, OauthError::IssuerMismatch(_)),
        "Google-shaped metadata must not bypass exact selected-issuer binding: {error:?}"
    );
}

#[tokio::test]
async fn cimd_registration_uses_metadata_url_as_client_id() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;
    let cimd_url = "https://lab.example/.well-known/oauth-client-metadata";
    let m = h.manager(
        h.upstream_cfg(UpstreamOauthRegistration::ClientMetadataDocument {
            url: cimd_url.into(),
        }),
    );

    let begin = m.begin_authorization("alice").await.expect("begin");
    let u = Url::parse(&begin.authorization_url).unwrap();
    let client_id = u
        .query_pairs()
        .find(|(k, _)| k == "client_id")
        .map(|(_, v)| v.into_owned());
    assert_eq!(client_id.as_deref(), Some(cimd_url));
}

#[tokio::test]
async fn dynamic_begin_authorization_reregisters_when_pending_client_is_stale() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata_with_registration().await;
    h.sqlite
        .save_dynamic_client_registration("test", "alice", "stale-client")
        .await
        .expect("seed stale dynamic registration");
    h.sqlite
        .upsert_upstream_oauth_credentials(UpstreamOauthCredentialRow {
            upstream_name: "test".into(),
            subject: "alice".into(),
            client_id: "stale-client".into(),
            granted_scopes_json: "[]".into(),
            token_blob: Vec::new(),
            token_blob_nonce: Vec::new(),
            token_received_at: 0,
            access_token_expires_at: 0,
            refresh_token_present: false,
        })
        .await
        .expect("seed stale stored credentials");
    Mock::given(method("POST"))
        .and(path("/register"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "client_id": "fresh-client",
            "redirect_uris": ["https://lab.example/v1/gateway/oauth/callback"],
            "token_endpoint_auth_method": "none"
        })))
        .mount(&h.mock)
        .await;
    let m = h.manager(h.upstream_cfg(dynamic()));

    let begin = m.begin_authorization("alice").await.expect("begin");
    let u = Url::parse(&begin.authorization_url).expect("authorize url parses");
    let client_id = u
        .query_pairs()
        .find(|(k, _)| k == "client_id")
        .map(|(_, v)| v.into_owned());
    let stored_client_id = h
        .sqlite
        .find_dynamic_client_registration("test", "alice")
        .await
        .expect("dynamic registration lookup");

    assert_eq!(client_id.as_deref(), Some("fresh-client"));
    assert_eq!(stored_client_id.as_deref(), Some("fresh-client"));
    let recorded = h.mock.received_requests().await.expect("record enabled");
    let register_count = recorded
        .iter()
        .filter(|request| request.method.as_str() == "POST" && request.url.path() == "/register")
        .count();
    assert_eq!(register_count, 1);
}

/// A sign-in saved by a Labby that did not keep the token endpoint cannot be
/// finished, and says what to do instead of failing with an internal error.
#[tokio::test]
async fn a_sign_in_from_before_the_update_asks_to_start_again() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;
    h.mount_token_endpoint().await;
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    let cfg = h.upstream_cfg(preregistered());
    h.sqlite
        .save_upstream_oauth_state(labby_auth::types::UpstreamOauthStateRow {
            upstream_name: cfg.name.clone(),
            subject: "alice".into(),
            csrf_token: "old-state".into(),
            pkce_verifier: "verifier".into(),
            expected_issuer: Some(h.selected_issuer()),
            require_issuer: false,
            requested_scopes: Vec::new(),
            token_endpoint: None,
            redirect_uri: None,
            created_at: now,
            expires_at: now + 300,
        })
        .await
        .unwrap();
    let error = h
        .manager(cfg)
        .complete_authorization_callback("alice", "fake-code", "old-state")
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "oauth_state_invalid");
    assert!(error.to_string().contains("start it again"), "{error}");
}

#[tokio::test]
async fn subject_lookup_survives_restart_for_saved_state() {
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;
    let manager = h.manager(h.upstream_cfg(preregistered()));

    let begin = manager.begin_authorization("alice").await.expect("begin");
    let authorize_url = Url::parse(&begin.authorization_url).unwrap();
    let state = authorize_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .expect("state");

    let restarted_manager = h.manager(h.upstream_cfg(preregistered()));
    let subject = restarted_manager
        .subject_for_state(&state)
        .await
        .expect("lookup");
    assert_eq!(subject.as_deref(), Some("alice"));
}

#[tokio::test(flavor = "current_thread")]
async fn build_auth_client_logs_near_expiry_refresh_lifecycle_without_secrets() {
    if std::env::var_os("LABBY_UPSTREAM_OAUTH_LOG_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().expect("test executable path"))
            .env("LABBY_UPSTREAM_OAUTH_LOG_CHILD", "1")
            .args([
                "--exact",
                "build_auth_client_logs_near_expiry_refresh_lifecycle_without_secrets",
                "--nocapture",
            ])
            .output()
            .expect("spawn isolated OAuth log-capture test");
        assert!(
            output.status.success(),
            "isolated OAuth log-capture test failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    build_auth_client_logs_near_expiry_refresh_lifecycle_without_secrets_inner().await;
}

#[allow(clippy::await_holding_lock)]
async fn build_auth_client_logs_near_expiry_refresh_lifecycle_without_secrets_inner() {
    let _tracing_lock = TRACING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let capture = capture_logs_for_this_thread();

    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;
    h.mount_token_endpoint_with_expires(10).await;
    let m = h.manager(h.upstream_cfg(preregistered()));

    let begin = m.begin_authorization("alice").await.expect("begin");
    let authorize_url = Url::parse(&begin.authorization_url).unwrap();
    let state = authorize_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .expect("state");
    m.complete_authorization_callback("alice", "fake-code", &state)
        .await
        .expect("exchange");

    let _client = m.build_auth_client("alice").await.expect("auth client");

    let logs = capture.logs();
    assert!(logs.contains("upstream oauth: access token nearing expiry"));
    assert!(logs.contains("upstream oauth: token refresh attempt"));
    assert!(logs.contains("upstream oauth: token refresh succeeded"));
    assert!(logs.contains("\"provider\":\"test\""));
    assert!(logs.contains("\"scope\":\"count=1;id="));
    assert!(!logs.contains("\"scope\":\"read\""));
    assert!(!logs.contains("access-xyz"), "access token leaked: {logs}");
    assert!(
        !logs.contains("refresh-xyz"),
        "refresh token leaked: {logs}"
    );
    assert!(
        !logs.contains("fake-code"),
        "authorization code leaked: {logs}"
    );
    assert!(!logs.contains(&state), "csrf state leaked: {logs}");
}

#[tokio::test(flavor = "current_thread")]
async fn build_auth_client_with_logs_near_expiry_refresh_lifecycle() {
    if std::env::var_os("LABBY_UPSTREAM_OAUTH_LOG_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().expect("test executable path"))
            .env("LABBY_UPSTREAM_OAUTH_LOG_CHILD", "1")
            .args([
                "--exact",
                "build_auth_client_with_logs_near_expiry_refresh_lifecycle",
                "--nocapture",
            ])
            .output()
            .expect("spawn isolated OAuth log-capture test");
        assert!(
            output.status.success(),
            "isolated OAuth log-capture test failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    build_auth_client_with_logs_near_expiry_refresh_lifecycle_inner().await;
}

async fn build_auth_client_with_logs_near_expiry_refresh_lifecycle_inner() {
    // Regression test for the live P-H4 pool path (`build_auth_client_with`,
    // reached via `AuthClientCache::get_or_build_capped`): it used to swallow
    // the get_access_token() outcome with no success/failure log at all,
    // unlike its `build_auth_client` twin above, which masked a stuck
    // token-refresh failure in production for weeks.
    let _tracing_lock = TRACING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let capture = capture_logs_for_this_thread();

    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;
    h.mount_token_endpoint_with_expires(10).await;
    let m = h.manager(h.upstream_cfg(preregistered()));

    let begin = m.begin_authorization("alice").await.expect("begin");
    let authorize_url = Url::parse(&begin.authorization_url).unwrap();
    let state = authorize_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .expect("state");
    m.complete_authorization_callback("alice", "fake-code", &state)
        .await
        .expect("exchange");

    let _client = m
        .build_auth_client_with("alice", reqwest::Client::new())
        .await
        .expect("auth client");

    let logs = capture.logs();
    assert!(logs.contains("upstream oauth: access token nearing expiry"));
    assert!(logs.contains("upstream oauth: token refresh attempt"));
    assert!(logs.contains("upstream oauth: token refresh succeeded (with_client)"));
}

#[tokio::test]
async fn build_auth_client_with_skips_live_retry_after_a_recent_failure() {
    // Regression test for the refresh-failure circuit breaker: once a
    // refresh fails for a near-expiry credential, a second call within the
    // cooldown window must fail fast without a second live request to the
    // authorization server -- this is what used to hammer Google's token
    // endpoint on every single request for a dead refresh token.
    let h = Harness::new().await;
    h.mount_no_resource_metadata().await;
    h.mount_metadata(Some(&h.selected_issuer()), Some(&["S256"]), None)
        .await;

    // First /token call (the initial code exchange) succeeds with a token
    // that's already within the proactive refresh window. rmcp 3.11+ refreshes
    // once under min(30s, lifetime/2) remains, so use an expired token.
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access-xyz",
            "token_type": "Bearer",
            "expires_in": 0,
            "refresh_token": "refresh-xyz",
            "scope": "read"
        })))
        .up_to_n_times(1)
        .mount(&h.mock)
        .await;
    // Every subsequent /token call (the refresh attempt(s)) fails like a
    // revoked/expired refresh token does against the real Google endpoint.
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": "Token has been expired or revoked."
        })))
        .mount(&h.mock)
        .await;

    let m = h.manager(h.upstream_cfg(preregistered()));
    let begin = m.begin_authorization("alice").await.expect("begin");
    let authorize_url = Url::parse(&begin.authorization_url).unwrap();
    let state = authorize_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .expect("state");
    m.complete_authorization_callback("alice", "fake-code", &state)
        .await
        .expect("exchange");

    let first = m
        .build_auth_client_with("alice", reqwest::Client::new())
        .await;
    assert!(matches!(first, Err(OauthError::NeedsReauth(_))));
    let token_calls_after_first_failure = h
        .mock
        .received_requests()
        .await
        .expect("record enabled")
        .iter()
        .filter(|r| r.url.path() == "/token")
        .count();

    let second = m
        .build_auth_client_with("alice", reqwest::Client::new())
        .await;
    assert!(matches!(second, Err(OauthError::NeedsReauth(_))));
    let token_calls_after_second_attempt = h
        .mock
        .received_requests()
        .await
        .expect("record enabled")
        .iter()
        .filter(|r| r.url.path() == "/token")
        .count();

    assert_eq!(
        token_calls_after_first_failure, token_calls_after_second_attempt,
        "second build_auth_client_with call should have been skipped by the circuit breaker, not hit the authorization server again"
    );
}
