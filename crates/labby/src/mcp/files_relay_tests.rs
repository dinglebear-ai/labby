use serde_json::{Map, Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::config::FilesRelayMode;
use crate::mcp::files_extension::FilesSettings;

fn object(value: Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

fn auth(subject: &str) -> labby_auth::AuthContext {
    labby_auth::AuthContext {
        sub: subject.into(),
        actor_key: None,
        scopes: vec!["lab".into()],
        issuer: "https://lab.example.com".into(),
        via_session: false,
        csrf_token: None,
        email: None,
    }
}

fn caller(subject: &str) -> RelayCaller {
    RelayCaller::from_auth(&McpRouteScope::Root, Some(&auth(subject)))
}

fn arguments() -> Map<String, Value> {
    object(json!({
        "folderId": "f1",
        "files": [{"id": "file-1", "name": "a.txt", "mimeType": "text/plain", "size": 3}],
        "other": {"id": "not-a-file"}
    }))
}

fn issuer(arguments: &Map<String, Value>, settings: FilesSettings) -> RelayIssuer<'_> {
    RelayIssuer {
        upstream: "files",
        oauth_subject: Some("oauth-sub"),
        caller: caller("alice"),
        arguments: Some(arguments),
        settings,
    }
}

fn ticket_of(relayed: &Value) -> &str {
    relay_token(relayed["path"].as_str().expect("path")).expect("ticket")
}

#[test]
fn modes_choose_which_targets_to_relay() {
    let path = object(json!({"path": "/u", "credentials": "omit"}));
    let include = object(json!({"url": "https://up.example.com/u", "credentials": "include"}));
    let presigned = object(json!({"url": "https://s3.example.com/u?sig=x", "credentials": "omit"}));
    for target in [&path, &include, &presigned] {
        assert!(!should_relay(target, FilesRelayMode::Off));
        assert!(should_relay(target, FilesRelayMode::All));
    }
    assert!(should_relay(&path, FilesRelayMode::PathIncludeOnly));
    assert!(should_relay(&include, FilesRelayMode::PathIncludeOnly));
    assert!(!should_relay(&presigned, FilesRelayMode::PathIncludeOnly));
}

#[test]
fn an_upload_relay_target_keeps_the_method_and_type_and_hides_the_original() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let original = object(json!({
        "fileId": "file-1",
        "path": "/storage/secret-key",
        "method": "POST",
        "headers": {"content-type": "text/plain", "X-Amz-Sig": "secret-sig"},
        "credentials": "omit",
        "expiresAt": "2099-01-01T00:00:00Z",
        "_meta": {"note": "x"}
    }));
    let mut so_far = 0;
    let relayed = issuer
        .relay_upload(&original, &mut so_far)
        .expect("relayed");
    assert_eq!(so_far, 3);
    assert_eq!(relayed["fileId"], "file-1");
    assert_eq!(relayed["method"], "POST");
    assert_eq!(relayed["credentials"], "include");
    assert_eq!(relayed["headers"], json!({"Content-Type": "text/plain"}));
    assert!(relayed.get("form").is_none());
    assert!(relayed.get("_meta").is_none());
    let path = relayed["path"].as_str().unwrap();
    assert!(path.starts_with("/labby-files/"), "{path}");
    assert!(files_transfer::is_valid_target_path(path));
    let text = relayed.to_string();
    assert!(
        !text.contains("secret"),
        "the original target stays hidden: {text}"
    );
    // The ticket is capped at the relay lifetime, well before 2099.
    let expires: jiff::Timestamp = relayed["expiresAt"].as_str().unwrap().parse().unwrap();
    assert!(expires < "2030-01-01T00:00:00Z".parse::<jiff::Timestamp>().unwrap());
}

#[test]
fn a_form_target_is_presented_without_form_or_headers() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let original = object(json!({
        "fileId": "file-1", "url": "https://up.example.com/form", "method": "POST",
        "credentials": "include",
        "form": {"fields": [{"name": "policy", "value": "p"}], "fileField": "file"}
    }));
    let relayed = issuer.relay_upload(&original, &mut 0).expect("relayed");
    assert!(relayed.get("form").is_none());
    assert!(relayed.get("headers").is_none());
    assert_eq!(relayed["method"], "POST");
}

