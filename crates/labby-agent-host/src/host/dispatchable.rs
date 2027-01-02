//! Channel kinds, the client-dispatchable action table and server-side
//! validation of client actions.
//!
//! The `ahp` crate's reducers apply actions but do not say which actions a
//! client may send. This table is `IS_CLIENT_DISPATCHABLE` from AHP 1.1's
//! `types/action-origin.generated.ts`, as go-ahp (MIT,
//! github.com/gosuda/go-ahp) copies it in `internal/reducer/actions.go`; the
//! rules follow go-ahp's `internal/reducer/validate.go` and the "Server
//! Validation of Client Actions" tables of the AHP channel specifications.

use std::collections::HashMap;

use ahp_types::actions::StateAction;
use ahp_types::state::{
    ChatInputRequest, ChatInteractivity, ChatState, ConfirmationOptionKind, Customization, Message,
    ModelSelection, PendingMessage, PendingMessageKind, ResponsePart, RootState,
    SessionActiveClient, SessionLifecycle, SessionState, ToolCallContributor, ToolCallState,
    TurnState,
};

use super::state::plugins;
use crate::map::models;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

const SESSION_PREFIX: &str = "ahp-session:/";
const CHAT_PREFIX: &str = "ahp-chat:/";
const AUTOMATION_PREFIX: &str = "ahp-automation:/";
const AUTOMATION_RUN_PREFIX: &str = "ahp-automation-run:/";

/// The channel of an owner's automations.
pub(super) const AUTOMATIONS_URI: &str = "ahp-automations://";
const ANNOTATIONS_PREFIX: &str = "ahp-annotations:/";
const WATCH_PREFIX: &str = "ahp-resource-watch:/";
const TERMINAL_PREFIX: &str = "ahp-terminal:/";
const CHANGESET_PREFIX: &str = "ahp-changeset:/";

/// Client-dispatchable action types on the channels this host serves.
const CLIENT_DISPATCHABLE: &[&str] = &[
    "root/configChanged",
    "session/titleChanged",
    "session/activeClientSet",
    "session/activeClientRemoved",
    "session/workingDirectorySet",
    "session/workingDirectoryRemoved",
    "session/workingDirectoryReplaced",
    "session/customizationToggled",
    "session/mcpServerStartRequested",
    "session/mcpServerStopRequested",
    "session/mcpServerBackgroundRequested",
    "session/isReadChanged",
    "session/isArchivedChanged",
    "session/configChanged",
    "chat/turnStarted",
    "chat/toolCallConfirmed",
    "chat/toolCallComplete",
    "chat/toolCallResultConfirmed",
    "chat/toolCallContentChanged",
    "chat/turnCancelled",
    "chat/turnResume",
    "chat/workingDirectorySet",
    "chat/workingDirectoryRemoved",
    "chat/pendingMessageSet",
    "chat/pendingMessageRemoved",
    "chat/queuedMessagesReordered",
    "chat/draftChanged",
    "chat/isReadChanged",
    "chat/isArchivedChanged",
    "chat/configChanged",
    "chat/inputAnswerChanged",
    "chat/inputCompleted",
    "chat/truncated",
    "automation/createRequested",
    "automation/updateRequested",
    "automation/removed",
    "automationRun/cancelRequested",
    "annotations/set",
    "annotations/updated",
    "annotations/removed",
    "annotations/entrySet",
    "annotations/entryRemoved",
    "terminal/input",
    "terminal/resized",
    "terminal/claimed",
    "terminal/titleChanged",
    "terminal/cleared",
    "changeset/filesReviewChanged",
];

/// The kind of channel a URI names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Root,
    Session,
    Chat,
    Automations,
    AutomationRun,
    /// The comments on files in a session.
    Annotations,
    /// OpenTelemetry data about the owner's sessions.
    Telemetry,
    /// A file watch, which only the host sends actions on.
    Watch,
    Terminal,
    Changeset,
    /// An artifact that a chat's agent shows, which only the host changes.
    Canvas,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Session => "session",
            Self::Chat => "chat",
            Self::Automations => "automation",
            Self::AutomationRun => "automation run",
            Self::Annotations => "annotations",
            Self::Telemetry => "telemetry",
            Self::Watch => "resource watch",
            Self::Terminal => "terminal",
            Self::Changeset => "changeset",
            Self::Canvas => "canvas",
        }
    }
}

/// Classify a channel URI; `None` for schemes this host does not serve.
pub(super) fn kind_of(uri: &str) -> Option<Kind> {
    if uri == ahp_types::common::ROOT_RESOURCE_URI {
        Some(Kind::Root)
    } else if uri.strip_prefix(SESSION_PREFIX).is_some_and(valid_id) {
        Some(Kind::Session)
    } else if uri.strip_prefix(CHAT_PREFIX).is_some_and(valid_id) {
        Some(Kind::Chat)
    } else if uri == AUTOMATIONS_URI {
        Some(Kind::Automations)
    } else if uri
        .strip_prefix(AUTOMATION_RUN_PREFIX)
        .is_some_and(valid_id)
    {
        Some(Kind::AutomationRun)
    } else if uri.strip_prefix(ANNOTATIONS_PREFIX).is_some_and(valid_id) {
        Some(Kind::Annotations)
    } else if super::state::is_telemetry(uri) {
        Some(Kind::Telemetry)
    } else if uri.strip_prefix(WATCH_PREFIX).is_some_and(valid_id) {
        Some(Kind::Watch)
    } else if uri.strip_prefix(TERMINAL_PREFIX).is_some_and(valid_id) {
        Some(Kind::Terminal)
    } else if uri.strip_prefix(CHANGESET_PREFIX).is_some_and(valid_id) {
        Some(Kind::Changeset)
    } else if uri.strip_prefix("ahp-canvas:/").is_some_and(valid_id) {
        Some(Kind::Canvas)
    } else {
        None
    }
}

/// The identifier part of an automation's URI, which is not a channel.
pub(super) fn automation_id_of(uri: &str) -> Option<&str> {
    uri.strip_prefix(AUTOMATION_PREFIX)
        .filter(|id| valid_id(id))
}

/// A fresh automation run URI.
pub(super) fn new_run_uri() -> String {
    format!("{AUTOMATION_RUN_PREFIX}{}", uuid::Uuid::new_v4())
}

/// The annotations channel of a session.
pub(crate) fn annotations_uri(session: &str) -> String {
    let id = session_id_of(session).unwrap_or_default();
    format!("{ANNOTATIONS_PREFIX}{id}")
}

/// The session URI whose annotations channel this is.
pub(super) fn session_of_annotations(uri: &str) -> Option<String> {
    uri.strip_prefix(ANNOTATIONS_PREFIX).map(session_uri)
}

