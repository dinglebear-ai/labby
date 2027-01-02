use super::{
    ActionSpec, ApiError, PaletteSearchQuery, ParamSpec, ToolError, validate_labby_action_params,
};
use axum::{http::StatusCode, response::IntoResponse};
use serde_json::json;

const EXAMPLE: ActionSpec = ActionSpec::new("example.read", "Pure parameter fixture", "object")
    .params(&[ParamSpec::required("count", "integer", "Example count")]);

fn assert_invalid(error: ToolError, field: &str) {
    assert_eq!(
        ApiError::new(error.clone()).into_response().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(matches!(error, ToolError::InvalidParam { param, .. } if param == field));
}

#[test]
fn palette_query_rejection_is_a_client_input_error() {
    assert!(PaletteSearchQuery::new(&"a".repeat(256)).is_ok());
    assert_invalid(PaletteSearchQuery::new(&"a".repeat(257)).unwrap_err(), "q");
}

#[test]
fn palette_json_parameter_rejections_are_client_input_errors() {
    assert_invalid(
        validate_labby_action_params(&EXAMPLE, &json!("not an object")).unwrap_err(),
        "params",
    );
    assert_invalid(
        validate_labby_action_params(&EXAMPLE, &json!({ "count": "two" })).unwrap_err(),
        "count",
    );
    assert!(validate_labby_action_params(&EXAMPLE, &json!({ "count": 2 })).is_ok());
    let missing = validate_labby_action_params(&EXAMPLE, &json!({})).unwrap_err();
    assert_eq!(missing.kind(), "missing_param");
    assert_eq!(
        ApiError::new(missing).into_response().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
}
