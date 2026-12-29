//! One adapter process and its JSON-RPC connection.
//!
//! A process reads its stdout line by line and forwards every message: answers
//! go to the host request that waits for them, and agent requests and
//! notifications go to the [`ProviderEventSink`] as [`ProviderEvent`]s, routed
//! by the adapter `sessionId` they carry. Nothing is dropped: messages without
//! a known session, non-JSON lines and stderr are still forwarded where that
//! cannot leak across owners, and logged otherwise. Lines are bounded: a
//! stdout frame over `MAX_FRAME_BYTES` stops the adapter, and stderr past
//! `MAX_STDERR_BYTES` is cut.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Notify, OnceCell, mpsc, oneshot, watch};

use super::client_tools::{ClientTools, MESSAGE_METHOD, Taken};
use super::detached;
use super::redact::{hide, redact_line, redact_value};
use super::rpc::{self, Incoming};
use super::v2::{self, Asked, Translator};
use super::writers;
use crate::host::{
    UpdateLease,
    exit_evidence::{ExitObservation, ExitUncertainty, ScopeObservation},
};
use crate::{
    AgentHostError, OwnerId, ProviderEvent, ProviderEventSink, ProviderKind, Result, SessionId,
    Turnstile,
};

/// How long an exited adapter's remaining output may take to read.
const STDOUT_DRAIN: Duration = Duration::from_secs(2);

/// Frames queued for an adapter before writers wait for it to read.
const OUTBOUND_FRAMES: usize = 64;

/// Longest adapter stdout line read, in bytes; the default replay ring holds
/// no more. A longer frame stops the adapter.
const MAX_FRAME_BYTES: usize = 16 << 20;

/// Longest adapter stderr line read, in bytes; the rest of a longer line is
/// dropped unread.
const MAX_STDERR_BYTES: usize = 64 << 10;

/// Notification method for a redacted adapter stderr line.
pub const STDERR_METHOD: &str = "_labby/provider_stderr";
/// Notification method for a stdout line that is not JSON-RPC.
pub const OUTPUT_METHOD: &str = "_labby/provider_output";
/// Notification method for an answer to a request the host never sent.
pub const STRAY_RESPONSE_METHOD: &str = "_labby/stray_response";
/// Notification method telling clients the host answered an agent request
/// itself, as ACP requires on cancel and close.
pub const REQUEST_SETTLED_METHOD: &str = "_labby/request_settled";
/// Request that no agent has to know: any answer shows that it still reads.
const ARE_YOU_THERE_METHOD: &str = "_labby/are_you_there";
/// Notification method sent before `session/load` starts replaying history.
pub const HISTORY_STARTED_METHOD: &str = "_labby/history_started";
/// Notification method sent once `session/load` has answered, after every
/// update it replayed.
pub const HISTORY_LOADED_METHOD: &str = "_labby/history_loaded";

/// Read a setting that a blank value would only break later, when an agent
/// is started or listed.
pub fn not_blank<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: From<String>,
{
    let value = <String as serde::Deserialize>::deserialize(deserializer)?;
    if value.trim().is_empty() {
        return Err(serde::de::Error::custom("must not be blank"));
    }
    Ok(T::from(value))
}

/// How to start an adapter.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchSpec {
    /// Program name or path.
    #[serde(deserialize_with = "not_blank")]
    pub command: String,
    /// Arguments, passed as given.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment for the adapter, on top of the allowlist.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl LaunchSpec {
    /// A spec with no arguments or extra environment.
    #[must_use]
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }
}

/// Environment variables inherited from Labby's own process. Everything
/// else reaches an adapter only through its [`LaunchSpec`] or account.
const INHERITED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
    "TERM",
    "USER",
    "USERNAME",
    "SHELL",
    "SystemRoot",
    "SYSTEMROOT",
    "ComSpec",
    "COMSPEC",
    "PATHEXT",
];

/// The allowlisted part of an environment, sorted and deduplicated.
pub(crate) fn inherited_env<I>(vars: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut env: Vec<(String, String)> = vars
        .into_iter()
        .filter(|(key, _)| INHERITED_ENV.contains(&key.as_str()))
        .collect();
    env.sort();
    env.dedup_by(|left, right| left.0 == right.0);
    env
}

type Pending = HashMap<u64, PendingRequest>;

struct PendingRequest {
    reply: v2::Reply,
    follow: Follow,
    /// What it asked, on an ACP v2 connection.
    asked: Asked,
}

/// What the reader does with an answer before it reads the next line, so no
/// message after the answer can come first.
pub(super) enum Follow {
    /// Only hand it to the caller.
    Nothing,
    /// For `session/new` and `session/fork`: route the answer's `sessionId` to this host session.
    Register(SessionId, OwnerId),
    /// For `session/load` of the agent session of this id: tell this host
    /// session that its replay is over.
    Replay(SessionId, String),
    /// For `session/resume` of the agent session of this id.
    Resume(String),
    /// Tell this host session the answer as a notification of this name, in
    /// order with what the agent sends next.
    Tell(SessionId, &'static str),
    /// For `session/prompt`: this host session's turn that it runs. An ACP v2
    /// agent answers with the message it took it as.
    Prompt(SessionId, String),
}

/// How many of its last lines say why an agent did not start: the very last one
/// can be no more than a version.
const LAST_WORDS: usize = 5;

/// Where an adapter session's messages go.
#[derive(Debug, Clone)]
struct Route {
    session_id: SessionId,
    owner: OwnerId,
}

/// An agent-to-client request still waiting for the host's answer.
#[derive(Debug, Clone)]
pub(super) struct InboundRequest {
    pub(super) session_id: SessionId,
    /// The adapter session that asks: the host session's own, one of its
    /// subagents', or none named.
    agent_session: Option<String>,
    pub(super) id: Value,
    pub(super) method: String,
}

#[derive(Default)]
struct Routing {
    /// Adapter session id to host session.
    routes: HashMap<String, Route>,
    /// Open agent requests, keyed by [`rpc::request_key`].
    inbound: HashMap<String, InboundRequest>,
    /// The last lines it wrote to stderr before that, for why it did not start.
    last_words: Vec<String>,
    /// It was asked for a session, with its MCP servers and instructions, so what
    /// it says can hold those and parts of a chat.
    had_session: bool,
}

/// A running adapter.
pub(super) struct AdapterProcess {
    provider: ProviderKind,
    pid: Option<u32>,
    /// Where the Claude Code it starts keeps its files; `None` for other agents.
    claude_config: Option<PathBuf>,
    /// Whole frames for the writer task; `None` once stdin is being closed.
    stdin: Mutex<Option<mpsc::Sender<String>>>,
    /// The exit reason, once the watcher has seen the adapter exit.
    exit: watch::Receiver<Option<String>>,
    /// Asks the watcher, which owns the child, to kill it.
    kill: Arc<Notify>,
    /// How long it gets to exit by itself when its last lease ends.
    grace: Duration,
    /// Its name in [`detached::RUN_ENV`] and the existing scoped cleanup
    /// attempt's observation, not a complete descendant exit receipt.
    run: String,
    detached: OnceCell<ScopeObservation>,
    next_id: AtomicU64,
    pending: Arc<Mutex<Pending>>,
    routing: Arc<Mutex<Routing>>,
    alive: Arc<AtomicBool>,
    /// Marked at each line that it writes to stdout.
    heard: watch::Sender<()>,
    initialize: Mutex<Option<Value>>,
    /// Operations in flight. Taking a lease and retiring an idle process both
    /// hold this lock, so a process is never retired under a new lease.
    leases: Mutex<usize>,
    /// Set once the agent took ACP v2: everything after `initialize` goes
    /// through it.
    v2: Mutex<Option<Translator>>,
    client_tools: Arc<ClientTools>,
    /// No other process has it.
    pub(super) number: u64,
    /// The sign-in it was given. It is taken out of what the agent says, where a
    /// message has it whole; an agent can still spread it over several.
    secrets: Vec<String>,
    _update_lease: UpdateLease,
    exit_uncertainty: ExitUncertainty,
}

/// How many processes were started.
static STARTED: AtomicU64 = AtomicU64::new(0);

/// Removes a host request's pending entry unless its frame was queued.
struct Unsent<'a> {
    pending: &'a Mutex<Pending>,
    id: u64,
    armed: bool,
}

