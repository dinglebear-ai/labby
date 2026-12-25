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
    ChatInteractivity, ChatState, PendingMessage, PendingMessageKind, ResponsePart, RootState,
    SessionLifecycle, SessionState, ToolCallContributor, ToolCallState, TurnState,
};

use serde_json::Value;

const SESSION_PREFIX: &str = "ahp-session:/";
const CHAT_PREFIX: &str = "ahp-chat:/";
const AUTOMATION_PREFIX: &str = "ahp-automation:/";
const AUTOMATION_RUN_PREFIX: &str = "ahp-automation-run:/";

/// The channel of an owner's automations.
pub(super) const AUTOMATIONS_URI: &str = "ahp-automations://";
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
    /// A file watch, which only the host sends actions on.
    Watch,
    Terminal,
    Changeset,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Session => "session",
            Self::Chat => "chat",
            Self::Automations => "automation",
            Self::AutomationRun => "automation run",
            Self::Watch => "resource watch",
            Self::Terminal => "terminal",
            Self::Changeset => "changeset",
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
    } else if uri.strip_prefix(WATCH_PREFIX).is_some_and(valid_id) {
        Some(Kind::Watch)
    } else if uri.strip_prefix(TERMINAL_PREFIX).is_some_and(valid_id) {
        Some(Kind::Terminal)
    } else if uri.strip_prefix(CHANGESET_PREFIX).is_some_and(valid_id) {
        Some(Kind::Changeset)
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
    } else if action_type.starts_with("terminal/") {
        Some(Kind::Terminal)
    } else if action_type.starts_with("changeset/") {
        Some(Kind::Changeset)
    } else {
        None
    }
}

/// State a client action is checked against.
pub(super) struct Env<'a> {
    pub(super) client_id: &'a str,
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
    if matches!(action, StateAction::Unknown(_)) {
        return Some("unknown action type".to_owned());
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
        // No client action has this scope.
        Kind::Watch => None,
        // The host checks the rest against its clients and the shell.
        Kind::Terminal => None,
        // Marking files as reviewed needs nothing, and unknown ones are ignored.
        Kind::Changeset => None,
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
    for key in change.config.keys() {
        let Some(property) = schema.pointer(&format!("/properties/{key}")) else {
            return Some(format!("unknown root config property {key:?}"));
        };
        if property.get("readOnly").and_then(|v| v.as_bool()) == Some(true) {
            return Some(format!("root config property {key:?} is read-only"));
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
        StateAction::SessionConfigChanged(change) => {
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

/// Whether a turn can start at this time: an RFC 3339 timestamp that any turn's
/// duration can be added to. A turn ends at its start plus its duration, so one
/// with any other start could never end.
fn is_start_time(started_at: &str) -> bool {
    const CENTURY: jiff::SignedDuration = jiff::SignedDuration::from_hours(100 * 365 * 24);
    started_at
        .parse::<jiff::Timestamp>()
        .is_ok_and(|start| start.checked_add(CENTURY).is_ok())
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
            None
        }
        StateAction::ChatTurnCancelled(cancel) => (active.map(|turn| turn.id.as_str())
            != Some(cancel.turn_id.as_str()))
        .then(|| "no active turn to cancel".to_owned()),
        StateAction::ChatTurnResume(resume) => {
            if active.is_some() {
                return Some("a turn is already in progress".to_owned());
            }
            let resumable = resumable_turn(chat) == Some(resume.turn_id.as_str());
            (!resumable).then(|| format!("turn {} is not a resumable errored turn", resume.turn_id))
        }
        StateAction::ChatToolCallConfirmed(confirm) => {
            match tool_call(chat, &confirm.turn_id, &confirm.tool_call_id) {
                Some(ToolCallState::PendingConfirmation(_)) => None,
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
        // Its agent would go on where it runs.
        StateAction::ChatWorkingDirectorySet(_) | StateAction::ChatWorkingDirectoryRemoved(_) => {
            Some(
                "a chat keeps the folders it was opened with; change the session's instead"
                    .to_owned(),
            )
        }
        StateAction::ChatPendingMessageSet(set) => set
            .id
            .is_empty()
            .then(|| "pending message id is required".to_owned()),
        StateAction::ChatPendingMessageRemoved(removed) => {
            pending(chat, &removed.id, Some(&removed.kind))
                .is_none()
                .then(|| format!("no pending message {}", removed.id))
        }
        StateAction::ChatConfigChanged(change) => {
            let Some(config) = env.agent.and_then(|agent| agent.config.as_ref()) else {
                return Some("the chat has no configuration".to_owned());
            };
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
        StateAction::ChatInputAnswerChanged(change) => (!open_input(chat, &change.request_id))
            .then(|| format!("no open input request {}", change.request_id)),
        StateAction::ChatInputCompleted(complete) => (!open_input(chat, &complete.request_id))
            .then(|| format!("no open input request {}", complete.request_id)),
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
pub(super) fn tool_call_id_of(state: &ToolCallState) -> Option<&str> {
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

fn open_input(chat: &ChatState, request_id: &str) -> bool {
    chat.active_turn.as_ref().is_some_and(|turn| {
        turn.response_parts.iter().any(|part| {
            matches!(part, ResponsePart::InputRequest(input)
                if input.response.is_none() && input.request.id == request_id)
        })
    })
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
        assert_eq!(kind_of("ahp-canvas:/x"), None);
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
            root: &root,
            session: None,
            agent: None,
            chat: None,
            cancellable: false,
            rewinding: false,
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
            root: &root,
            session: None,
            agent: None,
            chat: Some(&chat),
            cancellable: false,
            rewinding: false,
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
}
