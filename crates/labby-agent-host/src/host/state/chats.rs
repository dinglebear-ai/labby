//! Several chats in one session.
//!
//! An adapter runs one conversation per ACP session. So each chat beside a
//! session's first has a [`SessionEntry`] of its own, with its agent, queue,
//! settings and index row. That entry is never shown as a session: its
//! `parent` names the session that lists the chat, and what the entry's own
//! state says of its chats is repeated there. Moving a chat changes `parent`,
//! and the agent never notices.

use std::path::Path;

use ahp_types::commands::{
    ChatMoveDestination, ChatSource, CreateChatParams, ForkChatSource, MoveChatParams,
};
use ahp_types::state::ChatConfigState;

use super::*;

/// A chat that may be opened, checked against the session it goes to.
pub(in crate::host) struct NewChat {
    session: String,
    owner: OwnerId,
    provider: ProviderKind,
    directories: Vec<String>,
    /// Folders the client chose for this chat, or that a fork took over.
    own_directories: Option<Vec<String>>,
    origin: Value,
    account: Option<AccountId>,
    fork: Option<ForkPoint>,
    config: Map<String, Value>,
    extras: SessionExtras,
}

fn invalid(message: impl Into<String>) -> RpcError {
    rpc_error(rpc_codes::INVALID_PARAMS, message)
}

impl NewChat {
    /// Keep what was said in the chats that its first message attaches.
    pub(in crate::host) fn attach(&mut self, chats: Vec<crate::AttachedChat>) {
        self.extras.waiting.attached = chats;
    }

    /// Whether its agent only reads.
    pub(in crate::host) fn only_reads(&self) -> bool {
        self.extras.read_only
    }

    /// Whose chat it copies, if it does.
    pub(in crate::host) fn copies(&self) -> Option<ProviderKind> {
        self.fork.as_ref().map(|_| self.provider)
    }
}

