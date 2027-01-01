use super::*;

#[test]
fn every_discover_action_requires_admin() {
    let user = Extension(AuthContext {
        sub: "u".into(),
        actor_key: None,
        scopes: vec!["lab".into()],
        issuer: "test".into(),
        via_session: false,
        csrf_token: None,
        email: None,
    });
    let admin = Extension(AuthContext {
        scopes: vec!["lab:admin".into()],
        ..user.0.clone()
    });
    for action in ACTIONS {
        let asked = |auth| require_action_admin("discover", ACTIONS, action.name, None, auth);
        let open = matches!(action.name, "help" | "schema");
        assert_eq!(asked(Some(&user)).is_ok(), open, "{}", action.name);
        assert_eq!(asked(None).is_ok(), open, "{}", action.name);
        assert!(asked(Some(&admin)).is_ok(), "{}", action.name);
    }
}
