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
//! Codex accounts, pick defaults, group them in pools, share them with the
//! caller's other machines, and open webhooks) and the caller's own sign-in to a
//! linked Labby, bound to the caller as owner. Its `agent_host.usage.report` and
//! `agent_host.activity.*` show a caller their own token use and sessions without
//! `lab:admin`, and everyone's with it.

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, State};
use axum::{
    Extension,
    http::{
        Extensions, HeaderMap,
        header::{AUTHORIZATION, COOKIE},
    },
    response::{IntoResponse as _, Response},
    routing::{get, post},
};
use futures::stream::SplitSink;
use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::OwnerId;
use labby_agent_host::accounts::MadeBy;
use labby_agent_host::host::Connection;

use labby_auth::auth_context::VerifiedOAuthGrant;
use labby_auth::middleware::{ProjectSessionRevalidationError, ProjectSessionRevalidator as _};
use labby_auth::types::ProjectSessionBinding;
use labby_auth::{AuthLayer, Authenticator, VerifiedIdentity};
use labby_primitives::product_credential::BoundAccessGrant;

use crate::access::identity_move::MoveRefusal;
use crate::access::{AccessRuntime, PeriodicRevalidator};
use crate::api::ActionRequest;
use crate::api::error::ApiError;
use crate::api::extract::Json;
use crate::api::oauth::AuthContext;
use crate::api::route_registry::{RouteAuth, RouteDescriptor, RouteGroup};
use crate::api::router::platform_admin_elevation::elevate_request;
use crate::api::services::helpers::{dispatch_meta_from_headers, handle_action_with_meta};
use crate::api::state::AppState;
use crate::dispatch::agent_events::{EventAuthorityDecision, EventAuthorizer, recheck_authority};
use crate::dispatch::agent_host::activity;
use crate::dispatch::agent_host::peers::Links;
use crate::dispatch::agent_host::pulse::{self, Pulse};
use crate::dispatch::agent_host::usage::{self, UsageCaller};
use crate::dispatch::agent_host::{self as accounts, AgentHostDispatchContext};
use crate::dispatch::codemode_notices::NoticeError;
use crate::dispatch::error::ToolError;

const MAX_MESSAGE_BYTES: usize = 4 << 20;

mod peers;
pub(crate) mod relay;
#[cfg(test)]
mod silence;
pub mod webhooks;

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
        .route(
            descriptors.next().expect("agent host peer descriptor"),
            get(peer_upgrade),
        )
        .route(
            descriptors.next().expect("agent host device descriptor"),
            post(device_action),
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
            .side_effects(
                "adds, signs in, removes, checks, pools or shares the caller's Claude and Codex accounts, or reads their plan use, the tokens chats used or how sessions went, also from linked Labbys; gives webhook triggers their keys; installs or removes Labby on the caller's devices over SSH",
            ),
        RouteDescriptor::new(
            "GET",
            "/peers/{name}",
            "agent_host_peer_socket",
            "agent_host",
            RouteAuth::V1,
        )
        .private_no_store()
        .when("mounted only when API authentication is configured on a standalone host")
        .side_effects(
            "AHP WebSocket relayed to a linked Labby's agent host as the caller, to the caller's device over SSH, or to one of the caller's machines over the relay",
        ),
        RouteDescriptor::new(
            "POST",
            "/peers/{name}",
            "agent_host_device_call",
            "agent_host",
            RouteAuth::V1,
        )
        .private_no_store()
        .when("mounted only when API authentication is configured on a standalone host")
        .side_effects(
            "adds, signs in, removes or checks Claude and Codex accounts on the caller's device, or reads how its sessions went",
        ),
    ]
}

fn is_admin(auth: &AuthContext) -> bool {
    auth.scopes.iter().any(|scope| scope == "lab:admin")
}

fn require_admin(auth: Option<Extension<AuthContext>>) -> Result<AuthContext, ApiError> {
    auth.map(|Extension(auth)| auth)
        .filter(is_admin)
        .ok_or_else(|| {
            ApiError::new(ToolError::Forbidden {
                message: "the agent host requires `lab:admin` scope".to_string(),
                required_scopes: vec!["lab:admin".to_string()],
            })
        })
}

/// Whose accounts and chats the caller gets. They are filed under the subject
/// the person first signed in with, so they follow them to another login.
async fn agent_owner(
    access: &AccessRuntime,
    subject: &str,
    identity: Option<VerifiedIdentity>,
) -> Result<OwnerId, ApiError> {
    let signs_in = |identity: &VerifiedIdentity| {
        matches!(
            identity.principal_link(),
            labby_auth::PrincipalLink::External { .. }
        )
    };
    let Some(identity) = identity.filter(signs_in) else {
        return Ok(OwnerId::new(subject));
    };
    match access.first_subject(identity).await {
        Ok(first) => Ok(OwnerId::new(first.as_deref().unwrap_or(subject))),
        // Guessing would show a moved person an empty agent host and file new
        // accounts where they will not find them.
        Err(error) => Err(ApiError::new(
            crate::dispatch::access_errors::map_runtime_error(accounts::SERVICE, error),
        )),
    }
}

/// The outside sign-in behind an identity, which can lose its rights here.
fn made_by(identity: Option<&VerifiedIdentity>) -> Option<MadeBy> {
    match identity?.principal_link() {
        labby_auth::PrincipalLink::External { issuer, subject } => Some(MadeBy {
            issuer: issuer.clone(),
            subject: subject.clone(),
            email: None,
        }),
        labby_auth::PrincipalLink::LocalCredential { .. } => None,
    }
}

/// Keep with `by` the address it is an administrator through, if any: the
/// machine it lets in stays when its session, and that address here, are gone.
async fn lasting_right(
    state: &AppState,
    by: &mut MadeBy,
    email: Option<String>,
) -> Result<(), ApiError> {
    by.email = email;
    if by.email.is_none()
        && let Some(oauth) = &state.oauth_state
    {
        let proven = oauth
            .store
            .current_verified_inbound_identity(&by.issuer, &by.subject);
        // Without it, the next check says what is missing.
        by.email = proven.await.ok().flatten().map(|(email, _)| email);
    }
    if relay::is_admin(state, by.clone())
        .await
        .map_err(ApiError::new)?
    {
        return Ok(());
    }
    Err(ApiError::new(ToolError::Forbidden {
        message: "this Labby cannot tell that you are one of its administrators apart from this sign-in, so a machine you let in would lose its access at once; sign in to its web page again and make the code there".into(),
        required_scopes: vec!["lab:admin".into()],
    }))
}

