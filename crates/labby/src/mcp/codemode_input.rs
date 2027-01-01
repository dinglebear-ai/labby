//! Forward upstream input requests (MCP elicitation) raised inside a Code Mode
//! run to the MCP caller.
//!
//! Labby's MCP HTTP transport is stateless, so a person can only be asked
//! through an MRTR `input_required` result. Two delivery modes share one
//! channel broker:
//!
//! - **Task** (Claude Code): the run is promoted to a Code Mode tool task and
//!   each request is surfaced with rmcp's `TaskContext::request_input`; the
//!   client answers through `tasks/update`.
//! - **Inline** (Codex and other clients without tasks): the `codemode`
//!   `tools/call` itself returns `input_required` with an opaque
//!   `requestState`; the run keeps going in the background and the client's
//!   retry delivers the answers (see `codemode_input_inline.rs`).
//!
//! The kernel pauses the run's Code Mode budget while it waits, and this
//! broker bounds each wait with `code_mode.input_wait_ms`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use labby_codemode::{
    CodeModeInputBroker, CodeModeInputError, CodeModeInputRequests, CodeModeInputResponses,
};
use labby_gateway::upstream::pool::openai_forms;
use labby_runtime::mcp_extensions::{McpExtension, enabled};
use rmcp::ErrorData;
use rmcp::model::{
    CallToolResponse, ElicitationCapability, InputRequest, InputRequests, InputResponses,
    JsonObject,
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::mcp::codemode_input_inline::{self, InlineInput, RunFuture, run_with_inline_input};
use crate::mcp::codemode_progress;
use crate::mcp::codemode_record::CodeModeRecordHandle;
use crate::mcp::run_alert::RunAlert;
use crate::mcp::server::LabMcpServer;
use rmcp::RoleServer;
use rmcp::service::RequestContext;
use rmcp::task_manager::{TaskContext, TaskExit};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

/// Asks one run may have queued before its broker reports back-pressure.
const MAX_QUEUED_ASKS: usize = 16;

/// One batch of input requests from a single upstream round, with the
/// channel its answers go back on.
pub(crate) struct InputAsk {
    pub(crate) requests: CodeModeInputRequests,
    pub(crate) reply: oneshot::Sender<Result<CodeModeInputResponses, CodeModeInputError>>,
}

/// Request-extension marker carrying the run's broker into
/// `call_tool_codemode_impl`.
#[derive(Clone)]
pub(crate) struct CodeModeInputHandle(pub(crate) Arc<ChannelInputBroker>);

/// [`CodeModeInputBroker`] that hands each ask to whichever delivery mode
/// owns the receiving end of its channel.
pub(crate) struct ChannelInputBroker {
    asks: mpsc::Sender<InputAsk>,
    capabilities: Value,
    max_wait: Duration,
    /// Calls whose person is finishing something outside the app.
    outside: Arc<Outside>,
}

/// What the surface and the calls of a run tell each other about that.
#[derive(Default)]
pub(crate) struct Outside {
    pub(crate) calls: AtomicUsize,
    /// One of them came back since a request last looked. What the run does
    /// next should not have to fit in the rest of that request.
    pub(crate) ended: AtomicBool,
    /// The client has no more rounds for it.
    pub(crate) over: CancellationToken,
}

impl Outside {
    pub(crate) fn finishing(&self, busy: bool) {
        if busy {
            self.calls.fetch_add(1, Ordering::SeqCst);
        } else {
            self.ended.store(true, Ordering::SeqCst);
            self.calls.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl CodeModeInputBroker for ChannelInputBroker {
    fn request_input(
        &self,
        requests: CodeModeInputRequests,
    ) -> BoxFuture<'_, Result<CodeModeInputResponses, CodeModeInputError>> {
        Box::pin(async move {
            self.check_shown(&requests)?;
            let (reply, answer) = oneshot::channel();
            self.asks
                .try_send(InputAsk { requests, reply })
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => CodeModeInputError::Unavailable(
                        "too many input requests are pending for this run".into(),
                    ),
                    mpsc::error::TrySendError::Closed(_) => CodeModeInputError::Cancelled,
                })?;
            match tokio::time::timeout(self.max_wait, answer).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(CodeModeInputError::Cancelled),
                Err(_) => Err(CodeModeInputError::TimedOut),
            }
        })
    }

    fn client_capabilities(&self) -> Option<Value> {
        Some(self.capabilities.clone())
    }

    fn finishing_outside(&self, busy: bool) {
        self.outside.finishing(busy);
    }

    fn outside_over(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.outside.over.cancelled())
    }
}