/// The settings a chat can have for itself.
fn own_values(config: &ahp_types::state::SessionConfigState) -> Map<String, Value> {
    config
        .values
        .iter()
        .filter(|(key, _)| {
            let property = config.schema.properties.get(*key);
            property.is_some_and(|property| property.chat_mutable == Some(true))
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

impl ChatEntry {
    /// Whether TURN is the chat's last and nothing runs after it.
    fn ends_at(&self, turn: &str) -> bool {
        self.state.active_turn.is_none()
            && self.state.turns.last().is_some_and(|last| last.id == turn)
    }
}

impl Core {
    /// The chats an entry's own agent runs: its first and the subagents'.
    pub(super) fn own_chats(&self, uri: &str) -> Vec<String> {
        let Some(entry) = self.sessions.get(uri) else {
            return Vec::new();
        };
        let chats = entry.state.chats.iter().map(|chat| &chat.resource);
        chats
            .filter(|chat| self.chats.get(*chat).is_some_and(|own| own.session == uri))
            .cloned()
            .collect()
    }

    /// The entries that run a session's other chats.
    pub(in crate::host) fn children(&self, uri: &str) -> Vec<String> {
        self.sessions
            .iter()
            .filter(|(_, entry)| entry.parent.as_deref() == Some(uri))
            .map(|(child, _)| child.clone())
            .collect()
    }

    /// The session that lists what the entry `uri` runs.
    pub(in crate::host) fn shown_in(&self, uri: &str) -> String {
        let parent = self.sessions.get(uri).and_then(|own| own.parent.clone());
        parent.unwrap_or_else(|| uri.to_owned())
    }

    /// Whether clients can know of a chat. Nothing lists one that was added
    /// until its agent has started.
    pub(super) fn chat_is_open(&self, chat: &str) -> bool {
        let agent = self.chats.get(chat);
        agent
            .and_then(|chat| self.sessions.get(&chat.session))
            .is_some_and(|s| s.parent.is_none() || s.state.lifecycle == SessionLifecycle::Ready)
    }

    /// The provider to name on a chat of `uri`: only one that is not its
    /// session's.
    pub(super) fn foreign_provider(&self, uri: &str) -> Option<String> {
        let own = &self.sessions.get(uri)?.state.provider;
        let shown = &self.sessions.get(&self.shown_in(uri))?.state.provider;
        (own != shown).then(|| own.clone())
    }

    // ── createChat ─────────────────────────────────────────────────────

    /// The entry whose agent runs the chat a new one starts from.
    pub(in crate::host) fn source_agent(&self, p: &CreateChatParams) -> Option<SessionId> {
        let chat = match p.source.as_ref()? {
            ChatSource::Fork(source) => &source.chat,
            ChatSource::SideChat(source) => &source.chat,
            ChatSource::Unknown(_) => return None,
        };
        let session = &self.chats.get(chat)?.session;
        session_id_of(session).map(SessionId::new)
    }

    /// Check a `createChat`. `instructed` is the turn that told the source
    /// chat's agent its instructions, and `folder` where the session's agent
    /// runs when the session names no folder.
    pub(in crate::host) fn plan_chat(
        &self,
        conn: ConnId,
        p: &CreateChatParams,
        instructed: Option<&str>,
        folder: Option<&Path>,
    ) -> Result<NewChat, RpcError> {
        let uri = &p.channel;
        if kind_of(uri) != Some(Kind::Session) || self.visible_inc(conn, uri).is_none() {
            return Err(not_found(uri));
        }
        let session = &self.sessions[uri];
        if session.state.lifecycle != SessionLifecycle::Ready {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "session is not ready",
            ));
        }
        if session.deleting {
            return Err(being_deleted());
        }
        if p.working_directories.as_ref().is_some_and(Vec::is_empty) {
            return Err(invalid(
                "workingDirectories is empty, and an agent cannot run without a folder; leave it out for the session's",
            ));
        }
        if kind_of(&p.chat) != Some(Kind::Chat) {
            return Err(invalid("chat must be an ahp-chat URI"));
        }
        if self.chats.contains_key(&p.chat) {
            return Err(rpc_error(
                ahp_codes::ALREADY_EXISTS,
                format!("chat already exists: {}", p.chat),
            ));
        }
        let source = match &p.source {
            None => None,
            Some(ChatSource::Fork(from)) => Some(&from.chat),
            Some(ChatSource::SideChat(from)) => Some(&from.chat),
            Some(ChatSource::Unknown(_)) => return Err(invalid("unknown kind of chat source")),
        };
        let from = source
            .map(|chat| {
                self.chats
                    .get(chat)
                    .filter(|from| {
                        let agent = self.sessions.get(&from.session);
                        self.shown_in(&from.session) == *uri
                            && agent.is_some_and(|agent| {
                                agent.state.lifecycle == SessionLifecycle::Ready
                            })
                    })
                    .ok_or_else(|| invalid(format!("the source chat is not in {uri}: {chat}")))
            })
            .transpose()?;
        let agent = from.map_or(session, |from| &self.sessions[&from.session]);
        let name = p.provider.as_deref().unwrap_or(&agent.state.provider);
        if from.is_some() && name != agent.state.provider {
            return Err(invalid(format!(
                "a chat made from another keeps its provider, {:?}",
                agent.state.provider
            )));
        }
        let provider = self
            .root
            .agents
            .iter()
            .find(|agent| agent.provider == name)
            .filter(|agent| {
                let capabilities = agent.capabilities.as_ref();
                capabilities.is_some_and(|can| can.multiple_chats.is_some())
            })
            .and_then(|agent| ProviderKind::from_name(&agent.provider).ok())
            .ok_or_else(|| {
                invalid(format!(
                    "provider {name:?} is unknown or cannot run several chats"
                ))
            })?;
        let session_dirs = session
            .state
            .working_directories
            .clone()
            .unwrap_or_default();
        let mut own_directories = p.working_directories.clone();
        let mut fork = None;
        let mut config = Map::new();
        // The person's own instructions and MCP servers hold for the session.
        let mut extras = SessionExtras {
            mcp_servers: session.extras.mcp_servers.clone(),
            stopped_mcp_servers: session.extras.stopped_mcp_servers.clone(),
            system_prompt: session.extras.system_prompt.clone(),
            // It can hold what the other chat read.
            read_only: session.extras.read_only || agent.extras.read_only,
            ..SessionExtras::default()
        };
        if provider == agent.provider {
            // They are one agent's, and can be what it must not do.
            extras.agent_options = agent.extras.agent_options.clone();
            extras.own_names = agent.extras.own_names.clone();
        }
        if provider.as_str() == session.state.provider {
            // What a client asked for this session, not for the one that a
            // source chat was moved in from.
            extras.approve_mcp_servers = session.extras.approve_mcp_servers.clone();
        }
        match (&p.source, from) {
            (Some(ChatSource::Fork(source)), Some(from)) => {
                let cursor = self.fork_cursor(source, from)?;
                let copied = self.fork_point(&from.session, cursor, instructed)?;
                own_directories = from.state.working_directories.clone();
                extras.mcp_servers = copied.extras.mcp_servers;
                extras.stopped_mcp_servers = copied.extras.stopped_mcp_servers;
                extras.system_prompt = copied.extras.system_prompt;
                extras.agent_options = copied.extras.agent_options;
                extras.approve_mcp_servers = copied.extras.approve_mcp_servers;
                extras.context = copied.extras.context;
                extras.instructions_delivered = copied.extras.instructions_delivered;
                config = copied.extras.settings;
                fork = Some(copied.point);
            }
            (Some(ChatSource::SideChat(source)), Some(from)) => {
                let selection = source.selection.as_ref().map(|part| part.text.as_str());
                if selection.is_some_and(str::is_empty) {
                    return Err(invalid("selection.text must not be empty"));
                }
                let context = crate::side_chat::context(&from.state, &source.turn_id, selection);
                extras.context = Some(context.ok_or_else(|| no_turn(&source.turn_id))?);
                config = agent.extras.settings.clone();
            }
            _ => {}
        }
        if fork.is_none()
            && let Some(other) = own_directories
                .iter()
                .flatten()
                .find(|asked| !session_dirs.contains(asked))
        {
            return Err(invalid(format!(
                "{other} is not one of the session's working directories"
            )));
        }
        let mut directories = match (&own_directories, &fork) {
            (Some(own), _) => own.clone(),
            (None, Some(_)) => agent.state.working_directories.clone().unwrap_or_default(),
            (None, None) => session_dirs,
        };
        if directories.is_empty()
            && let Some(folder) = folder
        {
            // The one the session's own agent runs in, not another.
            directories.push(dispatchable::file_uri(folder));
        }
        self.need_sign_in(&session.owner, provider)?;
        let record = agent.record.as_ref();
        Ok(NewChat {
            session: uri.clone(),
            owner: session.owner.clone(),
            provider,
            directories,
            own_directories,
            origin: match &p.source {
                Some(source) => to_value(source),
                None => json!({"kind": "user"}),
            },
            account: record
                .filter(|_| provider == agent.provider)
                .and_then(|record| record.account.clone()),
            fork,
            config,
            extras,
        })
    }

    /// Where the agent can copy a chat so that the copy ends at the turn:
    /// `None` for all of it.
    fn fork_cursor(
        &self,
        source: &ForkChatSource,
        from: &ChatEntry,
    ) -> Result<Option<String>, RpcError> {
        let agent = &self.sessions[&from.session];
        if agent.state.default_chat.as_deref() != Some(source.chat.as_str()) {
            return Err(invalid("a subagent's chat cannot be forked"));
        }
        let running = from.state.active_turn.as_ref();
        if running.is_some_and(|turn| turn.id == source.turn_id) {
            return Err(invalid("the turn to fork at is not complete"));
        }
        let turns = &from.state.turns;
        if !turns.iter().any(|turn| turn.id == source.turn_id) {
            return Err(no_turn(&source.turn_id));
        }
        let listed = agent.state.meta.as_ref();
        let point = listed
            .and_then(|meta| meta.get(crate::map::CURSORS_KEY))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|cursor| {
                cursor["chat"] == source.chat
                    && cursor["fork"]["turnId"] == source.turn_id
                    && cursor["capabilities"]["fork"].is_object()
            })
            .and_then(|cursor| cursor["cursorId"].as_str());
        if let Some(point) = point {
            return Ok(Some(point.to_owned()));
        }
        if from.ends_at(&source.turn_id) {
            return Ok(None);
        }
        Err(invalid(if running.is_some() {
            "the agent cannot copy the chat up to this turn while another one runs"
        } else {
            "the agent cannot copy the chat up to this turn, only up to the last turn"
        }))
    }

    /// Whether the chat a fork copied whole still ends where the client said.
    pub(in crate::host) fn source_is_unchanged(&self, uri: &str) -> bool {
        let origin = self.sessions.get(uri).and_then(|e| e.extras.origin.clone());
        let Some(Ok(ChatSource::Fork(source))) = origin.map(serde_json::from_value) else {
            return true;
        };
        let from = self.chats.get(&source.chat);
        from.is_some_and(|from| from.ends_at(&source.turn_id))
    }

    /// Add a checked chat and have its agent start. Nobody sees it before that
    /// has worked out. The caller runs the returned job queue.
    pub(in crate::host) fn start_chat(
        &mut self,
        p: CreateChatParams,
        chat: NewChat,
        opened: oneshot::Sender<Result<(), String>>,
    ) -> (String, mpsc::UnboundedReceiver<Box<Job>>) {
        let uri = dispatchable::session_uri(&uuid::Uuid::new_v4().to_string());
        let at = now();
        let mut state = session_state(
            chat.provider,
            SessionLifecycle::Creating,
            chat.directories,
            Vec::new(),
            p.chat.clone(),
            &at,
        );
        state.title = p.title.unwrap_or_default();
        let mut extras = chat.extras;
        extras.parent = Some(chat.session.clone());
        extras.chat = Some(p.chat.clone());
        extras.origin = Some(chat.origin);
        extras.own_directories = chat.own_directories.is_some();
        extras.archived = self
            .sessions
            .get(&chat.session)
            .is_some_and(|session| session.extras.archived);
        if !state.title.is_empty() {
            // A person's title, not the agent's.
            extras.replaced_title = Some(String::new());
        }
        let jobs = self.insert_session(
            &uri,
            chat.owner,
            chat.provider,
            state,
            at.clone(),
            at,
            None,
            extras.clone(),
        );
        self.dress_chat(&uri, &extras);
        if let Some(entry) = self.sessions.get_mut(&uri) {
            entry.renamed = Some(entry.state.title.clone()).filter(|title| !title.is_empty());
        }
        let message = p.initial_message.as_ref().map(to_value);
        self.enqueue(
            &uri,
            Job::Create {
                account: chat.account,
                resume: None,
                fork: chat.fork,
                config: chat.config,
                chat: Some(super::super::OpenChat { opened, message }),
            },
        );
        (uri, jobs)
    }

    /// Give an entry's first chat what its session's catalog shows of it.
    pub(super) fn dress_chat(&mut self, uri: &str, extras: &SessionExtras) {
        let provider = self.foreign_provider(uri);
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        if extras.archived {
            entry.state.status |= ahp_types::state::SessionStatus::IsArchived.0;
        }
        let Some(uri) = entry.state.default_chat.clone() else {
            return;
        };
        let Some(chat) = self.chats.get_mut(&uri) else {
            return;
        };
        chat.state.title.clone_from(&entry.state.title);
        chat.state.origin = extras
            .origin
            .clone()
            .and_then(|origin| serde_json::from_value(origin).ok());
        chat.state.movable = Some(entry.parent.is_some());
        chat.state.provider = provider;
        chat.state.working_directories = extras
            .own_directories
            .then(|| entry.state.working_directories.clone())
            .flatten()
            .or_else(|| Some(extras.chat_directories.clone()).filter(|own| !own.is_empty()));
        self.list_own(&uri);
        // What its agent stands for before it says so.
        let run = self.chats.get(&uri).map(|chat| chat.session.clone());
        self.sync_config(&run.unwrap_or_default());
    }

    /// Bring a chat's entry in its own agent's catalog up to date, telling
    /// nobody: its session is told once, when it is all done.
    fn list_own(&mut self, chat: &str) {
        let Some(own) = self.chats.get(chat) else {
            return;
        };
        let summary = serde_json::from_value(own.summary());
        if let Some(entry) = self.sessions.get_mut(&own.session)
            && let Some(listed) = entry.state.chats.iter_mut().find(|c| c.resource == chat)
            && let Ok(summary) = summary
        {
            *listed = summary;
        }
    }

    /// Send a new chat's first message, if its session is still there. Returns
    /// whether it is.
    pub(in crate::host) fn open_chat(&mut self, uri: &str, message: Option<Value>) -> bool {
        let Some(entry) = self.sessions.get(uri) else {
            return false;
        };
        let chat = entry.state.default_chat.clone().unwrap_or_default();
        if let Some(message) = message {
            self.leave_archive(&chat);
            self.commit_internal(
                &chat,
                action(json!({
                    "type": "chat/turnStarted",
                    "turnId": uuid::Uuid::new_v4().to_string(),
                    "startedAt": now(),
                    "message": message,
                })),
            );
        }
        true
    }

    // ── The session's catalog ──────────────────────────────────────────

    /// Repeat what changed in a chat's own entry in the session that lists it.
    pub(super) fn mirror(&mut self, uri: &str, parent: &str, action: &StateAction) {
        if let StateAction::SessionTitleChanged(change) = action {
            let chat = self.sessions[uri].state.default_chat.clone();
            let chat = chat.unwrap_or_default();
            if let Some(own) = self.chats.get_mut(&chat) {
                own.state.title.clone_from(&change.title);
            }
            self.sync_chat(&chat);
            return;
        }
        if self.sessions[uri].state.lifecycle != SessionLifecycle::Ready {
            return;
        }
        match action {
            StateAction::SessionReady(_) => self.list_chats(uri),
            StateAction::SessionChatAdded(_)
            | StateAction::SessionChatUpdated(_)
            | StateAction::SessionChatRemoved(_)
            | StateAction::SessionInputNeededSet(_)
            | StateAction::SessionInputNeededRemoved(_) => {
                self.commit_internal(parent, action.clone());
            }
            StateAction::SessionMetaChanged(_) => self.mirror_meta(uri, parent, false),
            _ => {}
        }
    }

    /// Show an entry's `_meta` under its chat in the session's own.
    fn mirror_meta(&mut self, uri: &str, parent: &str, gone: bool) {
        let (Some(entry), Some(session)) = (self.sessions.get(uri), self.sessions.get(parent))
        else {
            return;
        };
        let chat = entry.state.default_chat.clone().unwrap_or_default();
        let own = entry.state.meta.clone().unwrap_or_default();
        let mut meta = session.state.meta.clone().unwrap_or_default();
        let mut chats = match meta.remove(CHATS_KEY) {
            Some(Value::Object(chats)) => chats,
            _ => Map::new(),
        };
        if gone || own.is_empty() {
            chats.remove(&chat);
        } else {
            chats.insert(chat, Value::Object(own));
        }
        if !chats.is_empty() {
            meta.insert(CHATS_KEY.to_owned(), Value::Object(chats));
        }
        if session.state.meta.as_ref().unwrap_or(&Map::new()) == &meta {
            return;
        }
        self.commit_internal(
            parent,
            StateAction::SessionMetaChanged(ahp_types::actions::SessionMetaChangedAction {
                meta: Some(meta),
            }),
        );
    }

    /// Add an entry's chats, and what they wait for, to its session.
    pub(super) fn list_chats(&mut self, uri: &str) {
        let parent = self.shown_in(uri);
        if parent == uri || !self.sessions.contains_key(&parent) {
            return;
        }
        let state = &self.sessions[uri].state;
        let mut news: Vec<Value> = state
            .chats
            .iter()
            .map(|chat| json!({"type": "session/chatAdded", "summary": to_value(chat)}))
            .collect();
        news.extend(state.input_needed.iter().flatten().map(
            |request| json!({"type": "session/inputNeededSet", "request": to_value(request)}),
        ));
        for news in news {
            self.commit_internal(&parent, action(news));
        }
        self.mirror_meta(uri, &parent, false);
        self.keep_order(&parent);
    }

    /// Take an entry's chats out of the session that lists them.
    fn unlist_chats(&mut self, uri: &str) {
        let parent = self.shown_in(uri);
        if parent == uri || !self.sessions.contains_key(&parent) {
            return;
        }
        self.mirror_meta(uri, &parent, true);
        for chat in self.own_chats(uri) {
            self.sync_input_needed(&parent, &chat, Vec::new());
            let listed = &self.sessions[&parent].state.chats;
            if listed.iter().any(|entry| entry.resource == chat) {
                let removed = json!({"type": "session/chatRemoved", "chat": chat});
                self.commit_internal(&parent, action(removed));
            }
        }
        self.keep_order(&parent);
    }

    /// Keep which chats a session has, and in which order, for a restart. The
    /// first chat's URI too, since others can name it as their origin.
    fn keep_order(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let chats: Vec<String> = entry
            .state
            .chats
            .iter()
            .filter(|chat| chat.interactivity != Some(ChatInteractivity::ReadOnly))
            .map(|chat| chat.resource.clone())
            .collect();
        let known = &entry.extras.chats;
        if *known == chats || (known.is_empty() && chats.len() < 2) {
            return;
        }
        let first = entry.state.default_chat.clone();
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.extras.chats = chats;
            entry.extras.chat = first;
        }
        self.enqueue(uri, Job::PersistExtras(None));
    }

    /// Put a session's chats in the order of `wanted`; others follow.
    fn order_chats(&mut self, uri: &str, wanted: &[String]) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let have = entry.state.chats.iter().map(|chat| &chat.resource);
        let have: Vec<String> = have.cloned().collect();
        let mut next = have.clone();
        next.sort_by_key(|chat| {
            let place = wanted.iter().position(|wanted| wanted == chat);
            place.unwrap_or(usize::MAX)
        });
        if next != have {
            let news = json!({"type": "session/chatsReordered", "chats": next});
            self.commit_internal(uri, action(news));
        }
        self.keep_order(uri);
    }

    /// Have each stored chat name a session that is shown. A chat can name one
    /// that has itself moved since, when Labby stopped between two writes.
    pub(super) fn settle_parents(&self, records: &mut [(SessionRecord, SessionExtras)]) {
        let named: HashMap<String, String> = records
            .iter()
            .filter_map(|(record, extras)| {
                let uri = dispatchable::session_uri(record.id.as_str());
                Some((uri, extras.parent.clone()?))
            })
            .collect();
        for (_, extras) in records {
            // As many steps as there are names, so a circle ends.
            for _ in 0..named.len() {
                let Some(parent) = &extras.parent else { break };
                let held = self.sessions.get(parent).map(|entry| entry.parent.clone());
                let Some(above) = held.unwrap_or_else(|| named.get(parent).cloned()) else {
                    break;
                };
                extras.parent = Some(above);
            }
        }
    }

    /// Show the chats of sessions just read from the index, in their order.
    pub(super) fn list_restored(&mut self, restored: &[String]) {
        let orders: Vec<(String, Vec<String>)> = restored
            .iter()
            .filter_map(|uri| Some((uri.clone(), self.sessions.get(uri)?.extras.chats.clone())))
            .filter(|(_, chats)| !chats.is_empty())
            .collect();
        for uri in restored {
            self.sync_config(uri);
            self.list_chats(uri);
        }
        for (uri, chats) in orders {
            self.order_chats(&uri, &chats);
        }
    }

    // ── Settings ───────────────────────────────────────────────────────

    /// Show an agent's settings on its chats: the values each chat can change
    /// for itself, and the schema where the session's is another agent's.
    pub(super) fn sync_config(&mut self, uri: &str) {
        let foreign = self.foreign_provider(uri).is_some();
        let config = self.sessions.get(uri);
        let config = config.and_then(|entry| entry.state.config.clone());
        // Without a schema, clients take the session's for the chat's.
        let Some(config) = config.or_else(|| foreign.then(crate::map::config::empty)) else {
            return;
        };
        let values = own_values(&config);
        let schema = foreign.then(|| {
            let mut schema = config.schema.clone();
            let own = |property: &ahp_types::state::SessionConfigPropertySchema| {
                property.chat_mutable == Some(true)
            };
            schema.properties.retain(|_, property| own(property));
            schema
        });
        for chat in self.own_chats(uri) {
            let Some(own) = self.chats.get_mut(&chat) else {
                continue;
            };
            let have = own.state.config.as_ref();
            let changed = have.map_or(&Map::new(), |have| &have.values) != &values;
            if have.is_some() || schema.is_some() {
                // AHP has an action for a schema only when a chat moves.
                let have = own.state.config.get_or_insert_with(|| ChatConfigState {
                    schema: None,
                    values: Map::new(),
                });
                have.schema.clone_from(&schema);
            }
            if changed {
                let news = json!({"type": "chat/configChanged", "config": values, "replace": true});
                self.commit_internal(&chat, action(news));
            }
        }
    }

    /// A client changed a chat's settings: they are its agent's.
    pub(super) fn chat_config_changed(&mut self, chat: &str, change: &Map<String, Value>) {
        let Some(uri) = self.chats.get(chat).map(|own| own.session.clone()) else {
            return;
        };
        let news = action(json!({"type": "session/configChanged", "config": change}));
        if let Err(error) = self.commit(&uri, news, Source::Client, None, None) {
            tracing::warn!(
                surface = "agent_host",
                chat,
                error,
                "chat settings not passed on"
            );
        }
    }

    // ── Folders ────────────────────────────────────────────────────────

    /// The folders an entry's agent works in, the first one first: those its
    /// chat chose, or all of the session's.
    pub(in crate::host) fn agent_folders(&self, uri: &str) -> Vec<String> {
        let Some(entry) = self.sessions.get(uri) else {
            return Vec::new();
        };
        let chosen = &entry.extras.chat_directories;
        if chosen.is_empty() {
            return entry.state.working_directories.clone().unwrap_or_default();
        }
        chosen.clone()
    }

    /// Whether a client's action on a chat changes the folders its agent has.
    pub(super) fn changes_folders(&self, chat: &str, action: &StateAction) -> bool {
        let Some(own) = self.chats.get(chat) else {
            return false;
        };
        let folders = self.agent_folders(&own.session);
        match action {
            // The first folder a chat chooses is its only one.
            StateAction::ChatWorkingDirectorySet(_) if own.state.working_directories.is_none() => {
                folders.len() > 1
            }
            StateAction::ChatWorkingDirectorySet(set) => !folders.contains(&set.directory),
            StateAction::ChatWorkingDirectoryRemoved(gone) => {
                own.state.working_directories.is_some() && folders.contains(&gone.directory)
            }
            _ => false,
        }
    }

    /// A chat's folders changed: keep them, for its agent's next start.
    pub(super) fn keep_chosen_folders(&mut self, chat: &str) {
        let Some(own) = self.chats.get(chat) else {
            return;
        };
        // One that chose none has none to keep: it works in all of its session's.
        let Some(folders) = own.state.working_directories.clone() else {
            return;
        };
        let uri = own.session.clone();
        let Some(entry) = self.sessions.get_mut(&uri) else {
            return;
        };
        if entry.parent.is_some() {
            // An entry beside the session's own runs in the folders it lists.
            entry.extras.own_directories = true;
            entry.state.working_directories = Some(folders);
            self.enqueue(&uri, Job::Persist);
        } else {
            entry.extras.own_directories = false;
            entry.extras.chat_directories = folders;
        }
        self.enqueue(&uri, Job::PersistExtras(None));
    }

    /// Why a session must keep a folder, as a chat runs in it by its own choice,
    /// or cannot have another, as the agent of one of its chats takes no more.
    pub(super) fn folder_refusal(&self, uri: &str, action: &StateAction) -> Option<String> {
        let gone = match action {
            StateAction::SessionWorkingDirectorySet(_) => {
                let one_only = self.children(uri).into_iter().find_map(|child| {
                    self.reopen_of(&child, action)?;
                    let provider = &self.sessions[&child].state.provider;
                    let mut agents = self.root.agents.iter();
                    let agent = agents.find(|agent| agent.provider == *provider)?;
                    let can = agent.capabilities.as_ref();
                    can.is_none_or(|can| can.multiple_working_directories.is_none())
                        .then(|| provider.clone())
                });
                return one_only.map(|agent| {
                    format!("the {agent} agent of another chat works in one folder only, as far as this host knows; close or move that chat first")
                });
            }
            StateAction::SessionWorkingDirectoryRemoved(gone) => &gone.directory,
            StateAction::SessionWorkingDirectoryReplaced(gone) => &gone.directory,
            _ => return None,
        };
        let used = self.children(uri).into_iter().any(|child| {
            let child = &self.sessions[&child];
            let mut folders = child.state.working_directories.iter().flatten();
            child.extras.own_directories && folders.any(|folder| folder == gone)
        });
        used.then(|| "another chat works in this folder by its own choice; take it out of that chat, or move or close the chat, first".to_owned())
    }

    /// A client changed a session's folders: they are also those of its chats
    /// that chose none.
    pub(super) fn folders_changed(&mut self, uri: &str, change: &StateAction) {
        let own = match change {
            StateAction::SessionWorkingDirectorySet(set) => vec![("Set", &set.directory)],
            StateAction::SessionWorkingDirectoryRemoved(gone) => vec![("Removed", &gone.directory)],
            StateAction::SessionWorkingDirectoryReplaced(new) => {
                vec![("Set", &new.replacement), ("Removed", &new.directory)]
            }
            _ => return,
        };
        let entry = &self.sessions[uri];
        let first = entry.state.default_chat.clone();
        let chosen = entry.extras.chat_directories.clone();
        let mirrors = entry.extras.own_directories;
        if let Some(first) = first.filter(|_| mirrors || !chosen.is_empty()) {
            // A chat that moved out with folders of its own names them all, and
            // one that chose some of its session's loses those that go.
            let had = own.iter().any(|(_, folder)| chosen.contains(folder));
            for (kind, folder) in own.into_iter().filter(|_| mirrors || had) {
                let kind = format!("chat/workingDirectory{kind}");
                let news = json!({"type": kind, "directory": folder});
                self.commit_internal(&first, action(news));
            }
            if had {
                self.keep_chosen_folders(&first);
            }
        }
        for child in self.children(uri) {
            if self.sessions[&child].extras.own_directories {
                continue;
            }
            let reopen = self.reopen_of(&child, change);
            match self.commit(&child, change.clone(), Source::Client, None, None) {
                // Its agent takes them when it opens its session.
                Ok(_) => {
                    if let Some(reopen) = reopen {
                        self.reopen(&child, reopen);
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        surface = "agent_host",
                        session = child,
                        error,
                        "a chat's agent did not get its session's folder change"
                    );
                }
            }
        }
    }

    // ── moveChat ───────────────────────────────────────────────────────

    /// AHP `moveChat`. All is checked before anything changes, and no client
    /// sees a state in between, since nothing else has the lock. `folders` is
    /// where Labby makes folders for sessions without one. Returns also what
    /// says whether a restart will know.
    pub(in crate::host) fn move_chat(
        &mut self,
        conn: ConnId,
        p: &MoveChatParams,
        folders: Option<&Path>,
    ) -> Result<(String, oneshot::Receiver<bool>), RpcError> {
        let chat = &p.channel;
        if kind_of(chat) != Some(Kind::Chat) || self.visible_inc(conn, chat).is_none() {
            return Err(not_found(chat));
        }
        let own = &self.chats[chat];
        let uri = own.session.clone();
        let from = self.shown_in(&uri);
        if own.state.movable != Some(true) || from == uri {
            return Err(invalid(
                "this chat cannot be moved: it is its session's first chat or a subagent's",
            ));
        }
        if self.sessions[&from].deleting {
            return Err(being_deleted());
        }
        // Its session's own folder goes with that session.
        let made = session_id_of(&from)
            .zip(folders)
            .and_then(|(id, root)| super::super::server::workspace_of(root, &SessionId::new(id)));
        let made = made.map(|folder| dispatchable::file_uri(&folder));
        let runs_in = self.sessions[&uri].state.working_directories.iter();
        let tied = runs_in
            .flatten()
            .any(|folder| Some(folder) == made.as_ref());
        let (to, after) = match &p.destination {
            ChatMoveDestination::Session(to) => (to.session.clone(), to.after.clone()),
            ChatMoveDestination::NewSession(_) if tied => return Err(tied_to_folder()),
            ChatMoveDestination::NewSession(_) => {
                self.leave_for_new_session(&uri);
                let kept = self.save(&uri);
                return Ok((uri, kept));
            }
            ChatMoveDestination::Unknown(_) => return Err(invalid("unknown kind of destination")),
        };
        if kind_of(&to) != Some(Kind::Session) || self.visible_inc(conn, &to).is_none() {
            return Err(not_found(&to));
        }
        let target = &self.sessions[&to].state;
        if let Some(after) = &after
            && (after == chat || !target.chats.iter().any(|other| other.resource == *after))
        {
            return Err(invalid(format!(
                "after must be another chat of {to}: {after}"
            )));
        }
        if to != from {
            if target.lifecycle != SessionLifecycle::Ready {
                return Err(rpc_error(
                    rpc_codes::INVALID_REQUEST,
                    "the destination session is not ready",
                ));
            }
            if self.sessions[&to].deleting {
                return Err(being_deleted());
            }
            if tied {
                return Err(tied_to_folder());
            }
            let folders = target.working_directories.as_deref().unwrap_or_default();
            let own = self.sessions[&uri].state.working_directories.as_ref();
            if let Some(other) = own.into_iter().flatten().find(|dir| !folders.contains(dir)) {
                return Err(invalid(format!(
                    "the chat works in {other}, which is not a working directory of {to}"
                )));
            }
            self.change_session(&uri, &to);
        }
        let mut order: Vec<String> = self.sessions[&to]
            .state
            .chats
            .iter()
            .map(|other| other.resource.clone())
            .filter(|other| other != chat)
            .collect();
        let place = after
            .and_then(|after| order.iter().position(|other| *other == after))
            .map_or(0, |at| at + 1);
        order.insert(place, chat.clone());
        self.order_chats(&to, &order);
        if to != from {
            self.tell_moved(&uri, &to);
        }
        let kept = self.save(&uri);
        Ok((to, kept))
    }

    /// Keep an entry's extras. The receiver hears whether that worked.
    fn save(&mut self, uri: &str) -> oneshot::Receiver<bool> {
        let (kept, answer) = oneshot::channel();
        self.enqueue(uri, Job::PersistExtras(Some(kept)));
        answer
    }

    /// List an entry's chats in another session from now on.
    fn change_session(&mut self, uri: &str, to: &str) {
        self.unlist_chats(uri);
        let target = &self.sessions[to];
        let folders = target.state.working_directories.clone();
        let archived = target.extras.archived;
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        entry.parent = Some(to.to_owned());
        entry.extras.parent = Some(to.to_owned());
        // With no folders of its own it would now claim all of the session's.
        entry.extras.own_directories |= entry.state.working_directories != folders;
        let changed = entry.extras.archived != archived;
        self.relist(uri);
        self.list_chats(uri);
        if changed {
            let news = json!({"type": "session/isArchivedChanged", "isArchived": archived});
            self.commit_internal(uri, action(news));
        }
        self.lend_anew(uri);
    }

    /// An entry's chats are in another session now, whose clients lend other
    /// things. A call that waits for a client of the one before ends.
    fn lend_anew(&mut self, uri: &str) {
        let shown = self.sessions.get(&self.shown_in(uri));
        let clients = shown.into_iter().flat_map(|one| &one.state.active_clients);
        let here: Vec<String> = clients.map(|client| client.client_id.clone()).collect();
        let chats = self.own_chats(uri);
        self.end_client_calls(chats, |client| !here.iter().any(|one| one == client));
        self.enqueue(uri, Job::Lend);
    }

    /// Make an entry a session of its own, with the chat as its first.
    fn leave_for_new_session(&mut self, uri: &str) {
        self.unlist_chats(uri);
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        entry.parent = None;
        entry.extras.parent = None;
        let first = entry.state.default_chat.clone().unwrap_or_default();
        self.relist(uri);
        self.sync_changesets(uri, false);
        self.announce(uri);
        if let Some(owner) = self.sessions.get(uri).map(|entry| entry.owner.clone()) {
            self.publish_session_count(&owner);
        }
        self.commit_internal(
            &first,
            action(json!({"type": "chat/movableChanged", "movable": false})),
        );
        self.tell_moved(uri, uri);
        self.lend_anew(uri);
    }

    /// Have an entry's chats say what they are in the session they are in now.
    fn relist(&mut self, uri: &str) {
        let provider = self.foreign_provider(uri);
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let first = entry.state.default_chat.clone();
        let movable = entry.parent.is_some();
        let own_directories = entry.extras.own_directories;
        let folders = entry.state.working_directories.clone();
        for chat in self.own_chats(uri) {
            if let Some(own) = self.chats.get_mut(&chat) {
                own.state.provider.clone_from(&provider);
                if first.as_ref() == Some(&chat) {
                    own.state.movable = Some(movable);
                }
            }
            if first.as_ref() == Some(&chat) && own_directories {
                for folder in folders.iter().flatten() {
                    let own = json!({"type": "chat/workingDirectorySet", "directory": folder});
                    self.commit_internal(&chat, action(own));
                }
            }
            self.list_own(&chat);
        }
        self.sync_config(uri);
        self.enqueue(uri, Job::PersistExtras(None));
    }

    fn tell_moved(&mut self, uri: &str, to: &str) {
        for chat in self.own_chats(uri) {
            let own = &self.chats[&chat].state;
            let schema = own.config.as_ref().and_then(|config| config.schema.clone());
            let moved = StateAction::ChatMoved(ahp_types::actions::ChatMovedAction {
                session: to.to_owned(),
                provider: own.provider.clone(),
                schema,
            });
            self.commit_internal(&chat, moved);
            self.terminals_moved(&chat, to);
        }
    }

    // ── Removal ────────────────────────────────────────────────────────

    /// Close a session's first chat, and its subagents', with their agent. The
    /// session goes on with its other chats.
    pub(super) fn close_first(&mut self, uri: &str) {
        for chat in self.own_chats(uri) {
            self.drop_chat(&chat);
            self.sync_input_needed(uri, &chat, Vec::new());
            let removed = json!({"type": "session/chatRemoved", "chat": chat});
            self.commit_internal(uri, action(removed));
        }
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.extras.first_closed = true;
            entry.extras.replies.clear();
            entry.extras.waiting = crate::WaitingInput::default();
        }
        self.enqueue(uri, Job::PersistExtras(None));
        self.enqueue(uri, Job::Detach);
    }

    /// Remove an entry, and with a session all its chats. Each receiver hears
    /// whether one agent closed its session.
    pub(super) fn dispose(&mut self, uri: &str) -> Vec<oneshot::Receiver<Result<(), String>>> {
        let mut entries = vec![uri.to_owned()];
        entries.extend(self.children(uri));
        self.unlist_chats(uri);
        entries
            .iter()
            .map(|uri| {
                let (closed, answer) = oneshot::channel();
                let attached = self.sessions.get(uri).is_some_and(|s| s.attached);
                if attached {
                    self.stopping += 1;
                }
                self.disposals += 1;
                self.run_ended(uri, RunEnd::Cancelled);
                self.enqueue(uri, Job::Dispose { attached, closed });
                self.disposing.insert(uri.clone());
                self.remove_session(uri);
                answer
            })
            .collect()
    }
}

/// The key in a session's `_meta` for what the agents of its other chats say.
const CHATS_KEY: &str = "chats";

fn no_turn(turn: &str) -> RpcError {
    invalid(format!("the source chat has no turn {turn:?}"))
}

pub(super) fn being_deleted() -> RpcError {
    rpc_error(ahp_codes::CONFLICT, "the session is being deleted")
}

fn tied_to_folder() -> RpcError {
    invalid(
        "the chat works in the folder Labby made for its session, which is deleted with that session, so it cannot leave it",
    )
}
