//! The child sessions an agent gives its subagents (ACP `subagent_update`),
//! each shown as a read-only worker chat of the session.
//!
//! A child's own updates and requests carry its session id and go to its
//! chat. No prompt of ours runs a child, so its turns end when the agent
//! reports it idle.

use std::collections::HashMap;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::turns::{ChatMapper, field, iso, now_ms, sessions_named, text};
use super::{AcpMapper, History, Lane, Live, pass_through, prompt_usage};
use crate::host::{Dispatcher, MapContext, WorkerChat, file_uri, new_chat_uri};
use crate::provider::{MARK, MAX_SUBAGENTS};
use crate::{ProviderRuntime, SessionId};

/// What a subagent without a title is called.
const UNTITLED: &str = "Subagent";

/// A subagent the agent announced.
pub(super) struct Child {
    /// The agent's session id for it.
    pub(super) id: String,
    /// The subagent that owns it, `None` when the session does.
    parent: Option<String>,
    pub(super) chat: String,
    /// Its chat is in the session. A replayed one joins once the replay is
    /// done.
    shown: bool,
    pub(super) lane: Lane,
    title: Option<String>,
    description: Option<String>,
    cwd: Option<String>,
    /// The permission mode it works in, once the agent said.
    pub(super) mode: Option<Value>,
    additional: Option<Vec<String>>,
    /// The agent takes a `session/cancel` for it.
    cancel: bool,
    /// The last state the agent reported on this connection.
    state: Value,
    /// When it started the work it is on.
    working_since: i64,
    /// Shown as background work of its owner's chat.
    background: bool,
    /// The tool call that first named it, as the chat's AHP origin.
    origin: Option<Value>,
    /// Its owner sent it a message, so a later one did not start it.
    told: bool,
}

impl Child {
    /// Whether the agent says that it is working now.
    pub(super) fn is_working(&self) -> bool {
        matches!(
            text(&self.state, "state"),
            Some("running" | "requires_action")
        )
    }

    /// Whether the agent says that it no longer knows what it does.
    pub(super) fn is_lost(&self) -> bool {
        text(&self.state, "state") == Some("unknown")
    }

    fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(UNTITLED)
    }

    /// The tool result content that links a tool call to it.
    fn link(&self) -> Value {
        let mut link = json!({
            "type": "subagent",
            "resource": self.chat,
            "title": self.title(),
        });
        if let Some(description) = &self.description {
            link["description"] = json!(description);
        }
        link
    }

    /// Take the fields an update carries: `null` clears one, and one left out
    /// stays. Its state and capabilities are [`AcpMapper::subagent_update`]'s.
    fn patch(&mut self, update: &Value) {
        patch_text(update, "title", &mut self.title);
        patch_text(update, "description", &mut self.description);
        patch_text(update, "cwd", &mut self.cwd);
        if let Some(value) = update.get("additionalDirectories") {
            self.additional = value.as_array().map(|paths| {
                paths
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            });
        }
    }
}

fn patch_text(update: &Value, key: &str, slot: &mut Option<String>) {
    match update.get(key) {
        None => {}
        Some(value) => *slot = value.as_str().map(str::to_owned),
    }
}

/// A session's subagents, in the order the agent announced them.
#[derive(Default)]
pub(super) struct Children {
    list: Vec<Child>,
    /// Chats of subagents announced to an agent process that is gone, with
    /// their origins, so one it announces again goes on in its chat.
    chats: HashMap<String, (String, Option<Value>)>,
}

impl Children {
    pub(super) fn get(&self, id: &str) -> Option<&Child> {
        self.list.iter().find(|child| child.id == id)
    }