impl Unsent<'_> {
    fn sent(mut self) {
        self.armed = false;
    }
}

impl Drop for Unsent<'_> {
    fn drop(&mut self) {
        if self.armed {
            lock(self.pending).remove(&self.id);
        }
    }
}

/// An in-flight operation on a process; dropping it ends the lease.
pub(super) struct Lease(Arc<AdapterProcess>);

impl Lease {
    pub(super) fn process(&self) -> &Arc<AdapterProcess> {
        &self.0
    }
}

impl Drop for Lease {
    /// The last lease on a process with no sessions stops it, also when the
    /// operation that held it was cancelled; the exit watcher cleans up and
    /// the pool replaces the dead process on next use. It gets the usual time
    /// to finish: it may be writing a login it just refreshed.
    fn drop(&mut self) {
        let mut leases = lock(&self.0.leases);
        *leases = leases.saturating_sub(1);
        if *leases == 0 && self.0.session_count() == 0 {
            // Dead from here on, so no later lease can be handed out on it.
            self.0.alive.store(false, Ordering::Release);
            match tokio::runtime::Handle::try_current() {
                Ok(runtime) => {
                    let process = Arc::clone(&self.0);
                    drop(runtime.spawn(async move { process.shutdown(process.grace).await }));
                }
                Err(_) => self.0.kill.notify_one(),
            }
        }
    }
}

