//! Interceptors around the MCP surface: Labby's own tools, `codemode` runs,
//! proxied tools, prompts and resources. The rules live in
//! `labby_gateway::interceptors`; this module finds the call and maps a refusal.

use std::sync::Arc;
use std::time::Instant;

use labby_gateway::gateway::code_mode::native::NativeInterception;
use labby_gateway::gateway::manager::GatewayManager;
use labby_gateway::interceptors::{
    InterceptTarget, InterceptedCall, InterceptorRefusal, RefusalCause,
};
use labby_runtime::mcp_extensions::interceptors::InterceptorPhase;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, GetPromptRequestParams, JsonObject,
    ReadResourceRequestParams,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::dispatch::error::ToolError;
use crate::mcp::call_tool_upstream::request_cancellation_token;
use crate::mcp::catalog::{CODE_MODE_READ_TOOL_NAME, CODE_MODE_TOOL_NAME, CODE_MODE_UI_TOOL_NAME};
use crate::mcp::codemode_native::PastInterceptors;
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::permanent_tools::is_reserved_non_upstream_tool_name;
use crate::mcp::server::LabMcpServer;

/// WORK, unless the caller gives up first. Dropping it also tells the
/// interceptor's server to stop and frees its place there.
async fn until_cancelled<T>(
    context: &RequestContext<RoleServer>,
    event: &'static str,
    phase: InterceptorPhase,
    work: impl Future<Output = Result<T, InterceptorRefusal>>,
) -> Result<T, InterceptorRefusal> {
    let cancel = request_cancellation_token(context);
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(InterceptorRefusal {
            event,
            phase,
            cause: RefusalCause::Cancelled,
        }),
        done = work => done,
    }
}

/// Run a finished tool answer through its interceptors. A question for the user
/// is no answer yet and passes. A task would deliver its answer past them.
/// Without a CONTEXT the caller drops this when its request is cancelled.
pub(super) async fn respond(
    call: Option<&InterceptedCall>,
    response: CallToolResponse,
    context: Option<&RequestContext<RoleServer>>,
) -> Result<CallToolResponse, InterceptorRefusal> {
    let Some(call) = call.filter(|call| call.wants_response()) else {
        return Ok(response);
    };
    match response {
        CallToolResponse::Complete(result) => {
            let work = call.respond(result);
            match context {
                Some(context) => {
                    until_cancelled(context, call.event(), InterceptorPhase::Response, work).await
                }
                None => work.await,
            }
            .map(Into::into)
        }
        CallToolResponse::InputRequired(_) => Ok(response),
        _ => Err(call.withheld("the tool answered with a task".to_owned())),
    }
}

/// [`respond`] for an answer that is always finished.
pub(super) async fn respond_result<T>(
    call: Option<&InterceptedCall>,
    result: T,
    context: &RequestContext<RoleServer>,
) -> Result<T, ErrorData>
where
    T: Serialize + DeserializeOwned,
{
    respond_within(call, result, usize::MAX, context).await
}

/// [`respond_result`] for an answer that may have MAX_BYTES, which no change may
/// exceed.
pub(super) async fn respond_within<T>(
    call: Option<&InterceptedCall>,
    result: T,
    max_bytes: usize,
    context: &RequestContext<RoleServer>,
) -> Result<T, ErrorData>
where
    T: Serialize + DeserializeOwned,
{
    let Some(call) = call else {
        return Ok(result);
    };
    until_cancelled(
        context,
        call.event(),
        InterceptorPhase::Response,
        call.respond_within(result, max_bytes),
    )
    .await
    .map_err(|refusal| refusal.to_error_data())
}

/// [`respond_result`] for a bare value, see [`InterceptedCall::respond_value`].
pub(super) async fn respond_value(
    call: Option<&InterceptedCall>,
    value: serde_json::Value,
    context: &RequestContext<RoleServer>,
) -> Result<serde_json::Value, ErrorData> {
    let Some(call) = call else {
        return Ok(value);
    };
    until_cancelled(
        context,
        call.event(),
        InterceptorPhase::Response,
        call.respond_value(value),
    )
    .await
    .map_err(|refusal| refusal.to_error_data())
}

