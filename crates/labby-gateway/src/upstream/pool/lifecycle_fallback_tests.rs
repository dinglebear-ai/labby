//! Which requests each transport sends when a peer rejects a handshake method
//! with the JSON-RPC "method not found" code.

use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

use futures::{SinkExt as _, StreamExt as _};
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamLifecycle};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::connect::{connect_http_upstream, connect_websocket_upstream};
use super::connect_stdio::{
    connect_stdio_upstream, prefers_legacy_stdio_lifecycle, stdio_lifecycle_key,
};
use super::testsupport::test_upstream_config;

/// The requests a scripted peer answers with "method not found".
#[derive(Clone, Copy, Debug)]
enum Rejects {
    Discover,
    Initialize,
    Both,
    /// Accepts `server/discover`, then rejects `tools/list`.
    ToolsList,
}

impl Rejects {
    fn method(self, method: &str) -> bool {
        match self {
            Self::Discover => method == "server/discover",
            Self::Initialize => method == "initialize",
            Self::Both => matches!(method, "server/discover" | "initialize"),
            Self::ToolsList => method == "tools/list",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Wire {
    Json,
    Sse,
    /// JSON body; a rejection carries HTTP 404.
    JsonNotFound,
    WebSocket,
}

const WIRES: [Wire; 4] = [Wire::Json, Wire::Sse, Wire::JsonNotFound, Wire::WebSocket];

#[derive(Clone)]
struct Peer {
    rejects: Rejects,
    wire: Wire,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Peer {
    /// The JSON-RPC reply, or `None` for a notification.
    fn reply(&self, body: &Value) -> Option<Value> {
        let id = body.get("id")?;
        let method = body["method"].as_str().expect("JSON-RPC method");
        self.requests.lock().unwrap().push(method.to_owned());
        if self.rejects.method(method) {
            return Some(json!({
                "jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Not found"}
            }));
        }
        let result = match method {
            "server/discover" => json!({
                "resultType": "complete",
                "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}},
                "ttlMs": 0,
                "cacheScope": "private",
                "serverInfo": {"name": "scripted", "version": "1"}
            }),
            "initialize" => json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "scripted", "version": "1"}
            }),
            _ => json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}],
                "resultType": "complete", "ttlMs": 0, "cacheScope": "private"}),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }
}

impl Respond for Peer {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).expect("valid JSON-RPC request");
        let Some(reply) = self.reply(&body) else {
            return ResponseTemplate::new(202);
        };
        match self.wire {
            Wire::Sse => ResponseTemplate::new(200).set_body_raw(
                format!("event: message\ndata: {reply}\n\n"),
                "text/event-stream",
            ),
            Wire::JsonNotFound if reply.get("error").is_some() => {
                ResponseTemplate::new(404).set_body_json(reply)
            }
            _ => ResponseTemplate::new(200).set_body_json(reply),
        }
    }
}

/// Connects once and returns the tool count or error text, and the requests in
/// the order the peer received them.
async fn connect(
    rejects: Rejects,
    wire: Wire,
    lifecycle: Option<UpstreamLifecycle>,
) -> (Result<usize, String>, Vec<String>) {
    let peer = Peer {
        rejects,
        wire,
        requests: Arc::default(),
    };
    let mut config = test_upstream_config();
    config.name = "scripted".to_string();
    config.lifecycle = lifecycle;

    let result = if matches!(wire, Wire::WebSocket) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/mcp", listener.local_addr().unwrap());
        config.url = Some(url.clone());
        let served = peer.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let served = served.clone();
                tokio::spawn(async move {
                    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Text(text))) = socket.next().await {
                        let body = serde_json::from_str(text.as_str()).unwrap();
                        if let Some(reply) = served.reply(&body) {
                            let frame = Message::Text(reply.to_string().into());
                            if socket.send(frame).await.is_err() {
                                break;
                            }
                        }
                    }
                });
            }
        });
        let result = connect_websocket_upstream(&url, &config, (), None).await;
        server.abort();
        result
    } else {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(peer.clone())
            .mount(&server)
            .await;
        let url = format!("{}/mcp", server.uri());
        config.url = Some(url.clone());
        connect_http_upstream(&url, &config, None, None, None, ()).await
    };
    let result = result
        .map(|(_connection, tools)| tools.len())
        .map_err(|error| error.to_string());
    let requests = peer.requests.lock().unwrap().clone();
    (result, requests)
}

#[tokio::test]
async fn a_rejected_discovery_leads_to_one_initialize_on_every_network_transport() {
    for wire in WIRES {
        let (result, requests) = connect(Rejects::Discover, wire, None).await;
        assert_eq!(result, Ok(1), "{wire:?}");
        assert_eq!(
            requests,
            ["server/discover", "initialize", "tools/list"],
            "{wire:?}"
        );
    }
}

#[tokio::test]
async fn a_method_rejected_after_discovery_does_not_start_a_second_handshake() {
    for wire in WIRES {
        let (result, requests) = connect(Rejects::ToolsList, wire, None).await;
        assert_eq!(requests, ["server/discover", "tools/list"], "{wire:?}");
        assert_eq!(result, Ok(0), "{wire:?}");
    }
}