/// The id in a chat URI.
pub(super) fn chat_id_of(uri: &str) -> Option<&str> {
    uri.strip_prefix(CHAT_PREFIX)
}

/// The identifier part of a session URI.
pub(super) fn session_id_of(uri: &str) -> Option<&str> {
    uri.strip_prefix(SESSION_PREFIX).filter(|id| valid_id(id))
}

/// The session URI for a session id.
pub(super) fn session_uri(id: &str) -> String {
    format!("{SESSION_PREFIX}{id}")
}

/// A fresh chat URI.
pub(crate) fn new_chat_uri() -> String {
    format!("{CHAT_PREFIX}{}", uuid::Uuid::new_v4())
}

/// A fresh file watch URI.
#[cfg(unix)]
pub(super) fn new_watch_uri() -> String {
    format!("{WATCH_PREFIX}{}", uuid::Uuid::new_v4())
}

/// A fresh changeset URI.
pub(super) fn new_changeset_uri() -> String {
    changeset_uri(&uuid::Uuid::new_v4().to_string())
}

/// The changeset URI with this id.
pub(super) fn changeset_uri(id: &str) -> String {
    format!("{CHANGESET_PREFIX}{id}")
}

/// A local path as a `file://` URI, percent-encoding what a URI path cannot
/// carry as is.
pub(crate) fn file_uri(path: &std::path::Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// The start of an address that [`text_uri`] makes.
const TEXT_PREFIX: &str = "data:text/plain;charset=utf-8;base64,";

/// An address that holds `text` itself, for a content reference to text that no
/// file has.
pub(crate) fn text_uri(text: &str) -> String {
    format!("{TEXT_PREFIX}{}", STANDARD.encode(text))
}

/// The text's bytes in an address that [`text_uri`] made.
pub(super) fn text_in(uri: &str) -> Option<Vec<u8>> {
    STANDARD.decode(uri.strip_prefix(TEXT_PREFIX)?).ok()
}

/// The local path a working-directory URI names: a `file:` URI with an
/// empty or `localhost` authority, percent-decoded, or a plain absolute path.
pub(super) fn uri_path(uri: &str) -> Option<std::path::PathBuf> {
    let path = match uri.strip_prefix("file://") {
        Some(rest) => rest.strip_prefix("localhost").unwrap_or(rest),
        None if uri.starts_with('/') => uri,
        None => return None,
    };
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded)
        .ok()
        .map(std::path::PathBuf::from)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.chars().all(|c| c > ' ' && c != '\u{7f}')
}

