//! ACP provider runtime: spawns and supervises adapter processes, one per
//! account, and implements [`crate::ProviderRuntime`].
//!
//! Ported from the runtime retired in July 2026. Named `provider`, not the
//! retired service's name, so the retired-feature guard keeps that name free.
//!
//! # Processes and accounts
//!
//! - **Codex** runs one `codex-acp` per account, because codex-acp reads
//!   `CODEX_HOME` once per process. The account's whole environment goes to
//!   the process.
//! - **Claude** shares one `claude-agent-acp` across accounts that use the same
//!   config folder. The login (`CLAUDE_CODE_OAUTH_TOKEN` or
//!   `ANTHROPIC_API_KEY`) goes per session in
//!   `_meta.claudeCode.options.env`, which the adapter applies to the Claude
//!   Code process it starts for that session. Any other account variable,
//!   such as `CLAUDE_CONFIG_DIR`, selects the process. The machine's own login
//!   has a process to itself, so what that one says of who is signed in reaches
//!   no session of another account.
//!
//! Options a client gave the session go the same two ways: to Claude in
//! `_meta.claudeCode.options`, and to Codex as its process's `CODEX_CONFIG`,
//! so Codex sessions with different options run in different processes.
//!
//! A process stops when its last session closes.
//!
//! # Messages
//!
//! The runtime is a transparent ACP client. [`ProviderRuntime::request`] and
//! [`ProviderRuntime::notify`] send any method with `sessionId` set to the
//! adapter's own id, so the mapper sends prompts, `session/set_mode` and
//! mid-turn steering (`_session/steering`) the same way, and a steering
//! request can run while a prompt is still waiting. Every agent request
//! (permissions, `elicitation/create` questions, anything else) reaches the
//! host as a [`ProviderEvent::Request`] and waits for
//! [`ProviderRuntime::respond`]: the runtime never approves anything. The one
//! exception is ACP's cancel rule: after `session/cancel`, and when a session
//! closes, the runtime answers that session's open permission requests as
//! `cancelled` and its questions as `cancel`, and tells clients with a
//! [`REQUEST_SETTLED_METHOD`] notification.
//!
//! A session started with `resume` is reopened with `session/load` when the
//! adapter advertises it, so its history replays as ordinary notifications
//! between a [`HISTORY_STARTED_METHOD`] and a [`HISTORY_LOADED_METHOD`]
//! notification, and with `session/resume` otherwise.
//!
//! An agent that takes ACP v2 (with [`ProviderConfig::acp_v2`] on) is
//! translated to and from the v1 messages above at its process, in `v2`.
//!
//! A Claude session that a Claude Code outside the host has open is not
//! resumed, and [`ProviderRuntime::is_held_elsewhere`] tells whether one opened
//! it since; see `writers`.
//!
//! Adapter stderr, non-JSON output and stray answers arrive as notifications
//! named by the constants below, redacted, so no provider notice is lost.

mod client_tools;
mod detached;
mod process;
pub(crate) use process::inherited_env;
mod outside;
mod redact;
mod rpc;
mod stored;
mod v2;
mod writers;
pub(crate) use writers::held_elsewhere;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    ClientCapabilities, ElicitationCapabilities, ElicitationFormCapabilities,
    ElicitationUrlCapabilities, HttpHeader, Implementation, InitializeRequest, McpServer,
    McpServerHttp,
};
use serde_json::{Map, Value, json};
use tokio::sync::{OnceCell, watch};
use tokio::task::JoinHandle;

pub use process::{
    HISTORY_LOADED_METHOD, HISTORY_STARTED_METHOD, LaunchSpec, OUTPUT_METHOD,
    REQUEST_SETTLED_METHOD, STDERR_METHOD, STRAY_RESPONSE_METHOD, not_blank,
};

pub(crate) use client_tools::MESSAGE_METHOD;
pub(crate) use rpc::error_object as rpc_error_object;
pub(crate) use v2::{AGENT_STATE_METHOD, MARK};

/// Most subagents one session's messages are followed for.
pub(crate) const MAX_SUBAGENTS: usize = 1024;

/// Notification method telling clients the session's instructions went at
/// the start of its first prompt, because the agent takes no ACP
/// `systemPrompt`.
pub const INSTRUCTIONS_IN_PROMPT_METHOD: &str = "_labby/instructions_in_prompt";

/// ACP requests whose answers also reach clients, as notifications of the same
/// name.
pub(crate) const AUTH_STATUS_METHOD: &str = "auth/status";
pub(crate) const QUOTA_STATUS_METHOD: &str = "quota/status";
/// Notification method saying which message (`messageId`) the agent took the
/// prompt of a turn (`turnId`) as. Only ACP v2 tells.
pub(crate) const PROMPT_TAKEN_METHOD: &str = "_labby/prompt_taken";
/// The error of a prompt that was refused for the account's limits, which it
/// names. Only from an ACP v1 agent: v2 has it in [`AGENT_STATE_METHOD`].
pub(crate) const RATE_LIMITED_METHOD: &str = "_labby/rate_limited";
/// Tells the mapper which of `fork`, `delete` and `title` the agent offers.
pub(crate) const OFFERS_METHOD: &str = "_labby/offers";

use client_tools::ClientTools;
use process::{AdapterProcess, Follow, Lease};
pub use stored::{ChatStatus, StoredChat, StoredChatQuery, StoredChats};

/// Shuts an adapter down unless initialisation finished, including when the
/// starting future is dropped mid-initialize.
struct SpawnGuard {
    process: Option<Arc<AdapterProcess>>,
    grace: Duration,
}

impl SpawnGuard {
    fn disarm(mut self) {
        self.process = None;
    }
}

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        let Some(process) = self.process.take() else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let grace = self.grace;
                drop(runtime.spawn(async move { process.shutdown(grace).await }));
            }
            Err(_) => {
                tracing::debug!("no runtime to stop an abandoned adapter; kill_on_drop applies")
            }
        }
    }
}

/// What became of an agent started with one ACP version.
enum Launch {
    Ready(Arc<AdapterProcess>),
    /// It answered that it does not speak v2: an error, or version 1.
    Refused,
    /// It stopped, or did not answer in time.
    Broken(AgentHostError),
}

/// Removes a pre-registered route unless the open succeeds, including when the
/// caller drops the start future mid-load.
struct RouteGuard<'a> {
    process: &'a AdapterProcess,
    provider_session_id: &'a str,
    session_id: &'a SessionId,
    armed: bool,
}

impl RouteGuard<'_> {
    fn keep(mut self) {
        self.armed = false;
    }
}

impl Drop for RouteGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.process
                .unregister(self.provider_session_id, self.session_id);
        }
    }
}

use crate::accounts::Accounts;
use crate::{
    AccountId, AccountLaunch, AgentHistory, AgentHostError, ForkPoint, Looked, McpEndpoint,
    OwnerId, ProviderEvent, ProviderEventSink, ProviderKind, ProviderRuntime, Result, SessionId,
    StartSession, StartedSession, StoredSession, Turnstile,
};

/// Claude account variables that select a login per session, not a process.
const CLAUDE_SESSION_ENV: &[&str] = &["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"];

/// The Claude Agent SDK options a client may set, those inside `env` and
/// `settings` with their parent. Others can pick another session, login,
/// config folder or program than the host's.
const CLAUDE_OPTIONS: &[&str] = &[
    "additionalDirectories",
    "allowedTools",
    "disallowedTools",
    "env.CLAUDE_CODE_AUTO_COMPACT_WINDOW",
    "env.CLAUDE_CODE_PROMPT_CACHE_TTL",
    "plugins",
    "settingSources",
    "settings.enabledPlugins",
    "settings.fastMode",
    "strictMcpConfig",
];

/// The tables and keys of Codex's `config.toml` a client may set, for the same
/// reason.
const CODEX_OPTIONS: &[&str] = &[
    "compact_prompt",
    "features",
    "mcp_servers",
    "memories",
    "model_auto_compact_token_limit",
    "model_post_turn_compact_threshold_percent",
    "plugins",
    "projects",
    "sandbox_workspace_write",
    "skills",
    "tool_output_token_limit",
];

/// Claude Code deletes chats that nobody used for `cleanupPeriodDays`, 30 when
/// not set, as a session starts: also those from a terminal, and those the index
/// still lists. 100 years is never, and no person's own longer period is cut.
const CLAUDE_KEEPS_CHATS_DAYS: u32 = 36_500;

/// What codex-acp reads its Codex configuration from, once per process.
const CODEX_CONFIG_ENV: &str = "CODEX_CONFIG";

/// codex-acp turns on the unfinished MCP revision that Labby's tools need, and
/// Codex then opens every chat with a warning about it, unless this is set.
const CODEX_NO_FEATURE_WARNING: &str = "suppress_unstable_features_warning";

/// Where an agent says that it archives, deletes and renames sessions.
const ARCHIVE_CAPABILITY: &str = "/sessionCapabilities/archive";
const DELETE_CAPABILITY: &str = "/sessionCapabilities/delete";
const FORK_CAPABILITY: &str = "/sessionCapabilities/fork";
const TITLE_CAPABILITY: &str = "/sessionCapabilities/title";

/// Where an agent says that it lists what a new session offers without one.
const OPTIONS_CAPABILITY: &str = "/sessionCapabilities/options";

/// Most of what an agent may say of a new session: it is kept for each account.
const MAX_LOOK_BYTES: usize = 1 << 20;

/// Where an agent says that it takes more folders than its working directory.
const DIRECTORIES_CAPABILITY: &str = "/sessionCapabilities/additionalDirectories";

/// How long an agent may take to archive, rename or delete a session.
const MANAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// An agent that opens a session is asked whether it hangs each time it was
/// silent for this many times [`ProviderConfig::answer_timeout`].
const SILENT_TIMES: u32 = 4;

/// How long an agent may take to say whether it has a session.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// How the runtime starts adapters.
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// `claude-agent-acp` launch.
    pub claude: LaunchSpec,
    /// `codex-acp` launch.
    pub codex: LaunchSpec,
    /// Launches of the other ACP agents, by provider name.
    pub custom: BTreeMap<String, LaunchSpec>,
    /// How long an adapter may take to answer `initialize`.
    pub initialize_timeout: Duration,
    /// How long an adapter may take to open a session, with its history.
    pub open_timeout: Duration,
    /// How long an adapter that went silent may take to answer anything, before
    /// it counts as hanging.
    pub answer_timeout: Duration,
    /// How long an adapter may take to close a session, whose agent it may have
    /// to stop first.
    pub close_timeout: Duration,
    /// How long a stopping adapter gets before its process group is killed, and
    /// what it started outside that group after it.
    pub shutdown_grace: Duration,
    /// Offer the draft ACP v2 to agents that speak it. The others are
    /// started again with version 1.
    pub acp_v2: bool,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            claude: LaunchSpec::new("claude-agent-acp"),
            codex: LaunchSpec::new("codex-acp"),
            custom: BTreeMap::new(),
            initialize_timeout: Duration::from_secs(60),
            open_timeout: Duration::from_mins(5),
            answer_timeout: Duration::from_secs(5),
            close_timeout: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(3),
            acp_v2: true,
        }
    }
}

