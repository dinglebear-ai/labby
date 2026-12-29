//! `/agent-relay`: where the owner's other machines reach this Labby.
//!
//! A joined machine shows its own relay key here, not a sign-in, so these
//! routes sit outside `/v1`. The key borrows what its owner shares and opens
//! that owner's agent hosts; it is good for nothing else on this Labby. A thin
//! adapter over [`crate::dispatch::agent_host::relay`].

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::SecretValue;
use labby_agent_host::accounts::{Machine, MadeBy};
use labby_agent_host::host::Connection;
use labby_auth::state::AuthState;
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::access::identity_move::MoveRefusal;
use crate::api::client_ip::forwarded_client_ip;
use crate::api::error::ApiError;
use crate::api::extract::Json;
use crate::api::route_registry::{RouteAuth, RouteDescriptor, RouteGroup};
use crate::api::state::AppState;
use crate::dispatch::agent_host::SERVICE;
use crate::dispatch::agent_host::pulse::{self, PING_EVERY, Pulse, SILENT_FOR};
use crate::dispatch::agent_host::relay::hub::Hub;
use crate::dispatch::agent_host::relay::{
    CODEX_SIGN_IN_HEADER, JoinRequest, KEY_MISSING, KEY_REFUSED, MAX_MESSAGE_BYTES, Relay,
    TICKET_HEADER, installation_relay,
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
pub(super) async fn is_admin(state: &AppState, by: MadeBy) -> Result<bool, ToolError> {
    if let Some(auth) = &state.oauth_state {
        let proven = auth
            .store
            .current_verified_inbound_identity(&by.issuer, &by.subject);
        let proven = proven.await.map_err(|error| ToolError::Sdk {
            sdk_kind: error.kind().into(),
            message: "this Labby could not check whether the machine's owner is still an administrator; try again".into(),
        })?;
        // Labby forgets it some time after they signed out.
        let email = proven.map(|(email, _)| email).or(by.email);
        if let Some(email) = email
            && labby_auth::is_configured_admin_email(&auth.config.admin_emails, Some(&email))
        {
            return not_suspended(state, auth, &by.issuer, &by.subject, email).await;
        }
    }
    let authenticator = labby_auth::Authenticator::BrowserSession;
    let Ok(identity) = labby_auth::VerifiedIdentity::external(authenticator, by.issuer, by.subject)
    else {
        return Ok(false);
    };
    let manages = state.access_runtime.manages_platform(identity).await;
    manages.map_err(|error| crate::dispatch::access_errors::map_runtime_error(SERVICE, error))
}

/// Whether a listed administrator could still sign in. Where a sign-in would
/// turn a suspended person away, their machines lose the relay too.
async fn not_suspended(
    state: &AppState,
    auth: &AuthState,
    issuer: &str,
    subject: &str,
    email: String,
) -> Result<bool, ToolError> {
    if !auth.inbound_provider.kind().open_to_anyone() {
        return Ok(true);
    }
    let Ok(identity) = labby_auth::verified_browser_session_identity(issuer, subject, &auth.config)
    else {
        return Ok(false);
    };
    let refusal = state.access_runtime.sign_in_refusal(identity, email).await;
    match refusal {
        Ok(None) => Ok(true),
        Ok(Some(MoveRefusal::Busy | MoveRefusal::Undecided)) => Err(ToolError::Sdk {
            sdk_kind: "service_unavailable".into(),
            message: "this Labby could not check whether the machine's owner may still sign in; try again".into(),
        }),
        Ok(Some(_)) => Ok(false),
        Err(error) => Err(crate::dispatch::access_errors::map_runtime_error(
            SERVICE, error,
        )),
    }
}

fn still_admin(state: AppState) -> StillAdmin {
    Arc::new(move |by| {
        let state = state.clone();
        Box::pin(async move { is_admin(&state, by).await })
    })
}

/// What the routes answer with.
struct Here {
    which: Which,
    still_admin: StillAdmin,
    /// Whether a proxy in front of this Labby says who calls.
    behind_proxy: bool,
}

impl Here {
    /// Where a request came from, for the log.
    fn caller(
        &self,
        headers: &HeaderMap,
        peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    ) -> Option<IpAddr> {
        let peer = peer.map(|axum::Extension(ConnectInfo(address))| address);
        forwarded_client_ip(headers, self.behind_proxy, peer)
    }

    fn relay(&self) -> Result<Arc<Relay>, Refusal> {
        (self.which)().ok_or_else(|| {
            refuse(ToolError::Sdk {
                sdk_kind: "service_unavailable".into(),
                message: "this Labby's relay has not started yet".into(),
            })
        })
    }

    /// The machine `key` is for. One whose owner is no administrator any more
    /// is removed here.
    async fn check(&self, relay: &Relay, key: &SecretValue) -> Result<Option<Machine>, ToolError> {
        let Some(machine) = relay.hub.machine(key).await? else {
            return Ok(None);
        };
        if let Some(by) = &machine.made_by
            && !(self.still_admin)(by.clone()).await?
        {
            let reason = "its owner is not an administrator of this Labby any more";
            relay.hub.remove_joined(&machine, reason).await?;
            return Ok(None);
        }
        Ok(Some(machine))
    }
}

pub fn routes(state: AppState) -> RouteGroup {
    let mut descriptors = descriptors().into_iter();
    let mut next = || descriptors.next().expect("agent relay descriptor");
    let here = Here {
        which: Arc::new(installation_relay),
        behind_proxy: state.config.api.trust_forwarded_headers,
        still_admin: still_admin(state),
    };
    RouteGroup::empty()
        .route(next(), post(join))
        .route(next(), post(call))
        .route(next(), get(connect))
        .route(next(), get(tunnel))
        .route(next(), get(host))
        .map_router(|router| layered(router, here))
}

fn layered<S: Clone + Send + Sync + 'static>(router: Router<S>, here: Here) -> Router<S> {
    router
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::Extension(Arc::new(here)))
}

