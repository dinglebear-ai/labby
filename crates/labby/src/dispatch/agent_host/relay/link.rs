//! A joined machine's side of the relay: the connection it keeps to the main
//! Labby, the accounts it has on loan, and tunnels in both directions.
//!
//! Two loops run for as long as the machine is joined. One keeps a WebSocket
//! open, on which the main Labby says that something changed or that somebody
//! opens this machine's agent host. The other sends the state of the loans and
//! takes in what is shared. That one uses plain requests, so where a proxy
//! lets no WebSocket through, accounts can still be borrowed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::accounts::{
    Account, Accounts, Joined, LOAN_LASTS, LimitReport, NextAccount, Purpose,
};
use labby_agent_host::host::Connection;
use labby_agent_host::usage::UsageRow;
use labby_agent_host::{AccountId, AgentHostError, SecretValue};
use labby_runtime::backoff::jitter_delay;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, watch};
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _, http};
use tokio_util::sync::CancellationToken;

use super::breaker::{Breaker, Open, seconds, wait_after};
use super::{
    FromMachine, Heard, JoinAnswer, JoinRequest, KEY_MISSING, KEY_REFUSED, LimitAnswer,
    MAX_MESSAGE_BYTES, OpenHost, OpenUsage, OtherMachine, PATH, SyncAnswer, SyncRequest,
    TICKET_HEADER, ToMachine, UsageCopied, UsageCopy, invalid, pipe,
};
use crate::dispatch::agent_host::pulse::{self, Pulse, SILENT_FOR};
use crate::dispatch::agent_host::shared_settings::{Given, SharedSettings, readable};
use crate::dispatch::agent_host::{SERVICE, tool_error};
use crate::dispatch::error::ToolError;

/// How often the loans are renewed when nothing else happens.
const SYNC_EVERY: Duration = Duration::from_mins(5);
/// How long a borrowed login is used without asking again. The main Labby
/// says when it changes, so this only matters when that was missed.
const FRESH: Duration = Duration::from_mins(10);
/// A connection that held this long was a good one: the next try after it is
/// lost comes soon.
const STABLE: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const BORROW_TIMEOUT: Duration = Duration::from_secs(10);
const SYNC_TIMEOUT: Duration = Duration::from_secs(25);
/// The main Labby may have to ask Codex about several accounts.
const LIMIT_TIMEOUT: Duration = Duration::from_secs(50);
/// How long a limit is worth telling once the main Labby is back.
const LIMIT_MATTERS: Duration = Duration::from_hours(1);
/// More than any answer to a machine takes up.
const MAX_ANSWER_BYTES: usize = 4 << 20;
/// Turns sent in one go. Well below what a call may carry.
const USAGE_ROWS: usize = 200;
const CODE_MARK: &str = "#relay=";

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Why another Labby did not do what was asked.
#[derive(Debug)]
enum Failure {
    /// It cannot be reached, is too slow, or something between answered.
    Away {
        reason: String,
        retry_after: Option<Duration>,
        /// Whether one more try at once makes sense.
        at_once: bool,
    },
    /// It does not know this machine's key.
    KeyRefused,
    /// It answered no.
    Refused { kind: String, message: String },
}

fn away(reason: impl Into<String>) -> Failure {
    Failure::Away {
        reason: reason.into(),
        retry_after: None,
        at_once: false,
    }
}

/// Reaches other Labbys.
#[derive(Clone)]
pub(super) struct Network(reqwest::Client);

impl Network {
    pub(super) fn new() -> Result<Self, ToolError> {
        // A redirect would carry the relay key to another place.
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map(Self)
            .map_err(|error| ToolError::Sdk {
                sdk_kind: "service_unavailable".into(),
                message: format!("the relay's HTTP client could not start: {error}"),
            })
    }

    async fn post(
        &self,
        address: &str,
        path: &str,
        key: Option<&SecretValue>,
        body: &impl serde::Serialize,
        takes: Duration,
    ) -> Result<Value, Failure> {
        let mut request = self.0.post(format!("{address}{PATH}{path}")).json(body);
        if let Some(key) = key {
            request = request.bearer_auth(key.expose());
        }
        let asked = async {
            let mut response = request.send().await.map_err(unreached)?;
            let (status, headers) = (response.status(), response.headers().clone());
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(unreached)? {
                if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                    return Err(away("its answer is far too long to be a Labby's"));
                }
                body.extend_from_slice(&chunk);
            }
            read(status, &headers, &body)
        };
        tokio::time::timeout(takes, asked)
            .await
            .unwrap_or_else(|_| Err(away(too_slow(takes))))
    }

    async fn dial(
        &self,
        joined: &Joined,
        path: &str,
        ticket: Option<&str>,
        takes: Duration,
    ) -> Result<Socket, Failure> {
        let address = format!("{}{PATH}{path}", joined.url.replacen("http", "ws", 1));
        let unusable = |_| away("its address or this machine's key cannot be used");
        let mut request = address.into_client_request().map_err(|_| unusable(()))?;
        let mut key = http::HeaderValue::from_str(&format!("Bearer {}", joined.key.expose()))
            .map_err(|_| unusable(()))?;
        key.set_sensitive(true);
        request
            .headers_mut()
            .insert(http::header::AUTHORIZATION, key);
        if let Some(ticket) = ticket {
            let ticket = http::HeaderValue::from_str(ticket).map_err(|_| unusable(()))?;
            request.headers_mut().insert(TICKET_HEADER, ticket);
        } else if path == "/connect" && !joined.accounts_only {
            request.headers_mut().insert(
                super::CODEX_SIGN_IN_HEADER,
                http::HeaderValue::from_static("1"),
            );
        }
        let mut config = tungstenite::protocol::WebSocketConfig::default();
        config.max_message_size = Some(MAX_MESSAGE_BYTES);
        config.max_frame_size = Some(MAX_MESSAGE_BYTES);
        let connecting = tokio_tungstenite::connect_async_with_config(request, Some(config), false);
        match tokio::time::timeout(takes, connecting).await {
            Err(_) => Err(away(too_slow(takes))),
            Ok(Ok((socket, _))) => Ok(socket),
            Ok(Err(tungstenite::Error::Http(response))) => {
                let body = response.body().as_deref().unwrap_or_default();
                match read(response.status(), response.headers(), body) {
                    Ok(_) => Err(away(
                        "it does not take WebSocket connections; a proxy in front of it may not pass them on",
                    )),
                    Err(failure) => Err(failure),
                }
            }
            Ok(Err(error)) => Err(away(format!("no connection could be made ({error})"))),
        }
    }

    /// Hand in a join code.
    pub(super) async fn join(
        &self,
        address: &str,
        request: &JoinRequest,
    ) -> Result<JoinAnswer, ToolError> {
        let failed = |kind: &str, message: String| ToolError::Sdk {
            sdk_kind: kind.into(),
            message,
        };
        match self.post(address, "/join", None, request, SYNC_TIMEOUT).await {
            Ok(answer) => serde_json::from_value(answer).map_err(|_| {
                failed(
                    "upstream_error",
                    format!("{address} did not answer as a Labby's relay does; check the address, and that both Labbys are up to date"),
                )
            }),
            Err(Failure::Away { reason, .. }) => Err(failed(
                "service_unavailable",
                format!("the Labby at {address} could not be joined: {reason}. The code still works until it runs out, so try again"),
            )),
            Err(Failure::KeyRefused) => Err(failed("upstream_error", format!("{address} refused the join request"))),
            Err(Failure::Refused { kind, message }) => Err(failed(&kind, message)),
        }
    }
}