impl ProviderConfig {
    /// The launch for one provider, if it is configured.
    #[must_use]
    pub fn launch(&self, provider: ProviderKind) -> Option<&LaunchSpec> {
        match provider {
            ProviderKind::Claude => Some(&self.claude),
            ProviderKind::Codex => Some(&self.codex),
            ProviderKind::Custom(_) => self.custom.get(provider.as_str()),
        }
    }

    /// Every configured provider: Claude, Codex, then the custom agents.
    pub fn providers(&self) -> impl Iterator<Item = ProviderKind> + '_ {
        [ProviderKind::Claude, ProviderKind::Codex]
            .into_iter()
            .chain(
                self.custom
                    .keys()
                    .filter_map(|name| ProviderKind::from_name(name).ok()),
            )
    }
}

/// Whether a provider's adapter can be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHealth {
    /// The provider.
    pub provider: ProviderKind,
    /// The configured command.
    pub command: String,
    /// Where it was found, if anywhere.
    pub resolved: Option<PathBuf>,
}

impl ProviderHealth {
    /// Whether the command was found.
    #[must_use]
    pub const fn available(&self) -> bool {
        self.resolved.is_some()
    }
}

/// Which adapter process a session runs in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProcessKey {
    provider: ProviderKind,
    /// Set for Codex and for the machine's own login: one process per account.
    account: Option<AccountId>,
    /// Environment the process starts with, sorted.
    env: Vec<(String, String)>,
    /// It only lists the chats the agent has, see [`stored`].
    lists: bool,
}

/// An agent that did not start, and has not since.
struct Failing {
    times: u32,
    /// When it may be tried again.
    until: Instant,
    /// The last reason, with the agent's own details, which only clients get.
    why: String,
    /// [`signed_in`] then. A new sign-in can be what it needed.
    signed_in: Option<SystemTime>,
}

/// When the account that an agent starts with was last signed in to: Codex reads
/// its login from a file. Claude's comes with each session, not with the start.
async fn signed_in(key: &ProcessKey) -> Option<SystemTime> {
    let (_, home) = key
        .env
        .iter()
        .find(|(name, _)| name == crate::accounts::CODEX_HOME_ENV)?;
    let login = PathBuf::from(home).join(crate::accounts::LOGIN_FILE);
    tokio::fs::metadata(login).await.ok()?.modified().ok()
}

/// How many starts in a row fail before an agent is left alone for a while.
const START_TRIES: u32 = 3;

struct SessionEntry {
    process: Arc<AdapterProcess>,
    provider_session_id: String,
    /// Set while [`ProviderRuntime::close`] runs: the session takes no more
    /// calls, but its host and adapter ids stay reserved until it is gone.
    /// Another close waits on it, and reads why that one failed, if it did.
    closing: Option<watch::Receiver<Option<String>>>,
}

/// Removes every route of a host session that start never published, and closes
/// what the adapter opened for it. The host id is reserved for this start, so no
/// other session owns those routes.
struct UnpublishedRoutes<'a> {
    process: &'a Arc<AdapterProcess>,
    /// The adapter session, once it is open.
    opened: Option<String>,
    client_tools: &'a ClientTools,
    session_id: &'a SessionId,
    armed: bool,
}

impl UnpublishedRoutes<'_> {
    fn publish(mut self) {
        self.armed = false;
    }
}

impl Drop for UnpublishedRoutes<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Its answer can have come without the start having seen it.
        let opened = self.opened.take();
        let opened = opened.or_else(|| self.process.only_route(self.session_id));
        self.process.unregister_session(self.session_id);
        self.client_tools.close(self.session_id);
        if let Some(opened) = opened
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let process = Arc::clone(self.process);
            drop(runtime.spawn(async move { process.close_unowned(&opened).await }));
        }
    }
}

/// Frees a reserved host id when its start ends, however it ends.
struct StartReservation<'a> {
    starting: &'a Mutex<HashSet<SessionId>>,
    session_id: &'a SessionId,
}

impl Drop for StartReservation<'_> {
    fn drop(&mut self) {
        lock(self.starting).remove(self.session_id);
    }
}

/// Removes a closing session's entry and route when its close ends, whether it
/// finishes or its future is dropped.
struct CloseReservation<'a> {
    sessions: &'a Mutex<HashMap<SessionId, SessionEntry>>,
    session_id: &'a SessionId,
    process: &'a AdapterProcess,
    provider_session_id: &'a str,
}

impl Drop for CloseReservation<'_> {
    fn drop(&mut self) {
        lock(self.sessions).remove(self.session_id);
        self.process
            .unregister(self.provider_session_id, self.session_id);
    }
}

type ProcessSlot = Arc<OnceCell<Arc<AdapterProcess>>>;

/// The ACP provider runtime. Cheap to share behind an `Arc`.
pub struct AcpProviderRuntime {
    config: ProviderConfig,
    events: ProviderEventSink,
    processes: Mutex<HashMap<ProcessKey, ProcessSlot>>,
    /// Claude has no indexed list. Remember only the last page of headers.
    transcript_headers: Arc<Mutex<HashMap<PathBuf, StoredChat>>>,
    sessions: Mutex<HashMap<SessionId, SessionEntry>>,
    /// Host ids of starts still opening their adapter session.
    starting: Mutex<HashSet<SessionId>>,
    /// Instructions waiting to lead a session's next prompt, for an agent
    /// that takes no `systemPrompt`. Kept across an idle close and reattach.
    instructions: Mutex<HashMap<SessionId, String>>,
    /// Those a prompt has carried, with the turn it ran, if known.
    instructed: Mutex<HashMap<SessionId, (String, Option<String>)>>,
    /// Which of [`ARCHIVE_CAPABILITY`] and the like each provider's agent has,
    /// as it last said when it started, so one without is not started to be
    /// asked again.
    offers: Mutex<HashMap<ProviderKind, Vec<&'static str>>>,
    /// Providers whose agent turned ACP v2 down, so it is not offered again,
    /// with the `agentInfo` it had: another one means that it was updated.
    v1_only: Mutex<HashMap<ProviderKind, Value>>,
    /// Whether agents are offered ACP v2 now.
    acp_v2: AtomicBool,
    /// Agents whose last start failed.
    failing: Mutex<HashMap<ProcessKey, Failing>>,
    /// The tools clients lend each session.
    client_tools: Arc<ClientTools>,
    /// Told when an agent in a Codex home has stopped.
    accounts: Option<Accounts>,
    /// For each such agent, what waits for it to stop and then tells them.
    stopping: Mutex<Vec<JoinHandle<()>>>,
    /// Every process that was started, until it is over with all it started:
    /// one that is stopping may be in neither map.
    spawned: Mutex<Vec<Weak<AdapterProcess>>>,
    /// Set by [`AcpProviderRuntime::shutdown`]; no process starts after it.
    stopped: AtomicBool,
}

impl std::fmt::Debug for AcpProviderRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpProviderRuntime")
            .field("processes", &lock(&self.processes).len())
            .field("sessions", &lock(&self.sessions).len())
            .finish_non_exhaustive()
    }
}

impl AcpProviderRuntime {
    /// A runtime that sends every adapter message to `events`.
    #[must_use]
    pub fn new(config: ProviderConfig, events: ProviderEventSink) -> Self {
        Self {
            acp_v2: AtomicBool::new(config.acp_v2),
            config,
            events,
            processes: Mutex::default(),
            transcript_headers: Arc::default(),
            sessions: Mutex::default(),
            starting: Mutex::default(),
            instructions: Mutex::default(),
            instructed: Mutex::default(),
            offers: Mutex::default(),
            v1_only: Mutex::default(),
            failing: Mutex::default(),
            client_tools: Arc::default(),
            accounts: None,
            stopping: Mutex::default(),
            spawned: Mutex::default(),
            stopped: AtomicBool::new(false),
        }
    }

    /// Offer ACP v2 to the agents that start from now on, or stop doing so.
    pub fn offer_acp_v2(&self, offer: bool) {
        self.acp_v2.store(offer, Ordering::Relaxed);
    }

    /// Have `accounts` clear what an agent leaves of an account that was
    /// removed while it ran.
    #[must_use]
    pub fn with_accounts(mut self, accounts: Accounts) -> Self {
        self.accounts = Some(accounts);
        self
    }

    /// Whether each provider's adapter command can be found.
    #[must_use]
    pub fn health(&self) -> Vec<ProviderHealth> {
        self.config
            .providers()
            .filter_map(|provider| {
                let command = self.config.launch(provider)?.command.clone();
                let resolved = process::find_command(&command);
                Some(ProviderHealth {
                    provider,
                    command,
                    resolved,
                })
            })
            .collect()
    }

    /// The adapter's `initialize` result for a session (capabilities, auth
    /// methods, agent info): verbatim from an ACP v1 agent, with v1's names
    /// from a v2 one.
    #[must_use]
    pub fn agent_info(&self, session_id: &SessionId) -> Option<Value> {
        lock(&self.sessions)
            .get(session_id)
            .and_then(|entry| entry.process.initialize_result())
    }

    /// List the adapter's stored sessions for an account (ACP `session/list`),
    /// for attaching to sessions the host did not start. `params` is sent as
    /// given (`cwd`, `cursor`).
    pub async fn list_sessions(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        params: Value,
    ) -> Result<Value> {
        let (key, _) = split_account(provider, account);
        let lease = self.process(key).await?;
        let process = Arc::clone(lease.process());
        // ACP: never call session/list on an adapter that does not offer it.
        let result = if process.advertises("/sessionCapabilities/list") {
            process
                .request("session/list", params, Follow::Nothing)
                .await
        } else {
            Err(AgentHostError::InvalidRequest(format!(
                "the {} adapter does not list sessions",
                provider.as_str()
            )))
        };
        drop(lease);
        self.stop_if_idle(&process).await;
        result
    }

