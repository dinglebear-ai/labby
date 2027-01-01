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
use labby_gateway::gateway::sign_in::{
    SignInHelp, SignInLink, SignInRights, SignInState, link_request,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ElicitationCapability, InputRequests,
    InputRequiredResult, InputResponses, JsonObject,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};

use crate::mcp::call_tool_upstream::request_cancellation_token;
use crate::mcp::context::{auth_context_from_extensions, forwardable_client_capabilities};
use crate::mcp::envelope::build_error_with_context;
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::result_format::error_result_from_envelope;
use crate::mcp::server::LabMcpServer;

const KIND: &str = "oauth_needs_reauth";
const STATE_PREFIX: &str = "signin.";
/// Before the state of a Labby behind this one, which has the same form. Each
/// Labby on the way adds one, and takes it off again.
const PASSED_PREFIX: &str = "signin.up.";
/// A state of a call that the upstream had already answered once.
const MIDWAY_PREFIX: &str = "signin.mid.";
/// The question's key. Labby's own keys start with `labby.`.
const INPUT_KEY: &str = "labby.signin";
/// How long one request waits before the client is asked to call again. Short
/// enough for clients and proxies, and for a Labby in front of this one, which
/// gives a call 30 seconds.
pub(crate) const WAIT: Duration = Duration::from_secs(25);
/// Requests that wait for one sign-in. Clients stop after about ten rounds,
/// and the upstream may have questions of its own.
const MAX_WAITS: u8 = 8;
const MAX_HELD_PER_OWNER: usize = 16;
const MAX_HELD: usize = 256;
/// How long a used state is remembered.
const SPENT_FOR: Duration = Duration::from_mins(15);
const MAX_SPENT_PER_OWNER: usize = 128;
const MAX_SPENT: usize = 2048;
/// A sign-in that ends later than this in a request leaves the call itself to
/// the client's next one, with that one's whole time.
const LATE: Duration = Duration::from_secs(5);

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
    /// A request waits with this state now.
    busy: bool,
    /// The call's own place in the upstream's questions, if it had one.
    request_state: Option<String>,
    input_responses: Option<InputResponses>,
}

impl Held {
    /// The upstream had answered the call once, so part of it may have run.
    fn midway(&self) -> bool {
        self.request_state.is_some()
    }
}

/// A state whose call went on or ended. A copy of its request must not run the
/// call once more.
struct Spent {
    owner: String,
    until: Instant,
}

#[derive(Default)]
struct States {
    held: HashMap<String, Held>,
    spent: HashMap<String, Spent>,
}

fn states() -> MutexGuard<'static, States> {
    static STATES: OnceLock<Mutex<States>> = OnceLock::new();
    let mut states = STATES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    states
        .held
        .retain(|_, call| call.busy || !call.link.expires_in().is_zero());
    let now = Instant::now();
    states.spent.retain(|_, spent| spent.until > now);
    states
}

/// Keep CALL under a new state. `None` if it cannot wait.
fn hold(call: Held) -> Option<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    let prefix = if call.midway() {
        MIDWAY_PREFIX
    } else {
        STATE_PREFIX
    };
    let state = format!("{prefix}{}", hex::encode(bytes));
    let mut states = states();
    let own = states
        .held
        .values()
        .filter(|held| held.owner == call.owner)
        .count();
    let own_spent = states
        .spent
        .values()
        .filter(|spent| spent.owner == call.owner)
        .count();
    if states.held.len() >= MAX_HELD
        || own >= MAX_HELD_PER_OWNER
        || states.spent.len() >= MAX_SPENT
        || own_spent >= MAX_SPENT_PER_OWNER
    {
        return None;
    }
    states.held.insert(state.clone(), call);
    Some(state)
}

/// A held call that this request alone goes on with. Dropped on the way, as when
/// the client hangs up, it waits again.
struct Taken {
    state: String,
    link: SignInLink,
    waits: u8,
}

impl Taken {
    fn wait_again(mut self) {
        self.waits += 1;
    }

    /// The call goes on or ends here. `None` cannot happen while it is taken.
    fn spend(self) -> Option<Held> {
        let mut states = states();
        let held = states.held.remove(&self.state)?;
        states.spent.insert(
            self.state.clone(),
            Spent {
                owner: held.owner.clone(),
                until: Instant::now() + SPENT_FOR,
            },
        );
        drop(states);
        Some(held)
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        if let Some(call) = states().held.get_mut(&self.state) {
            call.busy = false;
            call.waits = self.waits;
        }
    }
}

/// The call held under STATE. Somebody else's state, or one for another call,
/// is no more than unknown.
fn take(state: &str, owner: &str, binding: Option<&str>) -> Result<Option<Taken>, ErrorData> {
    let mut states = states();
    let spent = states
        .spent
        .get(state)
        .is_some_and(|spent| spent.owner == owner);
    let call = states
        .held
        .get_mut(state)
        .filter(|call| call.owner == owner && binding == Some(call.binding.as_str()));
    if spent || call.as_ref().is_some_and(|call| call.busy) {
        return Err(ErrorData::invalid_request(
            "another request already carried on with this call; this copy was not run",
            None,
        ));
    }
    Ok(call.map(|call| {
        call.busy = true;
        Taken {
            state: state.to_owned(),
            link: call.link.clone(),
            waits: call.waits,
        }
    }))
}

