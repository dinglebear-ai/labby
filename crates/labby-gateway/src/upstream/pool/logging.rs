//! Upstream request-logging helpers.
//!
//! `UpstreamRequestLog` carries the structured fields documented in
//! `docs/dev/OBSERVABILITY.md` for an upstream tool/resource/prompt RPC, and the
//! `log_upstream_request_{start,finish,error}` helpers emit the canonical events.
//!
//! These items are `pub(super)` because the capability modules
//! (`tools_call`, `resources_read`, `prompts_get`) construct `UpstreamRequestLog`
//! and call the log helpers across the module boundary.

use super::super::types::UpstreamCapability;

pub(super) fn is_capability_unsupported(error: &rmcp::ServiceError) -> bool {
    // The upstream's own JSON-RPC answer decides by its code: `-32601 Method not
    // found` means the upstream simply doesn't implement that capability. Some
    // servers send another code with the standard text, so an answer that opens
    // with that text counts too. One that only mentions the code or the text,
    // for example to say why something behind the upstream failed, is a failure.
    if let rmcp::ServiceError::McpError(data) = error {
        let message = data.message.trim().to_ascii_lowercase();
        return data.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND
            || ["method not found", "method_not_found", "not implemented"]
                .iter()
                .any(|text| message.starts_with(text));
    }
    // Fallback to message matching for transports that surface the same
    // condition without the structured answer.
    let msg = error.to_string();
    msg.contains("Method not found")
        || msg.contains("method_not_found")
        || msg.contains("error: -32601")
        || msg.replace(' ', "").contains("\"code\":-32601")
        || msg.contains("Not implemented")
        || (msg.contains("HTTP 404 Not Found") && msg.contains("Requested MCP method not found"))
}

pub(super) fn capability_name(capability: UpstreamCapability) -> &'static str {
    match capability {
        UpstreamCapability::Tools => "tools",
        UpstreamCapability::Prompts => "prompts",
        UpstreamCapability::Resources => "resources",
        UpstreamCapability::Skills => "skills",
    }
}

#[derive(Clone, Copy)]
pub(super) struct UpstreamRequestLog<'a> {
    pub(super) upstream: &'a str,
    pub(super) capability: &'static str,
    pub(super) operation: &'static str,
    pub(super) subject_scoped: bool,
    pub(super) transport: Option<&'static str>,
    pub(super) item_kind: Option<&'static str>,
    pub(super) item: Option<&'a str>,
}

impl<'a> UpstreamRequestLog<'a> {
    pub(super) fn tools_list(upstream: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "tools",
            operation: "tools.list",
            subject_scoped,
            transport: None,
            item_kind: None,
            item: None,
        }
    }

    pub(super) fn tool(upstream: &'a str, tool: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "tools",
            operation: "tool.call",
            subject_scoped,
            transport: None,
            item_kind: Some("tool"),
            item: Some(tool),
        }
    }

    pub(super) fn resource(upstream: &'a str, resource_uri: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "resources",
            operation: "resource.read",
            subject_scoped,
            transport: None,
            item_kind: Some("resource_uri"),
            item: Some(resource_uri),
        }
    }

    pub(super) fn skills_list(upstream: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "skills",
            operation: "skills.list",
            subject_scoped,
            transport: None,
            item_kind: None,
            item: None,
        }
    }

    /// `skill_uri` must already be redacted by the caller, exactly like
    /// [`Self::resource`] — a skill URI carries the same path-shaped detail.
    pub(super) fn skill(upstream: &'a str, skill_uri: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "skills",
            operation: "skill.get",
            subject_scoped,
            transport: None,
            item_kind: Some("skill_uri"),
            item: Some(skill_uri),
        }
    }

    pub(super) fn resources_list(upstream: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "resources",
            operation: "resources.list",
            subject_scoped,
            transport: None,
            item_kind: None,
            item: None,
        }
    }

    pub(super) fn resource_templates_list(upstream: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "resources",
            operation: "resources.templates.list",
            subject_scoped,
            transport: None,
            item_kind: None,
            item: None,
        }
    }

    pub(super) fn prompts_list(upstream: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "prompts",
            operation: "prompts.list",
            subject_scoped,
            transport: None,
            item_kind: None,
            item: None,
        }
    }

    pub(super) fn prompt(upstream: &'a str, prompt: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "prompts",
            operation: "prompt.get",
            subject_scoped,
            transport: None,
            item_kind: Some("prompt"),
            item: Some(prompt),
        }
    }

    /// A routed task RPC (`tasks/get` / `tasks/update` / `tasks/cancel`).
    /// `operation` is one of `"task.get"`, `"task.update"`, `"task.cancel"`;
    /// `task_id` is the gateway-owned handle (never the upstream-native id, so
    /// logs cannot leak the upstream's task namespace).
    pub(super) fn task(upstream: &'a str, task_id: &'a str, operation: &'static str) -> Self {
        Self {
            upstream,
            capability: "tasks",
            operation,
            subject_scoped: false,
            transport: None,
            item_kind: Some("task"),
            item: Some(task_id),
        }
    }

    pub(super) fn completion(upstream: &'a str, reference: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "completions",
            operation: "completion.complete",
            subject_scoped,
            transport: None,
            item_kind: Some("reference"),
            item: Some(reference),
        }
    }

    pub(super) fn extension(upstream: &'a str, method: &'a str, subject_scoped: bool) -> Self {
        Self {
            upstream,
            capability: "extensions",
            operation: "extension.request",
            subject_scoped,
            transport: None,
            item_kind: Some("method"),
            item: Some(method),
        }
    }

    pub(super) fn with_transport(mut self, transport: &'static str) -> Self {
        self.transport = Some(transport);
        self
    }
}

