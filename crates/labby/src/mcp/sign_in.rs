//! A direct upstream tool call that needs its person to sign in again.
//!
//! The call did not run, so nothing is lost by asking first. An app that can
//! open links gets `input_required` with the link, and its retry of the same
//! call waits here for the sign-in and then goes upstream. Every other app gets
//! an error with the link and what to do in words. Code Mode asks through its
//! own run instead (`labby_gateway::gateway::code_mode`).
//!
//! What waits lives in process memory, bound to the caller and the exact call.
//! After a restart the retry simply runs the call, which asks again if needed.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use labby_codemode::{CodeModeErrorOrigin, CodeModeSideEffectRisk};
use labby_gateway::gateway::sign_in::{SignInHelp, SignInLink, SignInState, link_request};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ElicitationCapability, InputRequests,
    InputRequiredResult, InputResponses, JsonObject,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};

use crate::mcp::call_tool_upstream::{PreResolvedUpstreamTool, request_cancellation_token};
use crate::mcp::context::{auth_context_from_extensions, forwardable_client_capabilities};
use crate::mcp::envelope::build_error_with_context;
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::result_format::error_result_from_envelope;
use crate::mcp::server::LabMcpServer;

const STATE_PREFIX: &str = "signin.";
/// The question's key. Labby's own keys start with `labby.`.
const INPUT_KEY: &str = "labby.signin";
/// How long one request waits before the client is asked to call again. Short
/// enough for the timeouts of clients and proxies.
const WAIT: Duration = Duration::from_secs(45);
/// Requests that wait for one sign-in. Clients stop after about ten rounds,
/// and the upstream may have questions of its own.
const MAX_WAITS: u8 = 6;
const MAX_HELD_PER_OWNER: usize = 16;
const MAX_HELD: usize = 256;

/// The server a call could not reach for want of a sign-in, and whose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SignInNeeded {
    pub(crate) upstream: String,
    pub(crate) subject: String,
}

/// A call that waits for its sign-in.
#[derive(Clone)]
struct Held {
    owner: String,
    binding: String,
    link: SignInLink,
    waits: u8,
    /// The call's own place in the upstream's questions, if it had one.
    request_state: Option<String>,
    input_responses: Option<InputResponses>,
}

fn held() -> MutexGuard<'static, HashMap<String, Held>> {
    static HELD: OnceLock<Mutex<HashMap<String, Held>>> = OnceLock::new();
    let mut held = HELD
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    held.retain(|_, call| !call.link.expires_in().is_zero());
    held
}

/// Keep CALL under a new state. `None` if it cannot wait.
fn hold(call: Held) -> Option<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    let state = format!("{STATE_PREFIX}{}", hex::encode(bytes));
    let mut held = held();
    let own = held.values().filter(|other| other.owner == call.owner);
    if held.len() >= MAX_HELD || own.count() >= MAX_HELD_PER_OWNER {
        return None;
    }
    held.insert(state.clone(), call);
    Some(state)
}

fn call_binding(service: &str, arguments: Option<&JsonObject>) -> Option<String> {
    labby_runtime::artifacts::canonical_json::digest(&json!([service, arguments])).ok()
}

/// One attempt at the call, with the sign-in it turned out to need.
pub(crate) type Attempt<'a> = Pin<
    Box<
        dyn Future<Output = (Result<CallToolResponse, ErrorData>, Option<SignInNeeded>)>
            + Send
            + 'a,
    >,
>;

