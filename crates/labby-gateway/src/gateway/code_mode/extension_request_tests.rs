use serde_json::json;

use super::script_meta;

#[test]
fn a_script_cannot_set_what_the_protocol_reserves() {
    let mut params = json!({
        "value": 1,
        "_meta": {
            "com.example/trace": "t",
            "progressToken": 3,
            "io.modelcontextprotocol/clientCapabilities": {"elicitation": {}},
        },
    })
    .as_object()
    .cloned()
    .unwrap();
    let meta = script_meta(&mut params);
    assert_eq!(
        serde_json::Value::Object(meta),
        json!({"com.example/trace": "t"})
    );
    assert_eq!(serde_json::Value::Object(params), json!({"value": 1}));
}