fn too_slow(takes: Duration) -> String {
    format!("it did not answer within {} seconds", takes.as_secs())
}

/// Why no answer came. The address is left out: it is in the log's own field.
fn unreached(error: reqwest::Error) -> Failure {
    let error = error.without_url();
    let mut cause: &dyn std::error::Error = &error;
    while let Some(deeper) = cause.source() {
        cause = deeper;
    }
    let reason = if error.is_timeout() {
        "it did not answer in time".to_owned()
    } else if error.is_connect() {
        format!("no connection could be made ({cause})")
    } else {
        format!("the connection broke ({cause})")
    };
    Failure::Away {
        reason,
        retry_after: None,
        at_once: !error.is_timeout(),
    }
}

/// Tell a Labby's own answer from one of something between.
fn read(
    status: http::StatusCode,
    headers: &http::HeaderMap,
    body: &[u8],
) -> Result<Value, Failure> {
    let answer: Option<Value> = serde_json::from_slice(body).ok();
    if status.is_success() {
        return answer.ok_or_else(|| {
            away("something answered that is not a Labby; check the address and any proxy or sign-in page in front of it")
        });
    }
    let said = |name: &str| {
        let said = answer.as_ref()?.get(name)?.as_str()?;
        Some(
            said.chars()
                .filter(|c| !c.is_control())
                .take(500)
                .collect::<String>(),
        )
    };
    let kind = said("kind");
    if kind.as_deref() == Some(KEY_REFUSED) {
        return Err(Failure::KeyRefused);
    }
    if kind.as_deref() == Some(KEY_MISSING) {
        return Err(away(
            "this machine's key did not arrive there; something in between, such as a proxy, takes the Authorization header out or puts its own in",
        ));
    }
    let code = status.as_u16();
    if status.is_server_error() || status == http::StatusCode::TOO_MANY_REQUESTS {
        let retry_after = headers
            .get(http::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()?.trim().parse().ok())
            .map(Duration::from_secs);
        let message = said("message").map_or_else(String::new, |message| format!(": {message}"));
        return Err(Failure::Away {
            reason: format!("it answered with an error (HTTP {code}{message})"),
            retry_after,
            at_once: retry_after.is_none() && status == http::StatusCode::BAD_GATEWAY,
        });
    }
    if let (Some(kind), Some(message)) = (kind, said("message")) {
        return Err(Failure::Refused { kind, message });
    }
    Err(away(if status.is_redirection() {
        format!("its address sends elsewhere (HTTP {code}); join it at the address it sends to")
    } else {
        format!(
            "HTTP {code} came back, and not from a Labby's relay; it may be too old, or something in front of it refuses"
        )
    }))
}

/// An account this machine has on loan.
struct Held {
    label: String,
    /// The login, for Claude. Only ever in memory.
    token: Option<SecretValue>,
    /// Until when agents may start with it without hearing from its Labby.
    expires_at: jiff::Timestamp,
    /// When the main Labby last gave it.
    given: Instant,
    /// When an agent of a chat last started with it. `None` while it is here
    /// only for an agent to say what it offers.
    used: Option<Instant>,
}

impl Held {
    fn is_valid(&self) -> bool {
        self.expires_at > jiff::Timestamp::now()
    }

    fn lasts(&self) -> bool {
        self.is_valid() && self.used.unwrap_or(self.given).elapsed() < LOAN_LASTS
    }
}

enum Phase {
    Connecting,
    Connected,
    Waiting { reason: String, retry_at: Instant },
    Ended { reason: String },
}

/// Why the main Labby did not get what turns used.
enum NotSent {
    /// It may take the same later.
    Later(String),
    /// It never takes these as they are.
    Refused(String),
}

struct State {
    phase: Phase,
    since: jiff::Timestamp,
    /// Tries since the last good connection.
    tries: u32,
    calls: Breaker,
    accounts: HashMap<AccountId, (String, Breaker)>,
    held: HashMap<AccountId, Held>,
    /// Limits that could not be told yet, and when each was reached.
    limits: Vec<(LimitReport, Instant)>,
    machines: Vec<OtherMachine>,
    synced_at: Option<jiff::Timestamp>,
    /// When the main Labby last had all token use, and why it has not now.
    usage_copied_at: Option<jiff::Timestamp>,
    usage_problem: Option<String>,
    settings: Settings,
}

/// What came of the main Labby's settings here.
#[derive(Clone, Default)]
struct Settings {
    taken_at: Option<jiff::Timestamp>,
    problem: Option<String>,
    /// What this Labby uses only from its next start.
    at_restart: std::collections::BTreeSet<&'static str>,
}

/// One owner's connection to the Labby they joined.
pub(super) struct Link {
    joined: Joined,
    accounts: Arc<Accounts>,
    network: Network,
    open_host: OpenHost,
    open_usage: OpenUsage,
    settings: SharedSettings,
    state: Mutex<State>,
    cancel: CancellationToken,
    /// Send the state of the loans now.
    sync_now: Notify,
    /// The main Labby answers, so send it what turns used.
    copy_now: Notify,
    /// Connect again now.
    connect_now: Notify,
    /// Whether the first exchange is over, well or not.
    first: watch::Sender<bool>,
}

/// Why a call was not answered.
enum Unanswered {
    Away(Open),
    Ended(String),
    Refused { kind: String, message: String },
}

