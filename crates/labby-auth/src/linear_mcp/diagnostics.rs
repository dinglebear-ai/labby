use super::*;

#[test]
fn identity_contract_failure_stays_denied_with_actionable_guidance() {
    let failure = identity_lookup_failed(false);
    assert!(matches!(&failure, AuthError::AuthFailed(_)));
    let message = failure.to_string();
    assert!(message.contains("get_user(me)"));
    assert!(message.contains("separate from signing in to Labby"));
    assert!(message.contains("gateway owner"));
    assert!(message.contains("owner recovery"));
}

#[test]
fn rejected_access_token_keeps_its_existing_error_kind() {
    assert!(matches!(
        identity_lookup_failed(true),
        AuthError::InvalidAccessToken
    ));
}

#[test]
fn nil_identity_is_not_admitted_by_the_new_diagnostic() {
    let user = LinearUser {
        id: Uuid::nil(),
        email: "owner@example.invalid".into(),
    };
    let failure = user.verified_email().unwrap_err();
    assert!(matches!(&failure, AuthError::AuthFailed(_)));
    assert!(failure.to_string().contains("get_user(me)"));
}
