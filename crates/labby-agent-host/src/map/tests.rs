//! The mapper against a real host and a scripted adapter.

mod restarts;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ahp_types::actions::StateAction;
use ahp_types::state::{ChatState, ResponsePart, ToolCallState, TurnState};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{
    AcpMapper, CONFIG_RESULT_METHOD, LOGIN_REFUSED, PROMPT_RESULT_METHOD, QUIET_METHOD,
    STEER_RESULT_METHOD,
};
use crate::host::{Connection, Host, Limits, MapContext, Mapper, Unset};
use crate::provider::{HISTORY_LOADED_METHOD, HISTORY_STARTED_METHOD};
use crate::{
    AccountId, AccountLaunch, AccountResolver, OwnerId, ProviderEvent, ProviderKind,
    ProviderRuntime, Result, SessionExtras, SessionId, SessionRecord, SessionStore, StartSession,
    StartedSession,
};

#[derive(Default, Clone)]
struct Store(
    Arc<Mutex<BTreeMap<SessionId, SessionRecord>>>,
    Arc<Mutex<BTreeMap<SessionId, SessionExtras>>>,
    /// Whether the extras cannot be written.
    Arc<std::sync::atomic::AtomicBool>,
    /// How often they were.
    Arc<std::sync::atomic::AtomicUsize>,
);

impl SessionStore for Store {
    async fn put_session(&self, record: &SessionRecord) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .insert(record.id.clone(), record.clone());
        Ok(())
    }
    async fn get_session(&self, id: &SessionId) -> Result<Option<SessionRecord>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    async fn list_sessions(&self, owner: &OwnerId) -> Result<Vec<SessionRecord>> {
        let records = self.0.lock().unwrap();
        Ok(records
            .values()
            .filter(|r| &r.owner == owner)
            .cloned()
            .collect())
    }
    async fn put_extras(&self, id: &SessionId, extras: &SessionExtras) -> Result<()> {
        if self.2.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::other("full").into());
        }
        self.1.lock().unwrap().insert(id.clone(), extras.clone());
        self.3.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    async fn get_extras(&self, id: &SessionId) -> Result<SessionExtras> {
        Ok(self.1.lock().unwrap().get(id).cloned().unwrap_or_default())
    }
    async fn delete_session(&self, id: &SessionId) -> Result<()> {
        self.0.lock().unwrap().remove(id);
        self.1.lock().unwrap().remove(id);
        Ok(())
    }
    async fn only_reads(&self, _: &str) -> Result<bool> {
        Ok(false)
    }
    async fn add_sessions(
        &self,
        _: Vec<(SessionRecord, SessionExtras)>,
    ) -> Result<std::collections::HashSet<SessionId>> {
        unreachable!("nothing imports chats here")
    }
    async fn former_owner(&self, provider: ProviderKind, id: &str) -> Result<Option<OwnerId>> {
        unreachable!("nothing asks for {provider:?} {id} here")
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

/// Records every call; prompts and steering answer with what the test set.
#[derive(Default, Clone)]
struct Adapter {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    answers: Arc<Mutex<BTreeMap<String, Value>>>,
    /// Holds prompts until released, as a running turn does.
    held: Arc<tokio::sync::Notify>,
    holding: Arc<std::sync::atomic::AtomicBool>,
    /// Holds steering requests the same way.
    held_steer: Arc<tokio::sync::Notify>,
    holding_steer: Arc<std::sync::atomic::AtomicBool>,
    /// Holds settings changes the same way.
    held_config: Arc<tokio::sync::Notify>,
    holding_config: Arc<std::sync::atomic::AtomicBool>,
    /// Its last start failed, so it takes no request.
    down: Arc<std::sync::atomic::AtomicBool>,
    /// What the agent still sends while it is closed, or fails to start.
    last_words: Arc<Mutex<Option<(crate::ProviderEventSink, ProviderEvent)>>>,
    /// Holds a close until released, as an agent that hangs does.
    held_close: Arc<tokio::sync::Notify>,
    holding_close: Arc<std::sync::atomic::AtomicBool>,
    /// Never takes a `session/cancel`.
    holding_cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Never lets go of an answer to the agent.
    holding_answers: Arc<std::sync::atomic::AtomicBool>,
    /// Never ends a start.
    holding_start: Arc<std::sync::atomic::AtomicBool>,
}

impl Adapter {
    fn order(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    fn calls(&self, method: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }

    fn answer(&self, method: &str, result: Value) {
        self.answers
            .lock()
            .unwrap()
            .insert(method.to_owned(), result);
    }

    fn hold_prompts(&self) {
        self.holding
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn release_prompt(&self) {
        self.held.notify_one();
    }

    fn hold_steering(&self) {
        self.holding_steer
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn release_steering(&self) {
        self.held_steer.notify_one();
    }

    fn hold_config(&self, hold: bool) {
        self.holding_config
            .store(hold, std::sync::atomic::Ordering::SeqCst);
    }

    fn release_config(&self) {
        self.held_config.notify_one();
    }

    async fn say_last_words(&self) {
        let last = self.last_words.lock().unwrap().take();
        if let Some((sink, event)) = last {
            sink.send(event).await.unwrap();
        }
    }

    /// Take no more answers, as an agent that stopped reading does.
    fn hold_answers(&self) {
        self.holding_answers
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn record(&self, method: &str, params: Value) {
        self.calls.lock().unwrap().push((method.to_owned(), params));
    }
}

impl ProviderRuntime for Adapter {
    async fn stored_chats(
        &self,
        _: ProviderKind,
        _: &AccountLaunch,
        _: crate::provider::StoredChatQuery<'_>,
    ) -> Result<crate::provider::StoredChats> {
        unreachable!("nothing imports chats here")
    }
    async fn start(&self, request: StartSession) -> Result<StartedSession> {
        self.record("start", json!({"resume": request.resume}));
        if self.holding_start.load(std::sync::atomic::Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let result = self.answers.lock().unwrap().get("start").cloned();
        if let Some(why) = result.as_ref().and_then(|result| result["refuse"].as_str()) {
            self.say_last_words().await;
            // A "then" answer is an agent whose next start works.
            if let Some(then) = result.as_ref().and_then(|result| result.get("then")) {
                self.answer("start", then.clone());
            }
            self.down.store(true, std::sync::atomic::Ordering::SeqCst);
            return Err(crate::AgentHostError::Provider(why.to_owned()));
        }
        self.down.store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(StartedSession {
            provider_session_id: format!("acp-{}", request.session_id),
            result: result.unwrap_or(Value::Null),
            reopens: true,
            takes_directories: true,
            takes_client_tools: true,
            mcp_servers: Vec::new(),
        })
    }
    async fn request(&self, _: &SessionId, method: &str, params: Value) -> Result<Value> {
        self.record(method, params.clone());
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(crate::AgentHostError::NotFound("agent session s1".into()));
        }
        if method == "session/prompt" && self.holding.load(std::sync::atomic::Ordering::SeqCst) {
            self.held.notified().await;
        }
        if method == "_session/steering"
            && self.holding_steer.load(std::sync::atomic::Ordering::SeqCst)
        {
            self.held_steer.notified().await;
        }
        if method.starts_with("session/set_")
            && self
                .holding_config
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.held_config.notified().await;
        }
        let answer = {
            let mut answers = self.answers.lock().unwrap();
            // An "options" answer is an agent that keeps its options: each set
            // changes one and answers with all of them.
            if let Some(options) = answers
                .get_mut(method)
                .and_then(|answer| answer.get_mut("options"))
                .and_then(Value::as_array_mut)
            {
                for option in options.iter_mut() {
                    if option["id"] == params["configId"] {
                        option["currentValue"] = params["value"].clone();
                    }
                }
                let options = Value::Array(options.clone());
                Some(json!({"configOptions": options}))
            } else {
                answers.get(method).cloned()
            }
        };
        if let Some(message) = answer
            .as_ref()
            .and_then(|answer| answer.get("refuse"))
            .and_then(Value::as_str)
        {
            return Err(crate::AgentHostError::Provider(message.to_owned()));
        }
        Ok(answer.unwrap_or(json!({})))
    }
    async fn notify(&self, _: &SessionId, method: &str, params: Value) -> Result<()> {
        self.record(method, params);
        if method == "session/cancel"
            && self
                .holding_cancel
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            std::future::pending::<()>().await;
        }
        Ok(())
    }
    async fn respond(
        &self,
        _: &SessionId,
        request_id: Value,
        outcome: std::result::Result<Value, Value>,
    ) -> Result<()> {
        self.record(
            "respond",
            json!({"id": request_id,
                "outcome": outcome.unwrap_or_else(|error| json!({"error": error}))}),
        );
        if self
            .holding_answers
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            std::future::pending::<()>().await;
        }
        match self.answers.lock().unwrap().get("respond") {
            Some(refused) => Err(crate::AgentHostError::Provider(refused.to_string())),
            None => Ok(()),
        }
    }
    async fn close(&self, _: &SessionId) -> Result<()> {
        self.record("close", Value::Null);
        self.say_last_words().await;
        if self.holding_close.load(std::sync::atomic::Ordering::SeqCst) {
            self.held_close.notified().await;
        }
        match self.answers.lock().unwrap().get("close") {
            Some(why) => Err(crate::AgentHostError::Provider(why.to_string())),
            None => Ok(()),
        }
    }
}

struct Accounts;

impl AccountResolver for Accounts {
    async fn resolve(
        &self,
        _: &OwnerId,
        _: ProviderKind,
        _: Option<&AccountId>,
    ) -> Result<AccountLaunch> {
        Ok(AccountLaunch {
            account_id: AccountId::new("default"),
            env: BTreeMap::default(),
        })
    }
}

type TestHost = Host<Store, Adapter, Accounts, AcpMapper>;

struct Fixture {
    host: TestHost,
    store: Store,
    adapter: Adapter,
    mapper: AcpMapper,
    events: mpsc::Receiver<ProviderEvent>,
    conn: Connection,
    next_id: i64,
    seq: i64,
    session: SessionId,
    chat: String,
}

impl Fixture {
    /// A host with one ready Claude session whose chat the client watches.
    async fn new() -> Self {
        Self::started_with(Value::Null).await
    }

    /// [`Self::new`], with the adapter's session result.
    async fn started_with(result: Value) -> Self {
        Self::build(Store::default()).await.start(result).await
    }

    /// Give the host its session, with the adapter's session result.
    async fn start(self, result: Value) -> Self {
        let mut fixture = self;
        fixture.adapter.answer("start", result);
        let created = fixture
            .call(
                "createSession",
                json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"]}),
            )
            .await;
        assert!(created.get("error").is_none(), "{created}");
        fixture
            .eventually(|f| f.adapter.calls("start").len() == 1)
            .await;
        fixture.watch().await;
        fixture
    }

    /// Let the host read the adapter's events itself, as a running host does.
    fn pump(&mut self) {
        let events = std::mem::replace(&mut self.events, mpsc::channel(1).1);
        self.host.run_provider_events(events);
    }

    /// Change session settings and feed the mapper the agent's answers.
    async fn change(&mut self, config: Value) {
        let changes = config.as_object().unwrap().len();
        self.dispatch_on(
            "ahp-session:/s1",
            json!({"type": "session/configChanged", "config": config}),
        )
        .await;
        for _ in 0..changes {
            self.feed_answer(CONFIG_RESULT_METHOD).await;
        }
    }

    fn setting(&self, key: &str) -> Value {
        self.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .and_then(|state| state.config)
            .and_then(|config| config.values.get(key).cloned())
            .unwrap_or_default()
    }

    /// A host that restored session `s1` from its index, with no adapter
    /// running yet.
    async fn restored() -> Self {
        let store = Store::default();
        let now = jiff::Timestamp::now();
        store.0.lock().unwrap().insert(
            SessionId::new("s1"),
            SessionRecord {
                id: SessionId::new("s1"),
                owner: OwnerId::new("alice"),
                provider: ProviderKind::Claude,
                account: None,
                provider_session_id: Some("acp-s1".into()),
                working_directories: vec!["/tmp/work".into()],
                title: None,
                created_at: now,
                updated_at: now,
                read_only: false,
            },
        );
        let mut fixture = Self::build(store).await;
        // Opening the chat would have the agent run for its history first.
        fixture.find_chat().await;
        fixture
    }

    async fn build(store: Store) -> Self {
        Self::build_with(store, super::CANCEL_TIMEOUT).await
    }

    async fn build_with(store: Store, cancel_timeout: Duration) -> Self {
        let (tx, events) = mpsc::channel(64);
        let adapter = Adapter::default();
        let mapper = AcpMapper::new(tx).with_cancel_timeout(cancel_timeout);
        let host = Host::new(
            Limits::default(),
            store.clone(),
            adapter.clone(),
            Accounts,
            mapper.clone(),
        );
        let conn = host.connect(OwnerId::new("alice"));
        let mut fixture = Self {
            host,
            store,
            adapter,
            mapper,
            events,
            conn,
            next_id: 0,
            seq: 0,
            session: SessionId::new("s1"),
            chat: String::new(),
        };
        fixture
            .call(
                "initialize",
                json!({"channel": "ahp-root://", "protocolVersions": ["1.1.0"], "clientId": "c1"}),
            )
            .await;
        fixture
    }

    /// Subscribe to the session and its default chat.
    async fn watch(&mut self) {
        self.find_chat().await;
        let chat = self.chat.clone();
        self.call("subscribe", json!({"channel": chat})).await;
    }

    /// Subscribe to the session, which names its default chat.
    async fn find_chat(&mut self) {
        let snapshot = self
            .call("subscribe", json!({"channel": "ahp-session:/s1"}))
            .await;
        self.chat = snapshot["result"]["snapshot"]["state"]["defaultChat"]
            .as_str()
            .unwrap()
            .to_owned();
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.conn.inbound.send(message.to_string()).await.unwrap();
        loop {
            let text = tokio::time::timeout(Duration::from_secs(5), self.conn.outbound.recv())
                .await
                .expect("answer in time")
                .expect("connection open");
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["id"] == id {
                return value;
            }
        }
    }

    async fn dispatch(&mut self, action: Value) {
        let chat = self.chat.clone();
        self.dispatch_on(&chat, action).await;
    }

    async fn dispatch_on(&mut self, channel: &str, action: Value) {
        self.seq += 1;
        let message = json!({
            "jsonrpc": "2.0",
            "method": "dispatchAction",
            "params": {"channel": channel, "clientSeq": self.seq, "action": action},
        });
        self.conn.inbound.send(message.to_string()).await.unwrap();
    }

    /// The chat has a client's answer, and the mapper has yet to hear of it.
    fn answer_in_chat(&self, action: &Value) -> StateAction {
        let action: StateAction = serde_json::from_value(action.clone()).unwrap();
        let dispatcher = self.host.dispatcher();
        dispatcher.dispatch(&self.chat, action.clone()).unwrap();
        action
    }

    async fn hear(&self, action: &StateAction) {
        let context = MapContext {
            provider: &self.adapter,
            dispatcher: &self.host.dispatcher(),
            session: &self.session,
        };
        let chat = &self.chat;
        self.mapper.client_action(context, chat, action).await;
    }

    /// Feed an adapter event to the mapper, as the host's event pump does.
    async fn feed(&self, event: ProviderEvent) {
        let dispatcher = self.host.dispatcher();
        let context = MapContext {
            provider: &self.adapter,
            dispatcher: &dispatcher,
            session: &self.session,
        };
        self.mapper.provider_event(context, event).await;
    }

    async fn update(&self, update: Value) {
        self.notify(
            "session/update",
            json!({"sessionId": "acp-s1", "update": update}),
        )
        .await;
    }

    async fn notify(&self, method: &str, params: Value) {
        self.feed(ProviderEvent::Notification {
            session_id: self.session.clone(),
            method: method.to_owned(),
            params,
        })
        .await;
    }

    async fn ask(&self, id: i64, method: &str, params: Value) {
        self.feed(ProviderEvent::Request {
            session_id: self.session.clone(),
            request_id: json!(id),
            method: method.to_owned(),
            params,
        })
        .await;
    }

    /// Feed the next answer the mapper sent itself.
    async fn feed_answer(&mut self, method: &str) -> Value {
        let event = tokio::time::timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("answer in time")
            .expect("events open");
        let ProviderEvent::Notification {
            method: got,
            params,
            ..
        } = &event
        else {
            unreachable!("unexpected event {event:?}");
        };
        assert_eq!(got, method);
        let params = params.clone();
        self.feed(event).await;
        params
    }

    fn chat_state(&self) -> ChatState {
        self.host.dispatcher().chat_state(&self.chat).unwrap()
    }

    fn acp_meta(&self) -> Value {
        let dispatcher = self.host.dispatcher();
        let state = dispatcher.session_state("ahp-session:/s1").unwrap();
        state
            .meta
            .and_then(|meta| meta.get("acp").cloned())
            .unwrap_or_default()
    }

    async fn eventually(&self, check: impl Fn(&Self) -> bool) {
        for _ in 0..200 {
            if check(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(check(self), "condition not met in time");
    }

    /// A client's message, whether or not it reaches the agent.
    async fn send_turn(&mut self, id: &str) {
        self.dispatch(json!({
            "type": "chat/turnStarted",
            "turnId": id,
            "startedAt": "2026-12-19T00:00:00Z",
            "message": {"text": "hi", "origin": {"kind": "user"}},
        }))
        .await;
    }

    async fn start_turn(&mut self, id: &str) {
        let prompts = self.adapter.calls("session/prompt").len();
        self.dispatch(json!({
            "type": "chat/turnStarted",
            "turnId": id,
            "startedAt": "2026-12-19T00:00:00Z",
            "message": {"text": "hi", "origin": {"kind": "user"}},
        }))
        .await;
        self.eventually(|f| f.adapter.calls("session/prompt").len() == prompts + 1)
            .await;
    }
}

fn text_chunk(kind: &str, body: &str) -> Value {
    json!({"sessionUpdate": kind, "content": {"type": "text", "text": body}})
}

fn tool_states(turn_parts: &[ResponsePart]) -> Vec<&ToolCallState> {
    turn_parts
        .iter()
        .filter_map(|part| match part {
            ResponsePart::ToolCall(call) => Some(&call.tool_call),
            _ => None,
        })
        .collect()
}

/// A client's approval of the running turn's first call, with the first option.
fn approval(f: &Fixture) -> Value {
    let turn = f.chat_state().active_turn.unwrap();
    let call = serde_json::to_value(tool_states(&turn.response_parts)[0]).unwrap();
    json!({"type": "chat/toolCallConfirmed", "turnId": turn.id, "toolCallId": call["toolCallId"],
        "approved": true, "confirmed": "user-action",
        "selectedOptionId": call["options"][0]["id"]})
}

#[tokio::test]
async fn a_turn_streams_text_reasoning_tools_and_usage() {
    let mut f = Fixture::new().await;
    f.adapter.answer(
        "session/prompt",
        json!({"stopReason": "end_turn", "usage": {"inputTokens": 12, "outputTokens": 5, "totalTokens": 17},
            "_meta": {"quota": {"model_usage": [{"model": "gpt", "token_count": {"totalTokens": 17}}]}}}),
    );
    f.start_turn("t1").await;
    assert_eq!(
        f.adapter.calls("session/prompt")[0]["prompt"],
        json!([{"type": "text", "text": "hi"}])
    );
    f.update(text_chunk("agent_thought_chunk", "thinking"))
        .await;
    f.update(text_chunk("agent_message_chunk", "Hello ")).await;
    f.update(text_chunk("agent_message_chunk", "world")).await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Run ls", "kind": "execute",
        "status": "in_progress", "rawInput": {"command": "ls", "description": "List files"},
    }))
    .await;
    f.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed",
        "content": [{"type": "content", "content": {"type": "text", "text": "a.txt"}}],
    }))
    .await;
    f.update(json!({"sessionUpdate": "usage_update", "used": 100, "size": 1000}))
        .await;
    assert!(Mapper::<Adapter>::is_working(&f.mapper, &f.session));
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert!(!Mapper::<Adapter>::is_working(&f.mapper, &f.session));

    let chat = f.chat_state();
    assert!(chat.active_turn.is_none());
    let turn = &chat.turns[0];
    assert_eq!(turn.id, "t1");
    assert_eq!(turn.state, TurnState::Complete);
    let parts = serde_json::to_value(&turn.response_parts).unwrap();
    assert_eq!(parts[0]["kind"], "reasoning");
    assert_eq!(parts[0]["content"], "thinking");
    assert_eq!(parts[1]["kind"], "markdown");
    assert_eq!(parts[1]["content"], "Hello world");
    let tools = tool_states(&turn.response_parts);
    assert!(
        matches!(tools[0], ToolCallState::Completed(done) if done.success),
        "tool call not completed: {:?}",
        tools[0]
    );
    let usage = serde_json::to_value(turn.usage.as_ref().unwrap()).unwrap();
    assert_eq!(usage["inputTokens"], 12);
    assert_eq!(usage["model"], "gpt");
    assert_eq!(usage["_meta"]["context"]["used"], 100);
}

#[tokio::test]
async fn a_permission_waits_for_the_client_and_answers_its_pick() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        7,
        "session/request_permission",
        json!({
            "sessionId": "acp-s1",
            "toolCall": {"toolCallId": "call-1", "title": "Write file", "rawInput": {"path": "a.txt"}},
            "options": [
                {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "no", "name": "Reject", "kind": "reject_once"},
            ],
        }),
    )
    .await;
    let active = f.chat_state().active_turn.unwrap();
    let tools = tool_states(&active.response_parts);
    assert!(
        matches!(tools[0], ToolCallState::PendingConfirmation(pending)
            if pending.options.as_ref().is_some_and(|options| options.len() == 3)),
        "not pending: {:?}",
        tools[0]
    );
    assert!(
        f.adapter.calls("respond").is_empty(),
        "the host never approves by itself"
    );
    f.dispatch(json!({
        "type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "call-1",
        "approved": true, "selectedOptionId": "always",
    }))
    .await;
    f.eventually(|f| !f.adapter.calls("respond").is_empty())
        .await;
    assert_eq!(
        f.adapter.calls("respond")[0],
        json!({"id": 7, "outcome": {"outcome": {"outcome": "selected", "optionId": "always"}}})
    );
}

