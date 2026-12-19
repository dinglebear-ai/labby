//! `/v1/agent-host`: the Agent Host Protocol WebSocket.
//!
//! A thin adapter: it checks the caller, upgrades the socket and pumps text
//! frames between it and a [`labby_agent_host::host::Connection`]. Protocol
//! state, ownership and every limit live in `labby-agent-host`. The route
//! sits under `/v1`, so the auth layer has already run; an agent session is
//! a shell on this machine, so it also needs `lab:admin`, and a browser may
//! only open it from Labby's own origin.
//!
//! `POST /v1/agent-host` takes the account actions of
//! [`crate::dispatch::agent_host`] (add, list, remove and check Claude and
//! Codex accounts, and pick defaults), bound to the caller as owner.

use std::sync::OnceLock;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use axum::{
    Extension, Json,
    http::HeaderMap,
    response::Response,
    routing::{get, post},
};
use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::OwnerId;
use labby_agent_host::host::{Connection, Connector};

use crate::api::ActionRequest;
use crate::api::error::ApiError;
use crate::api::oauth::AuthContext;
use crate::api::route_registry::{RouteAuth, RouteDescriptor, RouteGroup};
use crate::api::services::helpers::{dispatch_meta_from_headers, handle_action_with_meta};
use crate::api::state::AppState;
use crate::dispatch::agent_host::{self as accounts, AgentHostDispatchContext};
use crate::dispatch::error::ToolError;

const MAX_MESSAGE_BYTES: usize = 4 << 20;

static CONNECTOR: OnceLock<Connector> = OnceLock::new();

/// Serve AHP connections through `connector`. Only the first call takes
/// effect; it returns whether this one did.
pub fn install(connector: Connector) -> bool {
    CONNECTOR.set(connector).is_ok()
}

pub fn routes(_state: AppState) -> RouteGroup {
    let mut descriptors = descriptors().into_iter();
    RouteGroup::empty()
        .route(
            descriptors.next().expect("agent host socket descriptor"),
            get(upgrade),
        )
        .route(
            descriptors.next().expect("agent host call descriptor"),
            post(handle_action),
        )
}

pub(crate) fn descriptors() -> Vec<RouteDescriptor> {
    vec![
        RouteDescriptor::new("GET", "/", "agent_host_socket", "agent_host", RouteAuth::V1)
            .private_no_store()
            .when("mounted only when API authentication is configured on a standalone host")
            .side_effects("AHP WebSocket upgrade; starts and steers coding agents"),
        RouteDescriptor::new("POST", "/", "agent_host_call", "agent_host", RouteAuth::V1)
            .private_no_store()
            .when("mounted only when API authentication is configured on a standalone host")
            .side_effects("adds, removes or checks the caller's Claude and Codex accounts"),
    ]
}

fn require_admin(auth: Option<Extension<AuthContext>>) -> Result<AuthContext, ApiError> {
    auth.map(|Extension(auth)| auth)
        .filter(|auth| auth.scopes.iter().any(|scope| scope == "lab:admin"))
        .ok_or_else(|| {
            ApiError::new(ToolError::Forbidden {
                message: "the agent host requires `lab:admin` scope".to_string(),
                required_scopes: vec!["lab:admin".to_string()],
            })
        })
}

async fn handle_action(
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Json(request): Json<ActionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = require_admin(auth)?;
    let meta = dispatch_meta_from_headers(
        &headers,
        Some(&auth),
        peer.map(|Extension(ConnectInfo(address))| address),
    );
    let owner = OwnerId::new(auth.sub.clone());
    handle_action_with_meta(
        accounts::SERVICE,
        "api",
        meta,
        request,
        accounts::ACTIONS,
        |action, params| async move {
            let context = AgentHostDispatchContext {
                owner,
                accounts: accounts::installation_accounts().await?,
            };
            accounts::dispatch(&context, &action, params).await
        },
    )
    .await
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
    let auth = require_admin(auth)?;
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
