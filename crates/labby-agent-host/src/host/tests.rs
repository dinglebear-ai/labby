//! Protocol tests against stand-in store, provider and accounts.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ahp_types::actions::StateAction;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{Connection, Dispatcher, Host, Limits, MapContext, Mapper};
use crate::mcp_token::McpTokens;
use crate::summary::notices;
use crate::{
    AccountId, AccountLaunch, AccountResolver, Looked, McpEndpoint, OwnerId, ProviderEvent,
    ProviderKind, ProviderRuntime, Result, SecretValue, SessionExtras, SessionId, SessionRecord,
    SessionStore, StartSession, StartedSession, StoredSession,
};

#[derive(Default, Clone)]
struct Store(
    Arc<Mutex<HashMap<SessionId, SessionRecord>>>,
    Arc<Mutex<HashMap<SessionId, SessionExtras>>>,
    /// Refuse writes to the index.
    Arc<std::sync::atomic::AtomicBool>,
    /// Refuse to read it or to remove a session from it.
    Arc<std::sync::atomic::AtomicBool>,
    /// While set, each removal waits for a permit first, and each listing once
    /// it has read.
    Arc<Mutex<Option<Arc<tokio::sync::Semaphore>>>>,
    /// The agent sessions that only read.
    Arc<Mutex<std::collections::HashSet<String>>>,
    /// Whose the agent sessions were that no session has any more.
    Arc<Mutex<HashMap<(ProviderKind, String), OwnerId>>>,
);

impl Store {
    fn let_go(&self, was: Option<SessionRecord>, now: Option<&str>) {
        let let_go = was.and_then(|was| Some((was.provider, was.provider_session_id?, was.owner)));
        if let Some((provider, id, owner)) = let_go
            && now != Some(&id)
        {
            self.6.lock().unwrap().insert((provider, id), owner);
        }
    }
    async fn pass_gate(&self) {
        let gate = self.4.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("gate open").forget();
        }
    }
}

impl SessionStore for Store {
    async fn put_session(&self, record: &SessionRecord) -> Result<()> {
        if self.2.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("index unwritable").into());
        }
        if record.read_only {
            let id = record.provider_session_id.clone();
            self.5.lock().unwrap().extend(id);
        }
        let was = self
            .0
            .lock()
            .unwrap()
            .insert(record.id.clone(), record.clone());
        self.let_go(was, record.provider_session_id.as_deref());
        Ok(())
    }
    async fn only_reads(&self, id: &str) -> Result<bool> {
        Ok(self.5.lock().unwrap().contains(id))
    }
    async fn get_session(&self, id: &SessionId) -> Result<Option<SessionRecord>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    async fn list_sessions(&self, owner: &OwnerId) -> Result<Vec<SessionRecord>> {
        if self.3.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("disk I/O error").into());
        }
        let all: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        self.pass_gate().await;
        Ok(all.into_iter().filter(|r| &r.owner == owner).collect())
    }
    async fn delete_session(&self, id: &SessionId) -> Result<()> {
        if self.3.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("disk I/O error").into());
        }
        self.pass_gate().await;
        let was = self.0.lock().unwrap().remove(id);
        self.let_go(was, None);
        self.1.lock().unwrap().remove(id);
        Ok(())
    }
    async fn put_extras(&self, id: &SessionId, extras: &SessionExtras) -> Result<()> {
        if self.2.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("index unwritable").into());
        }
        self.1.lock().unwrap().insert(id.clone(), extras.clone());
        Ok(())
    }
    async fn get_extras(&self, id: &SessionId) -> Result<SessionExtras> {
        Ok(self.1.lock().unwrap().get(id).cloned().unwrap_or_default())
    }
    async fn add_sessions(
        &self,
        sessions: Vec<(SessionRecord, SessionExtras)>,
    ) -> Result<std::collections::HashSet<SessionId>> {
        self.pass_gate().await;
        let mut added = std::collections::HashSet::new();
        for (record, extras) in sessions {
            let id = record.provider_session_id.as_deref().unwrap();
            let held = self.find_by_provider_session(record.provider, id).await?;
            let former = self.former_owner(record.provider, id).await?;
            if held.is_none() && former.is_none_or(|owner| owner == record.owner) {
                added.insert(record.id.clone());
                self.put_extras(&record.id, &extras).await?;
                self.put_session(&record).await?;
            }
        }
        Ok(added)
    }
    async fn former_owner(&self, provider: ProviderKind, id: &str) -> Result<Option<OwnerId>> {
        let key = (provider, id.to_owned());
        Ok(self.6.lock().unwrap().get(&key).cloned())
    }
    async fn find_by_provider_session(
        &self,
        provider: ProviderKind,
        id: &str,
    ) -> Result<Option<SessionRecord>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .values()
            .find(|r| r.provider == provider && r.provider_session_id.as_deref() == Some(id))
            .cloned())
    }
}