/// The email of everyone who has signed in, for a report on everyone.
async fn people(state: &AppState) -> BTreeMap<String, String> {
    let Some(auth) = &state.oauth_state else {
        return BTreeMap::new();
    };
    match auth.store.known_inbound_identities().await {
        Ok(known) => (known.into_iter())
            .filter(|person| !person.email.is_empty())
            .map(|person| (person.subject, person.email))
            .collect(),
        Err(error) => {
            tracing::warn!(
                surface = "api",
                service = accounts::SERVICE,
                %error,
                "the names of people could not be read, so the usage report shows ids"
            );
            BTreeMap::new()
        }
    }
}

async fn handle_action(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    grant: Option<Extension<VerifiedOAuthGrant>>,
    Json(request): Json<ActionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = match auth {
        // Anyone who is signed in may see what they used themselves.
        Some(Extension(auth))
            if request.action == usage::REPORT || activity::is_open(&request.action) =>
        {
            auth
        }
        auth => require_admin(auth)?,
    };
    grant_holds(&state, &auth, grant).await?;
    let caller = UsageCaller {
        is_admin: is_admin(&auth),
        people: if is_admin(&auth) && usage::is_for_everyone(&request.params) {
            people(&state).await
        } else {
            BTreeMap::new()
        },
        agents: Arc::new(state.config.agent_host.clone()),
    };
    let meta = dispatch_meta_from_headers(
        &headers,
        Some(&auth),
        peer.map(|Extension(ConnectInfo(address))| address),
    );
    let identity = identity.map(|Extension(identity)| identity);
    // A relay key outlasts the request, so it is tied to who made it; a
    // credential that can be withdrawn by itself leaves nothing to tie it to.
    let withdrawable = identity
        .as_ref()
        .is_some_and(|identity| identity.authenticator() == Authenticator::ProductCredential)
        || (auth.via_session && made_by(identity.as_ref()).is_none());
    let makes_key = match request.action.as_str() {
        "agent_host.relay.invite" => true,
        "agent_host.devices.share" => request.params["shared"] != false,
        _ => false,
    };
    if withdrawable && makes_key {
        return Err(ApiError::new(ToolError::Forbidden {
            message: "another machine is let in by a person who signed in, or with this Labby's own token, not with an access credential".into(),
            required_scopes: vec!["lab:admin".into()],
        }));
    }
    let mut made_by = made_by(identity.as_ref());
    if let Some(by) = made_by.as_mut().filter(|_| makes_key) {
        lasting_right(&state, by, auth.email.clone()).await?;
    }
    let links = Links::new(state.gateway_manager.clone(), &auth.sub, identity.as_ref());
    let owner = agent_owner(&state.access_runtime, &auth.sub, identity).await?;
    let public_url = state.auth_config.as_ref();
    let public_url = public_url.and_then(|config| config.public_url.clone());
    handle_action_with_meta(
        accounts::SERVICE,
        "api",
        meta,
        request,
        accounts::ACTIONS,
        |action, params| async move {
            let context = AgentHostDispatchContext {
                owner,
                accounts: accounts::installation_accounts(&state.config.agent_host).await?,
                made_by,
                relay: accounts::relay::installation_relay(),
                links,
                caller,
                devices: accounts::devices::installation_devices().await,
            };
            let mut result = accounts::dispatch(&context, &action, params).await?;
            if action == "agent_host.webhooks.open"
                && let Some(base) = public_url
                && let Some(path) = result["path"].as_str()
            {
                result["url"] = format!("{}{path}", base.as_str().trim_end_matches('/')).into();
            }
            Ok(result)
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

/// How often an open socket checks that its caller may still have it.
const SIGNED_IN_CHECK: std::time::Duration = std::time::Duration::from_secs(5);
/// The most a client is waited for to take its close.
const CLOSE_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A close code and its reason.
type Close = (u16, &'static str);
const SIGNED_OUT: Close = (
    close_code::POLICY,
    "you signed out, or are no administrator here any more",
);
const UNCHECKED: Close = (
    close_code::AGAIN,
    "Labby could not check your sign-in: open the connection again",
);

const SILENT: Close = (
    close_code::AGAIN,
    "this client did not answer for a while: open the connection again",
);

/// The sign-in a socket was opened with, asked again while it is open.
struct SignedIn {
    state: AppState,
    subject: String,
    proof: Proof,
}

/// What to ask whether a caller may still have what they opened.
enum Proof {
    /// An OAuth client's grant, which outlives its access tokens.
    Grant(VerifiedOAuthGrant),
    Product(PeriodicRevalidator, Box<ProjectSessionBinding>),
    /// The cookie or token of the request, as if it was sent again.
    Request(AuthLayer, HeaderMap),
    /// The kernel names a caller on the Unix socket: no sign-in can end.
    Kernel,
}

impl SignedIn {
    fn new(
        state: &AppState,
        headers: &HeaderMap,
        auth: &AuthContext,
        extensions: &Extensions,
    ) -> Result<Self, ApiError> {
        let grant = extensions.get::<VerifiedOAuthGrant>();
        let identity = extensions.get::<VerifiedIdentity>();
        let proof = if let Some(grant) = grant.filter(|grant| grant.is_named()) {
            Proof::Grant(grant.clone())
        } else if !auth.via_session
            && let Some(bound) = extensions.get::<BoundAccessGrant>()
            && let Some(adapter) = state.access_credential_adapter.clone()
        {
            Proof::Product(PeriodicRevalidator(adapter), Box::new(bound.into()))
        } else if let Some(layer) = extensions.get::<AuthLayer>() {
            let mut kept = HeaderMap::new();
            for name in [AUTHORIZATION, COOKIE] {
                for value in headers.get_all(&name) {
                    kept.append(name.clone(), value.clone());
                }
            }
            Proof::Request(layer.clone(), kept)
        } else if identity.is_some_and(|who| who.authenticator() == Authenticator::UnixPeer) {
            Proof::Kernel
        } else {
            return Err(ApiError::new(ToolError::internal_message(
                "the agent host cannot tell when this sign-in ends",
            )));
        };
        Ok(Self {
            state: state.clone(),
            subject: auth.sub.clone(),
            proof,
        })
    }

    async fn ask(&self) -> EventAuthorityDecision {
        use EventAuthorityDecision::{Current, RefreshRequired, Revoked};
        match &self.proof {
            Proof::Grant(grant) => match grant.is_current().await {
                Ok(true) => match grant.renewable_email().await {
                    Ok(Some(email)) => self.not_suspended(email).await,
                    Ok(None) => Revoked,
                    Err(_) => RefreshRequired,
                },
                Ok(false) => Revoked,
                Err(_) => RefreshRequired,
            },
            // The scopes are part of what is compared.
            Proof::Product(adapter, binding) => match adapter.revalidate(binding).await {
                Ok(_) => Current,
                Err(ProjectSessionRevalidationError::Denied) => Revoked,
                Err(ProjectSessionRevalidationError::Unavailable) => RefreshRequired,
            },
            Proof::Request(layer, headers) => {
                let mut request = axum::extract::Request::default();
                *request.headers_mut() = headers.clone();
                // A lookup that fails is refused like a sign-out, so one
                // refusal does not settle it.
                let Ok(mut request) = layer.authenticate(request).await else {
                    return RefreshRequired;
                };
                elevate_request(&self.state, &mut request).await;
                match request.extensions().get::<AuthContext>() {
                    Some(auth) if is_admin(auth) && auth.sub == self.subject => Current,
                    _ => RefreshRequired,
                }
            }
            Proof::Kernel => Current,
        }
    }

    /// Refuse what a sign-in that is over asks for, although its
    /// access token has yet to expire.
    async fn admit(&self) -> Result<(), ApiError> {
        let (sdk_kind, message) = match self.ask().await {
            EventAuthorityDecision::Current => return Ok(()),
            EventAuthorityDecision::Revoked => (
                "auth_failed",
                "your sign-in is over: you signed out, or are no administrator here any more. Sign in again",
            ),
            EventAuthorityDecision::RefreshRequired => (
                "service_unavailable",
                "Labby could not check your sign-in, so it did nothing: try again",
            ),
        };
        tracing::warn!(
            surface = "api",
            service = accounts::SERVICE,
            kind = sdk_kind,
            reason = message,
            "refused an ended or unchecked sign-in"
        );
        Err(ApiError::new(ToolError::Sdk {
            sdk_kind: sdk_kind.to_owned(),
            message: message.to_owned(),
        }))
    }

    /// Where a renewal would turn a suspended person away, so does this. It
    /// only looks: the sign-in gate itself can also move an account.
    async fn not_suspended(&self, email: String) -> EventAuthorityDecision {
        use EventAuthorityDecision::{Current, RefreshRequired, Revoked};
        let Some(auth) = &self.state.oauth_state else {
            return RefreshRequired;
        };
        if !auth.inbound_provider.kind().open_to_anyone() {
            return Current;
        }
        let issuer = auth.inbound_provider_binding().identity_issuer;
        let identity =
            labby_auth::verified_browser_session_identity(&issuer, &self.subject, &auth.config);
        let Ok(identity) = identity else {
            return Revoked;
        };
        let access = &self.state.access_runtime;
        match access.sign_in_refusal(identity, email).await {
            Ok(None) => Current,
            Ok(Some(MoveRefusal::Busy | MoveRefusal::Undecided)) | Err(_) => RefreshRequired,
            Ok(Some(_)) => Revoked,
        }
    }

    /// Wait until the caller signed out or is no administrator any more, and
    /// give what to tell them.
    async fn ended(self) -> Close {
        let mut misses = 0;
        loop {
            tokio::time::sleep(SIGNED_IN_CHECK).await;
            match recheck_authority(&self, &mut misses).await {
                None => {}
                // Asking again as the request cannot tell these two apart.
                Some(NoticeError::Unavailable) if !matches!(self.proof, Proof::Request(..)) => {
                    return UNCHECKED;
                }
                Some(_) => return SIGNED_OUT,
            }
        }
    }
}

/// Refuse a single request with an access token whose grant is over. Every
/// other sign-in was asked about when the request came.
async fn grant_holds(
    state: &AppState,
    auth: &AuthContext,
    grant: Option<Extension<VerifiedOAuthGrant>>,
) -> Result<(), ApiError> {
    let Some(Extension(grant)) = grant.filter(|grant| grant.is_named()) else {
        return Ok(());
    };
    let signed_in = SignedIn {
        state: state.clone(),
        subject: auth.sub.clone(),
        proof: Proof::Grant(grant),
    };
    signed_in.admit().await
}

impl EventAuthorizer for SignedIn {
    fn check(&self) -> futures::future::BoxFuture<'_, EventAuthorityDecision> {
        Box::pin(self.ask())
    }
}

async fn upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    client: Option<Extension<labby_auth::auth_context::AuthorizedClientId>>,
    extensions: Extensions,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let auth = require_admin(auth)?;
    let signed_in = SignedIn::new(&state, &headers, &auth, &extensions)?;
    if !same_origin(&headers) {
        return Err(ApiError::new(ToolError::Forbidden {
            message: "the agent host accepts browser connections only from this host's origin"
                .to_string(),
            required_scopes: Vec::new(),
        }));
    }
    let identity = identity.map(|Extension(identity)| identity);
    let owner = agent_owner(&state.access_runtime, &auth.sub, identity).await?;
    signed_in.admit().await?;
    let gate = accounts::automations::AdministratorGate::new(
        Arc::clone(&state.access_runtime),
        state.oauth_state.clone(),
        state.bearer_token.is_some(),
    );
    let (connector, tokens) =
        accounts::installation_host(&state.config.agent_host, state.oauth_state.as_ref(), gate)
            .await
            .map_err(ApiError::new)?;
    if let Some(tokens) = tokens {
        // A Labby OAuth token is the one sign-in an agent's token can stand in
        // for; the agent's own token never gets here, having no `lab:admin`.
        tokens.connected(&owner, &auth.sub, client.is_some(), &auth.scopes);
    }
    let connection = connector(owner, auth.actor_key.clone());
    Ok(upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            pump(socket, connection, signed_in.ended()).await;
        }))
}

