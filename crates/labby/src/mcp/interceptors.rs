//! Interceptors around the MCP surface: Labby's own tools, `codemode` runs,
//! proxied tools, prompts and resources. The rules live in
//! `labby_gateway::interceptors`; this module finds the call and maps a refusal.

use std::time::Instant;

use labby_gateway::interceptors::{InterceptTarget, InterceptedCall, InterceptorRefusal};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, GetPromptRequestParams, JsonObject,
    ReadResourceRequestParams,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::dispatch::error::ToolError;
use crate::mcp::catalog::{CODE_MODE_READ_TOOL_NAME, CODE_MODE_TOOL_NAME, CODE_MODE_UI_TOOL_NAME};
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::permanent_tools::is_reserved_non_upstream_tool_name;
use crate::mcp::server::LabMcpServer;

/// Run a finished tool answer through its interceptors. A question for the user
/// is no answer yet and passes. A task would deliver its answer past them.
pub(super) async fn respond(
    call: Option<&InterceptedCall>,
    response: CallToolResponse,
) -> Result<CallToolResponse, InterceptorRefusal> {
    let Some(call) = call.filter(|call| call.wants_response()) else {
        return Ok(response);
    };
    match response {
        CallToolResponse::Complete(result) => call.respond(result).await.map(Into::into),
        CallToolResponse::InputRequired(_) => Ok(response),
        _ => Err(call.withheld("the tool answered with a task".to_owned())),
    }
}

/// [`respond`] for an answer that is always finished.
pub(super) async fn respond_result<T>(
    call: Option<&InterceptedCall>,
    result: T,
) -> Result<T, ErrorData>
where
    T: Serialize + DeserializeOwned,
{
    match call {
        Some(call) => call
            .respond(result)
            .await
            .map_err(|refusal| refusal.to_error_data()),
        None => Ok(result),
    }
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
    Some(ToolError::contract(
        kind,
        error.message.to_string(),
        serde_json::Map::new(),
        None,
        None,
        Some(side_effects),
    ))
}

impl LabMcpServer {
    /// Serve one tool call, with interceptors around the tools Labby answers
    /// itself. Proxied tools meet theirs right before they are sent, and
    /// `codemode` around its run.
    pub(super) async fn call_tool_intercepted(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(manager) = self
            .gateway_manager
            .as_ref()
            .filter(|_| self.answers_itself(&request.name))
        else {
            return self.call_tool_response_impl_inner(request, context).await;
        };
        let start = Instant::now();
        let service = request.name.to_string();
        let refused = |refusal: InterceptorRefusal, context: &RequestContext<RoleServer>| {
            self.interceptor_refusal(&refusal, &service, start, context)
        };
        let call = manager
            .intercept_tool_call(InterceptTarget::Labby, &mut request)
            .await
            .map_err(|refusal| refused(refusal, &context))?;
        let Some(mut call) = call else {
            return self.call_tool_response_impl_inner(request, context).await;
        };
        call.commit();
        let response = self
            .call_tool_response_impl_inner(request, context.clone())
            .await?;
        respond(Some(&call), response)
            .await
            .map_err(|refusal| refused(refusal, &context))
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
        let mut call = manager
            .intercept_tool_call(InterceptTarget::Labby, &mut request)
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
        upstream: &str,
        params: &mut CallToolRequestParams,
        service: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<InterceptedCall>, ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let mut call = manager
            .intercept_tool_call(InterceptTarget::upstream(upstream), params)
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
    ) -> Result<Option<InterceptedCall>, ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let mut call = manager
            .intercept_prompt(&request.name, &mut request.arguments, request.meta.as_ref())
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
    ) -> Result<Option<InterceptedCall>, ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let mut call = manager
            .intercept_resource(&request.uri, request.meta.as_ref())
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
