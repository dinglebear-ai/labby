//! `/v1/agent-host/peers/{name}`: a linked Labby's agent host, relayed.
//!
//! Labbys link to each other as ordinary MCP upstreams. An AHP client of
//! this Labby (VML, Phoenix) reaches another machine's agent host here
//! without holding a sign-in for it: this Labby opens that Labby's
//! `/v1/agent-host` WebSocket with the link's own credential and copies
//! text frames both ways. Nothing is read or changed on the way; the peer
//! checks its own scopes, owners and limits.
//!
//! Only an upstream that is a Labby (it named itself `labby` when the
//! gateway connected), reached over HTTP with a bearer token, is relayed:
//! the peer's agent host needs `lab:admin` on that token, and an OAuth link's
//! token is never handed out here.

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite;

use crate::dispatch::error::ToolError;
use crate::dispatch::gateway::manager::GatewayManager;

/// The name a Labby gives itself in its MCP `serverInfo` (`mcp/server.rs`).
const LABBY_SERVER_NAME: &str = "labby";

pub(super) use labby_gateway::upstream::agent_host_peer::{PeerSocket, open_peer};

/// The upgrade request for upstream NAME's agent host, after checking that
/// NAME is a linked Labby. The gateway builds it from the upstream's config:
/// the link's bearer token plus its configured custom headers.
pub(super) async fn peer_request(
    manager: &GatewayManager,
    name: &str,
) -> Result<labby_gateway::upstream::agent_host_peer::PeerRequest, ToolError> {
    let unknown = || ToolError::UnknownInstance {
        message: format!("no upstream named `{name}` on this Labby"),
        valid: Vec::new(),
    };
    let config = manager.upstream_config(name).await.ok_or_else(unknown)?;
    let status = manager.status(Some(name)).await?;
    let server = status.first().and_then(|view| view.server_name.as_deref());
    if server != Some(LABBY_SERVER_NAME) {
        return Err(ToolError::InvalidParam {
            message: match server {
                Some(other) => format!("upstream `{name}` is {other}, not a Labby"),
                None => format!(
                    "upstream `{name}` has not said what it is yet: connect it, then try again"
                ),
            },
            param: "upstream".to_string(),
        });
    }
    labby_gateway::upstream::agent_host_peer::peer_request(&config)
}

/// Copy text frames both ways until either side closes; a close on one
/// side closes the other.
pub(super) async fn relay(client: WebSocket, peer: PeerSocket) {
    let (mut client_sink, mut client_source) = client.split();
    let (mut peer_sink, mut peer_source) = peer.split();
    let up = async {
        while let Some(Ok(message)) = client_source.next().await {
            match message {
                Message::Text(text) => {
                    if peer_sink
                        .send(tungstenite::Message::Text(text.as_str().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        drop(peer_sink.close().await);
    };
    let down = async {
        while let Some(Ok(message)) = peer_source.next().await {
            match message {
                tungstenite::Message::Text(text) => {
                    if client_sink
                        .send(Message::Text(text.as_str().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                tungstenite::Message::Close(frame) => {
                    // It can say why the other Labby dropped the client.
                    let frame = frame.map(|frame| CloseFrame {
                        code: frame.code.into(),
                        reason: frame.reason.as_str().into(),
                    });
                    drop(client_sink.send(Message::Close(frame)).await);
                    break;
                }
                _ => {}
            }
        }
        drop(client_sink.close().await);
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}