impl AdapterProcess {
    /// Spawn an adapter with `env` on top of the allowlist and the spec's own.
    #[allow(clippy::too_many_arguments)] // Explicit runtime ownership and admission seams.
    pub(super) fn spawn(
        provider: ProviderKind,
        spec: &LaunchSpec,
        env: &[(String, String)],
        grace: Duration,
        events: ProviderEventSink,
        client_tools: Arc<ClientTools>,
        update_lease: UpdateLease,
        exit_uncertainty: ExitUncertainty,
    ) -> Result<Arc<Self>> {
        // Codex reads `.codex/config.toml` in its working folder as project
        // config, so a Codex adapter runs in its own home, not wherever Labby
        // runs (whose `.codex` may be hidden from it). Launch paths relative to
        // Labby's folder are made absolute so they still resolve from there.
        let home = env
            .iter()
            .find(|(key, _)| key == crate::accounts::CODEX_HOME_ENV)
            .map(|(_, home)| home);
        let base = home.and_then(|_| std::env::current_dir().ok());
        let anchor = |value: &str, program: bool| match &base {
            Some(base) => anchored(value, base, program),
            None => value.to_owned(),
        };
        let run = detached::new_run();
        let outer = std::env::var(detached::RUN_ENV).ok();
        let mut command = Command::new(anchor(&spec.command, true));
        if let Some(home) = home {
            command.current_dir(home);
        }
        command
            .args(spec.args.iter().map(|arg| anchor(arg, false)))
            .env_clear()
            .envs(inherited_env(std::env::vars()))
            .envs(&spec.env)
            .envs(env.iter().map(|(key, value)| (key, value)))
            .env(detached::RUN_ENV, detached::run_env(outer.as_deref(), &run))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let claude_config = (provider == ProviderKind::Claude)
            .then(|| {
                writers::config_dir(|name| {
                    let set = command.as_std().get_envs().find(|(key, _)| *key == name)?;
                    set.1?.to_str().map(str::to_owned)
                })
            })
            .flatten();
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|error| {
            AgentHostError::Provider(format!(
                "could not start {} adapter `{}`: {error}",
                provider.as_str(),
                spec.command
            ))
        })?;
        // A successful spawn must retain unknown outcome evidence until
        // its exact child is observed reaped; loss of the watcher is not exit.
        let exit_observation = exit_uncertainty.observing(update_lease.clone());
        crate::stop_before_labby(child.id());
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AgentHostError::Provider("adapter stdout missing".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AgentHostError::Provider("adapter stderr missing".into()))?;
        let (exited, exit) = watch::channel(None);
        let kill = Arc::new(Notify::new());
        let process = Arc::new(Self {
            provider,
            pid: child.id(),
            claude_config,
            stdin: Mutex::new(
                stdin.map(|stdin| spawn_writer(stdin, Arc::clone(&kill), update_lease.clone())),
            ),
            exit,
            kill: Arc::clone(&kill),
            grace,
            run,
            detached: OnceCell::new(),
            next_id: AtomicU64::new(1),
            pending: Arc::default(),
            routing: Arc::default(),
            alive: Arc::new(AtomicBool::new(true)),
            heard: watch::Sender::new(()),
            initialize: Mutex::new(None),
            leases: Mutex::new(0),
            v2: Mutex::default(),
            client_tools,
            _update_lease: update_lease,
            exit_uncertainty,
            number: STARTED.fetch_add(1, Ordering::Relaxed),
            // Labby's accounts are for Claude and Codex. What another agent is
            // given is what a client signed in with.
            secrets: match provider {
                ProviderKind::Custom(_) => env.iter().map(|(_, value)| value.clone()).collect(),
                ProviderKind::Claude | ProviderKind::Codex => Vec::new(),
            },
        });
        let errors = tokio::spawn(read_stderr(stderr, Arc::clone(&process), events.clone()));
        let (drained, stdout_done) = oneshot::channel();
        tokio::spawn(read_stdout(
            stdout,
            Arc::clone(&process),
            events.clone(),
            drained,
        ));
        tokio::spawn(watch_exit(
            child,
            kill,
            exited,
            async move {
                let (stdout, stderr) = tokio::join!(stdout_done, errors);
                stdout.is_ok() && stderr.is_ok()
            },
            exit_observation,
            Arc::clone(&process),
            events.clone(),
        ));
        Ok(process)
    }

    pub(super) fn provider(&self) -> ProviderKind {
        self.provider
    }

    /// Whether another process than this adapter's has the agent session open.
    /// Only Claude Code tells.
    pub(super) async fn is_held_elsewhere(&self, provider_session_id: &str) -> bool {
        let Some(config) = self.claude_config.clone() else {
            return false;
        };
        let (session, adapter) = (provider_session_id.to_owned(), self.pid);
        tokio::task::spawn_blocking(move || writers::held_elsewhere(&config, &session, adapter))
            .await
            .unwrap_or(false)
    }

    pub(super) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Tells of each line that it writes from now on.
    pub(super) fn listen(&self) -> watch::Receiver<()> {
        self.heard.subscribe()
    }

    /// Whether it runs but does nothing any more, not even refuse a request that
    /// it does not know within `limit`, as JSON-RPC has it.
    pub(super) async fn is_hung(&self, limit: Duration) -> bool {
        let mut heard = self.listen();
        let sign = async {
            tokio::select! {
                _ = heard.changed() => {}
                _ = self.request(ARE_YOU_THERE_METHOD, json!({}), Follow::Nothing) => {}
            }
        };
        tokio::time::timeout(limit, sign).await.is_err() && self.is_alive()
    }

    /// The adapter's `initialize` result, once it has answered.
    pub(super) fn initialize_result(&self) -> Option<Value> {
        lock(&self.initialize).clone()
    }

    pub(super) fn set_initialize_result(&self, result: Value) {
        *lock(&self.initialize) = Some(result);
    }

    /// The agent took ACP v2: keep its answer with v1's names, and translate
    /// everything from here on.
    pub(super) fn enter_v2(&self, result: &Value) {
        self.set_initialize_result(v2::v1_view(result));
        *lock(&self.v2) = Some(Translator::default());
    }

    fn is_v2(&self) -> bool {
        lock(&self.v2).is_some()
    }

    /// Run `f` on the translator, on an ACP v2 connection.
    fn with_v2<T>(&self, f: impl FnOnce(&mut Translator) -> T) -> Option<T> {
        lock(&self.v2).as_mut().map(f)
    }

    /// Whether `initialize` advertised a capability, by JSON pointer under
    /// `agentCapabilities` (for example `/loadSession`).
    pub(super) fn advertises(&self, pointer: &str) -> bool {
        lock(&self.initialize)
            .as_ref()
            .and_then(|init| init.pointer(&format!("/agentCapabilities{pointer}")))
            .is_some_and(|value| !matches!(value, Value::Null | Value::Bool(false)))
    }

    /// Send a request and wait for its answer, which the reader follows up as
    /// `follow` says.
    pub(super) async fn request(
        &self,
        method: &str,
        params: Value,
        follow: Follow,
    ) -> Result<Value> {
        self.request_in_order(method, params, follow).await?.0
    }

    /// [`Self::request`], with what holds back the adapter's next lines.
    pub(super) async fn request_in_order(
        &self,
        method: &str,
        params: Value,
        follow: Follow,
    ) -> Result<(Result<Value>, Turnstile)> {
        if method.starts_with("session/") {
            lock(&self.routing).had_session = true;
        }
        let stdio = self.advertises("/mcpCapabilities/stdio");
        let (method, params, asked) = match lock(&self.v2).as_mut() {
            Some(v2) => v2.request(method, params, stdio)?,
            None => (method.to_owned(), params, Asked::Plain),
        };
        let method = method.as_str();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        let pending = PendingRequest {
            reply,
            follow,
            asked,
        };
        lock(&self.pending).insert(id, pending);
        // Dropped before the frame is queued (exit, error or cancel): the
        // adapter can never answer this id, so forget it.
        let unsent = Unsent {
            pending: &self.pending,
            id,
            armed: true,
        };
        if !self.is_alive() {
            return Err(AgentHostError::ProviderExited(format!(
                "{} adapter has exited",
                self.provider.as_str()
            )));
        }
        self.write(rpc::request_line(id, method, &params)).await?;
        unsent.sent();
        match answer.await {
            Ok((Ok(result), turnstile)) => Ok((Ok(result), turnstile)),
            Ok((Err(mut error), turnstile)) => {
                redact_value(&mut error, &self.secrets);
                let error = AgentHostError::Provider(error.to_string());
                Ok((Err(error), turnstile))
            }
            Err(_) => Err(AgentHostError::ProviderExited(format!(
                "{} adapter exited before answering {method}",
                self.provider.as_str()
            ))),
        }
    }

    pub(super) async fn notify(&self, method: &str, params: &Value) -> Result<()> {
        self.write(rpc::notification_line(method, params)).await?;
        if method == "session/cancel"
            && let Some(session_id) = rpc::session_id_of(params)
        {
            self.with_v2(|v2| v2.cancel(session_id));
        }
        Ok(())
    }

    /// Queue whole lines, such as those of [`ClientTools`].
    pub(super) async fn write_all(&self, lines: Vec<String>) -> Result<()> {
        for line in lines {
            self.write(line).await?;
        }
        Ok(())
    }

    /// The agent withdrew a request (`$/cancel_request`), such as a question
    /// answered elsewhere: answer it as cancelled and tell clients. An ACP v1
    /// agent takes back only what it asks of an MCP server.
    async fn withdraw(&self, request_id: &Value, events: &ProviderEventSink) {
        if let Some(answer) = self.client_tools.stop_listening(self.number, request_id) {
            if let Err(error) = self.write(answer).await {
                tracing::debug!(%error, "could not end an agent's subscription");
            }
            return;
        }
        let open = lock(&self.routing)
            .inbound
            .get(&rpc::request_key(request_id))
            .cloned();
        let Some(open) = open.filter(|open| self.is_v2() || open.method == MESSAGE_METHOD) else {
            return;
        };
        let answer = super::cancelled_answer(&open.method);
        if let Err(error) = self.respond(&open.session_id, &open.id, &answer).await {
            tracing::debug!(%error, "could not answer a withdrawn agent request");
            return;
        }
        let mut params = super::settled_params(&open.id, &open.method, &answer);
        params["withdrawn"] = json!(true);
        let settled = ProviderEvent::Notification {
            session_id: open.session_id,
            method: REQUEST_SETTLED_METHOD.to_owned(),
            params,
        };
        send(events, settled).await;
    }

    /// Answer an agent request. Fails with `NotFound` unless it is open and
    /// belongs to `session_id`.
    pub(super) async fn respond(
        &self,
        session_id: &SessionId,
        id: &Value,
        outcome: &std::result::Result<Value, Value>,
    ) -> Result<()> {
        let key = rpc::request_key(id);
        let is_open = |routing: &Routing| {
            routing
                .inbound
                .get(&key)
                .is_some_and(|open| &open.session_id == session_id)
        };
        let not_found = || AgentHostError::NotFound(format!("open agent request {key}"));
        if !is_open(&lock(&self.routing)) {
            return Err(not_found());
        }
        // Room in the queue first: a caller dropped while waiting leaves the
        // request open, to answer again or to settle on cancel.
        let writer = lock(&self.stdin).clone();
        let permit = match &writer {
            Some(writer) => writer.reserve().await.ok(),
            None => None,
        };
        let Some(permit) = permit else {
            return Err(AgentHostError::ProviderExited(format!(
                "{} adapter stdin is closed",
                self.provider.as_str()
            )));
        };
        {
            let mut routing = lock(&self.routing);
            if !is_open(&routing) {
                return Err(not_found());
            }
            routing.inbound.remove(&key);
        }
        let mut line = rpc::response_line(id, outcome);
        line.push('\n');
        permit.send(line);
        Ok(())
    }

    /// The open agent requests of one session. They stay open until each is
    /// answered through [`AdapterProcess::respond`].
    pub(super) fn open_requests(&self, session_id: &SessionId) -> Vec<InboundRequest> {
        let routing = lock(&self.routing);
        routing
            .inbound
            .values()
            .filter(|open| &open.session_id == session_id)
            .cloned()
            .collect()
    }

    /// Answer a host session's open requests as cancelled, per ACP, and tell
    /// clients that the host did. `only` limits it to the requests of one
    /// adapter session; its flag also takes those that name none.
    pub(super) async fn settle(
        &self,
        session_id: &SessionId,
        only: Option<(&str, bool)>,
        events: &ProviderEventSink,
    ) {
        // Each request stays open until its own answer is queued, so a
        // settlement that is cancelled part way can simply run again.
        for open in self.open_requests(session_id) {
            let wanted = match (only, open.agent_session.as_deref()) {
                (None, _) => true,
                (Some((_, unnamed)), None) => unnamed,
                (Some((id, _)), Some(asking)) => asking == id,
            };
            if !wanted {
                continue;
            }
            let answer = super::cancelled_answer(&open.method);
            if let Err(error) = self.respond(session_id, &open.id, &answer).await {
                // Answered by a client meanwhile, or the adapter is gone.
                tracing::debug!(%error, "could not settle agent request");
                continue;
            }
            send(
                events,
                ProviderEvent::Notification {
                    session_id: session_id.clone(),
                    method: REQUEST_SETTLED_METHOD.to_owned(),
                    params: super::settled_params(&open.id, &open.method, &answer),
                },
            )
            .await;
        }
    }

    /// Whether an adapter session id is routed to this host session.
    pub(super) fn routes(&self, provider_session_id: &str, session_id: &SessionId) -> bool {
        lock(&self.routing)
            .routes
            .get(provider_session_id)
            .is_some_and(|route| &route.session_id == session_id)
    }

    /// Whether this process runs a host session, under this adapter session id if
    /// one is given.
    fn runs(&self, session_id: &SessionId, named: Option<&str>) -> bool {
        match named {
            Some(id) => self.routes(id, session_id),
            None => {
                let routing = lock(&self.routing);
                let mut routes = routing.routes.values();
                routes.any(|route| &route.session_id == session_id)
            }
        }
    }

    /// Route an adapter session id to a host session. Returns `false`, and
    /// changes nothing, when another host session already has it.
    pub(super) fn register(
        &self,
        provider_session_id: &str,
        session_id: SessionId,
        owner: OwnerId,
    ) -> bool {
        let mut routing = lock(&self.routing);
        if routing.routes.contains_key(provider_session_id) {
            return false;
        }
        routing
            .routes
            .insert(provider_session_id.to_owned(), Route { session_id, owner });
        true
    }

    /// Whether a host session's history is still being replayed. One that its
    /// caller gave up on is not.
    fn is_replaying(&self, session_id: &SessionId) -> bool {
        lock(&self.pending).values().any(|pending| {
            matches!(&pending.follow, Follow::Replay(id, _) if id == session_id)
                && !pending.reply.is_closed()
        })
    }

    /// Hold the process open while an operation is in flight; see
    /// [`AdapterProcess::is_idle`].
    /// `None` when the process is dead or already retiring.
    pub(super) fn lease(self: &Arc<Self>) -> Option<Lease> {
        let mut leases = lock(&self.leases);
        if !self.is_alive() {
            return None;
        }
        *leases += 1;
        Some(Lease(Arc::clone(self)))
    }

    /// No sessions routed and no operation in flight.
    pub(super) fn is_idle(&self) -> bool {
        *lock(&self.leases) == 0 && self.session_count() == 0
    }

    /// Send a request whose answer nobody waits for (cleanup), so the answer
    /// is consumed instead of surfacing as a stray response.
    async fn send_unawaited(&self, method: &str, params: &Value) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, _answer) = oneshot::channel();
        lock(&self.pending).insert(
            id,
            PendingRequest {
                reply,
                follow: Follow::Nothing,
                asked: Asked::Plain,
            },
        );
        if let Err(error) = self.write(rpc::request_line(id, method, params)).await {
            lock(&self.pending).remove(&id);
            tracing::debug!(%error, method, "adapter cleanup request failed");
        }
    }

    /// Close an adapter session that no host session has.
    pub(super) async fn close_unowned(&self, provider_session_id: &str) {
        let routed = lock(&self.routing).routes.contains_key(provider_session_id);
        if !routed && self.advertises("/sessionCapabilities/close") {
            let params = json!({ "sessionId": provider_session_id });
            self.send_unawaited("session/close", &params).await;
        }
    }

    /// The adapter session routed to `session_id`, if it is only one.
    pub(super) fn only_route(&self, session_id: &SessionId) -> Option<String> {
        let routing = lock(&self.routing);
        let routes = routing.routes.iter();
        let mut own = routes.filter(|(_, route)| &route.session_id == session_id);
        let (id, _) = own.next()?;
        own.next().is_none().then(|| id.clone())
    }

    /// Drop every route that points at `session_id`.
    pub(super) fn unregister_session(&self, session_id: &SessionId) {
        let mut routing = lock(&self.routing);
        routing
            .routes
            .retain(|_, route| &route.session_id != session_id);
        self.with_v2(|v2| v2.retain(|id| routing.routes.contains_key(id)));
    }

    /// Drop the route of `provider_session_id` and those of its subagents,
    /// only while it still belongs to `session_id`: a later session that
    /// resumed the same adapter session keeps its own route.
    pub(super) fn unregister(&self, provider_session_id: &str, session_id: &SessionId) {
        let mut routing = lock(&self.routing);
        if routing
            .routes
            .get(provider_session_id)
            .is_some_and(|route| &route.session_id == session_id)
        {
            routing
                .routes
                .retain(|_, route| &route.session_id != session_id);
            self.with_v2(|v2| v2.retain(|id| routing.routes.contains_key(id)));
        }
    }

    /// Whether every session on this process is one owner's.
    pub(super) fn has_single_owner(&self) -> bool {
        let pending = lock(&self.pending);
        !single_owner_targets(&pending, &lock(&self.routing)).is_empty()
    }

    /// The host sessions on this process.
    pub(super) fn sessions(&self) -> BTreeSet<SessionId> {
        let routing = lock(&self.routing);
        let routes = routing.routes.values();
        routes.map(|route| route.session_id.clone()).collect()
    }

    pub(super) fn session_count(&self) -> usize {
        lock(&self.routing).routes.len()
    }

    /// Queue one whole frame. The writer task owns stdin, so a caller that is
    /// cancelled mid-write can never leave half a frame in the pipe.
    async fn write(&self, mut line: String) -> Result<()> {
        line.push('\n');
        // Bounded: a stalled adapter makes callers wait, not the host's memory
        // grow. A caller dropped while waiting sends nothing, never half a frame.
        let writer = lock(&self.stdin).clone();
        let sent = match writer {
            Some(writer) => writer.send(line).await.is_ok(),
            None => false,
        };
        if sent {
            return Ok(());
        }
        Err(AgentHostError::ProviderExited(format!(
            "{} adapter stdin is closed",
            self.provider.as_str()
        )))
    }

    /// Close stdin, give the adapter `grace` to exit, then kill its process
    /// group (Unix) or the process itself.
    ///
    /// The group is signalled even when the adapter exits on its own, so tools
    /// it started that outlive it are stopped too. What left the group is
    /// stopped last, where the system tells which programs those are.
    pub(super) async fn shutdown(&self, grace: Duration) {
        // Closing the queue lets the writer flush what is queued, then EOF.
        drop(lock(&self.stdin).take());
        if !self.wait_exit(grace).await {
            self.signal_group("-TERM").await;
            let _exited = self.wait_exit(grace).await;
        }
        // Whatever is left of the group, the leader included, goes now.
        self.signal_group("-KILL").await;
        self.kill.notify_one();
        let _exited = self.wait_exit(grace).await;
        self.stop_detached().await;
    }

    /// Stop what the adapter started outside its process group. Once for each
    /// adapter; a second caller waits for the first.
    async fn stop_detached(&self) {
        let stop = || async {
            let observation = self.exit_uncertainty.observing(self._update_lease.clone());
            let scope = detached::stop(&self.run, self.grace, self._update_lease.clone()).await;
            observation.finish(scope == ScopeObservation::NoMembersObserved);
            scope
        };
        self.detached.get_or_init(stop).await;
    }

    pub(super) fn update_lease(&self) -> UpdateLease {
        self._update_lease.clone()
    }

    /// Whether the existing detached cleanup attempt ended. Its scoped
    /// observation is not proof that all descendants or remote work stopped.
    pub(super) fn is_over(&self) -> bool {
        self.detached.initialized()
    }

    /// How it ended, and the last it said, when it never got to a session.
    pub(super) fn why_not_started(&self) -> Option<String> {
        let exit = self.exit.borrow().clone()?;
        let said = lock(&self.routing).last_words.join(" / ");
        Some(if said.is_empty() {
            exit
        } else {
            format!("{exit}; it said: {said}")
        })
    }

    /// Wait up to `limit` for the adapter to exit; `true` once it has.
    async fn wait_exit(&self, limit: Duration) -> bool {
        let mut exit = self.exit.clone();
        tokio::time::timeout(limit, exit.wait_for(Option::is_some))
            .await
            .is_ok_and(|seen| seen.is_ok())
    }

    /// Done once it has exited and what it started in its group is killed.
    pub(super) fn exited(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut exit = self.exit.clone();
        async move { drop(exit.wait_for(Option::is_some).await) }
    }

    /// Signal the whole process group, so tools the agent started go too.
    /// Uses the system `kill` because this crate keeps no libc binding.
    #[cfg(unix)]
    async fn signal_group(&self, signal: &str) {
        signal_group(self.pid, signal).await;
    }

    /// Without process groups, ask the watcher to kill the adapter itself.
    #[cfg(not(unix))]
    async fn signal_group(&self, _signal: &str) {
        self.kill.notify_one();
    }
}

