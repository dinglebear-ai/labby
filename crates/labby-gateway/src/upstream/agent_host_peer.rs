//! Opening a linked Labby's agent host for the agent-host relay.
//!
//! Labbys link to each other as ordinary HTTP MCP upstreams. The product's
//! `/v1/agent-host/peers/{name}` route relays an AHP client to the linked
//! Labby's `/v1/agent-host` WebSocket; this module builds and dials that
//! connection from the upstream's own config: its address, its custom headers
//! (`headers` and `headers_env`), and either one person's own sign-in to that
//! Labby or the link's bearer token. The product decides which.

use std::time::Duration;

use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamTransport};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _};

use super::auth::required_bearer_token;
use super::pool::configured_custom_headers;

/// How long the peer has to accept the WebSocket upgrade.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// The largest message of another agent host that is relayed: one chat can
/// come with all its attachments.
const MAX_PEER_MESSAGE: usize = 64 << 20;

/// What the relay reads from another agent host. A host sends each message as
/// one frame, so a frame can be as large as a message.
#[must_use]
pub fn peer_limits() -> tungstenite::protocol::WebSocketConfig {
    tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_PEER_MESSAGE))
        .max_frame_size(Some(MAX_PEER_MESSAGE))
}

/// The WebSocket the relay opens to the peer.
pub type PeerSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The upgrade request for a peer's agent host.
pub type PeerRequest = tungstenite::handshake::client::Request;

fn invalid(message: String) -> ToolError {
    ToolError::InvalidParam {
        message,
        param: "upstream".to_string(),
    }
}

/// The peer's agent host address for an upstream's MCP address, `ws` or
/// `wss` by the upstream's scheme. A path ending in `/mcp` keeps what comes
/// before it, a reverse-proxy prefix (`/labby-a/mcp` → `/labby-a/v1/agent-host`).
/// A path under `/mcp/` is a protected route (`/mcp/team-skills`), and the
/// peer's agent host is at its origin root, as it is for a URL with no path. Any
/// other path does not say where a proxy prefix ends, and is refused: the
/// origin root can be another Labby, which must not get this link's token.
/// Such a link sets `agent_host_url`.
pub fn agent_host_url(mcp_url: &str) -> Result<url::Url, ToolError> {
    let mut url = url::Url::parse(mcp_url).map_err(|error| {
        invalid(format!(
            "the linked Labby's address `{mcp_url}` is not a URL: {error}"
        ))
    })?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => {
            return Err(invalid(format!(
                "the linked Labby is reached over `{other}`, not HTTP"
            )));
        }
    };
    url.set_scheme(scheme)
        .map_err(|()| invalid("the linked Labby's address cannot carry a WebSocket".to_string()))?;
    let path = url.path().trim_end_matches('/');
    let prefix = if let Some(prefix) = path.strip_suffix("/mcp") {
        prefix
    } else if path.starts_with("/mcp/") || path.is_empty() {
        ""
    } else {
        return Err(invalid(format!(
            "the path `{path}` does not say where the linked Labby's agent host is: set this upstream's agent_host_url to its address, PREFIX/v1/agent-host"
        )));
    };
    url.set_path(&format!("{prefix}/v1/agent-host"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// The upgrade request for upstream CONFIG's agent host, with the link's
/// bearer token and the upstream's configured custom headers. The caller
/// checks first that the upstream is a Labby.
pub fn peer_request_with_link_token(config: &UpstreamConfig) -> Result<PeerRequest, ToolError> {
    let token = link_token(config, required_bearer_token)?;
    peer_request(config, &token, configured_custom_headers)
}

/// The same request with TOKEN, one person's own sign-in to that Labby.
pub fn peer_request_with_sign_in(
    config: &UpstreamConfig,
    token: &str,
) -> Result<PeerRequest, ToolError> {
    peer_request(config, token, configured_custom_headers)
}

fn link_token(
    config: &UpstreamConfig,
    bearer: impl Fn(&str) -> Result<String, ToolError>,
) -> Result<String, ToolError> {
    let name = &config.name;
    let env_name = config.bearer_token_env.as_deref().ok_or_else(|| {
        invalid(format!(
            "upstream `{name}` has no bearer token: the relay needs a link token with lab:admin on that Labby"
        ))
    })?;
    bearer(env_name)
}

fn peer_request(
    config: &UpstreamConfig,
    token: &str,
    custom_headers: impl Fn(
        &UpstreamConfig,
    ) -> anyhow::Result<
        std::collections::HashMap<reqwest::header::HeaderName, reqwest::header::HeaderValue>,
    >,
) -> Result<PeerRequest, ToolError> {
    let name = &config.name;
    let mcp_url = config
        .url
        .as_deref()
        .filter(|_| {
            !matches!(
                config.transport,
                Some(UpstreamTransport::Stdio | UpstreamTransport::UnixSocket)
            )
        })
        .ok_or_else(|| {
            invalid(format!(
                "upstream `{name}` is not reached over HTTP, so its agent host cannot be relayed"
            ))
        })?;
    let headers = custom_headers(config).map_err(|error| invalid(error.to_string()))?;
    // Checked again here, and dialled as parsed: this request carries a
    // bearer token.
    let address = match config
        .configured_agent_host()
        .map_err(|error| invalid(error.to_string()))?
    {
        Some(configured) => configured,
        None => agent_host_url(mcp_url)?,
    };
    let mut request = address
        .as_str()
        .into_client_request()
        .map_err(|error| ToolError::Sdk {
            sdk_kind: "agent_host_peer_request".to_string(),
            message: format!("the relay request to `{name}` could not be built: {error}"),
        })?;
    for (header, value) in headers {
        request.headers_mut().insert(header, value);
    }
    let mut value =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            ToolError::Sdk {
                sdk_kind: "upstream_credential_invalid".to_string(),
                message: format!("upstream `{name}`'s bearer token is not a valid header value"),
            }
        })?;
    value.set_sensitive(true);
    request
        .headers_mut()
        .insert(reqwest::header::AUTHORIZATION, value);
    Ok(request)
}