    /// Stop every adapter process. Starts that are still initialising stop
    /// their adapter when they finish, and later starts fail.
    pub async fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        let mut running: Vec<Arc<AdapterProcess>> = lock(&self.processes)
            .drain()
            .filter_map(|(_, slot)| slot.get().cloned())
            .collect();
        // One that was taken out runs on for the sessions it has.
        for (_, entry) in lock(&self.sessions).drain() {
            if !running.iter().any(|one| Arc::ptr_eq(one, &entry.process)) {
                running.push(entry.process);
            }
        }
        // And one that is stopping or starting right now ends with Labby.
        for process in lock(&self.spawned)
            .drain(..)
            .filter_map(|one| one.upgrade())
        {
            if !process.is_over() && !running.iter().any(|one| Arc::ptr_eq(one, &process)) {
                running.push(process);
            }
        }
        // Each stop runs in its own task, so cancelling this call still stops
        // every adapter it drained.
        let grace = self.config.shutdown_grace;
        let stops: Vec<_> = running
            .into_iter()
            .map(|process| tokio::spawn(async move { process.shutdown(grace).await }))
            .collect();
        for stop in stops {
            if let Err(error) = stop.await {
                tracing::debug!(%error, "adapter shutdown task failed");
            }
        }
        // Labby's next start does what is not done in time.
        let stopping = std::mem::take(&mut *lock(&self.stopping));
        let cleared = async {
            for stopped in stopping {
                if let Err(error) = stopped.await {
                    tracing::debug!(%error, "clearing up after an adapter failed");
                }
            }
        };
        if tokio::time::timeout(grace, cleared).await.is_err() {
            tracing::debug!("clearing up after the adapters takes too long");
        }
    }

    /// The running process for `key`, started and initialised on first use.
    ///
    /// The lease is taken under the pool lock, the same lock under which an
    /// idle process is retired, so a process is never stopped under a start or
    /// list that is still using it.
    async fn process(&self, key: ProcessKey) -> Result<Lease> {
        loop {
            if self.stopped.load(Ordering::Acquire) {
                return Err(stopped_error());
            }
            let slot = {
                let mut processes = lock(&self.processes);
                let dead = processes
                    .get(&key)
                    .and_then(|slot| slot.get())
                    .is_some_and(|process| !process.is_alive());
                if dead
                    && let Some(old) = processes.remove(&key).and_then(|slot| slot.get().cloned())
                {
                    // Its tools may outlive it; retire its whole group.
                    let grace = self.config.shutdown_grace;
                    drop(tokio::spawn(async move { old.shutdown(grace).await }));
                }
                Arc::clone(processes.entry(key.clone()).or_default())
            };
            let started = slot.get_or_try_init(|| self.try_spawn(&key)).await.cloned();
            if self.stopped.load(Ordering::Acquire) {
                if let Ok(process) = &started {
                    process.shutdown(self.config.shutdown_grace).await;
                }
                lock(&self.processes).remove(&key);
                return Err(stopped_error());
            }
            let mut processes = lock(&self.processes);
            let current = processes
                .get(&key)
                .is_some_and(|entry| Arc::ptr_eq(entry, &slot));
            match started {
                Ok(process) if current => match process.lease() {
                    Some(lease) => return Ok(lease),
                    // Retired just now: the next turn evicts it.
                    None => continue,
                },
                // Retired while we waited for it to start: stop the detached
                // one and take a fresh one.
                Ok(detached) => {
                    let grace = self.config.shutdown_grace;
                    drop(tokio::spawn(async move { detached.shutdown(grace).await }));
                    continue;
                }
                Err(error) => {
                    if current {
                        processes.remove(&key);
                    }
                    return Err(error);
                }
            }
        }
    }

    /// [`Self::spawn`], unless it failed again and again just now: each message
    /// of a person asks for a start.
    async fn try_spawn(&self, key: &ProcessKey) -> Result<Arc<AdapterProcess>> {
        let signed_in = signed_in(key).await;
        if let Some(failing) = lock(&self.failing).get(key)
            && failing.signed_in == signed_in
            && let left = failing.until.saturating_duration_since(Instant::now())
            && !left.is_zero()
        {
            let why = format!(
                "the {} agent did not start {} times in a row, so Labby starts it again in {} s at the earliest; the last time",
                key.provider.as_str(),
                failing.times,
                left.as_secs() + 1
            );
            let error = json!({"message": why, "data": failing.why});
            return Err(AgentHostError::Provider(error.to_string()));
        }
        let started = self.spawn(key).await;
        // Again: a start can renew the sign-in and still fail. A person who signs
        // in during it waits as well, since the file does not say who wrote it.
        let since = self::signed_in(key).await;
        let mut all = lock(&self.failing);
        match &started {
            Ok(_) => drop(all.remove(key)),
            Err(_) if self.stopped.load(Ordering::Acquire) => {}
            Err(error) => {
                let before = all
                    .get(key)
                    .filter(|failing| failing.signed_in == signed_in);
                let times = before.map_or(0, |failing| failing.times) + 1;
                let wait = match times.checked_sub(START_TRIES) {
                    Some(more) => crate::retry_delay(more + 1),
                    None => Duration::ZERO,
                };
                if !wait.is_zero() {
                    tracing::warn!(
                        surface = "agent_host",
                        action = "agent_set_aside",
                        provider = key.provider.as_str(),
                        account = key.account.as_ref().map(tracing::field::display),
                        times,
                        wait_ms = wait.as_millis(),
                        %error,
                        "an agent keeps failing to start; leaving it alone for a while"
                    );
                }
                let failing = Failing {
                    times,
                    until: Instant::now() + wait,
                    why: error.with_advice(),
                    signed_in: since,
                };
                all.insert(key.clone(), failing);
            }
        }
        started
    }

    /// Start an agent: with ACP v2 when that is on and the agent speaks it,
    /// else with version 1. An agent that turned v2 down, or broke on it, is
    /// started afresh, since the two versions' `initialize` differ. Only one
    /// that turned it down is not asked again.
    async fn spawn(&self, key: &ProcessKey) -> Result<Arc<AdapterProcess>> {
        let v2 = self.acp_v2.load(Ordering::Relaxed) && !key.lists;
        let mut refused = false;
        if v2 && !lock(&self.v1_only).contains_key(&key.provider) {
            match self.launch(key, ProtocolVersion::V2).await? {
                Launch::Ready(process) => return Ok(process),
                Launch::Refused => refused = true,
                Launch::Broken(error) => tracing::warn!(
                    provider = key.provider.as_str(),
                    %error,
                    "agent failed on the ACP v2 offer; trying version 1"
                ),
            }
        }
        let started = match self.launch(key, ProtocolVersion::V1).await {
            Ok(Launch::Ready(process)) => Ok(process),
            Ok(Launch::Refused) => Err(AgentHostError::Provider("no ACP version in common".into())),
            Ok(Launch::Broken(error)) | Err(error) => Err(error),
        };
        if v2 {
            let info = started
                .as_ref()
                .ok()
                .and_then(|process| process.initialize_result())
                .map(|result| result["agentInfo"].clone());
            let mut v1_only = lock(&self.v1_only);
            if refused && let Some(info) = info {
                tracing::info!(
                    provider = key.provider.as_str(),
                    "agent does not speak ACP v2; using version 1"
                );
                v1_only.insert(key.provider, info);
            } else if v1_only.get(&key.provider) != info.as_ref() {
                // It was updated, or does not start with version 1 any more.
                v1_only.remove(&key.provider);
            }
        }
        started
    }

    /// Start an agent and initialise it with this version.
    async fn launch(&self, key: &ProcessKey, version: ProtocolVersion) -> Result<Launch> {
        // Also between two versions: a shutdown is why the first one failed.
        if self.stopped.load(Ordering::Acquire) {
            return Err(stopped_error());
        }
        let spec = self.config.launch(key.provider).ok_or_else(|| {
            AgentHostError::NotFound(format!(
                "provider {} is not configured",
                key.provider.as_str()
            ))
        })?;
        let mut spec = spec.clone();
        if key
            .account
            .as_ref()
            .is_some_and(crate::accounts::is_machine_login)
        {
            let other = crate::accounts::OTHER_LOGIN_ENV;
            spec.env.retain(|name, _| !other.contains(&name.as_str()));
        }
        let grace = self.config.shutdown_grace;
        let events = self.events.clone();
        let home = match (&self.accounts, &key.account) {
            (Some(accounts), Some(account)) if key.provider == ProviderKind::Codex => {
                Some(accounts.use_home(account))
            }
            _ => None,
        };
        let mut env = key.env.clone();
        if key.provider == ProviderKind::Codex {
            hide_codex_feature_warning(&spec, &mut env);
        }
        let process = match AdapterProcess::spawn(
            key.provider,
            &spec,
            &env,
            grace,
            events,
            Arc::clone(&self.client_tools),
        ) {
            Ok(process) => process,
            Err(error) => {
                if let Some(home) = home {
                    home.end().await;
                }
                return Err(error);
            }
        };
        if let Some(home) = home {
            let exited = process.exited();
            let mut stopping = lock(&self.stopping);
            stopping.retain(|one| !one.is_finished());
            stopping.push(tokio::spawn(async move {
                exited.await;
                home.end().await;
            }));
        }
        {
            let mut spawned = lock(&self.spawned);
            spawned.retain(|one| one.upgrade().is_some_and(|one| !one.is_over()));
            spawned.push(Arc::downgrade(&process));
        }
        // Stops the adapter if this future is dropped before initialize answers.
        let guard = SpawnGuard {
            process: Some(Arc::clone(&process)),
            grace: self.config.shutdown_grace,
        };
        let v2 = version == ProtocolVersion::V2;
        let mut initialize = if v2 {
            v2::initialize_params()?
        } else {
            initialize_params()?
        };
        if key.lists {
            stored::declare(&mut initialize);
        }
        let timeout = self.config.initialize_timeout;
        let answer = tokio::time::timeout(
            timeout,
            process.request("initialize", initialize, Follow::Nothing),
        )
        .await;
        let wanted = json!(if v2 { 2 } else { 1 });
        let outcome = match answer {
            Ok(Ok(result)) if result.get("protocolVersion") == Some(&wanted) => {
                if v2 {
                    process.enter_v2(&result);
                } else {
                    process.set_initialize_result(result);
                }
                let offered = [
                    ARCHIVE_CAPABILITY,
                    DELETE_CAPABILITY,
                    FORK_CAPABILITY,
                    TITLE_CAPABILITY,
                ]
                .into_iter()
                .filter(|pointer| process.advertises(pointer))
                .collect();
                lock(&self.offers).insert(key.provider, offered);
                guard.disarm();
                return Ok(Launch::Ready(process));
            }
            Ok(Ok(result)) if v2 && result.get("protocolVersion") == Some(&json!(1)) => {
                Ok(Launch::Refused)
            }
            // ACP: a client that does not support the version the agent
            // chose closes the connection.
            Ok(Ok(result)) => Err(AgentHostError::Provider(format!(
                "{} adapter chose ACP protocol version {}, and the host speaks only version{}",
                key.provider.as_str(),
                result.get("protocolVersion").unwrap_or(&Value::Null),
                if v2 { "s 1 and 2" } else { " 1" }
            ))),
            // It answered with an error, as one does that has no v2.
            Ok(Err(error @ AgentHostError::Provider(_))) if v2 => {
                tracing::debug!(%error, "agent refused the ACP v2 initialize");
                Ok(Launch::Refused)
            }
            Ok(Err(error)) => Ok(Launch::Broken(error)),
            Err(_) => Ok(Launch::Broken(AgentHostError::Provider(format!(
                "{} adapter did not answer initialize in time",
                key.provider.as_str()
            )))),
        };
        // Also when this future is dropped here, the adapter is stopped.
        let exited = !process.is_alive();
        process.shutdown(self.config.shutdown_grace).await;
        guard.disarm();
        match (outcome, process.why_not_started()) {
            (Ok(Launch::Broken(AgentHostError::ProviderExited(_))), Some(why)) if exited => {
                Ok(Launch::Broken(AgentHostError::ProviderExited(why)))
            }
            (outcome, _) => outcome,
        }
    }

    /// Ask an agent that runs for this alone what a new session offers.
    async fn ask_offers(
        &self,
        process: &AdapterProcess,
        provider: ProviderKind,
        session_env: &BTreeMap<String, String>,
        folder: &std::path::Path,
    ) -> Result<Option<Value>> {
        if !process.advertises(OPTIONS_CAPABILITY) {
            return Ok(None);
        }
        let mut params = json!({ "cwd": folder.to_string_lossy() });
        if let Some(meta) = session_meta(provider, Map::new(), session_env) {
            params["_meta"] = meta;
        }
        let limit = self.config.initialize_timeout;
        let asked = process.request("session/options", params, Follow::Nothing);
        let mut answer = tokio::time::timeout(limit, asked).await.map_err(|_| {
            AgentHostError::Provider(format!(
                "the {} agent did not say what a new session offers within {} s",
                provider.as_str(),
                limit.as_secs()
            ))
        })??;
        let mut offers = json!({});
        for part in ["modes", "configOptions"] {
            if let Some(part_of) = answer.get_mut(part).filter(|value| !value.is_null()) {
                offers[part] = part_of.take();
            }
        }
        Ok(Some(offers))
    }

    fn entry(&self, session_id: &SessionId) -> Result<(Arc<AdapterProcess>, String)> {
        let sessions = lock(&self.sessions);
        let entry = sessions
            .get(session_id)
            .filter(|entry| entry.closing.is_none())
            .ok_or_else(|| AgentHostError::NotFound(format!("agent session {session_id}")))?;
        if !entry.process.is_alive() {
            return Err(AgentHostError::ProviderExited(format!(
                "{} adapter for session {session_id} has exited",
                entry.process.provider().as_str()
            )));
        }
        Ok((
            Arc::clone(&entry.process),
            entry.provider_session_id.clone(),
        ))
    }

    /// Answer a session's open agent requests as cancelled, per ACP, and tell
    /// clients that the host answered them.
    async fn settle_open_requests(&self, process: &AdapterProcess, session_id: &SessionId) {
        process.settle(session_id, None, &self.events).await;
    }

    /// Stop a process that no longer has sessions.
    /// Callers drop their own [`Lease`] first.
    async fn stop_if_idle(&self, process: &Arc<AdapterProcess>) {
        {
            let mut processes = lock(&self.processes);
            let in_use = lock(&self.sessions)
                .values()
                .any(|entry| Arc::ptr_eq(&entry.process, process));
            if in_use || !process.is_idle() {
                return;
            }
            without(&mut processes, process);
        }
        process.shutdown(self.config.shutdown_grace).await;
    }

    /// Have later starts use another process than this one, which still ends
    /// with its last session. Returns whether they would have used it.
    fn take_out(&self, process: &Arc<AdapterProcess>) -> bool {
        without(&mut lock(&self.processes), process)
    }

    /// [`Self::take_out`] a process that hangs. Its sessions keep it, as it may
    /// go on: nothing tells one that is stuck for good.
    async fn set_aside_if_hung(&self, process: &Arc<AdapterProcess>) -> bool {
        let waited = self.config.answer_timeout;
        if !process.is_hung(waited).await {
            return false;
        }
        if self.take_out(process) {
            tracing::warn!(
                surface = "agent_host",
                action = "agent_hangs",
                provider = process.provider().as_str(),
                sessions = process.sessions().len(),
                waited_ms = waited.as_millis(),
                "an agent answers nothing; the next session gets a new process"
            );
        }
        true
    }

    /// See to it, while an agent opens a session, that no later one waits for it
    /// as well if it hangs. This one still gets its whole time: opening can be
    /// all that the agent is busy with.
    async fn watch_opening(&self, process: &Arc<AdapterProcess>) -> std::convert::Infallible {
        let mut heard = process.listen();
        loop {
            tokio::time::sleep(self.config.answer_timeout * SILENT_TIMES).await;
            let silent = !heard.has_changed().unwrap_or(false);
            heard.mark_unchanged();
            if silent && self.set_aside_if_hung(process).await {
                return std::future::pending().await;
            }
        }
    }

    /// [`Self::open_session`], unless the agent takes too long over it.
    async fn open(
        &self,
        process: &Arc<AdapterProcess>,
        request: &StartSession,
        params: Map<String, Value>,
    ) -> Result<(String, Value)> {
        let limit = self.config.open_timeout;
        let opening = self.open_session(process, request, params);
        let opened = tokio::select! {
            biased;
            opened = tokio::time::timeout(limit, opening) => opened,
            never = self.watch_opening(process) => match never {},
        };
        if let Ok(opened) = opened {
            return opened;
        }
        // The part of a history that came is dropped.
        let failed = json!({"failed": true});
        self.history_marker(&request.session_id, HISTORY_LOADED_METHOD, failed)
            .await;
        Err(AgentHostError::Provider(format!(
            "the {} agent did not open the session within {} s; try again, or start a new session",
            process.provider().as_str(),
            limit.as_secs()
        )))
    }

    async fn open_session(
        &self,
        process: &AdapterProcess,
        request: &StartSession,
        params: Map<String, Value>,
    ) -> Result<(String, Value)> {
        if let Some(point) = &request.fork {
            return self.fork(process, request, point, params).await;
        }
        let Some(provider_session_id) = &request.resume else {
            return create(process, request, "session/new", params).await;
        };
        // ACP: check the capability before calling either method.
        let method = if process.advertises("/loadSession") {
            "session/load"
        } else if process.advertises("/sessionCapabilities/resume") {
            "session/resume"
        } else {
            return Err(AgentHostError::InvalidRequest(format!(
                "the {} adapter can neither load nor resume sessions",
                process.provider().as_str()
            )));
        };
        // Recheck after import, before unarchiving or resuming. Codex itself
        // enforces exclusive access if a writer starts after this check.
        if request.provider == ProviderKind::Codex
            && crate::accounts::is_machine_login(&request.account.account_id)
            && let Some(AgentHistory::Codex(home)) =
                self.history(request.provider, &request.account)
            && outside::codex_busy(&home, provider_session_id)
        {
            return Err(AgentHostError::Conflict(
                "This chat is open in another Codex process".into(),
            ));
        }
        if process.is_held_elsewhere(provider_session_id).await {
            return Err(AgentHostError::HeldElsewhere);
        }
        let mut params = params;
        params.insert(
            "sessionId".to_owned(),
            Value::String(provider_session_id.clone()),
        );
        self.check_status(process, request, provider_session_id)
            .await?;
        // ACP: take a session out of the archive before going on with it.
        if process.advertises(ARCHIVE_CAPABILITY)
            && let Err(error) = archive(process, provider_session_id, false).await
        {
            tracing::warn!(
                surface = "agent_host",
                session = %request.session_id,
                kind = error.kind(),
                %error,
                "adapter session/unarchive failed"
            );
        }
        if method == "session/load" {
            // Before the route: a load that was given up on can still replay.
            self.history_marker(&request.session_id, HISTORY_STARTED_METHOD, json!({}))
                .await;
        }
        // Routed before sending: session/load replays history before it answers.
        let fresh = process.register(
            provider_session_id,
            request.session_id.clone(),
            request.owner.clone(),
        );
        if !fresh {
            let failed = json!({"failed": true});
            self.history_marker(&request.session_id, HISTORY_LOADED_METHOD, failed)
                .await;
            return Err(AgentHostError::Conflict(format!(
                "adapter session {provider_session_id} is already open"
            )));
        }
        let route = RouteGuard {
            process,
            provider_session_id,
            session_id: &request.session_id,
            armed: true,
        };
        let result = if method == "session/load" {
            self.load(
                process,
                method,
                &request.session_id,
                provider_session_id,
                params,
            )
            .await?
        } else {
            let follow = Follow::Resume(provider_session_id.clone());
            process
                .request(method, Value::Object(params), follow)
                .await?
        };
        route.keep();
        Ok((provider_session_id.clone(), result))
    }

    /// `session/load`: open a session and show its history, which the caller has
    /// said begins. Or another `method` that shows it.
    async fn load(
        &self,
        process: &AdapterProcess,
        method: &str,
        session_id: &SessionId,
        provider_session_id: &str,
        params: Map<String, Value>,
    ) -> Result<Value> {
        // The reader ends the replay as it reads the answer, between the last
        // replayed update and the first current one.
        let follow = Follow::Replay(session_id.clone(), provider_session_id.to_owned());
        let result = process.request(method, Value::Object(params), follow).await;
        if result.is_err() {
            // Also when no answer came, so the replay is never left open.
            // Its partial turns are dropped.
            self.history_marker(session_id, HISTORY_LOADED_METHOD, json!({"failed": true}))
                .await;
        }
        result
    }

    /// `session/fork`: open a copy of another session. The answer has none of
    /// the copied history, so load it where the agent can. A copy whose history
    /// does not load goes on without showing it, and says so.
    async fn fork(
        &self,
        process: &AdapterProcess,
        request: &StartSession,
        point: &ForkPoint,
        params: Map<String, Value>,
    ) -> Result<(String, Value)> {
        if !process.advertises(FORK_CAPABILITY) {
            return Err(AgentHostError::InvalidRequest(format!(
                "the {} agent cannot fork a session",
                process.provider().as_str()
            )));
        }
        let mut forking = params.clone();
        forking.insert("sessionId".to_owned(), json!(point.provider_session_id));
        if let Some(cursor) = &point.cursor_id {
            forking.insert("cursorId".to_owned(), json!(cursor));
        }
        let (id, result) = create(process, request, "session/fork", forking).await?;
        if !process.advertises("/loadSession") {
            return Ok((id, result));
        }
        let mut params = params;
        params.insert("sessionId".to_owned(), json!(id));
        let route = RouteGuard {
            process,
            provider_session_id: &id,
            session_id: &request.session_id,
            armed: true,
        };
        self.history_marker(&request.session_id, HISTORY_STARTED_METHOD, json!({}))
            .await;
        let loaded = self
            .load(process, "session/load", &request.session_id, &id, params)
            .await;
        let result = match loaded {
            Ok(loaded) => loaded,
            Err(error @ AgentHostError::ProviderExited(_)) => return Err(error),
            Err(error) => {
                let why = json!({"sessionId": id, "error": error.with_advice()});
                self.history_marker(&request.session_id, "session/load", why)
                    .await;
                result
            }
        };
        route.keep();
        Ok((id, result))
    }

    /// Ask an agent that can say so whether it still has the session, so one
    /// it has lost is named as lost, and clients learn whether something else
    /// has it open. Asking changes nothing, and no answer is no obstacle.
    async fn check_status(
        &self,
        process: &AdapterProcess,
        request: &StartSession,
        provider_session_id: &str,
    ) -> Result<()> {
        if !process.advertises("/sessionCapabilities/status") {
            return Ok(());
        }
        let asked = process.request(
            "session/status",
            json!({ "sessionId": provider_session_id }),
            Follow::Nothing,
        );
        let mut answer = match tokio::time::timeout(STATUS_TIMEOUT, asked).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(AgentHostError::Provider(error))) if is_unknown_session(&error) => {
                return Err(AgentHostError::NotFound(format!(
                    "the {} agent no longer has this session",
                    process.provider().as_str()
                )));
            }
            Ok(Err(error)) => {
                tracing::debug!(%error, "adapter session/status failed");
                return Ok(());
            }
            Err(_) => {
                tracing::debug!("adapter session/status timed out");
                return Ok(());
            }
        };
        if answer.get("status").and_then(Value::as_str) != Some("open") && answer.is_object() {
            // ACP: a status this host does not know counts as saved.
            answer["status"] = json!("saved");
        }
        self.history_marker(&request.session_id, "session/status", answer)
            .await;
        Ok(())
    }

    async fn history_marker(&self, session_id: &SessionId, method: &str, params: Value) {
        let marker = ProviderEvent::Notification {
            session_id: session_id.clone(),
            method: method.to_owned(),
            params,
        };
        if self.events.send(marker).await.is_err() {
            tracing::debug!("provider event sink closed");
        }
    }

    /// Send a session's request; the outer error is one that never got to the
    /// adapter or lost it.
    async fn ask(
        &self,
        session_id: &SessionId,
        method: &str,
        mut params: Value,
    ) -> Result<(Result<Value>, Turnstile)> {
        let (process, provider_session_id) = self.entry(session_id)?;
        let turn = params
            .as_object_mut()
            .and_then(|params| params.remove(MARK))
            .and_then(|mark| Some(mark.get("turn")?.as_str()?.to_owned()));
        let mut instructions = None;
        let mut follow = Follow::Nothing;
        if method == "session/prompt" {
            check_prompt_content(&process, &params)?;
            instructions = lock(&self.instructions).remove(session_id);
            if let Some(text) = &instructions {
                if let Some(prompt) = params.get_mut("prompt").and_then(Value::as_array_mut) {
                    prompt.insert(0, json!({ "type": "text", "text": text }));
                }
                // Known before the answer, since the agent can go back to
                // before this prompt as soon as it is done with it.
                lock(&self.instructed).insert(session_id.clone(), (text.clone(), turn.clone()));
            }
            if let Some(turn) = turn {
                follow = Follow::Prompt(session_id.clone(), turn);
            }
        }
        let answer = process
            .request_in_order(
                method,
                rpc::with_session_id(params, &provider_session_id),
                follow,
            )
            .await;
        if let Some(text) = instructions {
            if !matches!(answer, Ok((Ok(_), _))) {
                // Not delivered: the next prompt carries them.
                lock(&self.instructed).remove(session_id);
                lock(&self.instructions)
                    .entry(session_id.clone())
                    .or_insert(text);
            } else if lock(&self.instructed).contains_key(session_id) {
                let notice = ProviderEvent::Notification {
                    session_id: session_id.clone(),
                    method: INSTRUCTIONS_IN_PROMPT_METHOD.to_owned(),
                    params: json!({ "chars": text.chars().count() }),
                };
                if self.events.send(notice).await.is_err() {
                    tracing::debug!("provider event sink closed");
                }
            }
        }
        answer
    }
}

