//! Artifact and snippet protocol handlers for the runner driver.

use super::*;

pub(super) async fn handle_artifact_write_event<H: CodeModeHost>(
    broker: &CodeModeBroker<'_, H>,
    seq: u64,
    request: CodeModeArtifactWrite,
    stash: Option<Value>,
    stdin: &RunnerReplies,
    child: &mut tokio::process::Child,
    child_pid: Option<u32>,
    deadline: tokio::time::Instant,
    cfg: &RunnerConfig,
    state: &mut DriveState,
) -> Result<(), CodeModeExecutionError> {
    state.reserve_trace_call(seq, ARTIFACT_WRITE_CALL_ID)?;
    let writes_allowed = artifact_writes_allowed(&cfg.capability_filter);
    let artifact_root = state.artifact_root.clone();
    let artifact_max_bytes = state.artifact_max_bytes;
    let trace_params = cfg.trace_params;
    let keep = KeepWith {
        broker,
        stash,
        surface: cfg.surface,
    };
    let artifact_op = async {
        handle_artifact_write(
            stdin,
            &artifact_root,
            &mut state.artifacts,
            &mut state.calls,
            seq,
            request,
            keep,
            trace_params,
            artifact_max_bytes,
            writes_allowed,
            &cfg.caller,
            &cfg.capability_filter,
        )
        .await
    };
    match tokio::time::timeout_at(deadline, artifact_op).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            terminate_code_mode_runner(child, child_pid).await;
            Err(CodeModeExecutionError::with_trace(
                error,
                sorted_calls(&state.calls),
            ))
        }
        Err(_) => {
            terminate_code_mode_runner(child, child_pid).await;
            Err(code_mode_timeout_error(&state.calls))
        }
    }
}

/// What a saved artifact is kept with.
struct KeepWith<'a, 'b, H: CodeModeHost> {
    broker: &'a CodeModeBroker<'b, H>,
    /// `options.stash` as the script gave it.
    stash: Option<Value>,
    surface: CodeModeSurface,
}