#[tokio::test]
async fn a_form_question_is_asked_again_until_its_answers_fit() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        9,
        "elicitation/create",
        json!({
            "sessionId": "acp-s1", "mode": "form", "message": "Pick a color",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "color": {"type": "string", "enum": ["red", "blue"]},
                    "count": {"type": "integer", "minimum": 1},
                },
                "required": ["color", "count"],
            },
        }),
    )
    .await;
    let request = |f: &Fixture| {
        let active = f.chat_state().active_turn.unwrap();
        active
            .response_parts
            .iter()
            .rev()
            .find_map(|part| match part {
                ResponsePart::InputRequest(input) => {
                    Some(serde_json::to_value(&input.request).unwrap())
                }
                _ => None,
            })
            .unwrap()
    };
    let first = request(&f);
    assert_eq!(first["questions"][0]["kind"], "single-select");
    assert_eq!(first["questions"][1]["kind"], "integer");
    let id = first["id"].as_str().unwrap().to_owned();
    let color = json!({"state": "submitted", "value": {"kind": "selected", "value": "blue"}});
    f.dispatch(json!({
        "type": "chat/inputCompleted", "requestId": id, "response": "accept",
        "answers": {"color": color},
    }))
    .await;
    // Refused, so the question is still open.
    let none = json!({"state": "submitted", "value": {"kind": "number", "value": 0}});
    f.dispatch(json!({
        "type": "chat/inputCompleted", "requestId": id, "response": "accept",
        "answers": {"color": color, "count": none},
    }))
    .await;
    f.eventually(|f| request(f)["id"] != id).await;
    let again = request(&f);
    assert_eq!(again["message"], "Please fix: count must be at least 1.");
    assert_eq!(again["answers"]["color"]["state"], "draft");
    let count = json!({"state": "submitted", "value": {"kind": "number", "value": 3}});
    f.dispatch(json!({
        "type": "chat/inputCompleted", "requestId": again["id"], "response": "accept",
        "answers": {"color": color, "count": count},
    }))
    .await;
    f.eventually(|f| !f.adapter.calls("respond").is_empty())
        .await;
    assert_eq!(
        f.adapter.calls("respond")[0],
        json!({"id": 9, "outcome": {"action": "accept", "content": {"color": "blue", "count": 3}}})
    );
}

/// The web client sends typed text without a choice as a skipped answer.
#[tokio::test]
async fn typed_text_answers_a_choice_that_only_requires_text() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        9,
        "elicitation/create",
        json!({
            "sessionId": "acp-s1", "mode": "form", "message": "Pick a color",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "color": {"type": "string", "enum": ["red", "blue"]},
                    "color_custom": {"type": "string"},
                },
                "required": ["color_custom"],
            },
        }),
    )
    .await;
    let turn = json!(f.chat_state().active_turn.unwrap().response_parts);
    let request = &turn[0]["request"];
    assert_eq!(request["questions"][0]["required"], true, "{turn}");
    f.dispatch(json!({
        "type": "chat/inputCompleted", "requestId": request["id"], "response": "accept",
        "answers": {"color": {"state": "skipped", "freeformValues": ["Purple"]}},
    }))
    .await;
    f.eventually(|f| !f.adapter.calls("respond").is_empty())
        .await;
    assert_eq!(
        f.adapter.calls("respond")[0]["outcome"],
        json!({"action": "accept", "content": {"color_custom": "Purple"}})
    );
}

#[tokio::test]
async fn a_cancelled_turn_ignores_what_the_agent_still_sends() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| !f.adapter.calls("session/cancel").is_empty())
        .await;
    f.update(text_chunk("agent_message_chunk", "late")).await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].state, TurnState::Cancelled);
    assert_eq!(chat.turns[0].response_parts.len(), 0);
}

#[tokio::test]
async fn a_late_plan_update_after_a_cancel_opens_no_turn() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| !f.adapter.calls("session/cancel").is_empty())
        .await;
    f.update(
        json!({"sessionUpdate": "plan_update", "plan": {"type": "items", "entries": [
            {"content": "late step", "priority": "medium", "status": "pending"},
        ]}}),
    )
    .await;
    f.update(json!({"sessionUpdate": "plan_removed"})).await;
    f.update(text_chunk("agent_message_chunk", "late")).await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert_eq!(chat.turns.len(), 1);
    assert!(chat.active_turn.is_none());
    assert_eq!(chat.turns[0].response_parts.len(), 0);
}

#[tokio::test]
async fn a_steer_ends_the_turn_and_opens_one_carrying_the_message() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(text_chunk("agent_message_chunk", "counting"))
        .await;
    f.dispatch(json!({
        "type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": "stop at 3", "origin": {"kind": "user"}},
    }))
    .await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    assert_eq!(
        f.adapter.calls("_session/steering")[0]["prompt"],
        json!([{"type": "text", "text": "stop at 3"}])
    );
    let chat = f.chat_state();
    assert_eq!(chat.turns[0].id, "t1");
    assert_eq!(chat.turns[0].state, TurnState::Complete);
    let active = chat.active_turn.unwrap();
    assert_eq!(active.message.text, "stop at 3");
    assert!(chat.steering_message.is_none());
    // The agent's answer to the first prompt ends the turn the steer opened.
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert!(chat.active_turn.is_none());
    assert_eq!(chat.turns.len(), 2);
}

fn pending(kind: &str, id: &str, text: &str) -> Value {
    json!({
        "type": "chat/pendingMessageSet", "kind": kind, "id": id,
        "message": {"text": text, "origin": {"kind": "user"}},
    })
}

#[tokio::test]
async fn a_steer_split_leaves_queued_messages_for_the_prompts_end() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(pending("queued", "q1", "after")).await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().message.text, "stop at 3");
    assert_eq!(chat.queued_messages.unwrap()[0].id, "q1");
    // The prompt's own end starts the queued message.
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    assert_eq!(
        f.adapter.calls("session/prompt")[1]["prompt"][0]["text"],
        "after"
    );
}

#[tokio::test]
async fn steering_a_restored_idle_session_reattaches_and_starts_a_turn() {
    let mut f = Fixture::restored().await;
    f.dispatch(pending("steering", "p1", "pick this up")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.adapter.calls("start")[0], json!({"resume": "acp-s1"}));
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().message.text, "pick this up");
}

#[tokio::test]
async fn a_turn_started_during_a_cancel_waits_for_the_old_prompt() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-19T00:00:01Z",
        "message": {"text": "again", "origin": {"kind": "user"}},
    }))
    .await;
    f.eventually(|f| {
        f.chat_state()
            .active_turn
            .is_some_and(|turn| turn.id == "t2")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
    f.update(text_chunk("agent_message_chunk", "late")).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    f.update(text_chunk("agent_message_chunk", "fresh")).await;
    let parts = serde_json::to_value(f.chat_state().active_turn.unwrap().response_parts).unwrap();
    assert_eq!(parts.as_array().unwrap().len(), 1);
    assert_eq!(parts[0]["content"], "fresh");
}

#[tokio::test]
async fn an_open_form_holds_a_steer_split_until_it_is_answered() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.ask(
        4,
        "elicitation/create",
        json!({
            "mode": "form", "message": "Name?",
            "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
        }),
    )
    .await;
    f.dispatch(pending("steering", "p1", "hurry")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    assert_eq!(f.chat_state().active_turn.unwrap().id, "t1");
    let id = f
        .chat_state()
        .active_turn
        .unwrap()
        .response_parts
        .iter()
        .find_map(|part| match part {
            ResponsePart::InputRequest(input) => Some(input.request.id.clone()),
            _ => None,
        });
    let name = json!({"state": "submitted", "value": {"kind": "text", "value": "Ada"}});
    f.dispatch(json!({
        "type": "chat/inputCompleted", "requestId": id, "response": "accept", "answers": {"name": name},
    }))
    .await;
    f.eventually(|f| !f.adapter.calls("respond").is_empty())
        .await;
    // The answer itself lets the held split run.
    f.eventually(|f| {
        f.chat_state()
            .turns
            .first()
            .is_some_and(|turn| turn.id == "t1")
    })
    .await;
    assert_eq!(f.chat_state().active_turn.unwrap().message.text, "hurry");
}

#[tokio::test]
async fn a_held_steer_still_splits_when_the_prompt_ends_first() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.ask(
        4,
        "elicitation/create",
        json!({
            "mode": "form", "message": "Name?",
            "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
        }),
    )
    .await;
    f.dispatch(pending("steering", "p1", "hurry")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert!(chat.active_turn.is_none());
    assert_eq!(chat.turns.len(), 2);
    assert_eq!(chat.turns[1].message.text, "hurry");
}

#[tokio::test]
async fn cancelling_a_steered_turn_waits_for_the_original_prompt() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    let steered = f.chat_state().active_turn.unwrap().id;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": steered, "duration": 1}))
        .await;
    f.eventually(|f| !f.adapter.calls("session/cancel").is_empty())
        .await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t3", "startedAt": "2026-12-19T00:00:02Z",
        "message": {"text": "next", "origin": {"kind": "user"}},
    }))
    .await;
    f.eventually(|f| {
        f.chat_state()
            .active_turn
            .is_some_and(|turn| turn.id == "t3")
    })
    .await;
    f.adapter.release_prompt();
    // The original prompt's answer carries t1 and frees the waiting turn.
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
}

#[tokio::test]
async fn a_prompt_cut_by_an_exit_is_left_to_the_host() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.notify(
        PROMPT_RESULT_METHOD,
        json!({"turnId": "t1", "error": "adapter exited", "exited": true}),
    )
    .await;
    assert_eq!(f.chat_state().active_turn.unwrap().id, "t1");
}

#[tokio::test]
async fn a_resumed_turn_prompts_again_and_keeps_its_parts() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(text_chunk("agent_message_chunk", "before")).await;
    let failed = serde_json::from_value(json!({
        "type": "chat/error", "turnId": "t1", "duration": 1,
        "part": {"kind": "error", "error": {"errorType": "providerExited", "message": "gone"}, "resumable": true},
    }))
    .unwrap();
    let chat = f.chat.clone();
    f.host.dispatcher().dispatch(&chat, failed).unwrap();
    f.feed(ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "gone".into(),
    })
    .await;
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    assert_eq!(
        f.adapter.calls("session/prompt")[1]["prompt"][0]["text"],
        "hi"
    );
    f.update(text_chunk("agent_message_chunk", "after")).await;
    let parts = serde_json::to_value(f.chat_state().active_turn.unwrap().response_parts).unwrap();
    let ids: Vec<&str> = parts
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["id"].as_str())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test]
async fn a_cancel_sent_right_after_a_turn_reaches_the_agent_after_its_prompt() {
    let f = Fixture::new().await;
    f.adapter.hold_prompts();
    let dispatcher = f.host.dispatcher();
    // Straight to the mapper: the host drops a turn stopped before its turn
    // came, and then no prompt goes out at all.
    for action in [
        json!({"type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-19T00:00:00Z",
            "message": {"text": "hi", "origin": {"kind": "user"}}}),
        json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}),
    ] {
        let context = MapContext {
            provider: &f.adapter,
            dispatcher: &dispatcher,
            session: &f.session,
        };
        let action = serde_json::from_value(action).unwrap();
        f.mapper.client_action(context, &f.chat, &action).await;
    }
    assert_eq!(
        f.adapter
            .order()
            .into_iter()
            .filter(|call| call != "start")
            .collect::<Vec<_>>(),
        ["session/prompt", "session/cancel"]
    );
}

#[tokio::test]
async fn cancelling_drops_a_steer_held_for_an_answer() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.ask(
        4,
        "elicitation/create",
        json!({
            "mode": "form", "message": "Name?",
            "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
        }),
    )
    .await;
    f.dispatch(pending("steering", "p1", "hurry")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| !f.adapter.calls("session/cancel").is_empty())
        .await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.start_turn("t2").await;
    f.update(text_chunk("agent_message_chunk", "fresh")).await;
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().id, "t2");
    assert_eq!(chat.turns.len(), 1);
}

#[test]
fn a_required_custom_answer_is_asked_for_on_its_own() {
    let params = json!({
        "mode": "form",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "color": {"type": "string", "enum": ["red", "blue"]},
                "color_custom": {"type": "string"},
            },
            "required": ["color_custom"],
        },
    });
    let plan = super::elicitation::plan_form(&params, "f1").unwrap();
    let answers =
        json!({"color": {"state": "submitted", "value": {"kind": "selected", "value": "red"}}});
    let folded = super::elicitation::content_from(&plan.fields, answers.as_object().unwrap());
    assert_eq!(
        folded,
        super::elicitation::Folded::Missing("color_custom".to_owned())
    );
}

#[tokio::test]
async fn a_late_steering_answer_does_not_split_the_next_turn() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.notify(
        STEER_RESULT_METHOD,
        json!({"pendingId": "p1", "message": {"text": "old", "origin": {"kind": "user"}},
               "origin": "t0", "result": {"outcome": "injected"}}),
    )
    .await;
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().id, "t1");
    assert_eq!(chat.turns.len(), 0);
}

#[tokio::test]
async fn disposing_a_session_forgets_its_mapper_state() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    assert!(f.mapper.lock().contains_key(&f.session));
    f.call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    f.eventually(|f| !f.mapper.lock().contains_key(&f.session))
        .await;
}

#[test]
fn a_folded_free_text_answer_keeps_its_length_limits() {
    let params = json!({
        "mode": "form",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "color": {"type": "string", "enum": ["red", "blue"]},
                "color_custom": {"type": "string", "minLength": 3},
            },
        },
    });
    let plan = super::elicitation::plan_form(&params, "f1").unwrap();
    let answers = json!({"color": {"state": "submitted", "value": {"kind": "selected", "value": "red", "freeformValues": ["x"]}}});
    let folded = super::elicitation::content_from(&plan.fields, answers.as_object().unwrap());
    assert!(
        matches!(folded, super::elicitation::Folded::Invalid(problem) if problem.starts_with("color_custom"))
    );
}

#[test]
fn a_form_with_one_question_keeps_its_message() {
    let shown = |question: Value| {
        let params = json!({
            "mode": "form",
            "message": "Delete 3 files?",
            "requestedSchema": {"type": "object", "properties": {"branch": question}},
        });
        let plan = super::elicitation::plan_form(&params, "f1").unwrap();
        let asked = plan.request["questions"][0]["message"].clone();
        (plan.request["message"].clone(), asked)
    };
    let described = json!({"type": "string", "description": "Branch name"});
    assert_eq!(
        shown(described),
        (json!("Delete 3 files?"), json!("Branch name"))
    );
    // Said once, by the question when that has no words of its own.
    for same in [
        json!({"type": "string"}),
        json!({"type": "string", "description": "Delete 3 files?"}),
    ] {
        assert_eq!(shown(same), (Value::Null, json!("Delete 3 files?")));
    }
}

#[test]
fn a_submitted_empty_selection_is_an_answer() {
    let params = json!({
        "mode": "form",
        "requestedSchema": {
            "type": "object",
            "properties": {"tags": {"type": "array", "items": {"enum": ["a", "b"]}}},
            "required": ["tags"],
        },
    });
    let plan = super::elicitation::plan_form(&params, "f1").unwrap();
    let answers =
        json!({"tags": {"state": "submitted", "value": {"kind": "selected-many", "value": []}}});
    let folded = super::elicitation::content_from(&plan.fields, answers.as_object().unwrap());
    let mut content = serde_json::Map::new();
    content.insert("tags".to_owned(), json!([]));
    assert_eq!(folded, super::elicitation::Folded::Content(content));
}

/// The agent tells the text of an attached chat with the message it came with.
#[tokio::test]
async fn a_replayed_message_shows_its_attached_chat_and_not_its_text() {
    let f = Fixture::new().await;
    let other = crate::AttachedChat {
        resource: "ahp-chat:/other".into(),
        end_turn: Some("u1".into()),
        text: "User: long ago".into(),
        cut: false,
    };
    let block = crate::side_chat::attached(&other, "Other", 1_000);
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "what was that?"))
        .await;
    f.update(text_chunk("user_message_chunk", &block)).await;
    f.update(text_chunk("agent_message_chunk", "this")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let message = serde_json::to_value(&f.chat_state().turns[0].message).unwrap();
    assert_eq!(message["text"], "what was that?");
    assert_eq!(
        message["attachments"],
        json!([{"type": "chat", "label": "Other", "resource": "ahp-chat:/other"}])
    );
}

#[tokio::test]
async fn a_load_replay_becomes_the_chats_past_turns() {
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "first ")).await;
    f.update(text_chunk("user_message_chunk", "question")).await;
    f.update(text_chunk("agent_message_chunk", "first answer"))
        .await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "old-1", "title": "Read a.txt",
        "kind": "read", "status": "completed",
    }))
    .await;
    f.update(text_chunk("user_message_chunk", "second")).await;
    f.update(text_chunk("agent_message_chunk", "second answer"))
        .await;
    assert!(f.chat_state().turns.is_empty(), "history lands at once");
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let chat = f.chat_state();
    assert_eq!(chat.turns.len(), 2);
    assert_eq!(chat.turns[0].message.text, "first question");
    // The replay does not say when they ran, so neither does Labby.
    for turn in &chat.turns {
        assert_eq!((&turn.started_at, turn.duration), (&None, None));
    }
    assert_eq!(chat.turns[0].state, TurnState::Complete);
    assert_eq!(chat.turns[1].message.text, "second");
    assert_eq!(tool_states(&chat.turns[0].response_parts).len(), 1);
    let parts = serde_json::to_value(&chat.turns[1].response_parts).unwrap();
    assert_eq!(parts[0]["content"], "second answer");
    // A reattach replays again; the turns on screen stay as they are.
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "first question"))
        .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns.len(), 2);
}

#[tokio::test]
async fn a_notice_in_a_turn_becomes_a_system_notification() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t1").await;
    f.update(text_chunk("agent_message_chunk", "Working")).await;
    f.update(json!({"sessionUpdate": "notice", "severity": "warning", "title": "Lost the connection", "description": "Reconnecting"}))
        .await;
    f.update(text_chunk("agent_message_chunk", "Done")).await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let parts = serde_json::to_value(&f.chat_state().turns[0].response_parts).unwrap();
    assert_eq!(parts[1]["kind"], "systemNotification");
    assert_eq!(parts[1]["content"], "Lost the connection\n\nReconnecting");
    assert_eq!(parts[1]["_meta"]["acp"]["notice"]["severity"], "warning");
    // Text after the notice opens a part of its own.
    assert_eq!(parts[2]["content"], "Done");
    // Outside a turn a notice still reaches clients.
    f.update(json!({"sessionUpdate": "notice", "severity": "info", "title": "Idle"}))
        .await;
    assert_eq!(f.acp_meta()["params"]["update"]["title"], "Idle");
}

#[tokio::test]
async fn modes_and_config_options_become_the_session_config_both_ways() {
    let mut f = Fixture::started_with(json!({
        "sessionId": "acp-s1",
        "modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]},
        "configOptions": [
            {"id": "model", "name": "Model", "type": "select", "currentValue": "opus",
             "options": [{"value": "opus", "name": "Opus", "description": "For hard work"}, {"group": "older", "name": "Older", "options": [{"value": "sonnet", "name": "Sonnet"}]}]},
            {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": false},
        ],
    }))
    .await;
    let config = |f: &Fixture| {
        f.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .unwrap()
            .config
            .unwrap()
    };
    let schema = serde_json::to_value(&config(&f).schema).unwrap();
    assert_eq!(
        schema["properties"]["mode"]["enum"],
        json!(["default", "plan"])
    );
    assert_eq!(
        schema["properties"]["model"]["enum"],
        json!(["opus", "sonnet"])
    );
    assert_eq!(
        schema["properties"]["model"]["enumDescriptions"],
        json!(["For hard work", ""])
    );
    assert!(schema["properties"]["mode"]["enumDescriptions"].is_null());
    assert_eq!(schema["properties"]["fast"]["type"], "boolean");
    assert_eq!(
        serde_json::to_value(&config(&f).values).unwrap(),
        json!({"mode": "default", "model": "opus", "fast": false})
    );

    // A client's change goes to the agent.
    f.change(json!({"mode": "plan"})).await;
    f.eventually(|f| !f.adapter.calls("session/set_mode").is_empty())
        .await;
    assert_eq!(f.adapter.calls("session/set_mode")[0]["modeId"], "plan");
    f.change(json!({"fast": true})).await;
    f.eventually(|f| !f.adapter.calls("session/set_config_option").is_empty())
        .await;
    assert_eq!(
        f.adapter.calls("session/set_config_option")[0],
        json!({"configId": "fast", "type": "boolean", "value": true})
    );

    // A refused change goes back to the agent's value, and the refusal shows.
    f.adapter.answer(
        "session/set_config_option",
        json!({"refuse": "no such model"}),
    );
    f.change(json!({"model": "sonnet"})).await;
    f.eventually(|f| f.acp_meta()["configId"] == "model").await;
    assert_eq!(config(&f).values["model"], json!("opus"));
    assert!(
        f.acp_meta()["error"]
            .as_str()
            .unwrap()
            .contains("no such model")
    );

    // The agent's own changes come back as config values.
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "default"}))
        .await;
    f.update(json!({"sessionUpdate": "config_option_update", "configOptions": [{"id": "model", "type": "select", "currentValue": "sonnet", "options": []}]})).await;
    assert_eq!(config(&f).values["mode"], json!("default"));
    assert_eq!(config(&f).values["model"], json!("sonnet"));
}