#[cfg(unix)]
async fn signal_group(pid: Option<u32>, signal: &str) {
    let Some(pid) = pid else { return };
    let result = Command::new("kill")
        .args([signal, "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    if let Err(error) = result {
        tracing::debug!(%error, signal, "adapter process group signal failed");
    }
}

/// Own the child and act when it exits, whether or not its stdout closed (a
/// tool can keep it open): mark the process dead, fail what waits on it, kill
/// what is left of its group and what it started outside it, and tell its
/// sessions.
async fn watch_exit(
    mut child: Child,
    kill: Arc<Notify>,
    exited: watch::Sender<Option<String>>,
    output_done: impl Future<Output = bool>,
    exit_observation: ExitObservation,
    process: Arc<AdapterProcess>,
    events: ProviderEventSink,
) {
    let provider = process.provider.as_str();
    let status = tokio::select! {
        status = child.wait() => status,
        () = kill.notified() => {
            if let Err(error) = child.start_kill() {
                tracing::debug!(%error, "adapter kill failed");
            }
            child.wait().await
        }
    };
    let reaped = status.is_ok();
    let reason = match status {
        Ok(status) => format!("{provider} adapter exited: {status}"),
        Err(error) => format!("{provider} adapter exit unknown: {error}"),
    };
    // Let the reader deliver what the adapter wrote before it exited; a tool
    // holding stdout open only delays this by the bound.
    let drained = tokio::time::timeout(STDOUT_DRAIN, output_done)
        .await
        .is_ok_and(|observed| observed);
    process.alive.store(false, Ordering::Release);
    // Fail every waiting host request; dropping the senders does that.
    lock(&process.pending).clear();
    process.with_v2(Translator::clear);
    #[cfg(unix)]
    signal_group(process.pid, "-KILL").await;
    let sessions: BTreeSet<SessionId> = {
        let mut routing = lock(&process.routing);
        routing.inbound.clear();
        routing
            .routes
            .drain()
            .map(|(_, route)| route.session_id)
            .collect()
    };
    exited.send_replace(Some(reason.clone()));
    // Neither waits for the other: a program can take its time to end, and a
    // full sink to take the news.
    let tell = async {
        for session_id in sessions {
            let reason = reason.clone();
            send(&events, ProviderEvent::Exited { session_id, reason }).await;
        }
    };
    tokio::join!(tell, process.stop_detached());
    exit_observation.finish(reaped && drained);
}

/// `value` as an absolute path when it names something relative to `base`.
/// A `program` without a path separator is left for `PATH` to find, and an
/// argument without one counts only when it names a file: `work` in `--profile
/// work` must not become a path because Labby's folder holds a folder of that
/// name.
pub(super) fn anchored(value: &str, base: &std::path::Path, program: bool) -> String {
    let path = std::path::Path::new(value);
    let found = base.join(path);
    let names_it = if path.components().count() > 1 {
        found.exists()
    } else {
        !program && found.is_file()
    };
    if path.is_absolute() || !names_it {
        return value.to_owned();
    }
    found.to_string_lossy().into_owned()
}

/// Own stdin and write whole frames in order until the queue closes.
/// A write failure stops the adapter, so requests already queued fail through
/// the exit watcher instead of waiting forever.
fn spawn_writer(
    mut stdin: ChildStdin,
    kill: Arc<Notify>,
    lease: UpdateLease,
) -> mpsc::Sender<String> {
    let (frames, mut queue) = mpsc::channel::<String>(OUTBOUND_FRAMES);
    tokio::spawn(async move {
        let _lease = lease;
        while let Some(frame) = queue.recv().await {
            let written = async {
                stdin.write_all(frame.as_bytes()).await?;
                stdin.flush().await
            };
            if let Err(error) = written.await {
                tracing::debug!(%error, "adapter stdin closed");
                kill.notify_one();
                break;
            }
        }
    });
    frames
}

/// The host sessions a message without a known `sessionId` may go to: every
/// session on the process when they all share one owner, else none. A session
/// the adapter is still opening counts too: the message may be about it.
/// Callers take the pending lock before the routing lock, as the reader does.
fn single_owner_targets(pending: &Pending, routing: &Routing) -> Vec<SessionId> {
    let opening = pending
        .values()
        .filter_map(|request| match &request.follow {
            Follow::Register(_, owner) => Some(owner),
            _ => None,
        });
    let mut owners = routing
        .routes
        .values()
        .map(|route| &route.owner)
        .chain(opening);
    let Some(first) = owners.next() else {
        return Vec::new();
    };
    if owners.all(|owner| owner == first) {
        // A session with subagents has several routes.
        let targets: BTreeSet<SessionId> = routing
            .routes
            .values()
            .map(|route| route.session_id.clone())
            .collect();
        targets.into_iter().collect()
    } else {
        Vec::new()
    }
}

/// Where an adapter message goes: the session its `sessionId` names, or, when
/// it names none, the process's sessions if they share one owner. A message
/// naming a session that is not (or no longer) routed goes nowhere, so a
/// closed session's late messages never reach another owner.
fn targets_for(pending: &Pending, routing: &Routing, params: &Value) -> Vec<SessionId> {
    match rpc::session_id_of(params) {
        Some(id) => routing
            .routes
            .get(id)
            .map(|route| route.session_id.clone())
            .into_iter()
            .collect(),
        None => single_owner_targets(pending, routing),
    }
}

/// A `subagent_update`'s child session id and its state's name.
fn subagent_of<'a>(method: &str, params: &'a Value) -> Option<(&'a str, Option<&'a str>)> {
    let update = params
        .get("update")
        .filter(|_| method == "session/update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("subagent_update") {
        return None;
    }
    let state = update.pointer("/state/state").and_then(Value::as_str);
    Some((rpc::session_id_of(update)?, state))
}