#[test]
fn a_relay_target_never_outlives_the_original() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let soon = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_secs(90))
        .unwrap();
    let original = object(json!({
        "fileId": "file-1", "path": "/u", "credentials": "omit",
        "expiresAt": soon.to_string()
    }));
    let relayed = issuer.relay_upload(&original, &mut 0).expect("relayed");
    let expires: jiff::Timestamp = relayed["expiresAt"].as_str().unwrap().parse().unwrap();
    assert!(expires <= soon);
    assert!(expires > jiff::Timestamp::now());
}

#[test]
fn uploads_must_name_a_declared_file_within_the_limits() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let unknown = object(json!({"fileId": "other", "path": "/u", "credentials": "omit"}));
    assert!(issuer.relay_upload(&unknown, &mut 0).is_err());

    let small = FilesSettings {
        max_file_bytes: 2,
        ..FilesSettings::default()
    };
    let target = object(json!({"fileId": "file-1", "path": "/u", "credentials": "omit"}));
    assert!(
        issuer_with(&arguments, small)
            .relay_upload(&target, &mut 0)
            .is_err()
    );

    let per_call = FilesSettings {
        max_call_bytes: 5,
        ..FilesSettings::default()
    };
    let call_limited = issuer_with(&arguments, per_call);
    let mut so_far = 3;
    assert!(call_limited.relay_upload(&target, &mut so_far).is_err());
}

fn issuer_with(arguments: &Map<String, Value>, settings: FilesSettings) -> RelayIssuer<'_> {
    issuer(arguments, settings)
}

#[test]
fn a_download_relay_target_keeps_size_and_digest() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let original = object(json!({
        "name": "orders.csv", "mimeType": "text/csv", "size": 10,
        "digest": {"algorithm": "sha-256", "value": "abc"},
        "path": "/storage/orders", "credentials": "omit", "headers": {"X-Secret": "s"}
    }));
    let relayed = issuer.relay_download(&original, &mut 0).expect("relayed");
    for member in ["name", "mimeType", "size", "digest"] {
        assert_eq!(relayed[member], original[member], "{member}");
    }
    assert!(relayed.get("headers").is_none());
    assert_eq!(relayed["credentials"], "include");
    let too_big = FilesSettings {
        max_file_bytes: 9,
        ..FilesSettings::default()
    };
    assert!(
        issuer_with(&arguments, too_big)
            .relay_download(&original, &mut 0)
            .is_err()
    );
    // Downloads of one result share the per-call limit.
    let call_limit = FilesSettings {
        max_call_bytes: 15,
        ..FilesSettings::default()
    };
    let issuer = issuer_with(&arguments, call_limit);
    let mut total = 0;
    assert!(issuer.relay_download(&original, &mut total).is_ok());
    assert!(issuer.relay_download(&original, &mut total).is_err());
}

#[test]
fn a_ticket_opens_only_for_its_caller_and_only_untampered() {
    let arguments = arguments();
    let issuer = issuer(&arguments, FilesSettings::default());
    let target = object(json!({"fileId": "file-1", "path": "/storage/k", "credentials": "omit"}));
    let relayed = issuer.relay_upload(&target, &mut 0).expect("relayed");
    let token = ticket_of(&relayed).to_owned();

    let opened = open_ticket(&token, &caller("alice")).expect("opens for alice");
    assert_eq!(opened.kind, 'u');
    assert_eq!(opened.upstream, "files");
    assert_eq!(opened.oauth_subject.as_deref(), Some("oauth-sub"));
    assert_eq!(opened.target["path"], "/storage/k");
    assert_eq!(opened.file.as_ref().map(|file| file.size), Some(3));

    assert!(open_ticket(&token, &caller("mallory")).is_none());
    assert!(open_ticket(&token, &RelayCaller::from_auth(&McpRouteScope::Root, None)).is_none());
    let mut tampered = token.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    assert!(open_ticket(&tampered, &caller("alice")).is_none());
    assert!(open_ticket("not-a-ticket", &caller("alice")).is_none());
}

#[test]
fn an_expired_ticket_does_not_open() {
    let ticket = Ticket {
        kind: 'd',
        upstream: "files".into(),
        oauth_subject: None,
        target: json!({"path": "/d", "credentials": "omit"}),
        file: None,
        expires: jiff::Timestamp::now().as_second() - 1,
    };
    let token = seal_ticket(&ticket, &caller("alice")).unwrap();
    assert!(open_ticket(&token, &caller("alice")).is_none());
}

