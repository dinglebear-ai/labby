//! Model-actionable errors for MCP resource reads.

use labby_runtime::agent_error::{AgentErrorContext, AgentErrorOrigin, AgentSideEffectRisk};
use rmcp::ErrorData;
#[cfg(feature = "gateway")]
use rmcp::model::ErrorCode;
#[cfg(feature = "gateway")]
use serde_json::Value;
use serde_json::json;

use crate::mcp::agent_error::{
    internal as internal_agent_error, invalid_params as invalid_params_agent_error,
    protocol_error_data, resource_not_found as resource_not_found_agent_error,
};

/// Labby-namespaced `data` key marking a resource-not-found error that Labby
/// passed through from an upstream.
///
/// Sessions on 2026-07-28 or later see not-found as `-32602` (rmcp shapes the
/// code by the session's protocol version), which on its own is
/// indistinguishable from any other invalid-params error. The marker lets a
/// later hop — the stdio bridge in front of the daemon — recognise the error
/// and reshape it for its own client's version.
#[cfg(feature = "gateway")]
pub(crate) const RESOURCE_NOT_FOUND_DATA_KEY: &str = "ai.dinglebear.labby/resource_not_found";

/// Whether an error returned for `resources/read` means "no such resource".
///
/// `-32002` is the legacy code. On 2026-07-28 sessions not-found is `-32602`
/// (rmcp re-codes a server's `-32002` to it, keeping message and data), so
/// `-32602` counts when it carries Labby's marker, Labby's own not-found
/// envelope (`kind` `not_found` / `app_disabled`), or a message that says
/// "not found". Only call this for a `resources/read` answer.
#[must_use]
#[cfg(feature = "gateway")]
pub(crate) fn is_resource_not_found(error: &ErrorData) -> bool {
    if error.code == ErrorCode::RESOURCE_NOT_FOUND {
        return true;
    }
    if error.code != ErrorCode::INVALID_PARAMS {
        return false;
    }
    if error.message.to_ascii_lowercase().contains("not found") {
        return true;
    }
    let Some(Value::Object(data)) = error.data.as_ref() else {
        return false;
    };
    data.get(RESOURCE_NOT_FOUND_DATA_KEY)
        .and_then(Value::as_bool)
        == Some(true)
        || matches!(
            data.get("kind").and_then(Value::as_str),
            Some("not_found" | "app_disabled")
        )
}

/// Re-express a recognised not-found error as `-32002`, keeping its message
/// and data, so rmcp gives each downstream session the code its protocol
/// version expects (`-32602` on 2026-07-28+, `-32002` before). Labby adds
/// only [`RESOURCE_NOT_FOUND_DATA_KEY`] inside an object (or absent) `data`.
#[must_use]
#[cfg(feature = "gateway")]
pub(crate) fn as_resource_not_found(mut error: ErrorData) -> ErrorData {
    error.code = ErrorCode::RESOURCE_NOT_FOUND;
    match error.data.as_mut() {
        Some(Value::Object(data)) => {
            data.insert(RESOURCE_NOT_FOUND_DATA_KEY.to_string(), Value::Bool(true));
        }
        None => {
            error.data = Some(json!({ RESOURCE_NOT_FOUND_DATA_KEY: true }));
        }
        Some(_) => {}
    }
    error
}

fn context(uri: &str) -> AgentErrorContext {
    let mut context = AgentErrorContext::for_service_action("labby", "read_resource");
    context.resource = Some(uri.to_string());
    context
}

#[must_use]
pub(crate) fn unknown(uri: &str, ui: bool) -> ErrorData {
    let context = context(uri);
    let label = if ui {
        "unknown UI resource"
    } else {
        "unknown resource"
    };
    resource_not_found_agent_error(
        format!("{label}: {uri}. Call resources/list and retry with an advertised URI."),
        None,
        &context,
    )
}

#[must_use]
pub(crate) fn app_disabled(uri: &str, app: &str) -> ErrorData {
    let mut context = context(uri);
    context.origin = Some(AgentErrorOrigin::Policy);
    context.side_effects = Some(AgentSideEffectRisk::NoneExpected);
    let message = format!(
        "MCP App `{app}` is disabled; resource `{uri}` is intentionally unavailable. Discard cached app metadata and refresh tools/list and resources/list before retrying."
    );
    let extra = json!({
        "app": app,
        "disabled": true,
        "stale_client_binding": true
    });
    ErrorData::resource_not_found(
        message.clone(),
        Some(protocol_error_data(
            "app_disabled",
            &message,
            Some(&extra),
            &context,
        )),
    )
}