/// Route a subagent's messages where its owner's go. An id that is already
/// routed keeps its route.
fn route_subagent(routing: &mut Routing, params: &Value, child: &str) {
    let Some(route) = rpc::session_id_of(params).and_then(|owner| routing.routes.get(owner)) else {
        return;
    };
    let route = route.clone();
    let routed = routing
        .routes
        .values()
        .filter(|other| other.session_id == route.session_id)
        .count();
    if routing.routes.contains_key(child) {
        return;
    }
    if routed > super::MAX_SUBAGENTS {
        tracing::warn!(session = %route.session_id, "too many subagents; one is not followed");
        return;
    }
    routing.routes.insert(child.to_owned(), route);
}

async fn read_stdout(
    stdout: tokio::process::ChildStdout,
    process: Arc<AdapterProcess>,
    events: ProviderEventSink,
    drained: oneshot::Sender<()>,
) {
    let _stops = StopAtEnd(Arc::clone(&process));
    let provider = process.provider.as_str();
    let mut stdout = BufReader::new(stdout);
    loop {
        let line = match read_line(&mut stdout, MAX_FRAME_BYTES, Overflow::Stop).await {
            Ok(Some((_, true))) => {
                tracing::warn!(
                    provider,
                    limit = MAX_FRAME_BYTES,
                    "adapter stdout line too long"
                );
                let line = format!(
                    "adapter output line over {MAX_FRAME_BYTES} bytes; stopping the adapter"
                );
                broadcast(
                    &process,
                    &events,
                    OUTPUT_METHOD,
                    json!({ "line": line, "truncated": true }),
                )
                .await;
                break;
            }
            Ok(Some((line, false))) => line,
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(provider, %error, "adapter stdout read failed");
                break;
            }
        };
        process.heard.send_replace(());
        // Bytes that are not UTF-8 are replaced, as on stderr: they say nothing
        // about the rest of the line, nor about the adapter's other sessions.
        let line = String::from_utf8_lossy(&line);
        if line.trim().is_empty() {
            continue;
        }
        match rpc::classify(&line) {
            Incoming::Response { id, mut outcome } => {
                match &mut outcome {
                    Ok(answer) | Err(answer) => hide(answer, &process.secrets),
                }
                let created = outcome
                    .as_ref()
                    .ok()
                    .and_then(|result| result.get("sessionId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                // Under one lock, so the owner of a session being opened is
                // always counted, as waiting or as routed. A repeated id keeps
                // its first route; the start then refuses this one.
                let (pending, abandoned) = {
                    let mut waiting = lock(&process.pending);
                    let pending = waiting.remove(&id);
                    let mut abandoned = None;
                    if let Some(PendingRequest {
                        reply,
                        follow: Follow::Register(session_id, owner),
                        ..
                    }) = &pending
                        && let Some(created) = created
                    {
                        if reply.is_closed() {
                            abandoned = Some(created);
                        } else {
                            process.register(&created, session_id.clone(), owner.clone());
                        }
                    }
                    if let Some(PendingRequest {
                        reply,
                        follow: Follow::Replay(_, opened) | Follow::Resume(opened),
                        ..
                    }) = &pending
                        && reply.is_closed()
                    {
                        abandoned = Some(opened.clone());
                    }
                    (pending, abandoned)
                };
                let Some(pending) = pending else {
                    let outcome = match outcome {
                        Ok(result) => json!({ "result": result }),
                        Err(error) => json!({ "error": error }),
                    };
                    let mut notice = json!({ "id": id, "outcome": outcome });
                    redact_value(&mut notice, &process.secrets);
                    broadcast(&process, &events, STRAY_RESPONSE_METHOD, notice).await;
                    continue;
                };
                let listed = match (&pending.asked, &mut outcome) {
                    (Asked::Setup(asked), Ok(result)) => v2::setup(asked.as_deref(), result),
                    _ => None,
                };
                if let Follow::Replay(session_id, _) = &pending.follow {
                    let (method, params) = match &outcome {
                        // The caller gave up on this one. What came of it until
                        // now is not part of a later load of the same session.
                        _ if pending.reply.is_closed() => (HISTORY_STARTED_METHOD, json!({})),
                        Ok(_) => (HISTORY_LOADED_METHOD, json!({})),
                        Err(_) => (HISTORY_LOADED_METHOD, json!({"failed": true})),
                    };
                    let over = ProviderEvent::Notification {
                        session_id: session_id.clone(),
                        method: method.to_owned(),
                        params,
                    };
                    if method == HISTORY_LOADED_METHOD || process.is_replaying(session_id) {
                        send(&events, over).await;
                    }
                }
                if let (Follow::Prompt(session_id, turn), Asked::Prompt(_), Ok(result)) =
                    (&pending.follow, &pending.asked, &outcome)
                    && let Some(message) = result.get("messageId").filter(|id| id.is_string())
                {
                    let taken = ProviderEvent::Notification {
                        session_id: session_id.clone(),
                        method: super::PROMPT_TAKEN_METHOD.to_owned(),
                        params: json!({"messageId": message, "turnId": turn}),
                    };
                    send(&events, taken).await;
                }
                if let (Follow::Prompt(session_id, _), Err(error)) = (&pending.follow, &outcome)
                    && (error.pointer("/data/rateLimit").is_some()
                        || crate::accounts::refused_at_limit(&json!({"error": error})))
                {
                    let limit = error.pointer("/data/rateLimit");
                    let limited = ProviderEvent::Notification {
                        session_id: session_id.clone(),
                        method: super::RATE_LIMITED_METHOD.to_owned(),
                        params: json!({"error": {"code": error["code"], "data": {"rateLimit": limit}}}),
                    };
                    send(&events, limited).await;
                }
                // Not when another owner's session has joined it meanwhile.
                if let (Follow::Tell(session_id, method), Ok(result)) = (&pending.follow, &outcome)
                    && process.has_single_owner()
                {
                    let told = ProviderEvent::Notification {
                        session_id: session_id.clone(),
                        method: (*method).to_owned(),
                        params: result.clone(),
                    };
                    send(&events, told).await;
                }
                if let Some(created) = abandoned {
                    // The caller gave up (timeout or cancel): close the
                    // session it will never own instead of routing it. One a
                    // session already has stays open for that one.
                    process.close_unowned(&created).await;
                    continue;
                }
                if let Some((method, params)) = listed {
                    deliver(&process, &events, method, params).await;
                }
                match (pending.asked, outcome) {
                    // Its work has only begun: the answer waits for its end.
                    (Asked::Prompt(session_id), Ok(result)) => {
                        let opened = process.with_v2(|v2| {
                            // A dead one never says that the work has ended.
                            let alive = process.is_alive();
                            alive.then(|| v2.prompt_taken(&session_id, &result, pending.reply))
                        });
                        if let Some(opened) = opened.flatten().flatten() {
                            let _dropped = opened.await;
                        }
                    }
                    (_, outcome) => {
                        let (turnstile, opened) = Turnstile::new();
                        // An asker that is gone, now or before it looks at the
                        // answer, drops the turnstile with it.
                        if pending.reply.send((outcome, turnstile)).is_ok() {
                            let _dropped = opened.await;
                        }
                    }
                }
            }
            Incoming::StrayResponse(mut notice) => {
                redact_value(&mut notice, &process.secrets);
                broadcast(&process, &events, STRAY_RESPONSE_METHOD, notice).await;
            }
            Incoming::Request {
                id,
                method,
                mut params,
            } => {
                if let Some(error) = unadvertised(&method, &params) {
                    // ACP: answer what the host never offered instead of
                    // leaving the agent waiting on a client that cannot.
                    let answer = rpc::response_line(&id, &Err(error));
                    if let Err(error) = process.write(answer).await {
                        tracing::debug!(%error, "could not refuse agent request");
                    }
                    continue;
                }
                let called = if method == MESSAGE_METHOD {
                    let taken = process.client_tools.take(
                        process.number,
                        &id,
                        &params,
                        |session, named| process.runs(session, named),
                    );
                    match taken {
                        Taken::Answered(lines) => {
                            if let Err(error) = process.write_all(lines).await {
                                tracing::debug!(%error, "could not answer an agent's MCP request");
                            }
                            continue;
                        }
                        Taken::Call(session_id) => Some(session_id),
                    }
                } else {
                    None
                };
                hide(&mut params, &process.secrets);
                let target = {
                    let pending = lock(&process.pending);
                    let mut routing = lock(&process.routing);
                    let target = called
                        .or_else(|| targets_for(&pending, &routing, &params).into_iter().next());
                    if let Some(session_id) = &target {
                        routing.inbound.insert(
                            rpc::request_key(&id),
                            InboundRequest {
                                session_id: session_id.clone(),
                                agent_session: rpc::session_id_of(&params).map(str::to_owned),
                                id: id.clone(),
                                method: method.clone(),
                            },
                        );
                    }
                    target
                };
                match target {
                    Some(session_id) => {
                        if method == "session/request_permission" {
                            process.with_v2(|v2| v2.permission(&mut params));
                        }
                        send(
                            &events,
                            ProviderEvent::Request {
                                session_id,
                                request_id: id,
                                method,
                                params,
                            },
                        )
                        .await
                    }
                    None => {
                        tracing::warn!(
                            provider,
                            method,
                            "agent request for an unknown session refused"
                        );
                        let answer = rpc::response_line(
                            &id,
                            &Err(rpc::error_object(-32602, "unknown session")),
                        );
                        if let Err(error) = process.write(answer).await {
                            tracing::debug!(%error, "could not refuse agent request");
                        }
                    }
                }
            }
            Incoming::Notification { method, mut params } => {
                hide(&mut params, &process.secrets);
                if method == v2::CANCEL_REQUEST_METHOD {
                    let id = params.get("requestId").unwrap_or(&Value::Null);
                    process.withdraw(id, &events).await;
                    continue;
                }
                deliver(&process, &events, method, params).await;
            }
            Incoming::Invalid(text) => {
                let (line, truncated) = redact_line(&text, &process.secrets);
                broadcast(
                    &process,
                    &events,
                    OUTPUT_METHOD,
                    json!({ "line": line, "truncated": truncated }),
                )
                .await;
            }
        }
    }
    let _watcher_gone = drained.send(());
}

/// Stops an adapter whose output is no longer read, a panic of the reader
/// included: it can't answer anything. The exit watcher does the rest.
struct StopAtEnd(Arc<AdapterProcess>);

impl Drop for StopAtEnd {
    fn drop(&mut self) {
        self.0.kill.notify_one();
    }
}

/// Hand an adapter notification to the sessions it is for.
async fn deliver(
    process: &AdapterProcess,
    events: &ProviderEventSink,
    method: String,
    params: Value,
) {
    let subagent = subagent_of(&method, &params);
    let targets = {
        let pending = lock(&process.pending);
        let mut routing = lock(&process.routing);
        if let Some((child, _)) = subagent {
            route_subagent(&mut routing, &params, child);
        }
        targets_for(&pending, &routing, &params)
    };
    if targets.is_empty() {
        tracing::warn!(
            provider = process.provider.as_str(),
            method,
            "adapter notification for an unknown session"
        );
        return;
    }
    let stopped = match subagent {
        Some((child, Some("idle"))) => Some(child.to_owned()),
        _ => None,
    };
    // Only for a routed session, so the translator keeps nothing for others.
    let (notices, opened) = match lock(&process.v2).as_mut() {
        Some(v2) if method == v2::UPDATE_METHOD => {
            let adapter_session = params.get("sessionId").and_then(Value::as_str);
            let adapter_session = adapter_session.unwrap_or_default().to_owned();
            (v2.update(params), v2.opened(&adapter_session))
        }
        _ => (vec![(method, params)], Vec::new()),
    };
    for session_id in targets {
        for (method, params) in &notices {
            send(
                events,
                ProviderEvent::Notification {
                    session_id: session_id.clone(),
                    method: method.clone(),
                    params: params.clone(),
                },
            )
            .await;
        }
        // The turn a stopped subagent asked in is over, so nobody can answer
        // what it left open. A replayed stop is an old one, and says nothing
        // of what it asks now.
        if let Some(child) = &stopped
            && !process.is_replaying(&session_id)
            && process.routes(child, &session_id)
        {
            process
                .settle(&session_id, Some((child, false)), events)
                .await;
        }
    }
    for opened in opened {
        let _dropped = opened.await;
    }
}

/// The error for an agent request that has params no ACP method takes, or that
/// the host's `initialize` did not offer, if it is one. The host advertises neither the file system nor
/// terminals (the agents use their own), and only the form and URL
/// elicitation modes.
fn unadvertised(method: &str, params: &Value) -> Option<Value> {
    if !params.is_object() && !params.is_null() {
        return Some(rpc::error_object(-32602, "params must be an object"));
    }
    if method.starts_with("fs/") || method.starts_with("terminal/") {
        return Some(rpc::error_object(-32601, "Method not found"));
    }
    let mode = params.get("mode").and_then(Value::as_str);
    if method == "elicitation/create" && !matches!(mode, Some("form" | "url")) {
        return Some(rpc::error_object(
            -32602,
            "elicitation mode not advertised by the client",
        ));
    }
    None
}

async fn read_stderr(
    stderr: tokio::process::ChildStderr,
    process: Arc<AdapterProcess>,
    events: ProviderEventSink,
) {
    let mut stderr = BufReader::new(stderr);
    while let Ok(Some((text, cut))) =
        read_line(&mut stderr, MAX_STDERR_BYTES, Overflow::Drain).await
    {
        let text = String::from_utf8_lossy(&text);
        if text.trim().is_empty() {
            continue;
        }
        let (line, truncated) = redact_line(&text, &process.secrets);
        {
            let mut routing = lock(&process.routing);
            if !routing.had_session {
                routing.last_words.push(line.clone());
                if routing.last_words.len() > LAST_WORDS {
                    routing.last_words.remove(0);
                }
            }
        }
        broadcast(
            &process,
            &events,
            STDERR_METHOD,
            json!({ "line": line, "truncated": truncated || cut }),
        )
        .await;
    }
}

/// What [`read_line`] does with the rest of a line longer than its limit.
#[derive(Clone, Copy)]
enum Overflow {
    /// Return at once: the caller stops reading, so waiting for the line's
    /// end (which may never come) would only delay that.
    Stop,
    /// Read and drop the rest, `limit` bytes at a time, then go on.
    Drain,
}

/// Read one line, without its line ending, keeping at most `limit` bytes of
/// it; `None` at the end of input. The flag says whether the line was longer;
/// `overflow` says what happens to its rest.
async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
    overflow: Overflow,
) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut line = Vec::new();
    let bound = u64::try_from(limit).unwrap_or(u64::MAX);
    if (&mut *reader)
        .take(bound.saturating_add(1))
        .read_until(b'\n', &mut line)
        .await?
        == 0
    {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        return Ok(Some((line, false)));
    }
    if line.len() <= limit {
        // The last line, with no ending.
        return Ok(Some((line, false)));
    }
    // Only a trailing CR can still be part of a legal line ending.
    if line.last() == Some(&b'\r') && reader.fill_buf().await?.first() == Some(&b'\n') {
        reader.consume(1);
        line.pop();
        return Ok(Some((line, false)));
    }
    line.truncate(limit);
    if matches!(overflow, Overflow::Stop) {
        return Ok(Some((line, true)));
    }
    let mut rest = Vec::new();
    loop {
        rest.clear();
        let read = (&mut *reader)
            .take(bound)
            .read_until(b'\n', &mut rest)
            .await?;
        if read == 0 || rest.last() == Some(&b'\n') {
            return Ok(Some((line, true)));
        }
    }
}

