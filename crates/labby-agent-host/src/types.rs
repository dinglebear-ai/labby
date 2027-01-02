//! Shared vocabulary and the seams between the host's parts.
//!
//! The host core consumes [`SessionStore`] and [`ProviderRuntime`]; the store
//! implements the first, the provider runtime the second, and the provider
//! runtime consumes the [`AccountLaunch`] that an [`AccountResolver`] returns.
//! Raw ACP payloads cross these seams as JSON so that nothing an adapter sends
//! is lost before the mapper decides what it becomes.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ahp_types::state::SessionConfigPropertySchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Result;
use crate::provider::{StoredChatQuery, StoredChats};

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wrap an existing identifier.
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The identifier as text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

string_id!(
    /// A host session, the AHP session URI's identity. Not the adapter's own id.
    SessionId
);
string_id!(
    /// One stored Claude or Codex login.
    AccountId
);
string_id!(
    /// The Labby principal that owns a session or account, as the product's
    /// access store names it. Opaque to this crate.
    OwnerId
);

impl SessionId {
    /// A fresh random session id.
    #[must_use]
    pub fn generate() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

/// Which agent an adapter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderKind {
    /// Claude Code through `claude-agent-acp`.
    Claude,
    /// Codex through `codex-acp`.
    Codex,
    /// Any other ACP agent, declared as `[agent_host.<name>]`. It brings its
    /// own login, so it has no Labby accounts.
    Custom(CustomProvider),
}

/// The name of a configured ACP agent. Interned, so the kind stays `Copy`;
/// there are only as many as the config declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CustomProvider(&'static str);

/// Longest provider name.
const MAX_PROVIDER_NAME: usize = 32;

/// Every custom agent name in use, kept so a kind stays `Copy`.
static NAMES: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Whether a custom agent name has been kept.
#[cfg(test)]
pub(crate) fn is_interned(name: &str) -> bool {
    NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(name)
}

impl ProviderKind {
    /// Stable lowercase name, as AHP's `provider` field carries it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Custom(CustomProvider(name)) => name,
        }
    }

    /// The kind a name stands for. Any name other than `claude` and `codex`
    /// is a custom agent: lowercase letters, digits, `-` and `_`, starting
    /// with a letter, up to 32 characters. Each new name is kept for the life
    /// of the process, so a name a client sends is checked against the
    /// configured agents before it comes here.
    pub fn from_name(name: &str) -> Result<Self> {
        match name {
            "claude" => return Ok(Self::Claude),
            "codex" => return Ok(Self::Codex),
            _ => {}
        }
        let valid = name.len() <= MAX_PROVIDER_NAME
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !valid {
            return Err(crate::AgentHostError::InvalidRequest(format!(
                "provider name {name:?} must be up to {MAX_PROVIDER_NAME} lowercase letters, digits, - or _, starting with a letter"
            )));
        }
        let mut names = NAMES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let interned = if let Some(existing) = names.get(name) {
            *existing
        } else {
            let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
            names.insert(leaked);
            leaked
        };
        Ok(Self::Custom(CustomProvider(interned)))
    }

    /// Whether sessions of this kind run under a Labby account.
    #[must_use]
    pub const fn has_accounts(self) -> bool {
        !matches!(self, Self::Custom(_))
    }
}

impl Serialize for ProviderKind {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ProviderKind {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Self::from_name(&name).map_err(serde::de::Error::custom)
    }
}

/// One entry in the session index. Chat history stays with the agent and is
/// read back through ACP when a client opens the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Host session id.
    pub id: SessionId,
    /// Owning principal.
    pub owner: OwnerId,
    /// Which agent runs it.
    pub provider: ProviderKind,
    /// Account the session runs under; kept for resume.
    pub account: Option<AccountId>,
    /// The adapter's own session id, once the adapter has answered.
    pub provider_session_id: Option<String>,
    /// Working directories; the first is the adapter's `cwd`.
    pub working_directories: Vec<PathBuf>,
    /// Title, from the agent or a client.
    pub title: Option<String>,
    /// Creation time.
    pub created_at: jiff::Timestamp,
    /// Last change.
    pub updated_at: jiff::Timestamp,
    /// Its agent can look things up and change nothing. Kept with the session
    /// itself, so that no session comes back without it.
    pub read_only: bool,
}

/// A secret string whose `Debug` output is redacted. Never log or persist
/// [`SecretValue::expose`]'s result.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wrap a secret.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself, for handing to a child process or a header.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// What clients have to sign in to for an agent, with AHP's `authenticate`:
/// `[agent_host.<name>.sign_in]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignInSpec {
    /// The resource the token is for, as its RFC 9728 metadata names it.
    #[serde(deserialize_with = "crate::provider::not_blank")]
    pub resource: String,
    /// The environment variable that the agent reads the token from.
    #[serde(deserialize_with = "crate::provider::not_blank")]
    pub env: String,
    /// The resource's name, for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The authorization servers that a client can get a token from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorization_servers: Vec<String>,
    /// The scopes a token needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Whether the agent does nothing without a token.
    #[serde(default = "yes")]
    pub required: bool,
}

fn yes() -> bool {
    true
}

