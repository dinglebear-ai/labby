//! Structured JSON envelopes returned by every MCP tool dispatch.
//! Shape is identical to what the API emits (see `api/error.rs`)
//! so clients can share error-handling logic across transports.

use serde::{Deserialize, Serialize};

// ToolError is surface-neutral and lives in dispatch/error.rs.
// Re-exported here so existing `use crate::mcp::envelope::ToolError` paths keep working.
pub use crate::dispatch::error::ToolError;

/// Successful tool result wrapper.
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ToolEnvelope<T> {
    /// The tool's result payload.
    pub data: T,
}

impl<T> ToolEnvelope<T> {
    /// Wrap a value in an envelope.
    pub const fn new(data: T) -> Self {
        Self { data }
    }
}

// ── Spec-conformant envelope builders ────────────────────────────────────────
//
// `serve.rs` uses these to produce the wire shape required by the MCP spec:
//   success: `{ ok: true,  service, action, data }`
//   error:   `{ ok: false, service, action, error: { kind, message, … } }`

use labby_runtime::agent_error::{AgentErrorContext, build_agent_error_value};
use serde_json::{Value, json};

/// Build a success envelope.
///
/// ```json
/// { "ok": true, "service": "gateway-alpha", "action": "status.list", "data": […] }
/// ```
///
/// This shape is advertised as every builtin tool's MCP `outputSchema`
/// (`mcp/permanent_tools.rs::dispatch_envelope_output_schema`, published at
/// docs/contracts/schemas/dispatch-envelope.schema.json, contract at
/// docs/contracts/mcp-tool-output.md). Adding or renaming a field here
/// REQUIRES updating that schema in the same commit.
#[must_use]
pub fn build_success(service: &str, action: &str, data: Value) -> Value {
    let mut envelope = json!({
        "ok": true,
        "service": service,
        "action": action,
    });
    envelope["data"] = data;
    envelope
}

/// Build an error envelope.
///
/// ```json
/// { "ok": false, "service": "gateway-alpha", "action": "status.update",
///   "error": { "kind": "missing_param", "message": "…" } }
/// ```
#[must_use]
pub fn build_error(service: &str, action: &str, kind: &str, message: &str) -> Value {
    let context = AgentErrorContext::for_service_action(service, action);
    json!({
        "ok": false,
        "service": service,
        "action": action,
        "error": build_agent_error_value(kind, message, None, &context),
    })
}

/// Build an error envelope with extra structured fields (e.g. `valid`, `param`).
#[must_use]
pub fn build_error_extra(
    service: &str,
    action: &str,
    kind: &str,
    message: &str,
    extra: &Value,
) -> Value {
    let context = AgentErrorContext::for_service_action(service, action);
    build_error_with_context(service, action, kind, message, Some(extra), &context)
}

