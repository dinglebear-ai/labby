use super::*;

impl<H: CodeModeHost> CodeModeBroker<'_, H> {
    /// Spawn the runner subprocess, send the code, and drive the
    /// tool-call/artifact/completion protocol loop until the runner exits
    /// or the wall-clock deadline fires.
    ///
    /// The runtime params are packed into [`RunnerConfig`] and the loop arms
    /// are delegated to named helpers. Timeout and killpg invariants are
    /// preserved exactly.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_in_runner(
        &self,
        code_to_run: String,
        proxy: String,
        timeout: Duration,
        caller: CodeModeCaller,
        surface: CodeModeSurface,
        max_log_entries: usize,
        max_log_bytes: usize,
        trace_params: bool,
        capability_filter: ToolScope,
        snippet_max_bytes: usize,
        execution_id: Option<Arc<str>>,
        trace_context: Option<Arc<TraceContext>>,
        artifact_run_id: String,
    ) -> Result<CodeModeExecutionResponse, CodeModeExecutionError> {
        // Read the openapi registry/client from the host at the config-build site
        // (per the plan's I4 fix — do NOT thread them down the positional arg
        // list). Host-less runs (some tests) get an empty registry + a hardened
        // client; the openapi shim is only ever emitted on the host path anyway.
        let (openapi_registry, openapi_http_client) = match self.host {
            Some(host) => (host.openapi_registry(), host.openapi_http_client()),
            None => (
                // Host-less runs have an empty registry, so this client is never
                // used to dispatch (`registry.operation` errors before any HTTP).
                // Prefer the hardened build; on the catastrophic TLS-init failure
                // that makes it fail, log and fall back to a default client — the
                // fallback is never sent, and `reqwest::Client::new()` would abort
                // on the same condition anyway, so this only adds a WARN trace.
                labby_openapi::OpenApiRegistry::default(),
                labby_openapi::http::build_dispatch_client().unwrap_or_else(|_| {
                    tracing::warn!(
                        service = "openapi",
                        "hardened dispatch client build failed on host-less run; using default (unused) client"
                    );
                    reqwest::Client::new()
                }),
            ),
        };
        let cfg = RunnerConfig {
            code_to_run,
            proxy,
            timeout,
            caller,
            surface,
            max_log_entries,
            max_log_bytes,
            trace_params,
            capability_filter,
            snippet_max_bytes: snippet_max_bytes.min(MAX_SNIPPET_RESOLVED_BYTES_PER_RUN),
            execution_id,
            trace_context,
            artifact_run_id,
            openapi_registry,
            openapi_http_client,
            #[cfg(test)]
            test_artifact_store: Arc::new(tempfile::tempdir().map_err(|error| ToolError::Sdk {
                sdk_kind: "internal_error".into(),
                message: format!("cannot create test artifact store: {error}"),
            })?),
        };
        self.run_in_runner_with_config(cfg).await
    }

    pub(super) async fn run_in_runner_with_config(
        &self,
        cfg: RunnerConfig,
    ) -> Result<CodeModeExecutionResponse, CodeModeExecutionError> {
        // One end-to-end budget covers pool/semaphore admission, runner spawn,
        // the initial Start write, and the complete protocol execution.
        let deadline = tokio::time::Instant::now() + cfg.timeout;
        // Acquire a runner. With a host, use the shared warm pool (Perf H1): a
        // pooled runner amortizes the fork/startup cost across executions while
        // still building a fresh `js::Runtime` per `Start` (runner-side), so JS
        // state isolation holds. Without a host (some tests / standalone paths),
        // spawn a one-shot runner directly.
        match self.host {
            Some(host) => self.run_via_pool(host.runner_pool(), cfg, deadline).await,
            None => self.run_standalone(cfg, deadline).await,
        }
    }

    /// Run one execution against a runner checked out from the shared pool.
    ///
    /// `Done` with native clean-boundary proof returns the runner to the pool;
    /// false/missing proof preserves success but evicts without replay. A Done
    /// that claims a clean boundary while host calls remain is a protocol error. A runner-reported `Error`
    /// preserves the error and trace but evicts: late replies or terminal frames
    /// can outlive the failed JS runtime. Crashes, timeouts and protocol faults
    /// also evict; only confirmed pre-protocol exit permits one fresh retry.
    pub(super) async fn run_via_pool(
        &self,
        pool: &RunnerPool,
        cfg: RunnerConfig,
        deadline: tokio::time::Instant,
    ) -> Result<CodeModeExecutionResponse, CodeModeExecutionError> {
        let first = cfg.caller.goes_first();
        let lease = pool
            .checkout_for(cfg.caller.subject(), first, deadline)
            .await?;
        // On the heap: calls nest on top of it, down to connecting an upstream.
        let run = Box::pin(self.run_on_lease(pool, lease, cfg, deadline));
        let run = crate::pool::holding_runner(run);
        crate::pool::going_first(first, run).await
    }

    async fn run_on_lease(
        &self,
        pool: &RunnerPool,
        mut lease: RunnerLease,
        cfg: RunnerConfig,
        deadline: tokio::time::Instant,
    ) -> Result<CodeModeExecutionResponse, CodeModeExecutionError> {
        // Pauses for human input extend the run, so cleanup after the drive is
        // bounded by the clock rather than the admission-time deadline.
        let clock = RunClock::new(deadline);
        let outcome = self
            .drive_runner_on_clock(lease.runner_mut(), &cfg, &clock)
            .await;
        let deadline = clock.deadline();
        match outcome {
            DriveOutcome::Completed(response) => {
                drop(tokio::time::timeout_at(deadline, pool.finish_response_lease(lease)).await);
                Ok(response)
            }
            DriveOutcome::ExecutionError(err) => {
                // Fresh JS state does not flush old protocol frames. Never
                // release or replay a runner-reported failed execution.
                drop(tokio::time::timeout_at(deadline, pool.finish_response_lease(lease)).await);
                Err(err)
            }
            DriveOutcome::RunnerUnavailableBeforeActivity(err) => {
                // A pooled runner can die while idle. Because it emitted no valid
                // protocol event for this execution, no host-visible side effect
                // crossed the sandbox boundary and one replay is safe.
                tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "pool.retry_fresh",
                    kind = err.kind(),
                    error = %err,
                    "Code Mode runner died before protocol activity; retrying once on a fresh runner"
                );

                let mut retry = lease;
                pool.replace_for_retry(&mut retry, deadline).await?;
                let retry_outcome = self.drive_runner(retry.runner_mut(), &cfg, deadline).await;
                match retry_outcome {
                    DriveOutcome::Completed(response) => {
                        drop(
                            tokio::time::timeout_at(deadline, pool.finish_response_lease(retry))
                                .await,
                        );
                        Ok(response)
                    }
                    DriveOutcome::ExecutionError(err) => {
                        drop(
                            tokio::time::timeout_at(deadline, pool.finish_response_lease(retry))
                                .await,
                        );
                        Err(err)
                    }
                    DriveOutcome::RunnerUnavailableBeforeActivity(err)
                    | DriveOutcome::RunnerUnhealthy(err) => {
                        drop(
                            tokio::time::timeout_at(deadline, pool.finish_response_lease(retry))
                                .await,
                        );
                        Err(err)
                    }
                }
            }
            DriveOutcome::RunnerUnhealthy(err) => {
                // Crash / timeout / protocol fault after activity: discard the
                // runner without replaying the execution, bounded by the remaining deadline.
                drop(tokio::time::timeout_at(deadline, pool.finish_response_lease(lease)).await);
                Err(err)
            }
        }
    }

    /// Run one execution against a freshly-spawned one-shot runner (no pool).
    async fn run_standalone(
        &self,
        cfg: RunnerConfig,
        deadline: tokio::time::Instant,
    ) -> Result<CodeModeExecutionResponse, CodeModeExecutionError> {
        let (spawn, microsandbox) = crate::runner_backend::resolve_runner_spawn()?;
        let mut runner =
            crate::pool::spawn_before_deadline(&spawn, microsandbox.as_ref(), deadline).await?;
        let clock = RunClock::new(deadline);
        let outcome = self.drive_runner_on_clock(&mut runner, &cfg, &clock).await;
        let deadline = clock.deadline();
        let result = match outcome {
            DriveOutcome::Completed(response) => Ok(response),
            DriveOutcome::ExecutionError(err)
            | DriveOutcome::RunnerUnavailableBeforeActivity(err)
            | DriveOutcome::RunnerUnhealthy(err) => Err(err),
        };
        drop(tokio::time::timeout_at(deadline, runner.shutdown()).await);
        result
    }
}