/// The wire `type` of an action.
pub(super) fn type_of(action: &StateAction) -> String {
    serde_json::to_value(action)
        .ok()
        .and_then(|value| {
            value
                .get("type")
                .and_then(|t| t.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

/// The channel kind whose reducer handles an action type.
pub(super) fn scope_of(action_type: &str) -> Option<Kind> {
    if action_type.starts_with("root/") {
        Some(Kind::Root)
    } else if action_type.starts_with("session/") {
        Some(Kind::Session)
    } else if action_type.starts_with("chat/") {
        Some(Kind::Chat)
    } else if action_type.starts_with("automation/") {
        Some(Kind::Automations)
    } else if action_type.starts_with("automationRun/") {
        Some(Kind::AutomationRun)
    } else if action_type.starts_with("annotations/") {
        Some(Kind::Annotations)
    } else if action_type.starts_with("terminal/") {
        Some(Kind::Terminal)
    } else if action_type.starts_with("changeset/") {
        Some(Kind::Changeset)
    } else if action_type.starts_with("canvas/") {
        Some(Kind::Canvas)
    } else {
        None
    }
}

/// State a client action is checked against.
pub(super) struct Env<'a> {
    pub(super) client_id: &'a str,
    /// The client may allow a kind of call for good.
    pub(super) keeps_rules: bool,
    /// What runs the channel. For a chat beside its session's first this is not
    /// the `session` clients see.
    pub(super) agent: Option<&'a SessionState>,
    pub(super) root: &'a RootState,
    /// The target session, or for a chat action its session.
    pub(super) session: Option<&'a SessionState>,
    pub(super) chat: Option<&'a ChatState>,
    /// For a subagent's chat, whether the agent lets a client stop its turn.
    pub(super) cancellable: bool,
    /// The session's agent is still going back to an earlier point.
    pub(super) rewinding: bool,
    /// Why the session's agent cannot be stopped and started again now.
    pub(super) reopen_refusal: Option<&'static str>,
    /// The session's agent takes no tools of a client, as its last start showed.
    pub(super) no_client_tools: bool,
    /// What the session's agent calls the values it was asked for.
    pub(super) own_names: Option<&'a crate::OwnNames>,
    /// The chat lacks history that its agent has.
    pub(super) partial: bool,
    pub(super) cuts: Option<&'a Cuts>,
}

/// The agent's cursor for each cut of the session's own chat it can follow, by
/// the last turn that stays.
pub(crate) type Cuts = HashMap<Option<String>, Value>;

/// Whether the agent takes a listed cursor for `method`.
pub(crate) fn takes(cursor: &Value, method: &str) -> bool {
    cursor["capabilities"][method].is_object()
}

/// Why a client cannot send this action to this kind of channel at all.
pub(super) fn misplaced(kind: Kind, action: &StateAction) -> Option<String> {
    if let StateAction::Unknown(raw) = action {
        let known = raw["type"]
            .as_str()
            .filter(|known| CLIENT_DISPATCHABLE.contains(known));
        return Some(known.map_or_else(
            || "unknown action type".to_owned(),
            |known| format!("a field of {known} is missing or of the wrong type"),
        ));
    }
    let action_type = type_of(action);
    if !CLIENT_DISPATCHABLE.contains(&action_type.as_str()) {
        return Some(format!("{action_type} is not client-dispatchable"));
    }
    if scope_of(&action_type) != Some(kind) {
        return Some(format!(
            "{action_type} does not apply to {} channels",
            kind.as_str()
        ));
    }
    None
}

/// `None` when the host should accept the action, otherwise the reason it
/// rejects it.
pub(super) fn validate(kind: Kind, env: &Env<'_>, action: &StateAction) -> Option<String> {
    // An answer that lacks its value is no known action, but is told why.
    if let (Kind::Chat, StateAction::Unknown(raw), Some(chat)) = (kind, action, env.chat)
        && let Some(reason) = input_refusal(chat, raw)
    {
        return Some(reason);
    }
    if let Some(reason) = misplaced(kind, action) {
        return Some(reason);
    }
    match kind {
        Kind::Root => validate_root(env, action),
        Kind::Session => env
            .session
            .and_then(|session| validate_session(env, session, action)),
        Kind::Chat => env.chat.and_then(|chat| validate_chat(env, chat, action)),
        // `server/automations.rs` checks these.
        Kind::Automations | Kind::AutomationRun => None,
        // `Core` has them.
        Kind::Annotations => None,
        // No action applies to it.
        Kind::Telemetry => None,
        // No client action has this scope.
        Kind::Watch => None,
        // The host checks the rest against its clients and the shell.
        Kind::Terminal => None,
        // Marking files as reviewed needs nothing, and unknown ones are ignored.
        Kind::Changeset => None,
        // No client action has this scope.
        Kind::Canvas => None,
    }
}

fn validate_root(env: &Env<'_>, action: &StateAction) -> Option<String> {
    let StateAction::RootConfigChanged(change) = action else {
        return None;
    };
    let Some(config) = env.root.config.as_ref() else {
        return Some("the host has no root configuration".to_owned());
    };
    let schema = serde_json::to_value(&config.schema).unwrap_or_default();
    if change.replace == Some(true)
        && let Some(dropped) = (config.values.keys()).find(|key| !change.config.contains_key(*key))
    {
        return Some(format!(
            "replace leaves out root config property {dropped:?}, which cannot be unset"
        ));
    }
    for (key, value) in &change.config {
        let Some(property) = schema["properties"].get(key) else {
            return Some(format!("unknown root config property {key:?}"));
        };
        if property.get("readOnly").and_then(|v| v.as_bool()) == Some(true) {
            return Some(format!("root config property {key:?} is read-only"));
        }
        if property["type"] == "boolean" && !value.is_boolean() {
            return Some(format!("root config property {key:?} is true or false"));
        }
    }
    None
}

fn validate_session(env: &Env<'_>, session: &SessionState, action: &StateAction) -> Option<String> {
    match action {
        StateAction::SessionActiveClientSet(set)
            if set.active_client.client_id != env.client_id =>
        {
            Some("a client can only set its own active-client entry".to_owned())
        }
        StateAction::SessionActiveClientRemoved(removed) if removed.client_id != env.client_id => {
            Some("a client can only remove its own active-client entry".to_owned())
        }
        StateAction::SessionActiveClientSet(set) => {
            client_offer_refusal(Some(session), &set.active_client, env.no_client_tools)
        }
        StateAction::SessionWorkingDirectorySet(set) => {
            folder_refusal(env, session, &set.directory)
        }
        StateAction::SessionWorkingDirectoryReplaced(replace) => {
            match folder_index(session, &replace.directory) {
                None => Some(NO_SUCH_FOLDER.to_owned()),
                Some(0) => Some(PRIMARY_STAYS.to_owned()),
                Some(_) => folder_refusal(env, session, &replace.replacement),
            }
        }
        StateAction::SessionWorkingDirectoryRemoved(removed) => {
            match folder_index(session, &removed.directory) {
                None => Some(NO_SUCH_FOLDER.to_owned()),
                Some(0) => Some(PRIMARY_STAYS.to_owned()),
                Some(_) => env.reopen_refusal.map(str::to_owned),
            }
        }
        StateAction::SessionMcpServerStartRequested(start) => {
            server_refusal(env, session, &start.id)
        }
        StateAction::SessionMcpServerStopRequested(stop) => server_refusal(env, session, &stop.id),
        // The host answers it with the server's state.
        StateAction::SessionMcpServerBackgroundRequested(ask) => {
            (!lists_server(session, &ask.id)).then(|| no_such_server(&ask.id))
        }
        StateAction::SessionCustomizationToggled(toggle)
            if plugins::find(session, &toggle.id).is_some() =>
        {
            None
        }
        StateAction::SessionCustomizationToggled(toggle) => {
            Some(if lists_server(session, &toggle.id) {
                "an MCP server is turned on and off with session/mcpServerStartRequested and session/mcpServerStopRequested".to_owned()
            } else {
                format!("the session has no customization {:?}", toggle.id)
            })
        }
        StateAction::SessionConfigChanged(change) => {
            // Until its agent has run, it only shows what another one offered.
            if session.lifecycle != SessionLifecycle::Ready {
                return Some("session is not ready".to_owned());
            }
            let Some(config) = session.config.as_ref() else {
                return Some("the session has no configuration".to_owned());
            };
            // `replace` drops every value the action leaves out, but the agent
            // still has them.
            if change.replace == Some(true)
                && let Some(dropped) = config
                    .values
                    .keys()
                    .find(|key| !change.config.contains_key(*key))
            {
                return Some(format!(
                    "replace leaves out session config property {dropped:?}, which cannot be unset"
                ));
            }
            change
                .config
                .iter()
                .find_map(|(key, value)| crate::map::config::refusal(config, key, value))
        }
        _ => None,
    }
}

/// ACP has an agent keep the folder its session started in.
const PRIMARY_STAYS: &str =
    "the agent keeps the folder its session started in; start or fork a session to work in another";

const NO_SUCH_FOLDER: &str =
    "the session lists no such working directory; name one from its workingDirectories";

fn folder_index(session: &SessionState, directory: &str) -> Option<usize> {
    let mut folders = session.working_directories.iter().flatten();
    folders.position(|folder| folder == directory)
}

/// Whether the agent takes more folders than the one it runs in.
fn takes_folders(env: &Env<'_>, agent: &SessionState) -> bool {
    let agents = env.root.agents.iter();
    agents
        .filter(|one| one.provider == agent.provider)
        .filter_map(|one| one.capabilities.as_ref())
        .any(|can| can.multiple_working_directories.is_some())
}

/// Why the session's agent cannot get this folder too.
fn folder_refusal(env: &Env<'_>, session: &SessionState, directory: &str) -> Option<String> {
    let path = uri_path(directory);
    let mut listed = session.working_directories.iter().flatten();
    if let Some(same) =
        listed.find(|one| *one == directory || (path.is_some() && uri_path(one) == path))
    {
        // It has the folder already. Under another spelling it would be listed twice.
        return (same != directory).then(|| format!("the session lists this folder as {same}"));
    }
    if !takes_folders(env, session) {
        return Some("the agent works in one folder only, as far as this host knows; start a session in the other folder instead".to_owned());
    }
    if session
        .working_directories
        .iter()
        .flatten()
        .next()
        .is_none()
    {
        return Some("the session runs in a private folder and takes no other".to_owned());
    }
    if path.is_none() {
        return Some("a working directory must be a local file: URI".to_owned());
    }
    env.reopen_refusal.map(str::to_owned)
}

/// The folder that the agent a chat runs on stays in.
fn agent_folder<'a>(env: &Env<'a>) -> Option<&'a String> {
    env.agent?.working_directories.iter().flatten().next()
}

/// Why a chat cannot work in this folder of its session.
fn chat_folder_refusal(env: &Env<'_>, chat: &ChatState, directory: &str) -> Option<String> {
    let session = env.session?;
    if folder_index(session, directory).is_none() {
        return Some(NO_SUCH_FOLDER.to_owned());
    }
    if !takes_folders(env, env.agent.unwrap_or(session)) {
        return Some(
            "the chat's agent works in one folder only, as far as this host knows".to_owned(),
        );
    }
    let first = agent_folder(env)?;
    // The first folder a chat chooses is its only one.
    if chat.working_directories.is_none() && first != directory {
        return Some(format!(
            "the chat's agent runs in {first} and stays there; choose that folder first, then add this one"
        ));
    }
    env.reopen_refusal.map(str::to_owned)
}

const SERVER_PREFIX: &str = "mcp:";

/// The customization id of an MCP server, by its name.
pub(super) fn server_id(name: &str) -> String {
    format!("{SERVER_PREFIX}{name}")
}

/// The name of the MCP server with this customization id.
pub(super) fn server_name(id: &str) -> Option<&str> {
    id.strip_prefix(SERVER_PREFIX)
}

pub(super) fn lists_server(session: &SessionState, id: &str) -> bool {
    let mut listed = session.customizations.iter().flatten();
    listed.any(|one| matches!(one, Customization::McpServer(server) if server.id == id))
}

fn server_refusal(env: &Env<'_>, session: &SessionState, id: &str) -> Option<String> {
    if !lists_server(session, id) {
        return Some(no_such_server(id));
    }
    env.reopen_refusal.map(str::to_owned)
}

fn no_such_server(id: &str) -> String {
    format!("the session lists no MCP server {id:?}")
}

/// Why an agent cannot call the tools of a client.
pub(super) const NO_CLIENT_TOOLS: &str = "the session's agent cannot call a client's tools: it takes no MCP server over ACP (mcpCapabilities.acp); update its adapter, or offer the tools as an MCP server in createSession's _meta.acp.mcpServers";

/// Why a session that others' events start gets nothing from a client.
pub(super) fn reader_refusal(client: &SessionActiveClient) -> Option<&'static str> {
    let brings =
        !client.tools.is_empty() || client.customizations.iter().flatten().next().is_some();
    brings.then_some("a webhook's session only reads, so it takes no tools or plugins of a client: leave them out, or set readOnly to false in the webhook's trigger for new ones that do")
}