pub(super) fn log_upstream_capability_skipped(event: UpstreamRequestLog<'_>) {
    tracing::debug!(
        surface = "dispatch",
        service = "upstream.pool",
        action = "upstream.request",
        event = "skipped",
        upstream = %event.upstream,
        capability = event.capability,
        operation = event.operation,
        subject_scoped = event.subject_scoped,
        transport = event.transport,
        kind = "capability_not_advertised",
        "upstream.request.skipped"
    );
}

/// DEBUG: the matching finish, error, or cancelled event carries the same
/// identity plus the outcome, and the usage store keeps every call. Logging
/// the start at INFO doubled the file log for no extra signal.
pub(super) fn log_upstream_request_start(event: UpstreamRequestLog<'_>) {
    tracing::debug!(
        surface = "dispatch",
        service = "upstream.pool",
        action = "upstream.request",
        event = "start",
        upstream = %event.upstream,
        capability = event.capability,
        operation = event.operation,
        subject_scoped = event.subject_scoped,
        transport = event.transport,
        item_kind = event.item_kind,
        item = event.item,
        "upstream.request.start"
    );
}

/// Catalog sweeps (`tools.list`, `resources.list`, ...) repeat on every
/// connect, reload and list-changed for every upstream. They are routine
/// background traffic, so their successful finish is DEBUG; failures still
/// warn through [`log_upstream_request_error`].
fn is_catalog_sweep(operation: &str) -> bool {
    operation.ends_with(".list")
}

macro_rules! upstream_request_finish {
    ($level:ident, $event:expr, $elapsed_ms:expr, $response_bytes:expr) => {
        tracing::$level!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.request",
            event = "finish",
            upstream = %$event.upstream,
            capability = $event.capability,
            operation = $event.operation,
            subject_scoped = $event.subject_scoped,
            transport = $event.transport,
            item_kind = $event.item_kind,
            item = $event.item,
            elapsed_ms = $elapsed_ms,
            response_bytes = $response_bytes,
            "upstream.request.finish"
        )
    };
}

pub(super) fn log_upstream_request_finish(
    event: UpstreamRequestLog<'_>,
    elapsed_ms: u128,
    response_bytes: Option<usize>,
) {
    if is_catalog_sweep(event.operation) {
        upstream_request_finish!(debug, event, elapsed_ms, response_bytes);
    } else {
        upstream_request_finish!(info, event, elapsed_ms, response_bytes);
    }
}

/// A caller withdrew before the upstream answered.
///
/// Deliberately INFO with `event = "cancelled"`, not the WARN
/// `event = "error"` used by [`log_upstream_request_error`]. Client
/// disconnects are routine, and upstream *error rate* is the primary
/// is-my-gateway-sick signal — burying a healthy gateway's dashboard under
/// routine disconnects would degrade the one metric operators watch.
pub(super) fn log_upstream_request_cancelled(
    event: UpstreamRequestLog<'_>,
    elapsed_ms: u128,
    kind: &'static str,
) {
    tracing::info!(
        surface = "dispatch",
        service = "upstream.pool",
        action = "upstream.request",
        event = "cancelled",
        upstream = %event.upstream,
        capability = event.capability,
        operation = event.operation,
        subject_scoped = event.subject_scoped,
        transport = event.transport,
        item_kind = event.item_kind,
        item = event.item,
        elapsed_ms,
        kind,
        "upstream.request.cancelled"
    );
}

pub(super) fn log_upstream_request_error(
    event: UpstreamRequestLog<'_>,
    elapsed_ms: u128,
    kind: &'static str,
    error: Option<&dyn std::fmt::Display>,
    response_bytes: Option<usize>,
    max_bytes: Option<usize>,
) {
    let error = error.map(|error| {
        labby_runtime::agent_error::sanitize_error_text(
            &error.to_string(),
            super::capability_call::UPSTREAM_ERROR_MESSAGE_CAP_CHARS,
        )
    });
    tracing::warn!(
        surface = "dispatch",
        service = "upstream.pool",
        action = "upstream.request",
        event = "error",
        upstream = %event.upstream,
        capability = event.capability,
        operation = event.operation,
        subject_scoped = event.subject_scoped,
        transport = event.transport,
        item_kind = event.item_kind,
        item = event.item,
        elapsed_ms,
        kind,
        error = error.as_deref().map(tracing::field::display),
        response_bytes,
        max_bytes,
        "upstream.request.error"
    );
}

