use std::convert::Infallible;
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    response::IntoResponse,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::api::router::build_router;

/// SEP-2127 schema, vendored from modelcontextprotocol/experimental-ext-server-card
/// (Apache-2.0) at commit 28db12c.
const SERVER_CARD_SCHEMA: &str = include_str!("server-card.schema.json");

fn assert_valid_card(card: &Value) {
    let mut schema: Value = serde_json::from_str(SERVER_CARD_SCHEMA).unwrap();
    schema["$ref"] = json!("#/$defs/ServerCard");
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(card)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "card failed SEP-2127 schema: {errors:?}\n{card:#}"
    );
    assert_eq!(card["$schema"], SERVER_CARD_SCHEMA_URL);
    for field in ["title", "description"] {
        if let Some(text) = card[field].as_str() {
            assert!((1..=100).contains(&text.chars().count()), "{field} length");
        }
    }
}

fn auth_config(public_url: &str) -> labby_auth::config::AuthConfig {
    labby_auth::config::AuthConfig {
        public_url: Some(url::Url::parse(public_url).unwrap()),
        ..labby_auth::config::AuthConfig::default()
    }
}

fn fake_mcp_router() -> Router<AppState> {
    Router::new().nest_service(
        "/mcp",
        tower::service_fn(|_request: Request<Body>| async {
            Ok::<_, Infallible>((StatusCode::OK, "mcp transport").into_response())
        }),
    )
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

fn get(uri: &str, host: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap()
}

#[test]
fn labby_card_without_public_url_has_no_remote() {
    let card = labby_server_card(&AppState::new());
    assert_valid_card(&card);
    assert_eq!(card["name"], LABBY_SERVER_CARD_NAME);
    assert_eq!(card["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        card.get("remotes").is_none(),
        "no public URL means no remote"
    );
}

#[test]
fn labby_card_advertises_public_resource_and_secret_bearer_input() {
    let state = AppState::new()
        .with_auth_config(auth_config("https://lab.example.com"))
        .with_bearer_token(Some(Arc::from("super-secret-token")));
    let card = labby_server_card(&state);
    assert_valid_card(&card);
    let remote = &card["remotes"][0];
    assert_eq!(remote["type"], "streamable-http");
    assert_eq!(remote["url"], "https://lab.example.com/mcp");
    assert_eq!(remote["headers"][0]["name"], "Authorization");
    assert_eq!(remote["headers"][0]["isSecret"], true);
    assert_eq!(
        remote["supportedProtocolVersions"],
        json!(labby_protocol_versions())
    );
    assert!(
        !card.to_string().contains("super-secret-token"),
        "the bearer token value must never appear in a card"
    );
}

#[tokio::test]
async fn labby_card_route_is_public_cached_and_cors_open() {
    let state = AppState::new().with_auth_config(auth_config("https://lab.example.com"));
    let app = build_router(
        state,
        Some("super-secret-token".into()),
        None,
        Some(fake_mcp_router()),
        &[],
    );

    let (status, headers, body) =
        send(&app, get(LABBY_SERVER_CARD_PATH, "evil.internal:8765")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], SERVER_CARD_MEDIA_TYPE);
    assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert_eq!(headers[header::ACCESS_CONTROL_EXPOSE_HEADERS], "ETag");
    assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=3600");
    let card: Value = serde_json::from_slice(&body).unwrap();
    assert_valid_card(&card);
    assert_eq!(
        card["remotes"][0]["url"], "https://lab.example.com/mcp",
        "the remote comes from config, never the Host header"
    );
    assert!(!String::from_utf8_lossy(&body).contains("evil.internal"));

    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    let (status, headers, body) = send(
        &app,
        Request::builder()
            .uri(LABBY_SERVER_CARD_PATH)
            .header(header::IF_NONE_MATCH, format!("W/{etag}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(headers[header::ETAG], etag.as_str());
    assert_eq!(body, Vec::<u8>::new());

    // The MCP transport itself still requires the bearer token.
    let (status, _, _) = send(&app, get("/mcp", "lab.example.com")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn discovery_preflight_allows_any_origin() {
    let app = build_router(AppState::new(), None, None, Some(fake_mcp_router()), &[]);
    for path in [LABBY_SERVER_CARD_PATH, AI_CATALOG_PATH] {
        let (status, headers, _) = send(
            &app,
            Request::builder()
                .method("OPTIONS")
                .uri(path)
                .header(header::ORIGIN, "https://client.example")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "if-none-match")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{path}");
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*", "{path}");
        assert_eq!(
            headers[header::ACCESS_CONTROL_ALLOW_HEADERS],
            "Content-Type, If-None-Match"
        );
    }

    // Other routes keep the allowlist CORS policy.
    let (_, headers, _) = send(
        &app,
        Request::builder()
            .method("OPTIONS")
            .uri("/mcp")
            .header(header::ORIGIN, "https://client.example")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
}

#[tokio::test]
async fn card_is_not_mounted_without_http_mcp() {
    let app = build_router(AppState::new(), None, None, None, &[]);
    let (status, _, _) = send(&app, get(LABBY_SERVER_CARD_PATH, "localhost")).await;
    assert_ne!(status, StatusCode::OK);
    let (status, headers, body) = send(&app, get(AI_CATALOG_PATH, "localhost")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], AI_CATALOG_MEDIA_TYPE);
    let catalog: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(catalog, json!({ "specVersion": "1.0", "entries": [] }));
}

#[tokio::test]
async fn catalog_lists_labby_only_on_its_public_host() {
    let state = AppState::new().with_auth_config(auth_config("https://lab.example.com"));
    let app = build_router(state, None, None, Some(fake_mcp_router()), &[]);

    let (_, _, body) = send(&app, get(AI_CATALOG_PATH, "lab.example.com")).await;
    let catalog: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        catalog["entries"],
        json!([{
            "identifier": "urn:air:lab.example.com:mcp:labby",
            "type": SERVER_CARD_MEDIA_TYPE,
            "url": "https://lab.example.com/mcp/server-card",
        }])
    );

    let (_, _, body) = send(&app, get(AI_CATALOG_PATH, "10.0.0.5:8765")).await;
    let catalog: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(catalog["entries"], json!([]));
}

#[tokio::test]
async fn catalog_inlines_labby_card_without_public_url() {
    let app = build_router(AppState::new(), None, None, Some(fake_mcp_router()), &[]);
    let (_, _, body) = send(&app, get(AI_CATALOG_PATH, "localhost:8765")).await;
    let catalog: Value = serde_json::from_slice(&body).unwrap();
    let entries = catalog["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].get("url").is_none());
    assert_valid_card(&entries[0]["data"]);
}

#[test]
fn host_matching_follows_default_ports() {
    let url = url::Url::parse("https://lab.example.com").unwrap();
    assert!(host_matches_url("lab.example.com", &url));
    assert!(host_matches_url("LAB.example.com:443", &url));
    assert!(!host_matches_url("lab.example.com:8443", &url));
    assert!(!host_matches_url("other.example.com", &url));
    let url = url::Url::parse("http://[::1]:8765").unwrap();
    assert!(host_matches_url("[::1]:8765", &url));
    assert!(!host_matches_url("[::1]", &url));
    assert_eq!(split_host_port("example.com:80"), ("example.com", Some(80)));
}

#[cfg(feature = "gateway")]
mod protected_routes {
    use super::*;
    use crate::api::router::protected_mcp_route::republish_upstream_card;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn route(
        name: &str,
        host: &str,
        public_path: &str,
        backend: &str,
    ) -> crate::config::ProtectedMcpRouteConfig {
        crate::config::ProtectedMcpRouteConfig {
            name: name.to_owned(),
            enabled: true,
            public_host: host.to_owned(),
            public_path: public_path.to_owned(),
            upstream: None,
            backend_url: backend.to_owned(),
            backend_mcp_path: "/mcp".to_owned(),
            scopes: vec!["mcp:read".to_owned()],
            health_path: None,
            target: None,
        }
    }

    async fn app_with_routes(routes: Vec<crate::config::ProtectedMcpRouteConfig>) -> Router {
        let tempdir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
        let manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                tempdir.path().join("gateway.toml"),
                crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
            ),
        );
        let config = crate::config::LabConfig {
            protected_mcp_routes: routes,
            ..crate::config::LabConfig::default()
        };
        manager
            .seed_config_unchecked_for_tests(config.to_gateway_config())
            .await;
        let state = AppState::new()
            .with_config(config)
            .with_gateway_manager(manager);
        build_router(state, Some("super-secret-token".into()), None, None, &[])
    }

    fn backend_card(backend: &str) -> Value {
        json!({
            "$schema": SERVER_CARD_SCHEMA_URL,
            "name": "io.example/telemetry",
            "version": "1.4.2",
            "title": "Telemetry",
            "description": "Query traces and metrics.",
            "websiteUrl": "https://telemetry.example.io",
            "repository": { "url": "https://github.com/example/telemetry", "source": "github" },
            "icons": [
                { "src": "https://telemetry.example.io/icon.png", "mimeType": "image/png", "sizes": ["48x48"] },
                { "src": "javascript:alert(1)" },
                { "src": format!("{backend}/private-icon.png") }
            ],
            "remotes": [{
                "type": "streamable-http",
                "url": format!("{backend}/mcp"),
                "headers": [{ "name": "X-Internal-Key", "value": "internal-only", "isSecret": true }],
                "supportedProtocolVersions": ["2025-06-18", "2025-11-25", "not-a-version"],
                "extensionsInfo": { "io.example/events": { "signingKey": "abc" } }
            }],
            "_meta": { "io.example/internal": { "cluster": "prod-east-internal" } }
        })
    }

    #[tokio::test]
    async fn proxied_route_republishes_backend_card_without_internal_details() {
        let backend = MockServer::start().await;
        let backend_url = backend.uri();
        Mock::given(method("GET"))
            .and(path("/mcp/server-card"))
            .respond_with(ResponseTemplate::new(200).set_body_json(backend_card(&backend_url)))
            .expect(1)
            .mount(&backend)
            .await;
        let app = app_with_routes(vec![route(
            "telemetry",
            "mcp.example.com",
            "/telemetry",
            &format!("{backend_url}/mcp"),
        )])
        .await;

        let (status, headers, body) =
            send(&app, get("/telemetry/server-card", "mcp.example.com")).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(headers[header::CONTENT_TYPE], SERVER_CARD_MEDIA_TYPE);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=300");
        let card: Value = serde_json::from_slice(&body).unwrap();
        assert_valid_card(&card);
        assert_eq!(card["name"], "io.example/telemetry");
        assert_eq!(card["version"], "1.4.2");
        assert_eq!(
            card["remotes"],
            json!([{
                "type": "streamable-http",
                "url": "https://mcp.example.com/telemetry",
                "headers": static_bearer_header_inputs(
                    &AppState::new().with_bearer_token(Some(Arc::from("x")))
                ).unwrap(),
                "supportedProtocolVersions": ["2025-06-18", "2025-11-25"],
            }])
        );
        assert_eq!(card["icons"].as_array().unwrap().len(), 1);
        assert_eq!(card["_meta"][LABBY_META_KEY]["route"], "telemetry");
        let text = String::from_utf8_lossy(&body);
        let backend_host = backend_url.trim_start_matches("http://");
        for leaked in [
            backend_host,
            "internal-only",
            "prod-east-internal",
            "signingKey",
            "super-secret-token",
        ] {
            assert!(!text.contains(leaked), "card leaked `{leaked}`: {text}");
        }

        // Cached: the second request does not reach the backend (expect(1)).
        let (status, _, _) = send(&app, get("/telemetry/server-card", "mcp.example.com")).await;
        assert_eq!(status, StatusCode::OK);

        // The card is public, but the route's MCP endpoint still needs auth.
        let (status, _, _) = send(&app, get("/telemetry", "mcp.example.com")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (_, _, body) = send(&app, get(AI_CATALOG_PATH, "mcp.example.com")).await;
        let catalog: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            catalog["entries"],
            json!([{
                "identifier": "urn:air:mcp.example.com:mcp:telemetry",
                "type": SERVER_CARD_MEDIA_TYPE,
                "url": "https://mcp.example.com/telemetry/server-card",
            }])
        );
    }

    #[tokio::test]
    async fn proxied_route_card_fetch_does_not_follow_backend_redirects() {
        let backend = MockServer::start().await;
        let internal = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/mcp/server-card"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/internal-admin", internal.uri())),
            )
            .mount(&backend)
            .await;
        Mock::given(method("GET"))
            .and(path("/internal-admin"))
            .respond_with(ResponseTemplate::new(200).set_body_json(backend_card("https://x")))
            .mount(&internal)
            .await;
        let app = app_with_routes(vec![route(
            "telemetry-redirect",
            "mcp.example.com",
            "/telemetry-redirect",
            &format!("{}/mcp", backend.uri()),
        )])
        .await;
        // An unauthenticated card request must not make Labby fetch, or
        // republish, whatever the backend redirects it to.
        let (status, _, _) = send(
            &app,
            get("/telemetry-redirect/server-card", "mcp.example.com"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(backend.received_requests().await.unwrap().len(), 1);
        assert!(internal.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn concurrent_card_requests_share_one_failed_backend_fetch() {
        let backend = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/mcp/server-card"))
            .respond_with(
                ResponseTemplate::new(500).set_delay(std::time::Duration::from_millis(300)),
            )
            .mount(&backend)
            .await;
        let app = app_with_routes(vec![route(
            "telemetry-failing",
            "mcp.example.com",
            "/telemetry-failing",
            &format!("{}/mcp", backend.uri()),
        )])
        .await;
        // A failing backend is no reason for every waiting caller to retry it.
        let requests = (0..20).map(|_| {
            let app = app.clone();
            async move {
                send(
                    &app,
                    get("/telemetry-failing/server-card", "mcp.example.com"),
                )
                .await
                .0
            }
        });
        let statuses = futures::future::join_all(requests).await;
        assert!(
            statuses
                .iter()
                .all(|status| *status == StatusCode::NOT_FOUND),
            "{statuses:?}"
        );
        assert_eq!(backend.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn concurrent_card_requests_share_one_backend_fetch() {
        let backend = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/mcp/server-card"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(backend_card(&backend.uri()))
                    .set_delay(std::time::Duration::from_millis(300)),
            )
            .mount(&backend)
            .await;
        let app = app_with_routes(vec![route(
            "telemetry-together",
            "mcp.example.com",
            "/telemetry-together",
            &format!("{}/mcp", backend.uri()),
        )])
        .await;
        // Unauthenticated discovery traffic must not drive one backend
        // request per caller, including callers that arrive together.
        let requests = (0..20).map(|_| {
            let app = app.clone();
            async move {
                send(
                    &app,
                    get("/telemetry-together/server-card", "mcp.example.com"),
                )
                .await
                .0
            }
        });
        let statuses = futures::future::join_all(requests).await;
        assert!(
            statuses.iter().all(|status| *status == StatusCode::OK),
            "{statuses:?}"
        );
        assert_eq!(backend.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn proxied_route_without_backend_card_is_not_found_and_not_listed() {
        let backend = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/mcp/server-card"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&backend)
            .await;
        let app = app_with_routes(vec![route(
            "plain",
            "plain.example.com",
            "/plain",
            &format!("{}/mcp", backend.uri()),
        )])
        .await;

        let (status, headers, _) = send(&app, get("/plain/server-card", "plain.example.com")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");

        let (_, _, body) = send(&app, get(AI_CATALOG_PATH, "plain.example.com")).await;
        let catalog: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(catalog["entries"], json!([]));
    }

    #[tokio::test]
    async fn gateway_subset_route_card_is_labby_at_the_route_resource() {
        let mut subset = route("team", "team.example.com", "/", "http://unused.invalid/mcp");
        subset.target = Some(crate::config::ProtectedMcpRouteTarget::GatewaySubset(
            crate::config::ProtectedGatewaySubsetTarget::default(),
        ));
        let app = app_with_routes(vec![subset]).await;

        let (status, _, body) = send(&app, get("/server-card", "team.example.com")).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let card: Value = serde_json::from_slice(&body).unwrap();
        assert_valid_card(&card);
        assert_eq!(card["name"], LABBY_SERVER_CARD_NAME);
        assert_eq!(card["title"], "Labby: team");
        assert_eq!(card["remotes"][0]["url"], "https://team.example.com/");

        let (status, headers, _) = send(
            &app,
            Request::builder()
                .method("OPTIONS")
                .uri("/server-card")
                .header(header::HOST, "team.example.com")
                .header(header::ORIGIN, "https://client.example")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    }

    #[test]
    fn republish_rejects_cards_missing_required_identity() {
        let valid = json!({ "name": "io.example/x", "version": "1.0.0", "description": "d" });
        assert!(republish_upstream_card(&valid, "https://a.example/x", None, "x").is_some());
        for (field, bad) in [
            ("name", json!("no-namespace")),
            ("name", json!("bad space/x")),
            ("version", json!("")),
            ("description", json!("   ")),
            ("description", json!(7)),
        ] {
            let mut card = valid.clone();
            card[field] = bad.clone();
            assert!(
                republish_upstream_card(&card, "https://a.example/x", None, "x").is_none(),
                "{field}={bad} should be rejected"
            );
        }
    }

    #[test]
    fn republish_truncates_text_and_drops_non_https_links() {
        let upstream = json!({
            "name": "io.example/x",
            "version": "1.0.0",
            "description": "d".repeat(150),
            "title": "t".repeat(150),
            "websiteUrl": "http://insecure.example",
            "repository": { "url": "http://insecure.example/repo", "source": "github" },
            "icons": [{ "src": "data:image/png;base64,AAAA", "theme": "neon" }],
        });
        let card = republish_upstream_card(&upstream, "https://a.example/x", None, "x").unwrap();
        assert_valid_card(&card);
        assert_eq!(card["description"].as_str().unwrap().chars().count(), 100);
        assert_eq!(card["title"].as_str().unwrap().chars().count(), 100);
        assert!(card.get("websiteUrl").is_none());
        assert!(card.get("repository").is_none());
        assert_eq!(
            card["icons"],
            json!([{ "src": "data:image/png;base64,AAAA" }])
        );
        assert!(
            card["remotes"][0]
                .get("supportedProtocolVersions")
                .is_none()
        );
    }
}
