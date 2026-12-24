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

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ahp::reducers::apply_action_to_chat;
use ahp_types::actions::StateAction;
use ahp_types::state::{ChatState, PendingMessageKind, ResponsePart};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::host::{Dispatcher, MapContext, Mapper, Unset};
use crate::provider::{HISTORY_LOADED_METHOD, HISTORY_STARTED_METHOD, REQUEST_SETTLED_METHOD};
use crate::{ProviderEvent, ProviderEventSink, ProviderRuntime, SessionId};

use elicitation::{Folded, FormPlan};
use turns::{ChatMapper, field, now_ms, text};

/// The answer to a prompt the mapper sent, which it delivers to itself
/// through the provider event channel.
pub const PROMPT_RESULT_METHOD: &str = "_labby/prompt_result";
/// The answer to a steering request the mapper sent, delivered the same way.
pub const STEER_RESULT_METHOD: &str = "_labby/steer_result";
/// The answer to a settings change the mapper sent, delivered the same way.
pub const CONFIG_RESULT_METHOD: &str = "_labby/config_result";

/// How long an agent may take to answer a settings change before the change
/// counts as refused.
const CONFIG_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// The settings changed ahead of it that the agent has yet to take. It is
    /// not sent if one of these fails; a later change does not count.
    after: HashSet<String>,
}

/// A settings change sent to the agent and not yet answered.
#[derive(Debug)]
struct Change {
    id: String,
    key: String,
    value: Value,
    /// Who waits for the answer, for one set on a just-started agent.
    done: Option<oneshot::Sender<Result<(), Unsettled>>>,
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
    /// A turn started before that answer came, or before the agent took the
    /// settings changed ahead of it: its prompt waits, so the cancelled turn's
    /// last output cannot land in it and it runs under those settings.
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
    /// Session config values the agent last confirmed.
    config: Map<String, Value>,
    /// The settings change the agent is working on. They go one at a time, so
    /// a session's last change is the one that stays.
    changing: Option<Change>,
    /// Settings changes waiting for it, oldest first, one per key.
    changes: VecDeque<(String, Value)>,
    /// What a client's change of several settings asked for, until the agent
    /// has taken them all: one can reset another, which is then set `again`.
    together: Map<String, Value>,
    again: bool,
    /// Changes counted as refused because the agent was slow. A late answer
    /// still says what the agent has now.
    overdue: HashMap<String, (String, Value)>,
    /// The settings changed ahead of the waiting turn that did not take, each
    /// with why. Also those of a change still under way, for a turn that comes.
    refused: BTreeMap<String, String>,
    /// A client's changes that went with a stopped agent, for the next start.
    lost: Map<String, Value>,
    /// The host has the agent's session result. An option list or a mode the
    /// agent sends before that is newer than the result.
    attached: bool,
    early_options: Option<Value>,
    early_mode: Option<Value>,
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

    /// Whether a settings change is with the agent or waiting to go.
    fn is_changing(&self) -> bool {
        self.changing.is_some() || !self.changes.is_empty()
    }

    /// Settings a client changed that the agent has not answered for yet.
    fn pending_keys(&self) -> HashSet<String> {
        self.changing
            .iter()
            .map(|change| change.key.clone())
            .chain(self.changes.iter().map(|(key, _)| key.clone()))
            .collect()
    }

    /// Once no change is left, check that the settings changed together all
    /// have the value asked for; `taken` is what the agent just confirmed. One
    /// that another reset is sent again, once. Returns those that then still
    /// have another value, each with why.
    fn recheck(&mut self, taken: &Map<String, Value>) -> Vec<(String, String)> {
        if self.is_changing() {
            return Vec::new();
        }
        let asked = std::mem::take(&mut self.together);
        let last = std::mem::take(&mut self.again);
        let mut lost = Vec::new();
        for (key, value) in in_order(&asked) {
            let now = taken.get(&key).or_else(|| self.config.get(&key));
            if now == Some(&value) {
                continue;
            }
            if last {
                lost.push((key, set_instead(now)));
            } else {
                self.changes.push_back((key, value));
            }
        }
        if self.is_changing() {
            self.together = asked;
            self.again = true;
        }
        if let Some(deferred) = &self.deferred {
            for (key, why) in &lost {
                if deferred.after.contains(key) {
                    self.refused.insert(key.clone(), why.clone());
                }
            }
        }
        lost
    }