/// Build an error envelope with a fully-populated [`AgentErrorContext`].
///
/// Use this when the caller already holds REFINED `origin`/`recovery`/
/// `side_effects` metadata (e.g. from a `CodeModeCallError`): context values
/// win over the kind-derived recomputation inside `build_agent_error_value`,
/// so the refinement is preserved instead of clobbered.
#[must_use]
pub fn build_error_with_context(
    service: &str,
    action: &str,
    kind: &str,
    message: &str,
    extra: Option<&Value>,
    context: &AgentErrorContext,
) -> Value {
    json!({
        "ok": false,
        "service": service,
        "action": action,
        "error": build_agent_error_value(kind, message, extra, context),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── kind() tags ──────────────────────────────────────────────────────────

    #[test]
    fn kind_unknown_action() {
        let e = ToolError::UnknownAction {
            message: "bad".into(),
            valid: vec![],
            hint: None,
        };
        assert_eq!(e.kind(), "unknown_action");
    }

    #[test]
    fn kind_missing_param() {
        let e = ToolError::MissingParam {
            message: "x".into(),
            param: "id".into(),
        };
        assert_eq!(e.kind(), "missing_param");
    }

    #[test]
    fn kind_invalid_param() {
        let e = ToolError::InvalidParam {
            message: "x".into(),
            param: "id".into(),
        };
        assert_eq!(e.kind(), "invalid_param");
    }

    #[test]
    fn kind_unknown_instance() {
        let e = ToolError::UnknownInstance {
            message: "x".into(),
            valid: vec![],
        };
        assert_eq!(e.kind(), "unknown_instance");
    }

    #[test]
    fn kind_sdk_uses_sdk_kind_value() {
        let e = ToolError::Sdk {
            sdk_kind: "auth_failed".into(),
            message: "denied".into(),
        };
        assert_eq!(e.kind(), "auth_failed");
    }

    // ── JSON shape (kind field is the semantic tag, not the variant name) ────

    fn json(e: &ToolError) -> Value {
        serde_json::to_value(e).expect("ToolError is always serializable")
    }

    #[test]
    fn json_unknown_action_shape() {
        let e = ToolError::UnknownAction {
            message: "oops".into(),
            valid: vec!["a".into(), "b".into()],
            hint: Some("did you mean a?".into()),
        };
        let v = json(&e);
        assert_eq!(v["kind"], "unknown_action");
        assert_eq!(v["message"], "oops");
        assert_eq!(v["valid"], serde_json::json!(["a", "b"]));
        assert_eq!(v["hint"], "did you mean a?");
    }

    #[test]
    fn json_missing_param_shape() {
        let e = ToolError::MissingParam {
            message: "need id".into(),
            param: "id".into(),
        };
        let v = json(&e);
        assert_eq!(v["kind"], "missing_param");
        assert_eq!(v["param"], "id");
    }

    #[test]
    fn json_sdk_promotes_sdk_kind_to_kind() {
        // The Sdk variant must NOT serialize as {"kind":"sdk",...}.
        // It must promote the sdk_kind value to the kind field.
        let e = ToolError::Sdk {
            sdk_kind: "auth_failed".into(),
            message: "denied".into(),
        };
        let v = json(&e);
        assert_eq!(
            v["kind"], "auth_failed",
            "sdk_kind must be promoted to kind field"
        );
        assert!(
            v.get("sdk_kind").is_none(),
            "sdk_kind must not appear as a separate field"
        );
        assert_eq!(v["message"], "denied");
    }

    #[test]
    fn json_sdk_not_found() {
        let e = ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: "missing".into(),
        };
        let v = json(&e);
        assert_eq!(v["kind"], "not_found");
    }

    // ── Snapshot: kind() always matches serialized kind ────────────────────

    #[test]
    fn wire_kind_matches_programmatic_kind_for_all_variants() {
        let variants: Vec<ToolError> = vec![
            ToolError::UnknownAction {
                message: "m".into(),
                valid: vec!["a".into()],
                hint: None,
            },
            ToolError::MissingParam {
                message: "m".into(),
                param: "p".into(),
            },
            ToolError::InvalidParam {
                message: "m".into(),
                param: "p".into(),
            },
            ToolError::UnknownInstance {
                message: "m".into(),
                valid: vec!["default".into()],
            },
            ToolError::Sdk {
                sdk_kind: "auth_failed".into(),
                message: "m".into(),
            },
            ToolError::Sdk {
                sdk_kind: "rate_limited".into(),
                message: "m".into(),
            },
            ToolError::Sdk {
                sdk_kind: "not_found".into(),
                message: "m".into(),
            },
        ];

        for e in &variants {
            let v = json(e);
            let wire_kind = v["kind"].as_str().unwrap_or("<missing>");
            assert_eq!(
                wire_kind,
                e.kind(),
                "wire kind {wire_kind:?} != kind() {:?} for variant {e:?}",
                e.kind()
            );
        }
    }

    // ── Display produces valid parseable JSON ────────────────────────────────

    #[test]
    fn display_is_valid_json() {
        let e = ToolError::MissingParam {
            message: "need it".into(),
            param: "q".into(),
        };
        let s = e.to_string();
        let parsed: Value = serde_json::from_str(&s).expect("Display output must be valid JSON");
        assert_eq!(parsed["kind"], "missing_param");
    }

    #[test]
    fn display_sdk_has_correct_kind() {
        let e = ToolError::Sdk {
            sdk_kind: "rate_limited".into(),
            message: "slow down".into(),
        };
        let s = e.to_string();
        let parsed: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(parsed["kind"], "rate_limited");
    }

    // ── build_success / build_error wire shape ───────────────────────────────

    #[test]
    fn success_envelope_shape() {
        let data = json!([{"id": 1}]);
        let row = std::ptr::from_ref(&data[0]);
        let env = build_success("gateway-alpha", "status.list", data);
        assert_eq!(row, std::ptr::from_ref(&env["data"][0]));
        assert_eq!(env["ok"], json!(true));
        assert_eq!(env["service"], json!("gateway-alpha"));
        assert_eq!(env["action"], json!("status.list"));
        assert!(env["data"].is_array());
        assert!(env.get("error").is_none());
    }

    #[test]
    fn error_envelope_shape() {
        let env = build_error(
            "gateway-alpha",
            "status.update",
            "missing_param",
            "missing `title`",
        );
        assert_eq!(env["ok"], json!(false));
        assert_eq!(env["service"], json!("gateway-alpha"));
        assert_eq!(env["action"], json!("status.update"));
        assert_eq!(env["error"]["kind"], json!("missing_param"));
        assert!(env["error"]["message"].as_str().is_some());
        assert!(env.get("data").is_none());
    }

    #[test]
    fn error_extra_merges_valid_list() {
        let env = build_error_extra(
            "gateway-alpha",
            "bad.action",
            "unknown_action",
            "unknown action",
            &json!({ "valid": ["status.list"], "param": null, "hint": null }),
        );
        assert_eq!(env["error"]["kind"], json!("unknown_action"));
        assert!(env["error"]["valid"].is_array());
    }

    #[test]
    fn success_has_no_error_key() {
        let env = build_success("setup", "draft", json!({}));
        let s = serde_json::to_string(&env).unwrap();
        assert!(!s.contains("\"error\""));
    }

    #[test]
    fn error_has_no_data_key() {
        let env = build_error("setup", "draft", "network_error", "refused");
        let s = serde_json::to_string(&env).unwrap();
        assert!(!s.contains("\"data\""));
    }
}