#[test]
fn relay_tokens_come_only_from_relay_paths() {
    assert_eq!(relay_token("/mcp/labby-files/abc"), Some("abc"));
    assert_eq!(relay_token("/team/mcp/labby-files/abc"), Some("abc"));
    assert_eq!(relay_token("/mcp/labby-files/"), None);
    assert_eq!(relay_token("/mcp/labby-files/a/b"), None);
    assert_eq!(relay_token("/mcp"), None);
    assert_eq!(
        crate::api::route_observability::loggable_request_path("/mcp/labby-files/secret"),
        "/mcp/labby-files/<ticket>"
    );
    for path in ["/webhooks/secret", "//webhooks/secret"] {
        assert_eq!(
            crate::api::route_observability::loggable_request_path(path),
            "/webhooks/<address>"
        );
    }
    assert_eq!(
        crate::api::route_observability::loggable_request_path("/mcp"),
        "/mcp"
    );
}

#[test]
fn file_inputs_are_found_by_id_anywhere_in_the_arguments() {
    let arguments = arguments();
    let file = find_file_input(&arguments, "file-1", 0).expect("found");
    assert_eq!(file.name.as_deref(), Some("a.txt"));
    assert_eq!(file.mime_type, "text/plain");
    assert!(
        find_file_input(&arguments, "not-a-file", 0).is_none(),
        "needs a size"
    );
    let nested = json!({"groups": [[{"id": "f1", "mimeType": "text/plain", "size": 3}]]});
    let file = find_file_input(nested.as_object().unwrap(), "f1", 0).expect("in an inner array");
    assert_eq!(file.mime_type, "text/plain");
}

#[test]
fn an_upstream_without_an_http_address_relays_only_presigned_targets() {
    let presigned = json!({"url": "https://storage.example/u?sig=1", "credentials": "omit"});
    assert!(base_address(None, &presigned).is_some());
    for needs in [
        json!({"path": "/storage/k", "credentials": "omit"}),
        json!({"url": "https://storage.example/u", "credentials": "include"}),
    ] {
        assert!(base_address(None, &needs).is_none(), "{needs}");
    }
    let mcp = url::Url::parse("https://upstream.example/mcp").unwrap();
    assert_eq!(base_address(Some(mcp.clone()), &presigned), Some(mcp));
}

/// A relay on `scope` to one HTTP upstream, `files`, served by `server`.
async fn relay_to(server: &MockServer, scope: McpRouteScope, extra: Value) -> RelayRuntime {
    let mut upstream = object(json!({"name": "files", "url": format!("{}/mcp", server.uri())}));
    upstream.extend(object(extra));
    let manager = crate::dispatch::gateway::config_store::test_gateway_manager(
        std::path::PathBuf::from("config.toml"),
        crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
    );
    let config = crate::config::LabConfig {
        upstream: vec![serde_json::from_value(Value::Object(upstream)).expect("upstream")],
        ..Default::default()
    };
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    RelayRuntime {
        manager: Some(Arc::new(manager)),
        route_scope: scope,
        access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
    }
}

/// The relay path Labby hands `alice` on `scope` for an upload target.
fn upload_path(scope: &McpRouteScope, target: Value) -> String {
    let arguments = arguments();
    let relayed = RelayIssuer {
        caller: RelayCaller::from_auth(scope, Some(&auth("alice"))),
        ..issuer(&arguments, FilesSettings::default())
    }
    .relay_upload(&object(target), &mut 0)
    .expect("relayed");
    format!("/mcp{}", relayed["path"].as_str().expect("path"))
}

fn request(method: &str, path: &str, subject: &str, length: Option<usize>) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(length) = length {
        request = request.header(header::CONTENT_LENGTH, length);
    }
    let mut request = request
        .body(Body::from(
            "abcdef"[..length.unwrap_or(0).min(6)].to_owned(),
        ))
        .expect("request");
    request.extensions_mut().insert(auth(subject));
    request
}

fn put(path: &str) -> Request<Body> {
    request("PUT", path, "alice", Some(3))
}

fn omit_target() -> Value {
    json!({"fileId": "file-1", "path": "/storage/k", "credentials": "omit"})
}