/// What an account adds to an adapter's launch: its id and the environment
/// that selects it (`CLAUDE_CODE_OAUTH_TOKEN` for Claude, `CODEX_HOME` for
/// Codex). Held in memory only.
#[derive(Debug, Clone)]
pub struct AccountLaunch {
    /// The account chosen, after defaults are applied.
    pub account_id: AccountId,
    /// Environment variables set on the adapter process.
    pub env: BTreeMap<String, SecretValue>,
}

/// An MCP server passed to the agent in ACP `session/new`.
#[derive(Debug, Clone)]
pub struct McpEndpoint {
    /// Server name the agent sees.
    pub name: String,
    /// Streamable HTTP URL.
    pub url: String,
    /// Session-scoped bearer token.
    pub bearer: SecretValue,
}

/// Where an agent keeps the history of its sessions, for the agents whose files
/// Labby knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentHistory {
    /// Claude Code's config folder.
    Claude(PathBuf),
    /// A `CODEX_HOME`.
    Codex(PathBuf),
}

/// Everything the provider runtime needs to start or resume one session.
#[derive(Debug, Clone)]
pub struct StartSession {
    /// Host session id.
    pub session_id: SessionId,
    /// Owning principal.
    pub owner: OwnerId,
    /// Which agent to run.
    pub provider: ProviderKind,
    /// Account environment for the adapter process.
    pub account: AccountLaunch,
    /// Adapter working directory.
    pub cwd: PathBuf,
    /// More folders the agent may work in, for one that takes them.
    pub additional_directories: Vec<PathBuf>,
    /// MCP servers for `session/new`.
    pub mcp_servers: Vec<McpEndpoint>,
    /// Adapter session id to resume instead of creating a new one.
    pub resume: Option<String>,
    /// Another adapter session of the same account to copy instead.
    pub fork: Option<ForkPoint>,
    /// What the client added to the session.
    pub extras: SessionExtras,
}

/// One of an agent's own sessions, open or not.
#[derive(Debug, Clone, Copy)]
pub struct StoredSession<'a> {
    /// Which agent has it.
    pub provider: ProviderKind,
    /// The account it runs under.
    pub account: &'a AccountLaunch,
    /// The options a client gave it, which with Codex select its process.
    pub options: &'a serde_json::Map<String, Value>,
    /// The agent's own id for it.
    pub id: &'a str,
}

/// Where a new session branches off another one (ACP `session/fork`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkPoint {
    /// The adapter's id of the session to copy.
    pub provider_session_id: String,
    /// The position to copy up to; all of it when `None`.
    pub cursor_id: Option<String>,
}

/// What a client adds to an agent's ACP session at `createSession`, under
/// `_meta.acp`: sent on every start and resume of the session. A server's
/// headers or environment can hold secrets, so the session index never holds
/// them in the clear: a store keeps them sealed ([`SessionStore::put_extras`])
/// so that they survive a restart.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionExtras {
    /// ACP `McpServer` objects, sent beside the host's own.
    pub mcp_servers: Vec<Value>,
    /// The names of the MCP servers, the host's own included, that a client
    /// stopped: the agent is started without them.
    pub stopped_mcp_servers: Vec<String>,
    /// ACP `systemPrompt`. An agent that does not advertise
    /// `sessionCapabilities.systemPrompt` gets an `append` prompt's text at
    /// the start of the session's first prompt instead.
    pub system_prompt: Option<Value>,
    /// The agent's own options, as its adapter names them: the Claude Agent
    /// SDK's for Claude, `config.toml` keys for Codex. Only those that
    /// `check_agent_options` lets through.
    pub agent_options: serde_json::Map<String, Value>,
    /// Labby's own MCP server, when a client asked that the host approves its
    /// tool calls, so that the agent goes on while no client is connected.
    /// `None` when the client did not say.
    pub approve_mcp_servers: Option<Vec<String>>,
    /// A prompt has carried the `systemPrompt`'s text to an agent that takes
    /// none, so a restarted host does not send it again.
    pub instructions_delivered: bool,
    /// Session settings that differ from what the agent started with, as it
    /// last confirmed them. A restarted agent is set back to them.
    pub settings: serde_json::Map<String, Value>,
    /// What the agent calls the values it was asked for.
    pub own_names: crate::OwnNames,
    /// The session config the agent last listed, so that a client sees what a
    /// restored session offers before its agent runs again.
    pub config: Option<ahp_types::state::SessionConfigState>,
    /// A client archived the session.
    pub archived: bool,
    /// The agent keeps the session in its own archive, as far as the host
    /// knows. While it differs from `archived` the agent has yet to be told.
    pub agent_archived: bool,
    /// The title the agent gave the session before a client gave it one, empty
    /// when the host knows of none. The agent can say it again, at each start or
    /// at any time, and is ignored.
    pub replaced_title: Option<String>,
    /// The webhook conversation it goes on for: later events of it come here.
    pub conversation: Option<String>,
    /// The agent reads what others wrote, so it can look things up and change
    /// nothing, whoever goes on with it. Stored as [`SessionRecord::read_only`],
    /// and for the agent session itself: see [`SessionStore::only_reads`].
    #[serde(skip)]
    pub read_only: bool,
    /// The automation and run the session was started for.
    pub automation: Option<ahp_types::state::AutomationSessionOrigin>,
    /// The agent opened the session as a new one and has had no message in it
    /// since, so it may have kept nothing of it.
    pub unprompted: bool,
    /// The chat is from outside Labby and no agent has opened it here yet. Its
    /// history is read without opening it, since agents write to what they open.
    pub unopened: bool,
    /// The comments clients left on files in the session.
    pub annotations: Vec<ahp_types::state::Annotation>,
    /// For a chat beside a session's first: the URI of the session that lists it.
    pub parent: Option<String>,
    /// The first chat's URI, kept once others can name it.
    pub chat: Option<String>,
    /// A session's chats in the order clients see them, once it had several.
    pub chats: Vec<String>,
    /// The AHP origin of a chat that `createChat` made.
    pub origin: Option<Value>,
    /// That chat names its own working directories, not its session's.
    pub own_directories: bool,
    /// The folders of the session that its first chat works in, once a client
    /// chose them. None: all of them.
    pub chat_directories: Vec<String>,
    /// A client closed the first chat, and the session goes on without it.
    pub first_closed: bool,
    /// What a side chat's agent is told of the chat it was opened from. It goes
    /// with the instructions, and counts as delivered with them.
    pub context: Option<String>,
    /// Replies whose words the agent may not have, oldest first: one that runs,
    /// and those that were cut off.
    pub replies: Vec<KeptReply>,
    /// What clients wrote in the session's own chat that its agent does not
    /// have yet.
    pub waiting: WaitingInput,
}

