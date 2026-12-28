use super::*;
use crate::config::{GoogleConfig, InboundProviderKind, McpStaffConfig};
use crate::oauth_provider::InboundProviderRuntime;
use crate::upstream::types::OauthError;
use std::sync::Arc;
use url::Url;

async fn verified_fixture() -> (AuthState, String) {
    let base = crate::authorize::tests::test_auth_state_with_registered_client().await;
    let staff = McpStaffConfig {
        mcp: crate::config_providers::LinearMcpLogin {
            upstream: "staff-fixture".into(),
            url: Url::parse("https://worker.example.test/mcp").unwrap(),
        },
        issuer_url: Url::parse("https://worker.example.test").unwrap(),
    };
    let mut cfg = (*base.config).clone();
    cfg.google = GoogleConfig::default();
    cfg.inbound_provider = Some(InboundProviderKind::McpStaff);
    cfg.mcp_staff = Some(staff.clone());
    base.store
        .activate_inbound_provider("mcp_staff", staff.identity_issuer(), "fixture", now_unix())
        .await
        .unwrap();
    let generation = base
        .store
        .inbound_provider_state()
        .await
        .unwrap()
        .generation;
    let provider = crate::linear_mcp::McpLogin::new_mcp_staff(
        staff.clone(),
        Url::parse("https://labby.example.test/auth/mcp-staff/callback").unwrap(),
        crate::linear_mcp::tests::test_key(),
    )
    .unwrap();
    let state = AuthState::for_tests_with_provider(
        cfg,
        base.store.clone(),
        (*base.signing_keys).clone(),
        InboundProviderRuntime::McpStaff(Box::new(provider)),
        generation,
    );
    let subject = staff.subject("staff-fixture").unwrap();
    state
        .store
        .upsert_bound_verified_inbound_identity(
            &subject,
            "staff@example.test",
            now_unix(),
            state.inbound_provider_binding(),
        )
        .await
        .unwrap();
    (state, subject)
}

#[tokio::test]
async fn mcp_staff_refresh_refuses_a_missing_grant_even_before_identity_deadline() {
    let (state, subject) = verified_fixture().await;
    assert!(state.set_upstream_oauth_managers(Arc::new(|_, _| Box::pin(async { Ok(None) }))));
    assert!(matches!(
        reverify_with_provider(&state, &state.inbound_provider_binding(), &subject, false).await,
        Err(AuthError::OauthNeedsReauth(_))
    ));
    assert!(
        state
            .store
            .current_verified_inbound_email(state.inbound_provider.issuer(), &subject)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn mcp_staff_refresh_refuses_unavailable_proof_without_destroying_identity() {
    let (state, subject) = verified_fixture().await;
    assert!(
        state.set_upstream_oauth_managers(Arc::new(|_, _| Box::pin(async {
            Err(OauthError::Internal("fixture unavailable".into()))
        })))
    );
    assert!(matches!(
        reverify_with_provider(&state, &state.inbound_provider_binding(), &subject, false).await,
        Err(AuthError::RateLimited { .. })
    ));
    assert!(
        state
            .store
            .current_verified_inbound_email(state.inbound_provider.issuer(), &subject)
            .await
            .unwrap()
            .is_some()
    );
}