/// Open the peer's agent host, refusing with what the peer said.
///
/// The peer side has [`peer_limits`], not the relay route's client limit: the
/// peer's own socket sends snapshots larger than that (a chat carries its
/// turns' attachments), and a direct client of the peer receives them.
pub async fn open_peer(name: &str, request: PeerRequest) -> Result<PeerSocket, ToolError> {
    let connecting =
        tokio_tungstenite::connect_async_with_config(request, Some(peer_limits()), false);
    match tokio::time::timeout(OPEN_TIMEOUT, connecting).await {
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(tungstenite::Error::Http(response))) if response.status().as_u16() == 401 => {
            Err(ToolError::Sdk {
                sdk_kind: "agent_host_peer_refused".to_string(),
                message: format!(
                    "the linked Labby `{name}` does not accept this sign-in any more (HTTP 401): sign in to it again with `agent_host.peers.sign_in`, or replace the token of a link that has one"
                ),
            })
        }
        Ok(Err(tungstenite::Error::Http(response))) => Err(ToolError::Sdk {
            sdk_kind: "agent_host_peer_refused".to_string(),
            message: format!(
                "the linked Labby `{name}` refused its agent host (HTTP {}): check that it has the agent host and that the sign-in or link token has lab:admin there",
                response.status().as_u16()
            ),
        }),
        Ok(Err(error)) => Err(ToolError::Sdk {
            sdk_kind: "agent_host_peer_unreachable".to_string(),
            message: format!("the linked Labby `{name}` did not open its agent host: {error}"),
        }),
        Err(_) => Err(ToolError::Sdk {
            sdk_kind: "agent_host_peer_unreachable".to_string(),
            message: format!(
                "the linked Labby `{name}` did not answer within {} seconds",
                OPEN_TIMEOUT.as_secs()
            ),
        }),
    }
}

