use super::*;

pub(super) fn labels_on() -> bool {
    use labby_runtime::mcp_extensions::{McpExtension, enabled};
    enabled(McpExtension::Labels)
}

impl<H: CodeModeHost> CodeModeBroker<'_, H> {
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_tool_id_before_deadline(
        &self,
        id: &str,
        params: Value,
        deadline: tokio::time::Instant,
        caller: CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: ExecCtx,
        cancellation: &CancellationToken,
    ) -> Result<ToolCallOutcome, CodeModeCallError> {
        let clock = crate::input::RunClock::new(deadline);
        self.call_tool_id_on_clock(
            id,
            params,
            &clock,
            Duration::ZERO,
            caller,
            surface,
            scope,
            ctx,
            cancellation,
        )
        .await
    }

    /// Dispatch one tool call bounded by the run's [`crate::input::RunClock`]
    /// less `reserve`. Time the call spends waiting on a person (through
    /// [`ExecCtx::input`]) pauses the clock and so does not count.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_tool_id_on_clock(
        &self,
        id: &str,
        mut params: Value,
        clock: &crate::input::RunClock,
        reserve: Duration,
        caller: CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: ExecCtx,
        cancellation: &CancellationToken,
    ) -> Result<ToolCallOutcome, CodeModeCallError> {
        if cancellation.is_cancelled() {
            return Err(CodeModeCallError::new(
                "cancelled",
                "Code Mode execution was cancelled",
            ));
        }
        if clock.expired(reserve) {
            return Err(CodeModeCallError::new(
                "timeout",
                "Code Mode execution timed out",
            ));
        }
        let remaining = clock
            .deadline()
            .saturating_duration_since(tokio::time::Instant::now());
        if !crate::mcp_helpers::fit_wait(id, &mut params, remaining.saturating_sub(reserve)) {
            return Err(CodeModeCallError::new(
                "timeout",
                "the run has too little time left to wait for an event; nothing was read, so a later run can go on from the same cursor",
            ));
        }
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(CodeModeCallError::new(
                "cancelled",
                "Code Mode execution was cancelled",
            )),
            () = clock.sleep_until_expired(reserve) => Err(CodeModeCallError::new(
                "timeout",
                "Code Mode execution timed out",
            )),
            result = Box::pin(self.call_tool_id_outcome(id, params, caller, surface, scope, ctx)) => result,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn call_tool_id(
        &self,
        id: &str,
        params: Value,
        caller: CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: ExecCtx,
    ) -> Result<Value, ToolError> {
        self.call_tool_id_outcome(id, params, caller, surface, scope, ctx)
            .await
            .map(|outcome| outcome.value)
            .map_err(CodeModeCallError::into_tool_error)
    }

    pub(crate) async fn call_tool_id_outcome(
        &self,
        id: &str,
        params: Value,
        caller: CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: ExecCtx,
    ) -> Result<ToolCallOutcome, CodeModeCallError> {
        let parsed = CodeModeToolId::parse(id).map_err(CodeModeCallError::from)?;
        let Some(host) = self.host else {
            return Err(
                CodeModeCallError::new("unknown_tool", "no tool source configured").with_tool(id),
            );
        };
        match parsed.reference {
            CodeModeToolRef::Tool { namespace, tool } => {
                if namespace == LAB_INTERNAL_NAMESPACE {
                    let answer = self
                        .dispatch_internal_call(&tool, params, &caller, surface, scope, ctx)
                        .await;
                    return answer
                        .map(|value| ToolCallOutcome {
                            full_result: None,
                            value,
                            ui: None,
                        })
                        .map_err(CodeModeCallError::from);
                }
                let id = scoped_call_id(scope, &parsed.raw, &namespace, &tool)?;
                // The host applies destructive-tool policy when it resolves the
                // call (read-only callers cannot run a tool the host marks
                // destructive); it surfaces a `forbidden` error which passes
                // straight through.
                let outcome =
                    Box::pin(host.call_tool(&id, params, &caller, surface, scope, ctx)).await?;
                if let Some(ui) = outcome.ui {
                    if let Ok(mut sink) = self.ui_capture.lock() {
                        *sink = Some(ui.clone());
                    } else {
                        tracing::warn!(
                            surface = "dispatch",
                            service = "code_mode",
                            action = "mcp_app.capture",
                            kind = "ui_capture_lock_poisoned",
                            "failed to store captured MCP App widget link"
                        );
                    }
                    return Ok(ToolCallOutcome {
                        full_result: outcome.full_result,
                        value: outcome.value,
                        ui: Some(ui),
                    });
                }
                Ok(outcome)
            }
        }
    }
}
