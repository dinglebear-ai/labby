use super::ServerLogsQuery;
use axum::{extract::Query, http::Uri};
use serde_json::json;

fn params(query: &str) -> serde_json::Value {
    let uri: Uri = format!("/fixture?{query}").parse().expect("fixture URI");
    Query::<ServerLogsQuery>::try_from_uri(&uri)
        .expect("decode GET filters")
        .0
        .into_params()
}

#[test]
fn plural_levels_decode_to_the_existing_array_contract() {
    let parsed = params("levels=warn%2Cerror&limit=5&service=example");
    assert_eq!(parsed["levels"], json!(["warn", "error"]));
    assert_eq!(parsed["level"], json!(null));
    assert_eq!(parsed["limit"], json!(5));
    assert_eq!(parsed["service"], json!("example"));
}

#[test]
fn omitted_and_singular_levels_keep_their_existing_meaning() {
    let parsed = params("level=info");
    assert_eq!(parsed["level"], json!("info"));
    assert_eq!(parsed["levels"], json!(null));
    assert_eq!(params("limit=2")["levels"], json!(null));
}

#[test]
fn empty_items_and_both_filter_fields_remain_for_existing_validation() {
    assert_eq!(params("levels=")["levels"], json!([""]));
    assert_eq!(
        params("levels=warn,,error")["levels"],
        json!(["warn", "", "error"])
    );
    let parsed = params("level=info&levels=warn,error");
    assert_eq!(parsed["level"], json!("info"));
    assert_eq!(parsed["levels"], json!(["warn", "error"]));
    let uri: Uri = "/fixture?levels=warn&levels=error".parse().unwrap();
    assert!(Query::<ServerLogsQuery>::try_from_uri(&uri).is_err());
}