#[tokio::test]
async fn a_change_of_several_options_keeps_each_confirmed_value() {
    let options = json!([
        {"id": "model", "name": "Model", "type": "select", "currentValue": "opus",
         "options": [{"value": "opus", "name": "Opus"}, {"value": "sonnet", "name": "Sonnet"}]},
        {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": false},
    ]);
    let mut f =
        Fixture::started_with(json!({"sessionId": "acp-s1", "configOptions": options})).await;
    f.adapter
        .answer("session/set_config_option", json!({"options": options}));
    f.change(json!({"fast": true, "model": "sonnet"})).await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 2)
        .await;
    let values = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap()
        .config
        .unwrap()
        .values;
    assert_eq!(values.get("model"), Some(&json!("sonnet")), "{values:?}");
    assert_eq!(values.get("fast"), Some(&json!(true)), "{values:?}");
}

#[tokio::test]
async fn an_option_the_agent_adds_later_joins_the_session_config() {
    let mut f = Fixture::started_with(json!({
        "sessionId": "acp-s1",
        "modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]},
        "configOptions": [{"id": "fast", "name": "Fast", "type": "boolean", "currentValue": false}],
    }))
    .await;
    f.update(
        json!({"sessionUpdate": "config_option_update", "configOptions": [
            {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": false},
            {"id": "model", "name": "Model", "type": "select", "currentValue": "opus",
             "options": [{"value": "opus", "name": "Opus"}, {"value": "sonnet", "name": "Sonnet"}]},
        ]}),
    )
    .await;
    let state = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap();
    let schema = serde_json::to_value(&state.config.as_ref().unwrap().schema).unwrap();
    assert_eq!(
        schema["properties"]["model"]["enum"],
        json!(["opus", "sonnet"])
    );
    assert_eq!(state.config.unwrap().values["model"], json!("opus"));
    // A mode changed since the start survives the next options update.
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    f.update(
        json!({"sessionUpdate": "config_option_update", "configOptions": [
            {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": true},
            {"id": "model", "name": "Model", "type": "select", "currentValue": "opus",
             "options": [{"value": "opus", "name": "Opus"}, {"value": "sonnet", "name": "Sonnet"}]},
        ]}),
    )
    .await;
    let values = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap()
        .config
        .unwrap()
        .values;
    assert_eq!(values["mode"], json!("plan"), "{values:?}");
    assert_eq!(values["fast"], json!(true));
    // The new option can be changed, and goes to the agent as a select.
    f.change(json!({"model": "sonnet"})).await;
    f.eventually(|f| !f.adapter.calls("session/set_config_option").is_empty())
        .await;
    assert_eq!(
        f.adapter.calls("session/set_config_option")[0],
        json!({"configId": "model", "value": "sonnet"})
    );
}

#[tokio::test]
async fn an_option_a_set_answer_adds_can_be_set_and_an_empty_list_clears_the_config() {
    let mut f = Fixture::started_with(json!({
        "sessionId": "acp-s1",
        "configOptions": [{"id": "fast", "name": "Fast", "type": "boolean", "currentValue": false}],
    }))
    .await;
    f.adapter.answer(
        "session/set_config_option",
        json!({"configOptions": [
            {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": true},
            {"id": "effort", "name": "Effort", "type": "select", "currentValue": "low",
             "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
        ]}),
    );
    f.change(json!({"fast": true})).await;
    let config = |f: &Fixture| {
        f.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .unwrap()
            .config
            .unwrap()
    };
    f.eventually(|f| config(f).schema.properties.contains_key("effort"))
        .await;
    f.adapter.answer("session/set_config_option", json!({}));
    f.change(json!({"effort": "high"})).await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 2)
        .await;
    assert_eq!(
        f.adapter.calls("session/set_config_option")[1]["configId"],
        "effort"
    );

    // The agent drops every option: the session has no settings left.
    f.update(json!({"sessionUpdate": "config_option_update", "configOptions": []}))
        .await;
    assert!(config(&f).schema.properties.is_empty());
}

#[tokio::test]
async fn plan_updates_and_compactions_show_in_the_turn() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "plan_update", "plan": {"type": "items", "planId": "p1",
        "entries": [{"content": "Read the code", "status": "in_progress", "priority": "high"}]}}),
    )
    .await;
    for status in ["in_progress", "in_progress", "completed"] {
        f.update(
            json!({"sessionUpdate": "compaction_update", "compactionId": "c1", "status": status}),
        )
        .await;
    }
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let parts = serde_json::to_value(&f.chat_state().turns[0].response_parts).unwrap();
    let parts = parts.as_array().unwrap();
    assert!(
        parts[0]["toolCall"].to_string().contains("Read the code"),
        "{}",
        parts[0]
    );
    let notes: Vec<&Value> = parts
        .iter()
        .filter(|part| part["kind"] == "systemNotification")
        .map(|part| &part["content"])
        .collect();
    // The repeated in_progress upsert shows once.
    assert_eq!(
        notes,
        ["Compacting the conversation", "Compacted the conversation"]
    );
}

#[tokio::test]
async fn titles_map_and_everything_else_passes_through() {
    let f = Fixture::new().await;
    f.update(json!({"sessionUpdate": "session_info_update", "title": "Fix the build"}))
        .await;
    let state = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap();
    assert_eq!(state.title, "Fix the build");
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    assert_eq!(f.acp_meta()["params"]["update"]["currentModeId"], "plan");
    f.ask(3, "fs/read_text_file", json!({"path": "/etc/hosts"}))
        .await;
    f.eventually(|f| f.acp_meta()["params"]["requestId"] == 3)
        .await;
}

#[test]
fn messages_become_prompts_with_their_attachments() {
    let message = json!({
        "text": "look",
        "origin": {"kind": "user"},
        "attachments": [
            {"type": "resource", "label": "notes", "uri": "file:///tmp/notes.md"},
            {"type": "embeddedResource", "label": "shot", "data": "aGk=", "contentType": "image/png"},
        ],
    });
    let blocks = super::prompt::to_acp_prompt(&message, &Default::default(), &[]).unwrap();
    assert_eq!(
        blocks[1],
        json!({"type": "resource_link", "uri": "file:///tmp/notes.md", "name": "notes"})
    );
    assert_eq!(blocks[2]["type"], "image");
    assert!(super::prompt::to_acp_prompt(&json!({"text": ""}), &Default::default(), &[]).is_err());
}

#[tokio::test]
async fn a_failed_load_shows_none_of_its_partial_history() {
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "half")).await;
    f.update(text_chunk("agent_message_chunk", "replayed"))
        .await;
    f.notify(HISTORY_LOADED_METHOD, json!({"failed": true}))
        .await;
    assert!(f.chat_state().turns.is_empty(), "no half-replayed turns");
}

#[tokio::test]
async fn a_tool_asked_again_holds_a_steer_until_its_second_answer() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let ask = |id| async move {
        (
            id,
            json!({
                "sessionId": "acp-s1",
                "toolCall": {"toolCallId": "call-1", "title": "Write file"},
                "options": [
                    {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "no", "name": "Reject", "kind": "reject_once"},
                ],
            }),
        )
    };
    let (id, params) = ask(7).await;
    f.ask(id, "session/request_permission", params).await;
    f.dispatch(approval(&f)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    let (id, params) = ask(8).await;
    f.ask(id, "session/request_permission", params).await;
    let active = f.chat_state().active_turn.unwrap();
    assert!(
        matches!(
            tool_states(&active.response_parts)[0],
            ToolCallState::PendingConfirmation(_)
        ),
        "the second ask waits on the client"
    );
    f.dispatch(json!({
        "type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": "stop at 3", "origin": {"kind": "user"}},
    }))
    .await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    assert!(
        f.chat_state().turns.is_empty(),
        "the split waits for the answer"
    );
    f.dispatch(approval(&f)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 2)
        .await;
    assert_eq!(f.adapter.calls("respond")[1]["id"], 8);
    // The approved call still runs, so the split waits for it to finish.
    assert!(f.chat_state().turns.is_empty(), "the tool is still running");
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed"}),
    )
    .await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
}

/// A chat shows one approval per tool call, so the next one waits for the
/// answer to the first instead of taking its place.
#[tokio::test]
async fn two_asks_about_one_call_are_answered_in_turn() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let ask = |option: &str| {
        json!({
            "sessionId": "acp-s1",
            "toolCall": {"toolCallId": "call-1", "title": "Run it"},
            "options": [{"optionId": option, "name": "Allow", "kind": "allow_once"}],
        })
    };
    for (id, option) in [(7, "first"), (8, "second"), (9, "third")] {
        f.ask(id, "session/request_permission", ask(option)).await;
    }
    // The agent withdraws one that no client has seen.
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 8, "method": "session/request_permission", "withdrawn": true}),
    )
    .await;
    for answered in 1..=2 {
        let active = f.chat_state().active_turn.unwrap();
        assert!(matches!(
            tool_states(&active.response_parts)[0],
            ToolCallState::PendingConfirmation(_)
        ));
        f.dispatch(approval(&f)).await;
        f.eventually(|f| f.adapter.calls("respond").len() == answered)
            .await;
    }
    let chosen = |id: u64, option: &str| json!({"id": id, "outcome": {"outcome": {"outcome": "selected", "optionId": option}}});
    assert_eq!(
        f.adapter.calls("respond"),
        [chosen(7, "first"), chosen(9, "third")]
    );
}

/// The next approval also comes up when the open one is withdrawn.
#[tokio::test]
async fn a_withdrawn_ask_makes_way_for_the_next_about_its_call() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let params = json!({
        "sessionId": "acp-s1",
        "toolCall": {"toolCallId": "call-1", "title": "Run it"},
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}],
    });
    f.ask(7, "session/request_permission", params.clone()).await;
    f.ask(8, "session/request_permission", params).await;
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 7, "method": "session/request_permission", "withdrawn": true}),
    )
    .await;
    f.dispatch(approval(&f)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(f.adapter.calls("respond")[0]["id"], 8);
}

#[tokio::test]
async fn a_steered_prompts_usage_keeps_the_new_turns_context() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.answer(
        "session/prompt",
        json!({"stopReason": "end_turn", "usage": {"inputTokens": 12, "outputTokens": 5, "totalTokens": 17}}),
    );
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({
        "type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": "stop at 3", "origin": {"kind": "user"}},
    }))
    .await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.update(json!({"sessionUpdate": "usage_update", "used": 100, "size": 1000}))
        .await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let chat = f.chat_state();
    let usage = serde_json::to_value(chat.turns[1].usage.as_ref().unwrap()).unwrap();
    assert_eq!(usage["inputTokens"], 12);
    assert_eq!(usage["_meta"]["context"]["used"], 100);
}

/// codex-acp counts tokens without the model, which only the answer names.
#[tokio::test]
async fn the_answer_names_the_model_of_tokens_counted_without_one() {
    let mut f = Fixture::new().await;
    f.adapter.answer(
        "session/prompt",
        json!({"stopReason": "end_turn", "_meta": {"quota": {"model_usage": [{"model": "gpt"}]}}}),
    );
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "token_usage", "usage": {"inputTokens": 11, "outputTokens": 7}}),
    )
    .await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let usage = serde_json::to_value(f.chat_state().turns[0].usage.as_ref().unwrap()).unwrap();
    assert_eq!(usage["model"], "gpt");
    assert_eq!(usage["inputTokens"], 11, "counted once");
    assert_eq!(usage["_meta"]["tokenUsage"][0]["model"], "gpt");
    assert!(usage["_meta"].get("acp").is_none());
}

#[tokio::test]
async fn a_rejected_message_during_a_cancel_still_drops_the_old_output() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-19T00:00:01Z",
        "message": {"text": "", "origin": {"kind": "user"}},
    }))
    .await;
    f.eventually(|f| f.chat_state().turns.len() == 2).await;
    f.update(text_chunk("agent_message_chunk", "late")).await;
    assert!(
        f.chat_state().active_turn.is_none(),
        "late output opens no turn"
    );
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert!(f.chat_state().active_turn.is_none());
}

#[tokio::test]
async fn an_attachment_only_message_keeps_its_place_in_a_replay() {
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "first")).await;
    f.update(text_chunk("agent_message_chunk", "first answer"))
        .await;
    f.update(json!({
        "sessionUpdate": "user_message_chunk",
        "content": {"type": "image", "mimeType": "image/png", "data": "AAAA"},
    }))
    .await;
    f.update(text_chunk("agent_message_chunk", "about the picture"))
        .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let chat = f.chat_state();
    assert_eq!(chat.turns.len(), 2);
    let parts = serde_json::to_value(&chat.turns[1].response_parts).unwrap();
    assert_eq!(parts[0]["content"], "about the picture");
}

#[tokio::test]
async fn an_idle_steer_beside_a_waiting_queued_message_starts_one_turn() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(pending("queued", "q1", "later")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(f.chat_state().queued_messages.unwrap()[0].id, "q1");
    f.dispatch(pending("steering", "p1", "now")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 2);
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().message.text, "now");
    assert_eq!(chat.queued_messages.unwrap()[0].id, "q1");
}

#[test]
fn a_tool_result_keeps_its_resources() {
    let blocks = super::turns::content_blocks(&json!({"content": [
        {"type": "content", "content": {"type": "resource_link", "uri": "file:///tmp/report.txt", "name": "report", "mimeType": "text/plain", "size": 12}},
        {"type": "content", "content": {"type": "resource", "resource": {"uri": "file:///tmp/a.txt", "text": "inline"}}},
        {"type": "content", "content": {"type": "resource", "resource": {"uri": "file:///tmp/b.bin", "blob": "AAAA"}}},
    ]}));
    assert_eq!(
        blocks,
        vec![
            json!({"type": "resource", "uri": "file:///tmp/report.txt", "contentType": "text/plain", "sizeHint": 12}),
            json!({"type": "text", "text": "inline"}),
            json!({"type": "embeddedResource", "data": "AAAA", "contentType": "application/octet-stream"}),
        ]
    );
}

#[tokio::test]
async fn a_mapped_update_with_extension_metadata_also_passes_through() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "hello"},
        "_meta": {"vendor": {"trace": "abc"}},
    }))
    .await;
    let parts = serde_json::to_value(f.chat_state().active_turn.unwrap().response_parts).unwrap();
    assert_eq!(parts[0]["content"], "hello");
    assert_eq!(
        f.acp_meta()["params"]["update"]["_meta"]["vendor"]["trace"],
        "abc"
    );
}

#[tokio::test]
async fn a_steer_while_a_turn_waits_on_a_cancel_follows_its_prompt() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-19T00:00:01Z",
        "message": {"text": "again", "origin": {"kind": "user"}},
    }))
    .await;
    f.dispatch(pending("steering", "p1", "and this")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        f.adapter.calls("_session/steering").is_empty(),
        "the steer waits"
    );
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| !f.adapter.calls("_session/steering").is_empty())
        .await;
    let prompts = f.adapter.calls("session/prompt");
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[1]["prompt"][0]["text"], "again");
    assert_eq!(
        f.adapter.calls("_session/steering")[0]["prompt"][0]["text"],
        "and this"
    );
    assert_eq!(
        f.adapter.order().last().map(String::as_str),
        Some("_session/steering")
    );
}

#[tokio::test]
async fn every_steer_held_by_an_open_form_splits_once_it_is_answered() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.ask(
        4,
        "elicitation/create",
        json!({
            "mode": "form", "message": "Name?",
            "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
        }),
    )
    .await;
    f.dispatch(pending("steering", "p1", "hurry")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.dispatch(pending("steering", "p2", "faster")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    let id = f
        .chat_state()
        .active_turn
        .unwrap()
        .response_parts
        .iter()
        .find_map(|part| match part {
            ResponsePart::InputRequest(input) => Some(input.request.id.clone()),
            _ => None,
        });
    let name = json!({"state": "submitted", "value": {"kind": "text", "value": "Ada"}});
    f.dispatch(json!({
        "type": "chat/inputCompleted", "requestId": id, "response": "accept", "answers": {"name": name},
    }))
    .await;
    f.eventually(|f| f.chat_state().turns.len() == 2).await;
    let chat = f.chat_state();
    assert_eq!(chat.turns[0].id, "t1");
    assert_eq!(chat.turns[1].message.text, "hurry");
    assert_eq!(chat.active_turn.unwrap().message.text, "faster");
}

#[tokio::test]
async fn a_permission_shows_the_arguments_it_asks_about() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Write file",
        "kind": "edit", "status": "pending", "rawInput": {},
    }))
    .await;
    f.ask(
        7,
        "session/request_permission",
        json!({
            "sessionId": "acp-s1",
            "toolCall": {"toolCallId": "call-1", "rawInput": {"path": "a.txt"}},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}],
        }),
    )
    .await;
    let active = f.chat_state().active_turn.unwrap();
    let ToolCallState::PendingConfirmation(pending) = tool_states(&active.response_parts)[0] else {
        unreachable!("not waiting on the client")
    };
    let input = serde_json::to_value(pending).unwrap()["toolInput"].clone();
    assert_eq!(input, json!("{\"path\":\"a.txt\"}"));
}

#[tokio::test]
async fn a_replayed_answer_with_no_text_still_reaches_clients() {
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "draw it")).await;
    f.update(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "image", "mimeType": "image/png", "data": "AAAA"},
    }))
    .await;
    assert_eq!(f.acp_meta()["params"]["update"]["content"]["data"], "AAAA");
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns[0].message.text, "draw it");
}

#[tokio::test]
async fn a_steer_waits_for_a_running_tool_to_finish() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Run tests",
        "kind": "execute", "status": "in_progress", "rawInput": {"command": "make test"},
    }))
    .await;
    f.dispatch(pending("steering", "p1", "then stop")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    assert_eq!(f.chat_state().active_turn.unwrap().id, "t1");
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed"}),
    )
    .await;
    let chat = f.chat_state();
    assert_eq!(chat.turns[0].id, "t1");
    let tools = tool_states(&chat.turns[0].response_parts);
    assert_eq!(tools.len(), 1);
    assert!(
        matches!(tools[0], ToolCallState::Completed(_)),
        "{:?}",
        tools[0]
    );
    assert_eq!(chat.active_turn.unwrap().message.text, "then stop");
}

#[tokio::test]
async fn a_steering_message_already_sent_is_not_sent_again() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.adapter.calls("_session/steering").len(), 1);
}

#[tokio::test]
async fn a_structured_tool_output_becomes_its_result() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Search",
        "kind": "search", "status": "in_progress",
    }))
    .await;
    f.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed",
        "rawOutput": {"matches": ["a.txt", "b.txt"]},
    }))
    .await;
    let active = f.chat_state().active_turn.unwrap();
    let ToolCallState::Completed(done) = tool_states(&active.response_parts)[0] else {
        unreachable!("not completed")
    };
    let done = serde_json::to_value(done).unwrap();
    let shown = done["content"][0]["text"].as_str().unwrap_or_default();
    assert!(shown.contains("b.txt"), "{done}");
}

#[tokio::test]
async fn a_tool_keeps_output_sent_before_it_finished() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Build",
        "kind": "execute", "status": "in_progress",
    }))
    .await;
    f.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call-1",
        "status": "in_progress", "rawOutput": "build ok",
    }))
    .await;
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed"}),
    )
    .await;
    let active = f.chat_state().active_turn.unwrap();
    let ToolCallState::Completed(done) = tool_states(&active.response_parts)[0] else {
        unreachable!("not completed")
    };
    let done = serde_json::to_value(done).unwrap();
    assert_eq!(done["content"][0]["text"], "build ok");
}

#[tokio::test]
async fn an_edited_steering_message_still_reaches_the_agent() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 1)
        .await;
    f.dispatch(pending("steering", "p1", "stop at 4")).await;
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 2)
        .await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().message.text, "stop at 3");
    assert!(chat.steering_message.is_some(), "the edit stays pending");
    f.feed_answer(STEER_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().message.text, "stop at 4");
    assert!(chat.steering_message.is_none());
}

#[tokio::test]
async fn a_detached_adapter_leaves_no_cancel_waiting() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    // The idle adapter closes before the cancelled prompt ever answers.
    Mapper::<Adapter>::session_detached(&f.mapper, &f.host.dispatcher(), &f.session);
    f.start_turn("t2").await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 2);
}

