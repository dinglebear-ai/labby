//! `/v1/agent-host/peers/{name}`: a linked Labby's agent host, relayed.
//!
//! Labbys link to each other as ordinary MCP upstreams. An AHP client of
//! this Labby (VML, Phoenix) reaches another machine's agent host here: this
//! Labby opens that Labby's `/v1/agent-host` WebSocket as the person asking
//! (`dispatch/agent_host/peers.rs`) and copies text frames both ways. Nothing
//! is read or changed on the way; the peer checks its own scopes, owners and
//! limits. A device (`dispatch/agent_host/devices.rs`) is relayed the same way,
//! over SSH.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use futures::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{WebSocketStream, tungstenite};

pub(super) use labby_gateway::upstream::agent_host_peer::open_peer;

/// The most a side is waited for to take its close.
const CLOSE_LIMIT: Duration = Duration::from_secs(5);

/// Copy text frames both ways until either side closes, or what the peer was
/// opened with has ENDED; a close on one side closes the other. The close tells
/// the client whether to open it again. Returns which of them ended it.
pub(super) async fn relay<S: AsyncRead + AsyncWrite + Unpin>(
    client: WebSocket,
    peer: WebSocketStream<S>,
    ended: impl Future<Output = ()>,
) -> &'static str {
    let (mut client_sink, mut client_source) = client.split();
    let (mut peer_sink, mut peer_source) = peer.split();
    // Each says whether it was the peer that went.
    let up = async {
        while let Some(Ok(message)) = client_source.next().await {
            match message {
                Message::Text(text) => {
                    if peer_sink
                        .send(tungstenite::Message::Text(text.as_str().into()))
                        .await
                        .is_err()
                    {
                        return true;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        false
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
                        return false;
                    }
                }
                tungstenite::Message::Close(_) => break,
                _ => {}
            }
        }
        true
    };
    let peer_went = tokio::select! {
        went = up => Some(went),
        went = down => Some(went),
        () = ended => None,
    };
    let (ended_by, close) = match peer_went {
        Some(false) => ("client", None),
        Some(true) => (
            "peer",
            Some((
                close_code::RESTART,
                "the connection to the other machine ended: open it again",
            )),
        ),
        None => (
            "revoked",
            Some((
                close_code::POLICY,
                "the device was removed or the sign-in to that Labby ended",
            )),
        ),
    };
    let closing = async {
        if let Some((code, reason)) = close {
            let frame = CloseFrame {
                code,
                reason: reason.into(),
            };
            drop(client_sink.send(Message::Close(Some(frame))).await);
        }
        drop(peer_sink.close().await);
    };
    drop(tokio::time::timeout(CLOSE_LIMIT, closing).await);
    ended_by
}