#[cfg(test)]
#[path = "logging_unsupported_tests.rs"]
mod unsupported_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use labby_primitives::trace::{LabbyTraceCorrelation, TraceContext};
    use rmcp::transport::DynamicTransportError;
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn request_error_logs_redact_short_credentials() {
        let _lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(buf.clone())
                .with_ansi(false)
                .without_time(),
        );
        let guard = tracing::subscriber::set_default(subscriber);
        log_upstream_request_error(
            UpstreamRequestLog::tool("up", "ping", false),
            1,
            "upstream_error",
            Some(&"Authorization: Bearer secret-token-for-regression"),
            None,
            None,
        );
        drop(guard);
        let logs = crate::test_support::captured_logs(&buf);
        assert!(logs.contains("upstream.request.error"));
        assert!(!logs.contains("secret-token-for-regression"));
    }

    #[test]
    fn default_file_level_keeps_call_finishes_and_drops_starts_and_sweeps() {
        let _lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(buf.clone())
                .with_ansi(false)
                .without_time()
                .with_filter(tracing_subscriber::filter::LevelFilter::INFO),
        );
        let guard = tracing::subscriber::set_default(subscriber);
        log_upstream_request_start(UpstreamRequestLog::tool("up", "fixture_tool", false));
        log_upstream_request_finish(
            UpstreamRequestLog::tool("up", "fixture_tool", false),
            5,
            Some(10),
        );
        log_upstream_request_start(UpstreamRequestLog::resources_list("sweep", false));
        log_upstream_request_finish(UpstreamRequestLog::resources_list("sweep", false), 5, None);
        log_upstream_request_finish(UpstreamRequestLog::tools_list("sweep", false), 5, None);
        drop(guard);
        let logs = crate::test_support::captured_logs(&buf);
        assert!(!logs.contains("upstream.request.start"), "{logs}");
        assert!(logs.contains("upstream.request.finish"), "{logs}");
        assert!(logs.contains("fixture_tool"), "{logs}");
        assert!(
            !logs.contains("\"sweep\""),
            "catalog sweeps stay at DEBUG: {logs}"
        );
    }

    #[test]
    fn google_http_404_method_not_found_is_capability_unsupported() {
        let transport_error = DynamicTransportError::from_parts(
            "test",
            std::any::TypeId::of::<()>(),
            Box::new(std::io::Error::other(
                "unexpected server response: HTTP 404 Not Found: <html><p>The requested URL <code>/mcp/v1</code> was not found on this server. Requested MCP method not found.</p></html>",
            )),
        );
        let error = rmcp::ServiceError::TransportSend(transport_error);

        assert!(is_capability_unsupported(&error));
    }

    /// O-L3: `request_id` propagates through the OAuth subject-scoped reconnect
    /// fan-out.  Every log event emitted during a subject-scoped call — including
    /// the `upstream_connect_error` emitted when `acquire_or_connect_subject` fails
    /// — must carry the `request_id` inherited from the outer dispatch span.
    ///
    /// We simulate the fan-out by entering a dispatch span with a `request_id`
    /// field and then calling `log_upstream_request_start` followed by
    /// `log_upstream_request_error` with `kind = "upstream_connect_error"`, which
    /// is exactly the sequence emitted by `subject_scoped_call_tool` when the OAuth
    /// connect step fails.  If `request_id` is present in all three events the
    /// span-context threading is correct.
    #[test]
    fn request_id_propagates_through_subject_scoped_reconnect_fan_out() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::EnvFilter::new("labby_gateway=info"))
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_current_span(true)
                    .with_writer(buf.clone())
                    .with_ansi(false)
                    .without_time(),
            );
        let _guard = tracing::subscriber::set_default(subscriber);

        // Simulate the outer dispatch span that carries the request_id — this is
        // created by the MCP/HTTP surface before calling into the pool.
        let dispatch_span = tracing::info_span!(
            "dispatch",
            surface = "mcp",
            service = "gateway",
            action = "tools/call",
            request_id = "req-oauth-fan-out-456"
        );
        let _entered = dispatch_span.enter();

        // First hop: start event (subject_scoped = true, transport = "http").
        let event =
            UpstreamRequestLog::tool("oauth-upstream", "my_tool", true).with_transport("http");
        log_upstream_request_start(event);

        // Second hop: the connect error path — simulates `acquire_or_connect_subject`
        // failing and the caller emitting "upstream_connect_error".
        log_upstream_request_error(
            event,
            5,
            "upstream_connect_error",
            Some(&"OAuth token exchange failed"),
            None,
            None,
        );

        // Third hop: a normal error on a different subject (different fan-out branch).
        let event2 =
            UpstreamRequestLog::tool("oauth-upstream", "my_tool", true).with_transport("http");
        log_upstream_request_error(event2, 12, "timeout", None, None, None);

        drop(_entered);
        drop(_guard);

        let logs = crate::test_support::captured_logs(&buf);

        // Every log line must carry request_id from the outer span.
        let lines: Vec<&str> = logs.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(
            !lines.is_empty(),
            "expected at least one log line, got none"
        );
        for line in &lines {
            assert!(
                line.contains("\"request_id\":\"req-oauth-fan-out-456\""),
                "request_id missing from log line:\n{line}"
            );
            assert!(
                line.contains("\"subject_scoped\":true"),
                "subject_scoped field missing from log line:\n{line}"
            );
        }

        // The connect error hop must carry "upstream_connect_error" kind.
        assert!(
            logs.contains("\"kind\":\"upstream_connect_error\""),
            "upstream_connect_error kind not found in logs:\n{logs}"
        );
        // The timeout hop must carry "timeout" kind.
        assert!(
            logs.contains("\"kind\":\"timeout\""),
            "timeout kind not found in logs:\n{logs}"
        );
    }

    #[test]
    fn upstream_logs_inherit_trace_span_and_code_mode_correlation() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::EnvFilter::new("labby_gateway=info"))
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_current_span(true)
                    .with_writer(buf.clone())
                    .with_ansi(false)
                    .without_time(),
            );
        let _guard = tracing::subscriber::set_default(subscriber);

        let trace = TraceContext::fresh(1).expect("trace context");
        let correlation = LabbyTraceCorrelation::new("exec_trace_log", 6).expect("correlation");
        let trace_id = trace.trace_id().to_hex();
        let span_id = trace.span_id().to_hex();
        futures::executor::block_on(crate::trace_context::instrument_outbound_future(
            async {
                let event = UpstreamRequestLog::tool("github", "search_repos", false);
                log_upstream_request_start(event);
                log_upstream_request_finish(event, 2, Some(64));
            },
            Some(&trace),
            Some(&correlation),
        ));

        drop(_guard);
        let logs = crate::test_support::captured_logs(&buf);
        for expected in [
            format!(r#""trace_id":"{trace_id}""#),
            format!(r#""span_id":"{span_id}""#),
            r#""execution_id":"exec_trace_log""#.to_string(),
            r#""call_ordinal":6"#.to_string(),
        ] {
            assert!(
                logs.contains(&expected),
                "missing trace correlation field `{expected}` in:
{logs}"
            );
        }
        assert!(
            !logs.contains("baggage"),
            "opaque baggage must never be flattened into upstream structured logs"
        );
    }

    #[test]
    fn upstream_request_log_helpers_emit_documented_fields_and_inherit_request_id() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::EnvFilter::new("labby_gateway=debug"))
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_current_span(true)
                    .with_writer(buf.clone())
                    .with_ansi(false)
                    .without_time(),
            );
        let _guard = tracing::subscriber::set_default(subscriber);

        let span = tracing::info_span!(
            "dispatch",
            surface = "api",
            service = "gateway",
            action = "call_tool",
            request_id = "req-123"
        );
        let _entered = span.enter();

        let event = UpstreamRequestLog::tool("github", "search_repos", false);
        log_upstream_request_start(event);
        log_upstream_request_finish(event, 7, Some(128));
        log_upstream_request_error(event, 9, "upstream_error", Some(&"boom"), None, None);
        log_upstream_capability_skipped(UpstreamRequestLog::resources_list("github", true));

        drop(_entered);
        drop(_guard);

        let logs = crate::test_support::captured_logs(&buf);
        for expected in [
            "\"request_id\":\"req-123\"",
            "\"surface\":\"dispatch\"",
            "\"service\":\"upstream.pool\"",
            "\"action\":\"upstream.request\"",
            "\"upstream\":\"github\"",
            "\"capability\":\"tools\"",
            "\"operation\":\"tool.call\"",
            "\"event\":\"start\"",
            "\"event\":\"finish\"",
            "\"event\":\"error\"",
            "\"event\":\"skipped\"",
            "\"operation\":\"resources.list\"",
            "\"kind\":\"capability_not_advertised\"",
            "\"elapsed_ms\":\"7\"",
            "\"elapsed_ms\":\"9\"",
            "\"kind\":\"upstream_error\"",
        ] {
            assert!(
                logs.contains(expected),
                "missing upstream request log field `{expected}` in:\n{logs}"
            );
        }
    }
}