/// Why a client cannot bring what it offers to a session.
pub(super) fn client_offer_refusal(
    session: Option<&SessionState>,
    client: &SessionActiveClient,
    no_client_tools: bool,
) -> Option<String> {
    if no_client_tools && !client.tools.is_empty() {
        return Some(NO_CLIENT_TOOLS.to_owned());
    }
    plugins::refusal(session, client)
}

/// What the session's agent said when it started, if one has run since the host
/// started.
fn agent_result(session: Option<&SessionState>) -> Option<&Value> {
    session?.meta.as_ref()?.get("acpSession")
}

/// Why a message cannot go out as it says: it names a custom agent, or a model
/// that the agent cannot be set to.
pub(super) fn message_refusal(session: Option<&SessionState>, message: &Message) -> Option<String> {
    if message.agent.is_some() {
        return Some("this host cannot pick a custom agent for a message".to_owned());
    }
    if models::is_recorded(message) {
        return None;
    }
    let model = message.model.as_ref()?;
    // Which setting is the model shows once an agent runs. This is asked again
    // then.
    let result = agent_result(session)?;
    models::refusal(result, session?.config.as_ref(), model)
}

/// Why a steering message cannot go into the running `turn`, which has begun
/// with its model.
fn steer_refusal(env: &Env<'_>, turn: &Message, message: &Message) -> Option<String> {
    let model = message.model.as_ref()?;
    let (result, config) = (agent_result(env.agent)?, env.agent?.config.as_ref()?);
    let names = env.own_names?;
    // That one can still be on its way to the agent. If another one passes here
    // meanwhile, the mapper keeps it from the turn.
    let same = turn.model.as_ref().is_some_and(|own| {
        let settings = |of: &ModelSelection| of.config.clone().unwrap_or_default();
        own.id == model.id && settings(own) == settings(model)
    });
    (!same && !models::has(result, config, names, model))
        .then(|| crate::map::STEERS_MODEL.to_owned())
}

/// Whether a turn can start at this time: an RFC 3339 timestamp that any turn's
/// duration can be added to. A turn ends at its start plus its duration, so one
/// with any other start could never end.
fn is_start_time(started_at: &str) -> bool {
    const CENTURY: jiff::SignedDuration = jiff::SignedDuration::from_hours(100 * 365 * 24);
    started_at
        .parse::<jiff::Timestamp>()
        .is_ok_and(|start| start.checked_add(CENTURY).is_ok())
}

/// Whether an action's `_meta` claims what the host alone writes.
fn says_a_rule_did(meta: Option<&ahp_types::common::JsonObject>) -> bool {
    meta.and_then(|meta| meta.get("labby"))
        .is_some_and(|labby| labby.get("approvedBy").is_some())
}

/// The chat's last turn, when it ended with an error it can be resumed from.
pub(super) fn resumable_turn(chat: &ChatState) -> Option<&str> {
    chat.turns
        .last()
        .filter(|turn| {
            turn.state == TurnState::Error
                && matches!(
                    turn.response_parts.last(),
                    Some(ResponsePart::Error(part)) if part.resumable == Some(true)
                )
        })
        .map(|turn| turn.id.as_str())
}