/// A linked Labby's agent host, relayed as the caller (`peers.rs`). The
/// caller needs `lab:admin` here as for this host's own socket. A name that is
/// neither a device's nor a link's can be a machine that joined this Labby, or
/// one reached through the Labby this one joined.
async fn peer_upgrade(
    State(state): State<AppState>,
    Path(upstream): Path<String>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    extensions: Extensions,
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
    let signed_in = SignedIn::new(&state, &headers, &auth, &extensions)?;
    let upgrade = upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES);
    let identity = identity.map(|Extension(identity)| identity);
    let owner = agent_owner(&state.access_runtime, &auth.sub, identity.clone()).await?;
    signed_in.admit().await?;
    let links = Links::new(state.gateway_manager.clone(), &auth.sub, identity.as_ref());
    // Linked Labbys do not depend on the devices.
    let devices = accounts::devices::installation_devices()
        .await
        .inspect_err(|error| {
            tracing::error!(service = accounts::SERVICE, %error, "the devices cannot be read");
        });
    if let Ok(devices) = devices
        && devices.has(&owner, &upstream)
    {
        // A server can be linked under a device's name later on.
        if let Ok(links) = &links
            && links.has(&upstream).await
        {
            return Err(ApiError::new(ToolError::Conflict {
                message: format!(
                    "`{upstream}` is both a device of yours and a linked server: remove one of them"
                ),
                existing_id: upstream,
            }));
        }
        let device = devices
            .open_socket(&owner, &upstream)
            .await
            .map_err(ApiError::new)?;
        return Ok(upgrade.on_upgrade(move |socket| async move {
            let opened = std::time::Instant::now();
            let ended = async {
                tokio::select! {
                    () = device.gone.cancelled() => {
                        (close_code::POLICY, "the device was removed")
                    }
                    close = signed_in.ended() => close,
                }
            };
            let ended_by = peers::relay(socket, device.socket, ended).await;
            tracing::info!(
                surface = "api",
                service = accounts::SERVICE,
                device = upstream,
                ended_by,
                seconds = opened.elapsed().as_secs(),
                "a device's agent host closed"
            );
            // Closes the connection to the device.
            drop(device.ssh);
        }));
    }
    let linked = match &links {
        Ok(links) => links.has(&upstream).await,
        Err(_) => false,
    };
    if !linked && let Some(relay) = accounts::relay::installation_relay() {
        let opened = relay.open(&owner, &upstream).await.map_err(ApiError::new)?;
        if let Some(connection) = opened {
            return Ok(upgrade.on_upgrade(move |socket| async move {
                pump(socket, connection, signed_in.ended()).await;
            }));
        }
    }
    let links = links.map_err(ApiError::new)?;
    let (request, link) = links.request(&upstream).await.map_err(ApiError::new)?;
    let peer = peers::open_peer(&upstream, request)
        .await
        .map_err(ApiError::new)?;
    Ok(upgrade.on_upgrade(move |socket| async move {
        let ended = async {
            let (code, reason) = tokio::select! {
                reason = link.ended() => (close_code::POLICY, reason),
                close = signed_in.ended() => close,
            };
            tracing::info!(
                surface = "api",
                service = accounts::SERVICE,
                upstream,
                reason,
                "closing a linked Labby's agent host"
            );
            (code, reason)
        };
        let opened = std::time::Instant::now();
        tracing::info!(
            surface = "api",
            service = accounts::SERVICE,
            upstream,
            "a linked Labby's agent host opened"
        );
        let ended_by = peers::relay(socket, peer, ended).await;
        tracing::info!(
            surface = "api",
            service = accounts::SERVICE,
            upstream,
            ended_by,
            seconds = opened.elapsed().as_secs(),
            "a linked Labby's agent host closed"
        );
    }))
}