impl ProviderRuntime for AcpProviderRuntime {
    async fn stored_chats(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        query: StoredChatQuery<'_>,
    ) -> Result<StoredChats> {
        self.read_stored_chats(provider, account, query).await
    }

    async fn replay(
        &self,
        session: StoredSession<'_>,
        id: &SessionId,
        owner: &OwnerId,
    ) -> Result<bool> {
        self.replay_stored(session, id, owner).await
    }

    async fn unarchive(&self, session: StoredSession<'_>) -> Result<bool> {
        self.unarchive_stored(session).await
    }

    async fn start(&self, request: StartSession) -> Result<StartedSession> {
        let conflict = || {
            AgentHostError::Conflict(format!(
                "agent session {} is already running",
                request.session_id
            ))
        };
        if !request.cwd.is_absolute() {
            let cwd = request.cwd.display();
            return Err(AgentHostError::InvalidRequest(format!(
                "cwd must be absolute: {cwd}"
            )));
        }
        // Reserve the host id before any await, so two starts of one id can
        // never both open adapter sessions under it.
        {
            let mut sessions = lock(&self.sessions);
            let mut starting = lock(&self.starting);
            // An adapter that exited by itself left its sessions here; they
            // run nothing, so each may start again.
            if sessions
                .get(&request.session_id)
                .is_some_and(|entry| entry.closing.is_none() && !entry.process.is_alive())
            {
                sessions.remove(&request.session_id);
            }
            if sessions.contains_key(&request.session_id)
                || !starting.insert(request.session_id.clone())
            {
                return Err(conflict());
            }
        }
        let _reserved = StartReservation {
            starting: &self.starting,
            session_id: &request.session_id,
        };
        let (key, session_env) = self.session_process(
            request.provider,
            &request.account,
            &request.extras.agent_options,
        )?;
        let lease = self.process(key).await?;
        let process = Arc::clone(lease.process());
        // Until the session is published, any route opened for this host id
        // is dropped if start ends early, including by cancellation.
        let mut unpublished = UnpublishedRoutes {
            process: &process,
            opened: None,
            client_tools: &self.client_tools,
            session_id: &request.session_id,
            armed: true,
        };
        let mut mcp_servers = Vec::new();
        let opened = match session_params(&request, &session_env, |pointer| {
            process.advertises(pointer)
        }) {
            Ok((mut params, pending)) => {
                let given = params.get("mcpServers").and_then(Value::as_array);
                let names = given.into_iter().flatten();
                mcp_servers.extend(names.filter_map(|one| Some(one["name"].as_str()?.to_owned())));
                // Only a prompt that carried them counts as delivery, not a
                // resume: an agent session resumed from outside never had them.
                if let Some(text) = pending {
                    let mut instructed = lock(&self.instructed);
                    if request.extras.instructions_delivered {
                        instructed
                            .entry(request.session_id.clone())
                            .or_insert((text, None));
                    } else if !instructed.contains_key(&request.session_id) {
                        lock(&self.instructions).insert(request.session_id.clone(), text);
                    }
                }
                if !request.extras.read_only
                    && process.advertises(client_tools::CAPABILITY)
                    && let Some(servers) =
                        params.get_mut("mcpServers").and_then(Value::as_array_mut)
                {
                    let own = self
                        .client_tools
                        .declare(&request.session_id, process.number);
                    servers.push(own);
                }
                self.open(&process, &request, params).await
            }
            Err(error) => Err(error),
        };
        let (provider_session_id, result) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.end_client_tools(&process, &request.session_id).await;
                drop(lease);
                self.stop_if_idle(&process).await;
                return Err(error);
            }
        };
        unpublished.opened = Some(provider_session_id.clone());
        let offered: Vec<&str> = ["fork", "delete", "title"]
            .into_iter()
            .filter(|name| process.advertises(&format!("/sessionCapabilities/{name}")))
            .collect();
        if !offered.is_empty() {
            self.history_marker(
                &request.session_id,
                OFFERS_METHOD,
                json!({ "offers": offered }),
            )
            .await;
        }
        {
            let mut sessions = lock(&self.sessions);
            // Checked under the sessions lock that shutdown clears, so a
            // start that loses to shutdown never publishes its session.
            let stopped = self.stopped.load(Ordering::Acquire);
            if !stopped && !sessions.contains_key(&request.session_id) {
                let entry = SessionEntry {
                    process: Arc::clone(&process),
                    provider_session_id: provider_session_id.clone(),
                    closing: None,
                };
                sessions.insert(request.session_id.clone(), entry);
                unpublished.publish();
                let own = session_env.is_empty();
                self.tell_account_state(&process, &request.session_id, own);
                return Ok(StartedSession {
                    provider_session_id,
                    result,
                    reopens: process.advertises("/loadSession")
                        || process.advertises("/sessionCapabilities/resume"),
                    takes_directories: process.advertises(DIRECTORIES_CAPABILITY),
                    mcp_servers,
                    takes_client_tools: process.advertises(client_tools::CAPABILITY),
                });
            }
        }
        process.unregister(&provider_session_id, &request.session_id);
        self.end_client_tools(&process, &request.session_id).await;
        drop(lease);
        self.stop_if_idle(&process).await;
        if self.stopped.load(Ordering::Acquire) {
            return Err(stopped_error());
        }
        Err(conflict())
    }

    async fn request(&self, session_id: &SessionId, method: &str, params: Value) -> Result<Value> {
        self.ask(session_id, method, params).await?.0
    }

    async fn request_in_order(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> (Result<Value>, Turnstile) {
        self.ask(session_id, method, params)
            .await
            .unwrap_or_else(|error| (Err(error), Turnstile::default()))
    }

    async fn notify(&self, session_id: &SessionId, method: &str, params: Value) -> Result<()> {
        let (process, provider_session_id) = self.entry(session_id)?;
        // `params` can name one of the session's subagents instead.
        let target = match rpc::session_id_of(&params) {
            Some(id) if !process.routes(id, session_id) => {
                return Err(AgentHostError::NotFound(format!(
                    "agent session {id} is not one of {session_id}'s"
                )));
            }
            named => named.unwrap_or(&provider_session_id).to_owned(),
        };
        process
            .notify(method, &rpc::with_session_id(params, &target))
            .await?;
        if method == "session/cancel" {
            // A subagent goes on until the agent says that it stopped, so what
            // it asks stays open.
            let own = target == provider_session_id;
            process
                .settle(session_id, Some((&target, own)), &self.events)
                .await;
        }
        Ok(())
    }

    async fn respond(
        &self,
        session_id: &SessionId,
        request_id: Value,
        outcome: std::result::Result<Value, Value>,
    ) -> Result<()> {
        let (process, _) = self.entry(session_id)?;
        process.respond(session_id, &request_id, &outcome).await
    }

    async fn close(&self, session_id: &SessionId) -> Result<()> {
        self.close_with(session_id, false).await.map(drop)
    }

    async fn close_archived(&self, session_id: &SessionId) -> Result<bool> {
        self.close_with(session_id, true).await
    }

    /// Not in a process of the pool: a look that fails or hangs holds up no
    /// session, and what it writes reaches none.
    async fn look(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        folder: &std::path::Path,
    ) -> Result<Looked> {
        let (key, session_env) = split_account(provider, account);
        let process = self.spawn(&key).await?;
        let guard = SpawnGuard {
            process: Some(Arc::clone(&process)),
            grace: self.config.shutdown_grace,
        };
        // A shutdown since then stops it, as it does every process that started.
        let offers = if self.stopped.load(Ordering::Acquire) {
            Err(stopped_error())
        } else {
            self.ask_offers(&process, provider, &session_env, folder)
                .await
        };
        let agent = process.initialize_result();
        let agent = agent.map(|result| result["agentInfo"].clone());
        process.shutdown(self.config.shutdown_grace).await;
        guard.disarm();
        let looked = Looked {
            offers: offers?,
            agent: agent.unwrap_or_default(),
        };
        if serde_json::to_string(&looked)?.len() > MAX_LOOK_BYTES {
            return Err(AgentHostError::Provider(format!(
                "the {} agent says more of a new session than Labby keeps",
                provider.as_str()
            )));
        }
        Ok(looked)
    }

    fn agent_of(&self, session_id: &SessionId) -> Option<Value> {
        self.agent_info(session_id)
            .map(|result| result["agentInfo"].clone())
    }

    async fn set_archived(&self, session: StoredSession<'_>, archived: bool) -> Result<bool> {
        let (method, params) = archive_request(session.id, archived);
        self.manage(session, ARCHIVE_CAPABILITY, method, params)
            .await
            .map(|answer| answer.is_some())
    }

    async fn set_title(&self, session: StoredSession<'_>, title: &str) -> Result<Option<String>> {
        let params = json!({ "sessionId": session.id, "title": title });
        let answer = self
            .manage(session, TITLE_CAPABILITY, "session/set_title", params)
            .await?;
        Ok(answer.map(|answer| {
            let stored = answer.get("title").and_then(Value::as_str);
            stored.unwrap_or(title).to_owned()
        }))
    }

    async fn delete_session(&self, session: StoredSession<'_>) -> Result<bool> {
        let params = json!({ "sessionId": session.id });
        let answer = self
            .manage(session, DELETE_CAPABILITY, "session/delete", params)
            .await;
        match answer {
            Ok(answer) => Ok(answer.is_some()),
            // ACP: one the agent does not have counts as deleted.
            Err(AgentHostError::Provider(error)) if is_unknown_session(&error) => Ok(true),
            Err(error) => Err(error),
        }
    }

    fn history(&self, provider: ProviderKind, account: &AccountLaunch) -> Option<AgentHistory> {
        let spec = self.config.launch(provider)?;
        // As the adapter gets it: the account's wins over the configured one.
        let var = |name: &str| {
            account
                .env
                .get(name)
                .map(|value| value.expose().to_owned())
                .or_else(|| {
                    // Match launch: a configured adapter cannot redirect the machine login.
                    if crate::accounts::is_machine_login(&account.account_id)
                        && crate::accounts::OTHER_LOGIN_ENV.contains(&name)
                    {
                        return None;
                    }
                    spec.env.get(name).cloned()
                })
                .or_else(|| {
                    inherited_env(std::env::vars())
                        .into_iter()
                        .find_map(|(key, value)| (key == name).then_some(value))
                })
                .filter(|value| !value.is_empty())
        };
        match provider {
            ProviderKind::Claude => writers::config_dir(var).map(AgentHistory::Claude),
            ProviderKind::Codex => var(crate::accounts::CODEX_HOME_ENV)
                .map(PathBuf::from)
                .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".codex")))
                .map(AgentHistory::Codex),
            ProviderKind::Custom(_) => None,
        }
    }

    fn retire_login(&self, session_id: &SessionId) {
        let Ok((process, _)) = self.entry(session_id) else {
            return;
        };
        // Claude gets its login with each session.
        if process.provider() == ProviderKind::Codex {
            self.take_out(&process);
        }
    }

    fn left_alone(&self, provider: ProviderKind, account: &AccountId) -> Option<Duration> {
        let now = Instant::now();
        let failing = lock(&self.failing);
        let left = failing.iter().filter(|(key, _)| {
            key.provider == provider && key.account.as_ref().is_none_or(|one| one == account)
        });
        left.map(|(_, failing)| failing.until.saturating_duration_since(now))
            .filter(|left| !left.is_zero())
            .max()
    }

    async fn is_held_elsewhere(&self, session_id: &SessionId) -> bool {
        match self.entry(session_id) {
            Ok((process, id)) => process.is_held_elsewhere(&id).await,
            // Its next start looks again.
            Err(_) => false,
        }
    }

    fn forget(&self, session_id: &SessionId) {
        lock(&self.instructions).remove(session_id);
        lock(&self.instructed).remove(session_id);
        self.client_tools.forget(session_id);
    }

    async fn set_client_tools(&self, session_id: &SessionId, tools: Vec<Value>) -> Result<()> {
        let lines = self.client_tools.set(session_id, tools);
        if lines.is_empty() {
            return Ok(());
        }
        let (process, _) = self.entry(session_id)?;
        process.write_all(lines).await
    }

    fn misses_client_tools(&self, session_id: &SessionId) -> bool {
        self.client_tools.is_outdated(session_id)
    }

    fn instructed_in(&self, session_id: &SessionId) -> Option<String> {
        lock(&self.instructed)
            .get(session_id)
            .and_then(|(_, turn)| turn.clone())
    }

    fn instruct_again(&self, session_id: &SessionId, removed: &[String], empty: bool) -> bool {
        let mut instructed = lock(&self.instructed);
        let gone = instructed.get(session_id).is_some_and(|(_, turn)| {
            // Not known after a restart of this host. Hearing them twice does
            // less harm than never.
            empty
                || match turn {
                    Some(turn) => removed.contains(turn),
                    None => !removed.is_empty(),
                }
        });
        if !gone {
            return false;
        }
        if let Some((text, _)) = instructed.remove(session_id) {
            lock(&self.instructions).insert(session_id.clone(), text);
        }
        true
    }

    fn cannot_fork(&self, provider: ProviderKind) -> bool {
        let offers = lock(&self.offers);
        let known = offers.get(&provider);
        known.is_some_and(|offered| !offered.contains(&FORK_CAPABILITY))
    }

    fn knows_offers(&self, provider: ProviderKind) -> bool {
        lock(&self.offers).contains_key(&provider)
    }
}