    /// The adapter is gone: what it was asked goes with it. The chat, the
    /// notices held for the next turn and the settings it last confirmed stay
    /// known, and so do the changes a client is still owed. Returns the setting
    /// of each change that was under way, with its confirmed value if it has one.
    fn stop(&mut self) -> Vec<(String, Option<Value>)> {
        let settings = self.pending_keys();
        // One with `done` is the host's own, which hears that the agent stopped.
        let clients = self.changing.take().filter(|change| change.done.is_none());
        // One still waiting is newer than the one the agent had.
        self.lost.extend(
            clients
                .map(|change| (change.key, change.value))
                .into_iter()
                .chain(self.changes.drain(..)),
        );
        *self = Self {
            mapper: self.mapper.take().map(ChatMapper::stopped),
            chat: self.chat.take(),
            config: std::mem::take(&mut self.config),
            lost: std::mem::take(&mut self.lost),
            ..Self::default()
        };
        settings
            .into_iter()
            .map(|key| {
                let confirmed = self.config.get(&key).cloned();
                (key, confirmed)
            })
            .collect()
    }
}

/// The typed ACP-to-AHP mapper. Hand the same [`ProviderEventSink`] to the
/// provider runtime and the mapper.
#[derive(Clone)]
pub struct AcpMapper {
    events: ProviderEventSink,
    sessions: Arc<Mutex<HashMap<SessionId, Live>>>,
    config_timeout: Duration,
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
            config_timeout: CONFIG_TIMEOUT,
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
                Ok(blocks) if live.cancelled.is_some() || live.is_changing() => {
                    let mut after = live.pending_keys();
                    after.extend(live.together.keys().cloned());
                    live.deferred = Some(Deferred {
                        turn_id: turn_id.to_owned(),
                        started_ms: now,
                        existing_parts,
                        blocks,
                        after,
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
            None,
        )
        .await;
    }

    /// Send a request off the session's queue and deliver its answer to the
    /// mapper as `answer_method`, with `tag`'s fields and `result` or `error`.
    /// Returns once the request is queued to the adapter (or waiting in line
    /// for room), so a later cancel cannot overtake it. A request that takes
    /// longer than `limit` is answered with `timedOut` and an error; its own
    /// answer still follows, marked `late`.
    async fn spawn_request<P>(
        &self,
        provider: &P,
        session: &SessionId,
        method: &'static str,
        params: Value,
        answer_method: &'static str,
        mut tag: Value,
        limit: Option<Duration>,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let provider = provider.clone();
        let session = session.clone();
        let events = self.events.clone();
        let (queued, on_queue) = oneshot::channel();
        tokio::spawn(async move {
            let request = provider.request_in_order(&session, method, params);
            tokio::pin!(request);
            let mut queued = Some(queued);
            // The first poll writes the frame; the rest only waits for the answer.
            let mut answered = std::future::poll_fn(|cx| {
                let poll = request.as_mut().poll(cx);
                if let Some(queued) = queued.take() {
                    queued.send(()).ok();
                }
                poll
            });
            let in_time = match limit {
                Some(limit) => tokio::time::timeout(limit, &mut answered).await.ok(),
                None => Some((&mut answered).await),
            };
            let outcome = match in_time {
                Some(outcome) => outcome,
                None => {
                    let mut overdue = tag.clone();
                    overdue["timedOut"] = json!(true);
                    overdue["error"] = json!(NO_ANSWER);
                    let answer = ProviderEvent::Notification {
                        session_id: session.clone(),
                        method: answer_method.to_owned(),
                        params: overdue,
                    };
                    if events.send(answer).await.is_err() {
                        return;
                    }
                    tag["late"] = json!(true);
                    answered.await
                }
            };
            // Until its event is in line, nothing the agent sent after it is.
            let (outcome, turnstile) = outcome;
            match outcome {
                Ok(result) => tag["result"] = result,
                Err(error) => {
                    // An exit is the host's to report, as a resumable error.
                    if matches!(error, crate::AgentHostError::ProviderExited(_)) {
                        tag["exited"] = json!(true);
                    }
                    // The agent itself said no.
                    if matches!(error, crate::AgentHostError::Provider(_)) {
                        tag["refused"] = json!(true);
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
            drop(turnstile);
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
                return Some((Vec::new(), true));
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
            Some((actions, false))
        });
        let Some((actions, settled)) = actions else {
            return;
        };
        self.publish(dispatcher, session, actions);
        if settled {
            // The cancelled prompt settled, so a turn waiting on it starts.
            self.start_deferred(provider, dispatcher, session).await;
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

    /// Send the turn that waited for a cancelled prompt or a settings change,
    /// once neither is left.
    async fn start_deferred<P>(&self, provider: &P, dispatcher: &Dispatcher, session: &SessionId)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let started = self.with(session, |live| {
            if live.cancelled.is_some() || live.is_changing() {
                return None;
            }
            let refused = std::mem::take(&mut live.refused);
            let deferred = live.deferred.take()?;
            let mut actions = live.mapper().begin_local(
                &deferred.turn_id,
                deferred.started_ms,
                deferred.existing_parts,
            );
            if refused.is_empty() {
                return Some((actions, Some(deferred), refused));
            }
            // It would run under settings the person had just changed.
            let why: Vec<String> = refused
                .iter()
                .map(|(key, why)| format!("{key} ({why})"))
                .collect();
            let error = format!(
                "Your message was not sent, because a settings change before it failed: {}. Check the settings, then send it again.",
                why.join(", ")
            );
            actions.extend(live.mapper().close_active("error", now_ms(), Some(&error)));
            Some((actions, None, refused))
        });
        let Some((actions, deferred, refused)) = started else {
            return;
        };
        // The turn says so, so the next message need not.
        for key in refused.keys() {
            dispatcher.change_answered(&dispatcher.session_uri(session), key, true);
        }
        self.publish(dispatcher, session, actions);
        let Some(deferred) = deferred else {
            return;
        };
        self.send_prompt(provider, session, &deferred.turn_id, deferred.blocks)
            .await;
        // A steer sent while the turn waited goes out behind its prompt.
        if let Some(chat) = self.chat_of(dispatcher, session) {
            let context = MapContext {
                provider,
                dispatcher,
                session,
            };
            self.send_waiting_steer(&context, &chat).await;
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
            // A turn waits for a cancel or a settings change to settle; the
            // steer stays pending and is sent once that turn's prompt goes out.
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
                    None,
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
        if let Some(values) = config::update_values(update, || agent_result(dispatcher, session)) {
            let pending = self.with(session, |live| {
                if live.history.is_some() {
                    // A replay tells what a setting once was; the session's
                    // result tells what it is.
                    return None;
                }
                if !live.attached {
                    match update.get("configOptions") {
                        Some(options) => {
                            live.early_options = Some(options.clone());
                            // The list says the mode too, and is newer.
                            if config::mode_option(update).is_some() {
                                live.early_mode = None;
                            }
                        }
                        None => live.early_mode = update.get("currentModeId").cloned(),
                    }
                }
                Some(live.pending_keys())
            });
            if let Some(pending) = pending {
                if text(update, "sessionUpdate") == Some("config_option_update") {
                    self.options_listed(dispatcher, session, update, &pending);
                }
                self.config_confirmed(dispatcher, session, values, None);
            }
            // The update's other fields (new choices, names) still reach clients.
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/update", "params": params}),
            );
            return;
        }
        if text(update, "sessionUpdate") == Some("notice") {
            self.idle_notice(dispatcher, session, update);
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

    /// A notice with no turn running shows as a short turn of its own, which
    /// ends at once. One that arrives while a turn waits to start shows in
    /// that turn.
    fn idle_notice(&self, dispatcher: &Dispatcher, session: &SessionId, update: &Value) {
        let quiet = self.with(session, |live| {
            live.history.is_none() && live.mapper().active_turn_id().is_none()
        });
        let Some(part) = turns::notice_part(update).filter(|_| quiet) else {
            return;
        };
        let Some(chat) = self.chat_of(dispatcher, session) else {
            return;
        };
        let turn_id = format!("notice-{}", uuid::Uuid::new_v4());
        let actions = [
            json!({
                "type": "chat/turnStarted",
                "turnId": turn_id,
                "startedAt": turns::iso(now_ms()),
                "message": turns::message_of("", "agent"),
            }),
            json!({"type": "chat/responsePart", "turnId": turn_id, "part": part}),
            json!({"type": "chat/turnComplete", "turnId": turn_id, "duration": 0}),
        ];
        let actions: Result<Vec<StateAction>, _> =
            actions.into_iter().map(serde_json::from_value).collect();
        let Ok(actions) = actions else {
            return;
        };
        if !dispatcher.dispatch_if_idle(&chat, actions) {
            self.with(session, |live| live.mapper().hold_notice(part));
        }
    }

    /// The agent reported config values: they become the session's, except
    /// where a client's newer change is still on its way to the agent. The ones
    /// that changed are what a restarted agent goes back to. A value for a
    /// setting the session does not have, or of the wrong type, is not one.
    /// `chosen` is the setting a client set, kept also when the agent already
    /// had that value.
    fn config_confirmed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        mut values: Map<String, Value>,
        chosen: Option<&str>,
    ) {
        let config = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.config);
        values.retain(|key, value| {
            config
                .as_ref()
                .is_some_and(|config| config::fits(config, key, value))
        });
        let changed = self.with(session, |live| {
            let changed: Map<String, Value> = values
                .iter()
                .filter(|(key, value)| {
                    let new = live.config.get(*key) != Some(*value);
                    live.attached && (new || chosen == Some(key.as_str()))
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            live.config.extend(values.clone());
            for key in live.pending_keys() {
                values.remove(&key);
            }
            changed
        });
        if !changed.is_empty() {
            dispatcher.keep_settings(&dispatcher.session_uri(session), &changed);
        }
        if values.is_empty() {
            return;
        }
        self.publish(
            dispatcher,
            session,
            vec![json!({"type": "session/configChanged", "config": values})],
        );
    }

    /// Send a client's config change to the agent, off the session's queue so
    /// a slow agent never holds up a cancel or an approval.
    async fn change_config<P>(&self, context: &MapContext<'_, P>, change: &Map<String, Value>)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        self.with(context.session, |live| {
            for (key, value) in in_order(change) {
                live.changes.retain(|(waiting, _)| *waiting != key);
                live.lost.remove(&key);
                live.changes.push_back((key, value));
            }
            if change.len() > 1 {
                live.together.extend(change.clone());
                live.again = false;
            } else {
                live.together.retain(|key, _| !change.contains_key(key));
            }
        });
        self.next_change(context.provider, context.dispatcher, context.session)
            .await;
    }

    /// Send the next waiting settings change unless one is with the agent.
    async fn next_change<P>(&self, provider: &P, dispatcher: &Dispatcher, session: &SessionId)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let result = agent_result(dispatcher, session);
        let next = self.with(session, |live| {
            if live.changing.is_some() {
                return None;
            }
            let (key, value) = live.changes.pop_front()?;
            let id = uuid::Uuid::new_v4().to_string();
            let (method, params) = config::set_request(&result, &key, &value);
            let tag = json!({"id": id, "method": method});
            live.changing = Some(Change {
                id,
                key,
                value,
                done: None,
            });
            Some((method, params, tag))
        });
        if let Some((method, params, tag)) = next {
            self.spawn_request(
                provider,
                session,
                method,
                params,
                CONFIG_RESULT_METHOD,
                tag,
                Some(self.config_timeout),
            )
            .await;
        }
    }

    /// The agent answered a settings change, or took too long.
    async fn config_result<P>(
        &self,
        provider: &P,
        dispatcher: &Dispatcher,
        session: &SessionId,
        params: &Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let Some(id) = text(params, "id") else {
            return;
        };
        let error = text(params, "error");
        let result = field(params, "result");
        if params.get("late").is_some() {
            // It was shown as refused, but the agent has taken it, also after
            // a newer change it answered first. One still on its way shows,
            // and goes back to this value if the agent refuses it.
            let late = self.with(session, |live| {
                let (key, value) = live.overdue.remove(id).filter(|_| error.is_none())?;
                // The waiting message need not fail, unless a newer change of
                // the setting did.
                if !live.overdue.values().any(|(newer, _)| *newer == key)
                    && live.refused.get(&key).is_some_and(|why| why == NO_ANSWER)
                {
                    live.refused.remove(&key);
                }
                Some((key, value))
            });
            if let Some((key, value)) = late {
                self.change_taken(dispatcher, session, &key, &value, result);
            }
            return;
        }
        // The setting goes back, and a loss this change was to mend shows again,
        // before the change is gone, so no message slips out in between.
        if let Some(error) = error {
            let failed = self.with(session, |live| {
                let change = live.changing.as_ref().filter(|change| change.id == id)?;
                let newer = live.changes.iter().any(|(next, _)| *next == change.key);
                Some((change.key.clone(), change.done.is_none(), newer))
            });
            if let Some((key, clients, newer)) = failed {
                let method = text(params, "method").unwrap_or_default();
                self.change_refused(dispatcher, session, &key, method, error, newer);
                if clients && !newer {
                    dispatcher.change_answered(&dispatcher.session_uri(session), &key, false);
                }
            }
        }
        let change = self.with(session, |live| {
            let change = live.changing.take_if(|change| change.id == id)?;
            let mut taken = Map::new();
            if params.get("timedOut").is_some() {
                live.overdue
                    .insert(id.to_owned(), (change.key.clone(), change.value.clone()));
            }
            match error {
                Some(error) => {
                    let part = live.together.remove(&change.key).is_some();
                    let ahead = match &live.deferred {
                        Some(deferred) => deferred.after.contains(&change.key),
                        // A message can still come before the rest is done.
                        None => part && live.is_changing(),
                    };
                    if ahead {
                        live.refused.insert(change.key.clone(), error.to_owned());
                    }
                }
                None => {
                    // A newer change to the same setting took after all.
                    live.refused.remove(&change.key);
                    if !live.together.contains_key(&change.key)
                        && let Some(deferred) = &mut live.deferred
                    {
                        deferred.after.remove(&change.key);
                    }
                    // A setting the agent does not list now has no value, also
                    // when it is the one it says it took.
                    let has = |key: &str| {
                        key == config::MODE_KEY
                            || !field(result, "configOptions").is_array()
                            || config::lists(result, key)
                    };
                    live.config.retain(|key, _| has(key));
                    taken = config::values(result);
                    if has(&change.key) {
                        taken
                            .entry(change.key.clone())
                            .or_insert_with(|| change.value.clone());
                    }
                }
            }
            let lost = live.recheck(&taken);
            if !live.is_changing() {
                match &mut live.deferred {
                    Some(deferred) => deferred.after.clear(),
                    None => live.refused.clear(),
                }
            }
            Some((change, lost))
        });
        // An adapter that stopped meanwhile was settled then.
        let Some((
            Change {
                key, value, done, ..
            },
            lost,
        )) = change
        else {
            return;
        };
        if error.is_none() {
            self.change_taken(dispatcher, session, &key, &value, result);
        }
        for (key, why) in lost {
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/configChanged", "configId": key, "error": why}),
            );
        }
        if let Some(done) = done {
            // A start that was given up on no longer waits.
            let how = if params.get("refused").is_some() {
                How::Refused
            } else {
                How::NoAnswer
            };
            done.send(error.map_or(Ok(()), |why| Err(Unsettled::new(how, why))))
                .ok();
        }
        self.next_change(provider, dispatcher, session).await;
        self.start_deferred(provider, dispatcher, session).await;
    }

    /// The agent listed its options: they become the session's, and a setting
    /// it no longer has is not one a restarted agent goes back to.
    fn options_listed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        update: &Value,
        pending: &HashSet<String>,
    ) {
        if !field(update, "configOptions").is_array() {
            return;
        }
        refresh_config_options(dispatcher, session, update, pending);
        let uri = dispatcher.session_uri(session);
        let offered = dispatcher
            .session_state(&uri)
            .and_then(|state| state.config)
            .map(|config| config.schema.properties)
            .unwrap_or_default();
        let running = self.with(session, |live| {
            if live.attached {
                live.config.retain(|key, _| offered.contains_key(key));
            }
            live.attached
        });
        // What an agent lists while it starts can still grow.
        if running {
            dispatcher.forget_settings(&uri, |key| !offered.contains_key(key));
        }
    }

    /// The agent took a settings change: its answer lists every option it has
    /// now, which can include new ones.
    fn change_taken(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        key: &str,
        value: &Value,
        answer: &Value,
    ) {
        let pending = self.with(session, |live| live.pending_keys());
        self.options_listed(dispatcher, session, answer, &pending);
        let mut confirmed = config::values(answer);
        confirmed
            .entry(key.to_owned())
            .or_insert_with(|| value.clone());
        self.config_confirmed(dispatcher, session, confirmed, Some(key));
        dispatcher.change_answered(&dispatcher.session_uri(session), key, true);
    }

    /// The agent refused a settings change: the setting goes back to the value
    /// it last confirmed, unless a `newer` change of it waits, and the refusal
    /// reaches clients.
    fn change_refused(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        key: &str,
        method: &str,
        error: &str,
        newer: bool,
    ) {
        let previous = self
            .with(session, |live| live.config.get(key).cloned())
            .or_else(|| config::values(&agent_result(dispatcher, session)).remove(key));
        if !newer {
            self.put_back(dispatcher, session, vec![(key.to_owned(), previous)]);
        }
        pass_through(
            dispatcher,
            session,
            json!({"method": method, "configId": key, "error": error}),
        );
    }

    /// Forget what the stopped adapter was asked and show the settings it had.
    fn stop(&self, dispatcher: &Dispatcher, session: &SessionId) {
        let confirmed = self
            .lock()
            .get_mut(session)
            .map(Live::stop)
            .unwrap_or_default();
        if !confirmed.is_empty() {
            self.put_back(dispatcher, session, confirmed);
        }
    }

    /// Show settings with the values the agent has. For one without a value the
    /// agent never said what it has, so neither does the session.
    fn put_back(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        settings: Vec<(String, Option<Value>)>,
    ) {
        if settings.iter().all(|(_, value)| value.is_some()) {
            let config: Map<String, Value> = settings
                .into_iter()
                .filter_map(|(key, value)| Some((key, value?)))
                .collect();
            self.publish(
                dispatcher,
                session,
                vec![json!({"type": "session/configChanged", "config": config})],
            );
            return;
        }
        let mut values = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.config)
            .map(|config| config.values)
            .unwrap_or_default();
        for (key, value) in settings {
            match value {
                Some(value) => values.insert(key, value),
                None => values.remove(&key),
            };
        }
        self.publish(
            dispatcher,
            session,
            vec![json!({"type": "session/configChanged", "config": values, "replace": true})],
        );
    }

    /// Set one value on a just-started agent and wait for its answer, until
    /// `deadline`. The answer comes in line with what the agent sends, so an
    /// update it sent before the change cannot undo it.
    async fn set_now<P>(
        &self,
        context: &MapContext<'_, P>,
        key: &str,
        value: &Value,
        deadline: Instant,
    ) -> Result<(), Unsettled>
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let (dispatcher, session) = (context.dispatcher, context.session);
        let config = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.config)
            .unwrap_or_else(config::empty);
        if !config.schema.properties.contains_key(key) {
            return Err(Unsettled::new(How::NotListed, NOT_OFFERED));
        }
        // Before the check of its choices: an agent can run with a value it
        // does not list.
        if self.with(session, |live| live.config.get(key) == Some(value)) {
            // Chosen all the same: the next start goes back to it.
            let chosen = Map::from_iter([(key.to_owned(), value.clone())]);
            dispatcher.keep_settings(&dispatcher.session_uri(session), &chosen);
            return Ok(());
        }
        if let Some(why) = config::refusal(&config, key, value) {
            return Err(Unsettled::new(How::NotListed, why));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Unsettled::new(How::NoAnswer, NO_ANSWER));
        }
        let (method, params) = config::set_request(&agent_result(dispatcher, session), key, value);
        let id = uuid::Uuid::new_v4().to_string();
        let (done, answered) = oneshot::channel();
        self.with(session, |live| {
            live.changing = Some(Change {
                id: id.clone(),
                key: key.to_owned(),
                value: value.clone(),
                done: Some(done),
            });
        });
        self.spawn_request(
            context.provider,
            session,
            method,
            params,
            CONFIG_RESULT_METHOD,
            json!({"id": id, "method": method}),
            Some(left),
        )
        .await;
        // The sender goes when the agent stops.
        answered
            .await
            .unwrap_or_else(|_| Err(Unsettled::new(How::NoAnswer, "the agent stopped")))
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