#[tokio::test]
async fn a_refused_change_after_an_idle_stop_goes_back_to_the_last_confirmed_mode() {
    let mut f = Fixture::started_with(json!({
        "sessionId": "acp-s1",
        "modes": {"currentModeId": "default", "availableModes": [
            {"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}, {"id": "auto", "name": "Auto"},
        ]},
    }))
    .await;
    f.change(json!({"mode": "plan"})).await;
    f.eventually(|f| !f.adapter.calls("session/set_mode").is_empty())
        .await;
    Mapper::<Adapter>::session_detached(&f.mapper, &f.host.dispatcher(), &f.session);
    f.adapter.answer(
        "session/set_mode",
        json!({"refuse": "the agent is not running"}),
    );
    f.change(json!({"mode": "auto"})).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let values = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap()
        .config
        .unwrap()
        .values;
    assert_eq!(values["mode"], json!("plan"), "{values:?}");
}

#[tokio::test]
async fn a_restarted_agents_reported_mode_is_what_a_refused_change_goes_back_to() {
    let mut f = Fixture::started_with(json!({
        "sessionId": "acp-s1",
        "modes": {"currentModeId": "default", "availableModes": [
            {"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}, {"id": "auto", "name": "Auto"},
        ]},
    }))
    .await;
    f.change(json!({"mode": "plan"})).await;
    f.eventually(|f| !f.adapter.calls("session/set_mode").is_empty())
        .await;
    Mapper::<Adapter>::session_detached(&f.mapper, &f.host.dispatcher(), &f.session);
    // The restarted agent reports its own mode, not the earlier run's.
    let reported = json!({"modes": {"currentModeId": "default", "availableModes": []}});
    Mapper::<Adapter>::session_attached(&f.mapper, &f.session, reported);
    f.adapter
        .answer("session/set_mode", json!({"refuse": "the agent is busy"}));
    f.change(json!({"mode": "auto"})).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let values = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap()
        .config
        .unwrap()
        .values;
    assert_eq!(values["mode"], json!("default"), "{values:?}");
}

#[tokio::test]
async fn an_empty_content_list_clears_a_tools_output() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Build",
        "kind": "execute", "status": "in_progress",
        "content": [{"type": "content", "content": {"type": "text", "text": "partial"}}],
    }))
    .await;
    f.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed",
        "content": [], "rawOutput": "final",
    }))
    .await;
    let active = f.chat_state().active_turn.unwrap();
    let ToolCallState::Completed(done) = tool_states(&active.response_parts)[0] else {
        unreachable!("not completed")
    };
    let done = serde_json::to_value(done).unwrap();
    assert_eq!(done["content"][0]["text"], "final");
}

#[tokio::test]
async fn an_idle_steer_then_a_queued_message_send_one_prompt() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.dispatch(pending("steering", "p1", "now")).await;
    f.dispatch(pending("queued", "q1", "later")).await;
    f.eventually(|f| !f.adapter.calls("session/prompt").is_empty())
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let prompts = f.adapter.calls("session/prompt");
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(prompts[0]["prompt"][0]["text"], "later");
    // The steer goes to the turn that started, behind its prompt.
    assert_eq!(
        f.adapter.calls("_session/steering")[0]["prompt"][0]["text"],
        "now"
    );
}

#[tokio::test]
async fn a_steer_still_reaches_the_prompt_that_replaced_its_own() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.adapter.hold_steering();
    f.start_turn("t1").await;
    f.dispatch(pending("steering", "p1", "and this")).await;
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-19T00:00:01Z",
        "message": {"text": "again", "origin": {"kind": "user"}},
    }))
    .await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    // The replacement prompt gets the steer too, though the first is unanswered.
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 2)
        .await;
    f.adapter.release_steering();
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.adapter.release_steering();
    f.feed_answer(STEER_RESULT_METHOD).await;
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().message.text, "and this");
    assert!(chat.steering_message.is_none());
}

#[tokio::test]
async fn a_held_split_leaves_a_newer_edit_of_its_steer_pending() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.ask(
        4,
        "elicitation/create",
        json!({
            "mode": "form", "message": "Name?",
            "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
        }),
    )
    .await;
    f.dispatch(pending("steering", "p1", "stop at 3")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.adapter.hold_steering();
    f.dispatch(pending("steering", "p1", "stop at 4")).await;
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 2)
        .await;
    let id = f
        .chat_state()
        .active_turn
        .unwrap()
        .response_parts
        .iter()
        .find_map(|part| match part {
            ResponsePart::InputRequest(input) => Some(input.request.id.clone()),
            _ => None,
        });
    let name = json!({"state": "submitted", "value": {"kind": "text", "value": "Ada"}});
    f.dispatch(json!({
        "type": "chat/inputCompleted", "requestId": id, "response": "accept", "answers": {"name": name},
    }))
    .await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    let chat = f.chat_state();
    assert_eq!(chat.active_turn.unwrap().message.text, "stop at 3");
    assert_eq!(chat.steering_message.unwrap().message.text, "stop at 4");
}

#[tokio::test]
async fn a_resumed_turn_sends_the_steer_still_pending() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.adapter.hold_steering();
    f.start_turn("t1").await;
    f.dispatch(pending("steering", "p1", "and this")).await;
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 1)
        .await;
    let failed = serde_json::from_value(json!({
        "type": "chat/error", "turnId": "t1", "duration": 1,
        "part": {"kind": "error", "error": {"errorType": "providerExited", "message": "gone"}, "resumable": true},
    }))
    .unwrap();
    let chat = f.chat.clone();
    f.host.dispatcher().dispatch(&chat, failed).unwrap();
    f.feed(ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "gone".into(),
    })
    .await;
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.adapter.calls("_session/steering").len() == 2)
        .await;
    assert_eq!(
        f.adapter.order().last().map(String::as_str),
        Some("_session/steering")
    );
}

#[tokio::test]
async fn a_request_that_reaches_a_cancelled_turn_is_answered_as_cancelled() {
    // ACP: after `session/cancel` the client answers every pending permission
    // request as cancelled. One the agent sent before it saw the cancel, which
    // the runtime's settlement missed, must not be left waiting, or the
    // cancelled prompt never ends and the next turn waits on it forever.
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| !f.adapter.calls("session/cancel").is_empty())
        .await;
    f.ask(
        11,
        "session/request_permission",
        json!({
            "sessionId": "acp-s1",
            "toolCall": {"toolCallId": "call-late", "title": "Write file"},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}],
        }),
    )
    .await;
    f.ask(
        12,
        "elicitation/create",
        json!({
            "sessionId": "acp-s1", "mode": "form", "message": "Pick",
            "requestedSchema": {"type": "object", "properties": {"c": {"type": "string"}}},
        }),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 2)
        .await;
    assert_eq!(
        f.adapter.calls("respond"),
        vec![
            json!({"id": 11, "outcome": {"outcome": {"outcome": "cancelled"}}}),
            json!({"id": 12, "outcome": {"action": "cancel"}}),
        ]
    );
}

#[tokio::test]
async fn a_turn_started_after_cancelling_an_open_permission_runs_once_the_prompt_settles() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "cancelled"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.ask(
        0,
        "session/request_permission",
        json!({
            "sessionId": "acp-s1",
            "toolCall": {"toolCallId": "call-1", "title": "Bash", "rawInput": {"command": "sleep 60"}},
            "options": [
                {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                {"optionId": "no", "name": "Reject", "kind": "reject_once"},
            ],
        }),
    )
    .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-19T00:00:01Z",
        "message": {"text": "again", "origin": {"kind": "user"}},
    }))
    .await;
    f.eventually(|f| {
        f.chat_state()
            .active_turn
            .is_some_and(|turn| turn.id == "t2")
    })
    .await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
}

/// An agent with three modes and one option that lists its models.
fn agent_with_modes() -> Value {
    json!({
        "sessionId": "acp-s1",
        "modes": {"currentModeId": "default", "availableModes": [
            {"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}, {"id": "auto", "name": "Auto"},
        ]},
        "configOptions": [{"id": "model", "name": "Model", "type": "select", "currentValue": "opus",
            "options": [{"value": "opus", "name": "Opus"}, {"value": "sonnet", "name": "Sonnet"}]}],
    })
}

#[tokio::test]
async fn a_slow_settings_change_holds_up_no_cancel_and_the_next_turn_waits_for_it() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.adapter.hold_config(true);
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    // The agent has not answered, and Stop still reaches it.
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    // A message sent meanwhile waits, so it cannot run outside plan mode.
    f.dispatch(json!({"type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-22T00:00:00Z", "message": {"text": "go", "origin": {"kind": "user"}}}))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
    f.adapter.release_config();
    f.feed_answer(CONFIG_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    assert_eq!(f.setting("mode"), "plan");
}

#[tokio::test]
async fn a_change_the_agent_never_answers_counts_as_refused_until_it_does() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.mapper.config_timeout = Duration::from_millis(50);
    // The host's own copy of the mapper reads the limit it was built with, so
    // the change goes through this one.
    f.adapter.hold_config(true);
    let change = json!({"mode": "plan"});
    let dispatcher = f.host.dispatcher();
    let context = MapContext {
        provider: &f.adapter,
        dispatcher: &dispatcher,
        session: &f.session,
    };
    f.mapper
        .change_config(&context, change.as_object().unwrap())
        .await;
    f.dispatch(json!({"type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-22T00:00:00Z", "message": {"text": "go", "origin": {"kind": "user"}}}))
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let answer = f.feed_answer(CONFIG_RESULT_METHOD).await;
    assert_eq!(answer["timedOut"], true);
    assert_eq!(f.setting("mode"), "default");
    // The waiting message is not sent under settings the person had changed.
    assert_eq!(f.adapter.calls("session/prompt"), Vec::<Value>::new());
    let chat = f.chat_state();
    assert!(chat.active_turn.is_none());
    assert!(
        serde_json::to_string(&chat.turns)
            .unwrap()
            .contains("was not sent"),
        "{:?}",
        chat.turns
    );
    // The agent took it after all.
    f.adapter.release_config();
    f.feed_answer(CONFIG_RESULT_METHOD).await;
    assert_eq!(f.setting("mode"), "plan");
}

#[tokio::test]
async fn a_restarted_agent_goes_back_to_the_confirmed_settings_before_its_next_prompt() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.eventually(|f| {
        let dispatcher = f.host.dispatcher();
        dispatcher.kept_settings("ahp-session:/s1").get("mode") == Some(&json!("plan"))
    })
    .await;
    let exit = |f: &Fixture| ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "crashed".into(),
    };
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.start_turn("t1").await;
    assert_eq!(
        f.adapter.order(),
        [
            "start",
            "session/set_mode",
            "start",
            "session/set_mode",
            "session/prompt"
        ]
    );
    assert_eq!(f.adapter.calls("session/set_mode")[1]["modeId"], "plan");
    assert_eq!(f.setting("mode"), "plan");
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;

    // An agent that no longer takes the mode gets no message in another one.
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.dispatch(json!({"type": "chat/turnStarted", "turnId": "t2", "startedAt": "2026-12-22T00:00:00Z", "message": {"text": "go", "origin": {"kind": "user"}}}))
        .await;
    f.eventually(|f| {
        serde_json::to_string(&f.chat_state().turns)
            .unwrap()
            .contains("mode could not go back to")
    })
    .await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
    assert_eq!(f.setting("mode"), "default");
}

#[tokio::test]
async fn create_session_starts_with_the_settings_it_names() {
    let mut f = Fixture::build(Store::default()).await;
    f.pump();
    f.adapter.answer("start", agent_with_modes());
    f.call(
        "createSession",
        json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"],
            "config": {"mode": "plan", "model": "gpt", "effort": "high"}}),
    )
    .await;
    f.eventually(|f| {
        f.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .is_some_and(|state| state.lifecycle == ahp_types::state::SessionLifecycle::Ready)
    })
    .await;
    assert_eq!(f.setting("mode"), "plan");
    assert_eq!(f.setting("model"), "opus");
    assert_eq!(f.adapter.order(), ["start", "session/set_mode"]);
    let meta = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap()
        .meta
        .unwrap();
    let refused = &meta["refusedConfig"];
    assert!(
        refused["model"]
            .as_str()
            .unwrap()
            .contains("not one of the choices"),
        "{refused}"
    );
    assert_eq!(refused["effort"], "the agent has no such setting");
    assert!(refused.get("mode").is_none(), "{refused}");
}

#[tokio::test]
async fn a_value_the_agent_does_not_offer_never_reaches_it() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    for change in [
        json!({"config": {"mode": "yolo"}}),
        json!({"config": {"model": 5}}),
        json!({"config": {"mode": "plan"}, "replace": true}),
    ] {
        let mut action = json!({"type": "session/configChanged"});
        action
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        f.dispatch_on("ahp-session:/s1", action).await;
    }
    f.change(json!({"mode": "auto"})).await;
    assert_eq!(f.adapter.calls("session/set_mode").len(), 1);
    assert_eq!(
        f.adapter.calls("session/set_config_option"),
        Vec::<Value>::new()
    );
    assert_eq!(f.setting("model"), "opus");
}

#[test]
fn a_malformed_option_is_left_out_alone() {
    let config = super::config::session_config(&json!({"configOptions": [
        {"id": "bad", "name": {"x": 1}, "type": "select", "currentValue": 4, "options": [{"name": "No value"}, {"value": "a", "name": 7}]},
        {"id": "", "type": "boolean"},
        {"name": "No id"},
        {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": true},
    ]}))
    .unwrap();
    assert_eq!(config.values.get("fast"), Some(&json!(true)));
    assert_eq!(config.schema.properties.len(), 2);
    let bad = &config.schema.properties["bad"];
    assert_eq!(bad.r#enum.as_deref(), Some(&[json!("a")][..]));
    assert!(!config.values.contains_key("bad"));
}

#[tokio::test]
async fn a_plan_that_changes_between_turns_opens_none() {
    let mut f = Fixture::new().await;
    f.update(json!({"sessionUpdate": "plan_removed", "planId": "p1"}))
        .await;
    f.update(json!({"sessionUpdate": "plan_update", "plan": {"type": "items", "planId": "p1", "entries": []}}))
        .await;
    f.update(json!({"sessionUpdate": "plan", "entries": []}))
        .await;
    assert!(f.chat_state().active_turn.is_none());
    assert_eq!(f.chat_state().turns, Vec::new());

    // Text between turns does open one. Cancelling it leaves nothing for the
    // next prompt to wait on.
    f.update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "By the way"}}))
        .await;
    let own = f.chat_state().active_turn.unwrap().id;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": own, "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    f.start_turn("t1").await;
}

#[tokio::test]
async fn each_plan_in_a_turn_keeps_its_own_entries() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let plan = |id: &str, step: &str| {
        json!({"sessionUpdate": "plan_update", "plan": {"type": "items", "planId": id,
            "entries": [{"content": step, "status": "pending", "priority": "high"}]}})
    };
    f.update(plan("a", "Read the code")).await;
    f.update(plan("b", "Write the test")).await;
    let shown = |f: &Fixture| {
        serde_json::to_string(&f.chat_state().active_turn.unwrap().response_parts).unwrap()
    };
    assert!(shown(&f).contains("Read the code") && shown(&f).contains("Write the test"));
    f.update(json!({"sessionUpdate": "plan_removed", "planId": "other"}))
        .await;
    assert!(shown(&f).contains("Read the code"));
    f.update(json!({"sessionUpdate": "plan_removed", "planId": "a"}))
        .await;
    assert!(!shown(&f).contains("Read the code") && shown(&f).contains("Write the test"));
}

#[tokio::test]
async fn a_notice_between_turns_shows_and_leaves_the_chat_free() {
    let mut f = Fixture::new().await;
    f.update(json!({"sessionUpdate": "notice", "severity": "warning", "title": "Signed out"}))
        .await;
    let chat = f.chat_state();
    assert!(chat.active_turn.is_none());
    let parts = serde_json::to_value(&chat.turns[0].response_parts).unwrap();
    assert_eq!(parts[0]["kind"], "systemNotification");
    assert_eq!(parts[0]["content"], "Signed out");
    f.start_turn("t1").await;
}

/// A select option with `values`, set to `current`.
fn select(id: &str, current: &str, values: &[&str]) -> Value {
    let options: Vec<Value> = values
        .iter()
        .map(|value| json!({"value": value, "name": value}))
        .collect();
    json!({"id": id, "name": id, "type": "select", "currentValue": current, "options": options})
}

fn kept(f: &Fixture) -> serde_json::Map<String, Value> {
    f.host.dispatcher().kept_settings("ahp-session:/s1")
}

#[tokio::test]
async fn a_newer_change_that_took_lets_the_waiting_message_go() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.adapter.hold_config(true);
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not now"}));
    for mode in ["plan", "auto"] {
        f.dispatch_on(
            "ahp-session:/s1",
            json!({"type": "session/configChanged", "config": {"mode": mode}}),
        )
        .await;
    }
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-22T00:00:00Z", "message": {"text": "go", "origin": {"kind": "user"}}}))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    f.adapter.release_config();
    f.feed_answer(CONFIG_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    f.adapter.answer("session/set_mode", json!({}));
    f.adapter.release_config();
    f.feed_answer(CONFIG_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.setting("mode"), "auto");
}

#[tokio::test]
async fn a_refused_change_goes_back_to_what_a_late_answer_took() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    let change = |id: &str| json!({"id": id, "method": "session/set_mode"});
    f.adapter.hold_config(true);
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    let changing = |f: &Fixture| {
        f.mapper
            .with(&f.session, |live| {
                live.changing.as_ref().map(|c| c.id.clone())
            })
            .unwrap()
    };
    let first = changing(&f);
    let mut slow = change(&first);
    slow["timedOut"] = json!(true);
    slow["error"] = json!("the agent did not answer in time");
    f.notify(CONFIG_RESULT_METHOD, slow).await;
    assert_eq!(f.setting("mode"), "default");
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "config": {"mode": "auto"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    // The agent took the first one after all, then refuses the second.
    let mut late = change(&first);
    late["late"] = json!(true);
    late["result"] = json!({});
    f.notify(CONFIG_RESULT_METHOD, late).await;
    assert_eq!(f.setting("mode"), "auto");
    let mut refused = change(&changing(&f));
    refused["error"] = json!("not now");
    f.notify(CONFIG_RESULT_METHOD, refused).await;
    assert_eq!(f.setting("mode"), "plan");
}

#[tokio::test]
async fn a_late_answer_counts_also_after_a_newer_change_took() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.adapter.hold_config(true);
    let mut asked = Vec::new();
    for (mode, answer) in [
        (
            "plan",
            json!({"timedOut": true, "error": "the agent did not answer in time"}),
        ),
        ("auto", json!({"result": {}})),
    ] {
        f.dispatch_on(
            "ahp-session:/s1",
            json!({"type": "session/configChanged", "config": {"mode": mode}}),
        )
        .await;
        f.eventually(|f| f.adapter.calls("session/set_mode").len() == asked.len() + 1)
            .await;
        let id = f.mapper.with(&f.session, |live| {
            live.changing.as_ref().unwrap().id.clone()
        });
        let mut answer = answer;
        answer["id"] = json!(id);
        answer["method"] = json!("session/set_mode");
        f.notify(CONFIG_RESULT_METHOD, answer).await;
        asked.push(id);
    }
    assert_eq!(f.setting("mode"), "auto");
    // The agent got round to the first one last, so that is what it has.
    let late = json!({"id": asked[0], "method": "session/set_mode", "late": true, "result": {}});
    f.notify(CONFIG_RESULT_METHOD, late).await;
    assert_eq!(f.setting("mode"), "plan");
    assert_eq!(kept(&f)["mode"], "plan");
}

#[tokio::test]
async fn a_refused_setting_the_agent_gave_no_value_for_shows_none() {
    let mut fast = json!({"id": "fast", "name": "Fast", "type": "boolean"});
    let mut f = Fixture::started_with(json!({"configOptions": [fast.clone()]})).await;
    f.adapter
        .answer("session/set_config_option", json!({"refuse": "no"}));
    f.change(json!({"fast": true})).await;
    assert_eq!(f.setting("fast"), Value::Null);
    fast["currentValue"] = json!(false);
    f.adapter.answer(
        "session/set_config_option",
        json!({"configOptions": [fast]}),
    );
    f.change(json!({"fast": false})).await;
    assert_eq!(f.setting("fast"), false);
}

#[tokio::test]
async fn a_setting_the_agent_no_longer_has_is_not_one_to_go_back_to() {
    let model = |current| select("model", current, &["big", "small"]);
    let effort = select("effort", "low", &["low", "high"]);
    let mut f = Fixture::started_with(json!({"configOptions": [model("big"), effort]})).await;
    f.adapter.answer(
        "session/set_config_option",
        json!({"configOptions": [model("big"), select("effort", "high", &["low", "high"])]}),
    );
    f.change(json!({"effort": "high"})).await;
    assert_eq!(kept(&f)["effort"], "high");
    f.adapter.answer(
        "session/set_config_option",
        json!({"configOptions": [model("small")]}),
    );
    f.change(json!({"model": "small"})).await;
    assert_eq!(Value::Object(kept(&f)), json!({"model": "small"}));
}

#[tokio::test]
async fn an_update_sent_before_the_starting_settings_does_not_undo_them() {
    let mut f = Fixture::build(Store::default()).await;
    f.adapter.answer("start", agent_with_modes());
    f.call(
        "createSession",
        json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"],
            "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    // The agent sent this before it took the change; the host reads it after.
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "default"}))
        .await;
    f.feed_answer(CONFIG_RESULT_METHOD).await;
    f.eventually(|f| {
        f.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .is_some_and(|state| state.lifecycle == ahp_types::state::SessionLifecycle::Ready)
    })
    .await;
    assert_eq!(f.setting("mode"), "plan");
    assert_eq!(kept(&f)["mode"], "plan");
}

#[tokio::test]
async fn starting_settings_share_one_time_limit_and_end_with_the_agent() {
    let mut f = Fixture::started_with(json!({"configOptions": [
        select("a", "x", &["x", "y"]), select("b", "x", &["x", "y"]), select("c", "x", &["x", "y"]),
    ]}))
    .await;
    f.mapper.config_timeout = Duration::from_millis(200);
    f.pump();
    f.adapter.hold_config(true);
    let dispatcher = f.host.dispatcher();
    let config = json!({"a": "y", "b": "y", "c": "y"});
    let context = || MapContext {
        provider: &f.adapter,
        dispatcher: &dispatcher,
        session: &f.session,
    };
    let refused = f
        .mapper
        .apply_config(context(), config.as_object().unwrap())
        .await;
    assert_eq!(refused.len(), 3);
    // Only the first was asked for before the time ran out.
    assert_eq!(f.adapter.calls("session/set_config_option").len(), 1);

    f.mapper.config_timeout = Duration::from_secs(60);
    let stop = async {
        f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 2)
            .await;
        Mapper::<Adapter>::session_detached(&f.mapper, &f.host.dispatcher(), &f.session);
    };
    let one = json!({"b": "y"});
    let (refused, ()) = tokio::join!(
        f.mapper.apply_config(context(), one.as_object().unwrap()),
        stop
    );
    assert_eq!(
        refused,
        [Unset {
            key: "b".to_owned(),
            why: "the agent stopped".to_owned(),
            refused: false,
        }]
    );
}

