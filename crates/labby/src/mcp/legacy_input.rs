//! Downgrade 2026-07-28 MRTR `input_required` results for legacy sessions.
//!
//! A session that negotiated with `initialize` (protocol versions before
//! 2026-07-28: Claude Code, claude.ai, Codex, rmcp 3.x clients) does not
//! understand an `InputRequiredResult`; rmcp refuses to send one to it. Those
//! clients instead answer the legacy server-to-client requests
//! (`elicitation/create`, `sampling/createMessage`, `roots/list`) on the session
//! itself.
//!
//! When `tools/call`, `prompts/get` or `resources/read` produces
//! `input_required` for such a session (from a proxied upstream or from one of
//! Labby's own destructive-action confirmations), Labby plays the MRTR client
//! role on the session's behalf: each `inputRequest` becomes the matching
//! legacy request on the session, the answers are collected keyed exactly as
//! the server issued them, and the original request is retried with
//! `inputResponses` plus the server's `requestState`, for at most
//! [`rmcp::model::DEFAULT_MRTR_MAX_ROUNDS`] rounds. Labby never answers any of
//! these requests itself.
//!
//! A legacy request is only sent when the client declared the matching
//! capability at `initialize`. Without it, the call fails with
//! `-32021 MissingRequiredClientCapability`. Stateless HTTP cannot carry a
//! server-to-client request (there is no session to route the client's reply
//! to), and rmcp gives such a request no declared capabilities, so it always
//! takes that error path.
//!
//! A 2026-07-28 client gets `input_required` itself, unless it holds a question
//! whose capability the request did not declare: see
//! [`refuse_undeclared_questions`].

// Sampling and roots are deprecated by SEP-2577, but they are exactly the
// legacy requests this module exists to send.
#![allow(deprecated)]

use std::future::Future;
use std::time::Duration;

use rmcp::model::{
    CallToolResponse, ClientCapabilities, ClientResult, ElicitRequestParams, ElicitationCapability,
    ErrorCode, GetPromptResponse, InputRequest, InputRequests, InputRequiredResult, InputResponses,
    ProtocolVersion, ReadResourceResponse, RequestMetaObject, ServerRequest, ServerResult,
};
use rmcp::service::{PeerRequestOptions, RequestContext};
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};

#[cfg(feature = "gateway")]
use labby_gateway::upstream::pool::openai_forms;
use labby_runtime::agent_error::AgentErrorContext;

/// Deadline for one forwarded legacy request when the caller has no configured
/// relay timeout. It matches the default relay deadline, because these
/// requests block on a human answering a prompt.
pub(crate) const DEFAULT_LEGACY_INPUT_TIMEOUT: Duration = Duration::from_mins(5);

/// Whether this request belongs to a legacy (`initialize`) session.
///
/// Only a known version older than 2026-07-28 counts. A request with no
/// negotiated version at all is a direct in-process handler call, not a wire
/// session, and keeps its result unchanged.
pub(crate) fn is_legacy_request(context: &RequestContext<RoleServer>) -> bool {
    context
        .protocol_version()
        .is_some_and(|version| version.as_str() < ProtocolVersion::V_2026_07_28.as_str())
}

/// The capabilities a legacy client declared at `initialize` that Labby
/// forwards per request: the three input kinds MRTR can ask for, plus the
/// extension and `experimental` keys Labby does not own. `None` for modern
/// requests and for legacy clients that declared none of them.
pub(crate) fn declared_input_capabilities(
    context: &RequestContext<RoleServer>,
) -> Option<ClientCapabilities> {
    if !is_legacy_request(context) {
        return None;
    }
    let declared = context.peer.peer_info()?.capabilities.clone();
    let mut capabilities = ClientCapabilities::default();
    capabilities.elicitation = declared.elicitation.map(|mut elicitation| {
        // 2025-06-18 and earlier declare `elicitation: {}`; 2025-11-25 keeps
        // that spelling as "form mode only" for backwards compatibility.
        if elicitation.form.is_none() && elicitation.url.is_none() {
            elicitation.form = Some(Default::default());
        }
        elicitation
    });
    capabilities.sampling = declared.sampling;
    capabilities.roots = declared.roots;
    // Extensions and `experimental` pass through to upstreams too, so an
    // upstream sees what the real legacy client supports. Labby-owned
    // extensions (Tasks, Apps, Skills, Events) are Labby's to answer.
    #[cfg(feature = "gateway")]
    {
        use labby_gateway::upstream::pool::extensions::{
            bounded_passthrough_map, withholds_client_extension,
        };
        let mut extensions = declared.extensions.unwrap_or_default();
        extensions.retain(|key, _| !withholds_client_extension(key));
        // Where A2UI has an older client declare itself.
        if let Some(Value::Object(a2ui)) = declared.extra.get("a2ui") {
            extensions
                .entry(labby_gateway::upstream::pool::a2ui::A2UI_EXTENSION_ID.to_owned())
                .or_insert_with(|| a2ui.clone());
        }
        capabilities.extensions = bounded_passthrough_map(Some(extensions));
        capabilities.experimental = bounded_passthrough_map(declared.experimental);
    }
    (capabilities.elicitation.is_some()
        || capabilities.sampling.is_some()
        || capabilities.roots.is_some()
        || capabilities.extensions.is_some()
        || capabilities.experimental.is_some())
    .then_some(capabilities)
}