/// An account action for the agent host of the caller's own device, answered
/// as that Labby answers it.
async fn device_action(
    State(state): State<AppState>,
    Path(name): Path<String>,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    grant: Option<Extension<VerifiedOAuthGrant>>,
    Json(request): Json<ActionRequest>,
) -> Result<Response, ApiError> {
    let auth = require_admin(auth)?;
    grant_holds(&state, &auth, grant).await?;
    let identity = identity.map(|Extension(identity)| identity);
    let owner = agent_owner(&state.access_runtime, &auth.sub, identity).await?;
    let answer = async {
        accounts::devices::installation_devices()
            .await?
            .call(&owner, &name, &request.action, &request.params)
            .await
    };
    let answer = answer.await;
    tracing::info!(
        surface = "api",
        service = accounts::SERVICE,
        action = request.action,
        device = name,
        status = answer.as_ref().ok().map(|(status, _)| status.as_u16()),
        kind = answer.as_ref().err().map(ToolError::kind),
        "account action on a device"
    );
    let (status, body) = answer.map_err(ApiError::new)?;
    Ok((status, Json(body)).into_response())
}

/// Copy text frames both ways until either side closes, or the client is gone
/// without a word.
async fn pump(socket: WebSocket, connection: Connection, signed_out: impl Future<Output = Close>) {
    let Connection {
        inbound,
        mut outbound,
        dropped,
    } = connection;
    let (mut sink, mut source) = socket.split();
    let pulse = Pulse::default();
    let writer = async {
        let mut pace = peers::Pace::default();
        let mut pings = pulse::pings();
        loop {
            let (bytes, message) = tokio::select! {
                message = outbound.recv() => match message {
                    Some(text) => {
                        pulse.sends(&text);
                        (text.len(), Message::Text(text.into()))
                    }
                    None => break,
                },
                _ = pings.tick() => (0, Message::Ping(pulse.ping().into())),
            };
            if !pace.sent(bytes, sink.send(message)).await {
                break;
            }
        }
    };
    let reader = async {
        while let Some(said) = pulse.hear(source.next()).await {
            match said {
                Some(Ok(Message::Text(text))) => {
                    if inbound.send(text.as_str().to_owned()).await.is_err() {
                        return None;
                    }
                }
                Some(Ok(Message::Pong(carried))) => pulse.pong(&carried),
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                Some(Ok(_)) => {}
            }
        }
        Some(SILENT)
    };
    let why = tokio::select! {
        () = writer => dropped.get().map(|why| (close_code::AGAIN, why.as_str())),
        gone = reader => gone,
        close = signed_out => {
            tracing::info!(
                surface = "api",
                service = accounts::SERVICE,
                "closed an agent host connection whose sign-in ended"
            );
            Some(close)
        }
    };
    drop(tokio::time::timeout(CLOSE_LIMIT, end(sink, why)).await);
}

/// Close a client's socket, saying WHY if there is a reason to give.
async fn end(mut sink: SplitSink<WebSocket, Message>, why: Option<(u16, &str)>) {
    if let Some((code, reason)) = why {
        let frame = CloseFrame {
            code,
            reason: reason.into(),
        };
        drop(sink.send(Message::Close(Some(frame))).await);
    }
    drop(sink.close().await);
}

#[cfg(test)]
mod tests {
    use super::*;
    use labby_auth::static_session::StaticBrowserSessionState;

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

    /// A host that cannot look anybody up, and an administrator who signs in.
    fn unreadable() -> (AppState, AuthContext) {
        let access = AccessRuntime::blocked_for_test(crate::access::AccessBlockedReason::Locked);
        let state = AppState::new().with_access_runtime(Arc::new(access));
        let auth = AuthContext {
            sub: "owner-subject".into(),
            actor_key: None,
            scopes: vec!["lab:admin".into()],
            issuer: "browser-session".into(),
            via_session: true,
            csrf_token: None,
            email: None,
        };
        (state, auth)
    }