impl Link {
    pub(super) fn start(
        joined: Joined,
        accounts: Arc<Accounts>,
        network: Network,
        open_host: OpenHost,
        open_usage: OpenUsage,
        settings: SharedSettings,
    ) -> Arc<Self> {
        let phase = match &joined.ended {
            Some(reason) => Phase::Ended {
                reason: reason.clone(),
            },
            None => Phase::Connecting,
        };
        let link = Arc::new(Self {
            state: Mutex::new(State {
                phase,
                since: jiff::Timestamp::now(),
                tries: 0,
                calls: Breaker::default(),
                accounts: HashMap::new(),
                held: HashMap::new(),
                limits: Vec::new(),
                machines: Vec::new(),
                synced_at: None,
                usage_copied_at: None,
                usage_problem: None,
                settings: Settings::default(),
            }),
            accounts,
            network,
            open_host,
            open_usage,
            settings,
            cancel: CancellationToken::new(),
            sync_now: Notify::new(),
            copy_now: Notify::new(),
            connect_now: Notify::new(),
            first: watch::channel(joined.ended.is_some()).0,
            joined,
        });
        if link.joined.ended.is_none() {
            let (connecting, syncing) = (Arc::clone(&link), Arc::clone(&link));
            let (stop, stopped) = (link.cancel.clone(), link.cancel.clone());
            tokio::spawn(stop.run_until_cancelled_owned(connecting.keep_connected()));
            tokio::spawn(stopped.run_until_cancelled_owned(syncing.keep_synced()));
            let copying = Arc::clone(&link);
            let stop = link.cancel.clone();
            tokio::spawn(stop.run_until_cancelled_owned(copying.keep_usage_copied()));
        } else {
            // Labby can have stopped, or the disk failed, before that was done.
            let (ended, stop) = (Arc::clone(&link), link.cancel.clone());
            tokio::spawn(stop.run_until_cancelled_owned(async move { ended.drop_rules().await }));
        }
        link
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(&self, phase: Phase) {
        let mut state = self.state();
        // Nothing follows on an end.
        if !matches!(state.phase, Phase::Ended { .. }) {
            state.phase = phase;
            state.since = jiff::Timestamp::now();
        }
    }

    /// Stop both loops and all tunnels.
    pub(super) fn close(&self) {
        self.cancel.cancel();
    }

    /// Wait until the first exchange is over, or `most`.
    pub(super) async fn settled(&self, most: Duration) {
        let mut first = self.first.subscribe();
        drop(tokio::time::timeout(most, first.wait_for(|over| *over)).await);
    }

    /// Try everything again at once.
    pub(super) async fn retry_now(&self) {
        {
            let mut state = self.state();
            state.calls.retry_now();
            for (_, breaker) in state.accounts.values_mut() {
                breaker.retry_now();
            }
        }
        self.first.send_replace(self.joined.ended.is_some());
        self.connect_now.notify_one();
        self.sync_now.notify_one();
        self.settled(Duration::from_secs(8)).await;
    }

    /// What a person sees of this connection.
    pub(super) fn view(&self) -> Value {
        let now = Instant::now();
        let state = self.state();
        let (name, reason, retry_in) = match &state.phase {
            Phase::Connecting => ("connecting", None, None),
            Phase::Connected => ("connected", None, None),
            Phase::Waiting { reason, retry_at } => {
                let wait = retry_at.saturating_duration_since(now);
                ("waiting", Some(reason.as_str()), Some(seconds(wait)))
            }
            Phase::Ended { reason } => ("ended", Some(reason.as_str()), None),
        };
        let paused: Vec<_> = state
            .accounts
            .iter()
            .filter_map(|(id, (label, breaker))| {
                let mut view = breaker.view(now);
                if view["state"] == "closed" {
                    return None;
                }
                view["account_id"] = json!(id);
                view["label"] = json!(label);
                Some(view)
            })
            .collect();
        let held: Vec<_> = state
            .held
            .iter()
            .filter(|(_, held)| held.is_valid())
            .map(|(id, held)| json!({"account_id": id, "label": held.label, "expires_at": held.expires_at}))
            .collect();
        json!({
            "labby": self.joined.labby_name,
            "url": self.joined.url,
            "machine": self.joined.machine,
            "accounts_only": self.joined.accounts_only,
            "state": name,
            "since": state.since,
            "reason": reason,
            "retry_in_seconds": retry_in,
            "tries": state.tries,
            "calls": state.calls.view(now),
            "paused_accounts": paused,
            "loans": held,
            "machines": state.machines,
            "synced_at": state.synced_at,
            "usage": { "copied_at": state.usage_copied_at, "problem": state.usage_problem },
            "settings": {
                "taken_at": state.settings.taken_at,
                "problem": state.settings.problem,
                "needs_restart": state.settings.at_restart,
            },
        })
    }

    // The connection.

    async fn keep_connected(self: Arc<Self>) {
        loop {
            self.enter(Phase::Connecting);
            let mut up = None;
            let (reason, asked) = match self.connection(&mut up).await {
                Failure::KeyRefused => return self.end().await,
                Failure::Refused { message, .. } => (message, None),
                Failure::Away {
                    reason,
                    retry_after,
                    ..
                } => (reason, retry_after),
            };
            let tries = {
                let mut state = self.state();
                if up.is_some_and(|up: Instant| up.elapsed() >= STABLE) {
                    state.tries = 0;
                }
                state.tries += 1;
                state.tries
            };
            let wait = wait_after(tries, asked);
            tracing::warn!(
                service = SERVICE,
                event = if up.is_some() { "relay.lost" } else { "relay.connect" },
                labby = %self.joined.labby_name,
                machine = %self.joined.machine,
                reason = %reason,
                tries,
                retry_in_ms = wait.as_millis(),
                "not connected to the Labby this machine joined"
            );
            self.enter(Phase::Waiting {
                reason,
                retry_at: Instant::now() + wait,
            });
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.connect_now.notified() => {}
            }
        }
    }

    /// Connect and stay so. Returns why it ended.
    async fn connection(self: &Arc<Self>, up: &mut Option<Instant>) -> Failure {
        let dialled = self
            .network
            .dial(&self.joined, "/connect", None, CONNECT_TIMEOUT);
        let mut socket = match dialled.await {
            Ok(socket) => socket,
            Err(failure) => return failure,
        };
        *up = Some(Instant::now());
        self.state().calls.reached();
        self.enter(Phase::Connected);
        tracing::info!(
            service = SERVICE,
            event = "relay.connected",
            labby = %self.joined.labby_name,
            machine = %self.joined.machine,
            "connected to the Labby this machine joined"
        );
        // What changed while it was away was not told.
        self.sync_now.notify_one();
        let (tell, mut to_tell) = mpsc::channel::<FromMachine>(16);
        let mut silent_since = tokio::time::Instant::now();
        loop {
            tokio::select! {
                message = socket.next() => {
                    silent_since = tokio::time::Instant::now();
                    match message {
                        Some(Ok(tungstenite::Message::Text(text))) => self.told(text.as_str(), &tell),
                        Some(Ok(tungstenite::Message::Close(_))) | None => return away("it closed the connection"),
                        Some(Ok(_)) => {}
                        Some(Err(error)) => return away(format!("the connection broke ({error})")),
                    }
                }
                Some(answer) = to_tell.recv() => {
                    let text = serde_json::to_string(&answer).unwrap_or_default();
                    if let Err(error) = socket.send(tungstenite::Message::Text(text.into())).await {
                        return away(format!("the connection broke ({error})"));
                    }
                }
                () = tokio::time::sleep_until(silent_since + SILENT_FOR) => {
                    return away(format!("it said nothing for {} seconds", SILENT_FOR.as_secs()));
                }
            }
        }
    }

