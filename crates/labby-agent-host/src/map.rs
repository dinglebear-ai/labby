//! Translation between AHP actions and ACP messages, including steering,
//! elicitation and verbatim passthrough of anything without a typed mapping.
//!
//! [`AcpMapper`] is the host's [`Mapper`]. Client actions become ACP calls:
//! `chat/turnStarted` a `session/prompt`, `chat/turnCancelled` a
//! `session/cancel`, a steering `chat/pendingMessageSet` a
//! `_session/steering`, `chat/toolCallConfirmed` and `chat/inputCompleted`
//! answers to the agent's permission and form requests.
//! Adapter messages become chat actions through a per-session `ChatMapper`, and
//! state changes always go through the `ahp` crate's reducers. Anything
//! without a mapping reaches clients verbatim under the session's
//! `_meta.acp`, so nothing is dropped.
//!
//! A prompt or steering request runs off the session's queue, so a cancel or
//! an approval can reach the agent while it waits. Its answer comes back
//! through the provider event channel, after every notification the adapter
//! sent before it, so a turn never ends ahead of its own output.
//!
//! A `session/load` replay, which the provider runtime marks with
//! [`HISTORY_STARTED_METHOD`] and [`HISTORY_LOADED_METHOD`], runs through a
//! fresh mapper into a scratch chat and reaches the chat as one
//! `chat/turnsLoaded`, as hydra-ahp's `replay.ts` does.
//!
//! The mapping is ported from hydra-ahp (MIT, Copyright (c) 2026 Sam
//! Magnuson, <https://github.com/smagnuso/hydra-ahp>): `src/bridge/mapping.ts`,
//! `turns.ts`, `elicitation.ts`, `prompt.ts` and `replay.ts`.

pub(crate) mod config;
mod elicitation;
mod prompt;
mod turns;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ahp::reducers::apply_action_to_chat;
use ahp_types::actions::StateAction;
use ahp_types::state::{ChatState, PendingMessageKind, ResponsePart};
use serde_json::{Map, Value, json};

use crate::host::{Dispatcher, MapContext, Mapper};
use crate::provider::{HISTORY_LOADED_METHOD, HISTORY_STARTED_METHOD, REQUEST_SETTLED_METHOD};
use crate::{ProviderEvent, ProviderEventSink, ProviderRuntime, SessionId};

use elicitation::{Folded, FormPlan};
use turns::{ChatMapper, field, now_ms, text};

/// The answer to a prompt the mapper sent, which it delivers to itself
/// through the provider event channel.
pub const PROMPT_RESULT_METHOD: &str = "_labby/prompt_result";
/// The answer to a steering request the mapper sent, delivered the same way.
pub const STEER_RESULT_METHOD: &str = "_labby/steer_result";

/// A permission request waiting for a client's confirmation.
#[derive(Debug)]
struct Parked {
    turn_id: String,
    request_id: Value,
    options: Vec<Value>,
}

/// A form request waiting for a client's answers.
#[derive(Debug)]
struct Form {
    turn_id: String,
    /// The AHP input request id clients answer; a refused answer asks again
    /// under a new one.
    ahp_id: String,
    request_id: Value,
    plan: FormPlan,
    revision: u32,
}

/// A turn whose prompt waits for a cancelled prompt to settle.
#[derive(Debug)]
struct Deferred {
    turn_id: String,
    started_ms: i64,
    existing_parts: usize,
    blocks: Vec<Value>,
}

/// A `session/load` replay being folded into turns.
struct History {
    mapper: ChatMapper,
    chat: ChatState,
}

#[derive(Default)]
struct Live {
    mapper: Option<ChatMapper>,
    /// The chat the session's turns run in.
    chat: Option<String>,
    /// A turn a client cancelled, until the agent answers its prompt.
    cancelled: Option<String>,
    /// A turn started before that answer came: its prompt waits for it, so
    /// the cancelled turn's last output cannot land in it.
    deferred: Option<Deferred>,
    /// By tool call id.
    parked: HashMap<String, Parked>,
    /// By elicitation id.
    forms: HashMap<String, Form>,
    history: Option<History>,
    /// Steering messages sent to the agent and not yet answered, by pending
    /// id with the text sent and the prompt it went beside, so one is never
    /// sent twice to the same prompt and an edit still is.
    steering: HashMap<String, (Value, Option<String>)>,
    /// Session config values the agent confirmed since its session result.
    config: Map<String, Value>,
}

impl Live {
    fn mapper(&mut self) -> &mut ChatMapper {
        self.mapper.get_or_insert_with(|| ChatMapper::new(false))
    }

    /// Forget the requests of a turn that ended.
    fn drop_turn(&mut self, turn_id: &str) {
        self.parked.retain(|_, parked| parked.turn_id != turn_id);
        self.forms.retain(|_, form| form.turn_id != turn_id);
    }
}

/// The typed ACP-to-AHP mapper. Hand the same [`ProviderEventSink`] to the
/// provider runtime and the mapper.
#[derive(Clone)]
pub struct AcpMapper {
    events: ProviderEventSink,
    sessions: Arc<Mutex<HashMap<SessionId, Live>>>,
}

impl std::fmt::Debug for AcpMapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AcpMapper")
    }
}