impl AcpProviderRuntime {
    /// The agent no longer has the session, or never got it: answer what it still
    /// listens for.
    async fn end_client_tools(&self, process: &AdapterProcess, session_id: &SessionId) {
        let unheard = self.client_tools.close(session_id);
        if process.is_alive()
            && let Err(error) = process.write_all(unheard).await
        {
            tracing::debug!(%error, "could not end an agent's subscriptions");
        }
    }

    /// The process an account's session with these options runs in, and the
    /// environment that goes to the session itself. Codex reads its options,
    /// over those in the operator's own `CODEX_CONFIG`, once per process.
    fn session_process(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        options: &Map<String, Value>,
    ) -> Result<(ProcessKey, BTreeMap<String, String>)> {
        let (mut key, session_env) = split_account(provider, account);
        if provider == ProviderKind::Codex && !options.is_empty() {
            let mut config: Map<String, Value> = self
                .config
                .launch(provider)
                .and_then(|spec| spec.env.get(CODEX_CONFIG_ENV))
                .map(|own| serde_json::from_str(own))
                .transpose()?
                .unwrap_or_default();
            for (name, value) in options {
                match (config.get_mut(name), value) {
                    // The operator's own subagents stay beside Labby's, and win
                    // over one of the same name.
                    (Some(Value::Object(own)), Value::Object(more)) if name == "agents" => {
                        for (agent, given) in more {
                            own.entry(agent.clone()).or_insert_with(|| given.clone());
                        }
                    }
                    _ => {
                        config.insert(name.clone(), value.clone());
                    }
                }
            }
            let config = Value::Object(config).to_string();
            key.env.push((CODEX_CONFIG_ENV.to_owned(), config));
        }
        Ok((key, session_env))
    }