/// Carry a legacy session's declared input capabilities in the request
/// metadata, where request-scoped capability checks look for them.
///
/// Legacy request metadata never carries `clientCapabilities`: the session
/// declared them once at `initialize`. Without this, proxy routing forwards an
/// honest empty capability set upstream and Labby's own destructive-action
/// confirmation refuses the call, so nothing could ever reach the downgrade
/// below. Capabilities already present in the metadata are left untouched.
pub(crate) fn advertise_declared_capabilities(
    meta: &mut RequestMetaObject,
    context: &RequestContext<RoleServer>,
) {
    if meta.client_capabilities().is_some() {
        return;
    }
    if let Some(capabilities) = declared_input_capabilities(context) {
        meta.set_client_capabilities(capabilities);
    }
}

/// [`advertise_declared_capabilities`] for an optional typed metadata field.
pub(crate) fn advertise_declared_capabilities_in(
    meta: &mut Option<RequestMetaObject>,
    context: &RequestContext<RoleServer>,
) {
    if declared_input_capabilities(context).is_none() {
        return;
    }
    advertise_declared_capabilities(meta.get_or_insert_with(RequestMetaObject::new), context);
}

/// A response that may be an MRTR `input_required` intermediate result.
pub(crate) trait MrtrOutcome: Sized {
    fn into_input_required(self) -> Result<InputRequiredResult, Self>;

    fn from_input_required(required: InputRequiredResult) -> Self;

    /// The questions of such a result.
    #[cfg(feature = "gateway")]
    fn input_required_mut(&mut self) -> Option<&mut InputRequiredResult>;
}

/// A server behind Labby must not pass its question off as Codex's own whether
/// a tool may run.
#[cfg(feature = "gateway")]
fn drop_approval_marks(outcome: &mut impl MrtrOutcome) {
    let asked = outcome.input_required_mut();
    let requests = asked.and_then(|asked| asked.input_requests.as_mut());
    for request in requests.into_iter().flat_map(|all| all.values_mut()) {
        labby_gateway::upstream::pool::drop_approval_mark(request);
    }
}

impl MrtrOutcome for CallToolResponse {
    fn from_input_required(required: InputRequiredResult) -> Self {
        Self::InputRequired(required)
    }

    #[cfg(feature = "gateway")]
    fn input_required_mut(&mut self) -> Option<&mut InputRequiredResult> {
        match self {
            Self::InputRequired(result) => Some(result),
            _ => None,
        }
    }

    fn into_input_required(self) -> Result<InputRequiredResult, Self> {
        match self {
            Self::InputRequired(result) => Ok(result),
            other => Err(other),
        }
    }
}

impl MrtrOutcome for GetPromptResponse {
    fn from_input_required(required: InputRequiredResult) -> Self {
        Self::InputRequired(required)
    }

    #[cfg(feature = "gateway")]
    fn input_required_mut(&mut self) -> Option<&mut InputRequiredResult> {
        match self {
            Self::InputRequired(result) => Some(result),
            _ => None,
        }
    }

    fn into_input_required(self) -> Result<InputRequiredResult, Self> {
        match self {
            Self::InputRequired(result) => Ok(result),
            other => Err(other),
        }
    }
}

impl MrtrOutcome for ReadResourceResponse {
    fn from_input_required(required: InputRequiredResult) -> Self {
        Self::InputRequired(required)
    }

    #[cfg(feature = "gateway")]
    fn input_required_mut(&mut self) -> Option<&mut InputRequiredResult> {
        match self {
            Self::InputRequired(result) => Some(result),
            _ => None,
        }
    }

    fn into_input_required(self) -> Result<InputRequiredResult, Self> {
        match self {
            Self::InputRequired(result) => Ok(result),
            other => Err(other),
        }
    }
}