fn validate_chat(env: &Env<'_>, chat: &ChatState, action: &StateAction) -> Option<String> {
    let active = chat.active_turn.as_ref();
    if chat.interactivity == Some(ChatInteractivity::ReadOnly) {
        match action {
            // Answers to what the subagent asked.
            StateAction::ChatToolCallConfirmed(_)
            | StateAction::ChatToolCallResultConfirmed(_)
            | StateAction::ChatInputAnswerChanged(_)
            | StateAction::ChatInputCompleted(_)
            // Having seen it says nothing to the subagent.
            | StateAction::ChatIsReadChanged(_) => {}
            StateAction::ChatTurnCancelled(_) if env.cancellable => {}
            StateAction::ChatTurnCancelled(_) => {
                return Some(
                    "this subagent cannot be stopped by itself; stop the chat it works for"
                        .to_owned(),
                );
            }
            _ => return Some("this chat is a subagent's and takes no input".to_owned()),
        }
    }
    match action {
        StateAction::ChatTurnStarted(start) => {
            if let Some(session) = env.session
                && session.lifecycle != SessionLifecycle::Ready
            {
                return Some("session is not ready".to_owned());
            }
            if active.is_some() {
                return Some("a turn is already in progress".to_owned());
            }
            if !is_start_time(&start.started_at) {
                return Some(format!(
                    "startedAt {:?} is not a usable time",
                    start.started_at
                ));
            }
            if start.turn_id.is_empty() {
                return Some("turnId is required".to_owned());
            }
            if chat.turns.iter().any(|turn| turn.id == start.turn_id) {
                return Some(format!("turn {} already exists", start.turn_id));
            }
            if let Some(id) = start.queued_message_id.as_deref()
                && pending(chat, id, None).is_none()
            {
                return Some(format!("no pending message {id}"));
            }
            message_refusal(env.agent, &start.message)
        }
        StateAction::ChatTurnCancelled(cancel) => (active.map(|turn| turn.id.as_str())
            != Some(cancel.turn_id.as_str()))
        .then(|| "no active turn to cancel".to_owned()),
        StateAction::ChatTurnResume(resume) => {
            if active.is_some() {
                return Some("a turn is already in progress".to_owned());
            }
            let resumable = resumable_turn(chat) == Some(resume.turn_id.as_str());
            if !resumable {
                return Some(format!(
                    "turn {} is not a resumable errored turn",
                    resume.turn_id
                ));
            }
            let again = chat.turns.iter().find(|turn| turn.id == resume.turn_id);
            again.and_then(|turn| message_refusal(env.agent, &turn.message))
        }
        StateAction::ChatToolCallConfirmed(confirm) => {
            match tool_call(chat, &confirm.turn_id, &confirm.tool_call_id) {
                Some(ToolCallState::PendingConfirmation(_)) if confirm.edited_tool_input.is_some() => {
                    // Approving would run what the person had changed.
                    Some("the agent takes no edited tool input; deny the call and say what to change in a message".to_owned())
                }
                Some(ToolCallState::PendingConfirmation(_)) if confirm.user_suggestion.is_some() => {
                    Some("the agent takes no suggestion with an answer; send it as a message".to_owned())
                }
                // Only a rule says so, and only the host knows that one did.
                Some(ToolCallState::PendingConfirmation(_)) if says_a_rule_did(confirm.meta.as_ref()) => {
                    Some("only the host says that an approval rule allowed a call".to_owned())
                }
                Some(ToolCallState::PendingConfirmation(call)) => {
                    let wanted = if confirm.approved {
                        ConfirmationOptionKind::Approve
                    } else {
                        ConfirmationOptionKind::Deny
                    };
                    let Some(picked) = &confirm.selected_option_id else {
                        return (confirm.approved && crate::map::needs_option(call)).then(|| {
                            "an approval of this call has to name the option it picks in selectedOptionId".to_owned()
                        });
                    };
                    if confirm.approved && !env.keeps_rules && crate::map::makes_rule(call, picked) {
                        return Some("only a person who signed in to the Labby that this chat runs on can allow something for good; allow it for this time, or open that Labby".to_owned());
                    }
                    let mut offered = call.options.iter().flatten();
                    (!offered.any(|option| option.id == *picked && option.kind == wanted))
                        .then(|| format!("the agent offers no such answer {picked:?}"))
                }
                Some(_) => Some("tool call not pending confirmation".to_owned()),
                None => Some("tool call not found in the active turn".to_owned()),
            }
        }
        StateAction::ChatToolCallResultConfirmed(confirm) => {
            match tool_call(chat, &confirm.turn_id, &confirm.tool_call_id) {
                Some(ToolCallState::PendingResultConfirmation(_)) => None,
                Some(_) => Some("tool call result not pending confirmation".to_owned()),
                None => Some("tool call not found in the active turn".to_owned()),
            }
        }
        StateAction::ChatToolCallComplete(complete) => client_tool(
            chat,
            env.client_id,
            &complete.turn_id,
            &complete.tool_call_id,
        ),
        StateAction::ChatToolCallContentChanged(change) => {
            client_tool(chat, env.client_id, &change.turn_id, &change.tool_call_id)
        }
        StateAction::ChatWorkingDirectorySet(set) => chat_folder_refusal(env, chat, &set.directory),
        StateAction::ChatWorkingDirectoryRemoved(removed) => {
            let own = chat.working_directories.as_deref().unwrap_or_default();
            if !own.contains(&removed.directory) {
                return None;
            }
            if agent_folder(env) == Some(&removed.directory) {
                return Some("the chat's agent runs in this folder and stays there".to_owned());
            }
            env.reopen_refusal.map(str::to_owned)
        }
        StateAction::ChatPendingMessageSet(set) if set.id.is_empty() => {
            Some("pending message id is required".to_owned())
        }
        StateAction::ChatPendingMessageSet(set) => {
            let turn = active.filter(|_| set.kind == PendingMessageKind::Steering);
            message_refusal(env.agent, &set.message)
                .or_else(|| steer_refusal(env, &turn?.message, &set.message))
        }
        StateAction::ChatPendingMessageRemoved(removed) => {
            pending(chat, &removed.id, Some(&removed.kind))
                .is_none()
                .then(|| format!("no pending message {}", removed.id))
        }
        StateAction::ChatConfigChanged(change) => {
            let Some(config) = env.agent.and_then(|agent| agent.config.as_ref()) else {
                return Some("the chat has no configuration".to_owned());
            };
            if env
                .agent
                .is_some_and(|agent| agent.lifecycle != SessionLifecycle::Ready)
            {
                return Some("session is not ready".to_owned());
            }
            if change.replace == Some(true)
                && let Some(dropped) = chat
                    .config
                    .iter()
                    .flat_map(|own| own.values.keys())
                    .find(|key| !change.config.contains_key(*key))
            {
                return Some(format!(
                    "replace leaves out chat config property {dropped:?}, which cannot be unset"
                ));
            }
            change.config.iter().find_map(|(key, value)| {
                match config.schema.properties.get(key) {
                    None => Some(format!("unknown chat config property {key:?}")),
                    Some(property) if property.chat_mutable != Some(true) => {
                        Some(format!("config property {key:?} is not chatMutable"))
                    }
                    Some(_) => crate::map::config::refusal(config, key, value),
                }
            })
        }
        StateAction::ChatInputAnswerChanged(_) | StateAction::ChatInputCompleted(_) => {
            input_refusal(chat, &serde_json::to_value(action).unwrap_or_default())
        }
        // Without the agent going back too, it would go on answering with
        // history the chat no longer shows.
        StateAction::ChatTruncated(_) if active.is_some() => {
            Some("a turn is in progress; stop it first".to_owned())
        }
        StateAction::ChatTruncated(_) if env.rewinding => {
            Some("the agent is still going back to an earlier point, or deletes the session".to_owned())
        }
        // The agent would lose what nobody has seen.
        StateAction::ChatTruncated(cut)
            if env.partial
                && cut.turn_id.is_none()
                && env.cuts.is_none_or(|cuts| !cuts.contains_key(&None)) =>
        {
            Some("the chat does not show its whole history, so it cannot be cut as a whole".to_owned())
        }
        StateAction::ChatTruncated(cut) => env
            .agent
            .filter(|session| session.default_chat.as_deref() == Some(chat.resource.as_str()))
            .is_none_or(|_| {
                let listed = env.cuts.is_some_and(|cuts| cuts.contains_key(&cut.turn_id));
                // A cut of all of it needs no cursor: the session goes on in a
                // new one of its agent. A chat that shows nothing may only not
                // have its history yet.
                let whole = cut.turn_id.is_none() && !chat.turns.is_empty();
                !listed && !whole
            })
            .then(|| {
                "the agent cannot go back to this point; `_meta.acpCursors` lists where it can, with a `truncate` each".to_owned()
            }),
        _ => None,
    }
}

