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

use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _};

use crate::dispatch::error::ToolError;
use crate::dispatch::gateway::manager::GatewayManager;

/// The name a Labby gives itself in its MCP `serverInfo` (`mcp/server.rs`).
const LABBY_SERVER_NAME: &str = "labby";

/// The WebSocket the relay opens to the peer.
pub(super) type PeerSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The peer's agent host address for an upstream's MCP address: same
/// origin, `/v1/agent-host` under any prefix before a trailing `/mcp`, `ws`
/// or `wss` by the upstream's scheme.
pub(super) fn agent_host_url(mcp_url: &str) -> Result<url::Url, ToolError> {
    let mut url = url::Url::parse(mcp_url).map_err(|error| ToolError::InvalidParam {
        message: format!("the linked Labby's address `{mcp_url}` is not a URL: {error}"),
        param: "upstream".to_string(),
    })?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => {
            return Err(ToolError::InvalidParam {
                message: format!("the linked Labby is reached over `{other}`, not HTTP"),
                param: "upstream".to_string(),
            });
        }
    };
    url.set_scheme(scheme)
        .map_err(|()| ToolError::InvalidParam {
            message: "the linked Labby's address cannot carry a WebSocket".to_string(),
            param: "upstream".to_string(),
        })?;
    // Labby serves its agent host beside its root `/mcp`: behind a reverse
    // proxy that is under the same path prefix.
    let prefix = url
        .path()
        .trim_end_matches('/')
        .strip_suffix("/mcp")
        .unwrap_or("")
        .to_owned();
    url.set_path(&format!("{prefix}/v1/agent-host"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// The upgrade request for upstream NAME's agent host, with the link's
/// bearer token, after checking that NAME is a linked Labby.
pub(super) async fn peer_request(
    manager: &GatewayManager,
    name: &str,
) -> Result<tungstenite::handshake::client::Request, ToolError> {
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
    let mcp_url = config
        .url
        .as_deref()
        .filter(|_| {
            !matches!(
                config.transport,
                Some(
                    labby_runtime::gateway_config::UpstreamTransport::Stdio
                        | labby_runtime::gateway_config::UpstreamTransport::UnixSocket
                )
            )
        })
        .ok_or_else(|| ToolError::InvalidParam {
            message: format!(
                "upstream `{name}` is not reached over HTTP, so its agent host cannot be relayed"
            ),
            param: "upstream".to_string(),
        })?;
    let Some(env_name) = config.bearer_token_env.as_deref() else {
        return Err(ToolError::InvalidParam {
            message: format!(
                "upstream `{name}` has no bearer token: the relay needs a link token with lab:admin on that Labby"
            ),
            param: "upstream".to_string(),
        });
    };
    let token = labby_gateway::upstream::auth::required_bearer_token(env_name)?;
    let mut request = agent_host_url(mcp_url)?
        .as_str()
        .into_client_request()
        .map_err(|error| ToolError::Sdk {
            sdk_kind: "agent_host_peer_request".to_string(),
            message: format!("the relay request to `{name}` could not be built: {error}"),
        })?;
    let mut value =
        axum::http::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            ToolError::Sdk {
                sdk_kind: "upstream_credential_invalid".to_string(),
                message: format!("upstream `{name}`'s bearer token is not a valid header value"),
            }
        })?;
    value.set_sensitive(true);
    request
        .headers_mut()
        .insert(axum::http::header::AUTHORIZATION, value);
    Ok(request)
}

/// Open the peer's agent host, refusing with what the peer said. What the
/// peer sends keeps tungstenite's default limits, not the route's: its own
/// socket sends snapshots larger than the route's limit to a direct client,
/// and the relay passes them on unchanged. The client's side keeps the
/// route's limit.
pub(super) async fn open_peer(
    name: &str,
    request: tungstenite::handshake::client::Request,
) -> Result<PeerSocket, ToolError> {
    let config = tungstenite::protocol::WebSocketConfig::default();
    let connecting = tokio_tungstenite::connect_async_with_config(request, Some(config), false);
    match tokio::time::timeout(std::time::Duration::from_secs(10), connecting).await {
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(tungstenite::Error::Http(response))) => Err(ToolError::Sdk {
            sdk_kind: "agent_host_peer_refused".to_string(),
            message: format!(
                "the linked Labby `{name}` refused its agent host (HTTP {}): check that it has the agent host and that the link token has lab:admin there",
                response.status().as_u16()
            ),
        }),
        Ok(Err(error)) => Err(ToolError::Sdk {
            sdk_kind: "agent_host_peer_unreachable".to_string(),
            message: format!("the linked Labby `{name}` did not open its agent host: {error}"),
        }),
        Err(_) => Err(ToolError::Sdk {
            sdk_kind: "agent_host_peer_unreachable".to_string(),
            message: format!("the linked Labby `{name}` did not answer within 10 seconds"),
        }),
    }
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
                tungstenite::Message::Close(_) => break,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_host_url_keeps_the_origin_and_swaps_the_scheme() {
        assert_eq!(
            agent_host_url("https://labby.example/mcp?x=1#y")
                .unwrap()
                .as_str(),
            "wss://labby.example/v1/agent-host"
        );
        assert_eq!(
            agent_host_url("http://10.0.0.5:8765/mcp").unwrap().as_str(),
            "ws://10.0.0.5:8765/v1/agent-host"
        );
        // Behind a reverse proxy the agent host sits beside `/mcp`, under the
        // same prefix, not at the proxy's own root.
        assert_eq!(
            agent_host_url("https://proxy.example/labby-a/mcp/")
                .unwrap()
                .as_str(),
            "wss://proxy.example/labby-a/v1/agent-host"
        );
        assert!(agent_host_url("file:///tmp/labby.sock").is_err());
        assert!(agent_host_url("not a url").is_err());
    }

    /// The peer's own socket sends snapshots over the route's limit (a chat
    /// carries its turns' attachments), so the relay must pass them as a
    /// direct client would receive them.
    #[tokio::test]
    async fn the_relay_reads_peer_messages_over_the_client_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let big = "x".repeat(super::super::MAX_MESSAGE_BYTES + 1024);
        let sent = big.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(tungstenite::Message::Text(sent.into()))
                .await
                .unwrap();
            drop(socket.next().await);
        });
        let request = format!("ws://{address}/v1/agent-host")
            .into_client_request()
            .unwrap();
        let mut peer = open_peer("peer", request).await.unwrap();
        let message = peer.next().await.expect("a message").expect("read in full");
        assert_eq!(message.into_text().unwrap().len(), big.len());
        drop(peer.close(None).await);
        server.await.unwrap();
    }
}
