//! `/v1/agent-host/peers/{name}`: a linked Labby's agent host, relayed.
//!
//! Labbys link to each other as ordinary MCP upstreams. An AHP client of
//! this Labby (VML, Phoenix) reaches another machine's agent host here: this
//! Labby opens that Labby's `/v1/agent-host` WebSocket as the person asking
//! (`dispatch/agent_host/peers.rs`) and copies text frames both ways. Nothing
//! is read or changed on the way; the peer checks its own scopes, owners and
//! limits.

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite;

use crate::dispatch::agent_host::peers::SignIn;

pub(super) use labby_gateway::upstream::agent_host_peer::{PeerSocket, open_peer};

/// Copy text frames both ways until either side closes, or the SIGN_IN the
/// peer was opened with ends; a close on one side closes the other.
pub(super) async fn relay(client: WebSocket, peer: PeerSocket, sign_in: Option<SignIn>) {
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
    let signed_out = async {
        match &sign_in {
            Some(sign_in) => sign_in.ended().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = up => {}
        () = down => {}
        () = signed_out => {}
    }
}