impl AcpMapper {
    /// A mapper that sends its prompt and steering answers to `events`, the
    /// channel the host's provider event pump reads.
    #[must_use]
    pub fn new(events: ProviderEventSink) -> Self {
        Self {
            events,
            sessions: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Live>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `f` on a session's state.
    fn with<T>(&self, session: &SessionId, f: impl FnOnce(&mut Live) -> T) -> T {
        f(self.lock().entry(session.clone()).or_default())
    }

    fn chat_of(&self, dispatcher: &Dispatcher, session: &SessionId) -> Option<String> {
        self.with(session, |live| live.chat.clone()).or_else(|| {
            dispatcher
                .session_state(&dispatcher.session_uri(session))
                .and_then(|state| state.default_chat)
        })
    }

    /// Apply actions built as JSON: chat actions to the session's chat,
    /// session actions to the session.
    fn publish(&self, dispatcher: &Dispatcher, session: &SessionId, actions: Vec<Value>) {
        if actions.is_empty() {
            return;
        }
        let chat = self.chat_of(dispatcher, session);
        let session_uri = dispatcher.session_uri(session);
        for mut raw in actions {
            let kind = text(&raw, "type").unwrap_or_default().to_owned();
            if kind == "chat/turnStarted" {
                keep_newer_steer(dispatcher, chat.as_deref(), &mut raw);
            }
            let channel = if kind.starts_with("session/") {
                Some(session_uri.as_str())
            } else {
                chat.as_deref()
            };
            let parsed = serde_json::from_value::<StateAction>(raw.clone());
            match (channel, parsed) {
                (Some(channel), Ok(action)) => {
                    if let Err(error) = dispatcher.dispatch(channel, action) {
                        tracing::debug!(
                            surface = "agent_host",
                            kind,
                            error,
                            "mapped action skipped"
                        );
                    }
                }
                _ => pass_through(dispatcher, session, json!({"unmapped": raw})),
            }
        }
    }

    async fn start_turn<P>(
        &self,
        context: &MapContext<'_, P>,
        chat: &str,
        turn_id: &str,
        message: &Value,
        existing_parts: usize,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let now = now_ms();
        let blocks = prompt::to_acp_prompt(message);
        let (actions, send) = self.with(context.session, |live| {
            live.chat = Some(chat.to_owned());
            match blocks {
                Err(reason) => {
                    let mut actions = live.mapper().begin_local(turn_id, now, existing_parts);
                    actions.extend(live.mapper().close_active("error", now, Some(&reason)));
                    if live.cancelled.is_some() {
                        // The cancelled prompt has not settled; its trailing
                        // output is still dropped.
                        live.mapper().silence();
                    }
                    (actions, None)
                }
                Ok(blocks) if live.cancelled.is_some() => {
                    live.deferred = Some(Deferred {
                        turn_id: turn_id.to_owned(),
                        started_ms: now,
                        existing_parts,
                        blocks,
                    });
                    (Vec::new(), None)
                }
                Ok(blocks) => (
                    live.mapper().begin_local(turn_id, now, existing_parts),
                    Some(blocks),
                ),
            }
        });
        self.publish(context.dispatcher, context.session, actions);
        if let Some(blocks) = send {
            self.send_prompt(context.provider, context.session, turn_id, blocks)
                .await;
        }
    }

    async fn send_prompt<P>(
        &self,
        provider: &P,
        session: &SessionId,
        turn_id: &str,
        blocks: Vec<Value>,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        self.spawn_request(
            provider,
            session,
            "session/prompt",
            json!({"prompt": blocks}),
            PROMPT_RESULT_METHOD,
            json!({"turnId": turn_id}),
        )
        .await;
    }

    /// Send a request off the session's queue and deliver its answer to the
    /// mapper as `answer_method`, with `tag`'s fields and `result` or `error`.
    /// Returns once the request is queued to the adapter (or waiting in line
    /// for room), so a later cancel cannot overtake it.
    async fn spawn_request<P>(
        &self,
        provider: &P,
        session: &SessionId,
        method: &'static str,
        params: Value,
        answer_method: &'static str,
        mut tag: Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let provider = provider.clone();
        let session = session.clone();
        let events = self.events.clone();
        let (queued, on_queue) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let request = provider.request(&session, method, params);
            tokio::pin!(request);
            let mut queued = Some(queued);
            // The first poll writes the frame; the rest only waits for the answer.
            let outcome = std::future::poll_fn(|cx| {
                let poll = request.as_mut().poll(cx);
                if let Some(queued) = queued.take() {
                    queued.send(()).ok();
                }
                poll
            })
            .await;
            match outcome {
                Ok(result) => tag["result"] = result,
                Err(error) => {
                    // An exit is the host's to report, as a resumable error.
                    if matches!(error, crate::AgentHostError::ProviderExited(_)) {
                        tag["exited"] = json!(true);
                    }
                    tag["error"] = json!(error.to_string());
                }
            }
            let answer = ProviderEvent::Notification {
                session_id: session.clone(),
                method: answer_method.to_owned(),
                params: tag,
            };
            if events.send(answer).await.is_err() {
                tracing::debug!(surface = "agent_host", "provider event sink closed");
            }
        });
        drop(on_queue.await);
    }

