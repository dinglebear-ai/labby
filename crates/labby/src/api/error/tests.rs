use axum::http::StatusCode;
use axum::response::IntoResponse;

use super::{ApiError, ToolError};

fn status_for(kind: &str) -> StatusCode {
    ApiError::new(ToolError::Sdk {
        sdk_kind: kind.to_string(),
        message: "x".to_string(),
    })
    .into_response()
    .status()
}

#[test]
fn missing_upstream_credential_is_service_unavailable_not_caller_unauthorized() {
    assert_eq!(
        status_for("upstream_credential_missing"),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[test]
fn invalid_cursor_is_an_input_error() {
    assert_eq!(
        status_for("invalid_cursor"),
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[test]
fn browser_errors_keep_actionable_http_statuses() {
    for (kind, expected) in [
        ("browser_offline", StatusCode::SERVICE_UNAVAILABLE),
        ("browser_unavailable", StatusCode::SERVICE_UNAVAILABLE),
        ("stale_document", StatusCode::CONFLICT),
        ("server_busy", StatusCode::TOO_MANY_REQUESTS),
        ("tool_timeout", StatusCode::GATEWAY_TIMEOUT),
        ("tool_failed", StatusCode::UNPROCESSABLE_ENTITY),
        ("permission_denied", StatusCode::FORBIDDEN),
        ("stale_catalog", StatusCode::CONFLICT),
        ("browser_call_capacity_exhausted", StatusCode::CONFLICT),
        ("tool_not_found", StatusCode::NOT_FOUND),
        ("webmcp_unavailable", StatusCode::SERVICE_UNAVAILABLE),
        ("result_too_large", StatusCode::PAYLOAD_TOO_LARGE),
        ("renderer_crashed", StatusCode::BAD_GATEWAY),
        ("worker_crashed", StatusCode::BAD_GATEWAY),
        ("cancelled", StatusCode::BAD_GATEWAY),
        ("invalid_request", StatusCode::UNPROCESSABLE_ENTITY),
        ("internal_error", StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        assert_eq!(status_for(kind), expected, "{kind}");
    }
}

#[test]
fn body_includes_service_action_only_when_context_attached() {
    let err = ApiError::new(ToolError::Sdk {
        sdk_kind: "missing_param".to_string(),
        message: "query is required".to_string(),
    });
    let bare = err.body();
    assert!(bare.get("service").is_none());
    assert!(bare.get("action").is_none());

    let contextual = err.with_service_action("gateway", "gateway.list").body();
    assert_eq!(contextual["kind"], "missing_param");
    assert_eq!(contextual["service"], "gateway");
    assert_eq!(contextual["action"], "gateway.list");
}

#[test]
fn file_stash_capacity_errors_have_stable_http_statuses() {
    assert_eq!(status_for("busy"), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(status_for("quota_exceeded"), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        status_for("service_unavailable"),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[test]
fn confirmation_required_maps_to_422() {
    let response = ApiError::new(ToolError::Sdk {
        sdk_kind: "confirmation_required".to_string(),
        message: "confirm".to_string(),
    })
    .into_response();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn restart_required_maps_to_conflict() {
    let response = ApiError::new(ToolError::Sdk {
        sdk_kind: "restart_required".to_string(),
        message: "restart labby serve".to_string(),
    })
    .into_response();

    assert_eq!(response.status(), StatusCode::CONFLICT);
}

#[test]
fn contract_changed_maps_to_conflict() {
    assert_eq!(status_for("contract_changed"), StatusCode::CONFLICT);
}

#[test]
fn queue_saturated_maps_to_429() {
    let response = ApiError::new(ToolError::Sdk {
        sdk_kind: "queue_saturated".to_string(),
        message: "queue full".to_string(),
    })
    .into_response();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn source_unavailable_maps_to_service_unavailable() {
    assert_eq!(
        status_for("source_unavailable"),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[test]
fn tool_error_maps_to_422_instead_of_bad_gateway() {
    assert_eq!(status_for("tool_error"), StatusCode::UNPROCESSABLE_ENTITY);
    assert_ne!(status_for("tool_error"), StatusCode::BAD_GATEWAY);
}

#[test]
fn path_traversal_maps_to_422() {
    // Generic path-safety failures are caller-fixable validation errors.
    let response = ApiError::new(ToolError::Sdk {
        sdk_kind: "path_traversal".to_string(),
        message: "archive entry escapes extract root".to_string(),
    })
    .into_response();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn gateway_enrichment_kinds_map_to_non_500_statuses() {
    assert_eq!(status_for("invalid_hint"), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(status_for("stale_suggestion"), StatusCode::CONFLICT);
    assert_eq!(status_for("unknown_upstream"), StatusCode::NOT_FOUND);
    assert_eq!(
        status_for("provider_unavailable"),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(status_for("provider_timeout"), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        status_for("invalid_provider_output"),
        StatusCode::BAD_GATEWAY
    );
}

#[test]
fn snippet_preview_and_owner_lookup_errors_are_actionable_http_statuses() {
    assert_eq!(status_for("unknown_execution"), StatusCode::NOT_FOUND);
    assert_eq!(status_for("preview_stale"), StatusCode::CONFLICT);
    assert_eq!(status_for("preview_unavailable"), StatusCode::CONFLICT);
}

#[test]
fn google_credential_broker_kinds_map_to_actionable_statuses() {
    assert_eq!(
        status_for("oauth_scope_upgrade_required"),
        StatusCode::FORBIDDEN
    );
    for kind in [
        "oauth_account_ambiguous",
        "oauth_client_mismatch",
        "oauth_shared_credential_protected",
    ] {
        assert_eq!(status_for(kind), StatusCode::CONFLICT, "kind={kind}");
    }
}

#[test]
fn setup_and_workspace_kinds_do_not_fall_through_to_500() {
    assert_eq!(status_for("audit_timeout"), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(status_for("merge_write_conflict"), StatusCode::CONFLICT);
    assert_eq!(status_for("access_setup_required"), StatusCode::CONFLICT);
    // A post-commit draft cleanup failure really is an internal partial
    // transaction failure and intentionally remains HTTP 500.
    assert_eq!(
        status_for("draft_clear_failed"),
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[test]
fn public_relay_kinds_map_to_expected_statuses() {
    assert_eq!(
        status_for("relay_invalid_target"),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        status_for("relay_registry_unavailable"),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status_for("relay_forwarder_init_failed"),
        StatusCode::BAD_GATEWAY
    );
}

#[test]
fn content_too_large_maps_to_413() {
    // Decompression-bomb / oversized-archive guard (Sec/Test-M3).
    let response = ApiError::new(ToolError::Sdk {
        sdk_kind: "content_too_large".to_string(),
        message: "uncompressed archive exceeds cap".to_string(),
    })
    .into_response();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn response_too_large_maps_to_413() {
    // Gateway cap on upstream MCP response bytes.
    assert_eq!(
        status_for("response_too_large"),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[test]
fn agent_execution_kinds_map_to_actionable_statuses() {
    // Provider/backend unreachable or unconfigured: retry later.
    assert_eq!(status_for("unavailable"), StatusCode::SERVICE_UNAVAILABLE);
    // The provider answered with something Labby cannot interpret.
    assert_eq!(status_for("protocol_error"), StatusCode::BAD_GATEWAY);
    // Authority moved under a running execution: current state conflict.
    assert_eq!(status_for("authority_changed"), StatusCode::CONFLICT);
}

#[test]
fn cancelled_maps_to_bad_gateway() {
    // The upstream reported the proxied call was cancelled.
    assert_eq!(status_for("cancelled"), StatusCode::BAD_GATEWAY);
}