    /// Send a request about one of an agent's sessions, open or not, starting
    /// the agent for it if need be. `None` when it lacks `capability`.
    async fn manage(
        &self,
        session: StoredSession<'_>,
        capability: &'static str,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>> {
        let provider = session.provider;
        let known = lock(&self.offers).get(&provider).cloned();
        if known.is_some_and(|offered| !offered.contains(&capability)) {
            return Ok(None);
        }
        let (key, _) = self.session_process(provider, session.account, session.options)?;
        let lease = self.process(key).await?;
        let process = Arc::clone(lease.process());
        let result = if process.advertises(capability) {
            managed(&process, method, params).await.map(Some)
        } else {
            Ok(None)
        };
        drop(lease);
        self.stop_if_idle(&process).await;
        result
    }

    /// Ask an agent that can say so who is signed in to it and what is left of
    /// its quota, without holding up the session's start. The answers are the
    /// whole process's, so only where one owner has it, and never where each
    /// session brings its own login.
    /// One that has just got another owner no longer tells its first one of a
    /// change, so what that one was told goes.
    fn tell_account_state(&self, process: &Arc<AdapterProcess>, session_id: &SessionId, own: bool) {
        for (capability, method) in [
            ("/auth/status", AUTH_STATUS_METHOD),
            ("/quota", QUOTA_STATUS_METHOD),
        ] {
            if !process.advertises(capability) {
                continue;
            }
            if !process.has_single_owner() {
                let events = self.events.clone();
                let sessions = process.sessions();
                tokio::spawn(async move {
                    for session_id in sessions {
                        let unknown = ProviderEvent::Notification {
                            session_id,
                            method: method.to_owned(),
                            params: Value::Null,
                        };
                        if events.send(unknown).await.is_err() {
                            return;
                        }
                    }
                });
                continue;
            }
            if !own {
                continue;
            }
            let process = Arc::clone(process);
            let session_id = session_id.clone();
            tokio::spawn(async move {
                let asked = process.request(method, json!({}), Follow::Tell(session_id, method));
                match tokio::time::timeout(STATUS_TIMEOUT, asked).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => tracing::debug!(%error, method, "adapter status failed"),
                    Err(_) => tracing::debug!(method, "adapter status timed out"),
                }
            });
        }
    }

    /// Close a session, and archive it with its agent first if asked to.
    /// Returns whether the agent archived it.
    async fn close_with(&self, session_id: &SessionId, archived: bool) -> Result<bool> {
        // Says that it failed until it has not, also when it is cancelled.
        let (ended, closing) = watch::channel(Some("an earlier close did not finish".to_owned()));
        let gone = || AgentHostError::NotFound(format!("agent session {session_id}"));
        let (process, provider_session_id, earlier) = {
            let mut sessions = lock(&self.sessions);
            let entry = sessions.get_mut(session_id).ok_or_else(gone)?;
            let earlier = entry.closing.clone();
            entry.closing.get_or_insert(closing);
            (
                Arc::clone(&entry.process),
                entry.provider_session_id.clone(),
                earlier,
            )
        };
        if let Some(mut earlier) = earlier {
            // Gone only if that close says so when it ends. A session started
            // under this id since then is not the one to close.
            while earlier.changed().await.is_ok() {}
            let failed = earlier.borrow().clone();
            return Err(failed.map_or_else(gone, AgentHostError::Provider));
        }
        let reservation = CloseReservation {
            sessions: &self.sessions,
            session_id,
            process: &process,
            provider_session_id: &provider_session_id,
        };
        let grace = self.config.shutdown_grace;
        let mut kept = false;
        let mut unclosed = None;
        let mut silent = false;
        if process.is_alive() {
            // Stop any running turn even when the adapter can't close sessions.
            // One that hangs may take nothing at all.
            let stop = async {
                let cancel = json!({ "sessionId": provider_session_id });
                if let Err(error) = process.notify("session/cancel", &cancel).await {
                    tracing::debug!(%error, "adapter session/cancel failed");
                }
                self.settle_open_requests(&process, session_id).await;
            };
            if tokio::time::timeout(grace, stop).await.is_err() {
                tracing::debug!(%session_id, "an adapter took no session/cancel");
            }
            if archived && process.advertises(ARCHIVE_CAPABILITY) {
                // ACP: archiving an open session closes it too.
                match archive(&process, &provider_session_id, true).await {
                    Ok(()) => kept = true,
                    Err(error) => tracing::debug!(%error, "adapter session/archive failed"),
                }
            }
            if kept {
                // Archived, so closed.
            } else if process.advertises("/sessionCapabilities/close") {
                let params = json!({ "sessionId": provider_session_id });
                let closing = process.request("session/close", params, Follow::Nothing);
                match tokio::time::timeout(self.config.close_timeout, closing).await {
                    Ok(Ok(_)) => {}
                    // One it no longer has is closed.
                    Ok(Err(AgentHostError::Provider(error))) if is_unknown_session(&error) => {}
                    Ok(Err(error)) => unclosed = Some(error.to_string()),
                    Err(_) => {
                        unclosed = Some("it did not answer in time".to_owned());
                        silent = true;
                    }
                }
            } else {
                unclosed = Some("it cannot close one session by itself".to_owned());
            }
        }
        // Requests that arrived after the first settlement: unroute first so
        // no more can, then settle what is left.
        process.unregister(&provider_session_id, session_id);
        if process.is_alive() {
            let settle = async {
                self.end_client_tools(&process, session_id).await;
                self.settle_open_requests(&process, session_id).await;
            };
            if tokio::time::timeout(grace, settle).await.is_err() {
                tracing::debug!(%session_id, "an adapter took no answers");
            }
        }
        drop(reservation);
        self.stop_if_idle(&process).await;
        if silent {
            // This session's next start is not to wait for it.
            self.set_aside_if_hung(&process).await;
        }
        // Other sessions keep the adapter running, and so maybe this one.
        let failed = unclosed.filter(|_| process.is_alive()).map(|why| {
            let agent = process.provider().as_str();
            format!("the {agent} agent did not confirm that it closed the session: {why}")
        });
        ended.send_replace(failed.clone());
        match failed {
            Some(why) => Err(AgentHostError::Provider(why)),
            None => Ok(kept),
        }
    }
}