    async fn prompt_result<P>(
        &self,
        provider: &P,
        dispatcher: &Dispatcher,
        session: &SessionId,
        params: &Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let Some(turn_id) = text(params, "turnId") else {
            return;
        };
        if params.get("exited").is_some() {
            return;
        }
        let result = field(params, "result");
        let error = text(params, "error");
        let chat = self.chat_of(dispatcher, session);
        // A steered prompt's usage belongs to the turn now on screen.
        let visible = self
            .with(session, |live| {
                live.mapper().active_turn_id().map(str::to_owned)
            })
            .unwrap_or_else(|| turn_id.to_owned());
        let usage = result
            .get("usage")
            .filter(|usage| usage.is_object())
            .map(|usage| prompt_usage(dispatcher, chat.as_deref(), &visible, usage));
        let actions = self.with(session, |live| {
            if live.cancelled.as_deref() == Some(turn_id) {
                live.cancelled = None;
                live.mapper().unsilence();
                // The cancelled prompt settled, so a turn waiting on it starts.
                let deferred = live.deferred.take()?;
                let actions = live.mapper().begin_local(
                    &deferred.turn_id,
                    deferred.started_ms,
                    deferred.existing_parts,
                );
                return Some((actions, Some(deferred)));
            }
            if live.mapper().active_origin_id() != Some(turn_id) {
                return None;
            }
            let stop = if error.is_some() {
                "error"
            } else {
                text(result, "stopReason").unwrap_or("end_turn")
            };
            let active = live.mapper().active_turn_id().map(str::to_owned);
            let mut actions = Vec::new();
            if let (Some(usage), Some(active)) = (usage, &active) {
                actions.push(json!({"type": "chat/usage", "turnId": active, "usage": usage}));
            }
            actions.extend(live.mapper().close_active(stop, now_ms(), error));
            live.drop_turn(turn_id);
            if let Some(active) = active {
                live.drop_turn(&active);
            }
            Some((actions, None))
        });
        let Some((actions, deferred)) = actions else {
            return;
        };
        self.publish(dispatcher, session, actions);
        if let Some(deferred) = deferred {
            self.send_prompt(provider, session, &deferred.turn_id, deferred.blocks)
                .await;
            // A steer sent while the turn waited goes out behind its prompt.
            if let Some(chat) = chat.as_deref() {
                let context = MapContext {
                    provider,
                    dispatcher,
                    session,
                };
                self.send_waiting_steer(&context, chat).await;
            }
            return;
        }
        // The rest of the answer, such as its `_meta`, still reaches clients.
        let mut rest = result.as_object().cloned().unwrap_or_default();
        rest.remove("stopReason");
        rest.remove("usage");
        if !rest.is_empty() {
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/prompt", "result": rest}),
            );
        }
    }

    async fn steer<P>(&self, context: &MapContext<'_, P>, chat: &str, id: &str, message: &Value)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let (origin, deferred) = self.with(context.session, |live| {
            (
                live.mapper().active_origin_id().map(str::to_owned),
                live.deferred.is_some(),
            )
        });
        if deferred {
            // A turn waits for a cancel to settle; the steer stays pending and
            // is sent once that turn's prompt goes out.
            return;
        }
        let starting = context
            .dispatcher
            .chat_state(chat)
            .is_some_and(|state| state.active_turn.is_some());
        if origin.is_none() && starting {
            // The host just started a turn the mapper has yet to send; the
            // steer stays pending and follows that turn's prompt.
            return;
        }
        if origin.is_none() {
            // Nothing to steer: the message starts a turn of its own.
            let turn_id = uuid::Uuid::new_v4().to_string();
            let started = json!({
                "type": "chat/turnStarted",
                "turnId": turn_id,
                "startedAt": turns::iso(now_ms()),
                "message": message,
                "queuedMessageId": id,
            });
            self.with(context.session, |live| live.chat = Some(chat.to_owned()));
            self.publish(context.dispatcher, context.session, vec![started]);
            self.start_turn(context, chat, &turn_id, message, 0).await;
            return;
        }
        let claim = (message.clone(), origin.clone());
        let sent = self.with(context.session, |live| {
            live.steering.insert(id.to_owned(), claim.clone()) == Some(claim)
        });
        if sent {
            return;
        }
        match prompt::to_acp_prompt(message) {
            Ok(blocks) => {
                self.spawn_request(
                    context.provider,
                    context.session,
                    "_session/steering",
                    json!({"prompt": blocks}),
                    STEER_RESULT_METHOD,
                    json!({"pendingId": id, "message": message, "origin": origin}),
                )
                .await
            }
            Err(reason) => {
                self.with(context.session, |live| live.steering.remove(id));
                pass_through(
                    context.dispatcher,
                    context.session,
                    json!({"method": "_session/steering", "error": reason, "pendingId": id}),
                );
            }
        }
    }

    /// Send a steering message left pending while a turn was starting.
    async fn send_waiting_steer<P>(&self, context: &MapContext<'_, P>, chat: &str)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let running = self.with(context.session, |live| {
            live.mapper().active_origin_id().is_some()
        });
        let steering = context
            .dispatcher
            .chat_state(chat)
            .and_then(|state| state.steering_message);
        if let (true, Some(steering)) = (running, steering) {
            let message = serde_json::to_value(&steering.message).unwrap_or_default();
            self.steer(context, chat, &steering.id, &message).await;
        }
    }

    fn steer_result(&self, dispatcher: &Dispatcher, session: &SessionId, params: &Value) {
        // An answer for text a client has since edited leaves the edit
        // pending, for its own answer to consume.
        let current = text(params, "pendingId").is_some_and(|pending| {
            self.with(session, |live| {
                let answered = (
                    field(params, "message").clone(),
                    text(params, "origin").map(str::to_owned),
                );
                if live.steering.get(pending) == Some(&answered) {
                    live.steering.remove(pending);
                    true
                } else {
                    false
                }
            })
        });
        let outcome = text(field(params, "result"), "outcome");
        if params.get("error").is_some() || !matches!(outcome, Some("injected" | "startedNewTurn"))
        {
            // The steering message stays pending; clients see why.
            pass_through(
                dispatcher,
                session,
                json!({"method": "_session/steering", "answer": params}),
            );
            return;
        }
        let pending = text(params, "pendingId").filter(|_| current);
        let message = field(params, "message");
        let origin = text(params, "origin");
        let turn_id = uuid::Uuid::new_v4().to_string();
        let actions = self.with(session, |live| {
            // The agent took the steer into the prompt it was sent beside;
            // once that prompt is over, it must not split a later turn.
            if live.mapper().active_origin_id() != origin {
                return None;
            }
            Some(live.mapper().steer(&turn_id, now_ms(), message, pending))
        });
        let Some(actions) = actions else {
            pass_through(
                dispatcher,
                session,
                json!({"method": "_session/steering", "answer": params}),
            );
            return;
        };
        self.publish(dispatcher, session, actions);
    }

    fn session_update(&self, dispatcher: &Dispatcher, session: &SessionId, params: &Value) {
        let update = field(params, "update");
        if text(update, "sessionUpdate") == Some("session_info_update") {
            self.session_info(dispatcher, session, params);
            return;
        }
        if let Some(values) = config::update_values(update) {
            if text(update, "sessionUpdate") == Some("config_option_update") {
                refresh_config_options(dispatcher, session, update, &[]);
            }
            self.config_confirmed(dispatcher, session, values);
            // The update's other fields (new choices, names) still reach clients.
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/update", "params": params}),
            );
            return;
        }
        let now = now_ms();
        let (mapped, unmapped) = self.with(session, |live| match &mut live.history {
            Some(history) => {
                let mapped = history.mapper.map(update, now).map(|actions| {
                    for raw in actions {
                        if let Ok(action) = serde_json::from_value::<StateAction>(raw) {
                            drop(apply_action_to_chat(&mut history.chat, &action));
                        }
                    }
                    Vec::new()
                });
                (mapped, history.mapper.take_unmapped())
            }
            None => {
                let mapped = live.mapper().map(update, now);
                (mapped, live.mapper().take_unmapped())
            }
        });
        // Extension metadata, or content with no typed home, still reaches
        // clients beside what the update mapped to.
        let extended = unmapped || update.get("_meta").is_some() || params.get("_meta").is_some();
        match mapped {
            Some(actions) => {
                self.publish(dispatcher, session, actions);
                if extended {
                    pass_through(
                        dispatcher,
                        session,
                        json!({"method": "session/update", "params": params}),
                    );
                }
            }
            None => pass_through(
                dispatcher,
                session,
                json!({"method": "session/update", "params": params}),
            ),
        }
    }

    /// The agent reported config values: they become the session's.
    fn config_confirmed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        values: Map<String, Value>,
    ) {
        if values.is_empty() {
            return;
        }
        self.with(session, |live| live.config.extend(values.clone()));
        self.publish(
            dispatcher,
            session,
            vec![json!({"type": "session/configChanged", "config": values})],
        );
    }

    /// Send a client's config change to the agent. A refused change goes back
    /// to the value the agent last confirmed, and the refusal reaches clients.
    async fn change_config<P: ProviderRuntime>(
        &self,
        context: &MapContext<'_, P>,
        change: &Map<String, Value>,
    ) {
        let (dispatcher, session) = (context.dispatcher, context.session);
        let result = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.meta)
            .and_then(|mut meta| meta.remove("acpSession"))
            .unwrap_or(Value::Null);
        let keys: Vec<&String> = change.keys().collect();
        for (index, (key, value)) in change.iter().enumerate() {
            let (method, params) = config::set_request(&result, key, value);
            match context.provider.request(session, method, params).await {
                Ok(answer) => {
                    // set_config_option answers with every option's value, and
                    // those of keys still to be sent are older than the
                    // client's change, so they wait for their own answer.
                    let later = &keys[index + 1..];
                    refresh_config_options(dispatcher, session, &answer, later);
                    let mut confirmed = config::values(&answer);
                    confirmed
                        .entry(key.clone())
                        .or_insert_with(|| value.clone());
                    for later in later {
                        confirmed.remove(*later);
                    }
                    self.config_confirmed(dispatcher, session, confirmed);
                }
                Err(error) => {
                    let previous = self
                        .with(session, |live| live.config.get(key).cloned())
                        .or_else(|| config::values(&result).remove(key));
                    if let Some(previous) = previous {
                        self.publish(
                            dispatcher,
                            session,
                            vec![
                                json!({"type": "session/configChanged", "config": {key: previous}}),
                            ],
                        );
                    }
                    pass_through(
                        dispatcher,
                        session,
                        json!({"method": method, "configId": key, "error": error.to_string()}),
                    );
                }
            }
        }
    }

    /// ACP's session info: the title becomes the session's, and every other
    /// field still reaches clients.
    fn session_info(&self, dispatcher: &Dispatcher, session: &SessionId, params: &Value) {
        let update = field(params, "update");
        if let Some(title) = update.get("title").and_then(Value::as_str) {
            self.publish(
                dispatcher,
                session,
                vec![json!({"type": "session/titleChanged", "title": title})],
            );
        }
        let extra = update.as_object().is_some_and(|fields| {
            fields
                .keys()
                .any(|key| key != "sessionUpdate" && key != "title")
        });
        if extra {
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/update", "params": params}),
            );
        }
    }

    fn finish_history(&self, dispatcher: &Dispatcher, session: &SessionId, failed: bool) {
        let Some(mut history) = self.with(session, |live| live.history.take()) else {
            return;
        };
        if failed {
            // A load that failed partway shows no half-replayed history.
            return;
        }
        for raw in history.mapper.close_active("end_turn", now_ms(), None) {
            if let Ok(action) = serde_json::from_value::<StateAction>(raw) {
                drop(apply_action_to_chat(&mut history.chat, &action));
            }
        }
        let turns = std::mem::take(&mut history.chat.turns);
        let Some(chat) = self.chat_of(dispatcher, session) else {
            return;
        };
        // A chat that already shows turns was reattached; its history is
        // already on screen.
        if turns.is_empty()
            || dispatcher
                .chat_state(&chat)
                .is_none_or(|state| !state.turns.is_empty())
        {
            return;
        }
        let loaded = json!({"type": "chat/turnsLoaded", "turns": turns});
        self.publish(dispatcher, session, vec![loaded]);
    }

    fn permission(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        request_id: &Value,
        params: &Value,
    ) -> bool {
        let tool_call = field(params, "toolCall");
        let options: Vec<Value> = field(params, "options")
            .as_array()
            .cloned()
            .unwrap_or_default();
        let actions = self.with(session, |live| {
            let tool_call_id = text(tool_call, "toolCallId")?.to_owned();
            let turn_id = live.mapper().active_turn_id()?.to_owned();
            let shown = prompt::confirmation_options(&options);
            live.parked.insert(
                tool_call_id,
                Parked {
                    turn_id,
                    request_id: request_id.clone(),
                    options,
                },
            );
            Some(live.mapper().confirmation_ready(tool_call, shown))
        });
        let Some(actions) = actions else {
            return false;
        };
        self.publish(dispatcher, session, actions);
        true
    }

    fn elicitation(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        request_id: &Value,
        params: &Value,
    ) -> bool {
        let id = text(params, "elicitationId").map_or_else(
            || {
                format!(
                    "elicitation-{}",
                    request_id
                        .as_str()
                        .map_or_else(|| request_id.to_string(), str::to_owned)
                )
            },
            str::to_owned,
        );
        let request = self.with(session, |live| {
            let turn_id = live.mapper().active_turn_id()?.to_owned();
            let plan = elicitation::plan_form(params, &id)?;
            let request = plan.request.clone();
            live.mapper().note_form(true);
            live.forms.insert(
                id.clone(),
                Form {
                    turn_id,
                    ahp_id: id.clone(),
                    request_id: request_id.clone(),
                    plan,
                    revision: 0,
                },
            );
            Some(request)
        });
        let Some(request) = request else {
            return false;
        };
        self.publish(
            dispatcher,
            session,
            vec![json!({"type": "chat/inputRequested", "request": request})],
        );
        true
    }

    /// A client answered a form: fold its answers, or ask again naming the
    /// problem with the drafts kept.
    async fn answer_form<P: ProviderRuntime>(
        &self,
        context: &MapContext<'_, P>,
        chat: &str,
        request_id: &str,
        response: &Value,
        answers: Option<Map<String, Value>>,
    ) {
        let drafts = draft_answers(context.dispatcher.chat_state(chat).as_ref(), request_id);
        let mut flushed = Vec::new();
        let decided = self.with(context.session, |live| {
            let (key, form) = live
                .forms
                .iter_mut()
                .find(|(_, form)| form.ahp_id == request_id)?;
            let key = key.clone();
            let action = elicitation::action_of(response);
            if action != "accept" {
                flushed = live.mapper().note_form(false);
                let form = live.forms.remove(&key)?;
                return Some(Ok((form.request_id, json!({"action": action}))));
            }
            let mut merged = drafts;
            merged.extend(answers.unwrap_or_default());
            let problem = match elicitation::content_from(&form.plan.fields, &merged) {
                Folded::Content(content) => {
                    flushed = live.mapper().note_form(false);
                    let form = live.forms.remove(&key)?;
                    return Some(Ok((
                        form.request_id,
                        json!({"action": "accept", "content": content}),
                    )));
                }
                Folded::Missing(field) => format!("The question {field} needs an answer."),
                Folded::Invalid(problem) => format!("Please fix: {problem}."),
            };
            form.revision += 1;
            form.ahp_id = format!("{key}#{}", form.revision);
            let mut request = form.plan.request.clone();
            request["id"] = json!(form.ahp_id);
            request["message"] = json!(problem);
            request["answers"] = Value::Object(as_drafts(&merged));
            Some(Err(request))
        });
        match decided {
            Some(Ok((id, answer))) => {
                // A split the form held lands before the agent can answer on.
                self.publish(context.dispatcher, context.session, flushed);
                if let Err(error) = context
                    .provider
                    .respond(context.session, id, Ok(answer))
                    .await
                {
                    tracing::debug!(
                        surface = "agent_host",
                        kind = error.kind(),
                        "form answer not delivered"
                    );
                }
            }
            Some(Err(request)) => self.publish(
                context.dispatcher,
                context.session,
                vec![json!({"type": "chat/inputRequested", "request": request})],
            ),
            None => {}
        }
    }

    async fn confirm<P: ProviderRuntime>(
        &self,
        context: &MapContext<'_, P>,
        turn_id: &str,
        tool_call_id: &str,
        approved: bool,
        selected: Option<&str>,
    ) {
        let parked = self.with(context.session, |live| {
            if live
                .parked
                .get(tool_call_id)
                .is_none_or(|parked| parked.turn_id != turn_id)
            {
                return None;
            }
            let flushed = live.mapper().note_confirmed(tool_call_id);
            live.parked
                .remove(tool_call_id)
                .map(|parked| (parked, flushed))
        });
        let Some((parked, flushed)) = parked else {
            return;
        };
        let answer = prompt::choose_option(&parked.options, approved, selected).map_or_else(
            || json!({"outcome": {"outcome": "cancelled"}}),
            |option| json!({"outcome": {"outcome": "selected", "optionId": option}}),
        );
        // A split the approval held lands before the agent can answer on.
        self.publish(context.dispatcher, context.session, flushed);
        if let Err(error) = context
            .provider
            .respond(context.session, parked.request_id, Ok(answer))
            .await
        {
            tracing::debug!(
                surface = "agent_host",
                kind = error.kind(),
                "permission answer not delivered"
            );
        }
    }
}