fn tool_call<'a>(
    chat: &'a ChatState,
    turn_id: &str,
    tool_call_id: &str,
) -> Option<&'a ToolCallState> {
    let turn = chat
        .active_turn
        .as_ref()
        .filter(|turn| turn.id == turn_id)?;
    turn.response_parts.iter().find_map(|part| match part {
        ResponsePart::ToolCall(part) if tool_call_id_of(&part.tool_call) == Some(tool_call_id) => {
            Some(&part.tool_call)
        }
        _ => None,
    })
}

/// The id of any tool call state.
pub(crate) fn tool_call_id_of(state: &ToolCallState) -> Option<&str> {
    Some(match state {
        ToolCallState::Streaming(s) => &s.tool_call_id,
        ToolCallState::PendingConfirmation(s) => &s.tool_call_id,
        ToolCallState::Running(s) => &s.tool_call_id,
        ToolCallState::AuthRequired(s) => &s.tool_call_id,
        ToolCallState::PendingResultConfirmation(s) => &s.tool_call_id,
        ToolCallState::Completed(s) => &s.tool_call_id,
        ToolCallState::Cancelled(s) => &s.tool_call_id,
        ToolCallState::Unknown(_) => return None,
    })
}

/// The client that runs a client-contributed tool.
pub(super) fn client_owner(contributor: Option<&ToolCallContributor>) -> Option<&str> {
    match contributor {
        Some(ToolCallContributor::Client(client)) => Some(&client.client_id),
        _ => None,
    }
}

fn client_tool(
    chat: &ChatState,
    client_id: &str,
    turn_id: &str,
    tool_call_id: &str,
) -> Option<String> {
    match tool_call(chat, turn_id, tool_call_id) {
        None => Some("tool call not found in the active turn".to_owned()),
        Some(ToolCallState::Running(running)) => (client_owner(running.contributor.as_ref())
            != Some(client_id))
        .then(|| "tool call is not provided by this client".to_owned()),
        Some(_) => Some("tool call is not running".to_owned()),
    }
}

fn open_input<'a>(chat: &'a ChatState, request_id: &str) -> Option<&'a ChatInputRequest> {
    let parts = &chat.active_turn.as_ref()?.response_parts;
    parts.iter().find_map(|part| match part {
        ResponsePart::InputRequest(input)
            if input.response.is_none() && input.request.id == request_id =>
        {
            Some(&input.request)
        }
        _ => None,
    })
}

/// Why a client's `chat/inputAnswerChanged` or `chat/inputCompleted` is refused.
/// It says what a valid answer looks like, and never repeats the one given.
fn input_refusal(chat: &ChatState, action: &Value) -> Option<String> {
    let completes = match action["type"].as_str()? {
        "chat/inputAnswerChanged" => false,
        "chat/inputCompleted" => true,
        _ => return None,
    };
    let Some(request_id) = action["requestId"].as_str() else {
        return Some("requestId is required, the `id` of an open input request".to_owned());
    };
    let Some(request) = open_input(chat, request_id) else {
        return Some(format!("no open input request {request_id}"));
    };
    let questions = serde_json::to_value(&request.questions).unwrap_or_default();
    let questions = questions.as_array().map_or(&[][..], Vec::as_slice);
    if !completes {
        let Some(id) = action["questionId"].as_str() else {
            return Some("questionId is required, the `id` of one of the questions".to_owned());
        };
        // Without an answer, the draft is cleared.
        return match action.get("answer") {
            Some(answer) => answer_refusal(questions, id, answer),
            None => None,
        };
    }
    let response = action["response"].as_str();
    if !matches!(response, Some("accept" | "decline" | "cancel")) {
        return Some("response must be \"accept\", \"decline\" or \"cancel\"".to_owned());
    }
    let answers = match action.get("answers") {
        None => &serde_json::Map::new(),
        Some(Value::Object(answers)) => answers,
        Some(_) => return Some("answers must be an object of answers by question id".to_owned()),
    };
    // Nobody reads the answers otherwise, and there has to be a way out.
    if response != Some("accept") {
        return None;
    }
    if let Some(refusal) = answers
        .iter()
        .find_map(|(id, answer)| answer_refusal(questions, id, answer))
    {
        return Some(refusal);
    }
    let had = serde_json::to_value(&request.answers).unwrap_or_default();
    questions
        .iter()
        .filter(|question| question["required"] == true)
        .find_map(|question| {
            let id = question["id"].as_str()?;
            let answer = answers.get(id).unwrap_or(&had[id]);
            // Own words without a choice count: only the form's schema says
            // whether they are enough.
            let own_words =
                question["allowFreeformInput"] == true && own_words(answer).is_some_and(|own| own);
            (answer["state"] != "submitted" && !own_words).then(|| {
                format!(
                    "the required question {id:?} has no submitted answer; {}",
                    valid_answer(question)
                )
            })
        })
}

/// Whether an answer, or the value in one, has text of the person's own; `None`
/// when `freeformValues` is no list of texts.
fn own_words(from: &Value) -> Option<bool> {
    match from.get("freeformValues") {
        None => Some(false),
        Some(own) => {
            let own: Option<Vec<&str>> = own.as_array()?.iter().map(Value::as_str).collect();
            Some(own?.iter().any(|text| !text.is_empty()))
        }
    }
}

