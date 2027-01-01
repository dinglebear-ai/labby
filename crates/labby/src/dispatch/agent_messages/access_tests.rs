//! A message session against a real access store and product credential.

use labby_auth::{
    Authenticator, ProductAccessGrantResolver as _, VerifiedIdentity, auth_context::AuthContext,
};
use labby_primitives::product_credential::ProductCredentialVerifier as _;

use super::http::HttpMessageRuntime;
use super::proof::{MessageKey, SESSION_KEY_HEADER};
use crate::access::test_support::{checked_credential, wire_credential};
use crate::dispatch::codemode_notices::NoticeError;

#[tokio::test]
async fn message_session_revalidates_exact_product_generation_and_project() {
    let (_directory, runtime, adapter, bound) = checked_credential(r#"["lab"]"#).await;
    let message_runtime =
        HttpMessageRuntime::new(MessageKey::from_test_bytes([8; 32]), "1".repeat(64));
    let (mut parts, ()) = axum::http::Request::builder()
        .header("authorization", "Bearer synthetic-verified-product-fixture")
        .header(SESSION_KEY_HEADER, "a".repeat(64))
        .body(())
        .unwrap()
        .into_parts();
    parts.extensions.insert(
        VerifiedIdentity::local_credential_with_issuer(
            Authenticator::ProductCredential,
            bound.issuer.clone(),
            bound.credential_id.clone(),
        )
        .unwrap(),
    );
    parts.extensions.insert(AuthContext {
        actor_key: None,
        sub: bound.principal_id.clone(),
        scopes: bound.scopes.clone(),
        issuer: bound.issuer.clone(),
        via_session: false,
        csrf_token: None,
        email: None,
    });
    parts.extensions.insert(bound.clone());
    let first = message_runtime
        .binding(&parts, Some(&adapter))
        .await
        .unwrap()
        .0;

    let mut foreign = bound.clone();
    foreign.project_id = "foreign-project".into();
    parts.extensions.insert(foreign);
    assert_eq!(
        message_runtime.binding(&parts, Some(&adapter)).await.err(),
        Some(NoticeError::Identity)
    );

    parts.extensions.insert(bound.clone());
    parts.extensions.get_mut::<AuthContext>().unwrap().scopes = vec!["lab:read".into()];
    assert!(!HttpMessageRuntime::eligible(&parts, Some(&adapter)));
    parts.extensions.get_mut::<AuthContext>().unwrap().scopes = bound.scopes.clone();

    assert_eq!(bound.credential_id, "credential-real");
    runtime
        .store()
        .await
        .unwrap()
        .execute_test_statement(
            "UPDATE project_credentials SET credential_generation=credential_generation+1 WHERE credential_id='credential-real'",
        )
        .await
        .unwrap();
    assert_eq!(
        message_runtime.binding(&parts, Some(&adapter)).await.err(),
        Some(NoticeError::Identity)
    );
    let source = adapter.verify(&wire_credential(0xA5)).await.unwrap();
    parts
        .extensions
        .insert(adapter.resolve(&source).await.unwrap());
    let refreshed = message_runtime
        .binding(&parts, Some(&adapter))
        .await
        .unwrap()
        .0;
    assert_eq!(refreshed.owner_key, first.owner_key);
    assert_ne!(refreshed.binding_key, first.binding_key);
}