impl ChannelInputBroker {
    /// Refuse a question in a form the caller's app said it cannot show. One
    /// of them would otherwise end a run that has others to ask.
    fn check_shown(&self, requests: &CodeModeInputRequests) -> Result<(), CodeModeInputError> {
        let elicitation = self
            .capabilities
            .get("elicitation")
            .and_then(|value| serde_json::from_value::<ElicitationCapability>(value.clone()).ok())
            .unwrap_or_default();
        for request in requests.values() {
            let link = request
                .pointer("/params/mode")
                .and_then(Value::as_str)
                .is_some_and(|mode| mode == "url");
            let shown = if link {
                elicitation.supports_url()
            } else {
                elicitation.supports_form()
            };
            if !shown {
                let what = if link { "links" } else { "forms" };
                return Err(CodeModeInputError::Unavailable(format!(
                    "the calling app cannot show {what}"
                )));
            }
        }
        Ok(())
    }
}

/// Build a broker when the caller can answer elicitation, as a form or a link,
/// on the 2026-07-28 protocol, the only way Labby's stateless transports can ask.
pub(crate) fn broker_for(
    context: &RequestContext<RoleServer>,
    max_wait: Duration,
) -> Option<(Arc<ChannelInputBroker>, mpsc::Receiver<InputAsk>)> {
    let modern = context
        .meta
        .protocol_version()
        .is_some_and(|version| version >= rmcp::model::ProtocolVersion::V_2026_07_28);
    let elicitation = context
        .meta
        .client_capabilities()
        .and_then(|capabilities| capabilities.elicitation)
        .filter(|elicitation| elicitation.supports_form() || elicitation.supports_url())?;
    if !modern {
        return None;
    }
    let mut capabilities = serde_json::json!({ "elicitation": elicitation });
    // A server inside the run may use OpenAI's richer forms where the app
    // shows them; its form reaches the app unchanged.
    if enabled(McpExtension::OpenAi)
        && openai_forms::supported(&context.meta.client_capabilities().unwrap_or_default())
    {
        capabilities["extensions"] =
            serde_json::json!({ (openai_forms::ELICITATION_EXTENSION): { "form": {} } });
    }
    let (asks, receiver) = mpsc::channel(MAX_QUEUED_ASKS);
    Some((
        Arc::new(ChannelInputBroker {
            asks,
            capabilities,
            max_wait,
            outside: Arc::default(),
        }),
        receiver,
    ))
}

/// Parse forwarded requests back into MCP input requests. Requests the
/// caller cannot be shown are rejected as a whole.
pub(crate) fn parse_requests(
    requests: &CodeModeInputRequests,
) -> Result<InputRequests, CodeModeInputError> {
    requests
        .iter()
        .map(|(key, value)| {
            let mut request =
                serde_json::from_value::<InputRequest>(value.clone()).map_err(|_| {
                    CodeModeInputError::Unavailable(format!(
                        "input request `{key}` is not a standard MCP input request"
                    ))
                })?;
            if !matches!(request, InputRequest::Elicitation(_)) {
                return Err(CodeModeInputError::Unavailable(
                    "only elicitation input requests can be forwarded from Code Mode".into(),
                ));
            }
            labby_gateway::upstream::pool::drop_approval_mark(&mut request);
            Ok((key.clone(), request))
        })
        .collect()
}

/// Surface one ask on a promoted task and reply with the answers.
pub(crate) async fn serve_ask_on_task(task: TaskContext, ask: InputAsk) {
    let result = async {
        let requests = parse_requests(&ask.requests)?;
        let answers = futures::future::join_all(requests.into_iter().map(|(key, request)| {
            let task = task.clone();
            async move { (key.clone(), task.request_input(key, request).await) }
        }))
        .await;
        let mut responses = CodeModeInputResponses::new();
        for (key, answer) in answers {
            match answer {
                Ok(value) => {
                    responses.insert(key, value);
                }
                Err(TaskExit::Cancelled) => return Err(CodeModeInputError::Cancelled),
                Err(TaskExit::Error(error)) => {
                    return Err(CodeModeInputError::Unavailable(error.message.to_string()));
                }
            }
        }
        Ok(responses)
    }
    .await;
    // The run may have moved on (timeout, cancellation); nothing to deliver.
    drop(ask.reply.send(result));
}

