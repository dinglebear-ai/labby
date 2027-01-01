//! What an app that listens over MCP hears about Stash files.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::StreamExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

type Chunks = axum::body::BodyDataStream;

struct Labby {
    router: axum::Router,
    token: String,
    _directory: tempfile::TempDir,
}

async fn labby() -> Labby {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let access = Arc::new(
        crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
    );
    let identity = labby_auth::VerifiedIdentity::local_credential(
        labby_auth::Authenticator::StaticBearer,
        "static-bearer:primary",
    )
    .unwrap();
    access
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(identity, "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    let stash = Arc::new(
        crate::file_stash::FileStashRuntime::initialize(directory.path().join("stash")).await,
    );
    // Its end is news of its own, which would come between those of a test.
    stash.wait_for_recovery().await;
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            directory.path().join("config.toml"),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    );
    let state = crate::api::AppState::new()
        .with_gateway_manager(manager)
        .with_access_runtime(access)
        .with_file_stash_runtime(stash);
    let token = ulid::Ulid::new().to_string();
    let router = crate::cli::serve::build_http_router(
        state,
        Some(token.clone()),
        None,
        &crate::config::McpPreferences::default(),
        &[],
        crate::mcp::peers::PeerNotifier::default(),
        true,
        false,
    )
    .unwrap();
    Labby {
        router,
        token,
        _directory: directory,
    }
}

impl Labby {
    async fn stash(&self, action: &str, params: Value) -> Value {
        let response = self
            .router
            .clone()
            .oneshot(
                Request::post("/v1/stash")
                    .header("host", "localhost")
                    .header("authorization", format!("Bearer {}", self.token))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"action": action, "params": params}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        serde_json::from_slice(&body).unwrap()
    }

    async fn save(&self, name: &str, text: &str) -> String {
        let saved = self
            .stash(
                "stash.save_text",
                json!({"filename": name, "content": text}),
            )
            .await;
        saved["file_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{saved}"))
            .to_owned()
    }

    async fn listen(&self, wanted: Value) -> Chunks {
        let call = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": {"name": "fixture", "version": "1"},
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
                "notifications": wanted,
            }
        });
        let response = self
            .router
            .clone()
            .oneshot(
                Request::post("/mcp")
                    .header("host", "localhost")
                    .header("authorization", format!("Bearer {}", self.token))
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "subscriptions/listen")
                    .body(Body::from(call.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.into_body().into_data_stream()
    }
}

/// Everything the stream says until it has been quiet for `quiet`.
async fn heard(stream: &mut Chunks, quiet: Duration) -> String {
    let mut observed = Vec::new();
    while let Ok(Some(chunk)) = tokio::time::timeout(quiet, stream.next()).await {
        observed.extend_from_slice(&chunk.unwrap());
    }
    String::from_utf8_lossy(&observed).into_owned()
}

const SOON: Duration = Duration::from_millis(400);
/// Longer than changes to the list are gathered for.
const GATHERED: Duration = Duration::from_millis(1_600);
const UPDATED: &str = "notifications/resources/updated";
const LISTED: &str = "notifications/resources/list_changed";

fn uri(id: &str) -> String {
    format!("stash://me/files/{id}")
}

#[tokio::test]
async fn a_saved_over_file_reaches_who_listens_for_it() {
    let labby = labby().await;
    let id = labby.save("plan.md", "one").await;
    let other = labby.save("other.md", "one").await;
    let mut stream = labby
        .listen(json!({"resourceSubscriptions": [uri(&id)]}))
        .await;
    let opened = heard(&mut stream, SOON).await;
    let acknowledged = opened.lines().next().unwrap();
    assert!(
        acknowledged.contains("subscriptions/acknowledged") && acknowledged.contains(&uri(&id)),
        "{opened}"
    );
    // A client that was away may have missed a change, so it reads again.
    assert_eq!(opened.matches(UPDATED).count(), 1, "{opened}");

    assert_eq!(labby.save("plan.md", "two").await, id);
    let told = heard(&mut stream, GATHERED).await;
    assert_eq!(told.matches(UPDATED).count(), 1, "{told}");
    assert!(
        told.contains(&uri(&id)) && told.contains("io.modelcontextprotocol/subscriptionId"),
        "{told}"
    );
    assert!(!told.contains(LISTED), "nobody asked for it: {told}");

    labby.save("other.md", "two").await;
    labby.stash("stash.delete", json!({"file_id": other})).await;
    assert_eq!(heard(&mut stream, GATHERED).await, "");

    labby.stash("stash.delete", json!({"file_id": id})).await;
    let told = heard(&mut stream, SOON).await;
    assert!(told.contains(UPDATED) && told.contains(&uri(&id)), "{told}");
}