    fn told(self: &Arc<Self>, text: &str, tell: &mpsc::Sender<FromMachine>) {
        let (ticket, codex) = match serde_json::from_str(text) {
            Ok(ToMachine::Changed) => {
                self.sync_now.notify_one();
                return;
            }
            Ok(ToMachine::Open { ticket }) => (ticket, None),
            Ok(ToMachine::Codex {
                ticket,
                account,
                operation,
            }) => (ticket, Some((account, operation))),
            // A newer Labby may say more than this one knows.
            Err(_) => {
                tracing::debug!(
                    service = SERVICE,
                    labby = %self.joined.labby_name,
                    "the relay said something this Labby does not know"
                );
                return;
            }
        };
        let (link, tell) = (Arc::clone(self), tell.clone());
        let cancel = self.cancel.clone();
        tokio::spawn(cancel.run_until_cancelled_owned(async move {
            if let Err(reason) = link.dial_back(&ticket, codex).await {
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.open",
                    outcome = "refused",
                    labby = %link.joined.labby_name,
                    reason = %reason,
                    "this machine's agent host was not opened through the relay"
                );
                tell.send(FromMachine::Refused { ticket, reason })
                    .await
                    .ok();
            }
        }));
    }

    /// Open this machine's agent host for whoever holds `ticket`, and carry
    /// the tunnel until it ends.
    async fn dial_back(
        &self,
        ticket: &str,
        codex: Option<(AccountId, super::CodexOperation)>,
    ) -> Result<(), String> {
        if self.joined.accounts_only {
            return Err("it joined to borrow accounts only, so nobody opens its chats. To allow it, join again there with `labby auth account relay join --open-chats`".into());
        }
        if let Some((account, operation)) = codex {
            let mut socket = self.tunnel(ticket).await?;
            let result: super::CodexReply = self
                .codex(account, operation)
                .await
                .map_err(|e| (e.kind().to_owned(), e.to_string()));
            let text =
                serde_json::to_string(&result).map_err(|_| "could not encode sign-in status")?;
            socket
                .send(tungstenite::Message::Text(text.into()))
                .await
                .map_err(|_| "the sign-in connection closed")?;
            return Ok(());
        }
        let host = (self.open_host)(self.joined.owner.clone());
        let host = host.await.map_err(|error| error.to_string())?;
        let socket = self.tunnel(ticket).await?;
        tracing::info!(
            service = SERVICE,
            event = "relay.open",
            outcome = "opened",
            labby = %self.joined.labby_name,
            "this machine's agent host was opened through the relay"
        );
        carry(socket, host).await;
        Ok(())
    }

    async fn tunnel(&self, ticket: &str) -> Result<Socket, String> {
        self.network
            .dial(&self.joined, "/tunnel", Some(ticket), CONNECT_TIMEOUT)
            .await
            .map_err(|failure| match failure {
                Failure::Away { reason, .. }
                | Failure::Refused {
                    message: reason, ..
                } => {
                    format!("it could not connect back: {reason}")
                }
                Failure::KeyRefused => "its relay key was refused".into(),
            })
    }

    async fn codex(
        &self,
        id: AccountId,
        operation: super::CodexOperation,
    ) -> Result<Value, ToolError> {
        use super::{CodexOperation, to_json};
        use labby_agent_host::{ProviderKind, accounts::SignInFor};
        let owner = &self.joined.owner;
        let accounts = self
            .accounts
            .list(owner, Some(ProviderKind::Codex))
            .await
            .map_err(tool_error)?;
        if !accounts.iter().any(|a| {
            a.id == id
                && a.borrowed
                    .as_ref()
                    .is_some_and(|b| !b.withdrawn && b.labby == self.joined.labby)
        }) {
            return Err(invalid(
                "account_id",
                "this machine has no such borrowed Codex account",
            ));
        }
        match operation {
            CodexOperation::Check => {
                to_json(self.accounts.check(owner, &id).await.map_err(tool_error)?)
            }
            CodexOperation::Start => to_json(
                self.accounts
                    .sign_in(owner, SignInFor::Existing(id))
                    .await
                    .map_err(tool_error)?,
            ),
            CodexOperation::Finish(ref sign_in) | CodexOperation::Cancel(ref sign_in)
                if !self.accounts.signing_in_to(owner, &id, sign_in) =>
            {
                Err(invalid(
                    "sign_in_id",
                    "this sign-in is over or belongs to another account",
                ))
            }
            CodexOperation::Finish(sign_in) => to_json(
                self.accounts
                    .finish_sign_in(owner, &sign_in, None)
                    .await
                    .map_err(tool_error)?,
            ),
            CodexOperation::Cancel(sign_in) => {
                self.accounts.cancel_sign_in(owner, &sign_in);
                Ok(json!({"cancelled":true}))
            }
        }
    }

    /// Whether `machine` can be opened through the Labby this one joined.
    pub(super) fn knows(&self, machine: &str) -> bool {
        machine == self.joined.labby_name
            || self
                .state()
                .machines
                .iter()
                .any(|other| other.name == machine)
    }

    /// The agent host of `machine`, through the Labby this one joined.
    pub(super) async fn open(&self, machine: &str) -> Result<Connection, ToolError> {
        // The main Labby comes first in its list, and may have a new name.
        let first = self.state().machines.first().map(|main| main.name.clone());
        let target = first.filter(|_| machine == self.joined.labby_name);
        let path = format!("/hosts/{}", target.as_deref().unwrap_or(machine));
        // It gives the other machine ten seconds itself.
        let dialled = self.network.dial(
            &self.joined,
            &path,
            None,
            CONNECT_TIMEOUT + Duration::from_secs(5),
        );
        let socket = match dialled.await {
            Ok(socket) => socket,
            Err(Failure::Refused { kind, message }) => {
                return Err(ToolError::Sdk {
                    sdk_kind: kind,
                    message,
                });
            }
            Err(Failure::Away { reason, .. }) => {
                return Err(ToolError::Sdk {
                    sdk_kind: "agent_host_peer_unreachable".into(),
                    message: format!(
                        "`{machine}` is reached through {}, which did not open it: {reason}",
                        self.joined.labby_name
                    ),
                });
            }
            Err(Failure::KeyRefused) => {
                self.end().await;
                return Err(tool_error(AgentHostError::Unavailable(self.why_ended())));
            }
        };
        let (ours, theirs) = pipe();
        tokio::spawn(
            self.cancel
                .clone()
                .run_until_cancelled_owned(carry(socket, theirs)),
        );
        Ok(ours)
    }

    /// Forget the approval rules of the main Labby. A failure is in the log, and
    /// it is tried again when Labby starts.
    async fn drop_rules(&self) {
        let held = self.settings.hold().await;
        drop(
            self.settings
                .take_rules(&self.joined.owner, None, &held)
                .await,
        );
    }

    /// The main Labby does not know this machine any more.
    async fn end(&self) {
        let why = self.why_ended();
        match self
            .accounts
            .end_joined(&self.joined.owner, &self.joined.key, &why)
            .await
        {
            // The machine joined again with another key, so this link is old.
            Ok(false) => {}
            Ok(true) => {
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.ended",
                    labby = %self.joined.labby_name,
                    machine = %self.joined.machine,
                    reason = %why,
                    "the Labby this machine joined does not take it any more; its accounts are withdrawn"
                );
                self.drop_rules().await;
            }
            Err(error) => tracing::error!(
                service = SERVICE,
                event = "relay.ended",
                kind = error.kind(),
                reason = %error,
                "that this machine's link ended could not be kept"
            ),
        }
        self.settings.say_followed(&self.accounts).await;
        self.enter(Phase::Ended { reason: why });
        {
            let mut state = self.state();
            state.held.clear();
            state.machines.clear();
        }
        self.first.send_replace(true);
        self.close();
    }

    fn why_ended(&self) -> String {
        format!(
            "{} does not know this machine any more. Make a new code there with agent_host.relay.invite and join again",
            self.joined.labby_name
        )
    }

    // Calls.

    /// Ask the main Labby, unless it failed just now.
    async fn call(
        &self,
        action: &str,
        params: &Value,
        takes: Duration,
    ) -> Result<Value, Unanswered> {
        if let Phase::Ended { reason } = &self.state().phase {
            return Err(Unanswered::Ended(reason.clone()));
        }
        let began = Instant::now();
        self.state()
            .calls
            .check(began, takes)
            .map_err(Unanswered::Away)?;
        let body = json!({ "action": action, "params": params });
        let mut again = true;
        let failure = loop {
            let left = takes.saturating_sub(began.elapsed());
            let key = Some(&self.joined.key);
            let asked = self
                .network
                .post(&self.joined.url, "/call", key, &body, left);
            match asked.await {
                // All calls can be made twice. A short break in the network
                // is then nothing a person hears of.
                Err(Failure::Away { at_once: true, .. })
                    if std::mem::take(&mut again) && began.elapsed() < takes / 2 =>
                {
                    let seed = u64::from(uuid::Uuid::new_v4().as_fields().0);
                    tokio::time::sleep(jitter_delay(Duration::from_millis(300), seed)).await;
                }
                Ok(answer) => {
                    self.answered();
                    return Ok(answer);
                }
                Err(failure) => break failure,
            }
        };
        match failure {
            Failure::KeyRefused => {
                self.end().await;
                Err(Unanswered::Ended(self.why_ended()))
            }
            Failure::Refused { kind, message } => {
                self.answered();
                Err(Unanswered::Refused { kind, message })
            }
            Failure::Away {
                reason,
                retry_after,
                ..
            } => {
                let retry_in =
                    self.state()
                        .calls
                        .failed(Instant::now(), reason.clone(), retry_after);
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.call",
                    outcome = "failed",
                    labby = %self.joined.labby_name,
                    action,
                    reason = %reason,
                    elapsed_ms = began.elapsed().as_millis(),
                    retry_in_ms = retry_in.as_millis(),
                    "the Labby this machine joined did not answer; it is left alone for a while"
                );
                Err(Unanswered::Away(Open { reason, retry_in }))
            }
        }
    }

    fn answered(&self) {
        if self.state().calls.succeeded() {
            tracing::info!(
                service = SERVICE,
                event = "relay.call",
                outcome = "recovered",
                labby = %self.joined.labby_name,
                "the Labby this machine joined answers again"
            );
        }
    }

    // Loans.

    /// The login of a borrowed Claude account, for an agent that starts now.
    pub(super) async fn borrow(
        &self,
        account: &Account,
        purpose: Purpose,
    ) -> labby_agent_host::Result<SecretValue> {
        let now = Instant::now();
        let paused = {
            let mut state = self.state();
            let connected = matches!(state.phase, Phase::Connected);
            let mut held = state.held.get_mut(&account.id);
            // Now, so that a look that ends meanwhile does not give it back.
            if purpose == Purpose::Chat
                && let Some(held) = &mut held
            {
                held.used = Some(now);
            }
            if let Some(held) = held
                && let Some(token) = held.token.clone()
                && connected
                && held.is_valid()
                && now.duration_since(held.given) < FRESH
            {
                return Ok(token);
            }
            state
                .accounts
                .get_mut(&account.id)
                .and_then(|(_, breaker)| breaker.check(now, BORROW_TIMEOUT).err())
        };
        let params = json!({ "account_id": account.id });
        let asked = match paused {
            Some(open) => Err(Unanswered::Away(open)),
            None => self.call("borrow", &params, BORROW_TIMEOUT).await,
        };
        let why = match asked {
            Ok(answer) => match serde_json::from_value::<Loan>(answer) {
                Ok(loan) => return Ok(self.lent(account, purpose, loan).await),
                Err(_) => {
                    "it sent a loan this Labby cannot read; update the older of the two".to_owned()
                }
            },
            Err(Unanswered::Ended(reason)) => return Err(AgentHostError::Unavailable(reason)),
            Err(Unanswered::Refused { kind, .. })
                if matches!(kind.as_str(), "not_found" | "forbidden") =>
            {
                self.state().held.remove(&account.id);
                // Its list here is old.
                self.sync_now.notify_one();
                return Err(AgentHostError::Unavailable(format!(
                    "{} does not share `{}` with this machine any more. Share it again there, or pick another account here",
                    self.joined.labby_name, account.label
                )));
            }
            Err(Unanswered::Refused { message, .. }) => {
                let mut state = self.state();
                let (_, breaker) = state
                    .accounts
                    .entry(account.id.clone())
                    .or_insert_with(|| (account.label.clone(), Breaker::default()));
                let wait = breaker.failed(Instant::now(), message.clone(), None);
                format!(
                    "{message}. It is asked again in {} seconds at the earliest",
                    seconds(wait)
                )
            }
            Err(Unanswered::Away(Open { reason, retry_in })) => {
                format!("{reason}. The next try is in {} seconds", seconds(retry_in))
            }
        };
        self.earlier_loan(account, &why)
    }

    async fn lent(&self, account: &Account, purpose: Purpose, loan: Loan) -> SecretValue {
        // Before an agent starts with it.
        let known = self
            .accounts
            .borrowed_login(&account.id, &loan.version)
            .await;
        if let Err(error) = known {
            tracing::warn!(
                service = SERVICE,
                event = "relay.borrow",
                account = %account.label,
                kind = error.kind(),
                reason = %error,
                "which login was borrowed could not be kept; an older chat's limit may count against it"
            );
        }
        let now = Instant::now();
        // By this machine's clock, which may not agree with the other's.
        let expires_at = lasts_until();
        let mut state = self.state();
        if state.accounts.remove(&account.id).is_some() {
            tracing::info!(
                service = SERVICE,
                event = "relay.borrow",
                outcome = "recovered",
                account = %account.label,
                "a borrowed account can be used again"
            );
        }
        let before = state.held.get(&account.id);
        let renewed = before.is_some();
        let used = match purpose {
            Purpose::Chat => Some(now),
            Purpose::Look => before.and_then(|held| held.used),
        };
        state.held.insert(
            account.id.clone(),
            Held {
                label: account.label.clone(),
                token: Some(loan.token.clone()),
                expires_at,
                given: now,
                used,
            },
        );
        drop(state);
        tracing::info!(
            service = SERVICE,
            event = if renewed { "relay.refresh" } else { "relay.borrow" },
            outcome = "borrowed",
            labby = %self.joined.labby_name,
            machine = %self.joined.machine,
            account = %account.label,
            expires_at = %expires_at,
            "an account was borrowed"
        );
        loan.token
    }

    /// The login from before, while its loan lasts. Else why there is none.
    fn earlier_loan(&self, account: &Account, why: &str) -> labby_agent_host::Result<SecretValue> {
        let earlier = self
            .state()
            .held
            .get(&account.id)
            .filter(|held| held.is_valid())
            .and_then(|held| held.token.clone());
        let outcome = if earlier.is_some() {
            "used_earlier_loan"
        } else {
            "failed"
        };
        tracing::warn!(
            service = SERVICE,
            event = "relay.borrow",
            outcome,
            labby = %self.joined.labby_name,
            machine = %self.joined.machine,
            account = %account.label,
            reason = %why,
            "a borrowed account could not be asked for"
        );
        earlier.ok_or_else(|| {
            AgentHostError::Unavailable(format!(
                "`{}` is borrowed from {}, which cannot lend it now: {why}. Until then this machine's own accounts still work",
                account.label, self.joined.labby_name
            ))
        })
    }

    /// An agent has said what it offers under `account`: give the login back,
    /// unless a chat uses it too.
    pub(super) fn look_over(&self, account: &AccountId) {
        let mut state = self.state();
        let held = state.held.get(account);
        if held.is_some_and(|held| held.used.is_none()) {
            state.held.remove(account);
            self.sync_now.notify_one();
        }
    }

    /// Whether the main Labby answers now.
    pub(super) fn answers(&self) -> bool {
        let state = self.state();
        matches!(state.phase, Phase::Connected) && state.calls.is_well()
    }

    /// An agent starts under a borrowed Codex account, signed in here.
    pub(super) fn using(&self, account: &Account) {
        let now = Instant::now();
        let expires_at = lasts_until();
        let new = self
            .state()
            .held
            .insert(
                account.id.clone(),
                Held {
                    label: account.label.clone(),
                    token: None,
                    expires_at,
                    given: now,
                    used: Some(now),
                },
            )
            .is_none();
        if new {
            tracing::info!(
                service = SERVICE,
                event = "relay.borrow",
                outcome = "borrowed",
                labby = %self.joined.labby_name,
                machine = %self.joined.machine,
                account = %account.label,
                reason = "Codex signs in on this machine by itself",
                "an account was borrowed"
            );
            self.sync_now.notify_one();
        }
    }

    /// Which account of its shared pool to go on under after `account`
    /// reached its limit. See [`super::Lender::at_limit`].
    pub(super) async fn at_limit(
        &self,
        account: &AccountId,
        usable: Vec<AccountId>,
    ) -> labby_agent_host::Result<Option<NextAccount>> {
        let at = Instant::now();
        let heard = self.accounts.heard_here(account).await?;
        let report = LimitReport {
            account_id: account.clone(),
            login: heard.map(|(login, _)| login).unwrap_or_default(),
            ago_seconds: 0,
            usable,
        };
        let why = match self.tell_limit(report.clone(), at).await {
            Ok(next) => {
                if next.as_ref().and_then(|next| next.next.as_ref()) == Some(account) {
                    // It was signed in to again there, so the login here is old.
                    self.state().held.remove(account);
                }
                // Its new active account, and what was used up, show there.
                self.sync_now.notify_one();
                return Ok(next);
            }
            Err(Unanswered::Refused { kind, message }) => {
                self.sync_now.notify_one();
                if kind == "not_found" {
                    return Ok(None);
                }
                message
            }
            Err(Unanswered::Ended(reason)) => reason,
            Err(Unanswered::Away(open)) => {
                let mut state = self.state();
                state.limits.retain(|(old, _)| old.account_id != *account);
                state.limits.push((report, at));
                open.reason
            }
        };
        Err(AgentHostError::Unavailable(format!(
            "{} could not say which account comes next: {why}",
            self.joined.labby_name
        )))
    }

    /// This machine's name for `account`, for a log.
    async fn label(&self, account: &AccountId) -> String {
        self.accounts.label_of(&self.joined.owner, account).await
    }

    async fn tell_limit(
        &self,
        mut report: LimitReport,
        at: Instant,
    ) -> Result<Option<NextAccount>, Unanswered> {
        report.ago_seconds = at.elapsed().as_secs();
        let params = serde_json::to_value(&report).unwrap_or_default();
        let answer = self.call("limit", &params, LIMIT_TIMEOUT).await?;
        let answer: LimitAnswer =
            serde_json::from_value(answer).map_err(|_| Unanswered::Refused {
                kind: "upstream_error".into(),
                message: "it sent an answer this Labby cannot read; update the older of the two"
                    .into(),
            })?;
        let next = answer.0.as_ref().and_then(|next| next.next.as_ref());
        let next = match next {
            Some(next) => Some(self.label(next).await),
            None => None,
        };
        let account = self.label(&report.account_id).await;
        tracing::info!(
            service = SERVICE,
            event = "relay.switch",
            labby = %self.joined.labby_name,
            machine = %self.joined.machine,
            account,
            switches = answer.0.is_some(),
            next,
            reason = "the account reached its limit",
            "the Labby this machine joined said which account comes next"
        );
        Ok(answer.0)
    }

    // The state of the loans.

    async fn keep_synced(self: Arc<Self>) {
        loop {
            let wait = match self.sync().await {
                Ok(()) => {
                    self.copy_now.notify_one();
                    let seed = u64::from(uuid::Uuid::new_v4().as_fields().0);
                    jitter_delay(SYNC_EVERY, seed)
                }
                Err(Unanswered::Ended(_)) => return,
                Err(Unanswered::Away(open)) => open.retry_in,
                Err(Unanswered::Refused { kind, message }) => {
                    tracing::warn!(
                        service = SERVICE,
                        event = "relay.refresh",
                        outcome = "refused",
                        labby = %self.joined.labby_name,
                        kind,
                        reason = %message,
                        "the shared accounts could not be brought up to date"
                    );
                    SYNC_EVERY
                }
            };
            self.first.send_replace(true);
            tokio::select! {
                () = tokio::time::sleep(wait.max(Duration::from_millis(200))) => {}
                () = self.sync_now.notified() => {}
            }
        }
    }

    async fn sync(&self) -> Result<(), Unanswered> {
        let waiting = std::mem::take(&mut self.state().limits);
        let mut waiting = waiting
            .into_iter()
            .filter(|(_, at)| at.elapsed() < LIMIT_MATTERS)
            .collect::<std::collections::VecDeque<_>>();
        while let Some((report, at)) = waiting.pop_front() {
            // What it answers now is for a chat that went on already.
            match self.tell_limit(report.clone(), at).await {
                Ok(_) | Err(Unanswered::Refused { .. }) => {}
                Err(gone) => {
                    waiting.push_front((report, at));
                    self.state().limits.extend(waiting);
                    return Err(gone);
                }
            }
        }
        let held: Vec<AccountId> = {
            let mut state = self.state();
            state.held.retain(|_, held| held.lasts());
            state.held.keys().cloned().collect()
        };
        let mut heard = Vec::new();
        for account_id in &held {
            if let Ok(Some((version, windows))) = self.accounts.heard_here(account_id).await
                && !windows.is_empty()
            {
                heard.push(Heard {
                    account_id: account_id.clone(),
                    version,
                    windows,
                });
            }
        }
        let request = SyncRequest {
            held: held.clone(),
            heard,
        };
        let params = serde_json::to_value(&request).unwrap_or_default();
        let answer = self.call("sync", &params, SYNC_TIMEOUT).await?;
        let unread = |what: String| Unanswered::Refused {
            kind: "upstream_error".into(),
            message: what,
        };
        let answer: SyncAnswer = serde_json::from_value(answer).map_err(|error| {
            unread(format!(
                "it sent a list this Labby cannot read ({error}); update the older of the two"
            ))
        })?;
        let shared: std::collections::HashSet<AccountId> = answer
            .catalog
            .accounts
            .iter()
            .map(|account| account.id.clone())
            .collect();
        let changes = self
            .accounts
            .mirror(&self.joined, answer.catalog)
            .await
            .map_err(|error| unread(format!("this machine could not keep the list: {error}")))?;
        {
            let mut state = self.state();
            for id in held {
                if let Some(loan) = state.held.get_mut(&id) {
                    loan.expires_at = lasts_until();
                }
            }
            state.held.retain(|id, _| shared.contains(id));
            state.accounts.retain(|id, _| shared.contains(id));
            for id in &changes.new_login {
                // Asked for again when an agent next starts, also when the
                // old login was what did not work.
                state.held.remove(id);
                state.accounts.remove(id);
            }
            state.machines = answer.machines;
            state.synced_at = Some(jiff::Timestamp::now());
        }
        let log = |event: &str, account: &str, reason: &str| {
            tracing::info!(
                service = SERVICE,
                event,
                labby = %self.joined.labby_name,
                machine = %self.joined.machine,
                account,
                reason,
                "what is shared with this machine changed"
            );
        };
        for label in &changes.added {
            log("relay.shared", label, "it is shared with this machine now");
        }
        for label in &changes.withdrawn {
            log(
                "relay.withdrawn",
                label,
                "it is not shared with this machine any more",
            );
        }
        for id in &changes.new_login {
            let label = self.label(id).await;
            log("relay.refresh", &label, "it was signed in to again there");
        }
        for skipped in &changes.skipped {
            tracing::warn!(
                service = SERVICE,
                event = "relay.shared",
                outcome = "skipped",
                labby = %self.joined.labby_name,
                reason = %skipped,
                "something shared with this machine was left out"
            );
        }
        self.take_settings(answer.settings, answer.approvals).await;
        Ok(())
    }

    /// Make this Labby's settings those of the main one, if this machine's
    /// owner chose that. What goes wrong is shown and tried again next time:
    /// chats and loans do not depend on it.
    async fn take_settings(&self, given: Option<Value>, rules: Option<Value>) {
        let owner = &self.joined.owner;
        let held = self.settings.hold().await;
        match self.accounts.settings_from().await {
            Ok(Some((follower, _))) if follower == *owner => {}
            Ok(_) => {
                drop(self.settings.take_rules(owner, None, &held).await);
                self.state().settings = Settings::default();
                return;
            }
            Err(error) => return self.settings_failed(error.to_string()),
        }
        match rules.map(serde_json::from_value::<Vec<Value>>).transpose() {
            Ok(None) => {}
            Ok(Some(rules)) => {
                let rules = Some(readable(rules));
                drop(self.settings.take_rules(owner, rules, &held).await);
            }
            Err(error) => tracing::warn!(
                service = SERVICE,
                event = "relay.approvals",
                outcome = "failed",
                labby = %self.joined.labby_name,
                reason = %error,
                "the approval rules of the Labby this machine joined can't be read"
            ),
        }
        let Some(given) = given else {
            return self.settings_failed(format!(
                "{} gives no settings: it is too old, or takes its own from another Labby",
                self.joined.labby_name
            ));
        };
        let given: Given = match serde_json::from_value(given) {
            Ok(given) => given,
            Err(error) => {
                return self.settings_failed(format!("they cannot be read: {error}"));
            }
        };
        let taken = match self.settings.take(given, held).await {
            Ok(taken) => taken,
            Err(problem) => return self.settings_failed(problem),
        };
        if !taken.changed.is_empty() {
            tracing::info!(
                service = SERVICE,
                event = "relay.settings",
                outcome = "taken",
                labby = %self.joined.labby_name,
                settings = ?taken.changed,
                "this Labby's settings are now those of the Labby it joined"
            );
        }
        {
            let mut state = self.state();
            state.settings.taken_at = Some(jiff::Timestamp::now());
            state.settings.at_restart.extend(&taken.at_restart);
            if taken.refused.is_empty() {
                state.settings.problem = None;
                return;
            }
        }
        let refused = taken.refused.join("; ");
        self.settings_failed(format!("this Labby cannot use some of them: {refused}"));
    }

    fn settings_failed(&self, problem: String) {
        let before = self.state().settings.problem.replace(problem.clone());
        if before.as_ref() != Some(&problem) {
            tracing::warn!(
                service = SERVICE,
                event = "relay.settings",
                outcome = "failed",
                labby = %self.joined.labby_name,
                reason = %problem,
                "the settings of the Labby this machine joined could not be taken"
            );
        }
    }

    /// Send the main Labby what turns here used, each time it has answered.
    /// Chats and loans never wait for this.
    async fn keep_usage_copied(self: Arc<Self>) {
        loop {
            self.copy_now.notified().await;
            let problem = match self.copy_usage().await {
                Ok(0) => None,
                Ok(turns) => {
                    tracing::info!(
                        service = SERVICE,
                        event = "relay.usage",
                        outcome = "copied",
                        labby = %self.joined.labby_name,
                        turns,
                        "token use was sent to the Labby this machine joined"
                    );
                    None
                }
                Err(problem) => Some(problem),
            };
            let mut state = self.state();
            if problem.is_none() {
                state.usage_copied_at = Some(jiff::Timestamp::now());
            }
            let before = std::mem::replace(&mut state.usage_problem, problem.clone());
            drop(state);
            if let Some(problem) = problem.filter(|problem| before.as_ref() != Some(problem)) {
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.usage",
                    outcome = "failed",
                    labby = %self.joined.labby_name,
                    reason = %problem,
                    "token use could not be sent to the Labby this machine joined; it is kept here and sent later"
                );
            }
        }
    }

    /// Send all it has not got. Returns how many turns, or why not all.
    async fn copy_usage(&self) -> Result<usize, String> {
        let (labby, owner) = (self.joined.labby.as_str(), &self.joined.owner);
        // How far it got is noted for each kind of join, since one that only
        // borrows leaves turns out that a later full one still has to send.
        // What both send counts once there.
        let noted = if self.joined.accounts_only {
            labby.to_owned()
        } else {
            format!("{labby} (all)")
        };
        let here = |why: &str| format!("this machine's token use could not be read: {why}");
        let usage = (self.open_usage)().await;
        let usage = usage.map_err(|error| here(error.user_message()))?;
        let mut sent = 0;
        loop {
            let batch = usage
                .not_copied(&noted, owner, USAGE_ROWS)
                .await
                .map_err(|error| here(&error.to_string()))?;
            if batch.rows.is_empty() {
                return Ok(sent);
            }
            let mut rows = batch.rows;
            // One that only borrows accounts tells about those and no others.
            rows.retain(|row| {
                !self.joined.accounts_only || row.account_home.as_deref() == Some(labby)
            });
            if !rows.is_empty() {
                sent += self.send_all(rows).await?;
            }
            usage
                .copied(&noted, owner, batch.cursor)
                .await
                .map_err(|error| here(&error.to_string()))?;
        }
    }

    /// Send these turns. Should the main Labby refuse them, they go one by one,
    /// so that a single bad one does not hold up all that follow. When it takes
    /// none, the fault is not in one of them, and all are kept for later.
    async fn send_all(&self, rows: Vec<UsageRow>) -> Result<usize, String> {
        let turns = rows.len();
        let mut refused = match self.send_usage(rows.clone()).await {
            Ok(()) => return Ok(turns),
            Err(NotSent::Later(why)) => return Err(why),
            Err(NotSent::Refused(why)) => why,
        };
        let mut left_out = Vec::new();
        for row in rows {
            let id = row.id.clone();
            match self.send_usage(vec![row]).await {
                Ok(()) => {}
                Err(NotSent::Later(why)) => return Err(why),
                Err(NotSent::Refused(why)) => {
                    refused = why;
                    left_out.push(id);
                }
            }
        }
        if left_out.len() == turns {
            return Err(refused);
        }
        tracing::warn!(
            service = SERVICE,
            event = "relay.usage",
            outcome = "refused",
            labby = %self.joined.labby_name,
            turns = left_out.len(),
            first = left_out.first(),
            reason = %refused,
            "the Labby this machine joined does not take the token use of some turns; it counts here only"
        );
        Ok(turns - left_out.len())
    }

    async fn send_usage(&self, rows: Vec<UsageRow>) -> Result<(), NotSent> {
        use NotSent::{Later, Refused};
        let params =
            serde_json::to_value(UsageCopy { rows }).map_err(|error| Later(error.to_string()))?;
        let answer = match self.call("usage.copy", &params, SYNC_TIMEOUT).await {
            Ok(answer) => answer,
            Err(Unanswered::Away(open)) => return Err(Later(open.reason)),
            Err(Unanswered::Ended(reason)) => return Err(Later(reason)),
            Err(Unanswered::Refused { kind, .. }) if kind == "unknown_action" => {
                return Err(Later(format!(
                    "{} is too old to take it; update it",
                    self.joined.labby_name
                )));
            }
            Err(Unanswered::Refused { kind, message, .. }) if kind == "invalid_param" => {
                return Err(Refused(message));
            }
            Err(Unanswered::Refused { message, .. }) => return Err(Later(message)),
        };
        match serde_json::from_value(answer) {
            Ok(UsageCopied { not_now: None, .. }) => Ok(()),
            Ok(UsageCopied {
                not_now: Some(why), ..
            }) => Err(Later(format!(
                "{} could not save it: {why}",
                self.joined.labby_name
            ))),
            Err(_) => Err(Later(
                "its answer could not be read; update the older of the two Labbys".into(),
            )),
        }
    }

    /// Say that this machine holds nothing any more, before Labby stops.
    pub(super) async fn give_back(&self) {
        let params = SyncRequest::default();
        if self.state().held.is_empty() {
            return;
        }
        let returned = self
            .last_word("sync", &json!(params), Duration::from_secs(2))
            .await;
        tracing::info!(
            service = SERVICE,
            event = "relay.return",
            labby = %self.joined.labby_name,
            machine = %self.joined.machine,
            returned,
            reason = "Labby stops",
            "borrowed accounts were given back"
        );
    }

    /// Tell the main Labby that this machine leaves. Whether it heard.
    pub(super) async fn say_goodbye(&self) -> bool {
        self.last_word("leave", &json!({}), Duration::from_secs(5))
            .await
    }

    async fn last_word(&self, action: &str, params: &Value, takes: Duration) -> bool {
        if matches!(self.state().phase, Phase::Ended { .. }) {
            return false;
        }
        let body = json!({ "action": action, "params": params });
        let key = Some(&self.joined.key);
        let said = self
            .network
            .post(&self.joined.url, "/call", key, &body, takes)
            .await;
        // One that does not know the machine needs no goodbye.
        matches!(said, Ok(_) | Err(Failure::KeyRefused))
    }
}

