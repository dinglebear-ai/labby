use super::*;
use crate::labels::LabelSource;

fn labels_on() -> bool {
    use labby_runtime::mcp_extensions::{McpExtension, enabled};
    enabled(McpExtension::Labels)
}

/// Whose labels a resource carries: the connected server's that serves it, or
/// Labby's for its own. Any server may serve a `ui://` or `a2ui://` address,
/// whatever name is in it.
fn resource_source(uri: &str) -> LabelSource {
    if uri.starts_with("ui://") || uri.starts_with("a2ui://") {
        return LabelSource::Unknown;
    }
    uri.strip_prefix("lab://upstream/")
        .and_then(|rest| rest.split('/').next())
        .map_or(LabelSource::Labby, |server| {
            LabelSource::Server(server.to_owned())
        })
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

    /// Dispatch a reserved `__lab_internal::*` pseudo-tool call. These never
    /// reach `host.call_tool` and are never subject to `scope.allows()` —
    /// see the `LAB_INTERNAL_NAMESPACE` doc comment for why that's safe.
    pub(super) async fn dispatch_internal_call(
        &self,
        tool: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: ExecCtx,
    ) -> Result<Value, ToolError> {
        let Some(host) = self.host else {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: "no tool source configured".to_string(),
            });
        };
        match tool {
            "read_artifact" | "artifact_info" | "list_artifacts" => {
                crate::artifact_access::dispatch(tool, &params, caller, scope).await
            }
            "list_resource_templates" | "complete" | "list_events" | "poll_events" => {
                // Boxed: one of these futures in every tool call's would take
                // much of a worker's stack.
                let answer = Box::pin(crate::mcp_helpers::dispatch(
                    host, tool, &params, caller, surface, scope,
                ))
                .await?;
                if tool == "poll_events" && labels_on() {
                    let name = params.get("name").and_then(Value::as_str);
                    self.labels.note_result(
                        name.unwrap_or_default(),
                        &answer,
                        &LabelSource::Unknown,
                    );
                }
                Ok(answer)
            }
            "list_resources" => {
                let upstream = params
                    .get("upstream")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .ok_or_else(|| ToolError::MissingParam {
                        message: "list_resources requires a non-empty `upstream`".to_string(),
                        param: "upstream".to_string(),
                    })?;
                if upstream.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
                    return Err(ToolError::Sdk {
                        sdk_kind: "invalid_param".to_string(),
                        message: "resource upstream name is too long".to_string(),
                    });
                }
                host.list_resources(upstream.to_string(), caller, surface, scope)
                    .await
            }
            "read_resource" => {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|uri| !uri.trim().is_empty())
                    .ok_or_else(|| ToolError::MissingParam {
                        message: "read_resource requires a non-empty `uri`".to_string(),
                        param: "uri".to_string(),
                    })?;
                if uri.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
                    return Err(ToolError::Sdk {
                        sdk_kind: "invalid_param".to_string(),
                        message: format!(
                            "resource URI exceeds max length {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes"
                        ),
                    });
                }
                let seen = |answer: &Value| {
                    if labels_on() {
                        self.labels.note_result(uri, answer, &resource_source(uri));
                    }
                };
                host.read_resource(uri.to_string(), caller, surface, scope, &seen)
                    .await
            }
            "stat_resource" | "list_directory" | "search_resources" | "write_resource"
            | "delete_resource" => {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|uri| !uri.trim().is_empty())
                    .ok_or_else(|| ToolError::MissingParam {
                        message: format!("{tool} requires a non-empty `uri`"),
                        param: "uri".to_string(),
                    })?;
                if uri.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
                    return Err(ToolError::Sdk {
                        sdk_kind: "invalid_param".to_string(),
                        message: format!(
                            "resource URI exceeds max length {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes"
                        ),
                    });
                }
                let uri = uri.to_owned();
                let answer = host
                    .resource_operation(tool, params, caller, surface, scope, ctx)
                    .await?;
                if labels_on() {
                    self.labels
                        .note_result(&uri, &answer, &resource_source(&uri));
                }
                Ok(answer)
            }
            "get_prompt" => {
                let prompt = params
                    .get("prompt")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| ToolError::MissingParam {
                        message: "get_prompt requires a non-empty `prompt`".to_string(),
                        param: "prompt".to_string(),
                    })?;
                if prompt.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
                    return Err(ToolError::InvalidParam {
                        message: format!(
                            "prompt identifier exceeds max length {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes"
                        ),
                        param: "prompt".to_string(),
                    });
                }
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Default::default()));
                if !arguments.is_object() {
                    return Err(ToolError::InvalidParam {
                        message: "get_prompt `arguments` must be an object".to_string(),
                        param: "arguments".to_string(),
                    });
                }
                let sent = std::sync::Mutex::new(None);
                let seen = |answer: &Value| {
                    if labels_on()
                        && let Ok(mut sent) = sent.lock()
                    {
                        *sent = Some(answer.clone());
                    }
                };
                let answer = host
                    .get_prompt(prompt.to_string(), arguments, caller, surface, scope, &seen)
                    .await;
                // Also noted when an interceptor withholds it.
                if let Some(sent) = sent.into_inner().ok().flatten() {
                    let named = prompt
                        .strip_prefix("prompt::")
                        .and_then(|rest| rest.split_once("::"))
                        .or_else(|| prompt.split_once('/'))
                        .map_or(prompt, |(server, _)| server);
                    let server = host
                        .prompt_server(prompt, caller, scope)
                        .await
                        .unwrap_or_else(|| named.to_owned());
                    self.labels
                        .note_result(prompt, &sent, &LabelSource::Server(server));
                }
                answer
            }
            "extension_request" => {
                let text = |param: &str| {
                    params
                        .get(param)
                        .and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty())
                        .ok_or_else(|| ToolError::MissingParam {
                            message: format!("extension_request requires a non-empty `{param}`"),
                            param: param.to_string(),
                        })
                        .and_then(|value| {
                            if value.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
                                return Err(ToolError::InvalidParam {
                                    message: format!(
                                        "`{param}` exceeds max length {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes"
                                    ),
                                    param: param.to_string(),
                                });
                            }
                            Ok(value.to_string())
                        })
                };
                let request = params
                    .get("params")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Default::default()));
                if !request.is_object() {
                    return Err(ToolError::InvalidParam {
                        message: "extension_request `params` must be an object".to_string(),
                        param: "params".to_string(),
                    });
                }
                // Boxed: this future sits under every tool call's own.
                Box::pin(host.extension_request(
                    text("upstream")?,
                    text("method")?,
                    request,
                    caller,
                    surface,
                    scope,
                    ctx,
                ))
                .await
            }
            "list_skills" => host.list_skills(caller, surface, scope).await,
            "get_skill" => {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|uri| !uri.trim().is_empty())
                    .ok_or_else(|| ToolError::MissingParam {
                        message: "get_skill requires a non-empty `uri`".to_string(),
                        param: "uri".to_string(),
                    })?;
                if uri.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
                    return Err(ToolError::Sdk {
                        sdk_kind: "invalid_param".to_string(),
                        message: format!(
                            "Skill URI exceeds max length {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes"
                        ),
                    });
                }
                host.get_skill(uri.to_string(), caller, surface, scope)
                    .await
            }
            "read_skill" => {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|uri| !uri.trim().is_empty())
                    .ok_or_else(|| ToolError::MissingParam {
                        message: "read_skill requires a non-empty `uri`".to_string(),
                        param: "uri".to_string(),
                    })?;
                if uri.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
                    return Err(ToolError::Sdk {
                        sdk_kind: "invalid_param".to_string(),
                        message: format!(
                            "Skill URI exceeds max length {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes"
                        ),
                    });
                }
                host.read_skill(uri.to_string(), caller, surface, scope)
                    .await
            }
            "semantic_rank" => {
                let query = clamp_semantic_query(
                    params
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(1, 50) as usize)
                    .unwrap_or(50);
                let kinds = params
                    .get("kinds")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .filter_map(CodeModeCatalogKind::parse_filter)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                // Fail-open at this layer too: even though the trait contract
                // says implementations return `Ok(Vec::new())` on degraded
                // paths (never `Err`), an accidental `Err` from a host bug
                // still must not break `codemode.search()` — degrade to an
                // empty ranked list, identical to the "no semantic signal"
                // case.
                let ranked = host
                    .semantic_rank(query, limit, &kinds, caller, surface, scope)
                    .await
                    .unwrap_or_default();
                let ranked_json: Vec<Value> = ranked
                    .into_iter()
                    .map(|(id, score)| serde_json::json!({ "id": id, "score": score }))
                    .collect();
                Ok(serde_json::json!({ "ranked": ranked_json }))
            }
            "artifact_search" => {
                let query = clamp_semantic_query(
                    params
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(1, 50) as usize)
                    .unwrap_or(50);
                let kinds = params
                    .get("kinds")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .filter_map(CodeModeCatalogKind::parse_filter)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let search = host
                    .search_artifacts(
                        query,
                        limit.saturating_add(1),
                        &kinds,
                        caller,
                        surface,
                        scope,
                    )
                    .await?;
                let mut entries = search
                    .entries
                    .into_iter()
                    .filter(|entry| discovery_entry_visible(entry, scope))
                    .take(limit.saturating_add(1))
                    .map(|entry| CodeModeDiscoveryEntry::from_catalog(&entry))
                    .collect::<Vec<_>>();
                while serde_json::to_vec(&entries)
                    .map(|json| json.len() > crate::SEARCH_RESPONSE_MAX_BYTES)
                    .unwrap_or(true)
                {
                    if entries.pop().is_none() {
                        break;
                    }
                }
                Ok(
                    serde_json::json!({ "entries": entries, "incompleteSources": search.incomplete_sources }),
                )
            }
            "describe_types" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty());
                let Some(id) = id else {
                    return Err(ToolError::MissingParam {
                        message: "describe_types requires a non-empty `id`".to_string(),
                        param: "id".to_string(),
                    });
                };
                // Prefer the exact render captured while building this execution's
                // discovery proxy. This makes describe() a lookup over the same
                // authorized snapshot that resolved the target instead of a second
                // live catalog enumeration that can be slower, fail independently,
                // or observe a different tool set. Direct internal-call tests and
                // other paths that bypass proxy construction retain a live fallback,
                // but failures there are propagated so callers can surface an
                // explicit incomplete-schema state.
                let lookup_started = std::time::Instant::now();
                let snapshot = self
                    .discovery_render
                    .lock()
                    .map_err(|_| ToolError::Sdk {
                        sdk_kind: "internal_error".to_string(),
                        message: "Code Mode discovery snapshot lock is poisoned".to_string(),
                    })?
                    .clone();
                let (render, catalog_source) = if let Some(render) = snapshot {
                    (render, "execution_snapshot")
                } else {
                    let (include_snippets, use_cache) =
                        discovery_render_params(caller, surface, scope);
                    (
                        host.list_tools(caller, surface, scope, include_snippets, use_cache)
                            .await?,
                        "live_fallback",
                    )
                };
                // `list_tools` only filters on the caller's allowed namespaces;
                // the finer-grained per-tool grant (`scope.allows`) is applied by
                // `discovery_entry_visible` at the point the sandbox's own
                // discovery index is built (`build_code_mode_proxy`). Re-apply it
                // here too — otherwise a tool-scoped caller could fetch type info
                // for a sibling tool in the same namespace it cannot call, since
                // this reserved-namespace call is reachable directly from sandbox
                // JS via `callTool(id, params)`, not only through
                // `codemode.describe()`'s own already-scoped matching.
                let dts = render
                    .entries
                    .iter()
                    .find(|entry| entry.id == id && discovery_entry_visible(entry, scope))
                    .map(|entry| entry.dts.clone())
                    .filter(|dts| !dts.is_empty());
                tracing::debug!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "describe_types",
                    catalog_source,
                    elapsed_ms = lookup_started.elapsed().as_millis(),
                    entry_count = render.entries.len(),
                    schema_found = dts.is_some(),
                    "resolved Code Mode tool parameter declaration"
                );
                Ok(serde_json::json!({ "dts": dts }))
            }
            _ => Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("unknown internal tool `{LAB_INTERNAL_NAMESPACE}::{tool}`"),
            }),
        }
    }
}