impl MrtrOutcome for ServerResult {
    fn from_input_required(required: InputRequiredResult) -> Self {
        Self::InputRequiredResult(required)
    }

    #[cfg(feature = "gateway")]
    fn input_required_mut(&mut self) -> Option<&mut InputRequiredResult> {
        match self {
            Self::InputRequiredResult(result) => Some(result),
            _ => None,
        }
    }

    fn into_input_required(self) -> Result<InputRequiredResult, Self> {
        match self {
            Self::InputRequiredResult(result) => Ok(result),
            other => Err(other),
        }
    }
}

/// Drive MRTR rounds for a legacy session until the request completes.
///
/// `first` is the response to the original request. While it is
/// `input_required`, every input request is fulfilled on the session and
/// `retry(inputResponses, requestState)` re-issues the original request. A
/// modern request, or a response that is already final, is returned as is.
pub(crate) async fn drive_legacy_input_rounds<T, F, Fut>(
    context: &RequestContext<RoleServer>,
    timeout: Duration,
    action: &str,
    first: T,
    mut retry: F,
) -> Result<T, ErrorData>
where
    T: MrtrOutcome,
    F: FnMut(InputResponses, Option<String>) -> Fut,
    Fut: Future<Output = Result<T, ErrorData>>,
{
    #[cfg_attr(not(feature = "gateway"), allow(unused_mut))]
    let mut outcome = first;
    #[cfg(feature = "gateway")]
    drop_approval_marks(&mut outcome);
    if !is_legacy_request(context) {
        return match outcome.into_input_required() {
            Ok(required) => {
                if let Some(requests) = &required.input_requests {
                    refuse_undeclared_questions(context, action, requests)?;
                }
                Ok(T::from_input_required(required))
            }
            Err(done) => Ok(done),
        };
    }
    for round in 0..rmcp::model::DEFAULT_MRTR_MAX_ROUNDS {
        let required = match outcome.into_input_required() {
            Ok(required) => required,
            Err(done) => return Ok(done),
        };
        tracing::info!(
            surface = "mcp",
            service = "labby",
            action = "mrtr.legacy_downgrade",
            request_action = action,
            round,
            input_request_count = required.input_requests.as_ref().map_or(0, |r| r.len()),
            "fulfilling input_required on a legacy session"
        );
        let responses = fulfil_input_requests(context, timeout, action, &required).await?;
        outcome = retry(responses, required.request_state).await?;
        #[cfg(feature = "gateway")]
        drop_approval_marks(&mut outcome);
    }
    match outcome.into_input_required() {
        Ok(_) => Err(error(
            ErrorCode::INVALID_REQUEST,
            "confirmation_required",
            format!(
                "`{action}` kept requiring client input past {} rounds; it did not complete.",
                rmcp::model::DEFAULT_MRTR_MAX_ROUNDS
            ),
            None,
            action,
        )),
        Err(done) => Ok(done),
    }
}

async fn fulfil_input_requests(
    context: &RequestContext<RoleServer>,
    timeout: Duration,
    action: &str,
    required: &InputRequiredResult,
) -> Result<InputResponses, ErrorData> {
    // A files upload request asks the client to send bytes out of band, which
    // only an MRTR client can do: nothing on a legacy session can answer it,
    // so retrying would only resend the call without the files.
    #[cfg(feature = "gateway")]
    if required
        .meta
        .as_ref()
        .and_then(|meta| meta.0.get(crate::mcp::files_extension::FILES_EXTENSION_ID))
        .is_some_and(|files| files.get("uploads").is_some())
    {
        return Err(error(
            ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY,
            "input_required_unsupported",
            format!(
                "`{action}` needs the client to upload files, which a session that negotiated with initialize cannot do. The tool did not run. Use a client that speaks MCP 2026-07-28."
            ),
            Some(json!({
                "required_capability": crate::mcp::files_extension::FILES_EXTENSION_ID,
            })),
            action,
        ));
    }
    let capabilities = declared_input_capabilities(context).unwrap_or_default();
    let mut responses = InputResponses::new();
    let Some(requests) = required.input_requests.as_ref() else {
        return Ok(responses);
    };
    // Check every request before sending any, so a call the client cannot
    // complete never shows the user a prompt it will then discard.
    if let Some(error) = undeclared_question_error(&capabilities, action, requests, LEGACY_REMEDY) {
        return Err(error);
    }
    for (key, request) in requests {
        let value = send_legacy_request(context, timeout, action, request).await?;
        responses.insert(key.clone(), value);
    }
    Ok(responses)
}