/// Wait until the stored extras are as `wanted` says.
async fn keeps_extras(store: &Store, id: &str, wanted: impl Fn(&SessionExtras) -> bool) {
    let id = SessionId::new(id);
    for _ in 0..200 {
        if store.1.lock().unwrap().get(&id).is_some_and(&wanted) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(store.1.lock().unwrap().get(&id).is_some_and(&wanted));
}

impl Store {
    /// As if the session had a message, and so a history.
    fn had_a_message(&self, id: &str) {
        let mut extras = self.1.lock().unwrap();
        extras.entry(SessionId::new(id)).or_default().unprompted = false;
    }
}

#[derive(Default, Clone)]
struct Provider(Arc<Mutex<Vec<String>>>, Arc<StartControl>);

impl Provider {
    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    /// Hold every start and delete until the returned semaphore gets permits.
    fn hold_starts(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.1.gate.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }

    async fn pass_gate(&self) {
        let gate = self.1.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("gate open").forget();
        }
    }

    /// Fail the next start that resumes agent session ID.
    fn fail_next_resume(&self, id: &str) {
        self.1.fail_once.lock().unwrap().insert(id.to_owned());
    }

    /// Fail the next start.
    fn fail_next_start(&self) {
        self.1
            .fail_start
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Lets a test hold starts open, or fail one resume once.
#[derive(Default)]
struct StartControl {
    /// Agent sessions in the agent's archive, which it does not open.
    archived: Mutex<std::collections::HashSet<String>>,
    /// While set, each start, read and delete waits for a permit.
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// While set, each close waits for a permit.
    close_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// Agent sessions whose next start or delete fails.
    fail_once: Mutex<std::collections::HashSet<String>>,
    /// Agent sessions that a process outside the host has open.
    held: Mutex<std::collections::HashSet<String>>,
    /// Sessions whose agent does not answer a close.
    stuck: Mutex<Vec<SessionId>>,
    /// The next start fails.
    fail_start: std::sync::atomic::AtomicBool,
    /// This provider's agents take no fork.
    no_fork: Mutex<Option<ProviderKind>>,
    /// The chats the agents have on the machine, last used first.
    stored: Mutex<Vec<crate::provider::StoredChat>>,
    /// No agent has run yet, so nobody knows what it offers.
    offers_unknown: std::sync::atomic::AtomicBool,
    /// Where the agents keep their sessions.
    history: Mutex<Option<std::path::PathBuf>>,
    /// What the agent of an account says of new sessions; without one, a look
    /// fails.
    looks: Mutex<HashMap<String, Looked>>,
    /// While set, each look waits for a permit.
    look_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// The name and version of the agent that runs sessions.
    agent: Mutex<Option<Value>>,
}

impl ProviderRuntime for Provider {
    /// A page ends with the number of the next chat.
    async fn stored_chats(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        query: crate::provider::StoredChatQuery<'_>,
    ) -> Result<crate::provider::StoredChats> {
        use crate::provider::{StoredChatQuery, StoredChats};
        let account = &account.account_id;
        self.0
            .lock()
            .unwrap()
            .push(format!("list {} {account}", provider.as_str()));
        let stored = self.1.stored.lock().unwrap().clone();
        Ok(match query {
            StoredChatQuery::Ids(ids) => StoredChats {
                chats: (stored.into_iter())
                    .filter(|chat| ids.contains(&chat.id))
                    .collect(),
                next_cursor: None,
            },
            StoredChatQuery::Page { cursor, limit } => {
                let from = cursor.map_or(0, |cursor| cursor.parse().unwrap());
                let to = (from + limit).min(stored.len());
                StoredChats {
                    chats: stored[from..to].to_vec(),
                    next_cursor: (to < stored.len()).then(|| to.to_string()),
                }
            }
        })
    }
    fn retire_login(&self, id: &SessionId) {
        self.0.lock().unwrap().push(format!("retire {id}"));
    }
    async fn start(&self, request: StartSession) -> Result<StartedSession> {
        self.0.lock().unwrap().push(format!(
            "start {} {} {:?} {}",
            request.session_id,
            request.cwd.display(),
            request.resume,
            request.account.account_id
        ));
        for (name, value) in &request.account.env {
            let given = format!("env {} {name}={}", request.session_id, value.expose());
            self.0.lock().unwrap().push(given);
        }
        for server in &request.mcp_servers {
            self.0.lock().unwrap().push(format!(
                "mcp {} {} {}",
                request.session_id, server.name, server.url
            ));
        }
        if !request.extras.is_empty() {
            self.0.lock().unwrap().push(format!(
                "extras {} {} servers, prompt {}",
                request.session_id,
                request.extras.mcp_servers.len(),
                request.extras.system_prompt.is_some()
            ));
        }
        if let Some(prompt) = &request.extras.system_prompt
            && prompt.to_string().contains("mcp__")
        {
            let told = format!("told {} {prompt}", request.session_id);
            self.0.lock().unwrap().push(told);
        }
        if !request.extras.agent_options.is_empty() {
            let options = Value::Object(request.extras.agent_options.clone());
            self.0
                .lock()
                .unwrap()
                .push(format!("options {} {options}", request.session_id));
        }
        if let Some(fork) = &request.fork {
            let (session, from) = (&request.session_id, &fork.provider_session_id);
            let instructed = request.extras.instructions_delivered;
            self.0
                .lock()
                .unwrap()
                .push(format!("fork {session} of {from}, instructed {instructed}"));
            if let Some(cursor) = &fork.cursor_id {
                self.0.lock().unwrap().push(format!("cursor {cursor}"));
            }
        }
        if let Some(context) = &request.extras.context {
            self.0.lock().unwrap().push(format!("context {context}"));
        }
        self.pass_gate().await;
        if self
            .1
            .fail_start
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(crate::AgentHostError::Provider("adapter refused".into()));
        }
        if let Some(resume) = &request.resume
            && self.1.fail_once.lock().unwrap().remove(resume)
        {
            return Err(crate::AgentHostError::Provider("adapter refused".into()));
        }
        if let Some(resume) = &request.resume
            && self.1.held.lock().unwrap().contains(resume)
        {
            return Err(crate::AgentHostError::HeldElsewhere);
        }
        if let Some(resume) = &request.resume
            && self.1.archived.lock().unwrap().contains(resume)
        {
            let unknown = json!({"code": -32002, "message": "Session not found"});
            return Err(crate::AgentHostError::Provider(unknown.to_string()));
        }
        // A resumed agent session keeps its id, as the adapters do.
        let new = if self.1.history.lock().unwrap().is_some() {
            // With files of its own, under an id as they have.
            request.session_id.to_string()
        } else {
            format!("acp-{}", request.session_id)
        };
        let own = request.fork.as_ref();
        let own = own.is_some_and(|fork| fork.provider_session_id == new);
        Ok(StartedSession {
            provider_session_id: match request.resume.clone() {
                Some(resumed) => resumed,
                None if own => format!("{new}-copy"),
                None => new,
            },
            result: modes_result(&request.session_id, &request.cwd),
            reopens: !request.session_id.as_str().starts_with("once"),
            takes_directories: true,
            takes_client_tools: true,
            mcp_servers: (request.mcp_servers.iter().map(|server| server.name.clone()))
                .chain(
                    (request.extras.mcp_servers.iter())
                        .map(|one| one["name"].as_str().unwrap().to_owned()),
                )
                .collect(),
        })
    }
    async fn request(&self, _: &SessionId, _: &str, _: Value) -> Result<Value> {
        Ok(Value::Null)
    }
    async fn notify(&self, _: &SessionId, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
    async fn respond(
        &self,
        _: &SessionId,
        _: Value,
        _: std::result::Result<Value, Value>,
    ) -> Result<()> {
        Ok(())
    }
    fn history(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
    ) -> Option<crate::AgentHistory> {
        let root = self.1.history.lock().unwrap().clone()?;
        let home = account.env.get(crate::accounts::CODEX_HOME_ENV);
        let root = home.map_or(root, |home| home.expose().into());
        match provider {
            ProviderKind::Claude => Some(crate::AgentHistory::Claude(root)),
            ProviderKind::Codex => Some(crate::AgentHistory::Codex(root)),
            ProviderKind::Custom(_) => None,
        }
    }
    async fn close(&self, session_id: &SessionId) -> Result<()> {
        self.0.lock().unwrap().push(format!("close {session_id}"));
        let gate = self.1.close_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("gate open").forget();
        }
        // An adapter that takes a while to stop, as a real one can.
        if session_id.as_str().starts_with("slow") {
            tokio::time::sleep(Duration::from_millis(300)).await;
            self.0.lock().unwrap().push(format!("closed {session_id}"));
        }
        let stuck = self.1.stuck.lock().unwrap().contains(session_id);
        if stuck || session_id.as_str().starts_with("stuck") {
            return Err(crate::AgentHostError::Provider("no answer".into()));
        }
        Ok(())
    }
    async fn replay(&self, session: StoredSession<'_>, _: &SessionId, _: &OwnerId) -> Result<bool> {
        if self.1.held.lock().unwrap().contains(session.id) {
            return Err(crate::AgentHostError::HeldElsewhere);
        }
        let id = session.id;
        // An older adapter cannot do it.
        let reads = self.1.archived.lock().unwrap().contains(id)
            || (!id.starts_with("old") && self.1.stored.lock().unwrap().iter().any(|c| c.id == id));
        if reads {
            self.0.lock().unwrap().push(format!("read {id}"));
            self.pass_gate().await;
        }
        Ok(reads)
    }
    async fn unarchive(&self, session: StoredSession<'_>) -> Result<bool> {
        self.0
            .lock()
            .unwrap()
            .push(format!("unarchive {}", session.id));
        Ok(self.1.archived.lock().unwrap().remove(session.id))
    }
    async fn is_held_elsewhere(&self, session_id: &SessionId) -> bool {
        let held = self.1.held.lock().unwrap();
        held.contains(&format!("acp-{session_id}"))
    }
    async fn close_archived(&self, session_id: &SessionId) -> Result<bool> {
        self.close(session_id).await?;
        let known = session_id.as_str().starts_with("live");
        if known {
            self.0
                .lock()
                .unwrap()
                .push(format!("archived live {session_id}"));
        }
        Ok(known)
    }
    fn forget(&self, session_id: &SessionId) {
        self.0.lock().unwrap().push(format!("forget {session_id}"));
    }
    async fn set_title(
        &self,
        StoredSession { account, id, .. }: StoredSession<'_>,
        title: &str,
    ) -> Result<Option<String>> {
        let account = &account.account_id;
        self.0
            .lock()
            .unwrap()
            .push(format!("title {id} {title} {account}"));
        if id.starts_with("acp-slow") {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.0.lock().unwrap().push(format!("stored {id} {title}"));
        Ok(Some(title.to_owned()))
    }
    async fn look(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        folder: &std::path::Path,
    ) -> Result<Looked> {
        assert!(folder.is_dir());
        let id = account.account_id.to_string();
        let called = format!("look {} {id}", provider.as_str());
        self.0.lock().unwrap().push(called);
        let gate = self.1.look_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("gate open").forget();
        }
        self.0.lock().unwrap().push(format!("looked {id}"));
        let said = self.1.looks.lock().unwrap().get(&id).cloned();
        said.ok_or_else(|| crate::AgentHostError::Provider("adapter refused".into()))
    }
    fn agent_of(&self, _: &SessionId) -> Option<Value> {
        self.1.agent.lock().unwrap().clone()
    }
    fn cannot_fork(&self, provider: ProviderKind) -> bool {
        *self.1.no_fork.lock().unwrap() == Some(provider)
    }
    fn knows_offers(&self, _: ProviderKind) -> bool {
        !self
            .1
            .offers_unknown
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn delete_session(&self, session: StoredSession<'_>) -> Result<bool> {
        self.0
            .lock()
            .unwrap()
            .push(format!("delete {}", session.id));
        if !session.options.is_empty() {
            let options = Value::Object(session.options.clone());
            self.0
                .lock()
                .unwrap()
                .push(format!("deleted with {options}"));
        }
        self.pass_gate().await;
        if self.1.fail_once.lock().unwrap().remove(session.id) {
            return Err(crate::AgentHostError::Provider("in use".into()));
        }
        Ok(true)
    }
    async fn set_archived(
        &self,
        StoredSession { account, id, .. }: StoredSession<'_>,
        archived: bool,
    ) -> Result<bool> {
        let account = &account.account_id;
        self.0
            .lock()
            .unwrap()
            .push(format!("archive {id} {archived} {account}"));
        // An agent that takes a while, as one that must be started does.
        if id.starts_with("acp-slow") {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if self.1.fail_once.lock().unwrap().remove(id) {
            return Err(crate::AgentHostError::Provider("no such session".into()));
        }
        // As Codex does with the session's file.
        if let Some(home) = self.1.history.lock().unwrap().clone() {
            let folders = ["archived_sessions", "sessions/2026/12/24"].map(|at| home.join(at));
            let (from, to) = if archived { (1, 0) } else { (0, 1) };
            for file in std::fs::read_dir(&folders[from]).into_iter().flatten() {
                let name = file.unwrap().file_name();
                if name.to_string_lossy().contains(id) {
                    std::fs::create_dir_all(&folders[to]).unwrap();
                    std::fs::rename(folders[from].join(&name), folders[to].join(&name)).unwrap();
                }
            }
        }
        Ok(true)
    }
}

struct Accounts;

impl AccountResolver for Accounts {
    async fn session_config(
        &self,
        _: &OwnerId,
        provider: ProviderKind,
    ) -> Result<Option<ahp_types::state::SessionConfigPropertySchema>> {
        if provider == ProviderKind::Codex {
            return Ok(None);
        }
        Ok(Some(
            serde_json::from_value(json!({
                "type": "string", "title": "Account", "default": "personal",
                "enum": ["personal", "work"], "sessionMutable": false,
            }))
            .unwrap(),
        ))
    }

    async fn resolve(
        &self,
        _: &OwnerId,
        _: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Result<AccountLaunch> {
        if requested.is_some_and(|account| account.as_str() == "gone") {
            return Err(crate::AgentHostError::NotFound("the account".into()));
        }
        Ok(AccountLaunch {
            account_id: requested
                .cloned()
                .unwrap_or_else(|| AccountId::new("default")),
            env: Default::default(),
        })
    }
}

/// Records the actions it sees and completes every turn at once, but the turn
/// of a message `"hold"` or `"keep going"`, which goes on, and of `"fail"`,
/// which fails.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<String>>>);

impl<P: ProviderRuntime> Mapper<P> for Recorder {
    async fn client_action(&self, context: MapContext<'_, P>, channel: &str, action: &StateAction) {
        let kind = super::dispatchable::type_of(action);
        self.0.lock().unwrap().push(kind);
        let turn = match action {
            StateAction::ChatTurnStarted(start) => Some(&start.message.text),
            _ => None,
        };
        // As a mapper whose agent still answers a stop or a change.
        if turn.is_some_and(|text| text.starts_with("wait\n")) {
            return;
        }
        if turn.is_some() {
            let uri = context.dispatcher.session_uri(context.session);
            context.dispatcher.prompted(&uri);
        }
        if let StateAction::ChatTurnStarted(start) = action
            && !["hold", "keep going"].contains(&start.message.text.as_str())
            // With an event behind it.
            && !start.message.text.starts_with("hold\n")
        {
            let mut done = json!({
                "type": "chat/turnComplete", "turnId": start.turn_id, "duration": 1,
            });
            // What it says between two uses of a tool.
            if let Some(says) = start.message.text.strip_prefix("say ") {
                let said = says.lines().next().unwrap_or_default();
                let part = json!({"type": "chat/responsePart", "turnId": start.turn_id,
                    "part": {"kind": "markdown", "id": "p1", "content": said}});
                let part = serde_json::from_value(part).unwrap();
                context.dispatcher.dispatch(channel, part).unwrap();
            }
            if start.message.text == "fail" {
                done["type"] = json!("chat/error");
                done["part"] = json!({"kind": "error", "resumable": true,
                    "error": {"errorType": "providerError", "message": "out of credit"}});
            }
            let done = serde_json::from_value(done).unwrap();
            context.dispatcher.dispatch(channel, done).unwrap();
        }
    }
    async fn provider_event(&self, _: MapContext<'_, P>, event: ProviderEvent) {
        self.0.lock().unwrap().push(format!("event {event:?}"));
    }
    async fn caught_up(&self, _: &SessionId) -> bool {
        self.0.lock().unwrap().push("caught up".to_owned());
        true
    }
    fn confirmed(&self, _: &SessionId) -> serde_json::Map<String, Value> {
        serde_json::Map::new()
    }
    fn is_working(&self, _: &SessionId) -> bool {
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "working")
    }
}

type TestHost = Host<Store, Provider, Accounts, Recorder>;

fn host(limits: Limits) -> (TestHost, Store, Provider, Recorder) {
    let (store, provider, recorder) = (Store::default(), Provider::default(), Recorder::default());
    let host = Host::new(
        limits,
        store.clone(),
        provider.clone(),
        Accounts,
        recorder.clone(),
    );
    (host, store, provider, recorder)
}

struct Client {
    conn: Connection,
    next_id: i64,
    seen: Vec<Value>,
    /// How long to wait for each message.
    patience: Duration,
}

impl Client {
    fn new(host: &TestHost, owner: &str) -> Self {
        Self {
            conn: host.connect(OwnerId::new(owner)),
            next_id: 0,
            seen: Vec::new(),
            patience: Duration::from_secs(5),
        }
    }

    async fn send(&self, message: Value) {
        self.conn.inbound.send(message.to_string()).await.unwrap();
    }

    async fn next(&mut self) -> Value {
        let text = tokio::time::timeout(self.patience, self.conn.outbound.recv())
            .await
            .expect("message in time")
            .expect("connection open");
        let value: Value = serde_json::from_str(&text).unwrap();
        self.seen.push(value.clone());
        value
    }

    /// Send a request and return its response, keeping notifications seen
    /// on the way.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let message = self.next().await;
            if message["id"] == id {
                return message;
            }
        }
    }

    /// Wait for a notification matching `pred`.
    async fn wait(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        if let Some(found) = self.seen.iter().find(|m| pred(m)).cloned() {
            return found;
        }
        loop {
            let message = self.next().await;
            if pred(&message) {
                return message;
            }
        }
    }

    async fn initialize(&mut self, client_id: &str) -> Value {
        self.call(
            "initialize",
            json!({
                "channel": "ahp-root://",
                "protocolVersions": ["1.1.0"],
                "clientId": client_id,
                "initialSubscriptions": ["ahp-root://"],
            }),
        )
        .await
    }

    async fn dispatch(&self, channel: &str, seq: i64, action: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "dispatchAction",
            "params": {"channel": channel, "clientSeq": seq, "action": action},
        }))
        .await;
    }
}

/// What a client that got `snapshot` of `uri` holds after the actions it was
/// sent since message AT, in the official client's own words.
fn followed(client: &Client, at: usize, uri: &str, snapshot: &Value) -> Value {
    fn run<T: serde::Serialize + serde::de::DeserializeOwned>(
        snapshot: &Value,
        actions: Vec<StateAction>,
        apply: impl Fn(&mut T, &StateAction) -> ahp::reducers::ReduceOutcome,
    ) -> Value {
        let mut state: T = serde_json::from_value(snapshot["state"].clone()).unwrap();
        for action in actions {
            apply(&mut state, &action);
        }
        serde_json::to_value(state).unwrap()
    }
    let actions = client.seen[at..]
        .iter()
        .filter(|m| m["method"] == "action" && m["params"]["channel"] == uri)
        .filter(|m| m["params"]["serverSeq"].as_u64() > snapshot["fromSeq"].as_u64())
        .filter(|m| m["params"]["rejectionReason"].is_null())
        .map(|m| serde_json::from_value(m["params"]["action"].clone()).unwrap())
        .collect();
    if uri.starts_with("ahp-chat:") {
        run(snapshot, actions, ahp::reducers::apply_action_to_chat)
    } else {
        run(snapshot, actions, ahp::reducers::apply_action_to_session)
    }
}

/// Fails unless a client that followed `uri` holds what a new one is given.
async fn in_step(client: &mut Client, at: usize, uri: &str, snapshot: &Value) {
    let now = client.call("subscribe", json!({"channel": uri})).await;
    let mut now = now["result"]["snapshot"]["state"].clone();
    let mut had = followed(client, at, uri, snapshot);
    for state in [&mut now, &mut had] {
        // Each side writes down when it heard of a change.
        state.as_object_mut().unwrap().remove("modifiedAt");
        for chat in state["chats"].as_array_mut().into_iter().flatten() {
            chat.as_object_mut().unwrap().remove("modifiedAt");
        }
    }
    assert_eq!(had, now, "{uri}");
}

fn action_of(message: &Value, kind: &str) -> bool {
    message["method"] == "action" && message["params"]["action"]["type"] == kind
}

fn turn(id: &str) -> Value {
    json!({
        "type": "chat/turnStarted",
        "turnId": id,
        "startedAt": "2026-12-19T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}},
    })
}