/// The same routes for `relay` alone, so that a test can run two Labbys.
#[cfg(test)]
pub(crate) fn test_router(relay: Arc<Relay>, still_admin: StillAdmin) -> Router {
    let here = Here {
        which: Arc::new(move || Some(Arc::clone(&relay))),
        still_admin,
        behind_proxy: false,
    };
    let router = Router::new()
        .route("/agent-relay/join", post(join))
        .route("/agent-relay/call", post(call))
        .route("/agent-relay/connect", get(connect))
        .route("/agent-relay/tunnel", get(tunnel))
        .route("/agent-relay/hosts/{name}", get(host));
    layered(router, here)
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

/// A machine that showed a good relay key.
struct Caller {
    here: Arc<Here>,
    relay: Arc<Relay>,
    machine: Machine,
    key: SecretValue,
    from: Option<IpAddr>,
}

impl Caller {
    /// The machine whose relay key the request shows.
    async fn new(
        here: Arc<Here>,
        headers: &HeaderMap,
        peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    ) -> Result<Self, Refusal> {
        let from = here.caller(headers, peer);
        let shown = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok());
        // Before anything else: who shows no key learns nothing of this Labby.
        let key = Hub::key_of(shown).ok_or_else(|| key_missing(from))?;
        let relay = here.relay()?;
        let machine = here.check(&relay, &key).await.map_err(refuse)?;
        let machine = machine.ok_or_else(|| key_refused(from))?;
        crate::dispatch::agent_host::withdraw_relay_use();
        Ok(Self {
            here,
            relay,
            machine,
            key,
            from,
        })
    }

    /// What ends all that opens for the machine from now on.
    async fn leash(&self) -> Result<CancellationToken, Refusal> {
        let leash = self.relay.hub.leash(&self.machine).await;
        leash.map_err(refuse)?.ok_or_else(|| key_refused(self.from))
    }

    /// Ends once the machine's owner lost the right to it, which nobody tells.
    async fn refused(&self) {
        loop {
            tokio::time::sleep(CHECK_EVERY).await;
            // A check that failed says nothing against the machine.
            if matches!(self.here.check(&self.relay, &self.key).await, Ok(None)) {
                return;
            }
        }
    }

    /// [`carry`] for as long as the key is good.
    async fn carry(self, socket: WebSocket, connection: Connection, leash: CancellationToken) {
        tokio::select! {
            () = carry(socket, connection, leash) => {}
            () = self.refused() => {}
        }
    }
}

/// No relay key came with the request. The machine is told apart from one
/// whose key is void: it showed one, so something on the way took it out.
fn key_missing(from: Option<IpAddr>) -> Refusal {
    tracing::warn!(
        service = SERVICE,
        event = "relay.refused",
        kind = KEY_MISSING,
        from = from.map(tracing::field::display),
        "a request came without a relay key"
    );
    unauthorized(
        KEY_MISSING,
        "no relay key came with this request. If a joined machine sent it, something in between, such as a proxy, takes the Authorization header out or puts its own in",
    )
}

