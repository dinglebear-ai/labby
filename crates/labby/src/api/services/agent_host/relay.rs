//! `/agent-relay`: where the owner's other machines reach this Labby.
//!
//! A joined machine shows its own relay key here, not a sign-in, so these
//! routes sit outside `/v1`. The key borrows what its owner shares and opens
//! that owner's agent hosts; it is good for nothing else on this Labby. A thin
//! adapter over [`crate::dispatch::agent_host::relay`].

use std::sync::Arc;
use std::time::Instant;

use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::SecretValue;
use labby_agent_host::accounts::{Machine, MadeBy};
use labby_agent_host::host::Connection;
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::api::error::ApiError;
use crate::api::route_registry::{RouteAuth, RouteDescriptor, RouteGroup};
use crate::api::state::AppState;
use crate::dispatch::agent_host::SERVICE;
use crate::dispatch::agent_host::relay::hub::Hub;
use crate::dispatch::agent_host::relay::{
    JoinRequest, KEY_REFUSED, MAX_MESSAGE_BYTES, PING_EVERY, Relay, SILENT_FOR, TICKET_HEADER,
    installation_relay,
};
use crate::dispatch::error::ToolError;

/// More than a machine's list of loans and limits takes up.
const MAX_BODY_BYTES: usize = 1 << 20;

/// The relay the routes answer for: the installation's, or a test's own.
type Which = Arc<dyn Fn() -> Option<Arc<Relay>> + Send + Sync>;

/// Whether whoever made a machine's join code is still an administrator here.
type StillAdmin = Arc<
    dyn Fn(MadeBy) -> futures::future::BoxFuture<'static, Result<bool, ToolError>> + Send + Sync,
>;

/// How often what stays open is checked again. A machine that behaves calls
/// more often than it is worth waiting for one that does not.
const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// As for a sign-in: a listed administrator's address, or `platform.manage`.
fn still_admin(state: AppState) -> StillAdmin {
    Arc::new(move |by| {
        let state = state.clone();
        Box::pin(async move {
            if let Some(auth) = &state.oauth_state {
                let proven = auth
                    .store
                    .current_verified_inbound_identity(&by.issuer, &by.subject);
                let proven = proven.await.map_err(|error| ToolError::Sdk {
                    sdk_kind: error.kind().into(),
                    message: "this Labby could not check whether the machine's owner is still an administrator; try again".into(),
                })?;
                let email = proven.as_ref().map(|(email, _)| email.as_str());
                if labby_auth::is_configured_admin_email(&auth.config.admin_emails, email) {
                    return Ok(true);
                }
            }
            let authenticator = labby_auth::Authenticator::BrowserSession;
            let Ok(identity) =
                labby_auth::VerifiedIdentity::external(authenticator, by.issuer, by.subject)
            else {
                return Ok(false);
            };
            let manages = state.access_runtime.manages_platform(identity).await;
            manages
                .map_err(|error| crate::dispatch::access_errors::map_runtime_error(SERVICE, error))
        })
    })
}

pub fn routes(state: AppState) -> RouteGroup {
    let mut descriptors = descriptors().into_iter();
    let mut next = || descriptors.next().expect("agent relay descriptor");
    let which: Which = Arc::new(installation_relay);
    RouteGroup::empty()
        .route(next(), post(join))
        .route(next(), post(call))
        .route(next(), get(connect))
        .route(next(), get(tunnel))
        .route(next(), get(host))
        .map_router(|router| layered(router, which, still_admin(state)))
}

fn layered<S: Clone + Send + Sync + 'static>(
    router: Router<S>,
    which: Which,
    still_admin: StillAdmin,
) -> Router<S> {
    router
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::Extension(which))
        .layer(axum::Extension(still_admin))
}

/// The same routes for `relay` alone, so that a test can run two Labbys.
#[cfg(test)]
pub(crate) fn test_router(relay: Arc<Relay>, still_admin: StillAdmin) -> Router {
    let which: Which = Arc::new(move || Some(Arc::clone(&relay)));
    let router = Router::new()
        .route("/agent-relay/join", post(join))
        .route("/agent-relay/call", post(call))
        .route("/agent-relay/connect", get(connect))
        .route("/agent-relay/tunnel", get(tunnel))
        .route("/agent-relay/hosts/{name}", get(host));
    layered(router, which, still_admin)
}

pub(crate) fn descriptors() -> Vec<RouteDescriptor> {
    let route = |method, path: &str, operation, auth| {
        RouteDescriptor::new(method, path, operation, "agent_host", auth)
            .private_no_store()
            .when("mounted only when API authentication is configured on a standalone host")
    };
    vec![
        route("POST", "/join", "agent_relay_join", RouteAuth::Public)
            .side_effects("takes a machine in for a one-time join code and gives it a relay key"),
        route("POST", "/call", "agent_relay_call", RouteAuth::BearerOnly)
            .side_effects("lends a shared account to the joined machine whose relay key is shown"),
        route(
            "GET",
            "/connect",
            "agent_relay_connect",
            RouteAuth::BearerOnly,
        )
        .side_effects("WebSocket a joined machine keeps open to hear of changes"),
        route(
            "GET",
            "/tunnel",
            "agent_relay_tunnel",
            RouteAuth::BearerOnly,
        )
        .side_effects("WebSocket on which a joined machine's agent host is opened"),
        route(
            "GET",
            "/hosts/{name}",
            "agent_relay_host",
            RouteAuth::BearerOnly,
        )
        .side_effects("AHP WebSocket to another of the owner's agent hosts"),
    ]
}

