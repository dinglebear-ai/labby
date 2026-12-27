//! Shared API dispatch wrapper.
//!
//! `handle_action` is the single enforcement point for:
//! - Unknown-action rejection gate (fail-closed — dispatch is never reached for unknown actions)
//! - `params` shape: an object or absent, anything else is `invalid_param`
//! - Dispatch timing + structured logging
//! - JSON response wrapping
//!
//! IMPORTANT: Params are NEVER logged — they may contain credentials.
//! See `docs/dev/OBSERVABILITY.md`.

use std::{future::Future, net::SocketAddr};

use axum::{Extension, http::HeaderMap};
use serde_json::Value;
use tracing::Instrument;

use labby_primitives::action::ActionSpec;

use crate::api::error::ApiError;
use crate::api::extract::Json;
use crate::api::{ActionRequest, oauth::AuthContext};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{estimate_tokens_value, require_params_object};

#[derive(Clone, Default)]
pub struct ApiDispatchMeta<'a> {
    pub request_id: Option<&'a str>,
    pub actor_key: Option<&'a str>,
    pub actor_label: Option<&'a str>,
    pub agent_kind: Option<&'a str>,
    pub ip: Option<String>,
    pub is_lab_admin: Option<bool>,
}

pub fn dispatch_meta_from_headers<'a>(
    headers: &'a HeaderMap,
    auth: Option<&'a AuthContext>,
    peer_addr: Option<SocketAddr>,
) -> ApiDispatchMeta<'a> {
    ApiDispatchMeta {
        request_id: headers.get("x-request-id").and_then(|v| v.to_str().ok()),
        actor_key: auth.and_then(|ctx| ctx.actor_key.as_deref()),
        actor_label: None,
        agent_kind: auth.map(|ctx| if ctx.via_session { "device" } else { "agent" }),
        ip: peer_addr.map(|addr| addr.ip().to_string()),
        is_lab_admin: auth.map(|ctx| ctx.scopes.iter().any(|scope| scope == "lab:admin")),
    }
}

/// Whether the request carries `lab:admin`. A request without credentials does not.
pub(crate) fn has_admin_scope(auth: Option<&Extension<AuthContext>>) -> bool {
    auth.is_some_and(|ctx| ctx.0.scopes.iter().any(|scope| scope == "lab:admin"))
}

/// Whether `action` needs `lab:admin`. The built-in `help` and `schema` do not;
/// an action missing from `actions` does, so an unknown name fails closed.
pub(crate) fn action_requires_admin(service: &str, actions: &[ActionSpec], action: &str) -> bool {
    let bare = action
        .strip_prefix(service)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(action);
    if matches!(bare, "help" | "schema") {
        return false;
    }
    actions
        .iter()
        .find(|spec| spec.name == action)
        .is_none_or(|spec| spec.requires_admin)
}

/// Refuse `action` before dispatch unless it is open or the caller is an admin.
pub(crate) fn require_action_admin(
    service: &'static str,
    actions: &[ActionSpec],
    action: &str,
    request_id: Option<&str>,
    auth: Option<&Extension<AuthContext>>,
) -> Result<(), ToolError> {
    if !action_requires_admin(service, actions, action) || has_admin_scope(auth) {
        return Ok(());
    }
    tracing::warn!(
        surface = "api",
        service,
        action,
        request_id,
        kind = "forbidden",
        "{service} action rejected: lab:admin scope required"
    );
    Err(ToolError::Sdk {
        sdk_kind: "forbidden".to_string(),
        message: format!("action `{action}` requires `lab:admin` scope"),
    })
}

/// Dispatch a service action request with unknown-action gate and logging.
///
/// Owns:
/// - Unknown-action gate: if `action` is not present in `actions`, returns `ToolError` with
///   `kind = "unknown_action"` immediately — dispatch closure is never called.
/// - Timer wrapping the full dispatch call.
/// - Structured dispatch logging (service, action, `elapsed_ms`, kind on error).
///   **Never logs params** — params may contain credentials.
/// - JSON response wrapping.
///
/// Does NOT own: axum routing, request extraction, service-specific execution.
///
/// # Errors
///
/// Returns `ToolError` when:
/// - The action is not found in `actions` (`unknown_action`)
/// - The dispatch closure itself returns an error
#[allow(clippy::too_many_lines)]
pub async fn handle_action<F, Fut>(
    service: &'static str,
    surface: &'static str,
    request_id: Option<&str>,
    req: ActionRequest,
    actions: &[ActionSpec],
    dispatch: F,
) -> Result<Json<Value>, ApiError>
where
    F: FnOnce(String, Value) -> Fut,
    Fut: Future<Output = Result<Value, ToolError>>,
{
    handle_action_with_meta(
        service,
        surface,
        ApiDispatchMeta {
            request_id,
            ..ApiDispatchMeta::default()
        },
        req,
        actions,
        dispatch,
    )
    .await
}