/// What clients wrote in a chat that its agent does not have yet. A restarted
/// Labby shows it again, and sends none of it until a client goes on.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WaitingInput {
    /// The newest turn a client started, until its prompt goes out: with how it
    /// ended if the agent never got it, and else with no response.
    pub started: Option<ahp_types::state::Turn>,
    /// The current steering message, unless the agent has taken it.
    pub steering: Option<ahp_types::state::PendingMessage>,
    /// The pending messages of both kinds, in their order.
    pub pending: Vec<ahp_types::state::PendingMessage>,
    /// What a client is still writing.
    pub draft: Option<ahp_types::state::Message>,
    /// What was said in the chats that these messages attach, and that of the
    /// chat's newest turn.
    pub attached: Vec<AttachedChat>,
}

/// What was said in another chat when a message that attaches it was accepted.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AttachedChat {
    /// The chat's URI.
    pub resource: String,
    /// The last turn of it that counts. None when it had none.
    pub end_turn: Option<String>,
    /// What was said up to there.
    pub text: String,
    /// The earlier part is left out for its length.
    pub cut: bool,
}

impl WaitingInput {
    /// Whether nothing waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A reply as far as Labby has to give it back after a restart.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeptReply {
    /// The turn's id in the chat. The agent does not know it.
    pub turn_id: String,
    /// The end of the message it answers, to know the agent's copy of it by.
    pub asked: String,
    /// That message had attachments, which the agent's copy has as text too.
    pub attached: bool,
    /// How many earlier messages that the agent got could be taken for it.
    pub nth: usize,
    /// How many later ones could.
    pub later: usize,
    /// It was cut off before, and went on.
    pub goes_on: bool,
    /// When it started, as an ISO 8601 timestamp.
    pub started_at: String,
    /// How long it ran, in milliseconds. None while it runs, and after a kill,
    /// which leaves no time to say so.
    pub duration: Option<i64>,
    /// The person stopped it, not Labby.
    pub stopped: bool,
    /// The texts it had by then, after its last tool call.
    pub words: Vec<String>,
    /// The ends of the texts above those.
    pub above: Vec<String>,
}

impl SessionExtras {
    /// Whether there is anything a restart must keep.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mcp_servers.is_empty()
            && self.stopped_mcp_servers.is_empty()
            && self.system_prompt.is_none()
            && self.agent_options.is_empty()
            && self.approve_mcp_servers.is_none()
            && self.settings.is_empty()
            && self.config.is_none()
            && !self.archived
            && !self.agent_archived
            && !self.own_directories
            && self.chat_directories.is_empty()
            && self.replaced_title.is_none()
            && self.conversation.is_none()
            && self.automation.is_none()
            && !self.unprompted
            && !self.unopened
            && self.annotations.is_empty()
            && self.parent.is_none()
            && self.chat.is_none()
            && !self.first_closed
            && self.chats.is_empty()
            && self.origin.is_none()
            && self.context.is_none()
            && self.replies.is_empty()
            && self.waiting.is_empty()
    }
}

// Server headers and environment can hold secrets: show only the shape.
impl fmt::Debug for SessionExtras {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionExtras")
            .field("mcp_servers", &self.mcp_servers.len())
            .field("stopped_mcp_servers", &self.stopped_mcp_servers.len())
            .field("system_prompt", &self.system_prompt.is_some())
            .field("agent_options", &self.agent_options.len())
            .field("approve_mcp_servers", &self.approve_mcp_servers)
            .field("instructions_delivered", &self.instructions_delivered)
            .field("settings", &self.settings.len())
            .field("own_names", &(self.own_names != crate::OwnNames::default()))
            .field("config", &self.config.is_some())
            .field("archived", &self.archived)
            .field("agent_archived", &self.agent_archived)
            .field("replaced_title", &self.replaced_title.is_some())
            .field("conversation", &self.conversation)
            .field("read_only", &self.read_only)
            .field("automation", &self.automation)
            .field("unprompted", &self.unprompted)
            .field("unopened", &self.unopened)
            .field("annotations", &self.annotations.len())
            .field("parent", &self.parent)
            .field("chat", &self.chat)
            .field("chats", &self.chats.len())
            .field("origin", &self.origin.is_some())
            .field("own_directories", &self.own_directories)
            .field("chat_directories", &self.chat_directories.len())
            .field("first_closed", &self.first_closed)
            .field("context", &self.context.is_some())
            .field("replies", &self.replies.len())
            .field("waiting", &!self.waiting.is_empty())
            .finish()
    }
}

