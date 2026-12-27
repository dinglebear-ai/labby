//! One official AHP client on a real WebSocket to the running Labby.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ahp::reducers::{
    ReduceOutcome, apply_action_to_annotations, apply_action_to_automation,
    apply_action_to_automation_run, apply_action_to_canvas, apply_action_to_changeset,
    apply_action_to_chat, apply_action_to_resource_watch, apply_action_to_root,
    apply_action_to_session, apply_action_to_terminal,
};
use ahp::{Client, ClientConfig, ClientError, Transport, TransportError, TransportMessage};
use ahp_types::actions::{ActionEnvelope, StateAction};
use ahp_types::commands::InitializeResult;
use ahp_types::messages::JsonRpcMessage;
use ahp_types::notifications::{
    AuthRequiredParams, SessionAddedParams, SessionRemovedParams, SessionSummaryChangedParams,
};
use ahp_types::state::{Snapshot, SnapshotState};
use ahp_ws::WebSocketTransport;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

pub(crate) const ROOT: &str = "ahp-root://";
/// The longest any one step may take; every wait ends as soon as it is met.
const PATIENCE: Duration = Duration::from_secs(20);

pub(crate) type Check<T = ()> = Result<T, String>;

pub(crate) fn text(error: impl Display) -> String {
    error.to_string()
}

pub(crate) fn ensure(holds: bool, or: impl Into<String>) -> Check {
    holds.then_some(()).ok_or_else(|| or.into())
}

/// Wait for something, but not for longer than any one step may take.
pub(crate) async fn within<T>(what: &str, step: impl Future<Output = Check<T>>) -> Check<T> {
    tokio::time::timeout(PATIENCE, step)
        .await
        .map_err(|_| format!("timed out waiting for {what}"))?
}

/// The running Labby and the folders its agents and this test share.
pub(crate) struct Host {
    pub(crate) url: String,
    pub(crate) token: String,
    pub(crate) work: PathBuf,
    pub(crate) transcripts: PathBuf,
}

impl Host {
    pub(crate) fn uri(&self, name: &str) -> String {
        file_uri(&self.work.join(name))
    }

    /// The params of every message the host sent this agent with this method.
    pub(crate) fn sent(&self, agent: &str, method: &str) -> Vec<Value> {
        self.transcript(agent)
            .into_iter()
            .filter(|message| message["method"] == method)
            .map(|message| message["params"].clone())
            .collect()
    }

    pub(crate) fn transcript(&self, agent: &str) -> Vec<Value> {
        std::fs::read_to_string(self.transcripts.join(agent))
            .unwrap_or_default()
            .lines()
            // The agent may be in the middle of writing the last line.
            .filter_map(|line| serde_json::from_str::<String>(line).ok())
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect()
    }