/// Why one setting of a just-started agent did not take.
#[derive(Debug)]
struct Unsettled {
    how: How,
    why: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// The agent does not list the setting or the value now. Another setting
    /// can bring it, as a model does with its effort levels.
    NotListed,
    /// The agent will not take it.
    Refused,
    /// The agent stopped or was too slow to say.
    NoAnswer,
}

impl Unsettled {
    fn new(how: How, why: impl Into<String>) -> Self {
        Self {
            how,
            why: why.into(),
        }
    }
}

/// Why a setting the agent does not list is refused.
const NOT_OFFERED: &str = "the agent has no such setting";
/// Why a setting the agent was too slow to take is refused.
const NO_ANSWER: &str = "the agent did not answer in time";

/// Why a setting that has the value `now`, not the one asked for, is refused.
fn set_instead(now: Option<&Value>) -> String {
    now.map_or_else(
        || NOT_OFFERED.to_owned(),
        |now| format!("the agent set it to {now} instead"),
    )
}

/// A change's settings in the order they go to the agent: `mode` last, since
/// changing another setting, such as the model, can reset it. A mode option
/// under another id is not moved; one that is reset is set once more.
fn in_order(change: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut ordered: Vec<(String, Value)> = change
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    ordered.sort_by_key(|(key, _)| key == config::MODE_KEY);
    ordered
}