/// Send a process-level notice to the sessions that may see it, or log it.
async fn broadcast(
    process: &AdapterProcess,
    events: &ProviderEventSink,
    method: &str,
    params: Value,
) {
    let (targets, had_session) = {
        let pending = lock(&process.pending);
        let routing = lock(&process.routing);
        (
            single_owner_targets(&pending, &routing),
            routing.had_session,
        )
    };
    if targets.is_empty() {
        // Before its first session this is why an agent does not start. Later
        // it can be part of a chat, which is no matter for the log.
        let line = params["line"].as_str().filter(|_| !had_session);
        tracing::info!(
            provider = process.provider.as_str(),
            method,
            bytes = params.to_string().len(),
            line,
            "adapter notice with no session to receive it"
        );
    }
    for session_id in targets {
        send(
            events,
            ProviderEvent::Notification {
                session_id,
                method: method.to_owned(),
                params: params.clone(),
            },
        )
        .await;
    }
}

async fn send(events: &ProviderEventSink, event: ProviderEvent) {
    if events.send(event).await.is_err() {
        tracing::debug!("provider event sink closed");
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a provider's command was found, for health checks.
pub(super) fn find_command(command: &str) -> Option<PathBuf> {
    let path = std::path::Path::new(command);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .map(str::to_owned)
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        extensions
            .iter()
            .map(|ext| dir.join(format!("{command}{ext}")))
            .find(|candidate| candidate.is_file())
    })
}

