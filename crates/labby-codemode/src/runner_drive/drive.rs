use super::*;

impl<H: CodeModeHost> CodeModeBroker<'_, H> {
    /// Drive the Start → tool-call/artifact → Done/Error protocol loop against a
    /// single runner. Returns a [`DriveOutcome`] classifying both the result and
    /// whether the runner is safe to reuse.
    pub(super) async fn drive_runner(
        &self,
        runner: &mut PooledRunner,
        cfg: &RunnerConfig,
        deadline: tokio::time::Instant,
    ) -> DriveOutcome {
        self.drive_runner_on_clock(runner, cfg, &RunClock::new(deadline))
            .await
    }

    /// [`Self::drive_runner`] against a caller-owned [`RunClock`], so the
    /// lease owner can bound cleanup by the budget left after any pause.
    pub(super) async fn drive_runner_on_clock(
        &self,
        runner: &mut PooledRunner,
        cfg: &RunnerConfig,
        clock: &Arc<RunClock>,
    ) -> DriveOutcome {
        let deadline = clock.deadline();
        runner.reuse_ready = false;
        // Record the stderr buffer position before this execution so we capture
        // only the lines this run produces (a pooled runner's buffer carries
        // prior executions' lines).
        let fresh_process = runner.executions == 0;
        let stderr = runner.stderr.clone();
        let stderr_start = stderr.mark().await;

        let start = CodeModeRunnerInput::Start {
            code: cfg.code_to_run.clone(),
            proxy: cfg.proxy.clone(),
        };
        let Some(mut pipe) = runner.stdin.take() else {
            return DriveOutcome::RunnerUnhealthy(
                ToolError::internal_message("Code Mode runner stdin is unavailable").into(),
            );
        };
        if let Err(err) = tokio::time::timeout_at(deadline, write_runner_input(&mut pipe, &start))
            .await
            .map_err(|_| ToolError::Sdk {
                sdk_kind: "timeout".to_string(),
                message: "Code Mode execution timed out".to_string(),
            })
            .and_then(|result| result)
        {
            // Failed to even send Start — the runner is suspect; evict it.
            return DriveOutcome::RunnerUnhealthy(err.into());
        }

        let cancellation = CancellationToken::new();
        let _cancel_execution_on_drop = CancelExecutionOnDrop(cancellation.clone());
        let mut settlement_watch: Option<SettlementWatch> = None;
        // Epoch for per-call start offsets (waterfall timing in the trace).
        let execution_start = std::time::Instant::now();
        let artifact_run_id = &cfg.artifact_run_id;
        let mut state = DriveState::for_config(cfg);
        let mut saw_protocol_activity = false;
        // Mark this run active before any artifact dir exists, so a concurrent
        // run's first-write prune can never delete our directory mid-run. The
        // RAII guard clears the id on every exit path (including early returns).
        let _active_artifact_run = ActiveArtifactRun::register(artifact_run_id);

        // pending_tool_calls lives here (not in DriveState) so its lifetime is
        // tied to this async fn rather than being forced to 'static, allowing
        // futures to capture `self` (a non-'static reference) without error.
        let mut pending_tool_calls: FuturesUnordered<ToolCallFut<'_>> = FuturesUnordered::new();

        // Borrow the runner's components for the loop. The protocol loop owns
        // these references for its duration; the runner is parked afterwards.
        let child = &mut runner.child;
        let child_pid = runner.child_pid;
        let (replies, mut writer) = RunnerReplies::start(pipe);
        let replies = replies.with_clock(Arc::clone(clock));
        let stdin = &replies;
        let lines = &mut runner.lines;
        let reuse_ready = &mut runner.reuse_ready;

        loop {
            // The budget pauses while a call waits on a person, so the
            // effective deadline is re-read on every turn.
            let deadline = clock.deadline();
            let read_deadline = settlement_watch.map_or(deadline, |watch| watch.deadline);
            tokio::select! {
                ended = &mut writer => {
                    let error = match ended {
                        Ok(Err(err)) => err,
                        _ => ToolError::internal_message("Code Mode runner writer stopped unexpectedly"),
                    };
                    cancellation.cancel();
                    pending_tool_calls.clear();
                    terminate_code_mode_runner(child, child_pid).await;
                    return DriveOutcome::RunnerUnhealthy(CodeModeExecutionError::with_trace(error, sorted_calls(&state.calls)));
                }
                line = tokio::time::timeout_at(read_deadline, lines.next()) => {
                    let line = match line {
                        Ok(line) => line,
                        // A deadline read before a pause fires early: re-arm.
                        Err(_) if !settlement_watch.is_some_and(|watch| watch.grace_limited)
                            && !clock.expired(Duration::ZERO) => continue,
                        Err(_) => {
                            // Cancel every in-flight host future before waiting
                            // for runner teardown. Dropping the futures alone is
                            // not enough evidence that cancellation propagated.
                            cancellation.cancel();
                            let settlement_grace_timed_out = settlement_watch
                                .is_some_and(|watch| watch.grace_limited)
                                && pending_tool_calls.is_empty();
                            pending_tool_calls.clear();
                            terminate_code_mode_runner(child, child_pid).await;
                            let error = if settlement_grace_timed_out {
                                let settlement_watchdog_expiry_count =
                                    record_settlement_watchdog_expiry();
                                tracing::warn!(
                                    surface = "dispatch",
                                    service = "code_mode",
                                    action = "codemode.settlement",
                                    event = "watchdog_expired",
                                    kind = "runner_settlement_timeout",
                                    call_count = state.calls.len(),
                                    grace_ms = RUNNER_SETTLEMENT_GRACE.as_millis(),
                                    settlement_watchdog_expiry_count,
                                    "Code Mode runner failed to settle after all tool calls completed"
                                );
                                CodeModeExecutionError::with_trace(
                                    ToolError::Sdk {
                                        sdk_kind: "timeout".to_string(),
                                        message: format!(
                                            "Code Mode runner did not settle within {}ms after all tool calls completed",
                                            RUNNER_SETTLEMENT_GRACE.as_millis()
                                        ),
                                    },
                                    sorted_calls(&state.calls),
                                )
                            } else {
                                code_mode_timeout_error(&state.calls)
                            };
                            return DriveOutcome::RunnerUnhealthy(error);
                        }
                    };
                    // `FramedRead::next()` yields `Option<Result<String, LinesCodecError>>`.
                    // `None` = EOF (runner crashed/exited); `Some(Err(_))` = I/O or line-too-long.
                    let Some(line_result) = line else {
                        // EOF does not prove process exit: a live child can close
                        // stdout. Cancel host work immediately and bound the exit
                        // wait by the same execution/settlement deadline.
                        cancellation.cancel();
                        pending_tool_calls.clear();
                        let status = match tokio::time::timeout_at(read_deadline, child.wait()).await {
                            Ok(Ok(status)) => status,
                            Ok(Err(error)) => {
                                terminate_code_mode_runner(child, child_pid).await;
                                return DriveOutcome::RunnerUnhealthy(CodeModeExecutionError::with_trace(
                                    ToolError::Sdk { sdk_kind: "server_error".into(), message: format!("failed to confirm Code Mode runner exit: {error}") },
                                    sorted_calls(&state.calls),
                                ));
                            }
                            Err(_) => {
                                terminate_code_mode_runner(child, child_pid).await;
                                // An unconfirmed exit is unhealthy, even before
                                // protocol activity; never replay a live child.
                                return DriveOutcome::RunnerUnhealthy(code_mode_timeout_error(&state.calls));
                            }
                        };
                        drop(tokio::time::timeout_at(deadline, stderr.flush_settle()).await);
                        let diagnostics = tokio::time::timeout_at(deadline, stderr.take_since_and_clear(stderr_start))
                            .await.unwrap_or_default();
                        let diagnostics = labby_runtime::redact::sanitize_error_text(
                            &diagnostics.join("\n"),
                            512,
                        );
                        let message = if !fresh_process || diagnostics.is_empty() {
                            format!("Code Mode runner exited before completion ({status:?})")
                        } else {
                            format!(
                                "Code Mode runner exited before completion ({status:?}): {diagnostics}"
                            )
                        };
                        let error = CodeModeExecutionError::with_trace(
                            ToolError::Sdk {
                                sdk_kind: "server_error".to_string(),
                                message,
                            },
                            sorted_calls(&state.calls),
                        );
                        return if saw_protocol_activity {
                            DriveOutcome::RunnerUnhealthy(error)
                        } else {
                            DriveOutcome::RunnerUnavailableBeforeActivity(error)
                        };
                    };
                    let line = match classify_line_result(line_result) {
                        Ok(line) => line,
                        Err(err) => {
                            terminate_code_mode_runner(child, child_pid).await;
                            return DriveOutcome::RunnerUnhealthy(
                                CodeModeExecutionError::with_trace(err, sorted_calls(&state.calls)),
                            );
                        }
                    };

                    let msg = match serde_json::from_str::<CodeModeRunnerOutput>(&line) {
                        Ok(msg) => msg,
                        Err(err) => {
                            terminate_code_mode_runner(child, child_pid).await;
                            return DriveOutcome::RunnerUnhealthy(
                                CodeModeExecutionError::with_trace(
                                    ToolError::Sdk {
                                        sdk_kind: "internal_error".to_string(),
                                        message: format!(
                                            "Code Mode runner emitted invalid protocol JSON: {err}"
                                        ),
                                    },
                                    sorted_calls(&state.calls),
                                ),
                            );
                        }
                    };
                    // An idle frame only reports that the runner is blocked for a
                    // reply. It is not protocol activity: it must not end the
                    // settlement watch or the pre-activity window.
                    if let CodeModeRunnerOutput::Idle { replies, failed_steps } = msg {
                        for seq in failed_steps {
                            self.progress.step_ended(seq);
                        }
                        stdin.runner_idle(replies);
                        continue;
                    }
                    stdin.runner_busy();
                    // Any new protocol activity ends the post-tool settlement
                    // watch. A fresh watch is armed when the pending call set
                    // becomes empty again.
                    settlement_watch = None;
                    saw_protocol_activity = true;

                    match msg {
                        CodeModeRunnerOutput::ToolCall { seq, id, params, full_result } => {
                            if let Err(error) = handle_tool_call_event(
                                self, seq, id, params, full_result, execution_start, cfg, deadline,
                                clock, &cancellation, &mut pending_tool_calls, stdin, child,
                                child_pid, &mut state,
                            ).await {
                                cancellation.cancel();
                                pending_tool_calls.clear();
                                terminate_code_mode_runner(child, child_pid).await;
                                return DriveOutcome::RunnerUnhealthy(error);
                            }
                            if pending_tool_calls.is_empty() {
                                settlement_watch = Some(SettlementWatch::new(
                                    tokio::time::Instant::now(), deadline,
                                ));
                            }
                        }
                        CodeModeRunnerOutput::ArtifactWrite {
                            seq,
                            path,
                            content,
                            content_type,
                            encoding,
                            stash,
                        } => {
                            if let Err(err) = handle_artifact_write_event(
                                self,
                                seq,
                                CodeModeArtifactWrite {
                                    path,
                                    content,
                                    content_type,
                                    encoding,
                                },
                                stash,
                                stdin,
                                child,
                                child_pid,
                                deadline,
                                cfg,
                                &mut state,
                            )
                            .await
                            {
                                return DriveOutcome::RunnerUnhealthy(err);
                            }
                        }
                        CodeModeRunnerOutput::SnippetResolve { seq, name, input } => {
                            if let Err(err) = handle_snippet_resolve_event(
                                self,
                                seq,
                                name,
                                input,
                                stdin,
                                child,
                                child_pid,
                                deadline,
                                cfg,
                                &mut state,
                            )
                            .await
                            {
                                return DriveOutcome::RunnerUnhealthy(err);
                            }
                        }
                        CodeModeRunnerOutput::StepBegin { seq, name } => {
                            if let Err(err) = handle_step_begin_event(
                                self,
                                seq,
                                name,
                                cfg.execution_id.clone(),
                                stdin,
                                child,
                                child_pid,
                                deadline,
                                &mut state,
                            )
                            .await
                            {
                                return DriveOutcome::RunnerUnhealthy(err);
                            }
                        }
                        CodeModeRunnerOutput::StepResult { seq, value } => {
                            if let Err(err) = handle_step_result_event(
                                self,
                                seq,
                                value,
                                cfg.execution_id.clone(),
                                stdin,
                                child,
                                child_pid,
                                deadline,
                                &mut state,
                            )
                            .await
                            {
                                return DriveOutcome::RunnerUnhealthy(err);
                            }
                        }
                        CodeModeRunnerOutput::Idle { .. } => {}
                        CodeModeRunnerOutput::ProtocolVersion { .. } | CodeModeRunnerOutput::Checked { .. } => {
                            return DriveOutcome::RunnerUnhealthy(ToolError::internal_message("unexpected runner frame during execution").into());
                        }
                        CodeModeRunnerOutput::Done { result, logs, reuse_ready: qualified } => {
                            // A qualified runner must have consumed every reply.
                            if qualified && !pending_tool_calls.is_empty() {
                                terminate_code_mode_runner(child, child_pid).await;
                                return DriveOutcome::RunnerUnhealthy(
                                    CodeModeExecutionError::with_trace(
                                        ToolError::Sdk {
                                            sdk_kind: "internal_error".to_string(),
                                            message:
                                                "Code Mode runner completed with pending tool calls"
                                                    .to_string(),
                                        },
                                        sorted_calls(&state.calls),
                                    ),
                                );
                            }
                            if !pending_tool_calls.is_empty() {
                                cancellation.cancel();
                                pending_tool_calls.clear();
                                state.calls.finish_outstanding();
                            }
                            // Empty host futures do not prove reply consumption.
                            // Preserve caught success, but release only with the
                            // runner's native proof of a clean stdio boundary.
                            if qualified {
                                // The reader acknowledged a clean boundary. Restore the pipe
                                // only after this run's writer has finished all queued bytes.
                                drop(replies);
                                let drained = tokio::time::timeout_at(deadline, &mut writer)
                                    .await
                                    .map_err(|_| code_mode_timeout_error(&state.calls))
                                    .and_then(|joined| {
                                        joined.unwrap_or_else(|err| Err(ToolError::internal_message(
                                            format!("Code Mode runner writer task failed: {err}")
                                        ))).map_err(|err| CodeModeExecutionError::with_trace(err, sorted_calls(&state.calls)))
                                    });
                                match drained {
                                    Ok(pipe) => {
                                        runner.stdin = Some(pipe);
                                        *reuse_ready = true;
                                    }
                                    Err(err) => {
                                        terminate_code_mode_runner(child, child_pid).await;
                                        return DriveOutcome::RunnerUnhealthy(err);
                                    }
                                }
                            }
                            let response = finalize_done(result, logs, &state);
                            // Only the terminal frame identifies the execution owning each log.
                            stderr.clear().await;
                            let all_logs = apply_log_caps(
                                response.logs,
                                cfg.max_log_entries,
                                cfg.max_log_bytes,
                            );
                            let sanitized_logs = all_logs
                                .into_iter()
                                .map(|line| crate::truncate::sanitize_log_text(&line, 4096))
                                .collect();
                            return DriveOutcome::Completed(CodeModeExecutionResponse {
                                logs: sanitized_logs,
                                ..response
                            });
                        }
                        CodeModeRunnerOutput::Error { error } => {
                            // Error does not acknowledge a clean pipe boundary:
                            // another reply may already have reached the parked
                            // runner. Stop host work before any cleanup await;
                            // the lease owner evicts without replaying the run.
                            cancellation.cancel();
                            pending_tool_calls.clear();
                            stderr.clear().await;
                            // The error speaks for the step that failed, and
                            // the run may have done work before it.
                            let mut error = *error;
                            if error.side_effects == crate::CodeModeSideEffectRisk::NoneExpected
                                && !cfg.capability_filter.is_read_only()
                                && state
                                    .calls
                                    .may_have_had_effects(&error, |id| self.is_read_only_tool(id))
                            {
                                error.side_effects = crate::CodeModeSideEffectRisk::Possible;
                            }
                            return DriveOutcome::ExecutionError(
                                CodeModeExecutionError::with_trace(
                                    error,
                                    sorted_calls(&state.calls),
                                ),
                            );
                        }
                    }
                }
                completed = pending_tool_calls.next(),
                    if !pending_tool_calls.is_empty() =>
                {
                    if let Err(err) = handle_completed_tool_call(
                        completed, stdin, child, child_pid, deadline, &mut state,
                    )
                    .await
                    {
                        // Failed to relay a tool result back to the runner (pipe
                        // error or write-deadline expiry) — the runner is killed
                        // on the deadline path; evict so a replacement spawns.
                        cancellation.cancel();
                        pending_tool_calls.clear();
                        terminate_code_mode_runner(child, child_pid).await;
                        return DriveOutcome::RunnerUnhealthy(err);
                    }
                    if pending_tool_calls.is_empty()
                        && (state.calls_enqueued > 0 || state.internal_calls_enqueued > 0)
                    {
                        let now = tokio::time::Instant::now();
                        let watch = SettlementWatch::new(now, deadline);
                        let available_ms = watch
                            .deadline
                            .checked_duration_since(now)
                            .unwrap_or_default()
                            .as_millis();
                        settlement_watch = Some(watch);
                        tracing::debug!(
                            surface = "dispatch",
                            service = "code_mode",
                            action = "codemode.settlement",
                            call_count = state.calls.len(),
                            grace_ms = RUNNER_SETTLEMENT_GRACE.as_millis(),
                            available_ms,
                            grace_limited = watch.grace_limited,
                            "all Code Mode tool calls settled; awaiting runner completion"
                        );
                    }
                }
            }
        }
    }
}