impl LabMcpServer {
    /// Run ATTEMPT, and bring the person to sign in if that is what it needs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_with_sign_in<'a>(
        &'a self,
        service: &str,
        action: &str,
        mut request: CallToolRequestParams,
        resolved: Option<PreResolvedUpstreamTool>,
        start: Instant,
        context: &RequestContext<RoleServer>,
        attempt: impl FnOnce(CallToolRequestParams, Option<PreResolvedUpstreamTool>) -> Attempt<'a>,
    ) -> Result<CallToolResponse, ErrorData> {
        let mut signed_in = false;
        let owner = self.tool_task_owner(context);
        if let Some(state) = request
            .request_state
            .take_if(|state| state.starts_with(STATE_PREFIX))
        {
            let answers = request.input_responses.take();
            let binding = call_binding(service, request.arguments.as_ref());
            let call = held()
                .get(&state)
                .filter(|call| call.owner == owner && binding.as_ref() == Some(&call.binding))
                .cloned();
            if let Some(mut call) = call {
                let answer = answers
                    .as_ref()
                    .and_then(|answers| answers.get(INPUT_KEY))
                    .and_then(|answer| answer.get("action"))
                    .and_then(Value::as_str);
                let outcome = if answer.is_some_and(|answer| answer != "accept") {
                    SignInState::Declined
                } else {
                    let cancelled = request_cancellation_token(context);
                    tokio::select! {
                        biased;
                        () = cancelled.cancelled() => {
                            return Err(ErrorData::internal_error(
                                "the call was cancelled while it waited for a sign-in; it was not run",
                                None,
                            ));
                        }
                        outcome = call.link.wait(WAIT) => outcome,
                    }
                };
                call.waits += 1;
                match outcome {
                    SignInState::Waiting if call.waits < MAX_WAITS => {
                        held().insert(state.clone(), call);
                        return Ok(InputRequiredResult::from_request_state(state).into());
                    }
                    SignInState::Waiting | SignInState::Declined => {
                        held().remove(&state);
                        let needed = self.needed_by(&call.link);
                        return Ok(self
                            .sign_in_error(
                                service,
                                action,
                                &needed,
                                outcome == SignInState::Declined,
                                start,
                                context,
                            )
                            .await);
                    }
                    SignInState::Done => signed_in = true,
                    SignInState::Ended => {}
                }
                held().remove(&state);
                request.request_state = call.request_state;
                request.input_responses = call.input_responses;
            }
        }

        let can_ask = self.caller_can_resume(context)
            && forwardable_client_capabilities(request.meta.as_ref())
                .elicitation
                .as_ref()
                .is_some_and(ElicitationCapability::supports_url);
        let binding = call_binding(service, request.arguments.as_ref());
        let upstream_state = (
            request.request_state.clone(),
            request.input_responses.clone(),
        );
        let (response, needed) = attempt(request, resolved).await;
        let Some(needed) = needed else {
            return response;
        };
        // Once is enough: a server that refuses a fresh sign-in would send the
        // person round in circles.
        if can_ask
            && !signed_in
            && let Some(binding) = binding
            && let Some(link) = self
                .sign_in_help(&needed, context)
                .await
                .and_then(|help| help.link().cloned())
        {
            let question = link_request(&link);
            let (request_state, input_responses) = upstream_state;
            let call = Held {
                owner,
                binding,
                link,
                waits: 0,
                request_state,
                input_responses,
            };
            if let Some(state) = hold(call) {
                tracing::info!(
                    surface = "mcp",
                    service,
                    action = "upstream.sign_in",
                    upstream = %needed.upstream,
                    elapsed_ms = start.elapsed().as_millis(),
                    "asking for a new upstream sign-in"
                );
                let mut asked = InputRequiredResult::from_input_requests(InputRequests::from([(
                    INPUT_KEY.to_owned(),
                    question,
                )]));
                asked.request_state = Some(state);
                return Ok(asked.into());
            }
        }
        Ok(self
            .sign_in_error(service, action, &needed, false, start, context)
            .await)
    }

    fn needed_by(&self, link: &SignInLink) -> SignInNeeded {
        let subject = self
            .gateway_manager
            .as_ref()
            .and_then(|manager| manager.sign_in_target(&link.id))
            .map(|target| target.subject)
            .unwrap_or_default();
        SignInNeeded {
            upstream: link.upstream.clone(),
            subject,
        }
    }

    async fn sign_in_help(
        &self,
        needed: &SignInNeeded,
        context: &RequestContext<RoleServer>,
    ) -> Option<SignInHelp> {
        let admin = auth_context_from_extensions(&context.extensions)
            .is_none_or(|auth| auth.scopes.iter().any(|scope| scope == "lab:admin"));
        let manager = self.gateway_manager.as_ref()?;
        Some(
            manager
                .sign_in_help(&needed.upstream, &needed.subject, admin)
                .await,
        )
    }

    /// The error for an app that is not asked, or whose person said no.
    async fn sign_in_error(
        &self,
        service: &str,
        action: &str,
        needed: &SignInNeeded,
        declined: bool,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResponse {
        const KIND: &str = "oauth_needs_reauth";
        let upstream = &needed.upstream;
        let help = self
            .sign_in_help(needed, context)
            .await
            .unwrap_or(SignInHelp::Operator);
        let mut message = help.instructions(upstream);
        if declined {
            message = format!("The person declined to sign in to `{upstream}` just now. {message}");
        }
        let mut extra = json!({
            "tool": crate::mcp::upstream::qualified_upstream_tool(upstream, service),
            "upstream": upstream,
        });
        if let Some(link) = help.link() {
            extra["sign_in_url"] = json!(link.url);
            extra["expires_in_seconds"] = json!(link.expires_in().as_secs());
        }
        let mut details =
            labby_runtime::agent_error::AgentErrorContext::for_service_action(service, action);
        details.origin = Some(CodeModeErrorOrigin::Policy);
        details.side_effects = Some(CodeModeSideEffectRisk::NoneExpected);
        details.recovery = Some(help.recovery(upstream));
        self.trace_dispatch_outcome(
            context,
            service,
            action,
            start.elapsed().as_millis(),
            DispatchLogOutcome::Failure {
                level: LoggingLevel::Warning,
                kind: KIND.into(),
            },
        );
        error_result_from_envelope(build_error_with_context(
            service,
            action,
            KIND,
            &message,
            Some(&extra),
            &details,
        ))
        .into()
    }
}

#[cfg(test)]
#[path = "sign_in_tests.rs"]
mod tests;