/// A split released after a client edited its steering message must not
/// consume the edit: the newer text stays pending for its own answer.
fn keep_newer_steer(dispatcher: &Dispatcher, chat: Option<&str>, started: &mut Value) {
    let Some(pending) = text(started, "queuedMessageId") else {
        return;
    };
    let steering = chat
        .and_then(|chat| dispatcher.chat_state(chat))
        .and_then(|state| state.steering_message)
        .filter(|steering| steering.id == pending);
    if let Some(steering) = steering
        && serde_json::to_value(&steering.message).ok().as_ref() != started.get("message")
        && let Some(fields) = started.as_object_mut()
    {
        fields.remove("queuedMessageId");
    }
}

/// `chat/usage` for a prompt's token counts, keeping the context-window
/// report already on the turn.
fn prompt_usage(
    dispatcher: &Dispatcher,
    chat: Option<&str>,
    turn_id: &str,
    usage: &Value,
) -> Value {
    let mut meta = chat
        .and_then(|chat| dispatcher.chat_state(chat))
        .and_then(|state| state.active_turn)
        .filter(|turn| turn.id == turn_id)
        .and_then(|turn| turn.usage)
        .and_then(|usage| usage.meta)
        .unwrap_or_default();
    meta.insert("acp".to_owned(), usage.clone());
    let mut info = json!({"_meta": meta});
    for (from, to) in [
        ("inputTokens", "inputTokens"),
        ("outputTokens", "outputTokens"),
        ("cachedReadTokens", "cacheReadTokens"),
    ] {
        if let Some(count) = usage.get(from).filter(|count| count.is_number()) {
            info[to] = count.clone();
        }
    }
    info
}