/// Why `answer` is none for the question `id`.
fn answer_refusal(questions: &[Value], id: &str, answer: &Value) -> Option<String> {
    let Some(question) = questions.iter().find(|question| question["id"] == id) else {
        let ids: Vec<&Value> = questions.iter().map(|question| &question["id"]).collect();
        return Some(format!(
            "no question {id:?} in this input request; it asks {}",
            Value::from_iter(ids.into_iter().cloned())
        ));
    };
    let value = &answer["value"];
    let wrong = match answer["state"].as_str() {
        // Text beside it can also be why it was skipped.
        Some("skipped") if own_words(answer).is_some() => return None,
        Some("skipped") => "has freeformValues that are no list of texts",
        Some("draft" | "submitted") if value.is_null() => "has no value",
        Some("draft" | "submitted") => {
            let given = &value["value"];
            let options = question["options"].as_array();
            let listed = |given: &Value| {
                options.is_some_and(|options| options.iter().any(|option| option["id"] == *given))
            };
            let own = own_words(value);
            let own_words = own == Some(true);
            let (kind, fits, offered) = match question["kind"].as_str() {
                Some("text") => ("text", given.is_string(), true),
                Some("number" | "integer") => ("number", given.is_number(), true),
                Some("boolean") => ("boolean", given.is_boolean(), true),
                Some("single-select") => {
                    ("selected", given.is_string(), listed(given) || own_words)
                }
                Some("multi-select") => {
                    let given = given.as_array();
                    let texts = given.is_some_and(|given| given.iter().all(Value::is_string));
                    let offered = given.is_some_and(|given| given.iter().all(listed));
                    ("selected-many", texts, offered)
                }
                _ => return None,
            };
            if value["kind"] != kind || !fits {
                "has a value of the wrong kind"
            } else if own.is_none() {
                "has freeformValues that are no list of texts"
            } else if own_words && question["allowFreeformInput"] != true {
                "has freeformValues, which it does not allow"
            } else if !offered {
                "picks something that is not one of its options"
            } else {
                return None;
            }
        }
        _ => "has no valid state",
    };
    Some(format!(
        "the answer to question {id:?} {wrong}; {}",
        valid_answer(question)
    ))
}