#[must_use]
pub(crate) fn forbidden(uri: &str, message: &str, required_scopes: &[&str]) -> ErrorData {
    let mut context = context(uri);
    context.origin = Some(AgentErrorOrigin::Policy);
    context.side_effects = Some(AgentSideEffectRisk::NoneExpected);
    let extra = json!({ "required_scopes": required_scopes });
    invalid_params_agent_error("forbidden", message, Some(&extra), &context)
}

#[must_use]
pub(crate) fn route_scope(uri: &str, service: &str, message: &str) -> ErrorData {
    let mut context = context(uri);
    context.origin = Some(AgentErrorOrigin::Policy);
    context.side_effects = Some(AgentSideEffectRisk::NoneExpected);
    // `denied_service`, not `service`: the context's `service` field is
    // "labby" (the surface that denied the read); this key names the service
    // the caller asked for.
    let extra = json!({ "denied_service": service });
    invalid_params_agent_error("route_scope_denied", message, Some(&extra), &context)
}

#[must_use]
pub(crate) fn render(uri: &str, message: impl Into<String>) -> ErrorData {
    let message = message.into();
    let mut context = context(uri);
    context.cause = Some(labby_runtime::agent_error::sanitize_error_text(
        &message, 4096,
    ));
    internal_agent_error(
        "internal_error",
        format!("Failed to render resource `{uri}`."),
        None,
        &context,
    )
}

/// A read failure reported under its own stable kind.
///
/// Gateway cancellation, timeout, queue saturation and response-size failures
/// carry distinct recovery advice (docs/dev/ERRORS.md). The typed classifier
/// selects the kind; this renderer never includes upstream-authored detail.
#[must_use]
#[cfg(feature = "gateway")]
pub(crate) fn fetch_classified(uri: &str, kind: &str, summary: &str) -> ErrorData {
    let context = context(uri);
    internal_agent_error(kind, format!("Resource `{uri}` {summary}."), None, &context)
}