    /// Wait for something outside the protocol: a transcript or a file.
    pub(crate) async fn until<T>(&self, what: &str, find: impl Fn() -> Option<T>) -> Check<T> {
        within(what, async {
            loop {
                if let Some(found) = find() {
                    return Ok(found);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }
}

pub(crate) fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Everything the host sent on one connection.
#[derive(Default)]
struct Received {
    messages: Vec<Value>,
    /// What broke the protocol, whatever case happened to be running.
    violations: Vec<String>,
    last_seq: i64,
    closed: bool,
}

#[derive(Clone)]
struct Log(Arc<Mutex<Received>>, watch::Sender<()>);

impl Log {
    fn update(&self, change: impl FnOnce(&mut Received)) {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
        self.1.send_replace(());
    }

    fn read<T>(&self, look: impl FnOnce(&Received) -> T) -> T {
        look(&self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    async fn wait<T>(&self, what: &str, find: impl Fn(&Value) -> Option<T>) -> Check<T> {
        self.look(what, |messages| messages.iter().find_map(&find))
            .await
    }

    /// [`Self::wait`] for something that takes all the messages to tell.
    async fn look<T>(&self, what: &str, find: impl Fn(&[Value]) -> Option<T>) -> Check<T> {
        let mut changed = self.1.subscribe();
        within(what, async {
            loop {
                changed.borrow_and_update();
                match self.read(|log| (find(&log.messages), log.closed)) {
                    (Some(found), _) => return Ok(found),
                    (None, true) => return Err(format!("closed while waiting for {what}")),
                    (None, false) => drop(changed.changed().await),
                }
            }
        })
        .await
    }

    /// The client drops a message it cannot decode with only a log line, so
    /// each one is checked here against the official types.
    fn record(&self, wire: &str) {
        let message: Value = serde_json::from_str(wire).unwrap_or(Value::Null);
        self.update(|received| {
            if let Err(why) = check_message(wire, &message, &mut received.last_seq) {
                received.violations.push(format!("{why}: {wire}"));
            }
            received.messages.push(message);
        });
    }
}

fn check_message(wire: &str, message: &Value, last_seq: &mut i64) -> Check {
    serde_json::from_str::<JsonRpcMessage>(wire).map_err(text)?;
    let Some(method) = message["method"].as_str() else {
        return Ok(());
    };
    let params = &message["params"];
    ensure(
        params["channel"].is_string(),
        "a notification names no channel",
    )?;
    match method {
        "action" => {
            let envelope: ActionEnvelope = typed(params)?;
            // A rejected action comes back as the client wrote it.
            if let StateAction::Unknown(action) = &envelope.action
                && envelope.rejection_reason.is_none()
            {
                return Err(format!("not an action of AHP 1.1.0: {action:?}"));
            }
            let seq = params["serverSeq"].as_i64().unwrap_or_default();
            ensure(
                seq > *last_seq,
                format!("serverSeq {seq} follows {last_seq}"),
            )?;
            *last_seq = seq;
        }
        "root/sessionAdded" => drop(typed::<SessionAddedParams>(params)?),
        "root/sessionRemoved" => drop(typed::<SessionRemovedParams>(params)?),
        "root/sessionSummaryChanged" => drop(typed::<SessionSummaryChangedParams>(params)?),
        "auth/required" => drop(typed::<AuthRequiredParams>(params)?),
        _ => {}
    }
    Ok(())
}

fn typed<T: DeserializeOwned>(value: &Value) -> Check<T> {
    serde_json::from_value(value.clone()).map_err(text)
}

/// The official WebSocket transport, with a copy of what comes in.
struct Tap(WebSocketTransport, Log);

impl Transport for Tap {
    async fn send(&mut self, message: TransportMessage) -> Result<(), TransportError> {
        self.0.send(message).await
    }

    async fn recv(&mut self) -> Result<Option<TransportMessage>, TransportError> {
        let received = self.0.recv().await;
        match &received {
            Ok(Some(TransportMessage::Text(wire))) => self.1.record(wire),
            Ok(Some(other)) => self
                .1
                .update(|log| log.violations.push(format!("not a text frame: {other:?}"))),
            Ok(None) | Err(_) => self.1.update(|log| log.closed = true),
        }
        received
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.0.close().await
    }
}

/// An agent session of the host, ready for a message.
pub(crate) struct Session {
    pub(crate) uri: String,
    pub(crate) chat: String,
    /// A second client, which only looks on.
    pub(crate) watcher: Peer,
}

pub(crate) struct Peer {
    pub(crate) client: Client,
    pub(crate) id: String,
    log: Log,
    /// The first snapshot this client got of each channel.
    first: Mutex<BTreeMap<String, Snapshot>>,
    /// What the watchers of the sessions this client started were sent.
    watchers: Mutex<BTreeMap<String, Log>>,
}

impl Peer {
    /// A connection that has not said hello yet.
    pub(crate) async fn open(host: &Host, id: &str) -> Check<Self> {
        let mut request = host.url.as_str().into_client_request().map_err(text)?;
        let bearer = format!("Bearer {}", host.token).parse().map_err(text)?;
        request.headers_mut().insert("authorization", bearer);
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(text)?;
        let log = Log(Arc::default(), watch::Sender::new(()));
        let transport = Tap(WebSocketTransport::from_stream(socket), log.clone());
        let config = ClientConfig {
            default_request_timeout: Some(PATIENCE),
            ..ClientConfig::default()
        };
        let client = Client::connect(transport, config).await.map_err(text)?;
        let id = id.to_owned();
        Ok(Self {
            client,
            id,
            log,
            first: Mutex::default(),
            watchers: Mutex::default(),
        })
    }

    /// A client that said hello and watches the root channel.
    pub(crate) async fn start(host: &Host, id: &str) -> Check<Self> {
        let peer = Self::open(host, id).await?;
        peer.hello(&[ahp_types::PROTOCOL_VERSION])
            .await
            .map_err(text)?;
        Ok(peer)
    }

    pub(crate) async fn hello(&self, versions: &[&str]) -> Result<InitializeResult, ClientError> {
        let versions = versions.iter().map(ToString::to_string).collect();
        self.client
            .initialize(self.id.clone(), versions, vec![ROOT.to_owned()])
            .await
    }

    /// A request, its result decoded as the official type the caller names.
    pub(crate) async fn call<R: DeserializeOwned>(&self, method: &str, params: Value) -> Check<R> {
        self.client
            .request(method, params)
            .await
            .map_err(|error| failure(method, error))
    }

    /// A request the host has to refuse with this code. Returns the error.
    pub(crate) async fn refused(&self, method: &str, params: Value, code: i32) -> Check<Value> {
        let error = self.fails(method, params).await?;
        ensure(
            error["code"] == code,
            format!("{method} was refused with {error}, not {code}"),
        )?;
        Ok(error)
    }

    /// A request the host has to refuse, where the protocol names no code. Not
    /// knowing the request at all is no refusal of it.
    pub(crate) async fn fails(&self, method: &str, params: Value) -> Check<Value> {
        match self.client.request::<_, Value>(method, params).await {
            Ok(result) => Err(format!("{method} should be refused but answered {result}")),
            Err(ClientError::Rpc(error)) if error.code == -32601 => {
                Err(failure(method, ClientError::Rpc(error)))
            }
            Err(ClientError::Rpc(error)) => {
                Ok(json!({"code": error.code, "message": error.message, "data": error.data}))
            }
            Err(error) => Err(failure(method, error)),
        }
    }

    /// Subscribe, and return the channel's state as the host has it now.
    pub(crate) async fn state(&self, uri: &str) -> Check<Value> {
        let snapshot = self.snapshot(uri).await?;
        let state = serde_json::to_value(&snapshot.state).map_err(text)?;
        let mut first = self.first.lock().unwrap_or_else(PoisonError::into_inner);
        first.entry(uri.to_owned()).or_insert(snapshot);
        Ok(state)
    }

    fn forget(&self, uri: &str) {
        let mut first = self.first.lock().unwrap_or_else(PoisonError::into_inner);
        first.remove(uri);
    }

    async fn snapshot(&self, uri: &str) -> Check<Snapshot> {
        let result = self
            .client
            .request::<_, ahp_types::commands::SubscribeResult>(
                "subscribe",
                json!({"channel": uri}),
            )
            .await
            .map_err(|error| failure("subscribe", error))?;
        let snapshot = result.snapshot.ok_or("subscribe returned no snapshot")?;
        ensure(
            snapshot.resource == uri,
            format!("a snapshot of {} for {uri}", snapshot.resource),
        )?;
        Ok(snapshot)
    }

    /// Whether this client, applying the actions it was sent to the first
    /// snapshot it got, holds the state that the host has now. That is what
    /// the protocol is for, and what a lost or a wrong action breaks.
    async fn mirrors(&self, uri: &str, first: Snapshot) -> Check {
        // A channel that is gone has no state to compare.
        let Ok(now) = self.snapshot(uri).await else {
            return Ok(());
        };
        let mut state = first.state;
        let actions: Vec<ActionEnvelope> = self.log.read(|log| {
            let sent = log.messages.iter().filter(|message| {
                message["method"] == "action" && message["params"]["channel"] == uri
            });
            sent.filter_map(|message| typed(&message["params"]).ok())
                .collect()
        });
        for sent in actions {
            let seq = i64::try_from(sent.server_seq).map_err(text)?;
            if sent.rejection_reason.is_some() || seq <= first.from_seq || seq > now.from_seq {
                continue;
            }
            let action = &sent.action;
            let outcome = match &mut state {
                SnapshotState::Root(state) => apply_action_to_root(state, action),
                SnapshotState::Session(state) => apply_action_to_session(state, action),
                SnapshotState::Chat(state) => apply_action_to_chat(state, action),
                SnapshotState::Annotations(state) => apply_action_to_annotations(state, action),
                SnapshotState::Automations(state) => apply_action_to_automation(state, action),
                SnapshotState::AutomationRun(state) => {
                    apply_action_to_automation_run(state, action)
                }
                SnapshotState::Canvas(state) => apply_action_to_canvas(state, action),
                SnapshotState::Changeset(state) => apply_action_to_changeset(state, action),
                SnapshotState::ResourceWatch(state) => {
                    apply_action_to_resource_watch(state, action)
                }
                SnapshotState::Terminal(state) => apply_action_to_terminal(state, action),
                SnapshotState::Empty(_) | SnapshotState::Unknown(_) => {
                    return Err(format!("{uri} has no state that AHP 1.1.0 knows"));
                }
            };
            ensure(
                matches!(outcome, ReduceOutcome::Applied | ReduceOutcome::NoOp),
                format!("{uri}: {outcome:?} for {:?}", sent.action),
            )?;
        }
        let plain = |state: SnapshotState| -> Check<Value> {
            let mut state = serde_json::to_value(state).map_err(text)?;
            // The root may leave this list out, which says the same as none.
            if let Some(root) = state.as_object_mut().filter(|_| uri == ROOT) {
                root.retain(|name, value| name != "terminals" || *value != json!([]));
            }
            Ok(state)
        };
        let (mirror, host) = (plain(state)?, plain(now.state)?);
        // Only an empty startup schema can explain the known gap. Any
        // other difference, including missing values, must fail the case.
        if mirror["config"]["schema"]["properties"] == json!({})
            && host["config"]["schema"]["properties"]["speed"].is_object()
        {
            let mut refreshed = mirror.clone();
            refreshed["config"]["schema"] = host["config"]["schema"].clone();
            if refreshed == host {
                return Err(format!(
                    "{} lacks only the session settings schema for {uri}",
                    self.id
                ));
            }
        }
        ensure(
            mirror == host,
            format!(
                "{} holds another {uri} than the host.\n  client: {mirror}\n  host:   {host}",
                self.id
            ),
        )
    }

    /// The first thing `find` picks out of what the host sent, waiting for it.
    pub(crate) async fn wait<T>(&self, what: &str, find: impl Fn(&Value) -> Option<T>) -> Check<T> {
        self.log.wait(what, find).await
    }

    /// The data message number `at`, from 0, of a windowed subscription.
    pub(crate) async fn windowed(&self, channel: &str, at: usize) -> Check<Value> {
        let what = "data on the windowed channel";
        let is = |message: &&Value, methods: &[&str]| {
            methods.iter().any(|method| message["method"] == *method)
        };
        self.log
            .look(what, |messages| {
                let on_it = messages.iter();
                on_it
                    .filter(|message| message["params"]["channel"] == channel)
                    .filter(|message| !is(message, &["channel/credit"]))
                    // The root channel sends from the start, before it has a window.
                    .skip_while(|message| !is(message, &["channel/snapshot", "channel/frame"]))
                    .nth(at)
                    .cloned()
            })
            .await
    }

    /// What `find` picks out of what the host has sent so far.
    pub(crate) fn seen<T>(&self, find: impl Fn(&Value) -> Option<T>) -> Option<T> {
        self.log.read(|log| log.messages.iter().find_map(find))
    }

    pub(crate) async fn closed(&self) -> Check {
        let mut changed = self.log.1.subscribe();
        within("the host to close the connection", async {
            while !self.log.read(|log| log.closed) {
                drop(changed.changed().await);
            }
            Ok(())
        })
        .await
    }

    /// The first `kind` action on a channel for which `is` holds.
    pub(crate) async fn action(
        &self,
        channel: &str,
        kind: &str,
        is: impl Fn(&Value) -> bool,
    ) -> Check<Value> {
        self.wait(&format!("{kind} on {channel}"), |message| {
            action_of(message, channel, kind)
                .filter(|action| is(action))
                .cloned()
        })
        .await
    }

    /// The first notification with this method for which `is` holds.
    pub(crate) async fn notified(&self, method: &str, is: impl Fn(&Value) -> bool) -> Check<Value> {
        self.wait(method, |message| {
            (message["method"] == method && is(&message["params"]))
                .then(|| message["params"].clone())
        })
        .await
    }

    /// Dispatch an action and return the envelope the host answers it with.
    async fn dispatch(&self, channel: &str, action: Value) -> Check<Value> {
        let typed: StateAction = typed(&action)?;
        if matches!(typed, StateAction::Unknown(_)) {
            return Err(format!("the test sends an unknown action: {action}"));
        }
        let sent = self
            .client
            .dispatch(channel.to_owned(), typed)
            .await
            .map_err(text)?;
        self.answer(&action, sent.client_seq).await
    }

    async fn answer(&self, action: &Value, client_seq: i64) -> Check<Value> {
        let what = format!("the answer to {}", action["type"]);
        self.wait(&what, |message| {
            let params = &message["params"];
            (message["method"] == "action"
                && params["origin"]["clientId"] == self.id.as_str()
                && params["origin"]["clientSeq"] == client_seq)
                .then(|| params.clone())
        })
        .await
    }

    /// Dispatch an action that the host has to accept, and to pass on to the
    /// session's watcher.
    pub(crate) async fn act(&self, channel: &str, action: Value) -> Check {
        let envelope = self.dispatch(channel, action.clone()).await?;
        let kind = &action["type"];
        if let Some(reason) = envelope["rejectionReason"].as_str() {
            return Err(format!("{kind} was rejected: {reason}"));
        }
        ensure(
            envelope["channel"] == channel && envelope["action"]["type"] == *kind,
            format!("{kind} on {channel} came back as {envelope}"),
        )?;
        let watcher = {
            let watchers = self.watchers.lock().unwrap_or_else(PoisonError::into_inner);
            watchers.get(channel).cloned()
        };
        let Some(watcher) = watcher else {
            return Ok(());
        };
        let what = format!("{kind} to reach the other client");
        watcher
            .wait(&what, |message| {
                (message["params"] == envelope).then_some(())
            })
            .await
    }

    /// Dispatch an action that the host has to reject, leaving the channel's
    /// state as it was.
    pub(crate) async fn rejected(&self, channel: &str, action: Value) -> Check {
        let before = self.state(channel).await?;
        let kind = action["type"].clone();
        let envelope = self.dispatch(channel, action).await?;
        self.unchanged(channel, &kind, &before, &envelope).await
    }

    /// [`Self::rejected`] for an action the official client cannot even write.
    pub(crate) async fn rejects_malformed(
        &self,
        channel: &str,
        client_seq: i64,
        action: Value,
    ) -> Check {
        let before = self.state(channel).await?;
        let params = json!({"channel": channel, "clientSeq": client_seq, "action": action});
        self.client
            .notify("dispatchAction", params)
            .await
            .map_err(text)?;
        let envelope = self.answer(&action, client_seq).await?;
        self.unchanged(channel, &action["type"], &before, &envelope)
            .await
    }

    async fn unchanged(
        &self,
        channel: &str,
        kind: &Value,
        before: &Value,
        envelope: &Value,
    ) -> Check {
        ensure(
            envelope["rejectionReason"]
                .as_str()
                .is_some_and(|why| !why.is_empty()),
            format!("{kind} was accepted"),
        )?;
        let mut after = self.state(channel).await?;
        // Other cases start sessions and terminals meanwhile.
        for elsewhere in ["activeSessions", "terminals"] {
            if channel == ROOT {
                after[elsewhere] = before[elsewhere].clone();
            }
        }
        let mut before = before.clone();
        for state in [&mut before, &mut after] {
            if let Some(state) = state.as_object_mut() {
                state.retain(|_, value| !value.is_null());
            }
        }
        ensure(
            before == after,
            format!("a rejected {kind} changed {before} to {after}"),
        )
    }

    /// Start a session of `agent` and wait until it takes messages.
    pub(crate) async fn session(&self, host: &Host, agent: &str, more: Value) -> Check<Session> {
        let uri = format!("ahp-session:/{agent}-{}", uuid::Uuid::new_v4());
        let mut params = json!({"channel": uri, "provider": agent});
        if let (Some(params), Value::Object(more)) = (params.as_object_mut(), more) {
            params.extend(more);
        }
        self.call::<()>("createSession", params).await?;
        let mut state = self.state(&uri).await?;
        if state["lifecycle"] == "creating" {
            self.wait("the session to start", |message| {
                ["session/ready", "session/creationFailed"]
                    .iter()
                    .find_map(|kind| action_of(message, &uri, kind).map(drop))
            })
            .await?;
            // From here on the session tells of each change: see the case
            // `channel/session/tells-an-early-client-its-settings`.
            self.forget(&uri);
            state = self.state(&uri).await?;
        }
        ensure(
            state["lifecycle"] == "ready",
            format!("the session did not start: {state}"),
        )?;
        let chat = state["defaultChat"].as_str().ok_or("no default chat")?;
        let chat = chat.to_owned();
        let watcher = Self::start(host, &format!("watching {uri}")).await?;
        watcher.state(&uri).await?;
        watcher.state(&chat).await?;
        self.state(&chat).await?;
        let mut watchers = self.watchers.lock().unwrap_or_else(PoisonError::into_inner);
        for channel in [&uri, &chat] {
            watchers.insert(channel.clone(), watcher.log.clone());
        }
        drop(watchers);
        Ok(Session { uri, chat, watcher })
    }

    /// Start a turn; the host has to accept it.
    pub(crate) async fn say(&self, chat: &str, turn: &str) -> Check {
        self.act(chat, started(turn)).await
    }

    /// Wait for a turn to end and return how.
    pub(crate) async fn ended(&self, chat: &str, turn: &str) -> Check<Value> {
        self.wait(&format!("turn {turn} to end"), |message| {
            ["chat/turnComplete", "chat/turnCancelled", "chat/error"]
                .iter()
                .find_map(|kind| action_of(message, chat, kind))
                .filter(|action| action["turnId"] == turn)
                .cloned()
        })
        .await
    }

    /// Whether what the host sent on this connection kept to the protocol, and
    /// left the client with the host's own state of every channel it watches.
    pub(crate) async fn conforms(&self) -> Check {
        let first = std::mem::take(&mut *self.first.lock().unwrap_or_else(PoisonError::into_inner));
        for (uri, first) in first {
            self.mirrors(&uri, first).await?;
        }
        self.keeps_to_the_protocol()
    }

    /// The first half of [`Self::conforms`], for a client that stopped to watch.
    pub(crate) fn keeps_to_the_protocol(&self) -> Check {
        let violations = self.log.read(|log| log.violations.clone());
        ensure(violations.is_empty(), violations.join("\n"))
    }
}

/// A `chat/turnStarted` whose message is the turn's own id.
pub(crate) fn started(turn: &str) -> Value {
    json!({"type": "chat/turnStarted", "turnId": turn, "startedAt": "2026-12-25T00:00:00Z",
        "message": message(turn)})
}

pub(crate) fn message(text: &str) -> Value {
    json!({"text": text, "origin": {"kind": "user"}})
}

fn action_of<'a>(message: &'a Value, channel: &str, kind: &str) -> Option<&'a Value> {
    let params = &message["params"];
    (message["method"] == "action"
        && params["channel"] == channel
        && params["action"]["type"] == kind
        && params["rejectionReason"].is_null())
    .then(|| &params["action"])
}

fn failure(method: &str, error: ClientError) -> String {
    match error {
        ClientError::Rpc(error) => format!("{method}: {} {}", error.code, error.message),
        other => format!("{method}: {other}"),
    }
}