/// What an answer to `question` looks like.
fn valid_answer(question: &Value) -> String {
    let value = match question["kind"].as_str() {
        Some("text") => r#"{"kind": "text", "value": "<text>"}"#,
        Some("number") => r#"{"kind": "number", "value": <number>}"#,
        Some("integer") => r#"{"kind": "number", "value": <whole number>}"#,
        Some("boolean") => r#"{"kind": "boolean", "value": <true or false>}"#,
        Some("single-select") => r#"{"kind": "selected", "value": "<option id>"}"#,
        _ => r#"{"kind": "selected-many", "value": ["<option id>"]}"#,
    };
    let own = match question["allowFreeformInput"].as_bool() {
        Some(true) => r#"; the value can have "freeformValues": ["<text>"] too"#,
        _ => "",
    };
    format!(r#"a valid one is {{"state": "submitted", "value": {value}}}{own}"#)
}

/// A pending message's kind, where absent means queued.
pub(super) fn effective_kind(message: &PendingMessage) -> PendingMessageKind {
    message.kind.unwrap_or(PendingMessageKind::Queued)
}

pub(super) fn pending<'a>(
    chat: &'a ChatState,
    id: &str,
    kind: Option<&PendingMessageKind>,
) -> Option<&'a PendingMessage> {
    chat.steering_message
        .iter()
        .chain(chat.queued_messages.iter().flatten())
        .find(|message| {
            message.id == id && kind.is_none_or(|kind| effective_kind(message) == *kind)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_uri_schemes() {
        assert_eq!(kind_of("ahp-root://"), Some(Kind::Root));
        assert_eq!(kind_of("ahp-session:/abc"), Some(Kind::Session));
        assert_eq!(kind_of("ahp-chat:/abc"), Some(Kind::Chat));
        assert_eq!(kind_of("ahp-session:/"), None);
        assert_eq!(kind_of("ahp-session:/a b"), None);
        assert_eq!(kind_of("ahp-terminal:/x"), Some(Kind::Terminal));
        assert_eq!(kind_of("ahp-canvas:/x"), Some(Kind::Canvas));
        assert_eq!(session_id_of("ahp-session:/abc"), Some("abc"));
    }

    #[test]
    fn file_uris_round_trip_through_paths() {
        let path = std::path::Path::new("/tmp/my project/ü");
        let uri = file_uri(path);
        assert_eq!(uri, "file:///tmp/my%20project/%C3%BC");
        assert_eq!(uri_path(&uri).as_deref(), Some(path));
        assert_eq!(
            uri_path("file://localhost/srv").as_deref(),
            Some(std::path::Path::new("/srv"))
        );
        assert_eq!(uri_path("file://remote/srv"), None);
        assert_eq!(uri_path("relative"), None);
        assert_eq!(uri_path("file:///bad%zz"), None);
        #[cfg(unix)]
        {
            // Names that are not text stay apart, and name no other file.
            use std::os::unix::ffi::OsStrExt as _;
            let uri = |name| file_uri(std::ffi::OsStr::from_bytes(name).as_ref());
            assert_eq!(uri(b"/x\xfe"), "file:///x%FE");
            assert_eq!(uri_path(&uri(b"/x\xff")), None);
        }
    }

    #[test]
    fn server_only_actions_are_rejected() {
        let root = RootState {
            agents: vec![],
            active_sessions: None,
            terminals: None,
            config: None,
            meta: None,
        };
        let env = Env {
            client_id: "c",
            keeps_rules: false,
            root: &root,
            session: None,
            agent: None,
            chat: None,
            cancellable: false,
            rewinding: false,
            reopen_refusal: None,
            no_client_tools: false,
            own_names: None,
            partial: false,
            cuts: None,
        };
        let action: StateAction = serde_json::from_value(
            serde_json::json!({"type":"root/activeSessionsChanged","activeSessions":3}),
        )
        .unwrap();
        assert_eq!(
            validate(Kind::Root, &env, &action).as_deref(),
            Some("root/activeSessionsChanged is not client-dispatchable")
        );
        let title: StateAction =
            serde_json::from_value(serde_json::json!({"type":"session/titleChanged","title":"x"}))
                .unwrap();
        assert!(
            validate(Kind::Root, &env, &title)
                .unwrap()
                .contains("does not apply")
        );
    }

    #[test]
    fn truncation_the_agent_cannot_follow_is_rejected() {
        let root = RootState {
            agents: vec![],
            active_sessions: None,
            terminals: None,
            config: None,
            meta: None,
        };
        let chat: ChatState = serde_json::from_value(serde_json::json!({
            "resource": "ahp-chat:/c",
            "title": "",
            "status": 0,
            "modifiedAt": "",
            "turns": [],
        }))
        .unwrap();
        let env = Env {
            client_id: "c",
            keeps_rules: false,
            root: &root,
            session: None,
            agent: None,
            chat: Some(&chat),
            cancellable: false,
            rewinding: false,
            reopen_refusal: None,
            no_client_tools: false,
            own_names: None,
            partial: false,
            cuts: None,
        };
        for truncate in [
            serde_json::json!({"type": "chat/truncated"}),
            serde_json::json!({"type": "chat/truncated", "turnId": "t1"}),
        ] {
            let action: StateAction = serde_json::from_value(truncate).unwrap();
            assert!(
                validate(Kind::Chat, &env, &action)
                    .is_some_and(|reason| reason.contains("cannot go back")),
                "{action:?}"
            );
        }
    }

    /// Why the host refuses `action` in a chat that asks three questions.
    fn refused(action: Value) -> Option<String> {
        let root = RootState {
            agents: vec![],
            active_sessions: None,
            terminals: None,
            config: None,
            meta: None,
        };
        let chat: ChatState = serde_json::from_value(serde_json::json!({
            "resource": "ahp-chat:/c", "title": "", "status": 0, "modifiedAt": "", "turns": [],
            "activeTurn": {
                "id": "t1", "startedAt": "2026-12-25T00:00:00Z",
                "message": {"text": "hi", "origin": {"kind": "user"}},
                "responseParts": [{"kind": "inputRequest", "request": {
                    "id": "r1",
                    "questions": [
                        {"kind": "text", "id": "name", "message": "Name?", "required": true},
                        {"kind": "single-select", "id": "color", "message": "Color?",
                            "options": [{"id": "red", "label": "Red"}]},
                        {"kind": "multi-select", "id": "tags", "message": "Tags?",
                            "options": [{"id": "a", "label": "A"}], "allowFreeformInput": true},
                    ],
                }}],
            },
        }))
        .unwrap();
        let env = Env {
            client_id: "c",
            keeps_rules: false,
            root: &root,
            session: None,
            agent: None,
            chat: Some(&chat),
            cancellable: false,
            rewinding: false,
            reopen_refusal: None,
            no_client_tools: false,
            own_names: None,
            partial: false,
            cuts: None,
        };
        let action: StateAction = serde_json::from_value(action).unwrap();
        validate(Kind::Chat, &env, &action)
    }

    #[test]
    fn an_answer_that_does_not_fit_its_question_is_refused_with_what_would() {
        let change = |id: &str, answer: Value| {
            refused(serde_json::json!({
                "type": "chat/inputAnswerChanged", "requestId": "r1", "questionId": id, "answer": answer,
            }))
        };
        let answer = |kind: &str, value: Value| serde_json::json!({"state": "submitted", "value": {"kind": kind, "value": value}});
        let text = r#"a valid one is {"state": "submitted", "value": {"kind": "text", "value": "<text>"}}"#;
        for (state, value) in [("submitted", None), ("draft", Some(Value::Null))] {
            let mut empty = serde_json::json!({"state": state});
            if let Some(value) = value {
                empty["value"] = value;
            }
            assert_eq!(
                change("name", empty).unwrap(),
                format!(r#"the answer to question "name" has no value; {text}"#)
            );
        }
        let wrong =
            format!(r#"the answer to question "name" has a value of the wrong kind; {text}"#);
        assert_eq!(change("name", answer("number", 77.into())).unwrap(), wrong);
        assert_eq!(change("name", answer("text", 77.into())).unwrap(), wrong);
        let bare = serde_json::json!({"state": "submitted", "value": {"kind": "text"}});
        assert_eq!(change("name", bare).unwrap(), wrong);
        let unlisted = change("color", answer("selected", "secret".into())).unwrap();
        assert!(unlisted.contains("not one of its options"), "{unlisted}");
        assert!(!unlisted.contains("secret"), "{unlisted}");
        let unknown = change("other", answer("text", "secret".into())).unwrap();
        assert_eq!(
            unknown,
            r#"no question "other" in this input request; it asks ["name","color","tags"]"#
        );

        let own = |id: &str, own: Value| {
            let mut answer = if id == "color" {
                serde_json::json!({"state": "draft", "value": {"kind": "selected", "value": "red"}})
            } else {
                answer("selected-many", serde_json::json!(["a"]))
            };
            answer["value"]["freeformValues"] = own;
            change(id, answer)
        };
        assert_eq!(own("tags", serde_json::json!(["mine"])), None);
        for odd in [serde_json::json!("mine"), serde_json::json!([7])] {
            assert!(
                own("tags", odd.clone())
                    .unwrap()
                    .contains("no list of texts")
            );
            let skipped = serde_json::json!({"state": "skipped", "freeformValues": odd});
            assert!(
                change("tags", skipped)
                    .unwrap()
                    .contains("no list of texts")
            );
        }
        let not_allowed = own("color", serde_json::json!(["mine"])).unwrap();
        assert!(not_allowed.contains("does not allow"), "{not_allowed}");
        let blank = serde_json::json!({"state": "submitted", "value": {
            "kind": "selected-many", "value": ["gone"], "freeformValues": ["mine"],
        }});
        assert!(
            change("tags", blank)
                .unwrap()
                .contains("not one of its options")
        );

        for (id, fits) in [
            ("name", answer("text", "Ada".into())),
            ("color", answer("selected", "red".into())),
            ("color", serde_json::json!({"state": "skipped"})),
            (
                "tags",
                serde_json::json!({"state": "draft", "value": {
                    "kind": "selected-many", "value": [], "freeformValues": ["mine"],
                }}),
            ),
        ] {
            assert_eq!(change(id, fits), None, "{id}");
        }
        let cleared = serde_json::json!({
            "type": "chat/inputAnswerChanged", "requestId": "r1", "questionId": "name",
        });
        assert_eq!(refused(cleared), None);
    }

    #[test]
    fn a_form_is_accepted_only_with_its_required_answers_submitted() {
        let complete = |response: &str, answers: Value| {
            refused(serde_json::json!({
                "type": "chat/inputCompleted", "requestId": "r1", "response": response, "answers": answers,
            }))
        };
        let name = |state: &str| serde_json::json!({"name": {"state": state, "value": {"kind": "text", "value": "Ada"}}});
        let missing = r#"the required question "name" has no submitted answer; a valid one is {"state": "submitted", "value": {"kind": "text", "value": "<text>"}}"#;
        assert_eq!(complete("accept", serde_json::json!({})).unwrap(), missing);
        assert_eq!(complete("accept", name("draft")).unwrap(), missing);
        assert_eq!(complete("accept", name("submitted")), None);
        assert_eq!(complete("decline", serde_json::json!({})), None);
        let half = serde_json::json!({"name": {"state": "submitted", "value": {"kind": "number", "value": 7}}});
        assert_eq!(complete("cancel", half), None);
        let lacking = complete(
            "accept",
            serde_json::json!({"name": {"state": "submitted"}}),
        )
        .unwrap();
        assert!(lacking.contains("has no value"), "{lacking}");
        let odd = complete("maybe", serde_json::json!({})).unwrap();
        assert_eq!(odd, r#"response must be "accept", "decline" or "cancel""#);
        let gone = refused(serde_json::json!({
            "type": "chat/inputCompleted", "requestId": "r0", "response": "accept",
        }));
        assert_eq!(gone.as_deref(), Some("no open input request r0"));
        let malformed = refused(serde_json::json!({"type": "chat/turnCancelled"}));
        assert_eq!(
            malformed.as_deref(),
            Some("a field of chat/turnCancelled is missing or of the wrong type")
        );
    }
}