/// Take `process` out of the ones that starts can use. Returns whether it was
/// one.
fn without(
    processes: &mut HashMap<ProcessKey, ProcessSlot>,
    process: &Arc<AdapterProcess>,
) -> bool {
    let before = processes.len();
    processes.retain(|_, slot| {
        !slot
            .get()
            .is_some_and(|running| Arc::ptr_eq(running, process))
    });
    processes.len() < before
}

/// Open a session the agent names in its answer: `session/new` or
/// `session/fork`.
async fn create(
    process: &AdapterProcess,
    request: &StartSession,
    method: &str,
    params: Map<String, Value>,
) -> Result<(String, Value)> {
    let register = Follow::Register(request.session_id.clone(), request.owner.clone());
    let result = process
        .request(method, Value::Object(params), register)
        .await?;
    let id = result
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| AgentHostError::Provider(format!("the {method} answer has no sessionId")))?;
    // An id another session already has: its messages would go there. An exited
    // adapter has no routes left to tell which it was.
    if !process.routes(&id, &request.session_id) {
        if !process.is_alive() {
            return Err(AgentHostError::ProviderExited(
                "the agent exited while it opened the session".into(),
            ));
        }
        return Err(AgentHostError::Conflict(format!(
            "adapter session {id} is already open"
        )));
    }
    Ok((id, result))
}

/// Whether an agent refused a session because it does not know it.
pub(crate) fn says_unknown(error: &AgentHostError) -> bool {
    match error {
        AgentHostError::Provider(error) => is_unknown_session(error),
        // It said so when it was asked for the session's status.
        AgentHostError::NotFound(_) => true,
        _ => false,
    }
}

/// Whether an agent's error is ACP's "resource not found".
pub(crate) fn is_unknown_session(error: &str) -> bool {
    serde_json::from_str::<Value>(error).is_ok_and(|error| error["code"] == -32002)
}

/// ACP `session/archive` or `session/unarchive`, which only an agent with
/// [`ARCHIVE_CAPABILITY`] takes.
fn archive_request(provider_session_id: &str, archived: bool) -> (&'static str, Value) {
    let method = if archived {
        "session/archive"
    } else {
        "session/unarchive"
    };
    (method, json!({ "sessionId": provider_session_id }))
}

async fn archive(
    process: &AdapterProcess,
    provider_session_id: &str,
    archived: bool,
) -> Result<()> {
    let (method, params) = archive_request(provider_session_id, archived);
    managed(process, method, params).await.map(drop)
}

/// A request about a session in the agent's history, answered in time.
async fn managed(process: &AdapterProcess, method: &str, params: Value) -> Result<Value> {
    let request = process.request(method, params, Follow::Nothing);
    match tokio::time::timeout(MANAGE_TIMEOUT, request).await {
        Ok(answer) => answer,
        Err(_) => Err(AgentHostError::Provider(format!(
            "the {} adapter did not answer {method} in time",
            process.provider().as_str()
        ))),
    }
}

/// The host's `initialize`: ACP v1, questions by form and URL, no file system
/// or terminal (the agents use their own).
fn initialize_request() -> InitializeRequest {
    let elicitation = ElicitationCapabilities::new()
        .form(ElicitationFormCapabilities::new())
        .url(ElicitationUrlCapabilities::new());
    InitializeRequest::new(ProtocolVersion::V1)
        .client_capabilities(ClientCapabilities::new().elicitation(elicitation))
        .client_info(Implementation::new(
            "labby-agent-host",
            env!("CARGO_PKG_VERSION"),
        ))
}

/// `initialize` as sent. The client capabilities for the updates the mapper
/// shows (notices, boolean config options, compactions and plans) are set on
/// the JSON, so they need none of the schema crate's unstable features.
fn initialize_params() -> Result<Value> {
    let mut params = serde_json::to_value(initialize_request())?;
    let capabilities = &mut params["clientCapabilities"];
    capabilities["session"]["notices"] = json!({});
    // Boolean config options, compactions and plan updates map to AHP too.
    capabilities["session"]["configOptions"] = json!({"boolean": {}});
    capabilities["session"]["compaction"] = json!({});
    capabilities["session"]["promptSuggestions"] = json!({});
    capabilities["session"]["tokenUsage"] = json!({});
    capabilities["session"]["cursors"] = json!({});
    // Unstable in ACP v1, where claude-agent-acp takes it.
    capabilities["session"]["rewind"] = json!({});
    capabilities["plan"] = json!({});
    // Each subagent is shown as a chat of its own.
    capabilities["subagents"] = json!({});
    Ok(params)
}

/// Split an account's launch into the process key and the per-session env.
fn split_account(
    provider: ProviderKind,
    account: &AccountLaunch,
) -> (ProcessKey, BTreeMap<String, String>) {
    let mut env = Vec::new();
    let mut session_env = BTreeMap::new();
    for (name, value) in &account.env {
        let per_session =
            provider == ProviderKind::Claude && CLAUDE_SESSION_ENV.contains(&name.as_str());
        if per_session {
            session_env.insert(name.clone(), value.expose().to_owned());
        } else {
            env.push((name.clone(), value.expose().to_owned()));
        }
    }
    let own_process =
        provider == ProviderKind::Codex || crate::accounts::is_machine_login(&account.account_id);
    let account = own_process.then(|| account.account_id.clone());
    (
        ProcessKey {
            provider,
            account,
            env,
            lists: false,
        },
        session_env,
    )
}

/// Have a Codex process not warn of unfinished features, on top of the
/// configuration it gets anyway. Set for the process and not in an account's
/// `config.toml`, so it holds for accounts that are already there, for borrowed
/// ones and for the machine's own login. An operator's own choice stays.
fn hide_codex_feature_warning(spec: &LaunchSpec, env: &mut Vec<(String, String)>) {
    let given = env.iter().find(|(name, _)| name == CODEX_CONFIG_ENV);
    let given = given
        .map(|(_, config)| config)
        .or_else(|| spec.env.get(CODEX_CONFIG_ENV));
    let config = given.map(|config| serde_json::from_str::<Map<String, Value>>(config));
    // One that is not an object is the adapter's to refuse.
    let Ok(mut config) = config.unwrap_or_else(|| Ok(Map::new())) else {
        return;
    };
    config
        .entry(CODEX_NO_FEATURE_WARNING)
        .or_insert(Value::Bool(true));
    env.retain(|(name, _)| name != CODEX_CONFIG_ENV);
    env.push((
        CODEX_CONFIG_ENV.to_owned(),
        Value::Object(config).to_string(),
    ));
}