async fn accept_uploads(server: &MockServer) {
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
}

async fn received(server: &MockServer) -> Vec<wiremock::Request> {
    server.received_requests().await.expect("recorded")
}

#[tokio::test]
async fn an_upload_is_relayed_byte_for_byte_and_only_as_declared() {
    let server = MockServer::start().await;
    accept_uploads(&server).await;
    let runtime = relay_to(&server, McpRouteScope::Root, json!({})).await;
    let path = upload_path(&McpRouteScope::Root, omit_target());

    for (refused, status) in [
        (request("PUT", &path, "alice", Some(4)), 413),
        (request("PUT", &path, "alice", None), 411),
        (request("GET", &path, "alice", None), 405),
        (request("PUT", &path, "mallory", Some(3)), 404),
    ] {
        let response = serve(runtime.clone(), refused).await;
        assert_eq!(response.status().as_u16(), status);
    }
    assert!(received(&server).await.is_empty(), "nothing was sent");

    let response = serve(runtime, put(&path)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let requests = received(&server).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), "/mcp/storage/k");
    assert_eq!(requests[0].body, b"abc");
}

#[tokio::test]
async fn only_an_include_target_gets_the_upstream_credential() {
    // Cargo and nextest set this one for every test process.
    const TOKEN_ENV: &str = "CARGO_PKG_NAME";
    let server = MockServer::start().await;
    accept_uploads(&server).await;
    let runtime = relay_to(
        &server,
        McpRouteScope::Root,
        json!({"bearer_token_env": TOKEN_ENV, "share_with_members": true}),
    )
    .await;
    let include = json!({"fileId": "file-1", "path": "/storage/k", "credentials": "include"});
    for target in [omit_target(), include] {
        let path = upload_path(&McpRouteScope::Root, target);
        let response = serve(runtime.clone(), put(&path)).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    let requests = received(&server).await;
    assert!(!requests[0].headers.contains_key("authorization"));
    assert_eq!(
        requests[1].headers["authorization"].to_str().unwrap(),
        format!("Bearer {}", std::env::var(TOKEN_ENV).unwrap())
    );
}

#[tokio::test]
async fn a_configured_credential_labby_cannot_get_stops_the_transfer() {
    let server = MockServer::start().await;
    accept_uploads(&server).await;
    for upstream in [
        json!({"bearer_token_env": "LABBY_TEST_FILES_TOKEN_NEVER_SET"}),
        json!({"headers_env": {"X-Key": "LABBY_TEST_FILES_TOKEN_NEVER_SET"}}),
    ] {
        let mut upstream = upstream;
        upstream["share_with_members"] = json!(true);
        let runtime = relay_to(&server, McpRouteScope::Root, upstream).await;
        let include = json!({"fileId": "file-1", "path": "/storage/k", "credentials": "include"});
        let path = upload_path(&McpRouteScope::Root, include);
        let response = serve(runtime, put(&path)).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }
    assert!(received(&server).await.is_empty(), "nothing was sent");
}

/// `alice` is no administrator. A ticket from when she could use the upstream
/// ends with its sharing on the main route, not on a route that names it.
#[tokio::test]
async fn an_upstream_kept_for_administrators_gets_no_transfer_from_others() {
    let server = MockServer::start().await;
    accept_uploads(&server).await;
    let kept = json!({"headers": {"X-Installation": "yes"}});
    let route = McpRouteScope::protected_subset("team", ["files"], Vec::<String>::new(), false);
    for (scope, status) in [
        (McpRouteScope::Root, StatusCode::NOT_FOUND),
        (route, StatusCode::NO_CONTENT),
    ] {
        let runtime = relay_to(&server, scope.clone(), kept.clone()).await;
        let path = upload_path(&scope, omit_target());
        assert_eq!(
            serve(runtime, put(&path)).await.status(),
            status,
            "{scope:?}"
        );
    }
}

#[tokio::test]
async fn a_disabled_upstream_gets_no_transfer() {
    let server = MockServer::start().await;
    accept_uploads(&server).await;
    let runtime = relay_to(&server, McpRouteScope::Root, json!({"enabled": false})).await;
    let path = upload_path(&McpRouteScope::Root, omit_target());
    let response = serve(runtime, put(&path)).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(received(&server).await.is_empty(), "nothing was sent");
}

#[tokio::test]
async fn a_download_passes_a_range_through() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/mcp/out/1"))
        .and(wiremock::matchers::header("range", "bytes=0-1"))
        .respond_with(
            ResponseTemplate::new(206)
                .insert_header("content-range", "bytes 0-1/3")
                .set_body_bytes(b"ab".to_vec()),
        )
        .mount(&server)
        .await;
    let runtime = relay_to(&server, McpRouteScope::Root, json!({})).await;
    let arguments = arguments();
    let original = object(json!({
        "path": "/out/1", "credentials": "omit", "mimeType": "text/plain", "size": 3
    }));
    let relayed = issuer(&arguments, FilesSettings::default())
        .relay_download(&original, &mut 0)
        .expect("relayed");
    let path = format!("/mcp{}", relayed["path"].as_str().unwrap());
    let mut download = request("GET", &path, "alice", None);
    download
        .headers_mut()
        .insert(header::RANGE, "bytes=0-1".parse().unwrap());
    let response = serve(runtime, download).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 0-1/3");
    let body = axum::body::to_bytes(response.into_body(), 10)
        .await
        .unwrap();
    assert_eq!(&body[..], b"ab");
}