#[tokio::test]
async fn a_new_file_changes_the_list_once_for_all_that_came_with_it() {
    let labby = labby().await;
    let mut stream = labby.listen(json!({"resourcesListChanged": true})).await;
    let opened = heard(&mut stream, SOON).await;
    // An app reads the list itself when it begins to listen.
    assert!(!opened.contains(LISTED), "{opened}");
    for name in ["a.md", "b.md", "c.md"] {
        labby.save(name, "one").await;
    }
    let told = heard(&mut stream, GATHERED).await;
    assert_eq!(told.matches(LISTED).count(), 1, "{told}");
    // The same files with other content are the same list.
    labby.save("a.md", "two").await;
    assert_eq!(heard(&mut stream, GATHERED).await, "");
}

#[tokio::test]
async fn a_file_that_is_off_for_agents_is_silent_and_looks_like_none() {
    let labby = labby().await;
    let id = labby.save("private.md", "one").await;
    let access = |allowed: bool| {
        labby.stash(
            "stash.set_agent_access",
            json!({"file_id": id, "allowed": allowed}),
        )
    };
    access(false).await;
    let nothing = uri(&ulid::Ulid::new().to_string());
    let mut stream = labby
        .listen(json!({
            "resourceSubscriptions": [uri(&id), nothing, "stash://me/files/nonsense"],
            "resourcesListChanged": true,
        }))
        .await;
    let opened = heard(&mut stream, SOON).await;
    // Both are taken alike, so neither says whether it exists.
    for asked in [&uri(&id), &nothing] {
        assert_eq!(opened.matches(asked.as_str()).count(), 2, "{opened}");
    }
    assert!(!opened.contains("nonsense"), "{opened}");

    labby.save("private.md", "two").await;
    labby
        .stash("stash.move", json!({"file_id": id, "folder": "work"}))
        .await;
    assert_eq!(heard(&mut stream, GATHERED).await, "");

    access(true).await;
    let told = heard(&mut stream, GATHERED).await;
    assert!(told.contains(UPDATED) && told.contains(LISTED), "{told}");
    access(false).await;
    let told = heard(&mut stream, GATHERED).await;
    assert!(told.contains(UPDATED) && told.contains(LISTED), "{told}");
}

#[tokio::test]
async fn a_subscription_takes_a_bounded_number_of_files() {
    let labby = labby().await;
    let files: Vec<String> = (0..300)
        .map(|_| uri(&ulid::Ulid::new().to_string()))
        .collect();
    let mut stream = labby.listen(json!({"resourceSubscriptions": files})).await;
    let opened = heard(&mut stream, SOON).await;
    let acknowledged = opened.lines().next().unwrap();
    assert_eq!(acknowledged.matches("stash://me/files/").count(), 256);
    assert_eq!(opened.matches(UPDATED).count(), 256);
}

/// With the filesystems extension a file can be listened to by its path, before
/// it is there too, and a folder for what is in it and below it.
#[tokio::test]
async fn paths_and_folders_are_listened_to_with_the_filesystems_extension() {
    use labby_runtime::mcp_extensions::{ExtensionSwitch, McpExtensionsPreferences, install};
    let labby = labby().await;
    let switch = |on: bool| {
        drop(install(&McpExtensionsPreferences {
            filesystems: ExtensionSwitch { enabled: Some(on) },
            ..Default::default()
        }));
    };
    let [file, folder, other] = [
        "stash://me/tree/work%20now/plan.md",
        "stash://me/tree/work%20now",
        "stash://me/tree/work",
    ];
    // A file is found by its name in any case, so it is followed that way too.
    let loud = "stash://me/tree/work%20now/PLAN.md";
    let wanted = json!({"resourceSubscriptions": [file, loud, folder, other, "stash://me/shared", "stash://me"]});
    switch(false);
    let opened = heard(&mut labby.listen(wanted.clone()).await, SOON).await;
    let acknowledged = opened.lines().next().unwrap();
    assert!(!acknowledged.contains("stash://me"), "{opened}");

    switch(true);
    let mut stream = labby.listen(wanted).await;
    let opened = heard(&mut stream, SOON).await;
    let acknowledged = opened.lines().next().unwrap();
    assert_eq!(acknowledged.matches("stash://me").count(), 5, "{opened}");
    let told = async |stream: &mut Chunks| -> Vec<&str> {
        let told = heard(stream, SOON).await;
        assert!(!told.contains("shared"), "{told}");
        assert_eq!(told.contains(file), told.contains(loud), "{told}");
        [file, folder, other]
            .into_iter()
            .filter(|uri| told.contains(&format!("\"{uri}\"")))
            .collect()
    };
    let id = labby.save("plan.md", "one").await;
    assert_eq!(told(&mut stream).await, [""; 0]);
    let to = |folder: &str| labby.stash("stash.move", json!({"file_id": id, "folder": folder}));
    to("work now").await;
    assert_eq!(told(&mut stream).await, [file, folder]);
    to("work now/deep").await;
    assert_eq!(told(&mut stream).await, [file, folder]);
    to("work").await;
    assert_eq!(told(&mut stream).await, [folder, other]);
    labby.stash("stash.delete", json!({"file_id": id})).await;
    assert_eq!(told(&mut stream).await, [other]);
}