/// The error of a script's `labby::` call that an interceptor stopped. Its
/// JSON-RPC code alone reads like a wrong parameter.
pub(super) fn native_refusal(error: &ErrorData) -> Option<ToolError> {
    let data = error.data.as_ref()?;
    let kind = data.get("kind")?.as_str()?;
    if !matches!(kind, "interceptor_refused" | "interceptor_failed") {
        return None;
    }
    let side_effects = serde_json::from_value(data.get("side_effects")?.clone()).ok()?;
    let recovery = data
        .get("recovery")
        .and_then(|recovery| serde_json::from_value(recovery.clone()).ok());
    Some(ToolError::contract(
        kind,
        error.message.to_string(),
        serde_json::Map::new(),
        None,
        recovery,
        Some(side_effects),
    ))
}

/// The interceptors around one of Labby's own tools, by who calls it.
enum Intercepted {
    Direct(Box<InterceptedCall>),
    Script(Arc<NativeInterception>),
}

impl Intercepted {
    fn call(&self) -> &InterceptedCall {
        match self {
            Self::Direct(call) => call,
            Self::Script(script) => script.call(),
        }
    }
}

/// A call to one of Labby's own tools, past its request's interceptors.
struct OwnToolCall {
    request: Box<CallToolRequestParams>,
    /// `None` when none covers it.
    call: Option<Intercepted>,
    service: String,
    start: Instant,
}

impl LabMcpServer {
    /// Serve one tool call, with interceptors around the tools Labby answers
    /// itself. Proxied tools meet theirs right before they are sent, and
    /// `codemode` around its run.
    ///
    /// Calls nest: a snippet can call Labby, which runs a snippet. Both halves
    /// are boxed apart from the call, so each level adds little to the stack.
    pub(super) async fn call_tool_intercepted(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !self.answers_itself(&request.name) {
            return Box::pin(self.call_tool_response_impl_inner(request, context)).await;
        }
        // A script's call met its request interceptors before the person was asked
        // about it, and nothing may change it after that.
        let own = match context.extensions.get::<PastInterceptors>() {
            Some(PastInterceptors(call)) => OwnToolCall {
                service: request.name.to_string(),
                call: call.clone().map(Intercepted::Script),
                request: Box::new(request),
                start: Instant::now(),
            },
            None => Box::pin(self.intercept_own_tool(request, &context)).await?,
        };
        let Some(call) = own.call else {
            return Box::pin(self.call_tool_response_impl_inner(*own.request, context)).await;
        };
        let response =
            Box::pin(self.call_tool_response_impl_inner(*own.request, context.clone())).await?;
        Box::pin(self.respond_own_tool(&call, &own.service, own.start, response, &context)).await
    }