/// The agent's session result as clients have it, with its current options.
fn agent_result(dispatcher: &Dispatcher, session: &SessionId) -> Value {
    dispatcher
        .session_state(&dispatcher.session_uri(session))
        .and_then(|state| state.meta)
        .and_then(|mut meta| meta.remove("acpSession"))
        .unwrap_or(Value::Null)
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
    pending: &HashSet<String>,
) {
    let Some(options) = update
        .get("configOptions")
        .filter(|options| options.is_array())
    else {
        return;
    };
    let uri = dispatcher.session_uri(session);
    let current = dispatcher
        .session_state(&uri)
        .and_then(|state| state.config)
        .map(|config| config.values)
        .unwrap_or_default();
    let mut result = agent_result(dispatcher, session);
    if !result.is_object() {
        result = json!({});
    }
    result["configOptions"] = options.clone();
    // With no options and no modes left, the session has no settings. The
    // stored result holds the starting mode; a value the update does not list
    // (the mode, once changed) stays as last confirmed, and so does one still
    // waiting on the agent.
    let mut config = config::session_config(&result).unwrap_or_else(config::empty);
    let listed = config::values(update);
    for (key, value) in current {
        let keep = !listed.contains_key(&key) || pending.contains(&key);
        if keep && config.schema.properties.contains_key(&key) {
            config.values.insert(key, value);
        }
    }
    dispatcher.set_session_config(&uri, config);
    let changed = dispatcher.update_meta(&uri, |meta| {
        meta.insert("acpSession".to_owned(), result);
    });
    if let Err(error) = changed {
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
    let changed = dispatcher.update_meta(&dispatcher.session_uri(session), |meta| {
        meta.insert("acp".to_owned(), acp);
    });
    if let Err(error) = changed {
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
                        // The next message can still come behind the rest.
                        if !live.is_changing() {
                            live.refused.clear();
                        }
                        return Vec::new();
                    }
                    if live.mapper().active_turn_id() != Some(cancelled.turn_id.as_str()) {
                        return Vec::new();
                    }
                    // A steer split leaves the agent on the prompt it started
                    // first, whose answer carries that turn's id.
                    // A turn the agent started by itself has no prompt to settle.
                    live.cancelled = live.mapper().active_prompt_id().map(str::to_owned);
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

    fn session_detached(&self, dispatcher: &Dispatcher, session: &SessionId) -> Map<String, Value> {
        // The closed adapter answers nothing it was asked, so no cancel,
        // deferred turn or question waits on it.
        self.stop(dispatcher, session);
        self.lock()
            .get(session)
            .map(|live| live.lost.clone())
            .unwrap_or_default()
    }

    fn session_attached(&self, session: &SessionId, mut result: Value) -> Value {
        self.with(session, |live| {
            live.attached = true;
            // The host has them from `session_detached` and sets them now.
            live.lost.clear();
            if let Some(options) = live.early_options.take() {
                if !result.is_object() {
                    result = json!({});
                }
                result["configOptions"] = options;
            }
            if let Some(mode) = live.early_mode.take() {
                config::set_mode(&mut result, mode);
            }
            live.config = config::values(&result);
        });
        result
    }

    fn confirmed(&self, session: &SessionId) -> Map<String, Value> {
        self.with(session, |live| live.config.clone())
    }

    async fn apply_config(
        &self,
        context: MapContext<'_, P>,
        config: &Map<String, Value>,
    ) -> Vec<Unset> {
        // One limit for them all: Stop and every other action wait behind this.
        let deadline = Instant::now() + self.config_timeout;
        let mut lost: Vec<(String, Unsettled)> = Vec::new();
        let mut set = Vec::new();
        let mut waiting = in_order(config);
        // Twice, since one setting can bring another or reset it, as a model
        // does with its effort levels.
        for last in [false, true] {
            for (key, value) in std::mem::take(&mut waiting) {
                match self.set_now(&context, &key, &value, deadline).await {
                    Ok(()) => set.push((key, value)),
                    Err(why) if why.how == How::NotListed && !last => waiting.push((key, value)),
                    Err(why) => lost.push((key, why)),
                }
            }
            let kept = self.with(context.session, |live| live.config.clone());
            let (stayed, moved): (Vec<_>, Vec<_>) = std::mem::take(&mut set)
                .into_iter()
                .partition(|(key, value)| kept.get(key) == Some(value));
            set = stayed;
            if last {
                lost.extend(moved.into_iter().map(|(key, _)| {
                    let now = kept.get(&key);
                    let how = if now.is_some() {
                        How::Refused
                    } else {
                        How::NotListed
                    };
                    let why = Unsettled::new(how, set_instead(now));
                    (key, why)
                }));
            } else {
                waiting.extend(moved);
                waiting.sort_by_key(|(key, _)| key == config::MODE_KEY);
            }
        }
        // First the ones it was asked and did not answer. One it does not list
        // may only be missing because of those, so that is no refusal then.
        lost.sort_by_key(|(_, why)| why.how != How::NoAnswer);
        let answered = lost.iter().all(|(_, why)| why.how != How::NoAnswer);
        lost.into_iter()
            .map(|(key, Unsettled { how, why })| Unset {
                key,
                why,
                refused: match how {
                    How::NotListed => answered,
                    How::Refused => true,
                    How::NoAnswer => false,
                },
            })
            .collect()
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
                CONFIG_RESULT_METHOD => {
                    self.config_result(context.provider, dispatcher, session, &params)
                        .await;
                }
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
                self.stop(dispatcher, session);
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