#[tokio::test]
async fn a_peer_that_rejects_both_handshakes_is_asked_once_each_and_named_as_the_cause() {
    for wire in WIRES {
        let (result, requests) = connect(Rejects::Both, wire, None).await;
        assert_eq!(requests, ["server/discover", "initialize"], "{wire:?}");
        let error = result.expect_err("no handshake succeeded");
        assert!(
            error.contains("knows neither MCP handshake method") && error.contains("Not found"),
            "{wire:?}: {error}"
        );
    }
}

#[tokio::test]
async fn a_pinned_initialize_lifecycle_never_sends_discovery() {
    for wire in WIRES {
        let pinned = Some(UpstreamLifecycle::Initialize);
        let (result, requests) = connect(Rejects::Discover, wire, pinned).await;
        assert_eq!(result, Ok(1), "{wire:?}");
        assert_eq!(requests, ["initialize", "tools/list"], "{wire:?}");

        let (result, requests) = connect(Rejects::Initialize, wire, pinned).await;
        assert!(result.is_err(), "{wire:?}");
        assert_eq!(requests, ["initialize"], "{wire:?}");
    }
}

/// Logs each request method to `$1` and rejects the methods named in the file
/// `$2`, so a test can change what the "same" server supports between spawns.
const STDIO_PEER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=`printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'`
  method=`printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p'`
  [ -n "$id" ] || continue
  echo "$method" >> "$1"
  if grep -qx "$method" "$2"; then
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"Not found"}}\n' "$id"
    continue
  fi
  case "$method" in
    server/discover)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private","serverInfo":{"name":"s","version":"1"}}}\n' "$id" ;;
    initialize)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"s","version":"1"}}}\n' "$id" ;;
    tools/list)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"resultType":"complete","ttlMs":0,"cacheScope":"private","tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
  esac
done
"#;

struct StdioPeer {
    dir: tempfile::TempDir,
    config: UpstreamConfig,
}

impl StdioPeer {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = |file: &str| dir.path().join(file).to_string_lossy().into_owned();
        let script = path("peer.sh");
        std::fs::write(&script, STDIO_PEER).expect("write fixture");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut config = test_upstream_config();
        config.name = name.to_string();
        config.command = Some(script);
        config.args = vec![path("requests"), path("rejects")];
        Self { dir, config }
    }

    async fn connect(&self, rejects: &str) -> (Result<usize, String>, Vec<String>) {
        std::fs::write(self.dir.path().join("rejects"), rejects).expect("write rejects");
        std::fs::write(self.dir.path().join("requests"), "").expect("clear requests");
        let command = self.config.command.as_deref().expect("command");
        let result = connect_stdio_upstream(
            command,
            &self.config.args,
            &self.config,
            None,
            None,
            (),
            None,
        )
        .await
        .map(|(_connection, tools)| tools.len())
        .map_err(|error| format!("{error:#}"));
        let requests = std::fs::read_to_string(self.dir.path().join("requests"))
            .expect("read requests")
            .lines()
            .map(str::to_owned)
            .collect();
        (result, requests)
    }

    fn remembered_as_legacy(&self) -> bool {
        prefers_legacy_stdio_lifecycle(&stdio_lifecycle_key(
            &self.config.name,
            self.config.command.as_deref().expect("command"),
            &self.config.args,
        ))
    }
}

#[tokio::test]
async fn stdio_method_rejected_after_discovery_does_not_start_a_second_handshake() {
    let peer = StdioPeer::new("stdio-no-tools");
    let (result, requests) = peer.connect("tools/list\n").await;
    assert_eq!(result, Ok(0));
    assert_eq!(requests, ["server/discover", "tools/list"]);
    assert!(!peer.remembered_as_legacy());
}

#[tokio::test]
async fn stdio_peer_that_rejects_both_handshakes_is_named_as_the_cause_and_not_remembered() {
    let peer = StdioPeer::new("stdio-neither");
    let (result, requests) = peer.connect("server/discover\ninitialize\n").await;
    assert_eq!(requests, ["server/discover", "initialize"]);
    let error = result.expect_err("no handshake succeeded");
    assert!(
        error.contains("knows neither MCP handshake method") && error.contains("Not found"),
        "{error}"
    );
    assert!(!peer.remembered_as_legacy());
}

/// A remembered `initialize` server is opened with `initialize` directly. When
/// it stops knowing that method, the next connect probes again.
#[tokio::test]
async fn stdio_peer_upgraded_past_initialize_is_probed_again() {
    let peer = StdioPeer::new("stdio-upgraded");
    let (result, requests) = peer.connect("server/discover\n").await;
    assert_eq!(result, Ok(1));
    assert_eq!(requests, ["server/discover", "initialize", "tools/list"]);
    assert!(peer.remembered_as_legacy());

    let (result, requests) = peer.connect("initialize\n").await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(requests, ["initialize"]);

    let (result, requests) = peer.connect("initialize\n").await;
    assert_eq!(result, Ok(1));
    assert_eq!(requests, ["server/discover", "tools/list"]);
}