#[cfg(test)]
mod line_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowlisted_env_is_inherited() {
        let env = inherited_env([
            ("PATH".to_owned(), "/bin".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), "not-real".to_owned()),
            ("HOME".to_owned(), "/h".to_owned()),
            ("PATH".to_owned(), "/other".to_owned()),
        ]);
        assert_eq!(
            env,
            vec![
                ("HOME".to_owned(), "/h".to_owned()),
                ("PATH".to_owned(), "/bin".to_owned())
            ]
        );
    }

    #[test]
    fn unknown_session_messages_go_only_to_a_single_owner() {
        let mut routing = Routing::default();
        assert_eq!(
            single_owner_targets(&Pending::new(), &routing),
            Vec::<SessionId>::new()
        );
        routing.routes.insert(
            "a".into(),
            Route {
                session_id: SessionId::new("h1"),
                owner: OwnerId::new("jake"),
            },
        );
        routing.routes.insert(
            "b".into(),
            Route {
                session_id: SessionId::new("h2"),
                owner: OwnerId::new("jake"),
            },
        );
        assert_eq!(
            targets_for(&Pending::new(), &routing, &json!({ "sessionId": "a" })),
            vec![SessionId::new("h1")]
        );
        assert_eq!(targets_for(&Pending::new(), &routing, &json!({})).len(), 2);
        assert_eq!(
            targets_for(&Pending::new(), &routing, &json!({ "sessionId": "closed" })),
            Vec::<SessionId>::new(),
            "a named but unrouted session goes nowhere, even with one owner"
        );
        routing.routes.insert(
            "c".into(),
            Route {
                session_id: SessionId::new("h3"),
                owner: OwnerId::new("eli"),
            },
        );
        assert_eq!(
            targets_for(&Pending::new(), &routing, &json!({ "sessionId": "zzz" })),
            Vec::<SessionId>::new()
        );
        assert_eq!(
            targets_for(&Pending::new(), &routing, &json!({ "sessionId": "c" })),
            vec![SessionId::new("h3")]
        );
    }

    #[test]
    fn finds_commands_on_path() {
        #[cfg(unix)]
        assert!(find_command("sh").is_some());
        assert!(find_command("labby-no-such-adapter-binary").is_none());
    }

    #[tokio::test]
    async fn lines_are_read_within_their_limit() {
        let mut input: &[u8] = b"short\r\nexactly8\nnine bytes and more\nafter\nlast";
        let mut lines = Vec::new();
        while let Some(line) = read_line(&mut input, 8, Overflow::Drain).await.unwrap() {
            lines.push(line);
        }
        let line = |text: &str, cut| (text.as_bytes().to_vec(), cut);
        assert_eq!(
            lines,
            vec![
                line("short", false),
                line("exactly8", false),
                line("nine byt", true),
                line("after", false),
                line("last", false),
            ]
        );
    }

    /// An oversized stdout frame is reported at once, even when the adapter
    /// never ends the line and keeps its stdout open.
    #[tokio::test]
    async fn an_unended_oversized_line_is_reported_without_waiting_for_its_end() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut reader = BufReader::new(reader);
        let writing = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            writer.write_all(b"0123456789abcdef").await.unwrap();
            // Keep the stream open with no line ending.
            std::future::pending::<()>().await;
        });
        let read = tokio::time::timeout(
            Duration::from_secs(5),
            read_line(&mut reader, 8, Overflow::Stop),
        )
        .await
        .expect("an oversized line returns without its end")
        .unwrap();
        assert_eq!(read, Some((b"01234567".to_vec(), true)));
        writing.abort();
    }
}