const LEGACY_REMEDY: &str = "this session did not declare the capability at initialize. Use a client that supports it, or one that speaks MCP 2026-07-28.";
const MODERN_REMEDY: &str =
    "this request did not declare the capability. Use a client that supports it.";

/// Refuse a server's questions that a 2026-07-28 client never said it can
/// answer.
///
/// The spec forbids sending such a question, whoever asks it, and a connected
/// server may ask without checking. The client gets `-32021` naming what it
/// would have to support. A direct in-process call has no negotiated version
/// and keeps its result.
pub(crate) fn refuse_undeclared_questions(
    context: &RequestContext<RoleServer>,
    action: &str,
    requests: &InputRequests,
) -> Result<(), ErrorData> {
    if is_legacy_request(context) || context.protocol_version().is_none() {
        return Ok(());
    }
    let declared = context.meta.client_capabilities().unwrap_or_default();
    undeclared_question_error(&declared, action, requests, MODERN_REMEDY).map_or(Ok(()), Err)
}

fn undeclared_question_error(
    declared: &ClientCapabilities,
    action: &str,
    requests: &InputRequests,
    remedy: &str,
) -> Option<ErrorData> {
    let (request, missing) = requests
        .values()
        .find_map(|request| Some((request, missing_capability(declared, request)?)))?;
    Some(error(
        ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY,
        "input_required_unsupported",
        format!(
            "`{action}` needs the client to answer `{}`, which takes the `{missing}` capability, and {remedy}",
            request_method(request)
        ),
        Some(json!({
            "required_capability": missing,
            "requiredCapabilities": capability_object(missing),
        })),
        action,
    ))
}

/// `elicitation.form` as the `ClientCapabilities` object that declares it.
fn capability_object(path: &str) -> Value {
    path.rsplit('.')
        .fold(json!({}), |inner, key| json!({ key: inner }))
}

fn request_method(request: &InputRequest) -> &'static str {
    match request {
        InputRequest::CreateMessage(_) => "sampling/createMessage",
        InputRequest::Elicitation(_) => "elicitation/create",
        InputRequest::ListRoots(_) => "roots/list",
        _ => "unknown",
    }
}

fn missing_capability(
    capabilities: &ClientCapabilities,
    request: &InputRequest,
) -> Option<&'static str> {
    match request {
        // An older client declares only the extension for these.
        #[cfg(feature = "gateway")]
        InputRequest::Elicitation(request) if openai_forms::is_extended(request) => {
            (!openai_forms::supported(capabilities)).then_some(openai_forms::ELICITATION_EXTENSION)
        }
        InputRequest::Elicitation(request) => {
            let elicitation = capabilities.elicitation.as_ref();
            match &request.params {
                ElicitRequestParams::UrlElicitationParams { .. } => (!elicitation
                    .is_some_and(ElicitationCapability::supports_url))
                .then_some("elicitation.url"),
                _ => (!elicitation.is_some_and(ElicitationCapability::supports_form))
                    .then_some("elicitation.form"),
            }
        }
        InputRequest::CreateMessage(request) => match capabilities.sampling.as_ref() {
            None => Some("sampling"),
            Some(sampling)
                if (request.params.tools.is_some() || request.params.tool_choice.is_some())
                    && sampling.tools.is_none() =>
            {
                Some("sampling.tools")
            }
            Some(_) => None,
        },
        InputRequest::ListRoots(_) => capabilities.roots.is_none().then_some("roots"),
        _ => Some("unknown"),
    }
}