impl<H: CodeModeHost> KeepWith<'_, '_, H> {
    /// Show the artifact in the chat of a hosted agent, and keep a copy.
    async fn keep(
        &self,
        root: &Path,
        receipt: &CodeModeArtifactReceipt,
        choice: crate::StashChoice,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Option<Value> {
        // The chat keeps what it shows, unless the script said where it goes:
        // then that is the one copy, with the end that the script gave it.
        let unsaid = choice == crate::StashChoice::Unsaid;
        let in_chat = self
            .broker
            .artifact_saved
            .as_ref()
            .and_then(|saved| saved(root, &receipt.path, &receipt.content_type, unsaid));
        let (path, kind) = (&receipt.path, &receipt.content_type);
        let mut artifacts =
            crate::file_handles::RunArtifacts::new(root.to_owned(), caller.clone(), scope.clone());
        // Where callers share a subject, nobody can open an artifact by ID. The
        // run that wrote it can still hand it on.
        let written = (receipt.artifact_id.is_none() && (!unsaid || in_chat.is_some()))
            .then(|| artifacts.hand_on(path, kind, &receipt.sha256));
        let id = written.or(receipt.artifact_id.as_deref());
        let kept = self
            .broker
            .keep_artifact(
                in_chat.clone(),
                id,
                path,
                kind,
                choice,
                self.surface,
                scope,
                artifacts,
            )
            .await;
        let Some(id) = in_chat else {
            return kept;
        };
        // The chat saves it beside the run, so it may not be there yet.
        let file = kept.filter(|kept| kept.get("file_id").is_some());
        let mut answer = file.unwrap_or_else(|| {
            json!({"message": "the chat keeps this if it fits the Stash; find the file with stash.list {artifact_id}"})
        });
        answer["artifact_id"] = id.into();
        Some(answer)
    }
}

fn artifact_writes_allowed(scope: &ToolScope) -> bool {
    !scope.is_read_only()
}

pub(super) async fn handle_snippet_resolve_event<H: CodeModeHost>(
    broker: &CodeModeBroker<'_, H>,
    seq: u64,
    name: String,
    input: Value,
    stdin: &RunnerReplies,
    child: &mut tokio::process::Child,
    child_pid: Option<u32>,
    deadline: tokio::time::Instant,
    cfg: &RunnerConfig,
    state: &mut DriveState,
) -> Result<(), CodeModeExecutionError> {
    let op = resolve_snippet_for_runner(broker, &name, input, cfg, state);
    match tokio::time::timeout_at(deadline, op).await {
        Ok(Ok((code, input))) => {
            write_runner_input_by_deadline(
                stdin,
                &CodeModeRunnerInput::SnippetResolved { seq, code, input },
                deadline,
                child,
                child_pid,
                &state.calls,
            )
            .await
        }
        Ok(Err(error)) => {
            write_runner_input_by_deadline(
                stdin,
                &CodeModeRunnerInput::ToolError {
                    seq,
                    error: Box::new(
                        CodeModeCallError::from(error).with_tool(format!("snippet::{name}")),
                    ),
                },
                deadline,
                child,
                child_pid,
                &state.calls,
            )
            .await
        }
        Err(_) => {
            terminate_code_mode_runner(child, child_pid).await;
            Err(code_mode_timeout_error(&state.calls))
        }
    }
}

fn snippet_resolution_scope_allowed(caller: &CodeModeCaller, scope: &ToolScope) -> bool {
    !scope.is_scoped()
        || matches!(caller, CodeModeCaller::TrustedLocal)
        || (scope.lists_snippets() && !scope.is_read_only())
}

async fn resolve_snippet_for_runner<H: CodeModeHost>(
    broker: &CodeModeBroker<'_, H>,
    name: &str,
    input: Value,
    cfg: &RunnerConfig,
    state: &mut DriveState,
) -> Result<(String, Value), ToolError> {
    if !cfg.caller.can_use_snippets() {
        return Err(ToolError::Forbidden {
            message: "codemode.run requires lab:admin or trusted-local Code Mode".to_string(),
            required_scopes: vec!["lab:admin".to_string()],
        });
    }
    if !snippet_resolution_scope_allowed(&cfg.caller, &cfg.capability_filter) {
        return Err(ToolError::Forbidden {
            message: "codemode.run is not available on route-scoped Code Mode surfaces".to_string(),
            required_scopes: vec!["lab:admin".to_string()],
        });
    }
    if !cfg.capability_filter.allows_snippet(name) {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!(
                "snippet `{}` is not one this connection holds",
                crate::display_name(name)
            ),
        });
    }
    let Some(host) = broker.host else {
        return Err(ToolError::Sdk {
            sdk_kind: "tool_source_unavailable".to_string(),
            message: "codemode.run requires a live tool source".to_string(),
        });
    };
    if state.snippet_resolves >= MAX_SNIPPET_RESOLVES_PER_RUN {
        return Err(ToolError::Sdk {
            sdk_kind: "snippet_resolve_limit".to_string(),
            message: "snippet resolve limit exceeded".to_string(),
        });
    }
    state.snippet_resolves = state.snippet_resolves.saturating_add(1);
    let started = std::time::Instant::now();
    let resolved = host
        .resolve_snippet_for(
            name,
            input,
            &cfg.caller,
            cfg.surface,
            &cfg.capability_filter,
        )
        .await;
    // Count the call once its outcome is final, budget refusal included, and
    // name it only when it resolved: the requested name is caller input.
    let resolved_name = resolved.as_ref().ok().map(|resolved| resolved.name.clone());
    let budgeted = resolved.and_then(|resolved| {
        state.snippet_resolved_bytes = state
            .snippet_resolved_bytes
            .saturating_add(resolved.code.len());
        if state.snippet_resolved_bytes > cfg.snippet_max_bytes {
            return Err(ToolError::Sdk {
                sdk_kind: "snippet_budget_exceeded".to_string(),
                message: "resolved snippet code budget exceeded".to_string(),
            });
        }
        Ok(resolved)
    });
    host.record_snippet_call(
        resolved_name.as_deref(),
        budgeted.as_ref().map_or_else(ToolError::kind, |_| "ok"),
        started.elapsed(),
    );
    let resolved = budgeted?;
    let (name, code, input) = (resolved.name, resolved.code, resolved.input);
    tracing::info!(
        surface = "dispatch",
        service = "code_mode",
        action = "snippet.resolve",
        snippet = %name,
        elapsed_ms = started.elapsed().as_millis(),
        "Code Mode snippet resolved"
    );
    Ok((code, input))
}