/// A refusal, boxed because it is much larger than what goes well.
struct Refusal(Box<Response>);

impl axum::response::IntoResponse for Refusal {
    fn into_response(self) -> Response {
        *self.0
    }
}

fn refuse(error: ToolError) -> Refusal {
    Refusal(Box::new(ApiError::new(error).into_response()))
}

fn relay(which: &Which) -> Result<Arc<Relay>, Refusal> {
    which().ok_or_else(|| {
        refuse(ToolError::Sdk {
            sdk_kind: "service_unavailable".into(),
            message: "this Labby's relay has not started yet".into(),
        })
    })
}

/// A machine that showed a good relay key.
struct Caller {
    relay: Arc<Relay>,
    machine: Machine,
    key: Option<SecretValue>,
    still_admin: StillAdmin,
}

impl Caller {
    /// The machine whose relay key the request shows.
    async fn new(
        which: &Which,
        still_admin: StillAdmin,
        headers: &HeaderMap,
    ) -> Result<Self, Refusal> {
        let shown = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok());
        let key = Hub::key_of(shown);
        // Before anything else: who shows no key learns nothing of this Labby.
        if key.is_none() {
            return Err(key_refused(false));
        }
        let relay = relay(which)?;
        let machine = check(&relay, key.as_ref(), &still_admin).await;
        let machine = machine
            .map_err(refuse)?
            .ok_or_else(|| key_refused(key.is_some()))?;
        Ok(Self {
            relay,
            machine,
            key,
            still_admin,
        })
    }

    /// Ends once the key is not good any more. Something that opened while the
    /// machine was being removed ends with this too.
    async fn refused(&self) {
        loop {
            tokio::time::sleep(CHECK_EVERY).await;
            // A check that failed says nothing against the machine.
            let found = check(&self.relay, self.key.as_ref(), &self.still_admin).await;
            if matches!(found, Ok(None)) {
                return;
            }
        }
    }

    /// [`carry`] for as long as the key is good.
    async fn carry(self, socket: WebSocket, connection: Connection) {
        let leash = self.relay.hub.leash(&self.machine);
        tokio::select! {
            () = carry(socket, connection, leash) => {}
            () = self.refused() => {}
        }
    }
}

/// The machine `key` is for. One whose owner is no administrator any more is
/// removed here.
async fn check(
    relay: &Relay,
    key: Option<&SecretValue>,
    still_admin: &StillAdmin,
) -> Result<Option<Machine>, ToolError> {
    let Some(machine) = relay.hub.machine(key).await? else {
        return Ok(None);
    };
    if let Some(by) = &machine.made_by
        && !still_admin(by.clone()).await?
    {
        let reason = "its owner is not an administrator of this Labby any more";
        let gone = relay
            .hub
            .remove(&machine.owner, &machine.name, reason)
            .await;
        // Refused all the same if it was removed meanwhile.
        if let Err(error) = gone {
            tracing::debug!(
                service = SERVICE,
                kind = error.kind(),
                "the machine was gone already"
            );
        }
        return Ok(None);
    }
    Ok(Some(machine))
}

fn key_refused(has_key: bool) -> Refusal {
    tracing::warn!(
        service = SERVICE,
        event = "relay.refused",
        has_key,
        "a machine showed a relay key that is not good here"
    );
    let body = ApiError::new(ToolError::Sdk {
            sdk_kind: KEY_REFUSED.into(),
            message: "this relay key is not good on this Labby; join the machine again with a new code from agent_host.relay.invite".into(),
        })
        .body();
    Refusal(Box::new(
        (StatusCode::UNAUTHORIZED, Json(body)).into_response(),
    ))
}

async fn join(
    axum::Extension(which): axum::Extension<Which>,
    Json(request): Json<JoinRequest>,
) -> Result<Response, Refusal> {
    let answer = relay(&which)?.accept(request).await.map_err(refuse)?;
    Ok(Json(answer).into_response())
}

#[derive(Deserialize)]
struct Call {
    action: String,
    #[serde(default)]
    params: Value,
}