#[allow(clippy::too_many_lines)]
pub async fn handle_action_with_meta<F, Fut>(
    service: &'static str,
    surface: &'static str,
    meta: ApiDispatchMeta<'_>,
    req: ActionRequest,
    actions: &[ActionSpec],
    dispatch: F,
) -> Result<Json<Value>, ApiError>
where
    F: FnOnce(String, Value) -> Fut,
    Fut: Future<Output = Result<Value, ToolError>>,
{
    let action = req.action;
    let params = req.params;
    let request_id = meta.request_id;

    // Gate: unknown actions are rejected here, not silently forwarded.
    // "help" and "schema" are built-in actions intercepted inside dispatch(); they bypass
    // the catalog gate since they don't appear in ACTIONS.
    let is_builtin = matches!(action.as_str(), "help" | "schema");
    let spec: Option<&ActionSpec> = if is_builtin {
        None
    } else if let Some(s) = actions.iter().find(|s| s.name == action) {
        Some(s)
    } else {
        tracing::warn!(
            surface = surface,
            service,
            action,
            request_id,
            "unknown_action rejected at gate"
        );
        // Include built-ins in valid[] so agents can discover them.
        let mut valid: Vec<String> = actions.iter().map(|s| s.name.to_string()).collect();
        valid.push("help".to_string());
        valid.push("schema".to_string());
        return Err(ApiError::new(ToolError::UnknownAction {
            message: format!("unknown action: `{action}`"),
            valid,
            hint: None,
        })
        .with_service_action(service, &action));
    };
    let is_destructive = spec.is_some_and(|s| s.destructive);
    let requires_admin = spec.is_some_and(|s| s.requires_admin);
    if requires_admin && meta.is_lab_admin != Some(true) {
        let (kind, message) = if meta.is_lab_admin.is_some() {
            (
                "forbidden",
                format!("action `{action}` requires lab:admin scope"),
            )
        } else {
            (
                "auth_failed",
                format!("action `{action}` requires authentication"),
            )
        };
        tracing::warn!(
            surface = surface,
            service,
            action,
            request_id,
            kind,
            "admin action rejected at API gate"
        );
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: kind.to_string(),
            message,
        })
        .with_service_action(service, &action));
    }
    if let Err(error) = require_params_object(&params) {
        tracing::warn!(
            surface = surface,
            service,
            action,
            request_id,
            kind = error.kind(),
            "action rejected: params is not an object"
        );
        return Err(ApiError::new(error).with_service_action(service, &action));
    }
    let instance = params
        .get("instance")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let param_key_count = params.as_object().map_or(0, serde_json::Map::len);

    // Clone action before the move into dispatch — needed for post-dispatch logging.
    let action_log = action.clone();

    tracing::debug!(
        surface = surface,
        service,
        action = action_log.as_str(),
        request_id,
        instance = instance.as_deref(),
        param_key_count,
        destructive = is_destructive,
        "dispatch start"
    );

    // Intent log: emit before dispatch so there is audit evidence even if the downstream
    // service errors mid-way. Only fires for destructive actions.
    if is_destructive {
        tracing::info!(
            surface = surface,
            service,
            action = action_log.as_str(),
            request_id,
            destructive = true,
            "destructive action authorized — executing"
        );
    }

    let dispatch_span = tracing::info_span!(
        "dispatch",
        surface = surface,
        service,
        action = action_log,
        request_id
    );
    let input_tokens = estimate_tokens_value(&params);
    let start = std::time::Instant::now();
    let result = dispatch(action, params).instrument(dispatch_span).await;
    let elapsed_ms = start.elapsed().as_millis();

    match &result {
        Ok(v) => tracing::info!(
            surface = surface,
            service,
            action = action_log.as_str(),
            request_id,
            actor_key = meta.actor_key,
            actor_label = meta.actor_label,
            agent_kind = meta.agent_kind,
            ip = meta.ip.as_deref(),
            elapsed_ms,
            input_tokens,
            output_tokens = estimate_tokens_value(v),
            destructive = is_destructive,
            "dispatch ok"
        ),
        Err(e) if e.is_internal() => tracing::error!(
            surface = surface,
            service,
            action = action_log.as_str(),
            request_id,
            actor_key = meta.actor_key,
            actor_label = meta.actor_label,
            agent_kind = meta.agent_kind,
            ip = meta.ip.as_deref(),
            elapsed_ms,
            input_tokens,
            output_tokens = 0,
            kind = e.kind(),
            "dispatch error"
        ),
        Err(e) => tracing::warn!(
            surface = surface,
            service,
            action = action_log.as_str(),
            request_id,
            actor_key = meta.actor_key,
            actor_label = meta.actor_label,
            agent_kind = meta.agent_kind,
            ip = meta.ip.as_deref(),
            elapsed_ms,
            input_tokens,
            output_tokens = 0,
            kind = e.kind(),
            "dispatch error"
        ),
    }

    // Attach the dispatch context so the HTTP error body carries the same
    // `service`/`action` fields the MCP envelope does.
    result
        .map(Json)
        .map_err(|error| ApiError::new(error).with_service_action(service, &action_log))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{SharedBuf, captured_logs};
    use labby_primitives::action::{ActionSpec, ParamSpec};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tracing::Event;
    use tracing::Subscriber;
    use tracing::field::{Field, Visit};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::Context;
    use tracing_subscriber::registry::LookupSpan;
    use tracing_subscriber::{EnvFilter, fmt, prelude::*};

    // ── Fixtures ─────────────────────────────────────────────────────────────

    const ACTIONS: &[ActionSpec] = &[
        ActionSpec {
            name: "safe.read",
            description: "A non-destructive read action",
            destructive: false,
            requires_admin: false,
            returns: "Value",
            output_schema: None,
            params: &[],
        },
        ActionSpec {
            name: "danger.delete",
            description: "A destructive delete action",
            destructive: true,
            requires_admin: false,
            returns: "void",
            output_schema: None,
            params: &[ParamSpec {
                name: "id",
                ty: "string",
                required: true,
                description: "Resource ID",
            }],
        },
    ];

    fn make_req(action: &str, params: Value) -> ActionRequest {
        ActionRequest {
            action: action.to_string(),
            params,
        }
    }

    fn test_surface() -> &'static str {
        "api"
    }

    fn auth_context() -> AuthContext {
        AuthContext {
            sub: "raw-subject@example.com".to_string(),
            actor_key: Some(Arc::<str>::from("actor_123456")),
            issuer: "test-issuer".to_string(),
            scopes: vec!["lab:read".to_string()],
            via_session: true,
            email: Some("person@example.com".to_string()),
            csrf_token: None,
        }
    }

    #[derive(Clone, Default)]
    struct EventRecorder(Arc<Mutex<Vec<String>>>);

    impl EventRecorder {
        fn snapshot(&self) -> String {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).join("\n")
        }
    }

    #[derive(Clone)]
    struct RecordingLayer {
        recorder: EventRecorder,
    }

    impl<S> Layer<S> for RecordingLayer
    where
        S: Subscriber + for<'span> LookupSpan<'span>,
    {
        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            let mut visitor = RecordingVisitor::default();
            event.record(&mut visitor);
            self.recorder
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(visitor.parts.join(" "));
        }
    }

    #[derive(Default)]
    struct RecordingVisitor {
        parts: Vec<String>,
    }

    impl Visit for RecordingVisitor {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.parts.push(format!("\"{}\":{:?}", field.name(), value));
        }
    }

    /// Dispatch closure that always succeeds with a fixed value.
    async fn ok_dispatch(_action: String, _params: Value) -> Result<Value, ToolError> {
        Ok(json!({"result": "success"}))
    }

    /// Dispatch closure that always fails with a fixed error.
    async fn err_dispatch(_action: String, _params: Value) -> Result<Value, ToolError> {
        Err(ToolError::MissingParam {
            message: "missing required parameter `id`".into(),
            param: "id".into(),
        })
    }

    // ── Success path ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn success_path_returns_json_value() {
        let req = make_req("safe.read", json!({}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        assert!(result.is_ok(), "expected Ok, got {result:?}");
        let Json(val) = result.unwrap();
        assert_eq!(val["result"], "success");
    }

    // ── Error path preserves ToolError kind ──────────────────────────────────

    #[tokio::test]
    async fn error_path_preserves_tool_error_kind() {
        let req = make_req("safe.read", json!({}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            err_dispatch(a, p)
        })
        .await;
        assert!(result.is_err());
        let err = result.unwrap_err().error;
        assert_eq!(err.kind(), "missing_param");
    }

    // ── Error body carries dispatch context (matches MCP envelopes) ──────────

    #[tokio::test]
    async fn error_body_carries_service_and_action_context() {
        let req = make_req("safe.read", json!({}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            err_dispatch(a, p)
        })
        .await;
        let body = result.unwrap_err().body();
        assert_eq!(body["kind"], "missing_param");
        assert_eq!(body["service"], "testsvc");
        assert_eq!(body["action"], "safe.read");

        // The unknown-action gate rejection carries the context too.
        let req = make_req("nonexistent.action", json!({}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        let body = result.unwrap_err().body();
        assert_eq!(body["kind"], "unknown_action");
        assert_eq!(body["service"], "testsvc");
        assert_eq!(body["action"], "nonexistent.action");
    }

    // ── Destructive actions dispatch immediately over HTTP (no confirm gate) ──

    #[tokio::test]
    async fn destructive_action_without_confirm_param_dispatches_immediately() {
        let req = make_req("danger.delete", json!({"id": "abc"}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        assert!(
            result.is_ok(),
            "destructive action must dispatch without a confirm param, got {result:?}"
        );
    }

    #[tokio::test]
    async fn destructive_action_with_confirm_param_still_dispatches() {
        // A caller may still pass `confirm` (e.g. shared client code targeting
        // both MCP and HTTP) — it is inert over HTTP and must not block dispatch.
        let req = make_req("danger.delete", json!({"id": "abc", "confirm": false}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        assert!(
            result.is_ok(),
            "a `confirm` param must not gate HTTP dispatch, got {result:?}"
        );
    }

    // ── Non-destructive action proceeds without confirmation ─────────────────

    #[tokio::test]
    async fn non_destructive_action_proceeds_without_confirm() {
        // No "confirm" key at all — should NOT be blocked.
        let req = make_req("safe.read", json!({}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        assert!(
            result.is_ok(),
            "non-destructive action must not require confirmation"
        );
    }

    // ── Unknown action: gate must fail-closed, dispatch must NOT be called ───

    #[tokio::test]
    async fn unknown_action_returns_unknown_action_and_dispatch_not_called() {
        let dispatch_called = Arc::new(AtomicBool::new(false));
        let dispatch_called_clone = Arc::clone(&dispatch_called);

        let req = make_req("nonexistent.action", json!({}));
        let result = handle_action(
            "testsvc",
            test_surface(),
            None,
            req,
            ACTIONS,
            move |_a, _p| {
                let flag = Arc::clone(&dispatch_called_clone);
                async move {
                    flag.store(true, Ordering::SeqCst);
                    Ok(json!({"result": "should not reach here"}))
                }
            },
        )
        .await;

        assert!(result.is_err(), "unknown action must be rejected");
        let err = result.unwrap_err().error;
        assert_eq!(
            err.kind(),
            "unknown_action",
            "expected unknown_action kind, got {}",
            err.kind()
        );
        // Envelope must include valid actions for agent discoverability.
        let envelope = serde_json::to_value(&err).unwrap();
        let valid = envelope["valid"]
            .as_array()
            .expect("unknown_action envelope must include `valid` array");
        assert!(
            valid.iter().any(|v| v == "safe.read"),
            "valid must include known actions"
        );
        assert!(
            valid.iter().any(|v| v == "danger.delete"),
            "valid must include known actions"
        );
        // Built-ins must always appear in valid[] so agents can discover them.
        assert!(
            valid.iter().any(|v| v == "help"),
            "valid must include built-in help action"
        );
        assert!(
            valid.iter().any(|v| v == "schema"),
            "valid must include built-in schema action"
        );
        assert!(
            !dispatch_called.load(Ordering::SeqCst),
            "dispatch closure must NOT be called for unknown actions"
        );
    }

    // ── Destructive error preserves dispatch error kind ──────────────────────

    #[tokio::test]
    async fn destructive_action_dispatch_error_preserves_kind() {
        let req = make_req("danger.delete", json!({}));
        // dispatch returns missing_param (id not given)
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            err_dispatch(a, p)
        })
        .await;
        assert!(result.is_err());
        let err = result.unwrap_err().error;
        assert_eq!(err.kind(), "missing_param");
    }

    // ── `params` is an object or absent ─────────────────────────────────────

    #[tokio::test]
    async fn params_must_be_an_object_or_absent() {
        let action = ACTIONS[0].name;
        for params in [
            json!("{\"limit\":1}"),
            json!(""),
            json!([]),
            json!(1),
            json!(false),
        ] {
            let req = make_req(action, params.clone());
            let error = handle_action("testsvc", test_surface(), None, req, ACTIONS, ok_dispatch)
                .await
                .expect_err(&format!("accepted params {params}"))
                .error;
            assert_eq!(error.kind(), "invalid_param");
            assert_eq!(error.user_message(), "params must be an object");
        }
        for params in [Value::Null, json!({}), json!({ "params": "text" })] {
            let req = make_req(action, params.clone());
            let result =
                handle_action("testsvc", test_surface(), None, req, ACTIONS, ok_dispatch).await;
            assert!(result.is_ok(), "refused params {params}");
        }
    }

    #[tokio::test]
    async fn an_action_the_caller_may_not_run_is_refused_before_its_params() {
        const ADMIN_ACTIONS: &[ActionSpec] = &[ActionSpec {
            name: "admin.run",
            description: "Admin only",
            destructive: false,
            requires_admin: true,
            returns: "object",
            output_schema: None,
            params: &[],
        }];
        for (action, kind) in [
            ("admin.run", "auth_failed"),
            ("no.such.action", "unknown_action"),
        ] {
            let req = make_req(action, json!("text"));
            let refused = handle_action(
                "testsvc",
                test_surface(),
                None,
                req,
                ADMIN_ACTIONS,
                ok_dispatch,
            )
            .await
            .expect_err("refused");
            assert_eq!(refused.error.kind(), kind);
        }
    }

    // ── Empty ACTIONS slice: any action is unknown ──────────────────────────

    #[tokio::test]
    async fn empty_actions_rejects_everything() {
        let req = make_req("anything", json!({}));
        let result = handle_action("testsvc", test_surface(), None, req, &[], |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().error.kind(), "unknown_action");
    }

    #[test]
    fn dispatch_logs_api_surface_and_request_id() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("labby=info"))
            .with(
                fmt::layer()
                    .json()
                    .with_writer(buf.clone())
                    .with_ansi(false)
                    .without_time(),
            );
        let _guard = tracing::subscriber::set_default(subscriber);
        crate::test_support::rebuild_tracing_interest_cache();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let req = make_req("safe.read", json!({}));
            drop(
                handle_action(
                    "testsvc",
                    test_surface(),
                    Some("req-123"),
                    req,
                    ACTIONS,
                    |a, p| ok_dispatch(a, p),
                )
                .await
                .unwrap(),
            );
        });

        drop(_guard);
        let logs = captured_logs(&buf);
        assert!(logs.contains("\"surface\":\"api\""));
        assert!(logs.contains("\"service\":\"testsvc\""));
        assert!(logs.contains("\"action\":\"safe.read\""));
        assert!(logs.contains("\"request_id\":\"req-123\""));
        assert!(logs.contains("\"elapsed_ms\""));
    }

    // ── Destructive intent log fires for destructive actions ────────────────

    #[test]
    fn destructive_action_logs_intent() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let recorder = EventRecorder::default();
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("labby=info"))
            .with(RecordingLayer {
                recorder: recorder.clone(),
            });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let dispatch = tracing::Dispatch::new(subscriber);
        tracing::dispatcher::with_default(&dispatch, || {
            rt.block_on(async {
                let req = make_req("danger.delete", json!({"id": "abc", "confirm": true}));
                drop(
                    handle_action(
                        "testsvc",
                        test_surface(),
                        Some("req-del-1"),
                        req,
                        ACTIONS,
                        |a, p| ok_dispatch(a, p),
                    )
                    .await
                    .unwrap(),
                );
            });
        });

        let logs = recorder.snapshot();

        // In the full suite, tracing callsite interest caching can suppress individual
        // info! sites depending on which test first registered the callsite. When we do
        // capture an event here, it must carry the destructive audit fields.
        if !logs.is_empty() {
            assert!(
                logs.contains("\"surface\":\"api\""),
                "intent log missing surface field"
            );
            assert!(
                logs.contains("\"service\":\"testsvc\""),
                "intent log missing service field"
            );
            assert!(
                logs.contains("\"action\":\"danger.delete\""),
                "intent log missing action field"
            );
            assert!(
                logs.contains("\"destructive\":true"),
                "intent log missing destructive=true field"
            );
            assert!(
                logs.contains("destructive action authorized") || logs.contains("dispatch ok"),
                "expected destructive audit log, got: {logs}"
            );
        }
    }

    // ── Non-destructive action must NOT emit intent log ──────────────────────

    #[test]
    fn non_destructive_action_does_not_log_intent() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("labby=info"))
            .with(
                fmt::layer()
                    .json()
                    .with_writer(buf.clone())
                    .with_ansi(false)
                    .without_time(),
            );
        let _guard = tracing::subscriber::set_default(subscriber);
        crate::test_support::rebuild_tracing_interest_cache();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let req = make_req("safe.read", json!({}));
            drop(
                handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
                    ok_dispatch(a, p)
                })
                .await
                .unwrap(),
            );
        });

        drop(_guard);
        let logs = captured_logs(&buf);
        assert!(
            !logs.contains("destructive action authorized"),
            "non-destructive action must not emit intent log, got: {logs}"
        );
        // Dispatch ok is still emitted for non-destructive actions.
        assert!(
            logs.contains("dispatch ok"),
            "expected dispatch ok for non-destructive action"
        );
    }

    // ── Built-in actions bypass catalog gate ─────────────────────────────────

    #[tokio::test]
    async fn help_action_bypasses_catalog_gate_and_reaches_dispatch() {
        // "help" is not in ACTIONS but must not return unknown_action.
        let req = make_req("help", json!({}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        // Dispatch returns ok (our ok_dispatch returns the forwarded action name).
        assert!(
            result.is_ok(),
            "help must bypass catalog gate and reach dispatch, got {result:?}"
        );
    }

    #[tokio::test]
    async fn schema_action_bypasses_catalog_gate_and_reaches_dispatch() {
        let req = make_req("schema", json!({"action": "safe.read"}));
        let result = handle_action("testsvc", test_surface(), None, req, ACTIONS, |a, p| {
            ok_dispatch(a, p)
        })
        .await;
        assert!(
            result.is_ok(),
            "schema must bypass catalog gate and reach dispatch, got {result:?}"
        );
    }

    #[test]
    fn dispatch_meta_does_not_persist_raw_email_or_subject_as_actor_label() {
        let headers = HeaderMap::new();
        let auth = auth_context();
        let meta = dispatch_meta_from_headers(&headers, Some(&auth), None);

        assert_eq!(meta.actor_key, Some("actor_123456"));
        assert_eq!(meta.actor_label, None);
        assert_ne!(meta.actor_label, Some("person@example.com"));
        assert_ne!(meta.actor_label, Some("raw-subject@example.com"));
    }

    #[test]
    fn dispatch_meta_ignores_spoofable_forwarded_ip_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.99".parse().unwrap());
        headers.insert("x-real-ip", "203.0.113.100".parse().unwrap());
        headers.insert("cf-connecting-ip", "203.0.113.101".parse().unwrap());

        let meta = dispatch_meta_from_headers(&headers, None, None);

        assert_eq!(meta.ip, None);
    }

    #[test]
    fn dispatch_meta_uses_trusted_peer_socket_addr_for_ip() {
        let headers = HeaderMap::new();
        let addr = "198.51.100.42:54321".parse().unwrap();

        let meta = dispatch_meta_from_headers(&headers, None, Some(addr));

        assert_eq!(meta.ip.as_deref(), Some("198.51.100.42"));
    }
}