#[cfg(test)]
mod limit_tests;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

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
        // A protected route is not a prefix: the peer mounts its agent host
        // at the root, whatever route the link was made through.
        assert_eq!(
            agent_host_url("https://labby.example/mcp/team-skills")
                .unwrap()
                .as_str(),
            "wss://labby.example/v1/agent-host"
        );
        assert_eq!(
            agent_host_url("https://labby.example").unwrap().as_str(),
            "wss://labby.example/v1/agent-host"
        );
        // The proxy's own root may be another Labby.
        for unclear in [
            "https://proxy.example/labby-b/mcp/team-skills",
            "https://proxy.example/labby-b/svc",
            "https://proxy.example/labby-b",
        ] {
            let error = agent_host_url(unclear).unwrap_err();
            assert!(error.to_string().contains("agent_host_url"), "{error}");
        }
        assert!(agent_host_url("file:///tmp/labby.sock").is_err());
        assert!(agent_host_url("not a url").is_err());
    }

    fn linked(headers: &[(&str, &str)], headers_env: &[(&str, &str)]) -> UpstreamConfig {
        let pairs = |list: &[(&str, &str)]| {
            list.iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        let mut config: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name": "den",
            "url": "https://den.example/mcp",
            "bearer_token_env": "DEN_LINK_TOKEN",
        }))
        .unwrap();
        config.headers = pairs(headers);
        config.headers_env = pairs(headers_env);
        config
    }

    #[test]
    fn peer_request_carries_the_upstreams_custom_headers_and_bearer() {
        let config = linked(&[("X-Route", "den")], &[("X-Proxy-Key", "DEN_PROXY_KEY")]);
        let request = peer_request(&config, "made-up-link-token", |config| {
            super::super::pool::configured_custom_headers_with_env(config, |name| {
                (name == "DEN_PROXY_KEY").then(|| "made-up-proxy-key".to_string())
            })
        })
        .unwrap();
        assert_eq!(request.uri().to_string(), "wss://den.example/v1/agent-host");
        let headers = request.headers();
        assert_eq!(headers["x-route"], "den");
        assert_eq!(headers["x-proxy-key"], "made-up-proxy-key");
        assert_eq!(headers["authorization"], "Bearer made-up-link-token");
        assert!(headers["authorization"].is_sensitive());
    }

    #[test]
    fn peer_request_uses_the_configured_address_behind_a_proxy_prefix() {
        let mut config = linked(&[], &[]);
        config.url = Some("https://proxy.example/labby-b/mcp/team-skills".to_string());
        let address = |config: &UpstreamConfig| {
            peer_request(config, "made-up-link-token", |_| Ok(HashMap::new()))
                .unwrap()
                .uri()
                .to_string()
        };
        for configured in [
            "wss://proxy.example/labby-b/v1/agent-host",
            "WSS://Proxy.example:443/labby-b/v1/agent-host",
        ] {
            config.agent_host_url = Some(configured.to_string());
            assert_eq!(
                address(&config),
                "wss://proxy.example/labby-b/v1/agent-host"
            );
        }
    }

    #[test]
    fn peer_request_never_sends_the_token_to_another_host_or_prefix() {
        let mut config = linked(&[], &[]);
        config.url = Some("https://proxy.example/labby-b/mcp/team-skills".to_string());
        for configured in [
            "wss://other.example/labby-b/v1/agent-host",
            "wss://proxy.example/labby-c/v1/agent-host",
        ] {
            config.agent_host_url = Some(configured.to_string());
            let error =
                peer_request(&config, "made-up-link-token", |_| Ok(HashMap::new())).unwrap_err();
            assert!(error.to_string().contains("agent_host_url"), "{error}");
        }
    }

    #[test]
    fn peer_request_refuses_a_missing_header_env_value_instead_of_dropping_it() {
        let config = linked(&[], &[("X-Proxy-Key", "DEN_PROXY_KEY")]);
        let error = peer_request(&config, "made-up-link-token", |config| {
            super::super::pool::configured_custom_headers_with_env(config, |_| None)
        })
        .unwrap_err();
        assert!(
            error.to_string().to_lowercase().contains("x-proxy-key"),
            "{error}"
        );
    }

    #[test]
    fn peer_request_refuses_a_stdio_upstream_and_a_link_without_a_token() {
        let mut stdio = linked(&[], &[]);
        stdio.transport = Some(UpstreamTransport::Stdio);
        assert!(peer_request(&stdio, "", |_| Ok(HashMap::new())).is_err());
        let mut tokenless = linked(&[], &[]);
        tokenless.bearer_token_env = None;
        let error = link_token(&tokenless, |_| Ok(String::new())).unwrap_err();
        assert!(error.to_string().contains("no bearer token"), "{error}");
    }

    /// The peer's own socket sends snapshots over the relay route's 4 MiB
    /// client limit, so the relay must read them as a direct client would.
    #[tokio::test]
    async fn open_peer_reads_messages_over_the_route_limit() {
        use futures::{SinkExt as _, StreamExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let big = "x".repeat(4 * 1024 * 1024 + 1024);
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
