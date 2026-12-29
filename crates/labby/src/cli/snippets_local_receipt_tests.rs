use super::*;
use serde_json::json;

#[test]
fn direct_receipt_requires_exact_success_and_clean_metadata_result() {
    assert!(direct_metadata_completed(
        "snippets.get",
        &json!({"name":"fixture"})
    ));
    assert!(direct_metadata_completed(
        "snippets.create",
        &json!({"name":"fixture"})
    ));
    assert!(direct_metadata_completed(
        "snippets.remove",
        &json!({"removed":true})
    ));
    assert!(direct_metadata_completed(
        "snippets.validate",
        &json!({"valid":true})
    ));
    assert!(direct_metadata_completed(
        "snippets.list",
        &json!({"snippets":[],"diagnostics":[],"diagnostics_omitted":0})
    ));
    for action in ["snippets.test", "snippets.exec", "snippets.fixture"] {
        assert!(!direct_metadata_completed(
            action,
            &json!({"passed":true,"name":"fixture"})
        ));
    }
    assert!(!direct_metadata_completed(
        "snippets.remove",
        &json!({"removed":false})
    ));
    assert!(!direct_metadata_completed(
        "snippets.list",
        &json!({"snippets":[],"diagnostics":[{}],"diagnostics_omitted":0})
    ));
    assert!(!direct_metadata_completed(
        "snippets.list",
        &json!({"snippets":[],"diagnostics":[],"diagnostics_omitted":1})
    ));
}