async fn call(
    axum::Extension(which): axum::Extension<Which>,
    axum::Extension(still_admin): axum::Extension<StillAdmin>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, Refusal> {
    // Who asks comes first, so that nobody else learns what can be read here.
    let caller = Caller::new(&which, still_admin, &headers).await?;
    let call: Call = serde_json::from_slice(&body).map_err(|error| {
        refuse(ToolError::InvalidParam {
            message: format!("the relay call could not be read: {error}"),
            param: "body".into(),
        })
    })?;
    let answer = caller
        .relay
        .hub
        .answer(&caller.machine, &call.action, call.params);
    Ok(Json(answer.await.map_err(refuse)?).into_response())
}

/// Read after the key, so that nobody else hears what is wrong with it.
type Upgrade = Result<WebSocketUpgrade, WebSocketUpgradeRejection>;

fn asked(upgrade: Upgrade) -> Result<WebSocketUpgrade, Refusal> {
    upgrade.map_err(|rejection| Refusal(Box::new(rejection.into_response())))
}

/// The connection a machine keeps open.
async fn connect(
    axum::Extension(which): axum::Extension<Which>,
    axum::Extension(still_admin): axum::Extension<StillAdmin>,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Result<Response, Refusal> {
    let caller = Caller::new(&which, still_admin, &headers).await?;
    Ok(asked(upgrade)?
        .max_message_size(MAX_BODY_BYTES)
        .on_upgrade(move |socket| async move {
            let (hub, machine) = (&caller.relay.hub, &caller.machine);
            let mut presence = hub.arrived(machine);
            let reason = tokio::select! {
                reason = stay(socket, hub, machine, &mut presence) => reason,
                () = caller.refused() => "its key is not good any more",
            };
            hub.left(machine, &presence, reason);
        }))
}

async fn stay(
    mut socket: WebSocket,
    hub: &Hub,
    machine: &Machine,
    presence: &mut crate::dispatch::agent_host::relay::hub::Presence,
) -> &'static str {
    let leash = presence.leash.clone();
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut heard_at = Instant::now();
    let reason = loop {
        tokio::select! {
            () = leash.cancelled() => break "it was removed, or this Labby stops",
            told = presence.told.recv() => {
                // Another connection of this machine took over, or it fell behind.
                let Some(told) = told else { break "it connected again, or stopped reading" };
                let text = serde_json::to_string(&told).unwrap_or_default();
                if socket.send(Message::Text(text.into())).await.is_err() {
                    return "the connection broke";
                }
            }
            message = socket.recv() => {
                heard_at = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(said) = serde_json::from_str(text.as_str()) {
                            hub.heard(machine, said);
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => return "it closed the connection",
                    Some(Ok(_)) => {}
                    Some(Err(_)) => return "the connection broke",
                }
            }
            _ = ping.tick() => {
                if heard_at.elapsed() > SILENT_FOR {
                    return "it said nothing for a minute";
                }
                if socket.send(Message::Ping(Default::default())).await.is_err() {
                    return "the connection broke";
                }
            }
        }
    };
    socket.send(Message::Close(None)).await.ok();
    reason
}

/// A machine dials back for somebody who opens its agent host.
async fn tunnel(
    axum::Extension(which): axum::Extension<Which>,
    axum::Extension(still_admin): axum::Extension<StillAdmin>,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Result<Response, Refusal> {
    let caller = Caller::new(&which, still_admin, &headers).await?;
    let upgrade = asked(upgrade)?;
    let ticket = headers
        .get(TICKET_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let connection = caller.relay.hub.dialled_back(&caller.machine, ticket);
    let connection = connection.ok_or_else(|| {
        refuse(ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: "nobody waits for this machine's agent host any more".into(),
        })
    })?;
    Ok(large(upgrade).on_upgrade(move |socket| caller.carry(socket, connection)))
}

/// A machine opens this Labby's agent host, or another joined machine's.
async fn host(
    axum::Extension(which): axum::Extension<Which>,
    axum::Extension(still_admin): axum::Extension<StillAdmin>,
    Path(name): Path<String>,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Result<Response, Refusal> {
    let caller = Caller::new(&which, still_admin, &headers).await?;
    let upgrade = asked(upgrade)?;
    let opened = caller.relay.open_for(&caller.machine, &name).await;
    let connection = opened.map_err(refuse)?;
    Ok(large(upgrade).on_upgrade(move |socket| caller.carry(socket, connection)))
}

fn large(upgrade: WebSocketUpgrade) -> WebSocketUpgrade {
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
}

/// Carry an agent host's messages over `socket` until either side ends, falls
/// silent, or `leash` ends because the machine was removed.
pub(super) async fn carry(socket: WebSocket, connection: Connection, leash: CancellationToken) {
    let Connection {
        inbound,
        mut outbound,
    } = connection;
    let (mut sink, mut source) = socket.split();
    let writer = async move {
        let mut ping = tokio::time::interval(PING_EVERY);
        loop {
            let message = tokio::select! {
                message = outbound.recv() => match message {
                    Some(text) => Message::Text(text.into()),
                    None => break,
                },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
        drop(sink.close().await);
    };
    let reader = async move {
        while let Ok(Some(Ok(message))) = tokio::time::timeout(SILENT_FOR, source.next()).await {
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
        () = leash.cancelled() => {}
    }
}

#[cfg(test)]
mod tests;