    /// Chats go through the socket, which has to ask as well.
    #[tokio::test]
    async fn the_socket_asks_whose_chats_these_are() {
        use tokio_tungstenite::tungstenite::Error;

        let (state, auth) = unreadable();
        let router = axum::Router::new()
            .route("/", get(upgrade))
            .layer(Extension(AuthLayer::new()))
            .layer(Extension(auth))
            .layer(Extension(crate::access::test_support::browser(
                "owner-subject",
            )))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let refused = tokio_tungstenite::connect_async(format!("ws://{address}/")).await;
        server.abort();
        let Err(Error::Http(response)) = refused else {
            panic!("the socket opened without knowing whose chats to show");
        };
        assert_eq!(response.status(), 503);
        let body = String::from_utf8(response.into_body().unwrap()).unwrap();
        assert!(body.contains("service_unavailable"), "{body}");
    }

    /// A socket lasts as long as its sign-in and its administrator's rights.
    #[tokio::test]
    async fn an_open_socket_ends_with_its_sign_in() {
        let sessions = Arc::new(StaticBrowserSessionState::new(false));
        let session = sessions.create().unwrap();
        let layer = |scope: &str| {
            AuthLayer::new()
                .with_static_token(Some(Arc::from("made-up")))
                .with_static_token_scopes(vec![scope.to_owned()])
                .with_allow_session_cookie(true)
                .with_static_browser_session_state(Some(Arc::clone(&sessions)))
        };
        let cookie = format!("{}={}", sessions.cookie_name(), session.session_id);
        let (state, mut auth) = unreadable();
        auth.sub = "static-bearer".into();
        let signed_in = |scope: &str, headers: &HeaderMap| {
            let mut extensions = Extensions::new();
            extensions.insert(layer(scope));
            SignedIn::new(&state, headers, &auth, &extensions)
                .ok()
                .unwrap()
        };
        let browser = headers(&[("cookie", &cookie), ("upgrade", "websocket")]);
        let program = headers(&[("authorization", "Bearer made-up")]);

        let here = signed_in("lab:admin", &browser);
        let Proof::Request(_, headers) = &here.proof else {
            panic!("a browser has only its cookie");
        };
        assert_eq!(headers.len(), 1);
        assert_eq!(here.check().await, EventAuthorityDecision::Current);
        let program = signed_in("lab:admin", &program);
        assert_eq!(program.check().await, EventAuthorityDecision::Current);
        let no_admin = signed_in("lab", &browser);
        assert_ne!(no_admin.check().await, EventAuthorityDecision::Current);
        let mut other = signed_in("lab:admin", &browser);
        other.subject = "somebody-else".into();
        assert_ne!(other.check().await, EventAuthorityDecision::Current);
        sessions.revoke(&session.session_id);
        assert_ne!(here.check().await, EventAuthorityDecision::Current);

        // One refusal can be a lookup that failed.
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        assert_eq!(here.ended().await, SIGNED_OUT);
        assert!(started.elapsed() >= SIGNED_IN_CHECK * 3);
    }

    /// Only the Unix socket has callers who never signed in.
    #[tokio::test]
    async fn a_socket_needs_a_way_to_see_a_sign_in_end() {
        let (state, auth) = unreadable();
        let mut extensions = Extensions::new();
        let open =
            |extensions: &Extensions| SignedIn::new(&state, &HeaderMap::new(), &auth, extensions);
        assert!(open(&extensions).is_err());
        let peer = VerifiedIdentity::local_credential(Authenticator::UnixPeer, "unix-peer:uid=1");
        extensions.insert(peer.unwrap());
        let peer = open(&extensions).ok().unwrap();
        tokio::time::pause();
        let ended = tokio::time::timeout(SIGNED_IN_CHECK * 100, peer.ended()).await;
        assert!(ended.is_err());
    }