#[tokio::test]
async fn a_setting_another_one_resets_is_set_again() {
    let options = |model: &str, effort: &str| {
        json!({"configOptions": [
            select("effort", effort, &["low", "high"]), select("model", model, &["big", "small"]),
        ]})
    };
    let mut f = Fixture::started_with(options("big", "low")).await;
    let dispatcher = f.host.dispatcher();
    let wanted = json!({"effort": "high", "model": "small"});
    let answers = [
        options("big", "high"),
        // Changing the model puts the effort back.
        options("small", "low"),
        options("small", "high"),
    ];
    let mapper = f.mapper.clone();
    let (adapter, session) = (f.adapter.clone(), f.session.clone());
    let apply = async {
        let context = MapContext {
            provider: &adapter,
            dispatcher: &dispatcher,
            session: &session,
        };
        mapper
            .apply_config(context, wanted.as_object().unwrap())
            .await
    };
    let answer = async {
        for (index, answer) in answers.into_iter().enumerate() {
            f.adapter.answer("session/set_config_option", answer);
            f.adapter.release_config();
            f.eventually(|f| f.adapter.calls("session/set_config_option").len() == index + 1)
                .await;
            f.feed_answer(CONFIG_RESULT_METHOD).await;
        }
    };
    adapter.hold_config(true);
    let (refused, ()) = tokio::join!(apply, answer);
    assert_eq!(refused, []);
    assert_eq!(f.setting("effort"), "high");
    assert_eq!(f.setting("model"), "small");
}

fn changed(config: Value) -> Value {
    json!({"type": "session/configChanged", "config": config})
}

fn turn(id: &str) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "go", "origin": {"kind": "user"}}})
}

/// Whether a turn that ended says `words`.
fn ended_with(f: &Fixture, words: &str) -> bool {
    serde_json::to_string(&f.chat_state().turns)
        .unwrap()
        .contains(words)
}

/// One change of two settings, where one resets the other.
#[tokio::test]
async fn one_change_of_two_settings_keeps_both() {
    let options = |model: &str, effort: &str| {
        json!({"configOptions": [
            select("effort", effort, &["low", "high"]), select("model", model, &["big", "small"]),
        ]})
    };
    let mut f = Fixture::started_with(options("big", "low")).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch_on(
        "ahp-session:/s1",
        changed(json!({"effort": "high", "model": "small"})),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    assert!(Mapper::<Adapter>::is_working(&f.mapper, &f.session));
    f.adapter
        .answer("session/set_config_option", options("big", "high"));
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 2)
        .await;
    // Changing the model puts the effort back.
    f.adapter
        .answer("session/set_config_option", options("small", "low"));
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 3)
        .await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
    f.adapter
        .answer("session/set_config_option", options("small", "high"));
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.setting("model"), "small");
    assert_eq!(f.setting("effort"), "high");
}

/// A late answer says the change took, while the message still waits.
#[tokio::test]
async fn a_late_answer_that_took_does_not_fail_the_waiting_message() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.adapter.hold_config(true);
    f.dispatch_on("ahp-session:/s1", changed(json!({"mode": "plan"})))
        .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "sonnet"})))
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    let changing = |f: &Fixture| {
        f.mapper.with(&f.session, |live| {
            live.changing.as_ref().unwrap().id.clone()
        })
    };
    let mode = changing(&f);
    f.notify(
        CONFIG_RESULT_METHOD,
        json!({"id": mode, "method": "session/set_mode",
        "timedOut": true, "error": "the agent did not answer in time"}),
    )
    .await;
    f.notify(
        CONFIG_RESULT_METHOD,
        json!({"id": mode, "method": "session/set_mode",
        "late": true, "result": {}}),
    )
    .await;
    assert_eq!(f.setting("mode"), "plan");
    let model = changing(&f);
    f.notify(
        CONFIG_RESULT_METHOD,
        json!({"id": model,
        "method": "session/set_config_option", "result": {}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
}

/// The same for an older change of a setting whose newer one had no answer: the
/// agent may run with either.
#[tokio::test]
async fn a_late_answer_to_an_older_change_does_not_hide_a_newer_ones_failure() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.adapter.hold_config(true);
    for mode in ["plan", "auto"] {
        f.dispatch_on("ahp-session:/s1", changed(json!({"mode": mode})))
            .await;
    }
    f.dispatch_on("ahp-session:/s1", changed(json!({"model": "sonnet"})))
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    let changing = |f: &Fixture| {
        f.mapper.with(&f.session, |live| {
            live.changing.as_ref().unwrap().id.clone()
        })
    };
    let plan = changing(&f);
    for id in [plan.clone(), String::new()] {
        let id = if id.is_empty() { changing(&f) } else { id };
        f.notify(
            CONFIG_RESULT_METHOD,
            json!({"id": id, "method": "session/set_mode",
            "timedOut": true, "error": "the agent did not answer in time"}),
        )
        .await;
    }
    f.notify(
        CONFIG_RESULT_METHOD,
        json!({"id": plan, "method": "session/set_mode",
        "late": true, "result": {}}),
    )
    .await;
    let model = changing(&f);
    f.notify(
        CONFIG_RESULT_METHOD,
        json!({"id": model,
        "method": "session/set_config_option", "result": {}}),
    )
    .await;
    f.eventually(|f| ended_with(f, "was not sent")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

/// `replace` with every value, when the agent runs with an unlisted one.
#[tokio::test]
async fn replace_takes_a_current_value_the_agent_does_not_list() {
    let mut start = agent_with_modes();
    start["configOptions"][0]["currentValue"] = json!("preview");
    let mut f = Fixture::started_with(start).await;
    f.pump();
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "replace": true,
            "config": {"mode": "plan", "model": "preview"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
}

/// Half of a change was refused before the message came, half is pending.
#[tokio::test]
async fn a_message_behind_a_half_refused_change_is_not_sent() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.adapter.hold_config(true);
    f.adapter
        .answer("session/set_config_option", json!({"refuse": "no"}));
    f.dispatch_on(
        "ahp-session:/s1",
        changed(json!({"mode": "plan", "model": "sonnet"})),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.adapter.release_config();
    f.eventually(|f| ended_with(f, "was not sent")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

/// A message sent before a change that is then refused.
#[tokio::test]
async fn a_refused_change_does_not_fail_a_message_sent_before_it() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.dispatch_on("ahp-session:/s1", changed(json!({"mode": "plan"})))
        .await;
    f.eventually(|f| f.acp_meta()["method"] == "session/set_mode")
        .await;
    f.adapter.release_prompt();
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
}

#[tokio::test]
async fn a_setting_the_other_resets_every_time_fails_the_waiting_message() {
    let options = |model: &str| {
        json!({"configOptions": [
            select("effort", "low", &["low", "high"]), select("model", model, &["big", "small"]),
        ]})
    };
    let mut f = Fixture::started_with(options("big")).await;
    f.pump();
    f.adapter
        .answer("session/set_config_option", options("small"));
    f.adapter.hold_config(true);
    f.dispatch_on(
        "ahp-session:/s1",
        changed(json!({"effort": "high", "model": "small"})),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.eventually(|f| ended_with(f, "the agent set it to \\\"low\\\" instead"))
        .await;
    // Both, and the effort once more.
    assert_eq!(f.adapter.calls("session/set_config_option").len(), 3);
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

/// The insert text and range of each completion for `text` at `offset`.
async fn completed(f: &mut Fixture, channel: &str, text: &str, offset: i64) -> Vec<Value> {
    let answer = f
        .call(
            "completions",
            json!({"channel": channel, "kind": "userMessage", "text": text, "offset": offset}),
        )
        .await;
    let items = answer["result"]["items"].as_array();
    assert!(items.is_some(), "{answer}");
    items
        .into_iter()
        .flatten()
        .map(|item| json!([item["insertText"], item["rangeStart"], item["rangeEnd"]]))
        .collect()
}

#[tokio::test]
async fn the_agents_commands_complete_a_leading_slash() {
    let mut f = Fixture::new().await;
    let chat = f.chat.clone();
    assert_eq!(completed(&mut f, &chat, "/", 1).await, Vec::<Value>::new());
    f.update(
        json!({"sessionUpdate": "available_commands_update", "availableCommands": [
            {"name": "web", "description": "Search", "input": {"hint": "query"}},
            {"name": "Review", "description": "Review the diff"},
            {"name": "preview", "description": "Open a preview"},
            {"description": "nameless"},
        ]}),
    )
    .await;
    // The whole list, on the chat and on its session.
    let all = [
        json!(["/web ", 0, 1]),
        json!(["/Review ", 0, 1]),
        json!(["/preview ", 0, 1]),
    ];
    assert_eq!(completed(&mut f, &chat, "/", 1).await, all);
    assert_eq!(completed(&mut f, "ahp-session:/s1", "/", 1).await, all);
    // Names that start with the text come first, whatever their case.
    assert_eq!(
        completed(&mut f, &chat, "/re", 3).await,
        [json!(["/Review ", 0, 3]), json!(["/preview ", 0, 3])]
    );
    // Only what is before the cursor narrows the list; the whole word goes.
    assert_eq!(
        completed(&mut f, &chat, "/wexyz now", 3).await,
        [json!(["/web", 0, 6])]
    );
    // Not in the input, before the slash, or anywhere but the start.
    for (text, offset) in [("/web cats", 7), ("/web", 0), ("see /web", 8), ("", 0)] {
        assert_eq!(
            completed(&mut f, &chat, text, offset).await,
            Vec::<Value>::new(),
            "{text}"
        );
    }
    let answer = f
        .call(
            "completions",
            json!({"channel": chat, "kind": "userMessage", "text": "/w", "offset": 2}),
        )
        .await;
    let attachment = &answer["result"]["items"][0]["attachment"];
    assert_eq!(attachment["label"], "/web");
    assert_eq!(attachment["_meta"]["acpCommand"]["input"]["hint"], "query");
    // The list still passes through, and a new one replaces it.
    assert_eq!(
        f.acp_meta()["params"]["update"]["availableCommands"][0]["name"],
        "web"
    );
    f.update(json!({"sessionUpdate": "available_commands_update", "availableCommands": []}))
        .await;
    assert_eq!(completed(&mut f, &chat, "/", 1).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_message_with_a_completed_command_sends_only_its_text() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.dispatch(json!({
        "type": "chat/turnStarted",
        "turnId": "t1",
        "startedAt": "2026-12-22T00:00:00Z",
        "message": {
            "text": "/web cats",
            "origin": {"kind": "user"},
            "attachments": [{"type": "simple", "label": "/web", "displayKind": "command", "_meta": {"acpCommand": {"name": "web"}}}],
        },
    }))
    .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("session/prompt")[0]["prompt"],
        json!([{"type": "text", "text": "/web cats"}])
    );
}

#[tokio::test]
async fn completions_refuse_a_bad_offset_and_an_unknown_channel() {
    let mut f = Fixture::new().await;
    for (channel, text, offset, code) in [
        ("ahp-session:/s1", "/w", 3, -32602),
        ("ahp-session:/s1", "/w", -1, -32602),
        ("ahp-session:/other", "/w", 2, -32008),
        ("ahp-root://", "/w", 2, -32008),
    ] {
        let answer = f
            .call(
                "completions",
                json!({"channel": channel, "kind": "userMessage", "text": text, "offset": offset}),
            )
            .await;
        assert_eq!(answer["error"]["code"], code, "{answer}");
    }
}

#[tokio::test]
async fn prompt_suggestions_stay_until_the_agent_replaces_them() {
    let f = Fixture::new().await;
    let shown = |f: &Fixture| {
        f.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .and_then(|state| state.meta)
            .and_then(|meta| meta.get("acpSuggestions").cloned())
    };
    let ask = |text: &str| json!({"prompt": [{"type": "text", "text": text}]});
    f.update(
        json!({"sessionUpdate": "prompt_suggestions_update", "suggestions": [
            ask("Run the tests"), {"prompt": []}, ask(&"x".repeat(9_000)), ask("Commit"),
        ]}),
    )
    .await;
    assert_eq!(
        shown(&f),
        Some(json!([ask("Run the tests"), ask("Commit")]))
    );
    // Something else that passes through leaves them.
    f.update(json!({"sessionUpdate": "some_future_update"}))
        .await;
    assert_eq!(
        f.acp_meta()["params"]["update"]["sessionUpdate"],
        "some_future_update"
    );
    assert_eq!(
        shown(&f),
        Some(json!([ask("Run the tests"), ask("Commit")]))
    );
    f.update(json!({"sessionUpdate": "prompt_suggestions_update", "suggestions": []}))
        .await;
    assert_eq!(shown(&f), None);
}

#[tokio::test]
async fn a_restarted_agent_starts_with_no_suggestions() {
    let mut f = Fixture::restored().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    let shown = |f: &Fixture| {
        f.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .and_then(|state| state.meta)
            .is_some_and(|meta| meta.contains_key("acpSuggestions"))
    };
    f.update(
        json!({"sessionUpdate": "prompt_suggestions_update", "suggestions": [
            {"prompt": [{"type": "text", "text": "Commit"}]},
        ]}),
    )
    .await;
    assert!(shown(&f));
    f.start_turn("t1").await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    assert!(!shown(&f));
}

/// Announce subagent `id` of the session, or change what is said of it.
async fn announce(f: &Fixture, id: &str, fields: Value) {
    let mut update = json!({"sessionUpdate": "subagent_update", "sessionId": id});
    update
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    f.update(update).await;
}

/// Feed an update of subagent `id` itself.
async fn from_child(f: &Fixture, id: &str, update: Value) {
    f.notify("session/update", json!({"sessionId": id, "update": update}))
        .await;
}

/// The chats of the session but its first.
fn workers(f: &Fixture) -> Vec<ChatState> {
    let dispatcher = f.host.dispatcher();
    let session = dispatcher.session_state("ahp-session:/s1").unwrap();
    session
        .chats
        .iter()
        .filter(|chat| chat.resource != f.chat)
        .map(|chat| dispatcher.chat_state(&chat.resource).unwrap())
        .collect()
}

fn worker(f: &Fixture) -> ChatState {
    let mut found = workers(f);
    assert_eq!(found.len(), 1);
    found.remove(0)
}

fn background(f: &Fixture) -> Vec<Value> {
    f.chat_state()
        .background_work
        .iter()
        .flatten()
        .map(|work| serde_json::to_value(work).unwrap())
        .collect()
}

fn says(text: &str) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
}

fn told(id: &str, text: &str) -> Value {
    json!({
        "sessionUpdate": "session_message",
        "messageId": id,
        "senderSessionId": "acp-s1",
        "recipientSessionId": "sub-1",
        "content": [{"type": "text", "text": text}],
    })
}

fn markdown(parts: &[ResponsePart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ResponsePart::Markdown(part) => Some(part.content.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_subagent_works_in_a_read_only_chat_of_its_own() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Task",
        "status": "in_progress", "rawInput": {},
    }))
    .await;
    announce(
        &f,
        "sub-1",
        json!({"title": "Investigator", "description": "Looks"}),
    )
    .await;
    f.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call-1",
        "content": [{"type": "session", "sessionId": "sub-1"}],
    }))
    .await;
    from_child(&f, "sub-1", told("m1", "Find the bug.")).await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;

    let chat = worker(&f);
    let shown = serde_json::to_value(&chat).unwrap();
    assert_eq!(shown["title"], "Investigator");
    assert_eq!(shown["interactivity"], "read-only");
    assert_eq!(
        shown["origin"],
        json!({"kind": "tool", "chat": f.chat, "toolCallId": "call-1"})
    );
    let turn = chat.active_turn.unwrap();
    assert_eq!(turn.message.text, "Find the bug.");
    assert_eq!(
        serde_json::to_value(&turn.message).unwrap()["origin"]["kind"],
        "agent"
    );

    // The same tool call id in both is two calls, and the text stays apart.
    from_child(&f, "sub-1", says("On it")).await;
    from_child(
        &f,
        "sub-1",
        json!({"sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "grep", "status": "completed"}),
    )
    .await;
    from_child(
        &f,
        "sub-1",
        json!({"sessionUpdate": "session_info_update", "title": "Not the session"}),
    )
    .await;
    announce(
        &f,
        "sub-1",
        json!({"state": {"state": "idle", "stopReason": "end_turn"}}),
    )
    .await;
    let chat = worker(&f);
    assert!(chat.active_turn.is_none());
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].state, TurnState::Complete);
    assert_eq!(markdown(&chat.turns[0].response_parts), "On it");

    let session = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap();
    assert_ne!(session.title, "Not the session");
    let own = f.chat_state().active_turn.unwrap();
    let own = serde_json::to_value(&own.response_parts).unwrap();
    assert_eq!(own.as_array().unwrap().len(), 1);
    assert_eq!(
        own[0]["toolCall"]["content"],
        json!([{"type": "subagent", "resource": chat.resource, "title": "Investigator", "description": "Looks"}])
    );
    assert!(background(&f).is_empty(), "it stopped inside the turn");
}

/// As claude-agent-acp and codex-acp do: they hide the call that starts it.
#[tokio::test]
async fn a_subagent_whose_tool_call_is_hidden_is_linked_to_the_message_that_started_it() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let state = json!({"state": "running"});
    announce(
        &f,
        "sub-1",
        json!({"title": "Investigator", "state": state}),
    )
    .await;
    f.update(told("toolu_1", "Find the bug.")).await;
    from_child(&f, "sub-1", told("toolu_1", "Find the bug.")).await;
    // A later message to it started nothing.
    f.update(told("toolu_2", "Look again.")).await;

    let chat = worker(&f);
    let origin = json!({"kind": "tool", "chat": f.chat, "toolCallId": "toolu_1"});
    assert_eq!(serde_json::to_value(&chat).unwrap()["origin"], origin);
    let session = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap();
    let listed = session.chats.iter().find(|c| c.resource == chat.resource);
    assert_eq!(serde_json::to_value(listed).unwrap()["origin"], origin);
    let own = f.chat_state().active_turn.unwrap();
    let own = serde_json::to_value(&own.response_parts).unwrap();
    assert_eq!(own.as_array().unwrap().len(), 1, "{own}");
    let call = &own[0]["toolCall"];
    assert_eq!(call["toolCallId"], "toolu_1");
    assert_eq!(call["status"], "completed");
    assert_eq!(call["content"][0]["resource"], json!(chat.resource));
    assert!(call["toolInput"].to_string().contains("Find the bug."));
}

/// As claude-agent-acp does once it asked whether the call may run.
#[tokio::test]
async fn a_shown_call_that_never_names_its_subagent_is_linked_to_it() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "toolu_1", "title": "Dig",
        "status": "pending", "rawInput": {"prompt": "Find the bug."},
    }))
    .await;
    announce(&f, "sub-1", json!({"title": "Investigator"})).await;
    f.update(told("toolu_1", "Find the bug.")).await;
    let call = |f: &Fixture| {
        let turn = f.chat_state().active_turn.unwrap();
        let parts = serde_json::to_value(&turn.response_parts).unwrap();
        assert_eq!(parts.as_array().unwrap().len(), 1, "{parts}");
        parts[0]["toolCall"].clone()
    };
    assert_ne!(call(&f)["status"], "completed", "it still runs");
    f.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "toolu_1", "status": "completed",
        "content": [{"type": "content", "content": {"type": "text", "text": "Found it."}}],
    }))
    .await;

    let chat = worker(&f);
    let origin = json!({"kind": "tool", "chat": f.chat, "toolCallId": "toolu_1"});
    assert_eq!(serde_json::to_value(&chat).unwrap()["origin"], origin);
    let call = call(&f);
    assert_eq!(call["status"], "completed");
    assert_eq!(call["content"][0]["text"], "Found it.");
    assert_eq!(call["content"][1]["resource"], json!(chat.resource));
}

/// Every part of the session's own chat, and the origin of its one worker.
fn parts_and_origin(f: &Fixture) -> (String, Value) {
    let state = f.chat_state();
    let done = state.turns.iter().map(|turn| json!(turn.response_parts));
    let open = state.active_turn.iter().map(|t| json!(t.response_parts));
    let parts: Vec<Value> = done.chain(open).collect();
    let origin = serde_json::to_value(worker(f)).unwrap()["origin"].clone();
    (json!(parts).to_string(), origin)
}

#[tokio::test]
async fn a_later_message_after_a_restart_did_not_start_the_subagent() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    announce(&f, "sub-1", json!({"title": "Dig"})).await;
    f.update(told("toolu_1", "Find.")).await;
    let (_, origin) = parts_and_origin(&f);
    assert_eq!(origin["toolCallId"], "toolu_1");
    Mapper::<Adapter>::session_detached(&f.mapper, &f.host.dispatcher(), &f.session);
    announce(&f, "sub-1", json!({"title": "Dig"})).await;
    f.update(told("toolu_2", "And again.")).await;
    let (parts, after) = parts_and_origin(&f);
    assert_eq!(after, origin);
    assert!(!parts.contains("toolu_2"), "{parts}");
}

