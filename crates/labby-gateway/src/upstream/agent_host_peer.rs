//! Opening a linked Labby's agent host for the agent-host relay.
//!
//! Labbys link to each other as ordinary HTTP MCP upstreams. The product's
//! `/v1/agent-host/peers/{name}` route relays an AHP client to the linked
//! Labby's `/v1/agent-host` WebSocket; this module builds and dials that
//! connection from the upstream's own config, so the relay uses the same
//! bearer credential and custom headers (`headers` and `headers_env`) as the
//! gateway's MCP connection to that upstream.

use std::time::Duration;

use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamTransport};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _};

use super::auth::required_bearer_token;
use super::pool::configured_custom_headers;

/// How long the peer has to accept the WebSocket upgrade.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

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

/// The peer's agent host address for an upstream's MCP address: same
/// origin, `/v1/agent-host`, `ws` or `wss` by the upstream's scheme.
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
    url.set_path("/v1/agent-host");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// The upgrade request for upstream CONFIG's agent host, with the link's
/// bearer token and the upstream's configured custom headers. The caller
/// checks first that the upstream is a Labby.
pub fn peer_request(config: &UpstreamConfig) -> Result<PeerRequest, ToolError> {
    peer_request_with(config, required_bearer_token, configured_custom_headers)
}

fn peer_request_with(
    config: &UpstreamConfig,
    bearer: impl Fn(&str) -> Result<String, ToolError>,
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
    let Some(env_name) = config.bearer_token_env.as_deref() else {
        return Err(invalid(format!(
            "upstream `{name}` has no bearer token: the relay needs a link token with lab:admin on that Labby"
        )));
    };
    let token = bearer(env_name)?;
    let headers = custom_headers(config).map_err(|error| invalid(error.to_string()))?;
    let mut request = agent_host_url(mcp_url)?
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
pub async fn open_peer(
    name: &str,
    request: PeerRequest,
    max_bytes: usize,
) -> Result<PeerSocket, ToolError> {
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(max_bytes))
        .max_frame_size(Some(max_bytes));
    let connecting = tokio_tungstenite::connect_async_with_config(request, Some(config), false);
    match tokio::time::timeout(OPEN_TIMEOUT, connecting).await {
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
            message: format!(
                "the linked Labby `{name}` did not answer within {} seconds",
                OPEN_TIMEOUT.as_secs()
            ),
        }),
    }
}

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
        let request = peer_request_with(
            &config,
            |_| Ok("made-up-link-token".to_string()),
            |config| {
                super::super::pool::configured_custom_headers_with_env(config, |name| {
                    (name == "DEN_PROXY_KEY").then(|| "made-up-proxy-key".to_string())
                })
            },
        )
        .unwrap();
        assert_eq!(request.uri().to_string(), "wss://den.example/v1/agent-host");
        let headers = request.headers();
        assert_eq!(headers["x-route"], "den");
        assert_eq!(headers["x-proxy-key"], "made-up-proxy-key");
        assert_eq!(headers["authorization"], "Bearer made-up-link-token");
        assert!(headers["authorization"].is_sensitive());
    }

    #[test]
    fn peer_request_refuses_a_missing_header_env_value_instead_of_dropping_it() {
        let config = linked(&[], &[("X-Proxy-Key", "DEN_PROXY_KEY")]);
        let error = peer_request_with(
            &config,
            |_| Ok("made-up-link-token".to_string()),
            |config| super::super::pool::configured_custom_headers_with_env(config, |_| None),
        )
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
        assert!(peer_request_with(&stdio, |_| Ok(String::new()), |_| Ok(HashMap::new())).is_err());
        let mut tokenless = linked(&[], &[]);
        tokenless.bearer_token_env = None;
        let error = peer_request_with(&tokenless, |_| Ok(String::new()), |_| Ok(HashMap::new()))
            .unwrap_err();
        assert!(error.to_string().contains("no bearer token"), "{error}");
    }
}