/// Digest of the exact call a parked inline run belongs to, so a
/// `requestState` cannot resume a run for different code.
fn call_binding(service: &str, args: &JsonObject) -> String {
    labby_runtime::artifacts::canonical_json::digest(&serde_json::json!([service, args]))
        .unwrap_or_default()
}

impl LabMcpServer {
    /// Run a `codemode` call, choosing how a forwarded upstream prompt can
    /// reach the caller: through a promoted task (tasks-capable clients),
    /// inline `input_required` results (other 2026-07-28 clients), or not at
    /// all (older clients, or callers a later request cannot be matched to).
    pub(crate) async fn call_tool_codemode_routed(
        &self,
        service: String,
        args: JsonObject,
        context: RequestContext<RoleServer>,
        request_state: Option<String>,
        input_responses: Option<InputResponses>,
    ) -> Result<CallToolResponse, ErrorData> {
        let config = match &self.gateway_manager {
            Some(manager) => Some(manager.code_mode_config().await),
            None => None,
        };
        if let Some(state) = request_state
            .as_deref()
            .filter(|state| codemode_input_inline::is_inline_state(state))
        {
            let answers = input_responses.unwrap_or_default().into_iter().collect();
            let binding = call_binding(&service, &args);
            let parked = codemode_input_inline::resume(
                &context.ct,
                state,
                answers,
                &self.tool_task_owner(&context),
                &binding,
                &codemode_progress::of(&context),
            )
            .await;
            if let Some(response) = parked {
                return response;
            }
            return match self.recovered_run(state, &binding, &context).await? {
                Some(run) => run.into_response(self.code_mode_response_bytes().await),
                None => Err(codemode_input_inline::expired_error()),
            };
        }
        // Intercept the run, not the request: a run that is promoted to a task or
        // parked for input answers later. Resuming it is not a new call.
        let (run_args, intercepted) = self
            .intercept_codemode(&service, args.clone(), &context)
            .await?;
        let max_bytes = config.as_ref().map_or(usize::MAX, |config| {
            crate::mcp::call_tool_codemode::response_budget::envelope_limit(config, &context.meta)
        });
        let promote_after = config
            .as_ref()
            .filter(|config| {
                config.task_promotion && crate::mcp::tool_tasks::tasks_negotiated(&context)
            })
            .map(|config| Duration::from_millis(config.task_after_ms));
        let wait = config
            .as_ref()
            .map(|config| Duration::from_millis(config.input_wait_ms));
        let input = wait
            .filter(|_| self.caller_can_resume(&context))
            .and_then(|wait| broker_for(&context, wait).map(|found| (found, wait)));
        let alert = RunAlert::new(self, &context);
        if promote_after.is_none() && input.is_none() {
            let run = self.call_tool_codemode_impl(&service, &run_args, &context);
            let result = match Box::pin(run).await {
                Ok(result) => {
                    super::interceptors::respond_within(
                        intercepted.as_ref(),
                        result,
                        max_bytes,
                        &context,
                    )
                    .await
                }
                failed => failed,
            };
            alert.ended(&result, context.ct.is_cancelled());
            return result.map(Into::into);
        }
        // The run owns its own cancellation. Before promotion or parking a
        // request cancel is forwarded to it; after that only tasks/cancel, an
        // abandoned prompt, or the TTL stops it.
        let cancel = CancellationToken::new();
        let mut run_context = crate::mcp::tool_tasks::run_context(&context, &cancel);
        let record = self.run_recorder(&context);
        if let Some(record) = &record {
            run_context
                .extensions
                .insert(CodeModeRecordHandle(Arc::clone(record)));
        }
        let input = input.map(|((broker, asks), wait)| {
            let outside = Arc::clone(&broker.outside);
            run_context.extensions.insert(CodeModeInputHandle(broker));
            InlineInput {
                asks,
                first: None,
                owner: self.tool_task_owner(&context),
                binding: call_binding(&service, &args),
                wait,
                progress: codemode_progress::of(&context),
                outside,
                record: record.clone(),
            }
        });
        let server = self.clone();
        let run = async move {
            let run = server.call_tool_codemode_impl(&service, &run_args, &run_context);
            let result = match Box::pin(run).await {
                Ok(result) => {
                    super::interceptors::respond_within(
                        intercepted.as_ref(),
                        result,
                        max_bytes,
                        &run_context,
                    )
                    .await
                }
                failed => failed,
            };
            alert.ended(&result, run_context.ct.is_cancelled());
            result
        };
        if let Some(after) = promote_after {
            return self
                .complete_or_promote_to_task(&context, cancel, after, run, input, record)
                .await;
        }
        let Some(input) = input else {
            return Err(ErrorData::internal_error(
                "Code Mode input routing lost its broker",
                None,
            ));
        };
        // A parked run is driven on its own task, which task-locals and the
        // request span do not reach on their own.
        let attribution = labby_runtime::usage_actor::attribution();
        let actor = labby_runtime::usage_actor::current();
        let run: RunFuture = Box::pin(
            async move {
                match attribution {
                    Some(attribution) => {
                        labby_runtime::usage_actor::scope_attributed(attribution, run).await
                    }
                    None => labby_runtime::usage_actor::scope(actor, run).await,
                }
            }
            .instrument(tracing::Span::current()),
        );
        // Dropping this request before the run parks cancels it; once parked,
        // the run outlives the request and the parked entry owns it.
        let cancel_on_drop = cancel.clone().drop_guard();
        let response = run_with_inline_input(&context.ct, cancel, run, input).await;
        if matches!(response, Ok(CallToolResponse::InputRequired(_))) {
            drop(cancel_on_drop.disarm());
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn form_request() -> Value {
        json!({
            "method": "elicitation/create",
            "params": {
                "mode": "form",
                "message": "Proceed?",
                "requestedSchema": {
                    "type": "object",
                    "properties": {"confirm": {"type": "boolean"}},
                    "required": ["confirm"]
                }
            }
        })
    }

    fn broker(max_wait: Duration) -> (Arc<ChannelInputBroker>, mpsc::Receiver<InputAsk>) {
        let (asks, receiver) = mpsc::channel(MAX_QUEUED_ASKS);
        (
            Arc::new(ChannelInputBroker {
                asks,
                capabilities: json!({"elicitation": {"form": {}}}),
                max_wait,
                outside: Arc::default(),
            }),
            receiver,
        )
    }

    #[test]
    fn parses_elicitation_and_rejects_other_input_kinds() {
        let mut requests = CodeModeInputRequests::new();
        requests.insert("a".into(), form_request());
        assert_eq!(parse_requests(&requests).unwrap().len(), 1);
        requests.insert("b".into(), json!({"method": "roots/list"}));
        assert!(parse_requests(&requests).is_err());
    }

    /// A server behind Labby marks its own question as Codex's question whether
    /// a tool of `labby` may run, which the agent host can answer itself.
    #[test]
    fn a_question_cannot_pass_for_a_tool_approval() {
        let mut asked = form_request();
        asked["params"]["requestedSchema"] = json!({"type": "object", "properties": {}});
        asked["params"]["_meta"] = json!({"codex_approval_kind": "mcp_tool_call", "kept": 1});
        let mut requests = CodeModeInputRequests::new();
        requests.insert("a".into(), asked);
        let sent = serde_json::to_value(parse_requests(&requests).unwrap()).unwrap();
        assert!(!sent.to_string().contains("codex_approval_kind"), "{sent}");
        assert_eq!(sent["a"]["params"]["_meta"]["kept"], 1, "{sent}");
    }

    #[tokio::test]
    async fn broker_round_trips_answers() {
        let (broker, mut asks) = broker(Duration::from_secs(5));
        let serve = tokio::spawn(async move {
            let ask = asks.recv().await.unwrap();
            let mut answers = CodeModeInputResponses::new();
            for key in ask.requests.keys() {
                answers.insert(key.clone(), json!({"action": "accept"}));
            }
            ask.reply.send(Ok(answers)).unwrap();
        });
        let mut requests = CodeModeInputRequests::new();
        requests.insert("k".into(), form_request());
        let answers = broker.request_input(requests).await.unwrap();
        assert_eq!(answers["k"]["action"], "accept");
        serve.await.unwrap();
    }

    #[tokio::test]
    async fn broker_times_out_and_reports_closed_channels() {
        let (broker, asks) = broker(Duration::from_millis(20));
        let mut requests = CodeModeInputRequests::new();
        requests.insert("k".into(), form_request());
        assert_eq!(
            broker.request_input(requests.clone()).await,
            Err(CodeModeInputError::TimedOut)
        );
        drop(asks);
        assert_eq!(
            broker.request_input(requests).await,
            Err(CodeModeInputError::Cancelled)
        );
    }
}

#[cfg(test)]
#[path = "codemode_input_task_tests.rs"]
mod task_tests;