    async fn intercept_own_tool(
        &self,
        mut request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<OwnToolCall, ErrorData> {
        let start = Instant::now();
        let service = request.name.to_string();
        let mut call = match &self.gateway_manager {
            Some(manager) => until_cancelled(
                context,
                "tools/call",
                InterceptorPhase::Request,
                manager.intercept_tool_call(InterceptTarget::Labby, &mut request),
            )
            .await
            .map_err(|refusal| self.interceptor_refusal(&refusal, &service, start, context))?,
            None => None,
        };
        if let Some(call) = call.as_mut() {
            call.commit();
        }
        Ok(OwnToolCall {
            request: Box::new(request),
            call: call.map(Box::new).map(Intercepted::Direct),
            service,
            start,
        })
    }

    async fn respond_own_tool(
        &self,
        intercepted: &Intercepted,
        service: &str,
        start: Instant,
        response: CallToolResponse,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if let Intercepted::Script(script) = intercepted
            && let CallToolResponse::Complete(result) = &response
        {
            script.note_answer(result);
        }
        respond(Some(intercepted.call()), response, Some(context))
            .await
            .map_err(|refusal| self.interceptor_refusal(&refusal, service, start, context))
    }

    fn answers_itself(&self, name: &str) -> bool {
        !matches!(
            name,
            CODE_MODE_TOOL_NAME | CODE_MODE_READ_TOOL_NAME | CODE_MODE_UI_TOOL_NAME
        ) && (is_reserved_non_upstream_tool_name(name)
            || self.registry.resolve_atomic_action(name).is_some()
            || self
                .registry
                .services()
                .iter()
                .any(|service| service.name == name))
    }

    /// Intercept a new `codemode` run. Returns the arguments to run with.
    pub(super) async fn intercept_codemode(
        &self,
        service: &str,
        args: JsonObject,
        context: &RequestContext<RoleServer>,
    ) -> Result<(JsonObject, Option<InterceptedCall>), ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok((args, None));
        };
        let start = Instant::now();
        let mut request = CallToolRequestParams::new(service.to_owned()).with_arguments(args);
        let mut call = until_cancelled(
            context,
            "tools/call",
            InterceptorPhase::Request,
            manager.intercept_tool_call(InterceptTarget::Labby, &mut request),
        )
        .await
        .map_err(|refusal| self.interceptor_refusal(&refusal, service, start, context))?;
        if let Some(call) = call.as_mut() {
            call.commit();
        }
        Ok((request.arguments.unwrap_or_default(), call))
    }

    /// Intercept a proxied tool call that is ready to be sent.
    pub(super) async fn intercept_upstream_tool(
        &self,
        target: InterceptTarget<'_>,
        params: &mut CallToolRequestParams,
        service: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<InterceptedCall>, ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let mut call = until_cancelled(
            context,
            "tools/call",
            InterceptorPhase::Request,
            manager.intercept_tool_call(target, params),
        )
        .await
        .map_err(|refusal| self.interceptor_refusal(&refusal, service, start, context))?;
        if let Some(call) = call.as_mut() {
            call.commit();
        }
        Ok(call)
    }

    pub(super) async fn intercept_prompt(
        &self,
        request: &mut GetPromptRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<InterceptedCall>, ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let mut call = until_cancelled(
            context,
            "prompts/get",
            InterceptorPhase::Request,
            manager.intercept_prompt(&request.name, &mut request.arguments, request.meta.as_ref()),
        )
        .await
        .map_err(|refusal| refusal.to_error_data())?;
        if let Some(call) = call.as_mut() {
            call.commit();
        }
        Ok(call)
    }

    pub(super) async fn intercept_resource(
        &self,
        request: &ReadResourceRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<InterceptedCall>, ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let mut call = until_cancelled(
            context,
            "resources/read",
            InterceptorPhase::Request,
            manager.intercept_resource(&request.uri, request.meta.as_ref()),
        )
        .await
        .map_err(|refusal| refusal.to_error_data())?;
        if let Some(call) = call.as_mut() {
            call.commit();
        }
        Ok(call)
    }

    /// Put a write or delete of a resource, a request of its own, before its
    /// interceptors.
    pub(super) async fn intercept_resource_change(
        &self,
        manager: &GatewayManager,
        method: &'static str,
        params: &mut serde_json::Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<InterceptedCall>, ErrorData> {
        let mut call = until_cancelled(
            context,
            "tools/call",
            InterceptorPhase::Request,
            manager.intercept_resource_change(method, params, Some(&context.meta)),
        )
        .await
        .map_err(|refusal| refusal.to_error_data())?;
        if let Some(call) = call.as_mut() {
            call.commit();
        }
        Ok(call)
    }

    /// Record a refused tool call like any other failed one, and answer it.
    pub(super) fn interceptor_refusal(
        &self,
        refusal: &InterceptorRefusal,
        service: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> ErrorData {
        self.trace_dispatch_outcome(
            context,
            service,
            "call_tool",
            start.elapsed().as_millis(),
            DispatchLogOutcome::Failure {
                level: LoggingLevel::Warning,
                kind: refusal.kind().into(),
            },
        );
        refusal.to_error_data()
    }
}