/// The adapter's answer to a start or resume.
#[derive(Debug, Clone)]
pub struct StartedSession {
    /// The adapter's own session id.
    pub provider_session_id: String,
    /// The adapter's `session/new` or `session/resume` result, verbatim
    /// (modes, models, config options).
    pub result: Value,
    /// Whether the adapter can open the session again after it stops.
    pub reopens: bool,
    /// Whether the adapter takes more folders than its working directory.
    pub takes_directories: bool,
    /// The names of the MCP servers the adapter was given.
    pub mcp_servers: Vec<String>,
    /// Whether the adapter can call the tools clients lend the session.
    pub takes_client_tools: bool,
}

/// What an agent says of the sessions it would start, asked without starting one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Looked {
    /// The `modes` and `configOptions` a new session would have, as ACP has
    /// them. `None` when the agent does not say without a session.
    pub offers: Option<Value>,
    /// The agent's name and version, as it gives them when it starts.
    pub agent: Value,
}

/// A [`Looked`] that is kept: whose it is, and from when.
#[derive(Debug, Clone, PartialEq)]
pub struct KeptLook {
    /// Whose account it is. Nobody else is shown it.
    pub owner: OwnerId,
    /// Which agent.
    pub provider: ProviderKind,
    /// The account it ran under: plans offer different models.
    pub account: AccountId,
    /// What it said.
    pub looked: Looked,
    /// When it said so.
    pub at: jiff::Timestamp,
}

/// An account that sessions can run under now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsableAccount {
    /// Whose it is.
    pub owner: OwnerId,
    /// Which agent it signs in to.
    pub provider: ProviderKind,
    /// The account.
    pub account: AccountId,
    /// Something that is another after a new sign-in, and never the login.
    pub login: String,
    /// Its login can be had now. Not while the Labby that lends it is away.
    pub reachable: bool,
}

/// Something an adapter sent the host, kept as raw ACP JSON-RPC parts.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    /// An ACP notification such as `session/update`, or an extension method.
    Notification {
        /// Host session it belongs to.
        session_id: SessionId,
        /// ACP method name.
        method: String,
        /// Params, verbatim.
        params: Value,
    },
    /// An agent-to-client request such as `session/request_permission` or an
    /// elicitation. Answer it with [`ProviderRuntime::respond`].
    Request {
        /// Host session it belongs to.
        session_id: SessionId,
        /// JSON-RPC id to answer with.
        request_id: Value,
        /// ACP method name.
        method: String,
        /// Params, verbatim.
        params: Value,
    },
    /// The adapter process for this session ended.
    Exited {
        /// Host session it belonged to.
        session_id: SessionId,
        /// Exit status or reason, for display.
        reason: String,
    },
}

/// Where the provider runtime sends [`ProviderEvent`]s. Bounded, so a slow
/// host applies backpressure instead of dropping events.
pub type ProviderEventSink = tokio::sync::mpsc::Sender<ProviderEvent>;

/// Holds back what an adapter sent after an answer until this is dropped, so
/// whoever turns the answer into an event can keep the two in order.
#[derive(Debug, Default)]
pub struct Turnstile {
    _open: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Turnstile {
    /// One that holds nothing back once the receiver sees it dropped.
    pub(crate) fn new() -> (Self, tokio::sync::oneshot::Receiver<()>) {
        let (open, opened) = tokio::sync::oneshot::channel();
        (Self { _open: Some(open) }, opened)
    }
}

/// Drives ACP adapters. Implemented by the provider runtime; the host and
/// mapper call it. Requests and notifications are raw ACP so that the mapper
/// owns every translation.
pub trait ProviderRuntime: Send + Sync {
    /// Start or resume a session, spawning or reusing the account's adapter.
    fn start(&self, request: StartSession) -> impl Future<Output = Result<StartedSession>> + Send;