    /// The chat of a subagent, also one of an agent process that is gone.
    pub(super) fn chat(&self, id: &str) -> Option<String> {
        self.get(id)
            .map(|child| &child.chat)
            .or_else(|| self.chats.get(id).map(|(chat, _)| chat))
            .cloned()
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut Child> {
        self.list.iter_mut().find(|child| child.id == id)
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Child> {
        self.list.iter_mut()
    }

    fn at_chat(&self, chat: &str) -> Option<&Child> {
        self.list.iter().find(|child| child.chat == chat)
    }

    /// What is left of them once the agent process is gone: ACP has a client
    /// drop every child's state and capabilities.
    pub(super) fn stopped(&mut self) -> Self {
        let mut chats = std::mem::take(&mut self.chats);
        let gone = self.list.drain(..);
        chats.extend(gone.map(|child| (child.id, (child.chat, child.origin))));
        Self {
            list: Vec::new(),
            chats,
        }
    }

    fn announce(&mut self, id: &str, parent: Option<&str>, replayed: bool) {
        let known = self.chats.remove(id);
        // Without a replay, no message to a known one is its first.
        let told = known.is_some() && !replayed;
        let (chat, origin) = known.unwrap_or_else(|| (new_chat_uri(), None));
        let mut lane = Lane {
            mapper: Some(ChatMapper::child(id, true)),
            ..Lane::default()
        };
        if replayed {
            lane.history = Some(History::new(ChatMapper::child(id, false)));
        }
        self.list.push(Child {
            id: id.to_owned(),
            parent: parent.map(str::to_owned),
            chat,
            shown: false,
            lane,
            title: None,
            description: None,
            cwd: None,
            mode: None,
            additional: None,
            cancel: false,
            state: Value::Null,
            working_since: 0,
            background: false,
            origin,
            told,
        });
    }

    /// The folder a child works in, `None` when it has its session's.
    pub(super) fn folder(&self, id: &str) -> Option<&str> {
        let owner = |child: &&Child| self.get(child.parent.as_deref()?);
        std::iter::successors(self.get(id), owner).find_map(|child| child.cwd.as_deref())
    }

    /// A child's working directories, `None` when it has its session's or
    /// some outside them, which AHP does not let a chat have; those reach
    /// clients with the update itself. Each of the two fields comes from the
    /// nearest owner that set it.
    fn directories(&self, id: &str, session: &[String]) -> Option<Vec<String>> {
        let (mut cwd, mut additional) = (None, None);
        let mut next = self.get(id);
        while let Some(child) = next {
            cwd = cwd.or(child.cwd.as_ref());
            additional = additional.or(child.additional.as_ref());
            next = child.parent.as_deref().and_then(|parent| self.get(parent));
        }
        if cwd.is_none() && additional.is_none() {
            return None;
        }
        let uri = |path: &String| file_uri(std::path::Path::new(path));
        let mut found: Vec<String> = cwd
            .map(uri)
            .or_else(|| session.first().cloned())
            .into_iter()
            .collect();
        match additional {
            Some(paths) => found.extend(paths.iter().map(uri)),
            None => found.extend(session.iter().skip(1).cloned()),
        }
        found
            .iter()
            .all(|path| session.contains(path))
            .then_some(found)
    }
}

impl Live {
    /// AHP links a worker chat to the tool call that started it. Agents that
    /// report subagents hide that call, or show it without naming the subagent,
    /// and send its prompt as a message from the owner to the subagent. So the
    /// first such message shows as that call. Claude's has the call's own id.
    pub(super) fn spawn_call(&mut self, lane: Option<&str>, params: &Value) -> Option<Value> {
        let update = field(params, "update");
        if text(update, "sessionUpdate") != Some("session_message") {
            return None;
        }
        let call = text(update, "messageId")?;
        let child = self
            .children
            .get_mut(text(update, "recipientSessionId")?)
            .filter(|child| child.parent.as_deref() == lane)?;
        let first = !std::mem::replace(&mut child.told, true);
        let origin = child.origin.as_ref();
        let (id, title) = (child.id.clone(), child.title().to_owned());
        // A replay shows again the call that is known to have started it.
        let known = origin.map(|origin| text(origin, "toolCallId") == Some(call));
        let lane = self.lane(lane)?;
        let (mapper, replayed) = match &mut lane.history {
            Some(history) => (&mut history.mapper, true),
            None => (lane.mapper(), false),
        };
        if !known.map_or(first, |same| same && replayed) || !mapper.takes_link(call) {
            return None;
        }
        let mut shown = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": call,
            "content": [{"type": "session", "sessionId": id}],
            MARK: {"adds": true},
        });
        if !mapper.has_call(call) {
            shown["sessionUpdate"] = json!("tool_call");
            shown["title"] = json!(title);
            shown["name"] = json!("subagent");
            // Nothing else is said of this call. The subagent's own chat shows
            // how its work goes on.
            shown["status"] = json!("completed");
            let prompt: String = field(update, "content")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| text(block, "text"))
                .collect();
            if !prompt.is_empty() {
                shown["rawInput"] = json!({"prompt": prompt});
            }
        }
        Some(json!({"update": shown}))
    }

    /// Get a conversation ready for an update whose tool call names
    /// subagents: returns the ones whose spawning call this is.
    pub(super) fn refer(&mut self, lane: Option<&str>, update: &Value) -> Vec<String> {
        let named: Vec<&str> = sessions_named(update).collect();
        if named.is_empty() {
            return Vec::new();
        }
        let owner_chat = match lane {
            None => self.chat.clone(),
            Some(id) => self.children.get(id).map(|child| child.chat.clone()),
        };
        let call = text(update, "toolCallId");
        let mut links = HashMap::new();
        let mut spawned = Vec::new();
        for id in named {
            let Some(child) = self.children.get_mut(id) else {
                continue;
            };
            links.insert(id.to_owned(), child.link());
            if let (None, Some(chat), Some(call)) = (&child.origin, &owner_chat, call)
                && child.parent.as_deref() == lane
            {
                child.origin = Some(json!({"kind": "tool", "chat": chat, "toolCallId": call}));
                if child.shown {
                    spawned.push(id.to_owned());
                }
            }
        }
        if let Some(lane) = self.lane(lane) {
            match &mut lane.history {
                Some(history) => history.mapper.links = links,
                None => lane.mapper().links = links,
            }
        }
        spawned
    }
}