fn key_refused(from: Option<IpAddr>) -> Refusal {
    tracing::warn!(
        service = SERVICE,
        event = "relay.refused",
        kind = KEY_REFUSED,
        from = from.map(tracing::field::display),
        "a machine showed a relay key that is not good here"
    );
    unauthorized(
        KEY_REFUSED,
        "this relay key is not good on this Labby; join the machine again with a new code from agent_host.relay.invite",
    )
}

fn unauthorized(kind: &str, message: &str) -> Refusal {
    let body = ApiError::new(ToolError::Sdk {
        sdk_kind: kind.into(),
        message: message.into(),
    })
    .body();
    Refusal(Box::new(
        (StatusCode::UNAUTHORIZED, Json(body)).into_response(),
    ))
}

async fn join(
    axum::Extension(here): axum::Extension<Arc<Here>>,
    peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(request): Json<JoinRequest>,
) -> Result<Response, Refusal> {
    let from = here.caller(&headers, peer);
    let answer = here.relay()?.accept(request, from).await.map_err(refuse)?;
    Ok(Json(answer).into_response())
}

#[derive(Deserialize)]
struct Call {
    action: String,
    #[serde(default)]
    params: Value,
}

async fn call(
    axum::Extension(here): axum::Extension<Arc<Here>>,
    peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, Refusal> {
    // Who asks comes first, so that nobody else learns what can be read here.
    let caller = Caller::new(here, &headers, peer).await?;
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
    axum::Extension(here): axum::Extension<Arc<Here>>,
    peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Result<Response, Refusal> {
    let caller = Caller::new(here, &headers, peer).await?;
    let upgrade = asked(upgrade)?;
    let leash = caller.leash().await?;
    let codex_sign_in = headers
        .get(CODEX_SIGN_IN_HEADER)
        .is_some_and(|value| value == "1");
    Ok(upgrade
        .max_message_size(MAX_BODY_BYTES)
        .on_upgrade(move |socket| async move {
            let (hub, machine) = (&caller.relay.hub, &caller.machine);
            let mut presence = hub.arrived(machine, leash, codex_sign_in);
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
    axum::Extension(here): axum::Extension<Arc<Here>>,
    peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Result<Response, Refusal> {
    let caller = Caller::new(here, &headers, peer).await?;
    let upgrade = asked(upgrade)?;
    let leash = caller.leash().await?;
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
    Ok(large(upgrade).on_upgrade(move |socket| caller.carry(socket, connection, leash)))
}

/// A machine opens this Labby's agent host, or another joined machine's.
async fn host(
    axum::Extension(here): axum::Extension<Arc<Here>>,
    peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Result<Response, Refusal> {
    let caller = Caller::new(here, &headers, peer).await?;
    let upgrade = asked(upgrade)?;
    let leash = caller.leash().await?;
    let opened = tokio::select! {
        biased;
        // Removed while the host opens, which can take a while.
        () = leash.cancelled() => return Err(key_refused(caller.from)),
        opened = caller.relay.open_for(&caller.machine, &name) => opened,
    };
    let connection = opened.map_err(refuse)?;
    Ok(large(upgrade).on_upgrade(move |socket| caller.carry(socket, connection, leash)))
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
        dropped,
    } = connection;
    let (mut sink, mut source) = socket.split();
    let pulse = Pulse::default();
    let writer = async {
        let mut pings = pulse::pings();
        loop {
            let message = tokio::select! {
                message = outbound.recv() => match message {
                    Some(text) => {
                        pulse.sends(&text);
                        Message::Text(text.into())
                    }
                    None => break,
                },
                _ = pings.tick() => Message::Ping(pulse.ping().into()),
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
        if let Some(why) = dropped.get() {
            let frame = CloseFrame {
                code: close_code::AGAIN,
                reason: why.as_str().into(),
            };
            drop(sink.send(Message::Close(Some(frame))).await);
        }
        drop(sink.close().await);
    };
    let reader = async {
        while let Some(Some(Ok(message))) = pulse.hear(source.next()).await {
            match message {
                Message::Text(text) => {
                    if inbound.send(text.as_str().to_owned()).await.is_err() {
                        break;
                    }
                }
                Message::Pong(carried) => pulse.pong(&carried),
                Message::Close(said) => {
                    // Before `inbound` closes, where whoever reads it looks.
                    if let Some(said) = said.filter(|said| !said.reason.is_empty()) {
                        drop(dropped.set(said.reason.to_string()));
                    }
                    break;
                }
                _ => {}
            }
        }
    };
    tokio::select! {
        // First, so that nothing passes once it ended.
        biased;
        () = leash.cancelled() => {}
        () = writer => {}
        () = reader => {}
    }
}

#[cfg(test)]
mod tests;