    /// Send an ACP request for a session (for example `session/prompt` or
    /// `session/set_mode`) and return its result.
    fn request(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value>> + Send;

    /// [`Self::request`], for a caller that puts the answer in line with the
    /// adapter's events. What the adapter sent after it waits for the
    /// [`Turnstile`], so drop that once the answer is in line.
    fn request_in_order(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = (Result<Value>, Turnstile)> + Send {
        let answer = self.request(session_id, method, params);
        async move { (answer.await, Turnstile::default()) }
    }

    /// Send an ACP notification for a session (for example `session/cancel`).
    fn notify(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Answer an agent-to-client request from a [`ProviderEvent::Request`]:
    /// `Ok` carries the JSON-RPC result, `Err` the JSON-RPC error object.
    fn respond(
        &self,
        session_id: &SessionId,
        request_id: Value,
        outcome: std::result::Result<Value, Value>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Whether a process that this runtime did not start has the session open
    /// too. Both would then write its history.
    fn is_held_elsewhere(&self, _session_id: &SessionId) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }

    /// Where this agent keeps its sessions under `account`. `None` when that
    /// is not known, and its sessions then cannot move to another machine.
    fn history(&self, _provider: ProviderKind, _account: &AccountLaunch) -> Option<AgentHistory> {
        None
    }

    /// The provider refused the login that the session's adapter runs on. One
    /// that reads its login only once takes no more starts, so that the next one
    /// reads the login of then. Its open sessions stay in it until they close.
    fn retire_login(&self, _session_id: &SessionId) {}

    /// How long the agent is still left alone because it kept failing to
    /// start, if it is.
    fn left_alone(&self, _provider: ProviderKind, _account: &AccountId) -> Option<Duration> {
        None
    }

    /// Stop a session; the adapter exits when it has no sessions left. An
    /// error says that the session may still run in it.
    fn close(&self, session_id: &SessionId) -> impl Future<Output = Result<()>> + Send;

    /// [`ProviderRuntime::close`] a session its clients archived, and archive
    /// it with the agent on the way. `false` when the agent has not archived
    /// it, so that [`ProviderRuntime::set_archived`] is still to be called.
    fn close_archived(&self, session_id: &SessionId) -> impl Future<Output = Result<bool>> + Send {
        async move { self.close(session_id).await.map(|()| false) }
    }

    /// The session was disposed, not only closed while idle: forget anything
    /// kept for its next start.
    fn forget(&self, _session_id: &SessionId) {}

    /// Give a session the tools its clients lend it, as MCP tools, before its
    /// agent starts or while it runs.
    fn set_client_tools(
        &self,
        _session_id: &SessionId,
        _tools: Vec<Value>,
    ) -> impl Future<Output = Result<()>> + Send {
        std::future::ready(Ok(()))
    }

    /// Whether the session's agent goes by an older list of those tools, and
    /// only takes a newer one when it opens the session again.
    fn misses_client_tools(&self, _session_id: &SessionId) -> bool {
        false
    }

    /// The turn whose prompt carried the session's instructions, when they went
    /// that way and it is known.
    fn instructed_in(&self, _session_id: &SessionId) -> Option<String> {
        None
    }

    /// The agent went back to an earlier point and no longer has the turns
    /// `removed`, or any at all when `empty`. Send the session's instructions
    /// with the next prompt if one of those carried them; returns whether so.
    fn instruct_again(&self, _session_id: &SessionId, _removed: &[String], _empty: bool) -> bool {
        false
    }

    /// Whether this provider's agent is known not to copy a session.
    fn cannot_fork(&self, _provider: ProviderKind) -> bool {
        false
    }

    /// Whether it is known what this agent offers beyond the basics, so that
    /// asking for it starts no agent in vain.
    fn knows_offers(&self, _provider: ProviderKind) -> bool {
        true
    }

    /// Ask an agent, under `account`, what a new session would offer. It starts
    /// none, in an agent process of its own that ends with the answer, and runs
    /// in `folder`.
    fn look(
        &self,
        _provider: ProviderKind,
        _account: &AccountLaunch,
        _folder: &Path,
    ) -> impl Future<Output = Result<Looked>> + Send {
        std::future::ready(Ok(Looked::default()))
    }

    /// The name and version of the agent that runs a session, as
    /// [`Looked::agent`] has them.
    fn agent_of(&self, _session_id: &SessionId) -> Option<Value> {
        None
    }

    /// Archive or unarchive a closed session with its agent, by the agent's
    /// own session id. `false` when the agent keeps no archive. Starting the
    /// session again takes it out of the agent's archive.
    fn set_archived(
        &self,
        _session: StoredSession<'_>,
        _archived: bool,
    ) -> impl Future<Output = Result<bool>> + Send {
        std::future::ready(Ok(false))
    }

    /// Give a session a title with its agent, running or not. Returns the
    /// title the agent stored, or `None` when it takes none.
    fn set_title(
        &self,
        _session: StoredSession<'_>,
        _title: &str,
    ) -> impl Future<Output = Result<Option<String>>> + Send {
        std::future::ready(Ok(None))
    }

    /// Remove a session, running or not, from its agent's own history.
    /// `false` when the agent cannot, and nothing was changed.
    fn delete_session(
        &self,
        _session: StoredSession<'_>,
    ) -> impl Future<Output = Result<bool>> + Send {
        std::future::ready(Ok(false))
    }

    /// Have an agent tell the history of a session that it cannot open now, as
    /// one in its archive or open elsewhere, as events of the host's session
    /// `id`. Opens and changes nothing. `false` when the agent cannot do so.
    fn replay(
        &self,
        _session: StoredSession<'_>,
        _id: &SessionId,
        _owner: &OwnerId,
    ) -> impl Future<Output = Result<bool>> + Send {
        std::future::ready(Ok(false))
    }

    /// Take a session out of the agent's archive when the agent does not do so
    /// as it opens one. `false` when there is nothing to try.
    fn unarchive(&self, _session: StoredSession<'_>) -> impl Future<Output = Result<bool>> + Send {
        std::future::ready(Ok(false))
    }

    /// The chats an agent has on this machine under `account`, archived ones
    /// too, whoever started them. Starts and changes none of them.
    fn stored_chats(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        query: StoredChatQuery<'_>,
    ) -> impl Future<Output = Result<StoredChats>> + Send;
}

impl<T: ProviderRuntime + ?Sized> ProviderRuntime for std::sync::Arc<T> {
    fn stored_chats(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        query: StoredChatQuery<'_>,
    ) -> impl Future<Output = Result<StoredChats>> + Send {
        (**self).stored_chats(provider, account, query)
    }

    fn replay(
        &self,
        session: StoredSession<'_>,
        id: &SessionId,
        owner: &OwnerId,
    ) -> impl Future<Output = Result<bool>> + Send {
        (**self).replay(session, id, owner)
    }

    fn unarchive(&self, session: StoredSession<'_>) -> impl Future<Output = Result<bool>> + Send {
        (**self).unarchive(session)
    }

    fn start(&self, request: StartSession) -> impl Future<Output = Result<StartedSession>> + Send {
        (**self).start(request)
    }

    fn request(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value>> + Send {
        (**self).request(session_id, method, params)
    }

    fn request_in_order(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = (Result<Value>, Turnstile)> + Send {
        (**self).request_in_order(session_id, method, params)
    }

    fn notify(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<()>> + Send {
        (**self).notify(session_id, method, params)
    }

    fn respond(
        &self,
        session_id: &SessionId,
        request_id: Value,
        outcome: std::result::Result<Value, Value>,
    ) -> impl Future<Output = Result<()>> + Send {
        (**self).respond(session_id, request_id, outcome)
    }

    fn is_held_elsewhere(&self, session_id: &SessionId) -> impl Future<Output = bool> + Send {
        (**self).is_held_elsewhere(session_id)
    }

    fn history(&self, provider: ProviderKind, account: &AccountLaunch) -> Option<AgentHistory> {
        (**self).history(provider, account)
    }

    fn retire_login(&self, session_id: &SessionId) {
        (**self).retire_login(session_id);
    }

    fn close(&self, session_id: &SessionId) -> impl Future<Output = Result<()>> + Send {
        (**self).close(session_id)
    }

    fn close_archived(&self, session_id: &SessionId) -> impl Future<Output = Result<bool>> + Send {
        (**self).close_archived(session_id)
    }

    fn forget(&self, session_id: &SessionId) {
        (**self).forget(session_id);
    }

    fn set_client_tools(
        &self,
        session_id: &SessionId,
        tools: Vec<Value>,
    ) -> impl Future<Output = Result<()>> + Send {
        (**self).set_client_tools(session_id, tools)
    }

    fn misses_client_tools(&self, session_id: &SessionId) -> bool {
        (**self).misses_client_tools(session_id)
    }

    fn instructed_in(&self, session_id: &SessionId) -> Option<String> {
        (**self).instructed_in(session_id)
    }

    fn instruct_again(&self, session_id: &SessionId, removed: &[String], empty: bool) -> bool {
        (**self).instruct_again(session_id, removed, empty)
    }

    fn cannot_fork(&self, provider: ProviderKind) -> bool {
        (**self).cannot_fork(provider)
    }

    fn knows_offers(&self, provider: ProviderKind) -> bool {
        (**self).knows_offers(provider)
    }

    fn look(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        folder: &Path,
    ) -> impl Future<Output = Result<Looked>> + Send {
        (**self).look(provider, account, folder)
    }

    fn agent_of(&self, session_id: &SessionId) -> Option<Value> {
        (**self).agent_of(session_id)
    }

    fn set_archived(
        &self,
        session: StoredSession<'_>,
        archived: bool,
    ) -> impl Future<Output = Result<bool>> + Send {
        (**self).set_archived(session, archived)
    }

    fn set_title(
        &self,
        session: StoredSession<'_>,
        title: &str,
    ) -> impl Future<Output = Result<Option<String>>> + Send {
        (**self).set_title(session, title)
    }

    fn delete_session(
        &self,
        session: StoredSession<'_>,
    ) -> impl Future<Output = Result<bool>> + Send {
        (**self).delete_session(session)
    }
}

/// Persists the session index. Implemented by the store; the host calls it.
pub trait SessionStore: Send + Sync {
    /// Insert or replace a session record.
    fn put_session(&self, record: &SessionRecord) -> impl Future<Output = Result<()>> + Send;

    /// Insert or replace the records of one session's chats. A store that can
    /// stop between two must keep all or none.
    fn put_sessions(&self, records: &[SessionRecord]) -> impl Future<Output = Result<()>> + Send
    where
        Self: Sized,
    {
        async move {
            for record in records {
                self.put_session(record).await?;
            }
            Ok(())
        }
    }

    /// Read one session.
    fn get_session(
        &self,
        session_id: &SessionId,
    ) -> impl Future<Output = Result<Option<SessionRecord>>> + Send;

    /// List an owner's sessions, newest first.
    fn list_sessions(
        &self,
        owner: &OwnerId,
    ) -> impl Future<Output = Result<Vec<SessionRecord>>> + Send;

    /// Remove a session from the index.
    fn delete_session(&self, session_id: &SessionId) -> impl Future<Output = Result<()>> + Send;

    /// The host session, of any owner, that runs this provider's agent session
    /// `provider_session_id`, if the index holds one. Two providers can use
    /// the same id.
    fn find_by_provider_session(
        &self,
        provider: ProviderKind,
        provider_session_id: &str,
    ) -> impl Future<Output = Result<Option<SessionRecord>>> + Send;

    /// Whether an agent session was ever stored as
    /// [`SessionRecord::read_only`], also once its host session is gone.
    /// Whatever the provider: two of them can run the same agent.
    fn only_reads(&self, provider_session_id: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Whose the agent session was that a session here last let go of, as one
    /// that was removed or went back to an earlier point does. The agent can
    /// still have it, and it stays that person's.
    fn former_owner(
        &self,
        provider: ProviderKind,
        provider_session_id: &str,
    ) -> impl Future<Output = Result<Option<OwnerId>>> + Send;

    /// Keep what a client added to a session, so a restarted host starts the
    /// agent with it again. A store that cannot keep it sealed keeps nothing.
    fn put_extras(
        &self,
        _session_id: &SessionId,
        _extras: &SessionExtras,
    ) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// What [`SessionStore::put_extras`] kept for a session; empty when it
    /// kept nothing.
    fn get_extras(
        &self,
        _session_id: &SessionId,
    ) -> impl Future<Output = Result<SessionExtras>> + Send {
        async { Ok(SessionExtras::default()) }
    }

    /// [`SessionStore::get_extras`] of many sessions, in the order of
    /// `session_ids`. One that cannot be read does not stop the others.
    fn get_all_extras(
        &self,
        session_ids: Vec<SessionId>,
    ) -> impl Future<Output = Vec<Result<SessionExtras>>> + Send {
        async move {
            let mut all = Vec::with_capacity(session_ids.len());
            for id in &session_ids {
                all.push(self.get_extras(id).await);
            }
            all
        }
    }

    /// Add sessions that agents already have, all or none, but leave out each
    /// whose agent session the index holds or that was another owner's
    /// ([`SessionStore::former_owner`]). Returns the ids of those added.
    fn add_sessions(
        &self,
        sessions: Vec<(SessionRecord, SessionExtras)>,
    ) -> impl Future<Output = Result<HashSet<SessionId>>> + Send;

    /// Keep what an agent said of new sessions, in place of what it said before
    /// under the same account. A store that cannot seal it keeps nothing.
    fn put_look(&self, _look: &KeptLook) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Everything [`SessionStore::put_look`] kept.
    fn looks(&self) -> impl Future<Output = Result<Vec<KeptLook>>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Forget what [`SessionStore::put_look`] kept for an account.
    fn delete_look(
        &self,
        _owner: &OwnerId,
        _provider: ProviderKind,
        _account: &AccountId,
    ) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }
}

/// What becomes of a chat whose account has reached its limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitReached {
    /// The owner's name for the account.
    pub account: String,
    /// The owner's name for the pool it is in.
    pub pool: String,
    /// The account the chat goes on under, and its name. `None` when no other
    /// one of the pool can take it.
    pub next: Option<(AccountId, String)>,
    /// Without a `next`: the name of the account that can be tried again first,
    /// and when, if that is known.
    pub first_free: Option<(String, jiff::Timestamp)>,
}

/// Chooses the account a session runs under. Implemented by accounts; the
/// host calls it before [`ProviderRuntime::start`].
pub trait AccountResolver: Send + Sync {
    /// The launch environment for `requested`, or for the owner's default
    /// account for `provider` when `requested` is `None`.
    fn resolve(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> impl Future<Output = Result<AccountLaunch>> + Send;

    /// Metadata-only, explicitly owned historical account home. Implementations
    /// must not resolve logins, refresh credentials or fall back to defaults.
    fn searchable_history_home(
        &self,
        _owner: &OwnerId,
        _provider: ProviderKind,
        _account: &AccountId,
    ) -> impl Future<Output = Option<PathBuf>> + Send {
        async { None }
    }

    /// The account pick AHP `resolveSessionConfig` offers for a new session
    /// of `provider`, or `None` when there is nothing to pick from.
    fn session_config(
        &self,
        _owner: &OwnerId,
        _provider: ProviderKind,
    ) -> impl Future<Output = Result<Option<SessionConfigPropertySchema>>> + Send {
        async { Ok(None) }
    }

    /// The account a session that asks for `requested` would run under now, or
    /// `None` when there is none.
    fn runs_under(
        &self,
        _owner: &OwnerId,
        _provider: ProviderKind,
        _requested: Option<&AccountId>,
    ) -> impl Future<Output = Option<AccountId>> + Send {
        async { None }
    }

    /// [`Self::resolve`] for an agent that only says what a new session offers.
    /// [`Self::look_over`] has to follow, also when this fails.
    fn resolve_to_look(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
    ) -> impl Future<Output = Result<AccountLaunch>> + Send {
        self.resolve(owner, provider, Some(account))
    }

    /// The agent of [`Self::resolve_to_look`] has stopped: a login that was
    /// borrowed for it alone goes back.
    fn look_over(&self, _owner: &OwnerId, _account: &AccountId) {}

    /// Every owner's accounts that are signed in.
    fn usable(&self) -> impl Future<Output = Result<Vec<UsableAccount>>> + Send {
        async { Ok(Vec::new()) }
    }

    /// The `params` of an update, or of how a turn ended, from an agent that
    /// runs under `account`, whose login was picked at `began`. They can say how
    /// much of its plan is left. Called for every update, so it must not block.
    fn note_update(&self, _account: &AccountId, _began: Instant, _params: &Value) {}

    /// A turn under `account` was refused at a limit of its plan. Its agent
    /// has the login picked at `began`. `None` leaves the chat where it is.
    fn after_limit(
        &self,
        _owner: &OwnerId,
        _account: &AccountId,
        _began: Instant,
    ) -> impl Future<Output = Result<Option<LimitReached>>> + Send {
        async { Ok(None) }
    }

    /// What `owner` calls `account`, or `None` when that is not known.
    fn label_of(
        &self,
        _owner: &OwnerId,
        _account: &AccountId,
    ) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }

    /// The provider did not take the login of `account`; `why` is the agent's
    /// reason, if it gave one. Answers with what to tell `owner`; `None` keeps
    /// the agent's own words.
    fn login_refused(
        &self,
        _owner: &OwnerId,
        _account: &AccountId,
        _why: &str,
    ) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }

    /// The owner's other accounts that hold a copy of `session`, the agent's
    /// own id, that nothing there needs any more. An error when a fork needs
    /// the one with `account`, where it is now. Forks that are `going` with it
    /// do not count.
    fn copies(
        &self,
        _owner: &OwnerId,
        _provider: ProviderKind,
        _account: &AccountId,
        _session: &str,
        _going: &[String],
    ) -> impl Future<Output = Result<Vec<AccountLaunch>>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Let the agent find `session`, its own id for a stopped session, when it
    /// starts under `to` instead of `from`.
    fn copy_session(
        &self,
        _from: &AccountLaunch,
        _to: &AccountId,
        _session: &str,
    ) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }
}

impl<T: AccountResolver + ?Sized> AccountResolver for std::sync::Arc<T> {
    fn resolve(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> impl Future<Output = Result<AccountLaunch>> + Send {
        (**self).resolve(owner, provider, requested)
    }

    fn session_config(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> impl Future<Output = Result<Option<SessionConfigPropertySchema>>> + Send {
        (**self).session_config(owner, provider)
    }

    fn runs_under(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> impl Future<Output = Option<AccountId>> + Send {
        (**self).runs_under(owner, provider, requested)
    }

    fn resolve_to_look(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
    ) -> impl Future<Output = Result<AccountLaunch>> + Send {
        (**self).resolve_to_look(owner, provider, account)
    }

    fn look_over(&self, owner: &OwnerId, account: &AccountId) {
        (**self).look_over(owner, account);
    }

    fn usable(&self) -> impl Future<Output = Result<Vec<UsableAccount>>> + Send {
        (**self).usable()
    }

    fn note_update(&self, account: &AccountId, began: Instant, params: &Value) {
        (**self).note_update(account, began, params);
    }

    fn after_limit(
        &self,
        owner: &OwnerId,
        account: &AccountId,
        began: Instant,
    ) -> impl Future<Output = Result<Option<LimitReached>>> + Send {
        (**self).after_limit(owner, account, began)
    }

    fn label_of(
        &self,
        owner: &OwnerId,
        account: &AccountId,
    ) -> impl Future<Output = Option<String>> + Send {
        (**self).label_of(owner, account)
    }

    fn login_refused(
        &self,
        owner: &OwnerId,
        account: &AccountId,
        why: &str,
    ) -> impl Future<Output = Option<String>> + Send {
        (**self).login_refused(owner, account, why)
    }

    fn copies(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        session: &str,
        going: &[String],
    ) -> impl Future<Output = Result<Vec<AccountLaunch>>> + Send {
        (**self).copies(owner, provider, account, session, going)
    }

    fn copy_session(
        &self,
        from: &AccountLaunch,
        to: &AccountId,
        session: &str,
    ) -> impl Future<Output = Result<()>> + Send {
        (**self).copy_session(from, to, session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_kind_uses_ahp_names() {
        assert_eq!(serde_json::to_value(ProviderKind::Codex).unwrap(), "codex");
        let parsed: ProviderKind = serde_json::from_value("claude".into()).unwrap();
        assert_eq!(parsed, ProviderKind::Claude);
        assert_eq!(parsed.as_str(), "claude");
    }

    #[test]
    fn ids_serialize_as_plain_strings() {
        let id = SessionId::new("abc");
        assert_eq!(serde_json::to_value(&id).unwrap(), "abc");
        assert_ne!(SessionId::generate(), SessionId::generate());
    }

    #[test]
    fn an_archived_flag_alone_is_worth_keeping() {
        let archived = SessionExtras {
            archived: true,
            ..SessionExtras::default()
        };
        assert!(!archived.is_empty());
        assert!(SessionExtras::default().is_empty());
    }

    #[test]
    fn secret_debug_is_redacted() {
        let secret = SecretValue::new("sk-test-not-real");
        assert!(!format!("{secret:?}").contains("sk-test"));
        assert_eq!(secret.expose(), "sk-test-not-real");
    }
}