    /// A Labby whose administrators sign in with OAuth.
    async fn with_oauth(
        directory: &tempfile::TempDir,
        change: impl FnOnce(&mut labby_auth::config::AuthConfig),
    ) -> labby_auth::state::AuthState {
        use labby_auth::config::{AuthConfig, AuthMode, GoogleConfig};

        let root = directory.path().canonicalize().unwrap();
        let key = labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32));
        let mut config = AuthConfig {
            mode: AuthMode::OAuth,
            public_url: Some("https://lab.example.com".parse().unwrap()),
            sqlite_path: root.join("auth.db"),
            key_path: root.join("auth-key.pem"),
            admin_emails: vec!["owner@corp.example".into()],
            google: GoogleConfig {
                client_id: "client".into(),
                client_secret: "secret".into(),
                callback_url: None,
                callback_path: "/auth/google/callback".into(),
                scopes: vec!["openid".into()],
            },
            token_encryption_key: Some(key.unwrap()),
            ..Default::default()
        };
        change(&mut config);
        labby_auth::state::AuthState::new(config).await.unwrap()
    }

    const RESOURCE: &str = "https://lab.example.com/mcp";

    /// `owner-subject` allowed a client to act for them. Gives the grant.
    async fn granted(auth_state: &labby_auth::state::AuthState) -> Option<String> {
        use labby_auth::types::{RefreshTokenRow, RegisteredClient};

        let store = &auth_state.store;
        let now = jiff::Timestamp::now().as_second();
        let client = RegisteredClient {
            client_id: "vml".into(),
            redirect_uris: vec!["http://127.0.0.1:7777/callback".into()],
            created_at: now,
            token_endpoint_auth_method: "none".into(),
            token_endpoint_auth_methods: Vec::new(),
            jwks: None,
            jwks_uri: None,
        };
        store.register_client(client).await.unwrap();
        let saved = RefreshTokenRow {
            refresh_token: "made-up".into(),
            client_id: "vml".into(),
            subject: "owner-subject".into(),
            resource: RESOURCE.into(),
            scope: "lab:admin".into(),
            provider_refresh_token: None,
            created_at: now,
            expires_at: now + 3600,
        };
        store.upsert_refresh_token(saved).await.unwrap();
        store.refresh_grant_family("made-up").await.unwrap()
    }

    /// The header of an access token of `owner-subject` that ends in LASTS
    /// seconds.
    fn access_token(
        auth_state: &labby_auth::state::AuthState,
        grant_family: Option<String>,
        lasts: i64,
    ) -> HeaderMap {
        let now = jiff::Timestamp::now().as_second();
        let token = auth_state
            .signing_keys
            .issue_access_token(&labby_auth::jwt::AccessClaims {
                iss: "https://lab.example.com".into(),
                sub: "owner-subject".into(),
                aud: RESOURCE.into(),
                exp: usize::try_from(now + lasts).unwrap(),
                iat: usize::try_from(now - 3600).unwrap(),
                jti: "made-up".into(),
                scope: "lab:admin".into(),
                azp: "vml".into(),
                identity_issuer: Some(auth_state.inbound_provider_binding().identity_issuer),
                grant_family,
                ..Default::default()
            })
            .unwrap();
        headers(&[("authorization", &format!("Bearer {token}"))])
    }

    /// What a socket opened with SENT asks while it is open.
    async fn opened(state: &AppState, sent: &HeaderMap) -> SignedIn {
        let auth_state = state.oauth_state.clone().unwrap();
        let layer = AuthLayer::from_state(auth_state).with_allow_session_cookie(true);
        let mut request = axum::extract::Request::default();
        *request.headers_mut() = sent.clone();
        let mut request = layer.authenticate(request).await.unwrap();
        elevate_request(state, &mut request).await;
        let mut extensions = request.extensions().clone();
        extensions.insert(layer);
        let auth = extensions.get::<AuthContext>().cloned().map(Extension);
        let auth = require_admin(auth).ok().unwrap();
        SignedIn::new(state, sent, &auth, &extensions).ok().unwrap()
    }

    /// Somebody who is an administrator by a grant here, not by the
    /// configuration, can lose that, their access or their session.
    #[tokio::test]
    async fn an_open_socket_ends_with_a_browsers_session_and_rights() {
        use crate::access::test_support::{browser, fixture, secure_tempdir};
        use labby_auth::types::BrowserSessionRow;

        let directory = secure_tempdir();
        let auth_state = with_oauth(&directory, |_| {}).await;
        let store = auth_state.store.clone();
        let (accounts, access, owner) = fixture().await;
        access
            .provision_allowlisted(
                browser("ana"),
                "ana@corp.example".into(),
                crate::access::AllowedUserRole::Member,
                crate::access::AllowlistAdmission::ConfiguredAdminEmail,
            )
            .await
            .unwrap();
        let ana = access.session_authority(browser("ana")).await.unwrap();
        let administrator = || {
            crate::access::PlatformAdministratorInput::new(owner.clone(), &ana.principal_id)
                .unwrap()
        };
        access
            .grant_platform_administrator(administrator())
            .await
            .unwrap();
        let runtime = AccessRuntime::initialize(accounts.path().join("access.db")).await;
        let state = AppState::new()
            .with_access_runtime(Arc::new(runtime))
            .with_oauth_state(auth_state.clone());

        let now = jiff::Timestamp::now().as_second();
        let session = async |id: &str, expires_at: i64| {
            let row = BrowserSessionRow {
                session_id: id.into(),
                subject: "ana".into(),
                email: Some("ana@corp.example".into()),
                csrf_token: "made-up".into(),
                created_at: now - 3600,
                expires_at,
                project_binding: None,
            };
            store.upsert_browser_session(row).await.unwrap();
        };
        let open = async |id: &str| {
            let cookie = format!("{}={id}", auth_state.config.session_cookie_name);
            opened(&state, &headers(&[("cookie", &cookie)])).await
        };
        let allow = async || {
            (store.add_allowed_user("ana@corp.example", "owner", "member", now))
                .await
                .unwrap();
        };
        allow().await;
        for id in ["first", "second", "third"] {
            session(id, now + 3600).await;
        }
        let (first, second) = (open("first").await, open("second").await);
        for open in [&first, &second] {
            assert!(matches!(open.proof, Proof::Request(..)));
            assert_eq!(open.check().await, EventAuthorityDecision::Current);
        }

        access
            .revoke_platform_administrator(administrator())
            .await
            .unwrap();
        assert_ne!(first.check().await, EventAuthorityDecision::Current);
        access
            .grant_platform_administrator(administrator())
            .await
            .unwrap();
        assert_eq!(first.check().await, EventAuthorityDecision::Current);

        // Signing out ends the sockets of that browser and no other.
        store.revoke_browser_session("first").await.unwrap();
        assert_ne!(first.check().await, EventAuthorityDecision::Current);
        assert_eq!(second.check().await, EventAuthorityDecision::Current);
        store.revoke_browser_session("second").await.unwrap();
        session("second", now - 1).await;
        assert_ne!(second.check().await, EventAuthorityDecision::Current);

        let third = open("third").await;
        assert_eq!(third.check().await, EventAuthorityDecision::Current);
        store.remove_allowed_user("ana@corp.example").await.unwrap();
        assert_ne!(third.check().await, EventAuthorityDecision::Current);
        // Being let in again does not bring the old session back.
        allow().await;
        assert_ne!(third.check().await, EventAuthorityDecision::Current);
    }

    /// A project credential is asked about itself.
    #[tokio::test]
    async fn an_open_socket_ends_with_its_project_credential() {
        let (_directory, access, adapter, bound) =
            crate::access::test_support::checked_credential(r#"["lab:admin"]"#).await;
        let state = AppState::new().with_access_credential_adapter(adapter);
        let mut auth = unreadable().1;
        auth.via_session = false;
        let mut extensions = Extensions::new();
        extensions.insert(bound);
        let open = SignedIn::new(&state, &HeaderMap::new(), &auth, &extensions)
            .ok()
            .unwrap();
        assert!(matches!(open.proof, Proof::Product(..)));
        assert_eq!(open.check().await, EventAuthorityDecision::Current);
        let store = access.store().await.unwrap();
        store
            .execute_test_statement(
                "UPDATE project_credentials SET status='revoked',revoked_at=updated_at",
            )
            .await
            .unwrap();
        assert_eq!(open.check().await, EventAuthorityDecision::Revoked);
        assert_eq!(open.ended().await, SIGNED_OUT);
    }

    /// At a login anyone can use, being suspended ends a client's connection
    /// as it ends the renewal of its token.
    #[tokio::test]
    async fn an_open_socket_ends_when_its_person_is_suspended() {
        use crate::access::test_support::{fixture, secure_tempdir, signed_in_at};
        use labby_auth::config::{GoogleConfig, InboundProviderKind, OidcConfig};

        const LOGIN: &str = "https://login.example.test";
        let directory = secure_tempdir();
        let auth_state = with_oauth(&directory, |config| {
            config.google = GoogleConfig::default();
            config.inbound_provider = Some(InboundProviderKind::Oidc);
            config.oidc = Some(OidcConfig {
                issuer_url: LOGIN.parse().unwrap(),
                client_id: "labby".into(),
            });
        })
        .await;
        let issuer = auth_state.inbound_provider_binding().identity_issuer;
        let now = jiff::Timestamp::now().as_second();
        (auth_state.store)
            .upsert_verified_inbound_identity(&issuer, "owner-subject", "owner@corp.example", now)
            .await
            .unwrap();
        let (accounts, access, _) = fixture().await;
        access
            .provision_allowlisted(
                signed_in_at(LOGIN, "owner-subject"),
                "owner@corp.example".into(),
                crate::access::AllowedUserRole::Member,
                crate::access::AllowlistAdmission::ConfiguredAdminEmail,
            )
            .await
            .unwrap();
        let family = granted(&auth_state).await;
        let runtime = AccessRuntime::initialize(accounts.path().join("access.db")).await;
        let state = AppState::new()
            .with_access_runtime(Arc::new(runtime))
            .with_oauth_state(auth_state.clone());
        let mut open = opened(&state, &access_token(&auth_state, family, 600)).await;
        assert!(matches!(open.proof, Proof::Grant(_)));
        assert_eq!(open.check().await, EventAuthorityDecision::Current);

        access
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            )
            .await
            .unwrap();
        assert_eq!(open.check().await, EventAuthorityDecision::Revoked);
        access
            .execute_test_statement(
                "UPDATE team_memberships SET status='active' WHERE principal_id LIKE 'team-member-%'",
            )
            .await
            .unwrap();
        assert_eq!(open.check().await, EventAuthorityDecision::Current);
        // While accounts cannot be read, nobody is taken for suspended.
        open.state = unreadable().0.with_oauth_state(auth_state);
        assert_eq!(open.check().await, EventAuthorityDecision::RefreshRequired);
    }

    /// An OAuth client is asked about its grant, not its short-lived token.
    #[tokio::test]
    async fn an_open_socket_ends_with_its_grant() {
        let directory = crate::access::test_support::secure_tempdir();
        let auth_state = with_oauth(&directory, |_| {}).await;
        let store = auth_state.store.clone();
        let address = async |email: &str| {
            store
                .upsert_google_provider_credential("owner-subject", Some(email), "made-up")
                .await
                .unwrap();
        };
        address("owner@corp.example").await;
        let family = granted(&auth_state).await;
        let state = unreadable().0.with_oauth_state(auth_state.clone());
        let open = async |grant_family: Option<String>| {
            opened(&state, &access_token(&auth_state, grant_family, 600)).await
        };
        let named = open(family).await;
        assert!(matches!(named.proof, Proof::Grant(_)));
        // One that does not name its grant lasts as long as the token.
        let unnamed = open(None).await;
        assert!(matches!(unnamed.proof, Proof::Request(..)));
        let mut over = open(None).await;
        let Proof::Request(_, sent) = &mut over.proof else {
            unreachable!("it names no grant either");
        };
        *sent = access_token(&auth_state, None, -600);
        assert_ne!(over.check().await, EventAuthorityDecision::Current);

        assert_eq!(named.check().await, EventAuthorityDecision::Current);
        address("gone@corp.example").await;
        assert_eq!(named.check().await, EventAuthorityDecision::Revoked);
        address("owner@corp.example").await;
        assert_eq!(named.check().await, EventAuthorityDecision::Current);
        assert!(named.admit().await.is_ok());

        // The access token itself still has minutes to go.
        store.revoke_refresh_token("made-up").await.unwrap();
        assert_eq!(named.check().await, EventAuthorityDecision::Revoked);
        let refused = named.admit().await.unwrap_err().error;
        assert_eq!(refused.kind(), "auth_failed");
        assert!(refused.user_message().contains("signed out"));
        // Both routes ask before they open anything.
        let Proof::Grant(grant) = &named.proof else {
            unreachable!("checked above");
        };
        let router = axum::Router::new()
            .route("/", get(upgrade))
            .route("/peers/{name}", get(peer_upgrade))
            .layer(Extension(grant.clone()))
            .layer(Extension(unreadable().1))
            .with_state(named.state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        for path in ["", "peers/other"] {
            let refused = tokio_tungstenite::connect_async(format!("ws://{address}/{path}")).await;
            let Err(tokio_tungstenite::tungstenite::Error::Http(refused)) = refused else {
                panic!("a sign-in that is over opened /{path}");
            };
            assert_eq!(refused.status(), 401, "/{path}");
        }
        server.abort();
        let list = || {
            let request = serde_json::json!({ "action": "agent_host.accounts.list" });
            Json(serde_json::from_value(request).unwrap())
        };
        let state = State(named.state.clone());
        let admin = Some(Extension(unreadable().1));
        let sent = Some(Extension(grant.clone()));
        let to_device = device_action(
            state.clone(),
            Path("other".into()),
            admin.clone(),
            None,
            sent.clone(),
            list(),
        );
        assert_eq!(to_device.await.unwrap_err().error.kind(), "auth_failed");
        let here = handle_action(state, None, HeaderMap::new(), admin, None, sent, list());
        assert_eq!(here.await.unwrap_err().error.kind(), "auth_failed");
        assert_eq!(unnamed.check().await, EventAuthorityDecision::Current);
        assert_eq!(named.ended().await, SIGNED_OUT);
    }

    #[tokio::test]
    async fn a_client_that_signed_out_is_told_so() {
        use tokio_tungstenite::tungstenite::Message;

        let route = get(|upgrade: WebSocketUpgrade| async move {
            upgrade.on_upgrade(|socket| async move {
                let (sink, _source) = socket.split();
                end(sink, Some(SIGNED_OUT)).await;
            })
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = axum::Router::new().route("/", route);
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{address}/"))
            .await
            .unwrap();
        let Some(Ok(Message::Close(Some(said)))) = client.next().await else {
            panic!("closed without a reason");
        };
        server.abort();
        assert_eq!(u16::from(said.code), 1008);
    }

    /// The identity has to reach the lookup: without it a moved person would
    /// silently get an empty agent host.
    #[tokio::test]
    async fn an_action_asks_whose_accounts_these_are() {
        let (state, auth) = unreadable();
        let request = serde_json::from_value(serde_json::json!({
            "action": "agent_host.accounts.list", "params": {}
        }))
        .unwrap();
        let refused = handle_action(
            State(state),
            None,
            HeaderMap::new(),
            Some(Extension(auth)),
            Some(Extension(crate::access::test_support::browser(
                "owner-subject",
            ))),
            None,
            Json(request),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.error.kind(), "service_unavailable");
    }

    /// Without `lab:admin` a person gets as far as the lookup for the report on
    /// token use, and no further than the door for anything else.
    #[tokio::test]
    async fn only_reports_on_ones_own_chats_open_without_admin() {
        let ask = |action: &'static str| async move {
            let (state, mut auth) = unreadable();
            auth.scopes = vec!["lab".into()];
            let request =
                serde_json::from_value(serde_json::json!({ "action": action, "params": {} }))
                    .unwrap();
            let refused = handle_action(
                State(state),
                None,
                HeaderMap::new(),
                Some(Extension(auth)),
                Some(Extension(crate::access::test_support::browser(
                    "owner-subject",
                ))),
                None,
                Json(request),
            )
            .await
            .unwrap_err();
            refused.error.kind().to_owned()
        };
        for action in [usage::REPORT, activity::REPORT, activity::SESSIONS] {
            assert_eq!(ask(action).await, "service_unavailable");
        }
        for action in ["agent_host.accounts.list", "agent_host.usage.reports", ""] {
            assert_eq!(ask(action).await, "forbidden", "{action}");
        }
    }

    /// A bearer token has no login it could move from, so it needs no lookup.
    #[tokio::test]
    async fn only_people_who_sign_in_are_looked_up() {
        let access = AccessRuntime::blocked_for_test(crate::access::AccessBlockedReason::Locked);
        let machine =
            VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer")
                .unwrap();
        let owner = agent_owner(&access, "static-bearer", Some(machine)).await;
        assert_eq!(owner.unwrap(), OwnerId::new("static-bearer"));
    }

    /// Claude and Codex accounts and chats follow a person to another login.
    #[tokio::test]
    async fn a_moved_person_keeps_their_agent_accounts_and_chats() {
        use labby_auth::types::KnownInboundIdentity;

        use crate::access::identity_move::{MoveOutcome, MoveRequest};
        use crate::access::test_support::{browser, fixture, signed_in_at};

        let issuer = "https://login.example.test";
        let moved = signed_in_at(issuer, "owner-new");
        let (directory, store, _) = fixture().await;
        store
            .approve_identity_moves(
                MoveRequest {
                    to_issuer: issuer.into(),
                    known: vec![KnownInboundIdentity {
                        issuer: "https://accounts.google.com".into(),
                        subject: "owner-subject".into(),
                        email: "owner@corp.example".into(),
                        verified_at: 1,
                    }],
                    named: Vec::new(),
                    skipped: Vec::new(),
                    arrived: Vec::new(),
                },
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .use_identity_move(moved.clone(), "owner@corp.example".into())
                .await
                .unwrap(),
            MoveOutcome::Linked
        );
        drop(store);
        let access = AccessRuntime::initialize(directory.path().join("access.db")).await;
        let owner = async |subject: &'static str, identity| {
            agent_owner(&access, subject, identity).await.unwrap()
        };
        assert_eq!(
            owner("owner-new", Some(moved)).await,
            OwnerId::new("owner-subject")
        );
        assert_eq!(
            owner("owner-subject", Some(browser("owner-subject"))).await,
            OwnerId::new("owner-subject")
        );
        assert_eq!(owner("static", None).await, OwnerId::new("static"));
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

    /// A client that only sees its socket close cannot tell what to change.
    #[tokio::test]
    async fn a_dropped_client_is_told_why() {
        let router = axum::Router::new().route(
            "/",
            get(|upgrade: WebSocketUpgrade| async {
                upgrade.on_upgrade(|socket| async {
                    let why = "this client fell behind".to_owned();
                    end(socket.split().0, Some((close_code::AGAIN, &why))).await;
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/"))
            .await
            .unwrap();
        let ended = socket.next().await.unwrap().unwrap();
        server.abort();
        let tokio_tungstenite::tungstenite::Message::Close(Some(frame)) = ended else {
            panic!("no reason: {ended:?}");
        };
        assert_eq!(u16::from(frame.code), close_code::AGAIN);
        assert_eq!(frame.reason.as_str(), "this client fell behind");
    }

    /// The other Labby's reason is the only one there is.
    #[tokio::test]
    async fn a_client_dropped_by_a_linked_labby_is_told_why() {
        async fn serve(router: axum::Router) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await });
            format!("ws://{address}/")
        }
        let linked = axum::Router::new().route(
            "/",
            get(|upgrade: WebSocketUpgrade| async {
                upgrade.on_upgrade(|mut socket| async move {
                    let frame = CloseFrame {
                        code: close_code::AGAIN,
                        reason: "this client fell behind".into(),
                    };
                    drop(socket.send(Message::Close(Some(frame))).await);
                })
            }),
        );
        let linked = serve(linked).await;
        let relay = axum::Router::new().route(
            "/",
            get(move |upgrade: WebSocketUpgrade| async move {
                let (peer, _) = tokio_tungstenite::connect_async(linked).await.unwrap();
                upgrade.on_upgrade(|socket| async move {
                    peers::relay(socket, peer, std::future::pending()).await;
                })
            }),
        );
        let (mut socket, _) = tokio_tungstenite::connect_async(serve(relay).await)
            .await
            .unwrap();
        let ended = socket.next().await.unwrap().unwrap();
        let tokio_tungstenite::tungstenite::Message::Close(Some(frame)) = ended else {
            panic!("no reason: {ended:?}");
        };
        assert_eq!(u16::from(frame.code), close_code::AGAIN);
        assert_eq!(frame.reason.as_str(), "this client fell behind");
    }

    /// Its messages would wait in memory for as long as it stays connected.
    #[tokio::test]
    async fn a_client_that_does_not_read_loses_its_socket() {
        let (inbound, mut from_client) = tokio::sync::mpsc::channel(1);
        let (to_client, outbound) = tokio::sync::mpsc::channel::<String>(1);
        let connection = Connection {
            inbound,
            outbound: outbound.into(),
            dropped: Arc::default(),
        };
        let once = Arc::new(std::sync::Mutex::new(Some(connection)));
        let route = axum::routing::any(move |upgrade: WebSocketUpgrade| async move {
            let connection = once.lock().unwrap().take().unwrap();
            upgrade.on_upgrade(|socket| pump(socket, connection, std::future::pending()))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().route("/", route)).await
        });
        let (_silent, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let more = async { while to_client.send("x".repeat(1 << 20)).await.is_ok() {} };
        // Until the socket is full.
        tokio::time::timeout(std::time::Duration::from_secs(3), more)
            .await
            .unwrap_err();
        assert!(!to_client.is_closed());
        tokio::time::pause();
        tokio::time::sleep(std::time::Duration::from_mins(15)).await;
        assert!(to_client.is_closed());
        assert!(from_client.recv().await.is_none());
        server.abort();
    }
}
