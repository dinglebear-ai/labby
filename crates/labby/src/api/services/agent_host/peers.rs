//! `/v1/agent-host/peers/{name}`: a linked Labby's agent host, relayed.
//!
//! Labbys link to each other as ordinary MCP upstreams. An AHP client of
//! this Labby (VML, Phoenix) reaches another machine's agent host here: this
//! Labby opens that Labby's `/v1/agent-host` WebSocket as the person asking
//! (`dispatch/agent_host/peers.rs`) and copies text frames both ways. Nothing
//! is read or changed on the way; the peer checks its own scopes, owners and
//! limits. A device (`dispatch/agent_host/devices.rs`) is relayed the same way,
//! over SSH.

use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{WebSocketStream, tungstenite};

pub(super) use labby_gateway::upstream::agent_host_peer::open_peer;

/// Copy text frames both ways until either side closes, or what the peer was
/// opened with has ENDED; a close on one side closes the other.
pub(super) async fn relay<S: AsyncRead + AsyncWrite + Unpin>(
    client: WebSocket,
    peer: WebSocketStream<S>,
    ended: impl Future<Output = ()>,
) {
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
                tungstenite::Message::Close(_) => break,
                _ => {}
            }
        }
        drop(client_sink.close().await);
    };
    tokio::select! {
        () = up => {}
        () = down => {}
        () = ended => {}
    }
}
