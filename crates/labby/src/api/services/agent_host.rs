//! `/v1/agent-host`: the Agent Host Protocol WebSocket.
//!
//! A thin adapter: it checks the caller, upgrades the socket and pumps text
//! frames between it and a [`labby_agent_host::host::Connection`]. Protocol
//! state, ownership and every limit live in `labby-agent-host`. The route
//! sits under `/v1`, so the auth layer has already run; an agent session is
//! a shell on this machine, so it also needs `lab:admin`, and a browser may
//! only open it from Labby's own origin.

use std::sync::OnceLock;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::{Extension, http::HeaderMap, response::Response, routing::get};
use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::OwnerId;
use labby_agent_host::host::{Connection, Connector};

use crate::api::error::ApiError;
use crate::api::oauth::AuthContext;
use crate::api::route_registry::{RouteAuth, RouteDescriptor, RouteGroup};
use crate::api::state::AppState;
use crate::dispatch::error::ToolError;

const MAX_MESSAGE_BYTES: usize = 4 << 20;

static CONNECTOR: OnceLock<Connector> = OnceLock::new();

/// Serve AHP connections through `connector`. Only the first call takes
/// effect; it returns whether this one did.
pub fn install(connector: Connector) -> bool {
    CONNECTOR.set(connector).is_ok()
}

pub fn routes(_state: AppState) -> RouteGroup {
    RouteGroup::empty().route(
        descriptors()
            .into_iter()
            .next()
            .expect("agent host descriptor"),
        get(upgrade),
    )
}

pub(crate) fn descriptors() -> Vec<RouteDescriptor> {
    vec![
        RouteDescriptor::new("GET", "/", "agent_host_socket", "agent_host", RouteAuth::V1)
            .private_no_store()
            .when("mounted only when API authentication is configured on a standalone host")
            .side_effects("AHP WebSocket upgrade; starts and steers coding agents"),
    ]
}

/// Whether a browser `Origin`, when sent, names the host the request came to.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(axum::http::header::ORIGIN) else {
        return true;
    };
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin_host = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.split_once("://").map(|(_, rest)| rest));
    matches!((origin_host, host), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b))
}

async fn upgrade(
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let Some(Extension(auth)) =
        auth.filter(|Extension(auth)| auth.scopes.iter().any(|s| s == "lab:admin"))
    else {
        return Err(ApiError::new(ToolError::Forbidden {
            message: "the agent host requires `lab:admin` scope".to_string(),
            required_scopes: vec!["lab:admin".to_string()],
        }));
    };
    if !same_origin(&headers) {
        return Err(ApiError::new(ToolError::Forbidden {
            message: "the agent host accepts browser connections only from this host's origin"
                .to_string(),
            required_scopes: Vec::new(),
        }));
    }
    let Some(connector) = CONNECTOR.get() else {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "service_unavailable".to_string(),
            message: "the agent host is not running".to_string(),
        }));
    };
    let connection = connector(OwnerId::new(auth.sub));
    Ok(upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| pump(socket, connection)))
}

/// Copy text frames both ways until either side closes.
async fn pump(socket: WebSocket, connection: Connection) {
    let Connection {
        inbound,
        mut outbound,
    } = connection;
    let (mut sink, mut source) = socket.split();
    let writer = async move {
        while let Some(message) = outbound.recv().await {
            if sink.send(Message::Text(message.into())).await.is_err() {
                break;
            }
        }
        drop(sink.close().await);
    };
    let reader = async move {
        while let Some(Ok(message)) = source.next().await {
            match message {
                Message::Text(text) => {
                    if inbound.send(text.as_str().to_owned()).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        () = writer => {}
        () = reader => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    #[test]
    fn origin_must_match_host_when_sent() {
        assert!(same_origin(&headers(&[("host", "labby.local:8765")])));
        assert!(same_origin(&headers(&[
            ("host", "labby.local:8765"),
            ("origin", "https://labby.local:8765"),
        ])));
        assert!(!same_origin(&headers(&[
            ("host", "labby.local:8765"),
            ("origin", "https://evil.example"),
        ])));
        assert!(!same_origin(&headers(&[("origin", "https://labby.local")])));
    }
}
