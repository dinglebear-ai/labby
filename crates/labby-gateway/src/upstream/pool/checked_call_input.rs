//! MRTR input forwarding for Code Mode upstream tool calls.
//!
//! A Code Mode `callTool` reaches upstreams over the pooled connection, which
//! never fulfils `input_required` itself. When the run's surface installed an
//! input broker, the call advertises the caller's elicitation capability for
//! that one request, forwards each `input_required` round to a person through
//! [`labby_codemode::RunInput`], and retries with the answers and the
//! upstream's own `requestState`. Each round is an ordinary upstream request
//! bounded by the pool's request timeout; the human wait between rounds pauses
//! the run's Code Mode budget instead.

use std::time::{Duration, Instant};

use futures::{FutureExt as _, TryFutureExt as _};
use labby_codemode::{CodeModeInputError, CodeModeInputRequests, RunInput};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities,
    ElicitationCapability, InputRequests, InputResponses, RequestMetaObject,
};
use rmcp::service::{Peer, PeerRequestOptions};
use rmcp::{RoleClient, ServiceError};
use serde_json::Value;

use super::super::types::UpstreamCapability;
use super::UpstreamPool;
use super::capability_call::{CapabilityCallError, timed_capability_call};
pub(crate) use super::code_mode_files::FilesCall;
use super::code_mode_tasks;
use super::helpers::estimate_call_tool_response_size;
use super::logging::UpstreamRequestLog;
use super::pooled_progress::ProgressRoute;
use super::resource_links::ResourceLinks;
use super::tool_call_cancel::call_tool_once_with_options_cancel_aware;
use super::tools_call::{
    is_tool_header_mismatch, record_header_mismatch, record_header_retry, refresh_tool_header_cache,
};
use crate::gateway::code_mode::files::CodeModeFiles;
use crate::gateway::code_mode::sign_in::INPUT_KEY as SIGN_IN_INPUT_KEY;
use crate::gateway::sign_in::SIGN_IN_WAIT;

/// Rounds one Code Mode call may drive. Matches rmcp's client default.
pub(crate) const MAX_CODE_MODE_INPUT_ROUNDS: usize = rmcp::model::DEFAULT_MRTR_MAX_ROUNDS;
/// Backoff for a state-only round (no requests, only `requestState`).
pub(crate) const STATE_ONLY_BACKOFF: [Duration; 4] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(250),
];

/// Why a Code Mode call with input forwarding failed.
#[derive(Debug)]
pub(crate) enum InputCallError {
    Capability(CapabilityCallError),
    Input(CodeModeInputError),
    /// The upstream asked for input but this run has no way to deliver it.
    InputUnsupported,
    /// The upstream refused the credential after it had answered the call once.
    SignInLapsed(CapabilityCallError),
    /// The server had taken the call as a task before this happened, so the
    /// tool may have done part of its work.
    AfterTask(Box<InputCallError>),
}

/// Request options that advertise the elicitation modes the broker can
/// deliver, plus the caller's extension and experimental capabilities
/// (projected like the pooled proxy path, Tasks withheld). Sampling and roots
/// are never offered on this path.
fn request_meta(input: &RunInput) -> Option<RequestMetaObject> {
    request_meta_from(&input.client_capabilities()?)
}

/// [`request_meta`] for a broker's declared capabilities.
///
/// The files extension is withheld: Code Mode cannot send file bytes, so an
/// upstream that saw the caller's `upload` declaration could answer with an
/// upload request that Code Mode would only retry, unanswered, until the round
/// cap.
fn request_meta_from(declared: &Value) -> Option<RequestMetaObject> {
    let elicitation = declared
        .get("elicitation")
        .cloned()
        .and_then(|value| serde_json::from_value::<ElicitationCapability>(value).ok());
    let mut passthrough = ClientCapabilities::default();
    passthrough.extensions = declared
        .get("extensions")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok());
    passthrough.experimental = declared
        .get("experimental")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok());
    let mut passthrough = super::pooled_client_capabilities(passthrough);
    passthrough.extensions = passthrough.extensions.and_then(|mut extensions| {
        extensions.remove(super::extensions::FILES_EXTENSION_ID);
        (!extensions.is_empty()).then_some(extensions)
    });
    if elicitation.is_none()
        && passthrough.extensions.is_none()
        && passthrough.experimental.is_none()
    {
        return None;
    }
    let mut capabilities = passthrough;
    capabilities.elicitation = elicitation;
    let mut meta = RequestMetaObject::default();
    meta.set_client_capabilities(capabilities);
    Some(meta)
}