/// RESPONSE, with the state of another Labby marked as not ours.
fn passed_on(mut response: CallToolResponse) -> CallToolResponse {
    if let CallToolResponse::InputRequired(asked) = &mut response
        && let Some(state) = asked
            .request_state
            .as_mut()
            .filter(|state| state.starts_with(STATE_PREFIX))
    {
        *state = format!("{PASSED_PREFIX}{}", &state[..]);
    }
    response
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
    /// Run ATTEMPT with the request, and with the server it must go to if that
    /// is settled. Bring the person to sign in if that is what it needs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_with_sign_in<'a>(
        &'a self,
        service: &str,
        action: &str,
        mut request: CallToolRequestParams,
        start: Instant,
        context: &RequestContext<RoleServer>,
        attempt: impl Fn(CallToolRequestParams, Option<String>) -> Attempt<'a>,
    ) -> Result<CallToolResponse, ErrorData> {
        let mut signed_in = false;
        // Once asked about, the call stays with that server.
        let mut upstream = None;
        let owner = self.tool_task_owner(context);
        let state = request
            .request_state
            .take_if(|state| state.starts_with(STATE_PREFIX));
        if let Some(theirs) = state
            .as_deref()
            .and_then(|state| state.strip_prefix(PASSED_PREFIX))
        {
            request.request_state = Some(theirs.to_owned());
        } else if let Some(state) = state {
            let answers = request.input_responses.take();
            let refused = answers
                .as_ref()
                .and_then(|answers| answers.get(INPUT_KEY))
                .and_then(|answer| answer.get("action"))
                .and_then(Value::as_str)
                .is_some_and(|answer| answer != "accept");
            let binding = call_binding(service, request.arguments.as_ref());
            match take(&state, &owner, binding.as_deref())? {
                Some(call) => {
                    let since = tokio::time::Instant::now();
                    let outcome = if refused {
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
                    let rounds_left = call.waits + 1 < MAX_WAITS;
                    let late = outcome == SignInState::Done && since.elapsed() > LATE;
                    match outcome {
                        // The next request finds a late one done at once, so
                        // this adds one round at most.
                        SignInState::Waiting | SignInState::Done
                            if late || rounds_left && outcome == SignInState::Waiting =>
                        {
                            call.wait_again();
                            return Ok(InputRequiredResult::from_request_state(state).into());
                        }
                        SignInState::Waiting | SignInState::Declined => {
                            let link = call.link.clone();
                            let midway = call.spend().is_some_and(|held| held.midway());
                            let needed = SignInNeeded {
                                upstream: link.upstream,
                                subject: link.subject,
                            };
                            let declined = outcome == SignInState::Declined;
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
                            return Ok(self
                                .sign_in_error(service, action, &needed, declined, midway, context)
                                .await);
                        }
                        SignInState::Done => signed_in = true,
                        SignInState::Ended => {}
                    }
                    upstream = Some(call.link.upstream.clone());
                    if let Some(held) = call.spend() {
                        request.request_state = held.request_state;
                        request.input_responses = held.input_responses;
                    }
                }
                // The link is gone, but a no is still a no.
                None if refused => {
                    return Err(ErrorData::invalid_request(
                        "the person declined to sign in, so the call was not run",
                        None,
                    ));
                }
                // Without the upstream's own state, the call would start over.
                None if state.starts_with(MIDWAY_PREFIX) => {
                    return Err(ErrorData::invalid_request(
                        "this call waited too long for a sign-in, or Labby restarted, and its place in the server's questions is lost. Part of it may have run, so check what it did before making it again",
                        Some(json!({
                            "side_effects": CodeModeSideEffectRisk::Possible,
                        })),
                    ));
                }
                None => {}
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
        let midway = request.request_state.is_some();
        let again = request.clone();
        let tried = Instant::now();
        let (response, needed) = attempt(request, upstream).await;
        let Some(mut needed) = needed else {
            return response.map(passed_on);
        };
        let renewed = self.gateway_manager.as_ref().is_some_and(|manager| {
            manager.signed_in_since(&needed.upstream, &needed.subject, tried)
        });
        if renewed {
            // Refused with the credential from before a sign-in that has just
            // finished.
            signed_in = true;
            let (response, still_needed) = attempt(again, Some(needed.upstream.clone())).await;
            let Some(still_needed) = still_needed else {
                return response.map(passed_on);
            };
            needed = still_needed;
        }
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
                busy: false,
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
            .sign_in_error(service, action, &needed, false, midway, context)
            .await)
    }

    async fn sign_in_help(
        &self,
        needed: &SignInNeeded,
        context: &RequestContext<RoleServer>,
    ) -> Option<SignInHelp> {
        let rights = match auth_context_from_extensions(&context.extensions) {
            None => SignInRights::Admin,
            Some(auth) => {
                let has = |wanted| auth.scopes.iter().any(|scope| scope == wanted);
                if has("lab:admin") {
                    SignInRights::Admin
                } else if has("lab") {
                    SignInRights::Write
                } else {
                    SignInRights::Read
                }
            }
        };
        let manager = self.gateway_manager.as_ref()?;
        Some(
            manager
                .sign_in_help(&needed.upstream, &needed.subject, rights)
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
        midway: bool,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResponse {
        let upstream = &needed.upstream;
        let help = self
            .sign_in_help(needed, context)
            .await
            .unwrap_or(SignInHelp::Operator);
        let mut message = help.instructions_when(upstream, midway);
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
        details.side_effects = Some(if midway {
            CodeModeSideEffectRisk::Possible
        } else {
            CodeModeSideEffectRisk::NoneExpected
        });
        details.recovery = Some(help.recovery(upstream, midway));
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