#[tokio::test]
async fn a_replay_shows_the_call_that_started_a_subagent_and_no_other() {
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "hi")).await;
    announce(&f, "sub-1", json!({"title": "Dig"})).await;
    f.update(told("toolu_1", "Find.")).await;
    f.update(told("toolu_2", "More.")).await;
    announce(&f, "sub-1", json!({"state": {"state": "idle"}})).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let (parts, origin) = parts_and_origin(&f);
    assert_eq!(origin["toolCallId"], "toolu_1");
    assert!(parts.contains("toolu_1"), "{parts}");
    assert!(!parts.contains("toolu_2"), "{parts}");
}

/// AHP wants the origin and the call's result to agree.
#[tokio::test]
async fn a_subagent_has_no_origin_when_its_call_cannot_show_the_link() {
    // The client stopped the turn, and the agent has not answered yet.
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    announce(&f, "sub-1", json!({"title": "Dig"})).await;
    f.update(told("toolu_1", "Find.")).await;
    let (parts, origin) = parts_and_origin(&f);
    assert!(origin.is_null(), "{origin}");
    assert!(!parts.contains("toolu_1"), "{parts}");

    // The call is over, in the open turn and then in one before.
    for ended in [false, true] {
        let mut f = Fixture::new().await;
        f.adapter.hold_prompts();
        f.start_turn("t1").await;
        let status = if ended { "in_progress" } else { "completed" };
        f.update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "toolu_1", "title": "Dig", "status": status,
        }))
        .await;
        if ended {
            f.adapter.release_prompt();
            f.feed_answer(PROMPT_RESULT_METHOD).await;
        }
        announce(&f, "sub-1", json!({"title": "Dig"})).await;
        f.update(told("toolu_1", "Find.")).await;
        let (parts, origin) = parts_and_origin(&f);
        assert!(origin.is_null(), "{origin}");
        assert_eq!(parts.matches("toolu_1").count(), 1, "{parts}");
    }
}

#[tokio::test]
async fn a_link_to_a_subagent_hides_nothing_its_call_shows() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    for (call, child) in [("toolu_1", "sub-1"), ("toolu_2", "sub-2")] {
        let mut shown = json!({
            "sessionUpdate": "tool_call", "toolCallId": call, "title": "Dig", "status": "in_progress",
        });
        if call == "toolu_1" {
            shown["content"] =
                json!([{"type": "content", "content": {"type": "text", "text": "The task"}}]);
        }
        f.update(shown).await;
        announce(&f, child, json!({"title": "Dig"})).await;
        let mut message = told(call, "Find.");
        message["recipientSessionId"] = json!(child);
        f.update(message).await;
    }
    let text = |f: &Fixture| json!(f.chat_state().active_turn.unwrap().response_parts).to_string();
    assert!(text(&f).contains("The task"), "{}", text(&f));
    f.update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "toolu_2", "status": "failed",
        "rawOutput": "It broke because X",
    }))
    .await;
    let parts = json!(f.chat_state().active_turn.unwrap().response_parts);
    assert_eq!(
        parts[1]["toolCall"]["error"]["message"], "It broke because X",
        "{parts}"
    );
}

#[tokio::test]
async fn the_context_reported_after_a_replay_stays_until_a_turn_reports_its_own() {
    let mut f = Fixture::new().await;
    let shown = |f: &Fixture| super::meta_of(&f.host.dispatcher(), &f.session, super::CONTEXT_KEY);
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "hi")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    f.update(json!({"sessionUpdate": "usage_update", "used": 100, "size": 1000}))
        .await;
    // Another message that passes through does not take it away.
    f.update(json!({"sessionUpdate": "something_new"})).await;
    assert_eq!(shown(&f), Some(json!({"used": 100, "size": 1000})));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(json!({"sessionUpdate": "usage_update", "used": 200, "size": 1000}))
        .await;
    assert_eq!(shown(&f), None);
}

#[tokio::test]
async fn a_message_to_a_subagent_shows_whole_and_one_from_it_opens_no_turn() {
    let f = Fixture::new().await;
    announce(&f, "sub-1", json!({})).await;
    let chunk = |id: &str, text: &str| json!({"sessionUpdate": "session_message_chunk", "messageId": id, "content": {"type": "text", "text": text}});
    let mut head = told("m1", "");
    head.as_object_mut().unwrap().remove("content");
    from_child(&f, "sub-1", head).await;
    from_child(&f, "sub-1", chunk("m1", "Look ")).await;
    from_child(&f, "sub-1", chunk("m1", "here")).await;
    from_child(&f, "sub-1", says("ok")).await;
    from_child(
        &f,
        "sub-1",
        json!({"sessionUpdate": "session_message", "messageId": "m2", "senderSessionId": "sub-1",
            "recipientSessionId": "acp-s1", "content": [{"type": "text", "text": "Done"}]}),
    )
    .await;
    from_child(&f, "sub-1", chunk("m2", " and dusted")).await;
    let chat = worker(&f);
    assert_eq!(chat.title, "Subagent");
    assert_eq!(chat.turns.len(), 0);
    assert_eq!(chat.active_turn.unwrap().message.text, "Look here");
    // The next message ends that exchange and starts another.
    from_child(&f, "sub-1", told("m3", "Now this")).await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    let chat = worker(&f);
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.active_turn.unwrap().message.text, "Now this");
}

#[tokio::test]
async fn a_user_message_that_starts_with_a_picture_is_the_users_after_an_agents() {
    let f = Fixture::new().await;
    announce(&f, "sub-1", json!({})).await;
    from_child(&f, "sub-1", told("m1", "Look here")).await;
    from_child(&f, "sub-1", says("ok")).await;
    let from = |chat: ChatState| {
        let message = serde_json::to_value(chat.active_turn.unwrap().message).unwrap();
        message["origin"]["kind"].clone()
    };
    assert_eq!(from(worker(&f)), "agent");
    for content in [
        json!({"type": "image", "mimeType": "image/png", "data": "AA=="}),
        json!({"type": "text", "text": "This one"}),
    ] {
        let chunk =
            json!({"sessionUpdate": "user_message_chunk", "messageId": "m2", "content": content});
        from_child(&f, "sub-1", chunk).await;
    }
    from_child(&f, "sub-1", says("I see")).await;
    let chat = worker(&f);
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(from(chat), "user");
}

/// The text for people leaves the code out, so the answer carries what it says.
#[tokio::test]
async fn a_prompt_refused_for_its_login_is_marked() {
    for (error, marked) in [
        (
            r#"{"code":-32603,"message":"Internal error","data":{"codex_error_info":"unauthorized","message":"no"}}"#,
            true,
        ),
        (
            r#"{"code":-32000,"message":"Authentication required"}"#,
            true,
        ),
        (r#"{"code":-32000,"message":"not now"}"#, false),
    ] {
        let mut f = Fixture::new().await;
        f.adapter.answer("session/prompt", json!({"refuse": error}));
        f.start_turn("t1").await;
        assert!(Mapper::<Adapter>::is_on_turn(&f.mapper, &f.session, "t1"));
        assert!(!Mapper::<Adapter>::is_on_turn(&f.mapper, &f.session, "t0"));
        let answer = f.feed_answer(PROMPT_RESULT_METHOD).await;
        assert!(!Mapper::<Adapter>::is_on_turn(&f.mapper, &f.session, "t1"));
        assert_eq!(answer.get(LOGIN_REFUSED).is_some(), marked, "{answer}");
    }
}

#[tokio::test]
async fn a_subagent_that_outlives_the_turn_is_background_work() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    announce(
        &f,
        "sub-1",
        json!({"title": "Slow", "state": {"state": "running"}}),
    )
    .await;
    assert_eq!(background(&f).len(), 0);
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let work = background(&f);
    assert_eq!(work.len(), 1);
    assert_eq!(work[0]["kind"], "subagent");
    assert_eq!(work[0]["label"], "Slow");
    assert_eq!(work[0]["chat"], json!(worker(&f).resource));

    announce(
        &f,
        "sub-1",
        json!({"state": {"state": "idle", "stopReason": "error", "error": {"code": -32000, "message": "Out of quota"}}}),
    )
    .await;
    assert_eq!(background(&f).len(), 0);
    // A failure with no output still shows.
    let chat = worker(&f);
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].state, TurnState::Error);
    let turn = serde_json::to_value(&chat.turns[0]).unwrap();
    assert!(turn.to_string().contains("Out of quota"), "{turn}");
}

#[tokio::test]
async fn a_subagents_questions_are_asked_and_answered_in_its_chat() {
    let mut f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    f.ask(
        7,
        "session/request_permission",
        json!({"sessionId": "sub-1", "toolCall": {"toolCallId": "c", "title": "Run"},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
    )
    .await;
    let chat = worker(&f);
    let turn = chat.active_turn.unwrap();
    assert!(f.chat_state().active_turn.is_none());
    f.dispatch_on(
        &chat.resource,
        json!({"type": "chat/toolCallConfirmed", "turnId": turn.id, "toolCallId": "c",
            "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("respond")[0],
        json!({"id": 7, "outcome": {"outcome": {"outcome": "selected", "optionId": "yes"}}})
    );
}

#[tokio::test]
async fn a_client_can_stop_only_a_subagent_that_allows_it_and_never_prompt_one() {
    let mut f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    from_child(&f, "sub-1", says("busy")).await;
    let chat = worker(&f);
    let turn = chat.active_turn.unwrap().id;
    let stop = json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 1});
    f.dispatch_on(&chat.resource, stop.clone()).await;
    f.dispatch_on(
        &chat.resource,
        json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q",
            "message": {"text": "hi", "origin": {"kind": "user"}}}),
    )
    .await;
    // Answered after both, so they were judged.
    f.call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let held = worker(&f);
    assert_eq!(held.active_turn.unwrap().id, turn);
    assert!(held.queued_messages.is_none());

    announce(&f, "sub-1", json!({"capabilities": {"cancel": {}}})).await;
    f.dispatch_on(&chat.resource, stop).await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("session/cancel")[0],
        json!({"sessionId": "sub-1"})
    );
    // What it still sends for that work is dropped, until it is told more.
    from_child(&f, "sub-1", says("late")).await;
    announce(
        &f,
        "sub-1",
        json!({"state": {"state": "idle", "stopReason": "cancelled"}}),
    )
    .await;
    let chat = worker(&f);
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].state, TurnState::Cancelled);
    from_child(&f, "sub-1", told("m9", "Again")).await;
    from_child(&f, "sub-1", says("yes")).await;
    assert_eq!(worker(&f).active_turn.unwrap().message.text, "Again");
}

#[tokio::test]
async fn a_subagent_of_a_subagent_shows_under_the_one_that_owns_it() {
    let f = Fixture::new().await;
    announce(&f, "sub-1", json!({"title": "One"})).await;
    from_child(
        &f,
        "sub-1",
        json!({"sessionUpdate": "subagent_update", "sessionId": "sub-2", "title": "Two", "state": {"state": "running"}}),
    )
    .await;
    // Neither a second owner nor the session as its own child changes that.
    announce(&f, "sub-2", json!({"title": "Stolen"})).await;
    from_child(
        &f,
        "sub-2",
        json!({"sessionUpdate": "subagent_update", "sessionId": "acp-s1", "title": "Loop"}),
    )
    .await;
    let found = workers(&f);
    let titles: Vec<&str> = found.iter().map(|chat| chat.title.as_str()).collect();
    assert_eq!(titles, ["One", "Two"]);
    let work = serde_json::to_value(&found[0].background_work).unwrap();
    assert_eq!(work[0]["chat"], json!(found[1].resource));
    assert_eq!(background(&f).len(), 0);
    f.update(says("still the session")).await;
    assert!(f.chat_state().active_turn.is_some());
}

#[tokio::test]
async fn a_subagent_the_agent_lost_no_longer_shows_as_working() {
    let f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    from_child(&f, "sub-1", says("busy")).await;
    assert_eq!(background(&f).len(), 1);
    announce(&f, "sub-1", json!({"state": {"state": "unknown"}})).await;
    assert_eq!(background(&f).len(), 0);
    let chat = worker(&f);
    assert!(chat.active_turn.is_none());
    let turn = serde_json::to_value(&chat.turns[0]).unwrap();
    assert!(turn.to_string().contains("lost track"), "{turn}");
}

#[tokio::test]
async fn replayed_subagents_show_their_history_and_nothing_as_working() {
    let mut f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    announce(
        &f,
        "sub-1",
        json!({"title": "Old", "capabilities": {"cancel": {}}, "state": {"state": "running"}}),
    )
    .await;
    from_child(&f, "sub-1", told("m1", "First")).await;
    from_child(&f, "sub-1", says("one")).await;
    assert!(
        workers(&f).is_empty(),
        "nothing shows before the load is over"
    );
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let chat = worker(&f);
    assert_eq!(chat.title, "Old");
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].message.text, "First");
    assert!(chat.active_turn.is_none());
    assert_eq!(background(&f).len(), 0);

    // Reported again after the load, it is current.
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    assert_eq!(background(&f).len(), 1);
    from_child(&f, "sub-1", says("two")).await;
    let turn = worker(&f).active_turn.unwrap().id;
    f.dispatch_on(
        &chat.resource,
        json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 1}),
    )
    .await;
    f.call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert!(
        worker(&f).active_turn.is_some(),
        "the old capability is gone"
    );
}

#[tokio::test]
async fn a_failed_load_shows_no_subagents() {
    let f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    announce(&f, "sub-1", json!({})).await;
    f.notify(HISTORY_LOADED_METHOD, json!({"failed": true}))
        .await;
    assert_eq!(workers(&f).len(), 0);
}

#[tokio::test]
async fn an_agent_that_stops_leaves_no_subagent_working_and_reuses_its_chat() {
    let mut f = Fixture::new().await;
    f.pump();
    f.adapter.answer("start", Value::Null);
    let events = f.mapper.events.clone();
    let send = |method: &str, params: Value| ProviderEvent::Notification {
        session_id: SessionId::new("s1"),
        method: method.to_owned(),
        params,
    };
    let running = json!({"sessionId": "acp-s1", "update": {"sessionUpdate": "subagent_update",
        "sessionId": "sub-1", "title": "One", "state": {"state": "running"}}});
    events
        .send(send("session/update", running.clone()))
        .await
        .unwrap();
    events
        .send(send(
            "session/update",
            json!({"sessionId": "sub-1", "update": says("busy")}),
        ))
        .await
        .unwrap();
    f.eventually(|f| background(f).len() == 1 && worker(f).active_turn.is_some())
        .await;
    events
        .send(ProviderEvent::Exited {
            session_id: SessionId::new("s1"),
            reason: "gone".into(),
        })
        .await
        .unwrap();
    f.eventually(|f| background(f).is_empty() && worker(f).active_turn.is_none())
        .await;
    let before = worker(&f);
    let turn = serde_json::to_value(&before.turns[0]).unwrap();
    assert!(!turn.to_string().contains("\"resumable\":true"), "{turn}");
    events.send(send("session/update", running)).await.unwrap();
    f.eventually(|f| background(f).len() == 1).await;
    assert_eq!(worker(&f).resource, before.resource);
    assert_eq!(worker(&f).turns.len(), 1);
}

#[tokio::test]
async fn work_the_agent_starts_after_its_answer_ends_once_quiet() {
    let mut f = Fixture::new().await;
    f.mapper.quiet_after = Duration::from_millis(50);
    f.update(json!({"sessionUpdate": "tool_call", "toolCallId": "c", "title": "Run", "status": "in_progress"}))
        .await;
    assert!(f.chat_state().active_turn.is_some());
    f.feed_answer(QUIET_METHOD).await;
    assert!(f.chat_state().active_turn.is_some(), "a tool still runs");
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "completed"}),
    )
    .await;
    // The first check can come too soon after the tool's end.
    for _ in 0..3 {
        if f.chat_state().active_turn.is_some() {
            f.feed_answer(QUIET_METHOD).await;
        }
    }
    assert!(f.chat_state().active_turn.is_none());
    assert_eq!(f.chat_state().turns[0].state, TurnState::Complete);

    // A question with no prompt running is asked all the same.
    f.ask(
        8,
        "session/request_permission",
        json!({"sessionId": "acp-s1", "toolCall": {"toolCallId": "d", "title": "Run"}, "options": []}),
    )
    .await;
    assert!(f.chat_state().active_turn.is_some());
}

/// The client's turn can come here after the agent that refused has exited.
#[test]
fn a_refused_message_stays_refused_when_the_agent_stops() {
    let mut live = super::Live {
        refused_turn: Some(("t1".into(), "why".into())),
        ..super::Live::default()
    };
    live.stop();
    assert_eq!(live.refused_turn, Some(("t1".into(), "why".into())));
}

mod activity;
mod answers;
mod approvals;
/// Orderings that once left a question unseen or a turn open.
mod edges;
mod exits;
/// What a question about a call shows of the change it is for.
mod proposed;
mod remembered;
mod reports;
mod rules;
mod summary;
mod unshown;
mod usage;
mod waiting;

fn exited(f: &Fixture) -> ProviderEvent {
    ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "crashed".into(),
    }
}

/// The agent dies while a new session's starting settings are on their way to
/// it: the session is ready, and its first message starts another.
#[tokio::test]
async fn an_agent_that_exits_during_its_starting_settings_leaves_a_session_that_resumes() {
    let mut f = Fixture::build(Store::default()).await;
    f.pump();
    f.adapter.answer("start", agent_with_modes());
    f.adapter.hold_config(true);
    f.call(
        "createSession",
        json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"],
            "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.mapper.events.send(exited(&f)).await.unwrap();
    f.eventually(|f| {
        f.host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .is_some_and(|state| state.lifecycle == ahp_types::state::SessionLifecycle::Ready)
    })
    .await;
    f.adapter.hold_config(false);
    f.watch().await;
    f.start_turn("t1").await;
    let starts = f.adapter.calls("start");
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[1]["resume"], "acp-s1");
}

/// A replay tells which mode a session once had; the one it has now is in the
/// answer to its load.
#[tokio::test]
async fn a_replayed_settings_change_is_not_the_setting_now() {
    let result = json!({
        "modes": {"currentModeId": "bypass", "availableModes": [
            {"id": "bypass", "name": "Bypass"}, {"id": "plan", "name": "Plan"},
        ]},
        "configOptions": [select("model", "opus", &["opus", "haiku"])],
    });
    let f = Fixture::started_with(result).await;
    f.eventually(|f| f.setting("mode") == "bypass").await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    f.update(json!({"sessionUpdate": "config_option_update",
        "configOptions": [select("model", "haiku", &["haiku"])]}))
        .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.setting("mode"), "bypass");
    assert_eq!(f.setting("model"), "opus");
    assert_eq!(kept(&f), serde_json::Map::new());
    // One after the replay is news.
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    assert_eq!(f.setting("mode"), "plan");
}

/// A client's message waits for a settings change when the agent says that
/// work of its own failed.
#[tokio::test]
async fn a_failure_of_the_agents_own_work_does_not_replace_a_waiting_message() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.adapter.hold_config(true);
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.send_turn("t1").await;
    f.eventually(|f| f.chat_state().active_turn.is_some()).await;
    f.eventually(|f| f.mapper.with(&f.session, |live| live.deferred.is_some()))
        .await;
    f.notify(
        "_labby/agent_state",
        json!({"state": "idle", "stopReason": "error", "error": {"message": "out of quota"}}),
    )
    .await;
    let active = f.chat_state().active_turn.map(|turn| turn.id);
    assert_eq!(active.as_deref(), Some("t1"));
    assert_eq!(f.acp_meta()["params"]["error"]["message"], "out of quota");
    f.adapter.release_config();
    f.feed_answer(CONFIG_RESULT_METHOD).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
}

/// A turn ends at its start plus its duration, so one that starts at no time
/// could never end.
#[tokio::test]
async fn a_turn_must_start_at_a_time() {
    let mut f = Fixture::new().await;
    for wrong in ["yesterday", "", "9999-12-30T00:00:00Z"] {
        f.dispatch(json!({
            "type": "chat/turnStarted",
            "turnId": "t0",
            "startedAt": wrong,
            "message": {"text": "hi", "origin": {"kind": "user"}},
        }))
        .await;
    }
    f.start_turn("t1").await;
    let active = f.chat_state().active_turn.map(|turn| turn.id);
    assert_eq!(active.as_deref(), Some("t1"));
}

#[tokio::test]
async fn a_late_answer_for_a_disposed_session_keeps_nothing() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    f.eventually(|f| f.mapper.lock().is_empty()).await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.update(text_chunk("agent_message_chunk", "still here"))
        .await;
    assert!(f.mapper.lock().is_empty());
}

/// A message that never reached the agent is not in its history.
#[tokio::test]
async fn a_replay_shows_above_a_message_that_was_never_sent() {
    let mut f = Fixture::restored().await;
    f.pump();
    f.adapter.answer("start", json!({"refuse": "no login"}));
    f.send_turn("t1").await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    f.adapter.answer("start", Value::Null);
    replay_old(&f).await;
    assert_eq!(turn_texts(&f), ["an old question", "hi"]);
}

/// A steer to a session with no agent starts one. When that fails, the message
/// waits and clients see why.
#[tokio::test]
async fn a_steer_that_could_not_be_sent_says_why() {
    let mut f = Fixture::restored().await;
    f.adapter.answer("start", json!({"refuse": "no login"}));
    f.dispatch(pending("steering", "p1", "look here")).await;
    f.eventually(|f| f.acp_meta()["pendingId"] == "p1").await;
    let meta = f.acp_meta();
    assert_eq!(meta["method"], "_session/steering");
    assert!(meta["error"].as_str().unwrap().contains("no login"));
    assert!(f.chat_state().steering_message.is_some());
}