/// Add this call's own files-extension declaration to `meta`. The broker's
/// declaration is never passed on (see [`request_meta_from`]); Code Mode
/// declares only what it carries out itself for this call.
fn with_files_declaration(
    meta: Option<RequestMetaObject>,
    files: Option<&CodeModeFiles>,
) -> Option<RequestMetaObject> {
    let Some(settings) = files.and_then(CodeModeFiles::settings) else {
        return meta;
    };
    let mut meta = meta.unwrap_or_default();
    let mut capabilities = meta.client_capabilities().unwrap_or_default();
    capabilities
        .extensions
        .get_or_insert_with(Default::default)
        .insert(super::extensions::FILES_EXTENSION_ID.to_owned(), settings);
    meta.set_client_capabilities(capabilities);
    Some(meta)
}

/// Whether a failed retry, after Labby sent the files, left the tool's
/// outcome open: no usable answer, or the upstream's `-32602`.
fn retry_outcome_unknown(error: &CapabilityCallError) -> bool {
    match error {
        CapabilityCallError::Mcp { data, .. } => {
            data.code == rmcp::model::ErrorCode::INVALID_PARAMS
        }
        CapabilityCallError::QueueSaturated { .. }
        | CapabilityCallError::RateLimited { .. }
        | CapabilityCallError::SignInRequired { .. }
        | CapabilityCallError::NotExposed { .. } => false,
        _ => true,
    }
}

fn files_outcome_unknown() -> CallToolResult {
    CallToolResult::error(vec![rmcp::model::ContentBlock::text(
        "The outcome is unknown: Labby sent the files and retried the call, but the upstream \
         gave no usable answer, so the tool may have run, in whole or in part. Labby did not \
         resend it. Check whether it took effect before calling the tool again.",
    )])
}

/// Remove the upstream's files-extension `_meta` from a result Code Mode will
/// not fetch from, so no download target reaches the run.
fn strip_downloads(result: &mut CallToolResult) {
    if let Some(meta) = result.meta.as_mut() {
        meta.0.remove(super::extensions::FILES_EXTENSION_ID);
    }
}

fn request_options(meta: Option<&RequestMetaObject>) -> PeerRequestOptions {
    match meta {
        Some(meta) => PeerRequestOptions::no_options().with_meta(meta.clone()),
        None => PeerRequestOptions::no_options(),
    }
}

/// Namespace upstream input keys so keys stay unique for the whole run (MCP
/// task input keys may never be reused) and parallel calls cannot collide.
pub(crate) fn namespaced_requests(
    key_prefix: &str,
    round: usize,
    requests: &InputRequests,
) -> Result<(CodeModeInputRequests, Vec<(String, String)>), CapabilityCallError> {
    let mut forwarded = CodeModeInputRequests::new();
    let mut keys = Vec::with_capacity(requests.len());
    for (key, request) in requests {
        let value =
            serde_json::to_value(request).map_err(|error| CapabilityCallError::Protocol {
                message: format!("upstream input request `{key}` could not be encoded: {error}"),
            })?;
        let forwarded_key = format!("{key_prefix}.r{round}.{key}");
        forwarded.insert(forwarded_key.clone(), value);
        keys.push((forwarded_key, key.clone()));
    }
    Ok((forwarded, keys))
}

pub(crate) fn restore_keys(
    keys: &[(String, String)],
    mut answers: serde_json::Map<String, Value>,
) -> InputResponses {
    keys.iter()
        .filter_map(|(forwarded, original)| {
            answers
                .remove(forwarded)
                .map(|answer| (original.clone(), answer))
        })
        .collect()
}