/// What `borrow` answers.
#[derive(Deserialize)]
struct Loan {
    token: SecretValue,
    version: String,
}

fn lasts_until() -> jiff::Timestamp {
    let lasts = i64::try_from(LOAN_LASTS.as_secs()).unwrap_or_default();
    let now = jiff::Timestamp::now().as_second();
    jiff::Timestamp::from_second(now + lasts).unwrap_or(jiff::Timestamp::MAX)
}

/// Carry a tunnel between a socket and an agent host connection until either
/// ends or the other side falls silent.
async fn carry(socket: Socket, connection: Connection) {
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
                        tungstenite::Message::Text(text.into())
                    }
                    None => break,
                },
                _ = pings.tick() => tungstenite::Message::Ping(pulse.ping().into()),
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
        if let Some(why) = dropped.get() {
            let frame = CloseFrame {
                code: CloseCode::Again,
                reason: why.as_str().into(),
            };
            drop(sink.send(tungstenite::Message::Close(Some(frame))).await);
        }
        drop(sink.close().await);
    };
    let reader = async {
        while let Some(Some(Ok(message))) = pulse.hear(source.next()).await {
            match message {
                tungstenite::Message::Text(text) => {
                    if inbound.send(text.as_str().to_owned()).await.is_err() {
                        break;
                    }
                }
                tungstenite::Message::Pong(carried) => pulse.pong(&carried),
                tungstenite::Message::Close(said) => {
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
        () = writer => {}
        () = reader => {}
    }
}

/// A join code as one text, with the address it is for when this Labby knows
/// its own.
pub(super) fn code_with_address(url: Option<&str>, code: &SecretValue) -> String {
    match url {
        Some(url) => format!("{}/{CODE_MARK}{}", url.trim_end_matches('/'), code.expose()),
        None => code.expose().to_owned(),
    }
}

/// The address and code a machine joins with: `code` as [`code_with_address`]
/// makes it, or a bare one beside `url`.
pub(super) fn address_and_code(
    url: Option<&str>,
    code: &str,
) -> Result<(String, SecretValue), ToolError> {
    let code = code.trim();
    let (inside, code) = match code.split_once(CODE_MARK) {
        Some((inside, code)) => (Some(inside), code),
        None => (None, code),
    };
    let address = url.or(inside).ok_or_else(|| ToolError::MissingParam {
        message: "this code does not say which Labby it is for; give that Labby's address as url"
            .into(),
        param: "url".into(),
    })?;
    let refused = |why: &str| invalid("url", why);
    let mut address = url::Url::parse(address.trim()).map_err(|_| {
        refused("the main Labby's address must be a URL such as https://labby.example")
    })?;
    let local = match address.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if address.scheme() != "https" && !(address.scheme() == "http" && local) {
        return Err(refused(
            "the main Labby's address must start with https://, because account logins cross this connection",
        ));
    }
    if !address.username().is_empty() || address.password().is_some() {
        return Err(refused(
            "the main Labby's address must not hold a user name or password",
        ));
    }
    address.set_query(None);
    address.set_fragment(None);
    let address = address.as_str().trim_end_matches('/').to_owned();
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(invalid(
            "code",
            "this is not a join code; copy the whole one from the main Labby",
        ));
    }
    Ok((address, SecretValue::new(code)))
}

#[cfg(test)]
mod tests;