async fn ready_session(client: &mut Client, uri: &str) -> String {
    let created = client
        .call(
            "createSession",
            json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"]}),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    client.wait(|m| m["method"] == "root/sessionAdded").await;
    let snapshot = client.call("subscribe", json!({"channel": uri})).await;
    let state = &snapshot["result"]["snapshot"]["state"];
    if state["lifecycle"] != "ready" {
        // Another session can have become so before.
        let ready = |m: &Value| action_of(m, "session/ready") && m["params"]["channel"] == uri;
        client.wait(ready).await;
    }
    state["defaultChat"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn session_lifecycle_reaches_the_mapper() {
    let (host, store, provider, recorder) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    let init = alice.initialize("c1").await;
    assert_eq!(init["result"]["protocolVersion"], "1.1.0");
    assert_eq!(init["result"]["snapshots"][0]["resource"], "ahp-root://");

    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    assert_eq!(provider.calls(), vec!["start s1 /tmp/work None default"]);
    let stored = store
        .0
        .lock()
        .unwrap()
        .get(&SessionId::new("s1"))
        .cloned()
        .unwrap();
    assert_eq!(stored.provider_session_id.as_deref(), Some("acp-s1"));

    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 1, turn("t1")).await;
    let echoed = alice.wait(|m| action_of(m, "chat/turnStarted")).await;
    assert_eq!(echoed["params"]["origin"]["clientSeq"], 1);
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert!(
        recorder
            .0
            .lock()
            .unwrap()
            .contains(&"chat/turnStarted".to_owned())
    );

    // A resend of the same action is recognised, not applied twice.
    alice.dispatch(&chat, 1, turn("t1")).await;
    let duplicate = alice
        .wait(|m| {
            m["params"]["rejectionReason"]
                .as_str()
                .is_some_and(|r| r.contains("duplicate"))
        })
        .await;
    assert_eq!(duplicate["params"]["channel"], chat);

    // A server-only action is rejected.
    alice
        .dispatch(
            &chat,
            2,
            json!({"type": "chat/turnComplete", "turnId": "t1", "duration": 1}),
        )
        .await;
    alice
        .wait(|m| {
            m["params"]["rejectionReason"]
                .as_str()
                .is_some_and(|r| r.contains("not client-dispatchable"))
        })
        .await;

    let disposed = alice
        .call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    assert!(disposed.get("error").is_none());
    alice.wait(|m| m["method"] == "root/sessionRemoved").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(provider.calls().contains(&"close s1".to_owned()));
    assert!(provider.calls().contains(&"forget s1".to_owned()));
    assert!(store.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn another_owner_cannot_see_or_touch_a_session() {
    let (host, _, _, recorder) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;

    let mut bob = Client::new(&host, "bob");
    let init = bob.initialize("c1").await;
    assert!(init.get("result").is_some());
    let list = bob
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(list["result"]["items"], json!([]));
    let sub = bob
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    assert!(sub.get("error").is_some());
    let sub = bob.call("subscribe", json!({"channel": chat})).await;
    assert!(sub.get("error").is_some());
    let dispose = bob
        .call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    assert_eq!(
        dispose["error"]["code"],
        ahp_types::errors::ahp_error_codes::SESSION_NOT_FOUND
    );
    bob.dispatch(&chat, 1, turn("t1")).await;
    // Bob's action is ignored: Alice's listing is unchanged and the mapper saw nothing.
    let list = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(list["result"]["items"].as_array().unwrap().len(), 1);
    assert!(recorder.0.lock().unwrap().is_empty());
    assert!(!bob.seen.iter().any(|m| m["method"] == "root/sessionAdded"));
}

#[tokio::test]
async fn reconnect_replays_what_the_client_missed() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    let init = alice.initialize("c1").await;
    let seen = init["result"]["serverSeq"].as_i64().unwrap();
    let _chat = ready_session(&mut alice, "ahp-session:/s1").await;
    // Something the client then misses while away.
    alice
        .dispatch(
            "ahp-session:/s1",
            1,
            json!({"type": "session/titleChanged", "title": "Away"}),
        )
        .await;
    alice.wait(|m| action_of(m, "session/titleChanged")).await;
    drop(alice);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let mut again = Client::new(&host, "alice");
    let replay = again
        .call(
            "reconnect",
            json!({
                "channel": "ahp-root://",
                "clientId": "c1",
                "lastSeenServerSeq": seen,
                "subscriptions": ["ahp-root://", "ahp-session:/s1"],
            }),
        )
        .await;
    assert_eq!(replay["result"]["type"], "replay", "{replay}");
    assert_ne!(replay["result"]["actions"], json!([]));

    // Another owner using the same clientId gets no replay of Alice's channels.
    let mut bob = Client::new(&host, "bob");
    let snapshot = bob
        .call(
            "reconnect",
            json!({
                "channel": "ahp-root://",
                "clientId": "c1",
                "lastSeenServerSeq": seen,
                "subscriptions": ["ahp-session:/s1"],
            }),
        )
        .await;
    assert_eq!(snapshot["result"]["type"], "snapshot");
    assert_eq!(snapshot["result"]["snapshots"], json!([]));
}

#[tokio::test]
async fn stored_sessions_are_restored_and_resumed() {
    let (host, store, provider, _) = host(Limits::default());
    let now = jiff::Timestamp::now();
    store.0.lock().unwrap().insert(
        SessionId::new("old"),
        SessionRecord {
            id: SessionId::new("old"),
            owner: OwnerId::new("alice"),
            provider: ProviderKind::Codex,
            account: Some(AccountId::new("work")),
            provider_session_id: Some("acp-old".into()),
            working_directories: vec!["/srv/repo".into()],
            title: Some("Earlier".into()),
            created_at: now,
            updated_at: now,
            read_only: false,
        },
    );
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let list = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let item = &list["result"]["items"][0];
    assert_eq!(item["title"], "Earlier");
    assert_eq!(item["provider"], "codex");
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/old"}))
        .await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"]
        .as_str()
        .unwrap()
        .to_owned();
    // Following the session alone starts nothing. Opening its chat runs the
    // agent for as long as reading the history takes.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(provider.calls(), Vec::<String>::new());
    alice.call("subscribe", json!({"channel": chat})).await;
    let start = r#"start old /srv/repo Some("acp-old") work"#;
    provider_saw(&provider, "close old").await;
    assert_eq!(provider.calls(), [start, "close old"]);
    // It is read once, and it is no change to the session.
    alice.call("subscribe", json!({"channel": chat})).await;
    eventually_stored(&store, "old", now).await;
    assert_eq!(provider.calls(), [start, "close old"]);
    alice.dispatch(&chat, 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert_eq!(provider.calls(), [start, "close old", start]);
    assert!(store.0.lock().unwrap()[&SessionId::new("old")].updated_at > now);
}

/// Wait until the index says session ID last changed at `at`, and check that it
/// stays so.
async fn eventually_stored(store: &Store, id: &str, at: jiff::Timestamp) {
    let stored = || store.0.lock().unwrap()[&SessionId::new(id)].updated_at;
    for _ in 0..200 {
        if stored() == at {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(stored(), at);
}

/// A host that restarted, and the chat of its one session, which ran before.
async fn restarted_with_a_chat(id: &str) -> (TestHost, Provider, Client, String) {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let session = format!("ahp-session:/{id}");
    ready_session(&mut alice, &session).await;
    store.had_a_message(id);
    let host = Host::new(
        Limits::default(),
        store,
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    provider.0.lock().unwrap().clear();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c2").await;
    let snapshot = alice.call("subscribe", json!({"channel": session})).await;
    let chat = &snapshot["result"]["snapshot"]["state"]["defaultChat"];
    let chat = chat.as_str().unwrap().to_owned();
    (host, provider, alice, chat)
}

#[tokio::test]
async fn a_message_sent_while_history_loads_goes_out_after_it() {
    let (_host, provider, mut alice, chat) = restarted_with_a_chat("s1").await;
    let gate = provider.hold_starts();
    alice.call("subscribe", json!({"channel": chat})).await;
    provider_saw(&provider, r#"start s1 /tmp/work Some("acp-s1") default"#).await;
    alice.dispatch(&chat, 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnStarted")).await;
    gate.add_permits(5);
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    let mut calls = provider.calls();
    calls.retain(|call| !call.starts_with("extras"));
    let start = r#"start s1 /tmp/work Some("acp-s1") default"#;
    assert_eq!(calls, [start, "close s1", start]);
}

/// What the agent starts by itself while it is being stopped has nobody left to
/// end it.
#[tokio::test]
async fn work_the_agent_starts_while_it_stops_ends_with_it() {
    let (host, provider, mut alice, chat) = restarted_with_a_chat("slow1").await;
    alice.call("subscribe", json!({"channel": chat})).await;
    provider_saw(&provider, "close slow1").await;
    let dispatcher = host.dispatcher();
    // A title it gives then is no change to a chat someone only looks at.
    let row = || {
        let core = dispatcher.lock();
        let record = core.sessions["ahp-session:/slow1"].record.clone();
        record.unwrap()
    };
    let before = row().updated_at;
    let titled = json!({"type": "session/titleChanged", "title": "Late"});
    dispatcher
        .dispatch(
            "ahp-session:/slow1",
            serde_json::from_value(titled).unwrap(),
        )
        .unwrap();
    assert_eq!(row().updated_at, before);
    let mut own = turn("own");
    own["message"]["origin"]["kind"] = json!("agent");
    dispatcher
        .dispatch(&chat, serde_json::from_value(own).unwrap())
        .unwrap();
    let work = json!({"type": "chat/backgroundWorkSet", "work": {
        "kind": "subagent", "id": "sub-1", "label": "Slow", "startedAt": "2026-12-22T00:00:00Z",
    }});
    dispatcher
        .dispatch(&chat, serde_json::from_value(work).unwrap())
        .unwrap();
    assert!(dispatcher.chat_state(&chat).unwrap().active_turn.is_some());
    provider_saw(&provider, "closed slow1").await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    let shown = dispatcher.chat_state(&chat).unwrap();
    assert!(shown.background_work.iter().flatten().next().is_none());
}

/// A client that joins while the agent still starts follows its settings with
/// the actions AHP has, as one that joins later is told them.
#[tokio::test]
async fn a_client_that_joins_a_starting_session_learns_its_settings() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes1").await;
    let gate = provider.hold_starts();
    let uri = "ahp-session:/modes2";
    let create =
        json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", create).await;
    let joined = alice.call("subscribe", json!({"channel": uri})).await;
    let snapshot = joined["result"]["snapshot"].clone();
    assert_eq!(snapshot["state"]["lifecycle"], "creating");
    assert_eq!(snapshot["state"]["config"]["values"], json!({}));
    let at = alice.seen.len();
    let mode = json!({"type": "session/configChanged", "config": {"mode": "code"}});
    alice.dispatch(uri, 1, mode).await;
    let refused = alice
        .wait(|m| m["params"]["rejectionReason"].is_string())
        .await;
    assert_eq!(refused["params"]["rejectionReason"], "session is not ready");
    // Nor through its first chat, whose settings are the session's.
    let chat = snapshot["state"]["defaultChat"].as_str().unwrap();
    let mode = json!({"type": "chat/configChanged", "config": {"mode": "code"}});
    alice.dispatch(chat, 2, mode).await;
    let refused = alice
        .wait(|m| m["params"]["channel"] == chat && m["params"]["rejectionReason"].is_string())
        .await;
    assert_eq!(refused["params"]["rejectionReason"], "session is not ready");
    gate.add_permits(5);
    alice
        .wait(|m| action_of(m, "session/ready") && m["params"]["channel"] == uri)
        .await;
    let config = &followed(&alice, at, uri, &snapshot)["config"];
    assert_eq!(config["values"]["mode"], "ask");
    assert!(config["schema"]["properties"]["mode"]["enum"].is_array());
    in_step(&mut alice, at, uri, &snapshot).await;

    // One that never started has no agent to change.
    provider.fail_next_start();
    let uri = "ahp-session:/modes3";
    let create =
        json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", create).await;
    alice.call("subscribe", json!({"channel": uri})).await;
    let dispatcher = host.dispatcher();
    while dispatcher.session_state(uri).unwrap().lifecycle
        != ahp_types::state::SessionLifecycle::Failed
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mode = json!({"type": "session/configChanged", "config": {"mode": "code"}});
    alice.dispatch(uri, 3, mode).await;
    let refused = alice
        .wait(|m| m["params"]["channel"] == uri && m["params"]["rejectionReason"].is_string())
        .await;
    assert_eq!(refused["params"]["rejectionReason"], "session is not ready");
}

/// What an agent says of its settings and subagents while its history is read
/// is not what the session goes on with, and no news in it.
#[tokio::test]
async fn reading_a_chat_keeps_its_settings_and_its_place_in_the_list() {
    let (host, provider, mut alice, chat) = restarted_with_a_chat("modes1").await;
    let session = "ahp-session:/modes1";
    let dispatcher = host.dispatcher();
    let mode = || {
        let config = dispatcher.session_state(session).unwrap().config.unwrap();
        config.values["mode"].clone()
    };
    assert_eq!(mode(), "ask");
    let listed = json!({"channel": "ahp-root://"});
    let before = alice.call("listSessions", listed.clone()).await;
    let gate = provider.hold_starts();
    alice.call("subscribe", json!({"channel": chat})).await;
    let changed = json!({"type": "session/configChanged", "config": {"mode": "code"}});
    dispatcher
        .dispatch(session, serde_json::from_value(changed).unwrap())
        .unwrap();
    assert_eq!(mode(), "code");
    let shown = crate::host::WorkerChat {
        title: "Earlier".to_owned(),
        origin: None,
        working_directories: None,
        cancellable: false,
    };
    dispatcher.set_worker_chat(session, "ahp-chat:/sub-1", shown, true);
    gate.add_permits(5);
    // The recorder's agent has no history, and the client hears so.
    let told = alice
        .wait(|m| {
            action_of(m, "session/metaChanged")
                && m["params"]["action"]["_meta"]["acp"]["method"] == "session/load"
        })
        .await;
    let why = &told["params"]["action"]["_meta"]["acp"]["error"];
    assert_eq!(why, "the agent gave no earlier messages");
    assert_eq!(mode(), "ask");
    let after = alice.call("listSessions", listed).await;
    let changed_at = |list: &Value| list["result"]["items"][0]["modifiedAt"].clone();
    assert!(changed_at(&before).is_string());
    assert_eq!(changed_at(&after), changed_at(&before));
}

/// Another message of the agent does not keep the last failure in the notices.
#[tokio::test]
async fn reading_a_chat_again_takes_back_that_it_could_not_be_read() {
    let (host, provider, mut alice, chat) = restarted_with_a_chat("s1").await;
    let unread = |m: &Value| {
        let meta = m["params"]["action"]["_meta"].as_object();
        meta.is_some_and(notices::unread)
    };
    provider.fail_next_resume("acp-s1");
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.wait(unread).await;
    let words = json!({"method": "made/up", "params": {"message": "Words"}});
    let dispatcher = host.dispatcher();
    dispatcher.pass_through("ahp-session:/s1", words).unwrap();
    let _gate = provider.hold_starts();
    alice.call("subscribe", json!({"channel": chat})).await;
    let told = alice
        .wait(|m| m.to_string().contains("Words") && !unread(m))
        .await;
    let meta = &told["params"]["action"]["_meta"];
    assert_eq!(meta["acp"]["method"], "made/up");
    assert_eq!(meta["labby"]["notices"][0]["text"], "made/up: Words");
}

/// A name a client gives meanwhile is a change to the chat, and keeps its time.
#[tokio::test]
async fn a_chat_renamed_while_it_is_read_keeps_the_time_of_that() {
    let (host, provider, mut alice, chat) = restarted_with_a_chat("s1").await;
    let dispatcher = host.dispatcher();
    let changed_at = || {
        let core = dispatcher.lock();
        let record = core.sessions["ahp-session:/s1"].record.as_ref();
        record.unwrap().updated_at
    };
    let before = changed_at();
    let gate = provider.hold_starts();
    alice.call("subscribe", json!({"channel": chat})).await;
    provider_saw(&provider, r#"start s1 /tmp/work Some("acp-s1") default"#).await;
    let named = json!({"type": "session/titleChanged", "title": "Mine"});
    alice.dispatch("ahp-session:/s1", 1, named).await;
    alice
        .wait(|m| action_of(m, "session/titleChanged") && m["params"]["origin"]["clientSeq"] == 1)
        .await;
    let renamed = changed_at();
    assert!(renamed > before);
    gate.add_permits(5);
    provider_saw(&provider, "close s1").await;
    assert_eq!(changed_at(), renamed);
}

/// A setting a client changes meanwhile does not jump back once it is read.
#[tokio::test]
async fn a_setting_changed_while_a_chat_is_read_stays_changed() {
    let (host, provider, mut alice, chat) = restarted_with_a_chat("modes1").await;
    let session = "ahp-session:/modes1";
    let gate = provider.hold_starts();
    alice.call("subscribe", json!({"channel": session})).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    for _ in 0..200 {
        let core = host.dispatcher();
        if core.lock().sessions[session].kept_settings.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let changed = json!({"type": "session/configChanged", "config": {"mode": "code"}});
    alice.dispatch(session, 1, changed).await;
    gate.add_permits(5);
    alice
        .wait(|m| {
            action_of(m, "session/metaChanged")
                && m["params"]["action"]["_meta"]["acp"]["method"] == "session/load"
        })
        .await;
    let shown = alice
        .seen
        .iter()
        .filter(|m| action_of(m, "session/configChanged"))
        .map(|m| m["params"]["action"]["config"]["mode"].clone())
        .collect::<Vec<_>>();
    assert!(
        !shown.is_empty() && shown.iter().all(|mode| mode == "code"),
        "{shown:?}"
    );
}

/// A client that comes back is not sent a new snapshot, and still sees a chat
/// that could not be read before.
#[tokio::test]
async fn reconnecting_to_an_unread_chat_reads_it() {
    let (host, provider, mut alice, chat) = restarted_with_a_chat("s1").await;
    provider.fail_next_resume("acp-s1");
    alice.call("subscribe", json!({"channel": chat})).await;
    let failed = |m: &Value| {
        action_of(m, "session/metaChanged")
            && m["params"]["action"]["_meta"]["acp"]["method"] == "session/load"
    };
    let told = alice.wait(failed).await;
    let seen = told["params"]["serverSeq"].as_i64().unwrap();
    drop(alice);
    tokio::time::sleep(Duration::from_millis(20)).await;
    provider.0.lock().unwrap().clear();
    let mut again = Client::new(&host, "alice");
    let replay = again
        .call(
            "reconnect",
            json!({
                "channel": "ahp-root://",
                "clientId": "c2",
                "lastSeenServerSeq": seen,
                "subscriptions": [chat],
            }),
        )
        .await;
    assert_eq!(replay["result"]["type"], "replay", "{replay}");
    provider_saw(&provider, "close s1").await;
}

#[tokio::test]
async fn opening_many_chats_leaves_room_for_a_message() {
    let store = Store::default();
    let now = jiff::Timestamp::now();
    let ids = ["r1", "r2", "r3", "r4", "r5"];
    for id in ids {
        let record = SessionRecord {
            id: SessionId::new(id),
            owner: OwnerId::new("alice"),
            provider: ProviderKind::Claude,
            account: None,
            provider_session_id: Some(format!("acp-{id}")),
            working_directories: vec!["/srv/repo".into()],
            title: None,
            created_at: now,
            updated_at: now,
            read_only: false,
        };
        store.0.lock().unwrap().insert(SessionId::new(id), record);
    }
    let limits = Limits {
        max_running_sessions: 3,
        ..Limits::default()
    };
    let provider = Provider::default();
    let host = Host::new(
        limits,
        store,
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let gate = provider.hold_starts();
    let mut chats = Vec::new();
    for id in ids {
        let channel = format!("ahp-session:/{id}");
        let snapshot = alice.call("subscribe", json!({"channel": channel})).await;
        let chat = &snapshot["result"]["snapshot"]["state"]["defaultChat"];
        let chat = chat.as_str().unwrap().to_owned();
        // Twice, as two windows do: it is read once.
        for _ in 0..2 {
            alice.call("subscribe", json!({"channel": chat})).await;
        }
        chats.push(chat);
    }
    let starts = || {
        let calls = provider.calls();
        calls
            .iter()
            .filter(|call| call.starts_with("start"))
            .count()
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(starts(), 2, "{:?}", provider.calls());
    // Its history waits for a permit; its message does not.
    alice.dispatch(&chats[4], 1, turn("t1")).await;
    provider_saw(&provider, r#"start r5 /srv/repo Some("acp-r5") default"#).await;
    gate.add_permits(20);
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    for id in &ids[..4] {
        provider_saw(&provider, &format!("close {id}")).await;
    }
    assert_eq!(starts(), 5, "{:?}", provider.calls());
}

#[tokio::test]
async fn history_that_does_not_load_says_why_and_is_asked_for_again() {
    let (_host, provider, mut alice, chat) = restarted_with_a_chat("s1").await;
    provider.fail_next_resume("acp-s1");
    alice.call("subscribe", json!({"channel": chat})).await;
    alice
        .wait(|m| {
            let text = m.to_string();
            text.contains("session/load") && text.contains("adapter refused")
        })
        .await;
    assert!(!provider.calls().contains(&"close s1".to_owned()));
    alice.call("subscribe", json!({"channel": chat})).await;
    provider_saw(&provider, "close s1").await;
}

#[tokio::test]
async fn restored_sessions_sort_by_their_last_change() {
    let (host, store, _, _) = host(Limits::default());
    let created = "2026-12-01T00:00:00Z".parse::<jiff::Timestamp>().unwrap();
    for (id, updated) in [
        ("busy", "2026-12-18T00:00:00Z"),
        ("quiet", "2026-12-05T00:00:00Z"),
    ] {
        // "quiet" was created later but changed earlier.
        let created_at = if id == "quiet" {
            "2026-12-04T00:00:00Z".parse().unwrap()
        } else {
            created
        };
        store.0.lock().unwrap().insert(
            SessionId::new(id),
            SessionRecord {
                id: SessionId::new(id),
                owner: OwnerId::new("alice"),
                provider: ProviderKind::Claude,
                account: None,
                provider_session_id: Some(format!("acp-{id}")),
                working_directories: vec!["/srv/repo".into()],
                title: None,
                created_at,
                updated_at: updated.parse().unwrap(),
                read_only: false,
            },
        );
    }
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let list = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let items = list["result"]["items"].as_array().unwrap();
    assert_eq!(items[0]["resource"], "ahp-session:/busy");
    assert_eq!(items[0]["modifiedAt"], "2026-12-18T00:00:00Z");
    assert_eq!(items[0]["createdAt"], "2026-12-01T00:00:00Z");
    assert_eq!(items[1]["resource"], "ahp-session:/quiet");
}

#[tokio::test]
async fn running_sessions_are_capped() {
    let limits = Limits {
        max_running_sessions: 1,
        ..Limits::default()
    };
    let (host, _, _, _) = host(limits);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s2", "provider": "claude", "workingDirectories": ["file:///tmp"]}),
        )
        .await;
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s2"}))
        .await;
    let state = snapshot["result"]["snapshot"]["state"].clone();
    let error = if state["lifecycle"] == "failed" {
        state["creationError"].clone()
    } else {
        alice.wait(|m| action_of(m, "session/creationFailed")).await["params"]["action"]["error"]
            .clone()
    };
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("limit"), "{message}");
}

#[tokio::test]
async fn idle_adapters_are_reaped_and_resumed() {
    let limits = Limits {
        idle_timeout: Duration::ZERO,
        reap_interval: Duration::from_millis(20),
        ..Limits::default()
    };
    let (host, _, provider, _) = host(limits);
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    alice
        .send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": "ahp-session:/s1"}}))
        .await;
    for _ in 0..100 {
        if provider.calls().contains(&"close s1".to_owned()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        provider.calls().contains(&"close s1".to_owned()),
        "{:?}",
        provider.calls()
    );
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert_eq!(
        provider.calls().last().unwrap(),
        r#"start s1 /tmp/work Some("acp-s1") default"#
    );
}

/// The fake agent of a session named `once…` can neither load nor resume it.
#[tokio::test]
async fn an_agent_that_cannot_reopen_a_session_is_not_stopped_for_being_idle() {
    let limits = Limits {
        idle_timeout: Duration::ZERO,
        reap_interval: Duration::from_millis(20),
        ..Limits::default()
    };
    let (host, _, provider, _) = host(limits);
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    for session in ["ahp-session:/once1", "ahp-session:/s1"] {
        ready_session(&mut alice, session).await;
        alice
            .send(
                json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": session}}),
            )
            .await;
    }
    // The other session, unwatched after it, is stopped.
    for _ in 0..200 {
        if provider.calls().contains(&"close s1".to_owned()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let calls = provider.calls();
    assert!(calls.contains(&"close s1".to_owned()), "{calls:?}");
    assert!(!calls.contains(&"close once1".to_owned()), "{calls:?}");
}

/// An agent whose session has modes, for the config tests.
fn modes_result(session_id: &SessionId, cwd: &std::path::Path) -> Value {
    if session_id.as_str().starts_with("modes") || cwd.ends_with("modes") {
        json!({"modes": {"currentModeId": "ask", "availableModes": [
            {"id": "ask", "name": "Ask"}, {"id": "code", "name": "Code"},
        ]}})
    } else {
        Value::Null
    }
}

#[tokio::test]
async fn a_config_change_restarts_a_reaped_agent() {
    let limits = Limits {
        idle_timeout: Duration::ZERO,
        reap_interval: Duration::from_millis(20),
        ..Limits::default()
    };
    let (host, _, provider, _) = host(limits);
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes1").await;
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/modes1"}))
        .await;
    assert_eq!(
        snapshot["result"]["snapshot"]["state"]["config"]["values"]["mode"], "ask",
        "{snapshot}"
    );
    alice
        .send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": "ahp-session:/modes1"}}))
        .await;
    let starts = |provider: &Provider| {
        provider
            .calls()
            .iter()
            .filter(|call| call.starts_with("start modes1"))
            .count()
    };
    for _ in 0..100 {
        if provider.calls().contains(&"close modes1".to_owned()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(provider.calls().contains(&"close modes1".to_owned()));
    alice
        .call("subscribe", json!({"channel": "ahp-session:/modes1"}))
        .await;
    alice
        .dispatch(
            "ahp-session:/modes1",
            1,
            json!({"type": "session/configChanged", "config": {"mode": "code"}}),
        )
        .await;
    for _ in 0..100 {
        if starts(&provider) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(starts(&provider), 2, "{:?}", provider.calls());
}

#[tokio::test]
async fn a_config_change_whose_agent_cannot_restart_says_why_and_reaches_the_mapper() {
    let limits = Limits {
        idle_timeout: Duration::ZERO,
        reap_interval: Duration::from_millis(20),
        ..Limits::default()
    };
    let (host, _, provider, recorder) = host(limits);
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes2").await;
    alice
        .send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": "ahp-session:/modes2"}}))
        .await;
    for _ in 0..100 {
        if provider.calls().contains(&"close modes2".to_owned()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    provider.fail_next_resume("acp-modes2");
    alice
        .call("subscribe", json!({"channel": "ahp-session:/modes2"}))
        .await;
    alice
        .dispatch(
            "ahp-session:/modes2",
            1,
            json!({"type": "session/configChanged", "config": {"mode": "code"}}),
        )
        .await;
    // The mapper gets the change, and with no agent it refuses it.
    let refused = alice
        .wait(|m| {
            action_of(m, "session/metaChanged")
                && m["params"]["action"]["_meta"]["acp"]["method"] == "session/configChanged"
        })
        .await;
    assert!(
        refused["params"]["action"]["_meta"]["acp"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("refused")),
        "{refused}"
    );
    for _ in 0..100 {
        if recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|kind| kind == "session/configChanged")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|kind| kind == "session/configChanged"),
        "{:?}",
        recorder.0.lock().unwrap()
    );
}

#[tokio::test]
async fn provider_events_reach_the_mapper_and_exits_end_turns() {
    let (host, _, _, recorder) = host(Limits::default());
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    events
        .send(ProviderEvent::Exited {
            session_id: SessionId::new("s1"),
            reason: "killed".into(),
        })
        .await
        .unwrap();
    let exited = |recorder: &Recorder| {
        recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.starts_with("event Exited"))
    };
    for _ in 0..100 {
        if exited(&recorder) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(exited(&recorder), "the mapper never saw the exit");
}

#[tokio::test]
async fn an_agent_started_while_the_last_one_is_reported_gone_is_stopped() {
    let (host, _, provider, _) = host(Limits::default());
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes3").await;
    let exits = || {
        let core = host.dispatcher();
        let core = core.lock();
        core.sessions["ahp-session:/modes3"].exits
    };
    let calls = |what: &str| {
        let calls = provider.0.lock().unwrap();
        calls.iter().filter(|call| call.starts_with(what)).count()
    };
    let gate = provider.hold_starts();
    for exit in 1..=2 {
        let exited = ProviderEvent::Exited {
            session_id: SessionId::new("modes3"),
            reason: "killed".into(),
        };
        events.send(exited).await.unwrap();
        for _ in 0..100 {
            if exits() == exit {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(exits(), exit);
        if exit == 1 {
            alice
                .dispatch(
                    "ahp-session:/modes3",
                    1,
                    json!({"type": "session/configChanged", "config": {"mode": "code"}}),
                )
                .await;
            for _ in 0..100 {
                if calls("start modes3") == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(calls("start modes3"), 2);
        }
    }
    gate.add_permits(1);
    for _ in 0..100 {
        if calls("close modes3") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(calls("close modes3"), 1);
}

#[tokio::test]
async fn commands_before_initialize_are_refused() {
    let (host, _, _, _) = host(Limits::default());
    let mut client = Client::new(&host, "alice");
    let early = client
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(
        early["error"]["code"],
        ahp_types::errors::json_rpc_error_codes::INVALID_REQUEST
    );
    let bad = client
        .call(
            "initialize",
            json!({"channel": "ahp-root://", "protocolVersions": ["9.0.0"], "clientId": "c"}),
        )
        .await;
    assert_eq!(
        bad["error"]["code"],
        ahp_types::errors::ahp_error_codes::UNSUPPORTED_PROTOCOL_VERSION
    );
}

#[tokio::test]
async fn accepted_title_changes_reach_the_index() {
    let (host, store, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    alice
        .dispatch(
            "ahp-session:/s1",
            1,
            json!({"type": "session/titleChanged", "title": "Fix the build"}),
        )
        .await;
    alice.wait(|m| action_of(m, "session/titleChanged")).await;
    let stored = || {
        store
            .0
            .lock()
            .unwrap()
            .get(&SessionId::new("s1"))
            .and_then(|r| r.title.clone())
    };
    for _ in 0..100 {
        if stored().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(stored().as_deref(), Some("Fix the build"));
}

#[tokio::test]
async fn a_disposed_id_is_reserved_until_its_cleanup_ends() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    alice
        .send(json!({"jsonrpc": "2.0", "id": 90, "method": "disposeSession", "params": {"channel": "ahp-session:/s1"}}))
        .await;
    alice
        .send(json!({"jsonrpc": "2.0", "id": 91, "method": "createSession", "params": {"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp"]}}))
        .await;
    let again = alice.wait(|m| m["id"] == 91).await;
    let code = again["error"]["code"].as_i64();
    // Either the old cleanup already finished, or the id is still reserved.
    assert!(
        code.is_none()
            || code
                == Some(i64::from(
                    ahp_types::errors::ahp_error_codes::SESSION_ALREADY_EXISTS
                )),
        "{again}"
    );
}

#[tokio::test]
async fn escaped_working_directories_reach_the_adapter_decoded() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/my%20work"]}),
        )
        .await;
    alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    for _ in 0..100 {
        if !provider.calls().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(provider.calls(), vec!["start s1 /tmp/my work None default"]);
}

async fn first_start(provider: &Provider) -> Vec<String> {
    for _ in 0..100 {
        if !provider.calls().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    provider.calls()
}

/// A client on another machine has no folder of the host's to send, so a
/// session that names none runs in its own private folder under the host's
/// workspaces, and the client is told which.
#[tokio::test]
async fn a_session_with_no_working_directory_runs_in_its_own_folder() {
    let root = tempfile::tempdir().unwrap();
    let (host, _, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    // "s1" in hex.
    let folder = root.path().join("7331");
    assert_eq!(
        first_start(&provider).await,
        vec![format!("start s1 {} None default", folder.display())]
    );
    assert!(folder.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}

/// A disposed session's folder goes with it, so a later session that reuses
/// the id, for any owner, starts empty.
#[tokio::test]
async fn disposing_a_session_removes_its_own_folder() {
    let root = tempfile::tempdir().unwrap();
    let (host, _, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    first_start(&provider).await;
    let folder = root.path().join("7331");
    std::fs::write(folder.join("notes.txt"), "alice's").unwrap();
    let disposed = alice
        .call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    assert!(disposed.get("error").is_none());
    alice.wait(|m| m["method"] == "root/sessionRemoved").await;
    for _ in 0..100 {
        if !folder.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!folder.exists());
}

#[tokio::test]
async fn a_session_with_no_working_directory_is_refused_without_workspaces() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(provider.calls().is_empty(), "{:?}", provider.calls());
}

/// The folder name is the id in hex, so `..` stays inside the workspaces and
/// ids that differ only in case get their own folders on a case-insensitive
/// filesystem.
#[tokio::test]
async fn session_folders_are_named_by_the_id_in_hex() {
    let root = tempfile::tempdir().unwrap();
    let (host, _, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().join("ws"));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    for channel in ["ahp-session:/..", "ahp-session:/Ab", "ahp-session:/ab"] {
        alice.call("subscribe", json!({"channel": channel})).await;
        alice
            .call(
                "createSession",
                json!({"channel": channel, "provider": "claude"}),
            )
            .await;
    }
    for _ in 0..100 {
        if provider.calls().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ws = root.path().join("ws");
    let mut calls = provider.calls();
    calls.sort();
    assert_eq!(
        calls,
        vec![
            format!("start .. {} None default", ws.join("2e2e").display()),
            format!("start Ab {} None default", ws.join("4162").display()),
            format!("start ab {} None default", ws.join("6162").display()),
        ]
    );
}

/// A new session never inherits files an earlier session with its id left,
/// for example when removing them on disposal failed.
#[tokio::test]
async fn a_new_session_discards_a_folder_left_behind() {
    let root = tempfile::tempdir().unwrap();
    let left = root.path().join("7331");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("notes.txt"), "someone else's").unwrap();
    let (host, _, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    first_start(&provider).await;
    assert!(left.is_dir());
    assert!(!left.join("notes.txt").exists());
}

/// What a session with no folder of its own runs in is the same after a Labby
/// restart, files included, also when its agent then fails to start.
#[tokio::test]
async fn a_session_keeps_its_own_folder_across_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let (first, store, provider, _) = host(Limits::default());
    first.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let notes = root.path().join("7331").join("notes.txt");
    std::fs::write(&notes, "work").unwrap();
    first.dispatcher().prompted("ahp-session:/s1");
    keeps_extras(&store, "s1", |extras| !extras.unprompted).await;

    let restarted = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    restarted.set_session_workspaces(root.path().to_path_buf());
    let mut again = Client::new(&restarted, "alice");
    again.initialize("c2").await;
    let snapshot = again
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"]
        .as_str()
        .unwrap()
        .to_owned();
    again.call("subscribe", json!({"channel": chat})).await;
    provider_saw(&provider, "close s1").await;
    provider.fail_next_resume("acp-s1");
    again.dispatch(&chat, 1, turn("t1")).await;
    again.wait(|m| action_of(m, "chat/error")).await;
    assert!(notes.exists());
    // Nor does an index that cannot record the resume.
    store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    again.dispatch(&chat, 2, turn("t2")).await;
    again.wait(|m| action_of(m, "chat/error")).await;
    assert!(notes.exists());
    store.2.store(false, std::sync::atomic::Ordering::SeqCst);
    again.dispatch(&chat, 3, turn("t3")).await;
    again.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert!(notes.exists());
    let folder = notes.parent().unwrap().display();
    assert_eq!(
        provider.calls().last(),
        Some(&format!(r#"start s1 {folder} Some("acp-s1") default"#))
    );
}

/// A session that fails to start has no index row, so nothing would remove its
/// folder later: the failed start does.
#[tokio::test]
async fn a_failed_start_removes_the_folder_it_made() {
    let root = tempfile::tempdir().unwrap();
    let (host, store, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    provider.fail_next_resume("gone");
    let refused = json!({"acp": {"sessionId": "gone"}});
    // The agent refuses the first; the index cannot record the second.
    for (channel, meta) in [("ahp-session:/s1", refused), ("ahp-session:/s2", json!({}))] {
        alice
            .call(
                "createSession",
                json!({"channel": channel, "provider": "claude", "_meta": meta}),
            )
            .await;
        assert!(!wait_ready(&mut alice, channel).await);
        store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

/// An agent can nest folders without end; deleting them must not end Labby.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_session_folder_nested_very_deep_is_deleted() {
    let root = tempfile::tempdir().unwrap();
    let (host, ..) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let folder = root.path().join("7331");
    let mut dir =
        cap_std::fs::Dir::open_ambient_dir(&folder, cap_std::ambient_authority()).unwrap();
    for _ in 0..20_000 {
        dir.create_dir("d").unwrap();
        dir = dir.open_dir("d").unwrap();
    }
    drop(dir);
    let gone = json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"wait": true}}});
    alice.call("disposeSession", gone).await;
    let gone = emptied(root.path()).await;
    // Not left to the temporary folder's own cleanup, which recurses.
    std::process::Command::new("rm")
        .args(["-rf", "--"])
        .arg(root.path())
        .status()
        .unwrap();
    assert!(gone, "the folder is still there");
}

/// Whether nothing is left in `folder` in time.
async fn emptied(folder: &std::path::Path) -> bool {
    for _ in 0..1000 {
        if std::fs::read_dir(folder).unwrap().count() == 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// What a session still had running can keep its folder from being deleted at
/// first. A closed folder stands in for that here.
#[cfg(unix)]
#[tokio::test]
async fn a_session_folder_that_could_not_be_deleted_is_tried_again() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().unwrap();
    let (host, ..) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let folder = root.path().join("7331");
    let closed = folder.join("closed");
    std::fs::create_dir(&closed).unwrap();
    std::fs::write(closed.join("file"), "kept").unwrap();
    let mode = |bits| std::fs::Permissions::from_mode(bits);
    std::fs::set_permissions(&closed, mode(0o500)).unwrap();
    let gone = json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"wait": true}}});
    alice.call("disposeSession", gone).await;
    while folder.exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    // No folder is closed to root, whose first try has deleted it.
    if let Some(aside) = std::fs::read_dir(root.path()).unwrap().next() {
        let closed = aside.unwrap().path().join("closed");
        std::fs::set_permissions(&closed, mode(0o700)).unwrap();
    }
    assert!(emptied(root.path()).await);
}

/// A link put in place of a session's folder goes, and what it names stays.
#[cfg(unix)]
#[tokio::test]
async fn a_link_in_place_of_a_session_folder_is_not_followed() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let kept = outside.path().join("keep.txt");
    std::fs::write(&kept, "x").unwrap();
    let folder = root.path().join("7331");
    std::os::unix::fs::symlink(outside.path(), &folder).unwrap();
    let (host, _, _, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    assert!(!folder.symlink_metadata().unwrap().is_symlink());
    std::fs::remove_dir(&folder).unwrap();
    std::os::unix::fs::symlink(outside.path(), &folder).unwrap();
    alice
        .call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    for _ in 0..100 {
        if folder.symlink_metadata().is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(folder.symlink_metadata().is_err());
    assert!(kept.exists());
}

#[tokio::test]
async fn a_stored_id_of_another_owner_cannot_be_taken() {
    let (host, store, _, _) = host(Limits::default());
    let now = jiff::Timestamp::now();
    store.0.lock().unwrap().insert(
        SessionId::new("taken"),
        SessionRecord {
            id: SessionId::new("taken"),
            owner: OwnerId::new("bob"),
            provider: ProviderKind::Claude,
            account: None,
            provider_session_id: None,
            working_directories: vec!["/srv".into()],
            title: None,
            created_at: now,
            updated_at: now,
            read_only: false,
        },
    );
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let created = alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/taken", "provider": "claude", "workingDirectories": ["file:///tmp"]}),
        )
        .await;
    assert_eq!(
        created["error"]["code"],
        ahp_types::errors::ahp_error_codes::SESSION_ALREADY_EXISTS
    );
    assert_eq!(
        store.0.lock().unwrap()[&SessionId::new("taken")].owner,
        OwnerId::new("bob")
    );
}

/// The AHP project's shared version-negotiation cases (downloaded by
/// `ahp_fixtures::ahp_test_cases`), sent to the host as `initialize`.
#[tokio::test]
async fn initialize_follows_the_shared_version_negotiation_cases() {
    let path = super::ahp_fixtures::ahp_test_cases().join("version-negotiation.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let (host, _, _, _) = host(Limits::default());
    for case in cases {
        let mut client = Client::new(&host, "alice");
        let reply = client
            .call(
                "initialize",
                json!({"channel": "ahp-root://", "protocolVersions": case["offered"], "clientId": "c"}),
            )
            .await;
        let offered = &case["offered"];
        if case["invalid"] == true {
            assert_eq!(
                reply["error"]["code"],
                ahp_types::errors::json_rpc_error_codes::INVALID_PARAMS,
                "{offered}: {reply}"
            );
        } else if case["expected"].is_null() {
            assert_eq!(
                reply["error"]["code"],
                ahp_types::errors::ahp_error_codes::UNSUPPORTED_PROTOCOL_VERSION,
                "{offered}: {reply}"
            );
        } else {
            assert_eq!(
                reply["result"]["protocolVersion"], case["expected"],
                "{offered}: {reply}"
            );
        }
    }
}

#[tokio::test]
async fn create_session_resumes_adds_servers_and_reports_unknown_settings() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let created = alice
        .call(
            "createSession",
            json!({
                "channel": "ahp-session:/s2",
                "provider": "claude",
                "workingDirectories": ["file:///tmp/work"],
                "config": {"effort": "high"},
                "_meta": {"acp": {
                    "sessionId": "old-9",
                    "mcpServers": [{"name": "browser", "command": "agent-browser", "args": [], "env": []}],
                    "systemPrompt": {"mode": "append", "content": [{"type": "text", "text": "Keep evidence."}]},
                }},
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    // This agent offers no settings, so the starting value reaches clients
    // as a refusal instead of being dropped. Poll, since it may land before
    // or after the subscription.
    let mut state = Value::Null;
    for _ in 0..50 {
        let snapshot = alice
            .call("subscribe", json!({"channel": "ahp-session:/s2"}))
            .await;
        state = snapshot["result"]["snapshot"]["state"].clone();
        if state["_meta"]["acp"]["configId"] == "effort" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state["_meta"]["acp"]["method"], "createSession", "{state}");
    assert_eq!(state["_meta"]["acp"]["configId"], "effort", "{state}");
    assert_eq!(
        provider.calls()[..2],
        [
            "start s2 /tmp/work Some(\"old-9\") default".to_owned(),
            "extras s2 1 servers, prompt true".to_owned(),
        ]
    );

    for bad in [
        json!({"sessionId": 5}),
        json!({"mcpServers": {"name": "x"}}),
        json!({"systemPrompt": "text"}),
        json!({"agentOptions": ["Read"]}),
        json!({"agentOptions": {"resume": "old-1"}}),
        json!({"approveMcpServers": "labby"}),
        json!({"approveMcpServers": [5]}),
        // Claude has `allowedTools` for this.
        json!({"mcpServers": [{"name": "x", "command": "x"}], "approveMcpServers": ["x"]}),
    ] {
        let refused = alice
            .call(
                "createSession",
                json!({"channel": "ahp-session:/s3", "provider": "claude", "workingDirectories": ["file:///tmp/work"], "_meta": {"acp": bad}}),
            )
            .await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
    }
}

#[tokio::test]
async fn an_agent_session_resumes_right_after_its_host_session_is_disposed() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/slow1").await;
    let disposed = alice
        .call("disposeSession", json!({"channel": "ahp-session:/slow1"}))
        .await;
    assert!(disposed.get("error").is_none(), "{disposed}");
    let resumed = alice
        .call(
            "createSession",
            json!({
                "channel": "ahp-session:/s2",
                "provider": "claude",
                "workingDirectories": ["file:///tmp/work"],
                "_meta": {"acp": {"sessionId": "acp-slow1"}},
            }),
        )
        .await;
    assert!(resumed.get("error").is_none(), "{resumed}");
}

#[tokio::test]
async fn a_client_can_wait_until_a_disposed_session_is_closed() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let wait = |channel: &str| json!({"channel": channel, "_meta": {"acp": {"wait": true}}});

    ready_session(&mut alice, "ahp-session:/slow1").await;
    let closed = alice
        .call("disposeSession", wait("ahp-session:/slow1"))
        .await;
    assert!(closed.get("error").is_none(), "{closed}");
    assert!(provider.calls().contains(&"closed slow1".to_owned()));

    // The session goes all the same, and the client hears that it may still run.
    ready_session(&mut alice, "ahp-session:/stuck1").await;
    let stuck = alice
        .call("disposeSession", wait("ahp-session:/stuck1"))
        .await;
    let why = stuck["error"]["message"].as_str().unwrap_or_default();
    assert!(
        why.contains("may still have it open") && why.contains("no answer"),
        "{stuck}"
    );
    let gone = alice
        .call("disposeSession", wait("ahp-session:/stuck1"))
        .await;
    assert_eq!(
        gone["error"]["code"],
        ahp_types::errors::ahp_error_codes::SESSION_NOT_FOUND
    );
}

#[tokio::test]
async fn a_session_open_in_another_process_is_not_started() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    provider.1.held.lock().unwrap().insert("theirs".to_owned());
    alice
        .call(
            "createSession",
            json!({
                "channel": "ahp-session:/s1",
                "provider": "claude",
                "workingDirectories": ["file:///tmp/work"],
                "_meta": {"acp": {"sessionId": "theirs"}},
            }),
        )
        .await;
    assert!(!wait_ready(&mut alice, "ahp-session:/s1").await);
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let error = &snapshot["result"]["snapshot"]["state"]["creationError"];
    assert_eq!(error["errorType"], "heldElsewhere", "{snapshot}");
    let why = error["message"].as_str().unwrap_or_default();
    assert!(why.contains("open in another Claude Code"), "{snapshot}");
}

#[tokio::test]
async fn a_turn_lets_go_of_a_session_that_another_process_opened_since() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert!(!provider.calls().contains(&"close s1".to_owned()));

    provider.1.held.lock().unwrap().insert("acp-s1".to_owned());
    alice.dispatch(&chat, 2, turn("t2")).await;
    let refused = alice.wait(|m| action_of(m, "chat/error")).await;
    let error = &refused["params"]["action"]["part"]["error"];
    assert_eq!(error["errorType"], "heldElsewhere", "{refused}");
    assert!(provider.calls().contains(&"close s1".to_owned()));

    // Once it is free, the next message reads what the other one wrote.
    provider.1.held.lock().unwrap().clear();
    alice.dispatch(&chat, 3, turn("t3")).await;
    alice
        .wait(|m| action_of(m, "chat/turnComplete") && m["params"]["action"]["turnId"] == "t3")
        .await;
    let starts = provider.calls();
    let last = starts.iter().rfind(|call| call.starts_with("start s1"));
    assert!(
        last.is_some_and(|call| call.contains("acp-s1")),
        "{starts:?}"
    );
}

#[tokio::test]
async fn letting_go_of_a_session_ends_the_work_its_agent_was_still_doing() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let worker = "ahp-chat:/sub-1";
    let shown = crate::host::WorkerChat {
        title: "Slow".to_owned(),
        origin: None,
        working_directories: None,
        cancellable: true,
    };
    let dispatcher = host.dispatcher();
    dispatcher.set_worker_chat("ahp-session:/s1", worker, shown, true);
    for (channel, action) in [
        (
            worker,
            json!({"type": "chat/turnStarted", "turnId": "w1", "startedAt": "2026-12-22T00:00:00Z",
                "message": {"text": "Look", "origin": {"kind": "agent"}}}),
        ),
        (
            chat.as_str(),
            json!({"type": "chat/backgroundWorkSet", "work": {
                "kind": "subagent", "id": "sub-1", "label": "Slow", "startedAt": "2026-12-22T00:00:00Z",
            }}),
        ),
    ] {
        dispatcher
            .dispatch(channel, serde_json::from_value(action).unwrap())
            .unwrap();
    }

    provider.1.held.lock().unwrap().insert("acp-s1".to_owned());
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 1, turn("t1")).await;
    let refused = alice.wait(|m| action_of(m, "chat/error")).await;
    assert_eq!(refused["params"]["action"]["turnId"], "t1");
    let shown = dispatcher.chat_state(&chat).unwrap();
    assert!(shown.background_work.iter().flatten().next().is_none());
    let worker = dispatcher.chat_state(worker).unwrap();
    assert!(worker.active_turn.is_none(), "{worker:?}");
    assert_eq!(worker.turns.len(), 1);
}

#[tokio::test]
async fn a_held_agent_session_is_never_resumed_into_another_host_session() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let resume = |channel: &str| {
        json!({
            "channel": channel,
            "provider": "claude",
            "workingDirectories": ["file:///tmp/work"],
            "_meta": {"acp": {"sessionId": "acp-s1"}},
        })
    };

    // Another owner cannot load it, and is not told it exists.
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c2").await;
    let refused = bob.call("createSession", resume("ahp-session:/b1")).await;
    assert_eq!(refused["error"]["code"], -32008, "{refused}");
    // Its owner is pointed at the session that runs it.
    let mine = alice.call("createSession", resume("ahp-session:/s9")).await;
    assert_eq!(mine["error"]["code"], -32011, "{mine}");
    assert!(
        mine["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("ahp-session:/s1"))
    );
    assert_eq!(provider.calls(), vec!["start s1 /tmp/work None default"]);
}

#[tokio::test]
async fn an_agent_session_being_resumed_is_not_resumed_again_meanwhile() {
    let (host, _, provider, _) = host(Limits::default());
    let gate = provider.hold_starts();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c2").await;
    // Alice's start is held open, so the index does not hold the agent
    // session yet: only the in-flight resume can refuse the others.
    let first = resume_outside(&mut alice, "ahp-session:/a1").await;
    assert!(first.get("error").is_none(), "{first}");
    let other_owner = resume_outside(&mut bob, "ahp-session:/b1").await;
    assert_eq!(other_owner["error"]["code"], -32008, "{other_owner}");
    let same_owner = resume_outside(&mut alice, "ahp-session:/a2").await;
    assert_eq!(same_owner["error"]["code"], -32011, "{same_owner}");
    // After the start ends the resume stays taken, however late another
    // caller's index read was.
    gate.add_permits(1);
    assert!(wait_ready(&mut alice, "ahp-session:/a1").await);
    let after = resume_outside(&mut bob, "ahp-session:/b2").await;
    assert_eq!(after["error"]["code"], -32008, "{after}");
    assert_eq!(resume_starts(&provider), 1);
}

async fn resume_outside(client: &mut Client, channel: &str) -> Value {
    client
        .call(
            "createSession",
            json!({
                "channel": channel,
                "provider": "claude",
                "workingDirectories": ["file:///tmp/work"],
                "_meta": {"acp": {"sessionId": "acp-outside"}},
            }),
        )
        .await
}

/// Subscribes to URI and waits for its start to end; whether it is ready.
async fn wait_ready(client: &mut Client, uri: &str) -> bool {
    let snapshot = client.call("subscribe", json!({"channel": uri})).await;
    match snapshot["result"]["snapshot"]["state"]["lifecycle"].as_str() {
        Some("ready") => return true,
        Some("failed") => return false,
        _ => {}
    }
    let ended = client
        .wait(|m| {
            // An earlier session's word can still be waiting here.
            m["params"]["channel"] == uri
                && (action_of(m, "session/ready") || action_of(m, "session/creationFailed"))
        })
        .await;
    action_of(&ended, "session/ready")
}

fn resume_starts(provider: &Provider) -> usize {
    provider
        .calls()
        .iter()
        .filter(|call| call.starts_with("start ") && call.contains("acp-outside"))
        .count()
}

#[tokio::test]
async fn a_failed_resume_can_be_tried_again() {
    let (host, _, provider, _) = host(Limits::default());
    provider.fail_next_resume("acp-outside");
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    resume_outside(&mut alice, "ahp-session:/a1").await;
    assert!(!wait_ready(&mut alice, "ahp-session:/a1").await);
    let retried = resume_outside(&mut alice, "ahp-session:/a2").await;
    assert!(retried.get("error").is_none(), "{retried}");
    assert!(wait_ready(&mut alice, "ahp-session:/a2").await);
    assert_eq!(resume_starts(&provider), 2);
}

#[tokio::test]
async fn a_resume_disposed_while_starting_is_not_resumed_until_its_adapter_closes() {
    let (host, _, provider, _) = host(Limits::default());
    let gate = provider.hold_starts();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    resume_outside(&mut alice, "ahp-session:/a1").await;
    let disposed = alice
        .call("disposeSession", json!({"channel": "ahp-session:/a1"}))
        .await;
    assert!(disposed.get("error").is_none(), "{disposed}");
    // The first adapter is still loading the agent session.
    let refused = resume_outside(&mut alice, "ahp-session:/a2").await;
    assert_eq!(refused["error"]["code"], -32011, "{refused}");
    assert_eq!(resume_starts(&provider), 1);
    // Once it has closed, the agent session can be resumed again.
    gate.add_permits(2);
    let resumed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let answer = resume_outside(&mut alice, "ahp-session:/a2").await;
            if answer["error"]["code"] != -32011 {
                break answer;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the disposed resume was never freed");
    assert!(resumed.get("error").is_none(), "{resumed}");
    assert!(wait_ready(&mut alice, "ahp-session:/a2").await);
    assert_eq!(resume_starts(&provider), 2);
}

#[tokio::test]
async fn an_unconfigured_agent_name_is_refused_and_not_kept() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let resolved = alice
        .call(
            "resolveSessionConfig",
            json!({"channel": "ahp-root://", "provider": "never-configured-a"}),
        )
        .await;
    assert!(resolved.get("error").is_some(), "{resolved}");
    let created = alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/x1", "provider": "never-configured-b", "workingDirectories": ["file:///tmp/work"]}),
        )
        .await;
    assert!(created.get("error").is_some(), "{created}");
    assert!(!crate::types::is_interned("never-configured-a"));
    assert!(!crate::types::is_interned("never-configured-b"));
}

#[tokio::test]
async fn resolve_session_config_lists_what_the_owners_last_session_offers() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c2").await;
    let asked = |provider: &str| json!({"channel": "ahp-root://", "provider": provider, "config": {"mode": "gone"}});

    let before = alice.call("resolveSessionConfig", asked("claude")).await;
    assert!(
        before["result"]["schema"]["properties"]["mode"].is_null(),
        "{before}"
    );

    ready_session(&mut alice, "ahp-session:/modes1").await;
    let after = alice.call("resolveSessionConfig", asked("claude")).await;
    let result = &after["result"];
    assert_eq!(
        result["schema"]["properties"]["mode"]["enum"],
        json!(["ask", "code"]),
        "{after}"
    );
    assert_eq!(
        result["schema"]["properties"]["account"]["enum"],
        json!(["personal", "work"])
    );
    // The client's own value comes back as it was, and nothing is filled in.
    assert_eq!(
        result["values"],
        json!({"mode": "gone", "account": "personal"})
    );

    // Neither another agent nor another owner is told of it.
    let codex = alice.call("resolveSessionConfig", asked("codex")).await;
    assert_eq!(codex["result"]["schema"]["properties"], json!({}));
    let other = bob.call("resolveSessionConfig", asked("claude")).await;
    assert!(
        other["result"]["schema"]["properties"]["mode"].is_null(),
        "{other}"
    );
}

#[tokio::test]
async fn a_restored_session_still_lists_its_settings() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes1").await;
    // The agent confirmed a change after it had listed its modes.
    host.dispatcher().keep_settings(
        "ahp-session:/modes1",
        json!({"mode": "code", "gone": "x"}).as_object().unwrap(),
    );
    let kept = || {
        store
            .1
            .lock()
            .unwrap()
            .get(&SessionId::new("modes1"))
            .cloned()
            .unwrap_or_default()
    };
    for _ in 0..100 {
        if kept().config.is_some() && !kept().settings.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let restarted = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut again = Client::new(&restarted, "alice");
    again.initialize("c2").await;
    let snapshot = again
        .call("subscribe", json!({"channel": "ahp-session:/modes1"}))
        .await;
    let config = &snapshot["result"]["snapshot"]["state"]["config"];
    assert_eq!(
        config["schema"]["properties"]["mode"]["enum"],
        json!(["ask", "code"]),
        "{snapshot}"
    );
    assert_eq!(config["values"], json!({"mode": "code"}));
    // So a new session is offered them too, before any agent runs.
    let resolved = again
        .call(
            "resolveSessionConfig",
            json!({"channel": "ahp-root://", "provider": "claude"}),
        )
        .await;
    assert_eq!(
        resolved["result"]["schema"]["properties"]["mode"]["enum"],
        json!(["ask", "code"])
    );

    // A change to the restored session starts its agent again.
    let starts = |provider: &Provider| {
        provider
            .calls()
            .iter()
            .filter(|call| call.starts_with("start modes1"))
            .count()
    };
    assert_eq!(starts(&provider), 1);
    again
        .dispatch(
            "ahp-session:/modes1",
            1,
            json!({"type": "session/configChanged", "config": {"mode": "ask"}}),
        )
        .await;
    for _ in 0..100 {
        if starts(&provider) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(starts(&provider), 2, "{:?}", provider.calls());
}

#[tokio::test]
async fn after_a_restart_the_newest_sessions_settings_are_offered() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes-new").await;
    let newest = SessionId::new("modes-new");
    let extras = |id: &SessionId| store.1.lock().unwrap().get(id).cloned().unwrap_or_default();
    for _ in 0..100 {
        if extras(&newest)
            .config
            .is_some_and(|config| config.schema.properties.contains_key("mode"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Older sessions, whose agent listed other modes then.
    let record = store.0.lock().unwrap()[&newest].clone();
    for n in 0..8 {
        let mut old = record.clone();
        old.id = SessionId::new(format!("old{n}"));
        old.created_at = "2026-01-01T00:00:00Z".parse().unwrap();
        old.updated_at = "2026-01-02T00:00:00Z".parse().unwrap();
        let mut offered = extras(&newest);
        let modes = offered
            .config
            .as_mut()
            .unwrap()
            .schema
            .properties
            .get_mut("mode");
        modes.unwrap().r#enum = Some(vec![json!("stale")]);
        store.1.lock().unwrap().insert(old.id.clone(), offered);
        store.0.lock().unwrap().insert(old.id.clone(), old);
    }

    let restarted = Host::new(
        Limits::default(),
        store.clone(),
        provider,
        Accounts,
        Recorder::default(),
    );
    let mut again = Client::new(&restarted, "alice");
    again.initialize("c2").await;
    let resolved = again
        .call(
            "resolveSessionConfig",
            json!({"channel": "ahp-root://", "provider": "claude"}),
        )
        .await;
    assert_eq!(
        resolved["result"]["schema"]["properties"]["mode"]["enum"],
        json!(["ask", "code"])
    );
}

#[tokio::test]
async fn a_change_the_agent_has_not_answered_is_not_kept_for_a_restart() {
    let (host, store, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes1").await;
    let dispatcher = host.dispatcher();
    let uri = "ahp-session:/modes1";
    let mut config = dispatcher.session_state(uri).unwrap().config.unwrap();
    let before = config.values["mode"].clone();
    config.values.insert("mode".into(), json!("code"));
    config.values.insert("fresh".into(), json!("on"));
    let pending = ["mode".to_owned()].into();
    dispatcher.set_session_config(uri, config, &pending);
    let state = dispatcher.session_state(uri).unwrap();
    assert_eq!(state.config.unwrap().values["mode"], "code");
    let kept = || {
        let extras = store.1.lock().unwrap();
        let config = extras.get(&SessionId::new("modes1"))?.config.clone();
        config.map(|config| config.values)
    };
    for _ in 0..100 {
        if kept().is_some_and(|values| values.contains_key("fresh")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(before, "ask");
    assert_eq!(kept().unwrap()["mode"], "ask");
    assert_eq!(kept().unwrap()["fresh"], "on");
}

#[tokio::test]
async fn resolve_session_config_offers_the_account_pick() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let resolved = alice
        .call(
            "resolveSessionConfig",
            json!({"channel": "ahp-root://", "provider": "claude", "config": {"effort": "high"}}),
        )
        .await;
    let result = &resolved["result"];
    assert_eq!(result["schema"]["type"], "object", "{resolved}");
    assert_eq!(
        result["schema"]["properties"]["account"]["enum"],
        json!(["personal", "work"])
    );
    assert_eq!(
        result["values"],
        json!({"effort": "high", "account": "personal"})
    );

    // A valid pick is kept, an unknown one falls back to the default.
    for (asked, kept) in [("work", "work"), ("gone", "personal")] {
        let resolved = alice
            .call(
                "resolveSessionConfig",
                json!({"channel": "ahp-root://", "provider": "claude", "config": {"account": asked}}),
            )
            .await;
        assert_eq!(resolved["result"]["values"]["account"], kept, "{resolved}");
    }

    // Nothing to pick: no property, and no account value.
    let codex = alice
        .call(
            "resolveSessionConfig",
            json!({"channel": "ahp-root://", "provider": "codex", "config": {"account": "work"}}),
        )
        .await;
    assert_eq!(
        codex["result"]["schema"]["properties"],
        json!({}),
        "{codex}"
    );
    assert_eq!(codex["result"]["values"], json!({}));

    let unknown = alice
        .call(
            "resolveSessionConfig",
            json!({"channel": "ahp-root://", "provider": "nope"}),
        )
        .await;
    assert!(unknown.get("error").is_some(), "{unknown}");
}

#[tokio::test]
async fn session_extras_survive_a_restart_and_instructions_are_not_resent() {
    let (host, store, provider, _) = host(Limits::default());
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let created = alice
        .call(
            "createSession",
            json!({
                "channel": "ahp-session:/s1",
                "provider": "claude",
                "workingDirectories": ["file:///tmp/work"],
                "_meta": {"acp": {
                    "mcpServers": [{"name": "browser", "command": "agent-browser", "args": [], "env": []}],
                    "systemPrompt": {"mode": "append", "content": [{"type": "text", "text": "Keep evidence."}]},
                    "agentOptions": {"allowedTools": ["Read"]},
                }},
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    alice.wait(|m| m["method"] == "root/sessionAdded").await;
    let kept = |store: &Store| store.1.lock().unwrap().get(&SessionId::new("s1")).cloned();
    for _ in 0..100 {
        if kept(&store).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let extras = kept(&store).expect("extras kept beside the index");
    assert_eq!(extras.mcp_servers.len(), 1);
    assert!(!extras.instructions_delivered);

    // A prompt carried the instructions: that is kept too.
    events
        .send(ProviderEvent::Notification {
            session_id: SessionId::new("s1"),
            method: crate::provider::INSTRUCTIONS_IN_PROMPT_METHOD.into(),
            params: json!({"chars": 14}),
        })
        .await
        .unwrap();
    for _ in 0..100 {
        if kept(&store).is_some_and(|extras| extras.instructions_delivered) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(kept(&store).unwrap().instructions_delivered);
    host.dispatcher().prompted("ahp-session:/s1");
    keeps_extras(&store, "s1", |extras| !extras.unprompted).await;

    // A new host over the same store starts the agent with them again, to
    // read the history and for the message.
    let restarted = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut again = Client::new(&restarted, "alice");
    again.initialize("c2").await;
    let snapshot = again
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"]
        .as_str()
        .unwrap()
        .to_owned();
    again.call("subscribe", json!({"channel": chat})).await;
    provider_saw(&provider, "close s1").await;
    again.dispatch(&chat, 1, turn("t1")).await;
    again.wait(|m| action_of(m, "chat/turnComplete")).await;
    let calls = provider.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "extras s1 1 servers, prompt true")
            .count(),
        3,
        "{calls:?}"
    );
    let options = r#"options s1 {"allowedTools":["Read"]}"#;
    assert_eq!(calls.iter().filter(|c| *c == options).count(), 3);

    // Disposal removes them.
    again
        .call(
            "disposeSession",
            json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"delete": true}}}),
        )
        .await;
    for _ in 0..100 {
        if kept(&store).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(kept(&store).is_none());
    // The agent is asked in the process that these options select.
    let deleted = r#"deleted with {"allowedTools":["Read"]}"#;
    assert!(provider.calls().iter().any(|call| call == deleted));
}

#[derive(Default)]
struct Tokens {
    calls: Mutex<Vec<String>>,
    refuse: bool,
}

impl McpTokens for Tokens {
    fn issue(
        &self,
        owner: &OwnerId,
        session: &SessionId,
        read_only: bool,
    ) -> std::result::Result<McpEndpoint, String> {
        let reads = if read_only { " to read" } else { "" };
        self.calls
            .lock()
            .unwrap()
            .push(format!("issue {owner} {session}{reads}"));
        if self.refuse {
            return Err("no OAuth sign-in".into());
        }
        Ok(McpEndpoint {
            name: "labby".into(),
            url: "https://labby.example/mcp".into(),
            bearer: SecretValue::new("made-up"),
        })
    }
    fn revoke(&self, session: &SessionId) {
        self.calls.lock().unwrap().push(format!("revoke {session}"));
    }
}

#[tokio::test]
async fn each_start_gets_a_labby_mcp_endpoint_revoked_when_the_session_ends() {
    let (host, _, provider, _) = host(Limits::default());
    let tokens = Arc::new(Tokens::default());
    host.set_mcp_tokens(tokens.clone());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    assert!(
        provider
            .calls()
            .contains(&"mcp s1 labby https://labby.example/mcp".to_owned())
    );
    alice
        .call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    for _ in 0..100 {
        if tokens.calls.lock().unwrap().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *tokens.calls.lock().unwrap(),
        vec!["issue alice s1".to_owned(), "revoke s1".to_owned()]
    );
}

/// Whether the host approves the calls to Labby's own server, which only its
/// own name gets.
fn approves_own(dispatcher: &Dispatcher, uri: &str) -> bool {
    assert!(!dispatcher.approves_mcp_server(uri, "labby"), "{uri}");
    let own = dispatcher.own_server(uri);
    own.is_some_and(|own| dispatcher.approves_mcp_server(uri, &own))
}

#[tokio::test]
async fn only_labbys_own_server_can_be_approved() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let create = |id: &str, acp: Value| {
        json!({"channel": format!("ahp-session:/{id}"), "provider": "codex",
            "workingDirectories": ["file:///tmp/work"], "_meta": {"acp": acp}})
    };
    host.set_mcp_tokens(Arc::new(Tokens::default()));
    let brought = json!([{"name": "browser", "command": "x", "args": [], "env": []}]);
    // Neither an unknown server nor one that the client brings.
    for other in ["github", "browser"] {
        let acp = json!({"approveMcpServers": ["labby", other], "mcpServers": brought});
        let refused = alice.call("createSession", create("s1", acp)).await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
        let why = refused["error"]["message"].as_str().unwrap();
        assert!(why.contains(other) && why.contains("only"), "{why}");
    }

    let given = json!({"approveMcpServers": ["labby"], "mcpServers": brought});
    let created = alice.call("createSession", create("s1", given)).await;
    assert!(created.get("error").is_none(), "{created}");
    let dispatcher = host.dispatcher();
    let started = |uri: String| {
        let dispatcher = dispatcher.clone();
        async move {
            for _ in 0..200 {
                let state = dispatcher.session_state(&uri).unwrap();
                if state.lifecycle == ahp_types::state::SessionLifecycle::Ready {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    started("ahp-session:/s1".into()).await;
    // A session stored by an older Labby can name another server.
    if let Some(entry) = dispatcher.lock().sessions.get_mut("ahp-session:/s1") {
        entry.extras.approve_mcp_servers = Some(vec!["labby".into(), "browser".into()]);
    }
    assert!(approves_own(&dispatcher, "ahp-session:/s1"));
    let first = dispatcher.own_server("ahp-session:/s1");
    assert!(!dispatcher.approves_mcp_server("ahp-session:/s1", "browser"));
    // A copy takes the approval over, unless it says otherwise. A server that a
    // client brings as `labby` is not Labby's, and takes nothing from it.
    for (id, more, labby) in [
        ("s2", json!({}), true),
        ("s3", json!({"approveMcpServers": []}), false),
        (
            "s4",
            json!({"mcpServers": [{"name": "labby", "command": "other", "args": [], "env": []}]}),
            true,
        ),
    ] {
        let mut acp = more;
        acp["fork"] = json!({"session": "ahp-session:/s1"});
        let uri = format!("ahp-session:/{id}");
        let forked = alice
            .call(
                "createSession",
                json!({"channel": uri, "_meta": {"acp": acp}}),
            )
            .await;
        assert!(forked.get("error").is_none(), "{forked}");
        started(uri.clone()).await;
        assert_eq!(approves_own(&dispatcher, &uri), labby, "{id}");
        assert_ne!(dispatcher.own_server(&uri), first, "{id}");
        assert!(!dispatcher.approves_mcp_server(&uri, "browser"), "{id}");
    }
}

#[tokio::test]
async fn only_a_codex_session_can_have_calls_approved() {
    let (host, _, _, _) = host(Limits::default());
    host.set_mcp_tokens(Arc::new(Tokens::default()));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let refused = alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude",
                "workingDirectories": ["file:///tmp/work"],
                "_meta": {"acp": {"approveMcpServers": ["labby"]}}}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
}

#[tokio::test]
async fn a_labby_server_the_host_did_not_give_is_not_approved() {
    for tokens in [
        None,
        Some(Tokens {
            refuse: true,
            ..Tokens::default()
        }),
    ] {
        let (host, _, provider, _) = host(Limits::default());
        if let Some(tokens) = tokens {
            host.set_mcp_tokens(Arc::new(tokens));
        }
        let mut alice = Client::new(&host, "alice");
        alice.initialize("c1").await;
        let created = alice
            .call(
                "createSession",
                json!({"channel": "ahp-session:/s1", "provider": "codex",
                    "workingDirectories": ["file:///tmp/work"],
                    "_meta": {"acp": {"approveMcpServers": ["labby"]}}}),
            )
            .await;
        // A client can't know whether this Labby gives its server.
        assert!(created.get("error").is_none(), "{created}");
        provider_saw(&provider, "extras s1 0 servers, prompt false").await;
        assert!(!approves_own(&host.dispatcher(), "ahp-session:/s1"));
    }
}

#[tokio::test]
async fn a_session_without_a_labby_token_says_why() {
    let (host, _, provider, _) = host(Limits::default());
    host.set_mcp_tokens(Arc::new(Tokens {
        refuse: true,
        ..Tokens::default()
    }));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    assert!(!provider.calls().iter().any(|c| c.starts_with("mcp ")));
    let mut state = Value::Null;
    for _ in 0..50 {
        let snapshot = alice
            .call("subscribe", json!({"channel": "ahp-session:/s1"}))
            .await;
        state = snapshot["result"]["snapshot"]["state"].clone();
        if state["_meta"]["acp"]["mcpServer"] == "labby" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        state["_meta"]["acp"]["error"], "no OAuth sign-in",
        "{state}"
    );
}

#[tokio::test]
async fn a_start_the_index_cannot_record_revokes_its_token() {
    let (host, store, _, _) = host(Limits::default());
    store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    let tokens = Arc::new(Tokens::default());
    host.set_mcp_tokens(tokens.clone());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"]}),
        )
        .await;
    for _ in 0..100 {
        if tokens.calls.lock().unwrap().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *tokens.calls.lock().unwrap(),
        vec!["issue alice s1".to_owned(), "revoke s1".to_owned()]
    );
}

/// A new session whose agent exits before the host takes it over leaves
/// neither an index row nor the folder made for it.
#[tokio::test]
async fn a_new_session_whose_agent_exits_while_starting_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (host, store, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let gate = provider.hold_starts();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude"}),
        )
        .await;
    for _ in 0..200 {
        if !provider.calls().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    events
        .send(ProviderEvent::Exited {
            session_id: SessionId::new("s1"),
            reason: "gone".into(),
        })
        .await
        .unwrap();
    // The host takes the exit while the start still waits.
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.add_permits(1);
    assert!(!wait_ready(&mut alice, "ahp-session:/s1").await);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    assert!(store.0.lock().unwrap().is_empty());
}

/// Wait for the provider to have seen `call`.
async fn provider_saw(provider: &Provider, call: &str) {
    for _ in 0..200 {
        if provider.calls().iter().any(|seen| seen == call) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(provider.calls(), [call], "never seen");
}

#[tokio::test]
async fn archiving_follows_the_session_to_its_stopped_agent_and_survives_a_restart() {
    let limits = Limits {
        idle_timeout: Duration::ZERO,
        reap_interval: Duration::from_millis(20),
        ..Limits::default()
    };
    let (first, store, provider, _) = host(limits.clone());
    let _reaper = first.run_reaper();
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let archive =
        |archived: bool| json!({"type": "session/isArchivedChanged", "isArchived": archived});
    alice.dispatch("ahp-session:/s1", 1, archive(true)).await;
    alice
        .wait(|m| action_of(m, "session/isArchivedChanged"))
        .await;
    // The agent still runs for this client, and archiving would end its work.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!provider.calls().iter().any(|c| c.starts_with("archive")));
    alice
        .send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": "ahp-session:/s1"}}))
        .await;
    provider_saw(&provider, "archive acp-s1 true default").await;
    let calls = provider.calls();
    let place = |call: &str| calls.iter().position(|seen| seen == call);
    assert!(place("close s1") < place("archive acp-s1 true default"));

    let restarted = Host::new(
        limits,
        store,
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut again = Client::new(&restarted, "alice");
    again.initialize("c2").await;
    let snapshot = again
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let status = snapshot["result"]["snapshot"]["state"]["status"].as_u64();
    assert_eq!(status.map(|status| status & 64), Some(64), "{snapshot}");
    // With no agent running the change goes out at once, and starts none.
    provider.fail_next_resume("acp-s1");
    again.dispatch("ahp-session:/s1", 1, archive(false)).await;
    let failed = again
        .wait(|m| {
            action_of(m, "session/metaChanged")
                && m["params"]["action"]["_meta"]["acp"]["method"] == "session/isArchivedChanged"
        })
        .await;
    assert_eq!(
        failed["params"]["action"]["_meta"]["acp"]["error"],
        "agent provider failed: no such session"
    );
    let calls = provider.calls();
    assert_eq!(calls.last().unwrap(), "archive acp-s1 false default");
    assert_eq!(
        calls.iter().filter(|c| c.starts_with("start s1")).count(),
        1
    );
}

mod account_pick;
mod annotations;
mod archive;
mod authenticate;
mod automations;
#[cfg(unix)]
mod changesets;
mod chats;
mod clock;
mod doing;
#[cfg(unix)]
mod folders;
mod going_back;
#[cfg(unix)]
mod history_search;
mod import;
mod lending;
mod library;
mod logging;
mod long_chats;
mod looks;
mod manage;
mod mentions;
mod move_chat;
mod moving;
mod official;
mod paging;
mod pools;
mod recovery;
mod reopen;
#[cfg(unix)]
mod resources;
mod settings_search;
mod tcp;
mod telemetry;
#[cfg(unix)]
mod terminals;

/// [`Accounts`] that keeps what each account's sessions reported.
#[derive(Clone, Default)]
struct Noting(
    Arc<Mutex<Vec<(String, Value)>>>,
    Arc<Mutex<Option<Instant>>>,
);

impl AccountResolver for Noting {
    async fn resolve(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Result<AccountLaunch> {
        Accounts.resolve(owner, provider, requested).await
    }

    fn note_update(&self, account: &AccountId, began: Instant, params: &Value) {
        *self.1.lock().unwrap() = Some(began);
        let noted = (account.as_str().to_owned(), params.clone());
        self.0.lock().unwrap().push(noted);
    }
}

#[tokio::test]
async fn an_agents_updates_reach_the_account_it_runs_under() {
    let noted = Noting::default();
    let host = Host::new(
        Limits::default(),
        Store::default(),
        Provider::default(),
        noted.clone(),
        Recorder::default(),
    );
    let (events, receiver) = mpsc::channel(8);
    let pump = host.run_provider_events(receiver);
    let mut alice = Client {
        conn: host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    alice.initialize("c1").await;
    for (session, account) in [("s1", "personal"), ("s2", "work")] {
        let params = json!({
            "channel": format!("ahp-session:/{session}"),
            "provider": "claude",
            "workingDirectories": ["file:///tmp/work"],
            "config": {"account": account},
        });
        let created = alice.call("createSession", params).await;
        assert!(created.get("error").is_none(), "{created}");
        alice.wait(|m| m["method"] == "root/sessionAdded").await;
    }
    for (session_id, method) in [
        ("s2", "session/update"),
        ("s1", "quota/status_update"),
        ("s1", "session/update"),
        ("gone", "session/update"),
    ] {
        let event = ProviderEvent::Notification {
            session_id: SessionId::new(session_id),
            method: method.into(),
            params: json!({"from": session_id}),
        };
        events.send(event).await.unwrap();
    }
    drop(events);
    pump.await.unwrap();
    assert_eq!(
        *noted.0.lock().unwrap(),
        [
            ("work".to_owned(), json!({"from": "s2"})),
            ("personal".to_owned(), json!({"from": "s1"})),
        ]
    );
}

/// A chat that starts again after a new sign-in runs under the new login.
#[tokio::test]
async fn an_agent_that_starts_again_reports_with_its_new_start() {
    let (noted, provider) = (Noting::default(), Provider::default());
    let host = Host::new(
        Limits::default(),
        Store::default(),
        provider.clone(),
        noted.clone(),
        Recorder::default(),
    );
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let mut alice = Client {
        conn: host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes3").await;
    let id = SessionId::new("modes3");
    events
        .send(ProviderEvent::Exited {
            session_id: id.clone(),
            reason: "killed".into(),
        })
        .await
        .unwrap();
    let dispatcher = host.dispatcher();
    for _ in 0..200 {
        if dispatcher.lock().sessions["ahp-session:/modes3"].exits == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let signed_in_again = Instant::now();
    alice
        .dispatch(
            "ahp-session:/modes3",
            1,
            json!({"type": "session/configChanged", "config": {"mode": "code"}}),
        )
        .await;
    let since_restart = || {
        let began = *noted.1.lock().unwrap();
        began.is_some_and(|began| began >= signed_in_again)
    };
    for _ in 0..200 {
        let update = ProviderEvent::Notification {
            session_id: id.clone(),
            method: "session/update".into(),
            params: json!({}),
        };
        events.send(update).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        if since_restart() {
            break;
        }
    }
    assert!(
        since_restart(),
        "its reports still count as the first agent's"
    );
}
mod waiting;
mod windows;

#[tokio::test]
async fn a_client_that_asks_hears_how_a_start_goes() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let mut phone = Client::new(&host, "alice");
    phone.initialize("c2").await;
    let frames = |client: &Client| -> Vec<Value> {
        let all = client.seen.iter();
        let own = all.filter(|m| m["method"] == "root/progress");
        own.map(|m| m["params"].clone()).collect()
    };
    let create = |uri: &str| {
        json!({"channel": uri, "provider": "claude", "progressToken": uri,
            "workingDirectories": ["file:///tmp/work"]})
    };
    // One that works, one that fails, and one disposed before it is ready.
    alice.call("createSession", create("ahp-session:/s1")).await;
    alice.wait(|m| m["params"]["total"] == 1).await;
    provider.fail_next_resume("gone");
    let mut refused = create("ahp-session:/s2");
    refused["_meta"] = json!({"acp": {"sessionId": "gone"}});
    alice.call("createSession", refused).await;
    alice
        .wait(|m| m["params"]["total"] == 1 && m["params"]["progressToken"] == "ahp-session:/s2")
        .await;
    let gate = provider.hold_starts();
    alice.call("createSession", create("ahp-session:/s3")).await;
    assert_eq!(frames(&alice).len(), 5);
    alice
        .call("disposeSession", json!({"channel": "ahp-session:/s3"}))
        .await;
    gate.add_permits(4);
    let mut expected = Vec::new();
    for uri in ["ahp-session:/s1", "ahp-session:/s2", "ahp-session:/s3"] {
        expected.push(
            json!({"channel": "ahp-root://", "progressToken": uri, "progress": 0,
            "message": "Starting the agent"}),
        );
        expected.push(
            json!({"channel": "ahp-root://", "progressToken": uri, "progress": 1,
            "total": 1}),
        );
    }
    assert_eq!(frames(&alice), expected);
    // Nobody else hears of it, nor does a client that did not ask.
    ready_session(&mut phone, "ahp-session:/s4").await;
    assert_eq!(frames(&phone), [Value::Null; 0]);
    // A token used twice at once stands for the first start only, and a client
    // that reconnected meanwhile still hears of its end.
    let gate = provider.hold_starts();
    alice.call("createSession", create("ahp-session:/s5")).await;
    let mut twice = create("ahp-session:/s6");
    twice["progressToken"] = json!("ahp-session:/s5");
    alice.call("createSession", twice).await;
    assert_eq!(frames(&alice).len(), 7);
    let mut again = Client::new(&host, "alice");
    let back = json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": 0,
        "subscriptions": ["ahp-session:/s6"]});
    again.call("reconnect", back).await;
    gate.add_permits(8);
    again.wait(|m| action_of(m, "session/ready")).await;
    again.wait(|m| m["method"] == "root/progress").await;
    again.call("ping", json!({"channel": "ahp-root://"})).await;
    let ended = frames(&again);
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["progressToken"], "ahp-session:/s5");
}