async fn handle_artifact_write<H: CodeModeHost>(
    stdin: &RunnerReplies,
    artifact_root: &Path,
    artifacts: &mut Vec<CodeModeArtifactReceipt>,
    calls: &mut HostTrace,
    seq: u64,
    request: CodeModeArtifactWrite,
    keep: KeepWith<'_, '_, H>,
    trace_params: bool,
    max_bytes: usize,
    writes_allowed: bool,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<(), ToolError> {
    let started = std::time::Instant::now();
    let redacted_params = artifact_trace_params(&request, trace_params);
    if !writes_allowed {
        let error = CodeModeCallError::from(ToolError::Forbidden {
            message: "writeArtifact is unavailable on read-only Code Mode surfaces".to_string(),
            required_scopes: vec!["lab".to_string(), "lab:admin".to_string()],
        })
        .with_tool(ARTIFACT_WRITE_CALL_ID);
        let kind = error.kind.clone();
        calls.try_push(artifact_call(
            seq,
            false,
            started.elapsed().as_millis(),
            redacted_params,
            Some(kind),
        ))?;
        return stdin.enqueue(&CodeModeRunnerInput::ToolError {
            seq,
            error: Box::new(error),
        });
    }
    let mut file_persisted = false;
    let result = async {
        // Before anything is written, so that a wrong option changes nothing.
        let choice = crate::StashChoice::parse(keep.stash.as_ref())?;
        let mut receipt = write_code_mode_artifact(
            artifact_root,
            &request,
            max_bytes,
            &crate::artifact_access::retention_owner(caller, scope, artifact_root),
        )
        .await?;
        file_persisted = true;
        crate::artifact_access::enroll(
            artifact_root,
            &mut receipt,
            caller,
            scope,
            crate::artifact_access::Made::Deliberately,
        )
        .await?;
        receipt.stash = keep
            .keep(artifact_root, &receipt, choice, caller, scope)
            .await;
        Ok::<_, ToolError>(receipt)
    }
    .await;
    match result {
        Ok(receipt) => {
            let result = json!(receipt);
            artifacts.push(receipt);
            calls.try_push(artifact_call(
                seq,
                true,
                started.elapsed().as_millis(),
                redacted_params,
                None,
            ))?;
            stdin.enqueue(&CodeModeRunnerInput::ToolResult { seq, result })
        }
        Err(error) => {
            let mut error = CodeModeCallError::from(error).with_tool(ARTIFACT_WRITE_CALL_ID);
            if file_persisted {
                error.side_effects = crate::CodeModeSideEffectRisk::Possible;
                error.recovery.guidance = "The artifact file was written but retrieval enrollment failed. Inspect the output before repeating the write.".into();
            }
            let kind = error.kind.clone();
            calls.try_push(artifact_call(
                seq,
                false,
                started.elapsed().as_millis(),
                redacted_params,
                Some(kind),
            ))?;
            stdin.enqueue(&CodeModeRunnerInput::ToolError {
                seq,
                error: Box::new(error),
            })
        }
    }
}

fn artifact_trace_params(request: &CodeModeArtifactWrite, trace_params: bool) -> Option<Value> {
    super::super::trace::redact_trace_params(
        &json!({
            "path": request.path.as_str(),
            "content_type": request.content_type.as_deref(),
            "encoding": request.encoding.as_deref(),
        }),
        trace_params,
    )
}

fn artifact_call(
    seq: u64,
    ok: bool,
    elapsed_ms: u128,
    params: Option<Value>,
    error_kind: Option<String>,
) -> (u64, CodeModeExecutedCall) {
    (
        seq,
        CodeModeExecutedCall {
            upstream_content: None,
            id: ARTIFACT_WRITE_CALL_ID.to_string(),
            ok,
            elapsed_ms,
            start_ms: None,
            params,
            params_digest: None,
            error_kind,
            ui: None,
        },
    )
}

#[cfg(test)]
mod keeping_tests;

#[cfg(test)]
mod tests {
    use super::{artifact_writes_allowed, snippet_resolution_scope_allowed};
    use crate::ToolScope;
    use crate::types::{CodeModeCaller, CodeModeCallerCapabilities};

    #[test]
    fn trusted_local_saved_snippets_may_compose_inside_declared_tool_scope() {
        let scope = ToolScope::scoped_namespaces(
            vec!["claude-macpoo".to_string()],
            vec!["claude-macpoo::Bash".to_string()],
        );
        assert!(snippet_resolution_scope_allowed(
            &CodeModeCaller::TrustedLocal,
            &scope
        ));

        let route_scoped_admin = CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                can_use_snippets: true,
                is_admin: true,
            },
            sub: Some("admin".to_string()),
        };
        assert!(
            !snippet_resolution_scope_allowed(&route_scoped_admin, &scope),
            "route-scoped callers must not use nested snippet resolution to widen authority"
        );
    }

    #[test]
    fn artifact_writes_are_blocked_for_read_only_runs() {
        assert!(artifact_writes_allowed(&ToolScope::default()));
        assert!(!artifact_writes_allowed(&ToolScope::default().read_only()));
    }

    mod snippet_call_usage {
        use super::super::resolve_snippet_for_runner;
        use crate::host::{NoopHost, ResolvedSnippet, ToolsRender};
        use crate::runner_drive::tests::test_config;
        use crate::runner_drive::*;
        use std::sync::Mutex;

        /// Resolves `big` to oversized code and records every counted call.
        struct CountingHost {
            inner: NoopHost,
            recorded: Mutex<Vec<(Option<String>, String)>>,
        }

        impl CodeModeHost for CountingHost {
            async fn list_tools(
                &self,
                _: &CodeModeCaller,
                _: CodeModeSurface,
                _: &ToolScope,
                _: bool,
                _: bool,
            ) -> Result<ToolsRender, ToolError> {
                Ok(ToolsRender::empty())
            }

            async fn call_tool(
                &self,
                id: &str,
                params: Value,
                caller: &CodeModeCaller,
                surface: CodeModeSurface,
                scope: &ToolScope,
                ctx: ExecCtx,
            ) -> Result<ToolCallOutcome, CodeModeCallError> {
                self.inner
                    .call_tool(id, params, caller, surface, scope, ctx)
                    .await
            }

            async fn resolve_snippet(
                &self,
                name: &str,
                input: Value,
            ) -> Result<ResolvedSnippet, ToolError> {
                if name == "big" {
                    return Ok(ResolvedSnippet {
                        name: "big".to_string(),
                        code: "x".repeat(64),
                        input,
                    });
                }
                self.inner.resolve_snippet(name, input).await
            }

            fn record_snippet_call(&self, name: Option<&str>, outcome: &str, _: Duration) {
                self.recorded
                    .lock()
                    .unwrap()
                    .push((name.map(str::to_string), outcome.to_string()));
            }

            async fn semantic_rank(
                &self,
                query: String,
                top_k: usize,
                kinds: &[crate::CodeModeCatalogKind],
                caller: &CodeModeCaller,
                surface: CodeModeSurface,
                scope: &ToolScope,
            ) -> Result<Vec<(String, f32)>, ToolError> {
                self.inner
                    .semantic_rank(query, top_k, kinds, caller, surface, scope)
                    .await
            }

            async fn config(&self) -> labby_runtime::CodeModeConfig {
                self.inner.config().await
            }
            fn runner_pool(&self) -> &RunnerPool {
                self.inner.runner_pool()
            }
            fn openapi_registry(&self) -> labby_openapi::OpenApiRegistry {
                self.inner.openapi_registry()
            }
            fn openapi_http_client(&self) -> reqwest::Client {
                self.inner.openapi_http_client()
            }
        }

        #[tokio::test]
        async fn snippet_calls_are_counted_with_their_final_outcome() {
            let host = CountingHost {
                inner: NoopHost::default(),
                recorded: Mutex::new(Vec::new()),
            };
            let broker = CodeModeBroker::new(Some(&host));
            let mut cfg = test_config(Duration::from_secs(5));
            cfg.snippet_max_bytes = 8;
            let mut state = DriveState::for_config(&cfg);

            let refused =
                resolve_snippet_for_runner(&broker, "big", json!({}), &cfg, &mut state).await;
            assert_eq!(refused.unwrap_err().kind(), "snippet_budget_exceeded");
            let missing =
                resolve_snippet_for_runner(&broker, "missing", json!({}), &cfg, &mut state).await;
            let missing_kind = missing.unwrap_err().kind().to_string();

            assert_eq!(
                *host.recorded.lock().unwrap(),
                vec![
                    (
                        Some("big".to_string()),
                        "snippet_budget_exceeded".to_string()
                    ),
                    (None, missing_kind),
                ],
                "a budget refusal is not an ok call, and a miss stores no name"
            );
        }
    }
}
