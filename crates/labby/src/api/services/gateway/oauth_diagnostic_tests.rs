use super::*;

#[test]
fn login_diagnostic_missing_admin_scope_stays_denied() {
    for action in ["gateway.oauth.start", "gateway.oauth.wait"] {
        let failure = require_gateway_admin(action, None, None).unwrap_err();
        assert_eq!(failure.kind(), "forbidden");
        assert!(
            failure
                .user_message()
                .contains("requires `lab:admin` scope")
        );
        assert!(failure.user_message().contains("selected Labby gateway"));
        assert!(
            failure
                .user_message()
                .contains("offline check, not proof of authority")
        );
    }
    let failure = require_gateway_admin("gateway.add", None, None).unwrap_err();
    assert_eq!(
        failure.user_message(),
        "action `gateway.add` requires `lab:admin` scope"
    );
}