fn subset(name: &str, upstreams: &[&str], expose_tools: bool) -> McpRouteScope {
    let mut scope = McpRouteScope::protected_subset(name, upstreams, [""; 0], false);
    if let McpRouteScope::ProtectedSubset {
        expose_tools: tools,
        ..
    } = &mut scope
    {
        *tools = expose_tools;
    }
    scope
}

#[tokio::test]
async fn a_transfer_follows_the_routes_current_access() {
    let server = MockServer::start().await;
    accept_uploads(&server).await;
    let allowed = subset("ops", &["files"], true);
    let path = upload_path(&allowed, omit_target());
    for (scope, why) in [
        (
            subset("ops", &["other"], true),
            "the upstream left the route",
        ),
        (subset("ops", &["files"], false), "tools are not exposed"),
        (subset("other", &["files"], true), "issued on another route"),
        (McpRouteScope::Root, "issued on another route"),
    ] {
        let runtime = relay_to(&server, scope, json!({})).await;
        let response = serve(runtime, put(&path)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{why}");
    }
    let runtime = relay_to(&server, allowed, json!({})).await;
    let mut unbound = put(&path);
    unbound
        .extensions_mut()
        .insert(ProjectAccessObservation::Unavailable);
    let response = serve(runtime.clone(), unbound).await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "project access lost"
    );
    assert!(received(&server).await.is_empty(), "nothing was sent");

    let response = serve(runtime, put(&path)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_team_route_transfer_needs_the_current_credential_binding() {
    let (directory, store, _) = crate::access::test_support::fixture().await;
    let team = "bootstrap-initial-team";
    let binding = store
        .put_team_gateway_credential_binding(crate::access::PutTeamCredentialBinding {
            binding_id: "files-binding".into(),
            team_id: team.into(),
            upstream_name: "files".into(),
            custodian_principal_id: "bootstrap-owner".into(),
            rotated_at_millis: 1,
        })
        .await
        .unwrap();
    let mut scope = subset("team", &["files"], true);
    if let McpRouteScope::ProtectedSubset {
        team_id,
        credential_bindings,
        ..
    } = &mut scope
    {
        *team_id = Some(team.into());
        credential_bindings.insert("files".into(), ("files-binding".into(), binding.generation));
    }
    let server = MockServer::start().await;
    accept_uploads(&server).await;
    let path = upload_path(&scope, omit_target());
    let oauth = json!({"oauth": {
        "mode": "authorization_code_pkce",
        "registration": {"strategy": "dynamic"},
    }});
    let mut runtime = relay_to(&server, scope.clone(), oauth).await;
    runtime.access_runtime = Arc::new(
        crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
    );
    let response = serve(runtime.clone(), put(&path)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    store
        .revoke_team_gateway_credential_binding(team.into(), "files".into(), 2)
        .await
        .unwrap();
    let response = serve(runtime, put(&path)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(received(&server).await.len(), 1);

    // An upstream without OAuth has no Team credential to bind, and its tools
    // run on such a route without one.
    let runtime = relay_to(&server, scope, json!({})).await;
    let response = serve(runtime, put(&path)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}