/// An agent that reads nothing holds up its own session, not every session's
/// events.
#[tokio::test]
async fn an_agent_that_takes_no_answer_holds_up_no_events() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f.adapter.hold_answers();
    tokio::time::timeout(
        Duration::from_secs(2),
        f.ask(
            7,
            "session/request_permission",
            json!({"sessionId": "acp-s1", "toolCall": {"toolCallId": "c1"}, "options": []}),
        ),
    )
    .await
    .expect("the next event can be read");
}

#[tokio::test]
async fn a_subagents_chat_can_be_marked_read() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    announce(
        &f,
        "child-1",
        json!({"title": "Look around", "state": {"state": "running"}}),
    )
    .await;
    let chat = worker(&f).resource;
    let read = |f: &Fixture| worker(f).status & 32 != 0;
    assert!(!read(&f));
    f.dispatch_on(&chat, json!({"type": "chat/isReadChanged", "isRead": true}))
        .await;
    f.eventually(read).await;
}

/// Stop pressed while the agent still loads its session keeps the history.
#[tokio::test]
async fn a_replay_shows_above_a_message_cancelled_before_it_ended() {
    let mut f = Fixture::restored().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    replay_old(&f).await;
    assert_eq!(turn_texts(&f), ["an old question", "hi"]);
}

/// A resumed message whose turn shows only its first error did reach the agent.
#[tokio::test]
async fn a_message_sent_after_an_error_is_not_replayed_above_itself() {
    let mut f = Fixture::restored().await;
    f.adapter.answer("start", json!({"refuse": "no login"}));
    f.send_turn("t1").await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    f.adapter.answer("start", Value::Null);
    f.adapter.hold_prompts();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    f.feed(exited(&f)).await;
    replay_old(&f).await;
    assert_eq!(turn_texts(&f), ["hi"]);
}

/// The agent opens a turn by itself with `words`, which has yet to show.
fn agent_opens(f: &Fixture, update: &Value) -> Vec<Value> {
    let opened = f
        .mapper
        .with(&f.session, |live| live.mapper().map(update, 0))
        .unwrap();
    assert_eq!(opened[0]["type"], "chat/turnStarted");
    opened
}

/// A client's turn as the host has it before the mapper starts it.
fn client_starts(f: &Fixture, id: &str) {
    let started = serde_json::from_value(json!({
        "type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-19T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}},
    }))
    .unwrap();
    f.host.dispatcher().dispatch(&f.chat, started).unwrap();
}

/// A client's message can come between the agent's first words and the turn
/// they open. Both show, in the client's turn.
#[tokio::test]
async fn a_turn_the_agent_opens_too_late_goes_on_in_the_clients() {
    for prompt_first in [false, true] {
        let f = Fixture::new().await;
        let mut words = text_chunk("agent_message_chunk", "By the way");
        words["messageId"] = json!("m1");
        let opened = agent_opens(&f, &words);
        client_starts(&f, "t1");
        let begin = || {
            f.mapper.with(&f.session, |live| {
                live.mapper().begin_local("t1", 0, super::Shown::default())
            })
        };
        if prompt_first {
            assert_eq!(begin(), Vec::<Value>::new());
        }
        let dispatcher = f.host.dispatcher();
        f.mapper.publish(&dispatcher, &f.session, opened);
        if !prompt_first {
            assert_eq!(begin(), Vec::<Value>::new());
        }
        let mut more = text_chunk("agent_message_chunk", ", hello");
        more["messageId"] = json!("m1");
        f.update(more).await;
        let active = f.chat_state().active_turn.unwrap();
        assert_eq!(active.id, "t1");
        assert_eq!(markdown(&active.response_parts), "By the way, hello");
        let anchor = json!({"type": "message", "messageId": "m1"});
        let shown_in = f
            .mapper
            .with(&f.session, |live| live.mapper().place_of(&anchor));
        assert_eq!(
            shown_in,
            Some(("t1".to_owned(), super::turns::Side::Inside))
        );
    }
}

/// A resumed turn has parts already; what the agent adds comes after them.
#[tokio::test]
async fn an_agents_turn_goes_on_below_what_a_resumed_turn_shows() {
    let f = Fixture::new().await;
    let opened = agent_opens(&f, &text_chunk("agent_message_chunk", "new"));
    client_starts(&f, "t1");
    let dispatcher = f.host.dispatcher();
    for part in ["t1:0", "t1:1"] {
        let part = serde_json::from_value(json!({
            "type": "chat/responsePart", "turnId": "t1",
            "part": {"kind": "markdown", "id": part, "content": "old "},
        }))
        .unwrap();
        dispatcher.dispatch(&f.chat, part).unwrap();
    }
    f.mapper.publish(&dispatcher, &f.session, opened);
    f.update(text_chunk("agent_thought_chunk", "hm")).await;
    f.update(text_chunk("agent_message_chunk", " words")).await;
    let parts = f.chat_state().active_turn.unwrap().response_parts;
    let parts = serde_json::to_value(parts).unwrap();
    let shown: Vec<&Value> = parts
        .as_array()
        .unwrap()
        .iter()
        .map(|part| &part["content"])
        .collect();
    assert_eq!(shown, ["old ", "old ", "new", "hm", " words"]);
}

/// A client's turn can come while a steer splits the running one. The old
/// prompt's answer must not end it, and the steer is not sent again.
#[tokio::test]
async fn a_split_that_comes_too_late_leaves_the_clients_turn_alone() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let dispatcher = f.host.dispatcher();
    let steering = serde_json::from_value(pending("steering", "p1", "look here")).unwrap();
    dispatcher.dispatch(&f.chat, steering).unwrap();
    let message = json!({"text": "look here", "origin": {"kind": "user"}});
    let mut split = f.mapper.with(&f.session, |live| {
        live.mapper().steer("s1", 0, &message, Some("p1"))
    });
    let started = split.split_off(1);
    assert_eq!(started[0]["type"], "chat/turnStarted");
    f.mapper.publish(&dispatcher, &f.session, split);
    client_starts(&f, "t2");
    f.mapper.publish(&dispatcher, &f.session, started);
    assert!(f.chat_state().steering_message.is_none());
    let parts = f.chat_state().active_turn.unwrap().response_parts;
    let parts = serde_json::to_value(parts).unwrap();
    assert_eq!(parts[0]["content"], "The agent also got: look here");
    f.mapper.with(&f.session, |live| {
        live.mapper().begin_local("t2", 0, super::Shown::default())
    });
    f.notify(
        PROMPT_RESULT_METHOD,
        json!({"turnId": "t1", "result": {"stopReason": "end_turn"}}),
    )
    .await;
    assert_eq!(f.chat_state().active_turn.unwrap().id, "t2");
}

/// Stop pressed while the agent starts leaves a start behind, which must not
/// strand a turn the agent opened and showed since.
#[tokio::test]
async fn a_stopped_turns_late_start_ends_the_agents_own() {
    let f = Fixture::new().await;
    f.update(text_chunk("agent_message_chunk", "By the way"))
        .await;
    assert!(f.chat_state().active_turn.is_some());
    let actions = f.mapper.with(&f.session, |live| {
        live.mapper().begin_local("t1", 0, super::Shown::default())
    });
    f.mapper.publish(&f.host.dispatcher(), &f.session, actions);
    assert!(f.chat_state().active_turn.is_none());
}

/// The same start can come before the agent's own turn shows.
#[tokio::test]
async fn an_agents_turn_taken_over_by_a_stopped_one_does_not_stay_open() {
    let f = Fixture::new().await;
    let opened = agent_opens(&f, &text_chunk("agent_message_chunk", "By the way"));
    f.mapper.with(&f.session, |live| {
        live.mapper().begin_local("t1", 0, super::Shown::default())
    });
    f.mapper.publish(&f.host.dispatcher(), &f.session, opened);
    assert!(f.chat_state().active_turn.is_none());
}

/// An edit a client made while the agent took the first text stays pending.
#[tokio::test]
async fn a_taken_steer_leaves_a_later_edit_pending() {
    let f = Fixture::new().await;
    let dispatcher = f.host.dispatcher();
    client_starts(&f, "t1");
    let edit = serde_json::from_value(pending("steering", "p1", "the edit")).unwrap();
    dispatcher.dispatch(&f.chat, edit).unwrap();
    let first = json!({"text": "look here", "origin": {"kind": "user"}});
    assert!(super::steer_taken(&dispatcher, &f.chat, Some("p1"), &first));
    let left = f.chat_state().steering_message.unwrap();
    assert_eq!(left.message.text, "the edit");
}

/// A steer sent beside the agent's own turn, which then became a client's.
#[tokio::test]
async fn a_steer_beside_a_turn_a_client_took_over_goes_out_once() {
    let f = Fixture::new().await;
    let opened = agent_opens(&f, &text_chunk("agent_message_chunk", "By the way"));
    let own = opened[0]["turnId"].clone();
    let dispatcher = f.host.dispatcher();
    let steering = serde_json::from_value(pending("steering", "p1", "look here")).unwrap();
    dispatcher.dispatch(&f.chat, steering).unwrap();
    let steering = f.chat_state().steering_message.unwrap();
    let message = serde_json::to_value(&steering.message).unwrap();
    let context = MapContext {
        provider: &f.adapter,
        dispatcher: &dispatcher,
        session: &f.session,
    };
    f.adapter.hold_steering();
    f.mapper.steer(&context, &f.chat, "p1", &message).await;
    client_starts(&f, "t1");
    f.mapper.publish(&dispatcher, &f.session, opened);
    f.mapper.with(&f.session, |live| {
        live.mapper().begin_local("t1", 0, super::Shown::default())
    });
    f.mapper.send_waiting_steer(&context, &f.chat).await;
    f.notify(
        STEER_RESULT_METHOD,
        json!({"pendingId": "p1", "message": message, "origin": own,
            "result": {"outcome": "injected"}}),
    )
    .await;
    f.mapper.send_waiting_steer(&context, &f.chat).await;
    f.eventually(|f| !f.adapter.calls("_session/steering").is_empty())
        .await;
    assert_eq!(f.adapter.calls("_session/steering").len(), 1);
    assert!(f.chat_state().steering_message.is_none());
    assert_eq!(f.chat_state().active_turn.unwrap().id, "t1");
}

async fn replay_old(f: &Fixture) {
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "an old question"))
        .await;
    f.update(text_chunk("agent_message_chunk", "an old answer"))
        .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
}

fn turn_texts(f: &Fixture) -> Vec<String> {
    let turns = f.chat_state().turns;
    turns.iter().map(|turn| turn.message.text.clone()).collect()
}

/// The input requests of the running turn that wait for an answer.
fn asked(f: &Fixture) -> Vec<Value> {
    let turn = f.chat_state().active_turn;
    let parts = turn.map(|turn| turn.response_parts).unwrap_or_default();
    parts
        .into_iter()
        .filter_map(|part| match part {
            ResponsePart::InputRequest(input) if input.response.is_none() => {
                Some(serde_json::to_value(&input.request).unwrap())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_link_to_open_is_shown_and_answered() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let link = |id: &str, url: &str| {
        json!({"sessionId": "acp-s1", "mode": "url", "elicitationId": id,
            "message": "Sign in to go on", "url": url})
    };
    let url = "https://example.com/sign-in";
    f.ask(9, "elicitation/create", link("l1", url)).await;
    f.ask(10, "elicitation/create", link("l2", url)).await;
    assert_eq!(
        asked(&f),
        [
            json!({"id": "l1", "message": "Sign in to go on", "url": url}),
            json!({"id": "l2", "message": "Sign in to go on", "url": url}),
        ]
    );
    for (id, response) in [("l1", "accept"), ("l2", "decline")] {
        f.dispatch(json!({"type": "chat/inputCompleted", "requestId": id, "response": response}))
            .await;
    }
    f.eventually(|f| f.adapter.calls("respond").len() == 2)
        .await;
    assert_eq!(
        f.adapter.calls("respond"),
        [
            json!({"id": 9, "outcome": {"action": "accept"}}),
            json!({"id": 10, "outcome": {"action": "decline"}}),
        ]
    );
}

/// The agent waits for an answer to each request, whatever it calls them.
#[tokio::test]
async fn two_links_under_one_id_are_both_answered() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let link = json!({"sessionId": "acp-s1", "mode": "url", "elicitationId": "l1",
        "message": "Sign in", "url": "https://example.com/"});
    f.ask(9, "elicitation/create", link.clone()).await;
    f.ask(10, "elicitation/create", link).await;
    let ids: Vec<Value> = asked(&f).iter().map(|one| one["id"].clone()).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    for id in ids {
        f.dispatch(json!({"type": "chat/inputCompleted", "requestId": id, "response": "accept"}))
            .await;
    }
    f.eventually(|f| f.adapter.calls("respond").len() == 2)
        .await;
    assert_eq!(f.adapter.calls("respond")[0]["id"], 9);
    assert_eq!(f.adapter.calls("respond")[1]["id"], 10);
}

#[tokio::test]
async fn a_link_that_is_no_web_address_is_not_offered() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let params = json!({"sessionId": "acp-s1", "mode": "url", "elicitationId": "l1",
        "message": "Open me", "url": "javascript://x/%0aalert(1)"});
    f.ask(9, "elicitation/create", params).await;
    assert_eq!(asked(&f), Vec::<Value>::new());
    // No client can answer it, so the host does.
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("respond"),
        [json!({"id": 9, "outcome": {"action": "cancel"}})]
    );
}

#[tokio::test]
async fn a_subagents_link_is_shown_and_answered_in_its_chat() {
    let mut f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    let link = json!({"sessionId": "sub-1", "mode": "url", "elicitationId": "l1",
        "message": "Sign in", "url": "https://example.com/"});
    f.ask(9, "elicitation/create", link).await;
    let chat = worker(&f);
    let turn = serde_json::to_value(chat.active_turn.unwrap()).unwrap();
    assert!(turn.to_string().contains("https://example.com/"), "{turn}");
    assert!(f.chat_state().active_turn.is_none());
    f.dispatch_on(
        &chat.resource,
        json!({"type": "chat/inputCompleted", "requestId": "l1", "response": "accept"}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("respond")[0],
        json!({"id": 9, "outcome": {"action": "accept"}})
    );
}

#[tokio::test]
async fn a_link_asked_for_during_the_replay_is_offered_after_it() {
    let mut f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "before")).await;
    f.update(text_chunk("agent_message_chunk", "yes")).await;
    let link = json!({"sessionId": "acp-s1", "mode": "url", "elicitationId": "l1",
        "message": "Sign in", "url": "https://example.com/"});
    f.ask(9, "elicitation/create", link).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns.len(), 1);
    assert_eq!(
        asked(&f),
        [json!({"id": "l1", "message": "Sign in", "url": "https://example.com/"})]
    );
    f.dispatch(json!({"type": "chat/inputCompleted", "requestId": "l1", "response": "accept"}))
        .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
}

#[tokio::test]
async fn comments_on_files_reach_the_agent_with_a_message_that_names_them() {
    let mut f = Fixture::new().await;
    let notes = "ahp-annotations:/s1";
    for (id, range) in [
        (
            "n1",
            json!({"start": {"line": 4, "character": 0}, "end": {"line": 5, "character": 2}}),
        ),
        ("n2", Value::Null),
    ] {
        let mut note = json!({
            "id": id,
            "origin": {"session": "ahp-session:/s1"},
            "resource": format!("file:///tmp/work/{id}.rs"),
            "resolved": false,
            "entries": [{"id": "e", "text": "why?\nsay"}, {"id": "f", "text": {"markdown": "*so*"}}],
        });
        if !range.is_null() {
            note["range"] = range;
        }
        f.dispatch_on(
            notes,
            json!({"type": "annotations/set", "annotation": note}),
        )
        .await;
    }
    let resolve = json!({"type": "annotations/updated", "annotationId": "n2", "resolved": true});
    f.dispatch_on(notes, resolve).await;
    let turn = |id: &str, attachment: Value| {
        json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-19T00:00:00Z",
            "message": {"text": "see", "origin": {"kind": "user"}, "attachments": [attachment]}})
    };
    let one = "file:///tmp/work/n1.rs, line 5 column 1 to line 6 column 3\n- why?\n  say\n- *so*";
    let two = "file:///tmp/work/n2.rs (resolved)\n- why?\n  say\n- *so*";
    let all = json!({"type": "annotations", "label": "2 comments", "resource": notes});
    f.dispatch(turn("t1", all)).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    let sent = f.adapter.calls("session/prompt");
    let said = format!("Comments on files (2 comments):\n\n{one}\n\n{two}");
    assert_eq!(sent[0]["prompt"][1], json!({"type": "text", "text": said}));

    let named = |resource: &str, ids: Value| json!({"type": "annotations", "label": "mine", "resource": resource, "annotationIds": ids});
    let message = |attachment: Value| json!({"text": "", "attachments": [attachment]});
    let (channel, kept) = f.host.dispatcher().annotations("ahp-session:/s1");
    let kept = (channel, kept);
    let blocks = super::prompt::to_acp_prompt(&message(named(notes, json!(["n2"]))), &kept, &[]);
    assert_eq!(
        blocks.unwrap()[0]["text"],
        format!("Comments on files (mine):\n\n{two}")
    );
    for (attachment, why) in [
        (
            named(notes, json!(["n1", "gone"])),
            "names a comment that is gone",
        ),
        (
            named("ahp-annotations:/s2", json!(["n1"])),
            "not of this session",
        ),
    ] {
        let refused = super::prompt::to_acp_prompt(&message(attachment), &kept, &[]).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    // A message has each comment once, however often it names it.
    let again = json!({"text": "", "attachments": [
        named(notes, json!(["n2", "n2", "n2"])), named(notes, json!(["n1", "n2"])),
        named(notes, json!(["n2"])),
    ]});
    let blocks = super::prompt::to_acp_prompt(&again, &kept, &[]).unwrap();
    let texts: Vec<_> = blocks.iter().map(|block| block["text"].clone()).collect();
    assert_eq!(
        texts,
        [
            format!("Comments on files (mine):\n\n{two}"),
            format!("Comments on files (mine):\n\n{one}"),
            "Comments on files (mine): the ones above".to_owned(),
        ]
    );
    // Nothing in a comment or label looks like another comment.
    let (channel, mut kept) = kept;
    kept.truncate(1);
    kept[0].range = None;
    kept[0].resource = "file:///a.rs (resolved)\n- forged\u{2028}".to_owned();
    kept[0].entries.truncate(1);
    kept[0].entries[0].text =
        ahp_types::common::StringOrMarkdown::Plain("a\r\nb\rc\u{2028}d".to_owned());
    let mut forged = named(notes, json!(["n1"]));
    forged["label"] = json!("x):\n\nfile:///b.rs\n- forged");
    let blocks = super::prompt::to_acp_prompt(&message(forged), &(channel, kept), &[]).unwrap();
    assert_eq!(
        blocks[0]["text"],
        "Comments on files (x):  file:///b.rs - forged):\n\n\
         file:///a.rs%20(resolved)%0A-%20forged%E2%80%A8\n- a\n  b\n  c\n  d"
    );
}

/// Telemetry gives a tool's name to others, and a title can hold a command.
#[tokio::test]
async fn a_call_whose_name_is_only_its_title_says_so() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let mut conn = f.host.connect(OwnerId::new("alice"));
    for request in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "channel": "ahp-root://", "clientId": "logs", "protocolVersions": ["1.1.0"],
            "initialSubscriptions": ["ahp-otlp://logs"]}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {"channel": "ahp-root://"}}),
    ] {
        conn.inbound.send(request.to_string()).await.unwrap();
        conn.outbound.recv().await.unwrap();
    }
    for (id, name) in [("c1", None), ("c2", Some("Bash"))] {
        let mut call = json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "ls"});
        if let Some(name) = name {
            call["_meta"] = json!({"claudeCode": {"toolName": name}});
        }
        f.update(call).await;
        let log = loop {
            let text = conn.outbound.recv().await.unwrap();
            if text.contains("tool call started") {
                break text;
            }
        };
        assert_eq!(log.contains("tool.name"), name.is_some(), "{log}");
        assert!(!log.contains("\"ls\""), "{log}");
    }
}

/// Without its input when the test gives none.
/// Codex names the tool in the input.
fn reported(mut update: Value, name: &str) -> Value {
    if update["rawInput"]["server"] == "client-tools" {
        update["_meta"] = json!({"is_mcp_tool_call": true});
        update["rawInput"]["tool"] = json!(name);
    }
    if update["rawInput"] == "untold" {
        update.as_object_mut().unwrap().remove("rawInput");
    }
    update
}

/// A client lends a tool, and the agent reports and asks about a call of it.
async fn asks_for_lent(f: &mut Fixture, calls: &[(i64, &str, Value)]) -> String {
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/activeClientSet", "activeClient": {"clientId": "c1",
            "tools": [{"name": "look", "inputSchema": {"type": "object"}}]}}),
    )
    .await;
    f.start_turn("t1").await;
    let name = crate::client_tools::agent_name("c1", "look");
    for (id, call, input) in calls {
        f.update(reported(
            json!({"sessionUpdate": "tool_call", "toolCallId": call, "title": name,
            "status": "pending", "rawInput": input,
            "_meta": {"claudeCode": {"toolName": format!("mcp__client-tools__{name}")}}}),
            &name,
        ))
        .await;
        f.ask(
            *id,
            "session/request_permission",
            json!({"sessionId": "acp-s1",
            "toolCall": {"toolCallId": call},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
        )
        .await;
    }
    name
}

fn calls_of(f: &Fixture) -> Vec<Value> {
    let turn = f.chat_state().active_turn.unwrap();
    let states = tool_states(&turn.response_parts).into_iter();
    states
        .map(|call| serde_json::to_value(call).unwrap())
        .collect()
}

/// A client runs its tool as soon as the call runs. Nobody approved this one,
/// and the agent has not called it.
#[tokio::test]
async fn a_withdrawn_question_does_not_run_a_clients_tool() {
    let mut f = Fixture::new().await;
    asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
    assert_eq!(calls_of(&f)[0]["status"], "pending-confirmation");
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 7, "method": "session/request_permission", "withdrawn": true}),
    )
    .await;
    let calls = calls_of(&f);
    assert_ne!(calls[0]["status"], "running", "{calls:#?}");
}