fn call_once_with_header_recovery<'a>(
    pool: &'a UpstreamPool,
    peer: &'a Peer<RoleClient>,
    upstream_name: &'a str,
    params: CallToolRequestParams,
    meta: Option<RequestMetaObject>,
    progress: Option<&'a ProgressRoute>,
) -> impl Future<Output = Result<CallToolResponse, ServiceError>> + Send + 'a {
    // Boxed like the other header-recovery paths to keep nested RPC state off
    // the caller's polling stack.
    Box::pin(async move {
        let attempt = Instant::now();
        match call_tool_once_with_options_cancel_aware(
            peer,
            upstream_name,
            params.clone(),
            request_options(meta.as_ref()),
            progress,
        )
        .await
        {
            Err(error) if is_tool_header_mismatch(&error) => {
                record_header_mismatch(pool, upstream_name);
                refresh_tool_header_cache(pool, peer, upstream_name, attempt).await?;
                let result = call_tool_once_with_options_cancel_aware(
                    peer,
                    upstream_name,
                    params,
                    request_options(meta.as_ref()),
                    progress,
                )
                .await;
                record_header_retry(pool, upstream_name, &result);
                result
            }
            result => result,
        }
    })
}

/// Whether an `input_required` result carries files-extension upload targets.
fn asks_for_file_upload(meta: Option<&rmcp::model::MetaObject>) -> bool {
    meta.and_then(|meta| meta.0.get(super::extensions::FILES_EXTENSION_ID))
        .and_then(|files| files.get("uploads"))
        .is_some_and(|uploads| !uploads.is_null())
}

