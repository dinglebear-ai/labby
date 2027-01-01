//! The written conflict scenarios of the Filesystems Working Group, over a real
//! Labby's MCP endpoint with two connections.
//!
//! Source: `conformance/resource-operations-conflicts.md` in
//! modelcontextprotocol/experimental-ext-filesystems at 386ba00. The draft has no
//! runnable suite yet, so each `ro_conflict_<n>` here follows the scenario
//! `RO-CONFLICT-<n>` step by step. Each runs against the Stash, and through a
//! second Labby that reaches the first as a connected server.

#![cfg(all(feature = "gateway", feature = "skills"))]
#![allow(clippy::panic)]
#![allow(dead_code, reason = "shared real-process harness has a broader API")]

#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_labby.rs"]
mod live_labby;

use std::time::Duration;

use labby_gateway::upstream::http_client::BodyCappedHttpClient;
use live_labby::{LiveLabbyBuilder, LiveLabbyGuard};
use rmcp::RoleClient;
use rmcp::model::{
    ClientRequest, CustomRequest, ErrorData, ProtocolVersion, ReadResourceRequestParams,
    ServerResult,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RunningService, ServiceError};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpClientWorker,
};
use serde_json::{Value, json};

const TOKEN: &str = "filesystem-conformance-disposable-token";
const EXTENSION: &str = "io.modelcontextprotocol/resource-operations";
const PRECONDITION_FAILED: i32 = -32010;
const INVALID_PARAMS: i32 = -32602;

struct Connection(RunningService<RoleClient, ()>);

impl Connection {
    async fn open(labby: &LiveLabbyGuard) -> Self {
        let endpoint = format!("{}/mcp", labby.connection().base_url);
        let mut config = StreamableHttpClientTransportConfig::with_uri(endpoint);
        config.auth_header = Some(TOKEN.to_owned());
        let http = BodyCappedHttpClient::new(reqwest::Client::new(), 1024 * 1024);
        let worker = StreamableHttpClientWorker::new(http, config);
        let lifecycle = ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        };
        let connected = tokio::time::timeout(
            Duration::from_secs(20),
            ().serve_with_lifecycle(worker, lifecycle),
        );
        let client = connected.await.expect("deadline").expect("MCP connection");
        let extensions = client.peer_info().unwrap().capabilities.extensions.clone();
        assert!(extensions.unwrap().contains_key(EXTENSION));
        Self(client)
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, ErrorData> {
        let request = ClientRequest::CustomRequest(CustomRequest::new(method, Some(params)));
        match self.0.send_request(request).await {
            Ok(ServerResult::CustomResult(result)) => Ok(result.0),
            Ok(other) => Ok(serde_json::to_value(other).unwrap()),
            Err(ServiceError::McpError(error)) => Err(error),
            Err(other) => panic!("{method}: {other:?}"),
        }
    }

    /// `resources/write` of a text, with these preconditions.
    async fn write(&self, uri: &str, text: &str, conditions: Value) -> Result<Value, ErrorData> {
        let mut params = json!({"uri": uri, "contents": {"text": text}});
        params
            .as_object_mut()
            .unwrap()
            .extend(conditions.as_object().unwrap().clone());
        self.request("resources/write", params).await
    }

    async fn create(&self, uri: &str, text: &str) -> Result<Value, ErrorData> {
        self.write(uri, text, json!({"ifNoneMatch": "*"})).await
    }

    /// The `revision` that `resources/stat` answers.
    async fn revision(&self, uri: &str) -> String {
        let stat = self.request("resources/stat", json!({"uri": uri})).await;
        revision_in(&stat.unwrap())
    }

    async fn close(self) {
        self.0.cancel().await.expect("client shutdown");
    }
}

fn revision_in(result: &Value) -> String {
    let revision = result["revision"].as_str().expect("a revision");
    assert!(!revision.is_empty());
    revision.to_owned()
}

/// The error is a failed precondition with this reason. Returns its `data`.
fn precondition_failed(answer: Result<Value, ErrorData>, reason: &str) -> Value {
    let error = answer.expect_err("the precondition does not hold");
    assert_eq!(error.code.0, PRECONDITION_FAILED, "{error:?}");
    let data = error.data.expect("data");
    assert_eq!(data["reason"], reason);
    data
}