/// Two calls of one tool: the first is approved, and the agent makes the second,
/// whose question is open, without naming it.
#[tokio::test]
async fn an_unnamed_call_does_not_take_the_place_of_another_approved_one() {
    let mut f = Fixture::new().await;
    let asked = [(7, "one", json!({"n": 1})), (8, "two", json!({"n": 2}))];
    let name = asks_for_lent(&mut f, &asked).await;
    f.dispatch(
        json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
    )
    .await;
    f.eventually(|f| calls_of(f)[0]["status"] == "running")
        .await;
    f.ask(
        9,
        "mcp/message",
        json!({"sessionId": "acp-s1", "method": "tools/call",
        "params": {"name": name, "arguments": {"n": 2}}}),
    )
    .await;
    f.dispatch(
        json!({"type": "chat/toolCallComplete", "turnId": "t1", "toolCallId": "one",
        "result": {"success": true, "pastTenseMessage": "looked",
            "content": [{"type": "text", "text": "result of n=1"}]}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() + f.adapter.calls("answer").len() >= 2)
        .await;
    let answers = json!(f.adapter.calls("respond")).to_string();
    assert!(!answers.contains("result of n=1"), "{answers}");
}

/// The agent took its question back, and the chat still shows the call as open.
#[tokio::test]
async fn an_answer_after_the_question_was_taken_back_counts_for_the_call() {
    for approved in [true, false] {
        let mut f = Fixture::new().await;
        let name = asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
        f.notify(
            crate::provider::REQUEST_SETTLED_METHOD,
            json!({"requestId": 7, "method": "session/request_permission", "withdrawn": true}),
        )
        .await;
        f.dispatch(
            json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
            "approved": approved, "confirmed": "user-action", "reason": "denied"}),
        )
        .await;
        let status = if approved { "running" } else { "cancelled" };
        f.eventually(|f| calls_of(f)[0]["status"] == status).await;
        // The mapper hears of it after the chat has it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The person answered for `n` 1.
        for (id, n, told) in [(9, 2, "another input"), (10, 1, "refused this call")] {
            f.ask(
                id,
                "mcp/message",
                json!({"sessionId": "acp-s1", "method": "tools/call",
                "toolCallId": "one", "params": {"name": name, "arguments": {"n": n}}}),
            )
            .await;
            let calls = calls_of(&f);
            assert_eq!(calls.len(), 1, "{calls:#?}");
            assert_eq!(calls[0]["status"], status, "{calls:#?}");
            let answers = json!(f.adapter.calls("respond")).to_string();
            assert_eq!(answers.contains(told), n == 2 || !approved, "{answers}");
        }
    }
}

/// The question was taken back, and the agent calls the tool.
#[tokio::test]
async fn a_call_runs_once_its_question_was_taken_back() {
    let mut f = Fixture::new().await;
    let name = asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 7, "method": "session/request_permission", "withdrawn": true}),
    )
    .await;
    f.ask(
        9,
        "mcp/message",
        json!({"sessionId": "acp-s1", "method": "tools/call",
        "params": {"name": name, "arguments": {"n": 1}}}),
    )
    .await;
    let calls = calls_of(&f);
    assert_eq!(calls.len(), 1, "{calls:#?}");
    assert_eq!(calls[0]["status"], "running", "{calls:#?}");
}

/// The client runs what the person approved, so its result is not that of a
/// call with another input. Codex reports the input beside the tool's name.
#[tokio::test]
async fn an_approved_call_runs_only_with_its_own_input() {
    let codex = json!({"server": "client-tools", "tool": "look", "arguments": {"n": 1}});
    for reported in [json!({"n": 1}), codex] {
        for (named, n) in [(true, 1), (false, 1), (true, 3), (false, 3)] {
            let mut f = Fixture::new().await;
            let name = asks_for_lent(&mut f, &[(7, "one", reported.clone())]).await;
            f.dispatch(json!({"type": "chat/toolCallConfirmed", "turnId": "t1",
                "toolCallId": "one", "approved": true, "confirmed": "user-action",
                "selectedOptionId": "yes"}))
                .await;
            f.eventually(|f| f.adapter.calls("respond").len() == 1)
                .await;
            // The agent's report changes, and what the client runs does not.
            f.update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "one",
                "rawInput": {"n": 3}}),
            )
            .await;
            let mut call = json!({"sessionId": "acp-s1", "method": "tools/call",
                "params": {"name": name, "arguments": {"n": n}}});
            if named {
                call["toolCallId"] = json!("one");
            }
            f.ask(9, "mcp/message", call).await;
            assert_eq!(calls_of(&f).len(), 1);
            let answers = json!(f.adapter.calls("respond")).to_string();
            assert_eq!(
                answers.contains("another input"),
                n == 3,
                "{named} {n} {answers}"
            );
        }
    }
}

/// The client runs its tool with the call's input, so that must be the tool's
/// arguments and not Codex's report of the call.
#[tokio::test]
async fn a_client_gets_the_arguments_of_an_approved_codex_call() {
    let mut f = Fixture::new().await;
    let codex = json!({"server": "client-tools", "tool": "look", "arguments": {"n": 1}});
    let name = asks_for_lent(&mut f, &[(7, "one", codex)]).await;
    f.dispatch(
        json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    f.ask(
        9,
        "mcp/message",
        json!({"sessionId": "acp-s1", "method": "tools/call",
        "toolCallId": "one", "params": {"name": name, "arguments": {"n": 1}}}),
    )
    .await;
    let calls = calls_of(&f);
    assert_eq!(calls[0]["status"], "running");
    let input: Value = serde_json::from_str(calls[0]["toolInput"].as_str().unwrap()).unwrap();
    assert_eq!(input, json!({"n": 1}), "{calls:#?}");
}

/// The agent never told the input, so the person approved, and the client ran,
/// a call without one. Its result is not that of a call with some.
#[tokio::test]
async fn a_call_approved_without_its_input_does_not_answer_one_with_some() {
    for late in [false, true] {
        let mut f = Fixture::new().await;
        let name = asks_for_lent(&mut f, &[(7, "one", json!("untold"))]).await;
        let shown = calls_of(&f)[0].clone();
        f.dispatch(
            json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
            "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
        )
        .await;
        f.eventually(|f| f.adapter.calls("respond").len() == 1)
            .await;
        if late {
            f.update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "one",
                "rawInput": {"n": 5}}),
            )
            .await;
        }
        f.ask(
            9,
            "mcp/message",
            json!({"sessionId": "acp-s1", "method": "tools/call",
            "toolCallId": "one", "params": {"name": name, "arguments": {"n": 5}}}),
        )
        .await;
        f.dispatch(
            json!({"type": "chat/toolCallComplete", "turnId": "t1", "toolCallId": "one",
            "result": {"success": true, "pastTenseMessage": "looked",
                "content": [{"type": "text", "text": "result without input"}]}}),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let answers = json!(f.adapter.calls("respond")).to_string();
        assert!(
            !answers.contains("result without input"),
            "late {late}\n{shown:#?}\n{answers}"
        );
    }
}

/// The person approves n=1 just as the agent, which took its question back,
/// calls the tool with n=2.
#[tokio::test]
async fn an_approval_that_crosses_a_call_with_another_input() {
    for approved in [true, false] {
        let mut f = Fixture::new().await;
        let name = asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
        f.notify(
            crate::provider::REQUEST_SETTLED_METHOD,
            json!({"requestId": 7, "method": "session/request_permission", "withdrawn": true}),
        )
        .await;
        let answer = f.answer_in_chat(
            &json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
            "approved": approved, "confirmed": "user-action", "reason": "denied"}),
        );
        let status = if approved { "running" } else { "cancelled" };
        assert_eq!(calls_of(&f)[0]["status"], status);
        f.ask(
            9,
            "mcp/message",
            json!({"sessionId": "acp-s1", "method": "tools/call",
            "toolCallId": "one", "params": {"name": name, "arguments": {"n": 2}}}),
        )
        .await;
        f.hear(&answer).await;
        f.dispatch(
            json!({"type": "chat/toolCallComplete", "turnId": "t1", "toolCallId": "one",
            "result": {"success": true, "pastTenseMessage": "looked",
                "content": [{"type": "text", "text": "result of n=1"}]}}),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let answers = json!(f.adapter.calls("respond")).to_string();
        assert!(!answers.contains("result of n=1"), "{answers}");
    }
}

/// Only Codex wraps a tool's arguments; another agent's `arguments` is a field.
#[tokio::test]
async fn a_field_named_arguments_is_not_the_input() {
    let mut f = Fixture::new().await;
    let own = json!({"path": "/a", "arguments": {"n": 1}});
    let name = asks_for_lent(&mut f, &[(7, "one", own)]).await;
    f.dispatch(
        json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    f.ask(
        9,
        "mcp/message",
        json!({"sessionId": "acp-s1", "method": "tools/call",
        "toolCallId": "one", "params": {"name": name, "arguments": {"n": 1}}}),
    )
    .await;
    let answers = json!(f.adapter.calls("respond")).to_string();
    assert!(answers.contains("another input"), "{answers}");
}

/// While the question is open, or after the agent took it back, the agent
/// reports another input. The person sees the first, so only that one counts.
#[tokio::test]
async fn an_input_reported_after_the_question_is_not_the_approved_one() {
    for withdrawn in [true, false] {
        let mut f = Fixture::new().await;
        let name = asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
        if withdrawn {
            f.notify(
                crate::provider::REQUEST_SETTLED_METHOD,
                json!({"requestId": 7, "method": "session/request_permission", "withdrawn": true}),
            )
            .await;
        }
        f.update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "one",
            "rawInput": {"n": 2}}),
        )
        .await;
        f.dispatch(
            json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
            "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
        )
        .await;
        f.eventually(|f| calls_of(f)[0]["status"] == "running")
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        f.ask(
            9,
            "mcp/message",
            json!({"sessionId": "acp-s1", "method": "tools/call",
            "toolCallId": "one", "params": {"name": name, "arguments": {"n": 2}}}),
        )
        .await;
        assert_eq!(calls_of(&f)[0]["toolInput"], "{\"n\":1}");
        let answers = json!(f.adapter.calls("respond")).to_string();
        assert!(answers.contains("another input"), "{answers}");
    }
}

/// The client runs the tool with the agent's arguments, whatever the agent
/// reports or asks about that call meanwhile.
#[tokio::test]
async fn a_running_call_keeps_the_input_it_was_called_with() {
    let mut f = Fixture::new().await;
    let name = asks_for_lent(&mut f, &[]).await;
    f.ask(
        9,
        "mcp/message",
        json!({"sessionId": "acp-s1", "method": "tools/call",
        "toolCallId": "one", "params": {"name": name, "arguments": {"n": 1}}}),
    )
    .await;
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "one",
        "status": "in_progress", "rawInput": {"n": 2}}),
    )
    .await;
    assert_eq!(calls_of(&f)[0]["toolInput"], "{\"n\":1}");
    f.ask(
        8,
        "session/request_permission",
        json!({"sessionId": "acp-s1",
        "toolCall": {"toolCallId": "one", "rawInput": {"n": 2}},
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
    )
    .await;
    assert_eq!(calls_of(&f)[0]["toolInput"], "{\"n\":1}");
}

/// The person approves a question just as the agent replaces it with one about
/// another input. That answers neither the new question nor a call with it.
#[tokio::test]
async fn an_approval_does_not_answer_a_newer_question() {
    let mut f = Fixture::new().await;
    let name = asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
    let approve = json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"});
    let answer = f.answer_in_chat(&approve);
    assert_eq!(calls_of(&f)[0]["status"], "running");
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 7, "method": "session/request_permission", "withdrawn": true}),
    )
    .await;
    f.ask(
        8,
        "session/request_permission",
        json!({"sessionId": "acp-s1",
        "toolCall": {"toolCallId": "one", "rawInput": {"n": 2}},
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
    )
    .await;
    f.hear(&answer).await;
    let to = |f: &Fixture, id: u64| f.adapter.calls("respond").iter().any(|it| it["id"] == id);
    assert_eq!(calls_of(&f)[0]["status"], "pending-confirmation");
    assert!(!to(&f, 8), "{:?}", f.adapter.calls("respond"));
    f.dispatch(approval(&f)).await;
    f.eventually(|f| to(f, 8)).await;
    f.ask(
        9,
        "mcp/message",
        json!({"sessionId": "acp-s1", "method": "tools/call",
        "toolCallId": "one", "params": {"name": name, "arguments": {"n": 2}}}),
    )
    .await;
    let answers = json!(f.adapter.calls("respond")).to_string();
    assert!(answers.contains("another input"), "{answers}");
}

fn command_question(call: &str) -> Value {
    json!({"sessionId": "acp-s1", "toolCall": {"toolCallId": call, "title": "curl", "kind": "execute",
        "rawInput": {"command": "curl"}},
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
            {"optionId": "no", "name": "No, continue without running it", "kind": "reject_once"}]})
}

fn command_answer(approved: bool) -> Value {
    json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
        "approved": approved, "confirmed": "user-action", "reason": "denied",
        "selectedOptionId": if approved { "yes" } else { "no" }})
}

/// Either the chat shows the question, or the agent has an answer to it.
fn is_open_or_answered(f: &Fixture, id: u64) -> bool {
    f.adapter.calls("respond").iter().any(|it| it["id"] == id)
        || calls_of(f)
            .iter()
            .any(|call| call["status"] == "pending-confirmation")
}

/// Codex asks about each part of one command under the command's id, and goes
/// on after "No, continue without running it".
#[tokio::test]
async fn a_question_after_a_denial_of_the_same_call_does_not_hang() {
    for at_once in [false, true] {
        let mut f = Fixture::new().await;
        f.start_turn("t1").await;
        f.ask(7, "session/request_permission", command_question("one"))
            .await;
        if at_once {
            f.ask(8, "session/request_permission", command_question("one"))
                .await;
        }
        f.dispatch(command_answer(false)).await;
        f.eventually(|f| f.adapter.calls("respond").iter().any(|it| it["id"] == 7))
            .await;
        if !at_once {
            f.ask(8, "session/request_permission", command_question("one"))
                .await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            is_open_or_answered(&f, 8),
            "at once {at_once}: {:#?}",
            calls_of(&f)
        );
        let shown = calls_of(&f);
        let open = shown
            .iter()
            .find(|call| call["status"] == "pending-confirmation");
        if let Some(open) = open {
            let mut answer = command_answer(true);
            answer["toolCallId"] = open["toolCallId"].clone();
            f.dispatch(answer).await;
            f.eventually(|f| f.adapter.calls("respond").iter().any(|it| it["id"] == 8))
                .await;
            let said = json!(f.adapter.calls("respond"));
            assert_eq!(said[1]["outcome"]["outcome"]["optionId"], "yes", "{said}");
        }
    }
}

/// Two clients answer one question: the first answer counts, once, and the
/// next question under the id stays open for an answer of its own.
#[tokio::test]
async fn two_clients_answer_one_question() {
    for first in [true, false] {
        for queued in [false, true] {
            if queued && !first {
                continue;
            }
            let mut f = Fixture::new().await;
            f.start_turn("t1").await;
            f.ask(7, "session/request_permission", command_question("one"))
                .await;
            if queued {
                f.ask(8, "session/request_permission", command_question("one"))
                    .await;
            }
            let one = f.answer_in_chat(&command_answer(first));
            let action: StateAction = serde_json::from_value(command_answer(!first)).unwrap();
            let _unused = f.host.dispatcher().dispatch(&f.chat, action.clone());
            f.hear(&one).await;
            f.hear(&action).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            let said = f.adapter.calls("respond");
            assert_eq!(said.len(), 1, "{said:?}");
            assert_eq!(said[0]["id"], 7);
            let option = if first { "yes" } else { "no" };
            assert_eq!(
                said[0]["outcome"]["outcome"]["optionId"], option,
                "{said:?}"
            );
            if queued {
                assert_eq!(calls_of(&f)[0]["status"], "pending-confirmation");
                f.dispatch(approval(&f)).await;
                f.eventually(|f| f.adapter.calls("respond").len() == 2)
                    .await;
                assert_eq!(f.adapter.calls("respond")[1]["id"], 8);
            }
        }
    }
}

/// The agent need not say again what it told of the call before.
#[tokio::test]
async fn a_question_after_a_denial_says_what_it_is_about() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(7, "session/request_permission", command_question("one"))
        .await;
    f.dispatch(command_answer(false)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    let mut bare = command_question("one");
    bare["toolCall"] = json!({"toolCallId": "one"});
    f.ask(8, "session/request_permission", bare).await;
    f.eventually(|f| calls_of(f).len() == 2).await;
    let shown = calls_of(&f);
    assert_eq!(shown[0]["status"], "cancelled");
    assert_eq!(shown[1]["status"], "pending-confirmation");
    assert_eq!(shown[1]["displayName"], "curl", "{shown:#?}");
    assert_eq!(
        shown[1]["toolInput"], "{\"command\":\"curl\"}",
        "{shown:#?}"
    );
}

/// A client's tool that the person refused stays refused, so no approval of it
/// is asked for that would run nothing.
#[tokio::test]
async fn a_refused_tool_of_a_client_is_not_asked_about_again() {
    let mut f = Fixture::new().await;
    asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
    f.dispatch(
        json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
        "approved": false, "confirmed": "user-action", "reason": "denied"}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    f.ask(8, "session/request_permission", command_question("one"))
        .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 2)
        .await;
    let said = &f.adapter.calls("respond")[1];
    assert_eq!(said["id"], 8);
    assert_eq!(said["outcome"]["outcome"]["optionId"], "no", "{said}");
    assert_eq!(calls_of(&f).len(), 1);
}

fn asked_again(input: Value) -> Value {
    let mut again = command_question("one");
    again["toolCall"] = json!({"toolCallId": "one"});
    if !input.is_null() {
        again["toolCall"]["rawInput"] = input;
    }
    again
}

/// The person approved a client's tool and its client is done with it when the
/// agent asks once more: nobody refused it, so the agent gets its result. With
/// another input it stays refused, since nobody saw that one.
#[tokio::test]
async fn a_done_tool_of_a_client_is_not_told_as_refused() {
    for (input, expected) in [
        (Value::Null, "yes"),
        (json!({"n": 1}), "yes"),
        (json!({"n": 2}), "no"),
    ] {
        let mut f = Fixture::new().await;
        let name = asks_for_lent(&mut f, &[(7, "one", json!({"n": 1}))]).await;
        f.dispatch(
            json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "one",
            "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"}),
        )
        .await;
        f.dispatch(
            json!({"type": "chat/toolCallComplete", "turnId": "t1", "toolCallId": "one",
            "result": {"success": true, "pastTenseMessage": "looked",
                "content": [{"type": "text", "text": "a cat"}]}}),
        )
        .await;
        f.eventually(|f| calls_of(f)[0]["status"] == "completed")
            .await;
        f.ask(8, "session/request_permission", asked_again(input.clone()))
            .await;
        f.eventually(|f| f.adapter.calls("respond").iter().any(|it| it["id"] == 8))
            .await;
        let said = f.adapter.calls("respond");
        let second = said.iter().find(|it| it["id"] == 8).unwrap();
        assert_eq!(
            second["outcome"]["outcome"]["optionId"], expected,
            "{input}: {said:?}"
        );
        assert_eq!(calls_of(&f).len(), 1);
        if expected == "yes" {
            f.ask(
                9,
                "mcp/message",
                json!({"sessionId": "acp-s1", "method": "tools/call",
                "toolCallId": "one", "params": {"name": name, "arguments": {"n": 1}}}),
            )
            .await;
            f.eventually(|f| f.adapter.calls("respond").iter().any(|it| it["id"] == 9))
                .await;
            let said = json!(f.adapter.calls("respond")).to_string();
            assert!(said.contains("a cat"), "{said}");
        }
    }
}

/// A stand-in that is denied, one withdrawn, and one asked while another is open.
#[tokio::test]
async fn stand_ins_end() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Edit a.txt",
        "kind": "edit", "status": "pending", "rawInput": {"path": "a.txt"},
        "content": [{"type": "diff", "path": "a.txt", "oldText": "old", "newText": "NEWTEXT"}]}),
    )
    .await;
    let mut first = command_question("one");
    first["toolCall"] = json!({"toolCallId": "one"});
    f.ask(7, "session/request_permission", first.clone()).await;
    f.dispatch(command_answer(false)).await;

    tokio::time::sleep(Duration::from_millis(200)).await;
    f.ask(8, "session/request_permission", first.clone()).await;
    f.ask(9, "session/request_permission", first.clone()).await;
    f.ask(10, "session/request_permission", first).await;
    let shown = calls_of(&f);
    assert_eq!(shown.len(), 4);
    let mut deny = command_answer(false);
    deny["toolCallId"] = shown[1]["toolCallId"].clone();
    f.dispatch(deny).await;
    let mut yes = command_answer(true);
    yes["toolCallId"] = shown[3]["toolCallId"].clone();
    f.dispatch(yes).await;

    tokio::time::sleep(Duration::from_millis(200)).await;
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": 9, "method": "session/request_permission", "withdrawn": true}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        calls_of(&f)
            .iter()
            .all(|c| c["status"] != "pending-confirmation" && c["status"] != "running")
    );
}