/// The answers a client drafted on an open input request.
fn draft_answers(chat: Option<&ChatState>, request_id: &str) -> Map<String, Value> {
    chat.and_then(|chat| chat.active_turn.as_ref())
        .into_iter()
        .flat_map(|turn| &turn.response_parts)
        .find_map(|part| match part {
            ResponsePart::InputRequest(input) if input.request.id == request_id => {
                input.request.answers.as_ref()
            }
            _ => None,
        })
        .and_then(|answers| serde_json::to_value(answers).ok())
        .and_then(|answers| answers.as_object().cloned())
        .unwrap_or_default()
}

/// Answers as drafts, so a form asked again keeps what was typed.
fn as_drafts(answers: &Map<String, Value>) -> Map<String, Value> {
    answers
        .iter()
        .filter_map(|(key, answer)| {
            if text(answer, "state") == Some("skipped") {
                return Some((key.clone(), answer.clone()));
            }
            let value = answer.get("value")?;
            Some((key.clone(), json!({"state": "draft", "value": value})))
        })
        .collect()
}

/// A `config_option_update` lists every option the agent has now: it becomes
/// the agent's result under `_meta.acpSession`, which later changes are sent
/// by, and the session config schema, so new options and choices can be set.
/// A `session/set_config_option` answer lists them too. `pending` names keys a
/// client changed that the agent has not answered yet: they keep the value the
/// state has.
fn refresh_config_options(
    dispatcher: &Dispatcher,
    session: &SessionId,
    update: &Value,
    pending: &[&String],
) {
    let Some(options) = update
        .get("configOptions")
        .filter(|options| options.is_array())
    else {
        return;
    };
    let uri = dispatcher.session_uri(session);
    let state = dispatcher.session_state(&uri);
    let current = state
        .as_ref()
        .and_then(|state| state.config.as_ref())
        .map(|config| config.values.clone())
        .unwrap_or_default();
    let mut meta = state.and_then(|state| state.meta).unwrap_or_default();
    let mut result = meta.remove("acpSession").unwrap_or_else(|| json!({}));
    if let Some(fields) = result.as_object_mut() {
        fields.insert("configOptions".to_owned(), options.clone());
    }
    // With no options and no modes left, the session has no settings.
    let config = config::session_config(&result).or_else(|| {
        serde_json::from_value(
            json!({"schema": {"type": "object", "properties": {}}, "values": {}}),
        )
        .ok()
    });
    // The stored result holds the starting mode; a value the update does not
    // list (the mode, once changed) stays as last confirmed, and so does one
    // still waiting on the agent.
    if let Some(mut config) = config {
        let listed = config::values(update);
        for (key, value) in current {
            let keep = !listed.contains_key(&key) || pending.contains(&&key);
            if keep && config.schema.properties.contains_key(&key) {
                config.values.insert(key, value);
            }
        }
        dispatcher.set_session_config(&uri, config);
    }
    meta.insert("acpSession".to_owned(), result);
    let changed = StateAction::SessionMetaChanged(ahp_types::actions::SessionMetaChangedAction {
        meta: Some(meta),
    });
    if let Err(error) = dispatcher.dispatch(&uri, changed) {
        tracing::debug!(
            surface = "agent_host",
            error,
            "config options refresh skipped"
        );
    }
}

