use super::*;

#[test]
fn a_shared_setting_is_changed_where_it_comes_from() {
    let names = ["mcp.port", "code_mode.timeout_ms"];
    let error = refused(Some("tower"), &names).unwrap();
    assert_eq!(error.kind(), "conflict");
    let said = error.user_message();
    assert!(
        said.contains("`code_mode.timeout_ms` comes from tower"),
        "{said}"
    );
    assert!(refused(None, &names).is_none());
    assert!(refused(Some("tower"), &["mcp.port", "code_mode.enabled"]).is_none());
}