async fn send_legacy_request(
    context: &RequestContext<RoleServer>,
    timeout: Duration,
    action: &str,
    request: &InputRequest,
) -> Result<Value, ErrorData> {
    let method = request_method(request);
    let outbound = match request.clone() {
        #[cfg(feature = "gateway")]
        InputRequest::Elicitation(request) => openai_forms::for_older_client(request),
        #[cfg(not(feature = "gateway"))]
        InputRequest::Elicitation(request) => ServerRequest::ElicitRequest(request),
        InputRequest::CreateMessage(request) => ServerRequest::CreateMessageRequest(request),
        InputRequest::ListRoots(request) => ServerRequest::ListRootsRequest(request),
        _ => {
            return Err(error(
                ErrorCode::INTERNAL_ERROR,
                "internal_error",
                format!("`{action}` returned an input request Labby cannot forward."),
                None,
                action,
            ));
        }
    };
    let mut handle = context
        .peer
        .send_cancellable_request(outbound, PeerRequestOptions::no_options())
        .await
        .map_err(|error| transport_error(action, method, &error))?;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let response = tokio::select! {
        () = context.ct.cancelled() => {
            drop(handle.cancel(Some("request cancelled by the client".to_string())).await);
            return Err(error(
                ErrorCode::INVALID_REQUEST,
                "cancelled",
                format!("`{action}` was cancelled while waiting for the client to answer `{method}`."),
                None,
                action,
            ));
        }
        () = &mut deadline => {
            drop(handle.cancel(Some("request timed out".to_string())).await);
            return Err(error(
                ErrorCode::INTERNAL_ERROR,
                "input_timeout",
                format!(
                    "`{action}` timed out after {} ms waiting for the client to answer `{method}`.",
                    timeout.as_millis()
                ),
                None,
                action,
            ));
        }
        response = &mut handle.rx => response,
    };
    let result = response
        .map_err(|_| transport_error(action, method, &rmcp::ServiceError::TransportClosed))?
        .map_err(|error| transport_error(action, method, &error))?;
    let value = match result {
        ClientResult::ElicitResult(result) => serde_json::to_value(result),
        ClientResult::CreateMessageResult(result) => serde_json::to_value(result),
        ClientResult::ListRootsResult(result) => serde_json::to_value(result),
        _ => {
            return Err(error(
                ErrorCode::INTERNAL_ERROR,
                "internal_error",
                format!("the client answered `{method}` with an unexpected result type."),
                None,
                action,
            ));
        }
    };
    value.map_err(|serialize| {
        error(
            ErrorCode::INTERNAL_ERROR,
            "internal_error",
            format!("the client's `{method}` answer could not be encoded: {serialize}"),
            None,
            action,
        )
    })
}

fn transport_error(action: &str, method: &str, service_error: &rmcp::ServiceError) -> ErrorData {
    if let rmcp::ServiceError::McpError(data) = service_error {
        // The client itself answered the request with an error (for example
        // it rejected the elicitation). Preserve its code and message.
        return data.clone();
    }
    let mut message = format!("`{action}` could not ask the client to answer `{method}`.");
    message.push(' ');
    message.push_str(&labby_runtime::agent_error::sanitize_error_text(
        &service_error.to_string(),
        1024,
    ));
    error(
        ErrorCode::INTERNAL_ERROR,
        "network_error",
        message,
        None,
        action,
    )
}

fn error(
    code: ErrorCode,
    kind: &str,
    message: String,
    extra: Option<Value>,
    action: &str,
) -> ErrorData {
    let context = AgentErrorContext::for_service_action("labby", action.to_owned());
    let data =
        crate::mcp::agent_error::protocol_error_data(kind, &message, extra.as_ref(), &context);
    ErrorData::new(code, message, Some(data))
}

#[cfg(test)]
mod tests {
    use rmcp::model::{
        ClientCapabilities, CreateMessageRequest, CreateMessageRequestParams, ElicitRequest,
        ElicitationCapability, InputRequest, ListRootsRequest, RootsCapabilities,
        SamplingCapability, SamplingMessage,
    };

    use super::missing_capability;

    fn form_request() -> InputRequest {
        InputRequest::Elicitation(ElicitRequest::new(
            rmcp::model::ElicitRequestParams::FormElicitationParams {
                meta: None,
                message: "confirm".to_owned(),
                requested_schema: rmcp::model::ElicitationSchema::builder()
                    .build()
                    .expect("schema"),
            },
        ))
    }

    #[test]
    fn missing_capability_names_what_the_client_must_declare() {
        let none = ClientCapabilities::default();
        assert_eq!(
            missing_capability(&none, &form_request()),
            Some("elicitation.form")
        );
        assert_eq!(
            missing_capability(&none, &InputRequest::ListRoots(ListRootsRequest::default())),
            Some("roots")
        );
        let sampling = InputRequest::CreateMessage(CreateMessageRequest::new(
            CreateMessageRequestParams::new(vec![SamplingMessage::user_text("hi")], 16),
        ));
        assert_eq!(missing_capability(&none, &sampling), Some("sampling"));

        let mut all = ClientCapabilities::default();
        all.elicitation = Some(ElicitationCapability::new().with_form(Default::default()));
        all.roots = Some(RootsCapabilities::default());
        all.sampling = Some(SamplingCapability::default());
        assert_eq!(missing_capability(&all, &form_request()), None);
        assert_eq!(
            missing_capability(&all, &InputRequest::ListRoots(ListRootsRequest::default())),
            None
        );
        assert_eq!(missing_capability(&all, &sampling), None);
    }
}