/// ACP: a prompt may only carry the content types the agent's
/// `promptCapabilities` allow. Text and resource links are always allowed.
fn check_prompt_content(process: &AdapterProcess, params: &Value) -> Result<()> {
    let blocks = params.get("prompt").and_then(Value::as_array);
    for block in blocks.into_iter().flatten() {
        let needs = match block.get("type").and_then(Value::as_str) {
            Some("image") => Some(("/promptCapabilities/image", "images")),
            Some("audio") => Some(("/promptCapabilities/audio", "audio")),
            Some("resource") => Some(("/promptCapabilities/embeddedContext", "embedded files")),
            _ => None,
        };
        if let Some((pointer, what)) = needs
            && !process.advertises(pointer)
        {
            return Err(AgentHostError::InvalidRequest(format!(
                "the {} agent does not accept {what} in a prompt",
                process.provider().as_str()
            )));
        }
    }
    Ok(())
}

/// `session/new`, `session/load` and `session/resume` params without the id,
/// and the instructions to put at the start of the first prompt when the
/// agent takes no `systemPrompt`, behind what a side chat is told. `advertises` reads the agent's capabilities.
///
/// Labby's MCP endpoints are Streamable HTTP, so they go only to an adapter
/// that advertised `mcpCapabilities.http`, as ACP requires. A client's own
/// servers and system prompt must suit the agent, or the start fails with the
/// reason.
fn session_params(
    request: &StartSession,
    session_env: &BTreeMap<String, String>,
    advertises: impl Fn(&str) -> bool,
) -> Result<(Map<String, Value>, Option<String>)> {
    let mut params = Map::new();
    params.insert(
        "cwd".to_owned(),
        Value::String(request.cwd.to_string_lossy().into_owned()),
    );
    if !request.additional_directories.is_empty() {
        if !advertises(DIRECTORIES_CAPABILITY) {
            return Err(AgentHostError::InvalidRequest(format!(
                "the {} agent works in one folder only; remove the others from the session",
                request.provider.as_str()
            )));
        }
        let folders = request.additional_directories.iter();
        let folders: Vec<_> = folders.map(|folder| folder.to_string_lossy()).collect();
        params.insert("additionalDirectories".to_owned(), json!(folders));
    }
    let servers: Vec<McpServer> = if advertises("/mcpCapabilities/http") {
        request.mcp_servers.iter().map(mcp_server).collect()
    } else {
        if !request.mcp_servers.is_empty() {
            tracing::warn!(
                provider = request.provider.as_str(),
                "adapter does not accept HTTP MCP servers; its session gets no Labby MCP endpoint"
            );
        }
        Vec::new()
    };
    if request.extras.read_only && !request.extras.mcp_servers.is_empty() {
        return Err(AgentHostError::InvalidRequest(
            "this session only reads, so it takes no MCP servers but Labby's".into(),
        ));
    }
    let mut servers = serde_json::to_value(servers)?;
    if let Some(list) = servers.as_array_mut() {
        for server in &request.extras.mcp_servers {
            check_client_mcp_server(request.provider, server, &advertises)?;
            list.push(server.clone());
        }
    }
    params.insert("mcpServers".to_owned(), servers);
    // Codex got its options with its process.
    let options = match request.provider {
        ProviderKind::Claude if request.extras.read_only => read_only_options(),
        ProviderKind::Claude => request.extras.agent_options.clone(),
        other if request.extras.read_only => {
            return Err(AgentHostError::InvalidRequest(format!(
                "this session only reads, which the {} agent cannot be kept to; use Claude",
                other.as_str()
            )));
        }
        _ => Map::new(),
    };
    if let Some(meta) = session_meta(request.provider, options, session_env) {
        params.insert("_meta".to_owned(), meta);
    }
    let mut instructions = None;
    if let Some(prompt) = &request.extras.system_prompt {
        let mode = prompt
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("append");
        if advertises("/sessionCapabilities/systemPrompt")
            && (mode == "append"
                || advertises(&format!("/sessionCapabilities/systemPrompt/mode/{mode}")))
        {
            params.insert("systemPrompt".to_owned(), prompt.clone());
        } else if mode != "append" {
            return Err(AgentHostError::InvalidRequest(format!(
                "the {} agent does not take a {mode} system prompt",
                request.provider.as_str()
            )));
        } else {
            instructions = Some(prompt_text(prompt)?);
        }
    }
    // First, so that a replay can tell it from what the person wrote.
    if let Some(context) = &request.extras.context {
        instructions = Some(match instructions {
            Some(text) => format!("{context}\n\n{text}"),
            None => context.clone(),
        });
    }
    Ok((params, instructions))
}

/// The `_meta` that gives a Claude session its options and login. Codex got both
/// with its process.
fn session_meta(
    provider: ProviderKind,
    options: Map<String, Value>,
    session_env: &BTreeMap<String, String>,
) -> Option<Value> {
    if provider != ProviderKind::Claude {
        return None;
    }
    let mut options = options;
    if !session_env.is_empty() {
        let env = options.entry("env").or_insert_with(|| json!({}));
        for (name, value) in session_env {
            env[name] = json!(value);
        }
    }
    let settings = options.entry("settings").or_insert_with(|| json!({}));
    settings["cleanupPeriodDays"] = json!(CLAUDE_KEEPS_CHATS_DAYS);
    Some(json!({ "claudeCode": { "options": options } }))
}

/// A Claude session that changes nothing: of its own tools only web search, and
/// Labby's, which its token keeps to reading. The settings files could bring
/// hooks, plugins and more servers, and `@/a/file` in a message would attach
/// that file. Any other tool of Labby's asks the owner first.
fn read_only_options() -> Map<String, Value> {
    let labby = format!("mcp__{}__codemode_read", crate::mcp_token::LABBY_MCP_SERVER);
    let mut options = Map::new();
    options.insert("tools".to_owned(), json!(["WebSearch"]));
    options.insert("allowedTools".to_owned(), json!(["WebSearch", labby]));
    options.insert("settingSources".to_owned(), json!([]));
    options.insert("strictMcpConfig".to_owned(), json!(true));
    options.insert(
        "env".to_owned(),
        json!({"CLAUDE_CODE_DISABLE_ATTACHMENTS": "1", "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1"}),
    );
    options
}

/// Refuse options a client may not set, or any at all for an agent with no
/// agreed place for them.
pub(crate) fn check_agent_options(
    provider: ProviderKind,
    options: &Map<String, Value>,
) -> Result<()> {
    let allowed = match provider {
        ProviderKind::Claude => CLAUDE_OPTIONS,
        ProviderKind::Codex => CODEX_OPTIONS,
        ProviderKind::Custom(_) => &[],
    };
    for (name, value) in options {
        let names = match (provider, name.as_str(), value) {
            (ProviderKind::Claude, "env" | "settings", Value::Object(inner)) => {
                inner.keys().map(|key| format!("{name}.{key}")).collect()
            }
            // Codex takes `features.apps` for the key of a table too.
            (ProviderKind::Codex, _, _) => {
                vec![name.split('.').next().unwrap_or_default().to_owned()]
            }
            _ => vec![name.clone()],
        };
        if let Some(refused) = names.iter().find(|name| !allowed.contains(&name.as_str())) {
            return Err(AgentHostError::InvalidRequest(format!(
                "a client cannot set {refused} for the {} agent in agentOptions",
                provider.as_str()
            )));
        }
    }
    Ok(())
}

/// ACP: stdio servers are always allowed; HTTP and SSE only when the agent
/// advertises them.
fn check_client_mcp_server(
    provider: ProviderKind,
    server: &Value,
    advertises: impl Fn(&str) -> bool,
) -> Result<()> {
    let name = server
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| AgentHostError::InvalidRequest("an MCP server has no name".into()))?;
    let kind = server.get("type").and_then(Value::as_str);
    if name == crate::client_tools::SERVER {
        return Err(AgentHostError::InvalidRequest(format!(
            "an MCP server cannot be named {name:?}: the host gives the agent the clients' own tools under it"
        )));
    }
    let allowed = match kind {
        None | Some("stdio") => server.get("command").is_some_and(Value::is_string),
        Some(transport @ ("http" | "sse")) => {
            server.get("url").is_some_and(Value::is_string)
                && advertises(&format!("/mcpCapabilities/{transport}"))
        }
        Some(_) => false,
    };
    if allowed {
        return Ok(());
    }
    Err(AgentHostError::InvalidRequest(format!(
        "the {} agent cannot use MCP server {name:?} ({} transport, or its command or url is missing)",
        provider.as_str(),
        kind.unwrap_or("stdio")
    )))
}

/// The text of an ACP `systemPrompt`'s blocks, joined by blank lines.
fn prompt_text(prompt: &Value) -> Result<String> {
    let blocks = prompt
        .get("content")
        .and_then(Value::as_array)
        .filter(|blocks| !blocks.is_empty())
        .ok_or_else(|| AgentHostError::InvalidRequest("systemPrompt has no content".into()))?;
    let text: Option<Vec<&str>> = blocks
        .iter()
        .map(|block| {
            (block.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| block.get("text").and_then(Value::as_str))
                .flatten()
        })
        .collect();
    text.map(|parts| parts.join("\n\n")).ok_or_else(|| {
        AgentHostError::InvalidRequest("systemPrompt content must be text blocks".into())
    })
}

fn mcp_server(endpoint: &McpEndpoint) -> McpServer {
    let auth = HttpHeader::new(
        "Authorization",
        format!("Bearer {}", endpoint.bearer.expose()),
    );
    McpServer::Http(
        McpServerHttp::new(endpoint.name.clone(), endpoint.url.clone()).headers(vec![auth]),
    )
}

/// The `REQUEST_SETTLED_METHOD` params telling clients the host answered a request.
pub(crate) fn settled_params(
    request_id: &Value,
    method: &str,
    answer: &std::result::Result<Value, Value>,
) -> Value {
    json!({ "requestId": request_id, "method": method, "answer": outcome_json(answer) })
}

/// ACP's answer for an agent request the host settles on cancel or close.
pub(crate) fn cancelled_answer(method: &str) -> std::result::Result<Value, Value> {
    match method {
        "session/request_permission" => Ok(json!({ "outcome": { "outcome": "cancelled" } })),
        "elicitation/create" => Ok(json!({ "action": "cancel" })),
        _ => Err(rpc::error_object(-32800, "request cancelled")),
    }
}

fn outcome_json(outcome: &std::result::Result<Value, Value>) -> Value {
    match outcome {
        Ok(result) => json!({ "result": result }),
        Err(error) => json!({ "error": error }),
    }
}

fn stopped_error() -> AgentHostError {
    AgentHostError::ProviderExited("the provider runtime is shut down".into())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod attached_chat_tests;
#[cfg(all(test, unix))]
mod client_action_tests;
#[cfg(all(test, unix))]
mod conformance_tests;
#[cfg(all(test, unix))]
mod limit_tests;
#[cfg(test)]
mod look_tests;
#[cfg(test)]
mod message_model_tests;
#[cfg(all(test, unix))]
mod removed_account_tests;
#[cfg(test)]
mod rewind_tests;
#[cfg(all(test, unix))]
mod session_tests;
#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
mod v2_tests;