/// Drive one Code Mode tool call, forwarding `input_required` rounds through
/// `input`, whose key prefix must be unique per call within the run. Without
/// an input handle an `input_required` answer fails as unsupported.
#[allow(clippy::too_many_arguments)]
pub(super) async fn call_tool_with_input(
    pool: &UpstreamPool,
    upstream_name: &str,
    peer: &Peer<RoleClient>,
    links: &ResourceLinks,
    mut params: CallToolRequestParams,
    subject: Option<&str>,
    event: UpstreamRequestLog<'_>,
    input: Option<(&RunInput, &str)>,
    files: Option<&FilesCall<'_>>,
    progress: Option<&ProgressRoute>,
) -> Result<CallToolResult, InputCallError> {
    params.arguments = links.arguments(params.arguments);
    let meta = with_files_declaration(
        input.and_then(|(input, _)| request_meta(input)),
        files.map(|files| files.files),
    );
    let meta = super::a2ui::with_client_settings(meta, params.meta.as_ref());
    let takes_task = code_mode_tasks::offers_tasks(peer);
    let meta = if takes_task {
        Some(code_mode_tasks::with_tasks_declaration(meta))
    } else {
        meta
    };
    let timeout_ms = pool.request_timeout.as_millis();
    let mut state_only_rounds = 0_usize;
    // A Labby behind this one answers in state-only rounds while the person
    // signs in there. That is their time, not the run's.
    let mut signing_in: Option<(labby_codemode::OutsideWait, Instant)> = None;
    // Set once Labby sent the files: from then on the tool may have run.
    let mut files_sent = false;
    for round in 0..MAX_CODE_MODE_INPUT_ROUNDS {
        signing_in = signing_in.filter(|(_, since)| since.elapsed() < SIGN_IN_WAIT);
        let response = timed_capability_call(
            pool,
            upstream_name,
            UpstreamCapability::Tools,
            event,
            Instant::now(),
            call_once_with_header_recovery(
                pool,
                peer,
                upstream_name,
                params.clone(),
                meta.clone(),
                progress,
            )
            .map_ok(|response| links.tool_response(response)),
            estimate_call_tool_response_size,
            subject,
            |error| format!("upstream call failed: {error}"),
            format!("upstream call timed out after {timeout_ms}ms"),
        )
        .await;
        let response = match response {
            Ok(response) => response,
            // Labby sent the files itself, so a lost answer or a -32602 to
            // the retry leaves the outcome unknown (SEP-3635 "Repeated
            // Retries"): say so, and never resend.
            Err(error) if files_sent && retry_outcome_unknown(&error) => {
                return Ok(files_outcome_unknown());
            }
            Err(error @ CapabilityCallError::SignInRequired { .. }) if round > 0 => {
                return Err(InputCallError::SignInLapsed(error));
            }
            Err(error) => return Err(InputCallError::Capability(error)),
        };
        let response = match response {
            CallToolResponse::Task(created) if takes_task => {
                let result =
                    code_mode_tasks::finish_task(pool, upstream_name, peer, created, input)
                        .await
                        .map_err(|error| InputCallError::AfterTask(Box::new(error)))?;
                links.tool_response(CallToolResponse::Complete(result))
            }
            response => response,
        };
        let (required, input, key_prefix) = match (response, input) {
            (CallToolResponse::Complete(mut result), _) => {
                if let Some(files) = files {
                    files
                        .save_downloads(&mut result, pool.request_timeout)
                        .await;
                } else {
                    strip_downloads(&mut result);
                }
                return Ok(result);
            }
            (CallToolResponse::InputRequired(required), _)
                if asks_for_file_upload(required.meta.as_ref()) =>
            {
                let Some(files) = files.filter(|files| files.files.declares_upload()) else {
                    return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                        message: format!(
                            "upstream `{upstream_name}` asked for a file upload this call did \
                             not offer; the tool did not run"
                        ),
                    }));
                };
                if files_sent {
                    return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                        message: format!(
                            "upstream `{upstream_name}` asked for the files a second time, \
                             which the files extension does not allow; Labby did not resend \
                             them"
                        ),
                    }));
                }
                if required
                    .input_requests
                    .as_ref()
                    .is_some_and(|requests| !requests.is_empty())
                    || required.request_state.is_none()
                {
                    return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                        message: format!(
                            "upstream `{upstream_name}` sent an upload request without a \
                             requestState or mixed with other input; the tool did not run"
                        ),
                    }));
                }
                let uploads = required
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.0.get(super::extensions::FILES_EXTENSION_ID))
                    .and_then(|files| files.get("uploads"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if let Err(reason) = files.send(&uploads).await {
                    return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                        message: format!(
                            "sending the file to upstream `{upstream_name}` failed ({reason}); \
                             the tool did not run"
                        ),
                    }));
                }
                tracing::info!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "codemode.files.upload",
                    upstream = upstream_name,
                    file_count = files.files.uploads.len(),
                    "sent file arguments to the upstream's targets"
                );
                files_sent = true;
                params.input_responses = None;
                params.request_state = required.request_state;
                continue;
            }
            (CallToolResponse::InputRequired(_), None) => {
                return Err(InputCallError::InputUnsupported);
            }
            (CallToolResponse::InputRequired(required), Some((input, key_prefix))) => {
                (required, input, key_prefix)
            }
            (CallToolResponse::Task(_), _) => {
                return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                    message:
                        "upstream returned a task for a Code Mode call that did not ask for one"
                            .into(),
                }));
            }
            (_, _) => {
                return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                    message: "upstream returned an unknown tools/call result type".into(),
                }));
            }
        };
        let requests = required.input_requests.unwrap_or_default();
        if requests.is_empty() && required.request_state.is_none() {
            return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                message: "upstream input_required carried neither inputRequests nor requestState"
                    .into(),
            }));
        }
        let answers = if requests.is_empty() {
            // State-only round: the upstream is still working on its side.
            if let Some((outside, _)) = &signing_in
                && outside.over().now_or_never().is_some()
            {
                return Err(InputCallError::Input(CodeModeInputError::TimedOut));
            }
            let backoff = STATE_ONLY_BACKOFF[state_only_rounds.min(STATE_ONLY_BACKOFF.len() - 1)];
            state_only_rounds += 1;
            tokio::time::sleep(backoff).await;
            InputResponses::new()
        } else {
            state_only_rounds = 0;
            signing_in = None;
            let (forwarded, keys) = namespaced_requests(key_prefix, round, &requests)
                .map_err(InputCallError::Capability)?;
            tracing::info!(
                surface = "dispatch",
                service = "code_mode",
                action = "codemode.input.forward",
                upstream = upstream_name,
                round,
                request_count = keys.len(),
                "forwarding upstream input request"
            );
            let answers = input
                .request(forwarded)
                .await
                .map_err(InputCallError::Input)?;
            if super::linked::declares_linked(peer)
                && requests
                    .keys()
                    .any(|key| key.starts_with(SIGN_IN_INPUT_KEY))
            {
                signing_in = Some((input.outside(), Instant::now()));
            }
            restore_keys(&keys, answers)
        };
        params.input_responses = (!answers.is_empty()).then_some(answers);
        params.request_state = required.request_state;
    }
    drop(signing_in);
    Err(InputCallError::Capability(
        CapabilityCallError::InputRequiredRoundsExceeded {
            message: format!(
                "upstream `{upstream_name}` still required input after {MAX_CODE_MODE_INPUT_ROUNDS} rounds"
            ),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{
        BooleanSchema, ElicitRequest, ElicitRequestParams, ElicitationSchema, InputRequest,
        PrimitiveSchemaDefinition,
    };

    fn confirm_request() -> InputRequest {
        let schema = ElicitationSchema::builder()
            .required_property(
                "confirm",
                PrimitiveSchemaDefinition::Boolean(BooleanSchema::default()),
            )
            .build()
            .unwrap();
        InputRequest::Elicitation(ElicitRequest::new(
            ElicitRequestParams::FormElicitationParams {
                meta: None,
                message: "Proceed?".into(),
                requested_schema: schema,
            },
        ))
    }

    const FILES: &str = super::super::extensions::FILES_EXTENSION_ID;

    #[test]
    fn a_retry_that_was_never_sent_leaves_no_unknown_outcome() {
        let message = || "tracker".to_owned();
        assert!(!retry_outcome_unknown(&CapabilityCallError::RateLimited {
            message: message()
        }));
        assert!(!retry_outcome_unknown(
            &CapabilityCallError::QueueSaturated { message: message() }
        ));
        assert!(retry_outcome_unknown(&CapabilityCallError::Timeout {
            message: message()
        }));
    }

    #[test]
    fn code_mode_never_declares_the_files_extension_upstream() {
        let declared = serde_json::json!({
            "elicitation": {"form": {}},
            "extensions": {
                FILES: {"upload": {}, "download": {}},
                "com.example/other": {"flag": true},
            },
        });
        let meta = request_meta_from(&declared).expect("elicitation and other extensions remain");
        let capabilities = meta
            .client_capabilities()
            .expect("capabilities are declared");
        let extensions = capabilities.extensions.expect("other extensions are kept");
        assert!(!extensions.contains_key(FILES));
        assert!(extensions.contains_key("com.example/other"));
        assert!(capabilities.elicitation.is_some());

        let files_only = serde_json::json!({ "extensions": { FILES: {"upload": {}} } });
        assert!(
            request_meta_from(&files_only).is_none(),
            "a broker that only declared files must not declare anything upstream"
        );
    }

    /// Mock files upstream: answers with an upload request (state only, no
    /// `inputRequests`) whenever the request declares `upload`, or when
    /// `always_upload` is set; otherwise it completes.
    struct FilesUpstream {
        always_upload: bool,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        saw_files_declaration: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// The upload target this upstream issues.
        target: Value,
        /// How it answers the retry that carries its state back.
        retry: RetryReply,
    }

    #[derive(Clone, Copy)]
    enum RetryReply {
        Complete,
        InvalidParams,
    }

    impl rmcp::ServerHandler for FilesUpstream {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            rmcp::model::ServerConfig::new(
                rmcp::model::ServerCapabilities::builder()
                    .enable_tools()
                    .build(),
            )
        }

        async fn call_tool(
            &self,
            params: CallToolRequestParams,
            context: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<CallToolResponse, rmcp::ErrorData> {
            use std::sync::atomic::Ordering;
            self.calls.fetch_add(1, Ordering::SeqCst);
            if params.request_state.as_deref() == Some("upstream-state") {
                return match self.retry {
                    RetryReply::Complete => {
                        Ok(
                            CallToolResult::success(vec![rmcp::model::ContentBlock::text(
                                format!("ran with {:?}", params.arguments),
                            )])
                            .into(),
                        )
                    }
                    RetryReply::InvalidParams => Err(rmcp::ErrorData::invalid_params(
                        "requestState already used",
                        None,
                    )),
                };
            }
            let declared_upload = context
                .meta
                .client_capabilities()
                .and_then(|capabilities| capabilities.extensions)
                .and_then(|extensions| extensions.get(FILES).cloned())
                .is_some_and(|settings| settings.contains_key("upload"));
            if declared_upload {
                self.saw_files_declaration.store(true, Ordering::SeqCst);
            }
            if !(declared_upload || self.always_upload) {
                return Ok(
                    CallToolResult::success(vec![rmcp::model::ContentBlock::text("done")]).into(),
                );
            }
            let required = rmcp::model::InputRequiredResult::from_request_state("upstream-state")
                .with_meta(rmcp::model::MetaObject(serde_json::Map::from_iter([(
                    FILES.to_owned(),
                    serde_json::json!({"uploads": [self.target.clone()]}),
                )])));
            Ok(CallToolResponse::InputRequired(required))
        }
    }

    struct FilesDeclaringBroker;

    impl labby_codemode::CodeModeInputBroker for FilesDeclaringBroker {
        fn request_input(
            &self,
            _: CodeModeInputRequests,
        ) -> futures::future::BoxFuture<
            '_,
            Result<labby_codemode::CodeModeInputResponses, CodeModeInputError>,
        > {
            Box::pin(async { Err(CodeModeInputError::Cancelled) })
        }

        fn client_capabilities(&self) -> Option<Value> {
            Some(serde_json::json!({
                "elicitation": {"form": {}},
                "extensions": { FILES: {"upload": {}} },
            }))
        }
    }

    async fn call_files_upstream(
        always_upload: bool,
    ) -> (Result<CallToolResult, InputCallError>, usize, bool) {
        let target = serde_json::json!({
            "fileId": "f1",
            "url": "https://storage.example/upload?sig=abc",
            "credentials": "omit",
        });
        call_files_upstream_with(
            always_upload,
            target,
            RetryReply::Complete,
            None,
            None,
            None,
        )
        .await
    }

    async fn call_files_upstream_with(
        always_upload: bool,
        target: Value,
        retry: RetryReply,
        files: Option<&CodeModeFiles>,
        config: Option<&labby_runtime::gateway_config::UpstreamConfig>,
        arguments: Option<serde_json::Map<String, Value>>,
    ) -> (Result<CallToolResult, InputCallError>, usize, bool) {
        use rmcp::ServiceExt as _;
        use rmcp::service::ClientServiceExt as _;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let saw = Arc::new(AtomicBool::new(false));
        let server = FilesUpstream {
            always_upload,
            calls: Arc::clone(&calls),
            saw_files_declaration: Arc::clone(&saw),
            target,
            retry,
        };
        let (server_transport, client_transport) =
            tokio::io::duplex(super::super::helpers::IN_PROCESS_PEER_BUFFER_BYTES);
        let server_task = tokio::spawn(async move {
            let running = server.serve(server_transport).await.expect("server starts");
            running.waiting().await.ok();
        });
        let client: rmcp::service::RunningService<RoleClient, ()> = ()
            .serve_with_lifecycle(
                client_transport,
                rmcp::service::ClientLifecycleMode::Discover {
                    preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .expect("client starts");
        let pool = UpstreamPool::new();
        let input = RunInput::new(
            Arc::new(FilesDeclaringBroker),
            labby_codemode::RunClock::new(tokio::time::Instant::now() + Duration::from_secs(60)),
        );
        let files_call = files.zip(config).map(|(files, config)| FilesCall {
            files,
            config,
            oauth_subject: None,
            oauth_cache: None,
        });
        let mut params = CallToolRequestParams::new("upload.tool");
        params.arguments = arguments;
        let result = call_tool_with_input(
            &pool,
            "files-upstream",
            client.peer(),
            &ResourceLinks::UNCHANGED,
            params,
            None,
            UpstreamRequestLog::tool("files-upstream", "upload.tool", false),
            Some((&input, "cm1")),
            files_call.as_ref(),
            None,
        )
        .await;
        drop(client);
        server_task.abort();
        (
            result,
            calls.load(Ordering::SeqCst),
            saw.load(Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn code_mode_call_to_a_files_upstream_runs_without_an_upload_round() {
        let (result, calls, saw_files) = call_files_upstream(false).await;
        assert!(!saw_files, "Code Mode must not declare files upstream");
        assert_eq!(calls, 1);
        let result = result.expect("the call completes");
        assert_ne!(result.is_error, Some(true));
    }

    #[tokio::test]
    async fn code_mode_stops_at_an_upload_request_instead_of_retrying() {
        let (result, calls, _) = call_files_upstream(true).await;
        assert_eq!(calls, 1, "an upload request must not be retried");
        assert!(
            matches!(
                &result,
                Err(InputCallError::Capability(CapabilityCallError::Protocol { message }))
                    if message.contains("file upload")
            ),
            "expected a protocol error for the upload request, got {result:?}"
        );
    }

    async fn artifact_upload(
        store: &tempfile::TempDir,
        server: &wiremock::MockServer,
    ) -> (CodeModeFiles, labby_runtime::gateway_config::UpstreamConfig) {
        let artifacts = labby_codemode::file_handles::RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("notes.txt"), "text/plain", b"hello")
            .await
            .expect("saved");
        let file = artifacts
            .open(&saved.artifact_id.expect("an id"))
            .await
            .expect("opens");
        let config = labby_runtime::gateway_config::UpstreamConfig {
            url: Some(format!("{}/mcp", server.uri())),
            ..super::super::testsupport::named_test_upstream_config("files-upstream")
        };
        (
            CodeModeFiles {
                uploads: vec![("f1".into(), file)],
                spools: Vec::new(),
                artifacts: Some(artifacts),
            },
            config,
        )
    }

    fn file_arguments() -> serde_json::Map<String, Value> {
        serde_json::Map::from_iter([(
            "file".to_owned(),
            serde_json::json!({"id": "f1", "name": "notes.txt", "mimeType": "text/plain", "size": 5}),
        )])
    }

    #[tokio::test]
    async fn code_mode_sends_an_artifact_then_retries_the_call_once() {
        use wiremock::matchers::{body_bytes, method, path};
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("PUT"))
            .and(path("/mcp/storage/k1"))
            .and(body_bytes(b"hello".to_vec()))
            .respond_with(wiremock::ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let store = tempfile::tempdir().unwrap();
        let (files, config) = artifact_upload(&store, &server).await;
        let target =
            serde_json::json!({"fileId": "f1", "path": "/storage/k1", "credentials": "omit"});
        let (result, calls, saw_files) = call_files_upstream_with(
            false,
            target,
            RetryReply::Complete,
            Some(&files),
            Some(&config),
            Some(file_arguments()),
        )
        .await;
        assert!(saw_files, "a call with a file declares upload upstream");
        assert_eq!(calls, 2, "one upload round, then the retry");
        let result = result.expect("the call completes");
        assert_ne!(result.is_error, Some(true));
        let text = serde_json::to_string(&result).unwrap();
        assert!(!text.contains("storage/k1"), "no target reaches the run");
    }

    #[tokio::test]
    async fn a_failed_transfer_means_the_tool_did_not_run() {
        use wiremock::matchers::method;
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("PUT"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let store = tempfile::tempdir().unwrap();
        let (files, config) = artifact_upload(&store, &server).await;
        let target =
            serde_json::json!({"fileId": "f1", "path": "/storage/k1", "credentials": "omit"});
        let (result, calls, _) = call_files_upstream_with(
            false,
            target,
            RetryReply::Complete,
            Some(&files),
            Some(&config),
            Some(file_arguments()),
        )
        .await;
        assert_eq!(calls, 1, "no retry after a failed transfer");
        assert!(
            matches!(&result, Err(InputCallError::Capability(CapabilityCallError::Protocol { message }))
                if message.contains("did not run")),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn a_rejected_retry_after_sending_leaves_the_outcome_unknown() {
        use wiremock::matchers::method;
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("PUT"))
            .respond_with(wiremock::ResponseTemplate::new(201))
            .mount(&server)
            .await;
        let store = tempfile::tempdir().unwrap();
        let (files, config) = artifact_upload(&store, &server).await;
        let target =
            serde_json::json!({"fileId": "f1", "path": "/storage/k1", "credentials": "omit"});
        let (result, calls, _) = call_files_upstream_with(
            false,
            target,
            RetryReply::InvalidParams,
            Some(&files),
            Some(&config),
            Some(file_arguments()),
        )
        .await;
        assert_eq!(calls, 2, "Labby never resends");
        let result = result.expect("an error result, not a protocol error");
        assert_eq!(result.is_error, Some(true));
        assert!(
            serde_json::to_string(&result)
                .unwrap()
                .contains("outcome is unknown")
        );
    }

    #[test]
    fn keys_are_namespaced_per_call_and_round_and_restored() {
        let requests = InputRequests::from([("confirm".to_string(), confirm_request())]);
        let (forwarded, keys) = namespaced_requests("cm7", 2, &requests).unwrap();
        assert!(forwarded.contains_key("cm7.r2.confirm"));
        assert_eq!(
            forwarded["cm7.r2.confirm"]["method"],
            serde_json::json!("elicitation/create")
        );
        let mut answers = serde_json::Map::new();
        answers.insert(
            "cm7.r2.confirm".into(),
            serde_json::json!({"action": "accept", "content": {"confirm": true}}),
        );
        answers.insert("unrelated".into(), serde_json::json!({}));
        let restored = restore_keys(&keys, answers);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored["confirm"]["action"], "accept");
    }
}