async fn start(config: &str) -> LiveLabbyGuard {
    LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", TOKEN)
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .env("FILESYSTEM_LEAF_TOKEN", TOKEN)
        .env("LABBY_MCP_PROXY_AGGREGATE", "1")
        .config(format!(
            "[mcp.extensions.filesystems]\nenabled = true\n{config}"
        ))
        .start()
        .await
        .expect("isolated Labby starts")
}

/// Run one scenario on a URI of the Stash, and on the same kind of URI through a
/// Labby in between.
async fn on_each_surface(scenario: impl AsyncFn(&Connection, &Connection, &str)) {
    let leaf = start("").await;
    let url = serde_json::to_string(&format!("{}/mcp", leaf.connection().base_url)).unwrap();
    let edge = start(&format!(
        "[[upstream]]\nname = \"leaf\"\nurl = {url}\nbearer_token_env = \"FILESYSTEM_LEAF_TOKEN\"\nproxy_resources = true\n"
    ))
    .await;
    for (labby, uri) in [
        (&leaf, "stash://me/tree/conformance/direct.txt"),
        (
            &edge,
            "lab://upstream/leaf/stash://me/tree/conformance/proxied.txt",
        ),
    ] {
        let (a, b) = (Connection::open(labby).await, Connection::open(labby).await);
        scenario(&a, &b, uri).await;
        a.close().await;
        b.close().await;
    }
    for labby in [edge, leaf] {
        let cleanup = labby.finish().await;
        assert!(cleanup.is_clean(), "{cleanup:?}");
    }
}

/// RO-CONFLICT-1: create-if-absent.
#[tokio::test]
async fn ro_conflict_1_create_if_absent() {
    on_each_surface(async |a, b, uri| {
        // 1
        let made = a.create(uri, "a").await.unwrap();
        let first = revision_in(&made);
        assert_eq!(
            made["changes"],
            json!([{"uri": uri, "effect": "created", "revision": first}])
        );
        // 2
        let data = precondition_failed(b.create(uri, "b").await, "alreadyExists");
        assert_eq!(data["uri"], uri);
        assert_eq!(data["currentRevision"], first);
        // 3
        assert_eq!(a.revision(uri).await, first);
    })
    .await;
}

/// RO-CONFLICT-2: lost update.
#[tokio::test]
async fn ro_conflict_2_lost_update() {
    on_each_surface(async |a, b, uri| {
        // 1 to 3
        a.create(uri, "0").await.unwrap();
        let first = a.revision(uri).await;
        assert_eq!(b.revision(uri).await, first);
        // 4
        let updated = a.write(uri, "0A", json!({"ifMatch": first})).await.unwrap();
        let second = revision_in(&updated);
        assert_ne!(second, first);
        assert_eq!(
            updated["changes"],
            json!([{"uri": uri, "effect": "updated", "previousRevision": first, "revision": second}])
        );
        // 5
        let late = b.write(uri, "0B", json!({"ifMatch": first})).await;
        let data = precondition_failed(late, "revisionMismatch");
        assert_eq!(data["currentRevision"], second);
        // 6
        assert_eq!(b.revision(uri).await, second);
        // 7, and the optional read after it
        let merged = b.write(uri, "0AB", json!({"ifMatch": second})).await.unwrap();
        assert_eq!(merged["changes"][0]["previousRevision"], second);
        let read = a.0.read_resource(ReadResourceRequestParams::new(uri)).await;
        let read = serde_json::to_value(read.unwrap()).unwrap();
        assert_eq!(read["contents"][0]["text"], "0AB");
        // 8
        let delete = json!({"uri": uri, "ifMatch": first});
        precondition_failed(b.request("resources/delete", delete).await, "revisionMismatch");
        // 9
        assert_eq!(a.revision(uri).await, revision_in(&merged));
    })
    .await;
}

/// RO-CONFLICT-3: exactly one precondition.
#[tokio::test]
async fn ro_conflict_3_exactly_one_precondition() {
    on_each_surface(async |a, _, uri| {
        // 1
        let first = revision_in(&a.create(uri, "a").await.unwrap());
        // 2 and 3
        for conditions in [json!({}), json!({"ifMatch": first, "ifNoneMatch": "*"})] {
            let error = a.write(uri, "b", conditions).await.unwrap_err();
            assert_eq!(error.code.0, INVALID_PARAMS, "{error:?}");
        }
        // 4
        assert_eq!(a.revision(uri).await, first);
    })
    .await;
}