impl AcpMapper {
    /// The subagent whose chat `chat` is.
    pub(super) fn child_at(&self, session: &SessionId, chat: &str) -> Option<String> {
        self.with(session, |live| {
            live.children.at_chat(chat).map(|child| child.id.clone())
        })
    }

    /// The agent announced a subagent of `owner`, or changed what it said of
    /// one.
    pub(super) fn subagent_update(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        owner: Option<&str>,
        params: &Value,
    ) {
        let update = field(params, "update");
        // The session's chat, for the tool call that names the subagent.
        let chat = self.chat_of(dispatcher, session);
        let id = self.with(session, |live| {
            live.chat = live.chat.take().or(chat);
            if owner.is_none() {
                live.agent_id = text(params, "sessionId").map(str::to_owned);
            }
            let id = text(update, "sessionId")?;
            if owner == Some(id) || live.agent_id.as_deref() == Some(id) {
                return None;
            }
            match live.children.get(id) {
                // A child stays with the owner that announced it.
                Some(child) if child.parent.as_deref() != owner => return None,
                Some(_) => {}
                None if live.children.list.len() >= MAX_SUBAGENTS => return None,
                None => {
                    let replayed = live.root.history.is_some();
                    live.children.announce(id, owner, replayed);
                }
            }
            live.children.get_mut(id)?.patch(update);
            Some(id.to_owned())
        });
        if let Some(id) = id {
            self.child_changed(dispatcher, session, &id, update);
        }
        // Fields with no AHP place, and later ones, still reach clients.
        pass_through(
            dispatcher,
            session,
            json!({"method": "session/update", "params": params}),
        );
    }

