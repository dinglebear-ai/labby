use super::*;
use crate::config::{GoogleConfig, InboundProviderKind, McpStaffConfig};
use crate::state::SignInGate;
use std::{future::Future, pin::Pin, sync::Arc};
use url::Url;

struct Gate(bool);
impl SignInGate for Gate {
    fn admit<'a>(
        &'a self,
        _: &'a crate::VerifiedIdentity,
        _: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'a>> {
        Box::pin(async {
            if self.0 {
                Ok(())
            } else {
                Err(AuthError::AuthFailed("suspended fixture".into()))
            }
        })
    }
    fn is_administrator<'a>(
        &'a self,
        _: &'a crate::VerifiedIdentity,
    ) -> Pin<Box<dyn Future<Output = Result<bool, AuthError>> + Send + 'a>> {
        Box::pin(async { Ok(true) })
    }
}

async fn state() -> (AuthState, crate::oauth_provider::ProviderExchange) {
    let base = tests::test_auth_state_with_registered_client().await;
    let staff = McpStaffConfig {
        mcp: crate::config_providers::LinearMcpLogin {
            upstream: "staff-fixture".into(),
            url: Url::parse("https://staff.example.test/mcp").unwrap(),
        },
        issuer_url: Url::parse("https://staff.example.test").unwrap(),
    };
    let mut config = (*base.config).clone();
    config.google = GoogleConfig::default();
    config.inbound_provider = Some(InboundProviderKind::McpStaff);
    config.mcp_staff = Some(staff.clone());
    config.admin_emails.clear();
    let provider = crate::linear_mcp::McpLogin::new_mcp_staff(
        staff.clone(),
        Url::parse("https://labby.example.test/auth/mcp-staff/callback").unwrap(),
        crate::linear_mcp::tests::test_key(),
    )
    .unwrap();
    let state = AuthState::for_tests_with_provider(
        config,
        base.store.clone(),
        (*base.signing_keys).clone(),
        crate::oauth_provider::InboundProviderRuntime::McpStaff(Box::new(provider)),
        1,
    );
    let identity = crate::oauth_provider::ProviderExchange {
        subject: staff.subject("native-123").unwrap(),
        email: Some("staff@example.test".into()),
        email_verified: Some(true),
        hosted_domain: None,
        access_token: String::new(),
        refresh_token: None,
        expires_in: None,
        granted_scopes: vec![],
        id_token: None,
        upstream_grant: None,
    };
    (state, identity)
}

#[tokio::test]
async fn mcp_staff_admission_does_not_grant_access_or_admin_from_staff_status_alone() {
    let (state, identity) = state().await;
    let allowed = vec!["staff@example.test".to_string()];
    assert!(
        admit_client_sign_in(&state, &identity, &allowed, "lab")
            .await
            .is_err(),
        "missing access store gate"
    );
    assert!(state.set_sign_in_gate(Arc::new(Gate(true))));
    assert!(
        admit_client_sign_in(&state, &identity, &[], "lab")
            .await
            .is_err(),
        "no explicit allowlist"
    );
    assert!(
        admit_client_sign_in(&state, &identity, &allowed, "lab")
            .await
            .is_ok()
    );
    assert!(
        admit_client_sign_in(&state, &identity, &allowed, "lab:admin")
            .await
            .is_err(),
        "staff identity and even product admin claim do not add configured admin scope"
    );
}

#[tokio::test]
async fn mcp_staff_admission_preserves_product_suspension() {
    let (state, identity) = state().await;
    assert!(state.set_sign_in_gate(Arc::new(Gate(false))));
    assert!(
        admit_client_sign_in(&state, &identity, &["staff@example.test".into()], "lab")
            .await
            .is_err()
    );
}
