use super::*;

/// A console session made from the operator token may do what the token may
/// do, and like every cookie session it needs CSRF proof to change anything.
#[test]
fn operator_token_cookie_sessions_keep_the_tokens_reach() {
    let session = |scopes: &[&str], same_origin: bool, csrf: bool| {
        SkillLibraryCaller::new(
            local("static-bearer:primary"),
            scopes.iter().map(|scope| (*scope).to_string()),
            SkillLibraryTransport::browser(same_origin, csrf),
        )
    };
    for action in SkillLibraryAction::ALL {
        let operator = session(&["lab:read", "lab:admin"], true, true);
        assert!(validate_transport(&operator, action).is_ok(), "{action:?}");
        for refused in [
            session(&["lab:read", "lab:admin"], false, true),
            session(&[], true, true),
        ] {
            assert!(validate_transport(&refused, action).is_err(), "{action:?}");
        }
        let without_csrf = session(&["lab:read", "lab:admin"], true, false);
        let read_only = session(&["lab:read"], true, true);
        for caller in [&without_csrf, &read_only] {
            assert_eq!(
                validate_transport(caller, action).is_ok(),
                !action.is_mutation(),
                "{action:?}"
            );
        }
    }
    // Other local credentials never act through a cookie.
    let product = SkillLibraryCaller::new(
        VerifiedIdentity::local_credential(Authenticator::ProductCredential, "product:a").unwrap(),
        ["lab:admin".to_string()],
        SkillLibraryTransport::browser(true, true),
    );
    assert!(validate_transport_class(&product, false).is_err());
}