    fn child_changed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        id: &str,
        update: &Value,
    ) {
        let replayed = self.with(session, |live| {
            let child = live.children.get_mut(id)?;
            let state = field(update, "state");
            if let Some(history) = &mut child.lane.history {
                // A replayed state says how recorded work ended, not what the
                // child does now, and its capabilities are not current.
                if text(state, "state") == Some("idle") {
                    let actions = close_idle(&mut history.mapper, state);
                    history.apply(actions);
                }
                return Some(true);
            }
            if let Some(capabilities) = update.get("capabilities") {
                child.cancel = field(capabilities, "cancel").is_object();
            }
            Some(false)
        });
        if replayed != Some(false) {
            return;
        }
        self.show_child(dispatcher, session, id);
        if let Some(state) = update.get("state") {
            self.child_state(dispatcher, session, id, state);
        }
    }

    /// Add a subagent's chat to the session, or bring it up to date.
    pub(super) fn show_child(&self, dispatcher: &Dispatcher, session: &SessionId, id: &str) {
        let uri = dispatcher.session_uri(session);
        let directories: Vec<String> = dispatcher
            .session_state(&uri)
            .and_then(|state| state.working_directories)
            .unwrap_or_default();
        let worker = self.with(session, |live| {
            let directories = live.children.directories(id, &directories);
            let child = live.children.get_mut(id)?;
            let first = !std::mem::replace(&mut child.shown, true);
            Some((
                child.chat.clone(),
                WorkerChat {
                    title: child.title().to_owned(),
                    origin: child.origin.clone(),
                    working_directories: directories,
                    cancellable: child.cancel,
                },
                first,
            ))
        });
        if let Some((chat, worker, first)) = worker {
            dispatcher.set_worker_chat(&uri, &chat, worker, first);
        }
    }

    /// The agent reported what a subagent is doing.
    fn child_state(&self, dispatcher: &Dispatcher, session: &SessionId, id: &str, state: &Value) {
        // Read without the mapper's lock, which a starting session takes while
        // it holds the host's.
        let ended = self.with(session, |live| {
            let child = live.children.get_mut(id)?;
            let mapper = child.lane.mapper();
            let turn = mapper.active_turn_id()?.to_owned();
            let message = mapper.last_message(&turn).map(str::to_owned);
            Some((child.chat.clone(), turn, mapper.is_counted(), message))
        });
        let used = ended.and_then(|(chat, turn, counted, message)| {
            let stopped = text(state, "stopReason") != Some("end_turn");
            if field(state, "usage").is_object() {
                dispatcher.record_usage(&chat, Some(&turn), |record, at| {
                    record.answered(at, state, stopped);
                    if let Some(message) = &message {
                        record.said(at, message);
                    }
                });
            }
            let usage = prompt_usage(dispatcher, Some(&chat), &turn, state, counted, stopped)?;
            Some((turn, usage))
        });
        let actions = self.with(session, |live| {
            let Some(child) = live.children.get_mut(id) else {
                return Vec::new();
            };
            if child.state == *state {
                return Vec::new();
            }
            let was_working = child.is_working();
            child.state = state.clone();
            let mapper = child.lane.mapper();
            match text(state, "state") {
                Some("running" | "requires_action") => {
                    if !was_working {
                        child.working_since = now_ms();
                        // New work, so not what a client stopped.
                        mapper.unsilence();
                    }
                    // The message that started the work shows at once.
                    mapper.open_pending_user()
                }
                Some("idle") => {
                    let mut actions = Vec::new();
                    if let Some((turn, usage)) = used
                        && mapper.active_turn_id() == Some(turn.as_str())
                    {
                        actions.push(json!({"type": "chat/usage", "turnId": turn, "usage": usage}));
                    }
                    actions.extend(close_idle(mapper, state));
                    // The runtime answers what the child still asked.
                    child.lane.parked.clear();
                    child.lane.forms.clear();
                    actions
                }
                None | Some("unknown") => {
                    // The agent no longer knows, so the chat must not go on
                    // showing work, unless it still waits for an answer.
                    let asks = child.lane.asks();
                    let mapper = child.lane.mapper();
                    mapper.unsilence();
                    if asks || mapper.active_turn_id().is_none() {
                        return Vec::new();
                    }
                    close_lost(mapper)
                }
                // A state from a newer ACP says nothing about the work's end.
                Some(_) => Vec::new(),
            }
        });
        self.publish_in(dispatcher, session, Some(id), actions);
        // One lost with a question open ends once that is answered.
        self.watch_quiet(session, Some(id), self.quiet_after);
    }

    /// The replay is over: show the subagents it named, with their turns.
    pub(super) fn finish_children(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        failed: bool,
    ) {
        let replayed = self.with(session, |live| {
            if failed {
                live.children = live.children.stopped();
                return Vec::new();
            }
            live.children
                .iter_mut()
                .filter_map(|child| Some((child.id.clone(), child.lane.history.take()?)))
                .collect()
        });
        for (id, history) in replayed {
            self.show_child(dispatcher, session, &id);
            self.load_turns(dispatcher, session, Some(&id), history.finish(), 0);
        }
    }

    /// Show each subagent that goes on working with no turn running in its
    /// owner's chat as that chat's background work, until it stops.
    pub(super) fn sync_background(&self, dispatcher: &Dispatcher, session: &SessionId) {
        let changes = self.with(session, |live| {
            let quiet: Vec<(Option<String>, bool)> = std::iter::once((None, &mut live.root))
                .chain(
                    live.children
                        .iter_mut()
                        .map(|child| (Some(child.id.clone()), &mut child.lane)),
                )
                .map(|(id, lane)| (id, lane.mapper().active_turn_id().is_none()))
                .collect();
            let mut changes = Vec::new();
            for child in live.children.iter_mut() {
                let alone = quiet
                    .iter()
                    .any(|(id, quiet)| *id == child.parent && *quiet);
                let want = child.is_working() && (child.background || alone);
                if want == child.background {
                    continue;
                }
                child.background = want;
                let action = if want {
                    json!({"type": "chat/backgroundWorkSet", "work": {
                        "kind": "subagent",
                        "id": child.id,
                        "label": child.title(),
                        "startedAt": iso(child.working_since),
                        "chat": child.chat,
                    }})
                } else {
                    json!({"type": "chat/backgroundWorkRemoved", "id": child.id})
                };
                changes.push((child.parent.clone(), action));
            }
            changes
        });
        for (owner, action) in changes {
            self.publish_in(dispatcher, session, owner.as_deref(), vec![action]);
        }
    }

    /// A client stopped a subagent's turn.
    pub(super) async fn cancel_child<P: ProviderRuntime>(
        &self,
        context: &MapContext<'_, P>,
        id: &str,
        turn_id: &str,
    ) {
        let (actions, cancel) = self.with(context.session, |live| {
            let Some(child) = live.children.get_mut(id) else {
                return (Vec::new(), false);
            };
            child.lane.drop_turn(turn_id);
            child.lane.heard = Some(Instant::now());
            let actions = child.lane.mapper().end_local(turn_id, now_ms());
            (actions, child.cancel)
        });
        self.publish_in(context.dispatcher, context.session, Some(id), actions);
        self.watch_quiet(context.session, Some(id), self.quiet_after);
        if !cancel {
            // ACP: only a subagent that offers it takes a cancel.
            return;
        }
        if let Err(error) = context
            .provider
            .notify(context.session, "session/cancel", json!({"sessionId": id}))
            .await
        {
            super::undelivered(context.session, "a stop for a subagent", &error);
        }
    }
}

/// End the turn of a child the agent no longer knows about, saying so.
pub(super) fn close_lost(mapper: &mut ChatMapper) -> Vec<Value> {
    let lost = json!({
        "sessionUpdate": "notice",
        "severity": "warning",
        "title": "The agent lost track of this subagent, which may still be working.",
    });
    let mut actions = mapper.map(&lost, now_ms()).unwrap_or_default();
    actions.extend(mapper.close_active("end_turn", now_ms(), None));
    actions
}

/// End a turn no prompt of ours runs as its `idle` state says it ended. That
/// state is the only place a failure shows, so one with no turn open gets a
/// turn for it.
pub(super) fn close_idle(mapper: &mut ChatMapper, state: &Value) -> Vec<Value> {
    let stop = text(state, "stopReason").unwrap_or("end_turn");
    let error = text(field(state, "error"), "message");
    let mut actions = Vec::new();
    if stop == "error" && !mapper.is_silenced() {
        actions.extend(mapper.open_turn(now_ms()));
    }
    actions.extend(mapper.close_active(stop, now_ms(), error));
    mapper.unsilence();
    actions
}