/// Map the gateway-owned failure variant without inspecting upstream-authored text.
#[must_use]
#[cfg(feature = "gateway")]
pub(crate) fn classify_fetch_failure(
    error: &crate::dispatch::upstream::pool::CapabilityCallError,
) -> (&'static str, std::borrow::Cow<'static, str>) {
    use crate::dispatch::upstream::pool::CapabilityCallError;
    let (kind, summary) = match error {
        CapabilityCallError::ResponseTooLarge { .. } => {
            ("response_too_large", "response exceeded the gateway cap")
        }
        CapabilityCallError::QueueSaturated { .. } => (
            "queue_saturated",
            "could not be admitted to the gateway queue",
        ),
        // The gateway's own message: it names the wait.
        CapabilityCallError::RateLimited { message } => {
            return ("rate_limited", format!("was not read: {message}").into());
        }
        CapabilityCallError::SignInRequired { .. } => (
            "oauth_needs_reauth",
            "was not read: its server needs a new sign-in. Call one of that server's tools to get the sign-in link or the steps, then try this again",
        ),
        CapabilityCallError::Timeout { .. } => ("timeout", "read timed out"),
        CapabilityCallError::Cancelled { .. } => ("cancelled", "read was cancelled"),
        CapabilityCallError::NotExposed { .. } => ("not_found", "is unavailable"),
        CapabilityCallError::Mcp { data, .. } if is_resource_not_found(data) => {
            ("not_found", "is unavailable")
        }
        _ => ("upstream_error", "could not be fetched"),
    };
    (kind, summary.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_resource_points_to_discovery() {
        let error = unknown("lab://missing", false);
        let data = error.data.expect("agent error data");
        assert_eq!(data["resource"], "lab://missing");
        assert_eq!(data["recovery"]["action"], "rediscover");
        assert!(error.message.contains("resources/list"));
    }

    #[test]
    fn app_disabled_resource_rejects_stale_binding_with_rediscovery_guidance() {
        let error = app_disabled("ui://lab/settings/editor", "settings");
        let data = error.data.expect("agent error data");
        assert_eq!(data["kind"], "app_disabled");
        assert_eq!(data["origin"], "policy");
        assert_eq!(data["side_effects"], "none_expected");
        assert_eq!(data["app"], "settings");
        assert_eq!(data["disabled"], true);
        assert_eq!(data["stale_client_binding"], true);
        assert_eq!(data["recovery"]["action"], "rediscover");
        assert_eq!(data["recovery"]["same_arguments"], "never");
        assert!(error.message.contains("tools/list"));
        assert!(error.message.contains("resources/list"));
    }

    #[test]
    fn route_scope_denial_names_denied_service_without_colliding() {
        let error = route_scope("lab://gateway/actions", "gateway", "not exposed");
        let data = error.data.expect("agent error data");
        // The context service (the denying surface) stays "labby"; the
        // requested service rides in `denied_service`.
        assert_eq!(data["service"], "labby");
        assert_eq!(data["denied_service"], "gateway");
        assert_eq!(data["origin"], "policy");
        assert_eq!(data["side_effects"], "none_expected");
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn not_found_is_recognised_in_both_protocol_shapes() {
        // Legacy code.
        assert!(is_resource_not_found(&ErrorData::resource_not_found(
            "gone", None
        )));
        // 2026-07-28 spec shape, and a re-coded `-32002` with no data.
        assert!(is_resource_not_found(&ErrorData::invalid_params(
            "Resource not found",
            Some(json!({"uri": "file:///missing.txt"}))
        )));
        assert!(is_resource_not_found(&ErrorData::invalid_params(
            "fixture resource not found",
            None
        )));
        // Labby's own envelope after rmcp shaped it for a modern session.
        let mut own = unknown("lab://missing", false);
        own.code = ErrorCode::INVALID_PARAMS;
        assert!(is_resource_not_found(&own));
        // A passthrough Labby marked.
        let mut marked = as_resource_not_found(ErrorData::invalid_params("nope", None));
        marked.code = ErrorCode::INVALID_PARAMS;
        assert!(is_resource_not_found(&marked));
        // Ordinary invalid params is not not-found.
        assert!(!is_resource_not_found(&ErrorData::invalid_params(
            "bad cursor",
            Some(json!({"uri": "file:///x"}))
        )));
        assert!(!is_resource_not_found(&ErrorData::internal_error(
            "Resource not found",
            Some(json!({"uri": "file:///x"}))
        )));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn not_found_conversion_keeps_message_and_data_and_adds_only_labby_marker() {
        let upstream = ErrorData::invalid_params(
            "Resource not found",
            Some(json!({"uri": "file:///missing.txt", "vendor": {"trace": "t-1"}})),
        );
        let converted = as_resource_not_found(upstream.clone());
        assert_eq!(converted.code, ErrorCode::RESOURCE_NOT_FOUND);
        assert_eq!(converted.message, upstream.message);
        let data = converted.data.expect("data kept");
        assert_eq!(data["uri"], "file:///missing.txt");
        assert_eq!(data["vendor"]["trace"], "t-1");
        assert_eq!(data[RESOURCE_NOT_FOUND_DATA_KEY], true);
        assert_eq!(data.as_object().unwrap().len(), 3);

        // Non-object data is left exactly as the upstream sent it.
        let scalar =
            as_resource_not_found(ErrorData::resource_not_found("gone", Some(json!("opaque"))));
        assert_eq!(scalar.data, Some(json!("opaque")));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn fetch_failure_classification_uses_variants_and_redacts_upstream_detail() {
        use crate::dispatch::upstream::pool::CapabilityCallError;
        for message in ["cancelled", "timed out", "response too large"] {
            let error = CapabilityCallError::Mcp {
                data: Box::new(ErrorData::invalid_params(message, None)),
                message: format!("upstream resource read failed: {message}"),
            };
            let (kind, summary) = classify_fetch_failure(&error);
            assert_eq!(kind, "upstream_error");
            let rendered = fetch_classified("lab://upstream/alpha/item", kind, &summary);
            assert_eq!(rendered.data.as_ref().unwrap()["kind"], "upstream_error");
            assert!(!rendered.message.contains(message));
        }
        for (error, expected_kind) in [
            (
                CapabilityCallError::ResponseTooLarge {
                    message: "opaque".into(),
                },
                "response_too_large",
            ),
            (
                CapabilityCallError::Timeout {
                    message: "opaque".into(),
                },
                "timeout",
            ),
            (
                CapabilityCallError::Cancelled {
                    message: "opaque".into(),
                },
                "cancelled",
            ),
            (
                CapabilityCallError::QueueSaturated {
                    message: "opaque".into(),
                },
                "queue_saturated",
            ),
            (
                CapabilityCallError::NotExposed {
                    message: "opaque".into(),
                },
                "not_found",
            ),
            (
                CapabilityCallError::Mcp {
                    data: Box::new(ErrorData::resource_not_found("opaque", None)),
                    message: "opaque".into(),
                },
                "not_found",
            ),
            (
                CapabilityCallError::Other {
                    message: "cancelled timed out response too large".into(),
                },
                "upstream_error",
            ),
        ] {
            assert_eq!(classify_fetch_failure(&error).0, expected_kind);
        }
        let (kind, summary) = classify_fetch_failure(&CapabilityCallError::RateLimited {
            message:
                "alpha is rate limiting this gateway (HTTP 429 Too Many Requests); retry after 40 s"
                    .into(),
        });
        let rendered = fetch_classified("lab://upstream/alpha/item", kind, &summary);
        assert_eq!(rendered.data.as_ref().unwrap()["kind"], "rate_limited");
        assert!(
            rendered.message.contains("retry after 40 s"),
            "{rendered:?}"
        );
    }
}