/// Send an adapter message to clients verbatim, as the session's
/// `_meta.acp`.
pub(crate) fn pass_through(dispatcher: &Dispatcher, session: &SessionId, acp: Value) {
    let uri = dispatcher.session_uri(session);
    let mut meta = dispatcher
        .session_state(&uri)
        .and_then(|state| state.meta)
        .unwrap_or_default();
    meta.insert("acp".to_owned(), acp);
    let changed = StateAction::SessionMetaChanged(ahp_types::actions::SessionMetaChangedAction {
        meta: Some(meta),
    });
    if let Err(error) = dispatcher.dispatch(&uri, changed) {
        tracing::debug!(
            surface = "agent_host",
            error,
            "passthrough dispatch skipped"
        );
    }
}

impl<P> Mapper<P> for AcpMapper
where
    P: ProviderRuntime + Clone + 'static,
{
    async fn client_action(&self, context: MapContext<'_, P>, channel: &str, action: &StateAction) {
        match action {
            StateAction::ChatTurnStarted(start) => {
                let message = serde_json::to_value(&start.message).unwrap_or_default();
                self.start_turn(&context, channel, &start.turn_id, &message, 0)
                    .await;
                self.send_waiting_steer(&context, channel).await;
            }
            StateAction::ChatTurnResume(resume) => {
                // The turn failed when its agent stopped; send its message again
                // to the reattached agent, keeping what the turn already shows.
                let active = context
                    .dispatcher
                    .chat_state(channel)
                    .and_then(|state| state.active_turn)
                    .filter(|turn| turn.id == resume.turn_id);
                if let Some(turn) = active {
                    let message = serde_json::to_value(&turn.message).unwrap_or_default();
                    let parts = turn.response_parts.len();
                    self.start_turn(&context, channel, &resume.turn_id, &message, parts)
                        .await;
                    self.send_waiting_steer(&context, channel).await;
                }
            }
            StateAction::ChatTurnCancelled(cancelled) => {
                let actions = self.with(context.session, |live| {
                    live.drop_turn(&cancelled.turn_id);
                    if live
                        .deferred
                        .as_ref()
                        .is_some_and(|deferred| deferred.turn_id == cancelled.turn_id)
                    {
                        // Its prompt was never sent.
                        live.deferred = None;
                        return Vec::new();
                    }
                    if live.mapper().active_turn_id() != Some(cancelled.turn_id.as_str()) {
                        return Vec::new();
                    }
                    // A steer split leaves the agent on the prompt it started
                    // first, whose answer carries that turn's id.
                    live.cancelled = live.mapper().active_origin_id().map(str::to_owned);
                    live.mapper().end_local(&cancelled.turn_id, now_ms())
                });
                self.publish(context.dispatcher, context.session, actions);
                if let Err(error) = context
                    .provider
                    .notify(context.session, "session/cancel", json!({}))
                    .await
                {
                    tracing::debug!(
                        surface = "agent_host",
                        kind = error.kind(),
                        "cancel not delivered"
                    );
                }
            }
            StateAction::ChatToolCallConfirmed(confirmed) => {
                self.confirm(
                    &context,
                    &confirmed.turn_id,
                    &confirmed.tool_call_id,
                    confirmed.approved,
                    confirmed.selected_option_id.as_deref(),
                )
                .await;
            }
            StateAction::ChatInputCompleted(completed) => {
                let response = serde_json::to_value(completed.response).unwrap_or_default();
                let answers = completed
                    .answers
                    .as_ref()
                    .and_then(|answers| serde_json::to_value(answers).ok())
                    .and_then(|answers| answers.as_object().cloned());
                self.answer_form(&context, channel, &completed.request_id, &response, answers)
                    .await;
            }
            StateAction::SessionConfigChanged(change) => {
                self.change_config(&context, &change.config).await;
            }
            StateAction::ChatPendingMessageSet(pending)
                if pending.kind == PendingMessageKind::Steering =>
            {
                let message = serde_json::to_value(&pending.message).unwrap_or_default();
                self.steer(&context, channel, &pending.id, &message).await;
            }
            _ => {}
        }
    }

    fn session_disposed(&self, session: &SessionId) {
        self.lock().remove(session);
    }

    fn session_detached(&self, session: &SessionId) {
        // The closed adapter answers nothing it was asked, so no cancel,
        // deferred turn or question waits on it; the chat stays known, and so
        // do the config values it last confirmed.
        if let Some(live) = self.lock().get_mut(session) {
            *live = Live {
                chat: live.chat.take(),
                config: std::mem::take(&mut live.config),
                ..Live::default()
            };
        }
    }

    fn session_attached(&self, session: &SessionId, config: &Map<String, Value>) {
        self.with(session, |live| live.config = config.clone());
    }

    async fn provider_event(&self, context: MapContext<'_, P>, event: ProviderEvent) {
        let (dispatcher, session) = (context.dispatcher, context.session);
        match event {
            ProviderEvent::Notification { method, params, .. } => match method.as_str() {
                HISTORY_STARTED_METHOD => self.with(session, |live| {
                    live.history = Some(History {
                        mapper: ChatMapper::new(true),
                        chat: scratch_chat(),
                    });
                }),
                HISTORY_LOADED_METHOD => {
                    let failed = params.get("failed").and_then(Value::as_bool) == Some(true);
                    self.finish_history(dispatcher, session, failed);
                }
                PROMPT_RESULT_METHOD => {
                    self.prompt_result(context.provider, dispatcher, session, &params)
                        .await;
                }
                STEER_RESULT_METHOD => self.steer_result(dispatcher, session, &params),
                "session/update" => self.session_update(dispatcher, session, &params),
                _ => {
                    if method == REQUEST_SETTLED_METHOD {
                        let settled = field(&params, "requestId").clone();
                        let flushed = self.with(session, |live| {
                            live.parked.retain(|_, parked| parked.request_id != settled);
                            let before = live.forms.len();
                            live.forms.retain(|_, form| form.request_id != settled);
                            let mut flushed = Vec::new();
                            for _ in live.forms.len()..before {
                                flushed.extend(live.mapper().note_form(false));
                            }
                            flushed
                        });
                        self.publish(dispatcher, session, flushed);
                    }
                    pass_through(
                        dispatcher,
                        session,
                        json!({"method": method, "params": params}),
                    );
                }
            },
            ProviderEvent::Request {
                request_id,
                method,
                params,
                ..
            } => {
                let shown = match method.as_str() {
                    "session/request_permission" => {
                        self.permission(dispatcher, session, &request_id, &params)
                    }
                    "elicitation/create" => {
                        self.elicitation(dispatcher, session, &request_id, &params)
                    }
                    _ => false,
                };
                let late = !shown
                    && matches!(
                        method.as_str(),
                        "session/request_permission" | "elicitation/create"
                    )
                    && self.with(session, |live| live.cancelled.is_some());
                if late {
                    // Sent before the agent saw the cancel, after the runtime
                    // settled what was open: ACP has the client answer it as
                    // cancelled, or the cancelled prompt never ends.
                    let answer = crate::provider::cancelled_answer(&method);
                    let settled = crate::provider::settled_params(&request_id, &method, &answer);
                    match context.provider.respond(session, request_id, answer).await {
                        Ok(()) => pass_through(
                            dispatcher,
                            session,
                            json!({"method": REQUEST_SETTLED_METHOD, "params": settled}),
                        ),
                        // NotFound: the runtime settled it already. Anything else
                        // leaves the cancelled prompt waiting on the agent.
                        Err(error) => tracing::warn!(
                            surface = "agent_host",
                            session = %session,
                            method = %method,
                            kind = error.kind(),
                            "could not answer a request that reached a cancelled turn"
                        ),
                    }
                } else if !shown {
                    pass_through(
                        dispatcher,
                        session,
                        json!({"method": method, "params": params, "requestId": request_id}),
                    );
                }
            }
            ProviderEvent::Exited { reason, .. } => {
                // The host ends the running turn; a resumed adapter starts over.
                self.lock().remove(session);
                pass_through(dispatcher, session, json!({"exited": reason}));
            }
        }
    }
}

fn scratch_chat() -> ChatState {
    serde_json::from_value(json!({
        "resource": "ahp-chat:/history",
        "title": "",
        "status": 1,
        "modifiedAt": turns::iso(now_ms()),
        "turns": [],
    }))
    .expect("chat state literal")
}

#[cfg(test)]
mod tests;
