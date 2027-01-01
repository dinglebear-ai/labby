//! A scope filter must prevent upstream discovery, not merely hide its output.

use super::*;
use crate::skills::aggregate::ToolAccess;
use crate::skills::facade::{SkillCallerScope, register_code_mode_skill_context};
use labby_codemode::CodeModeCallerCapabilities;
use labby_gateway::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
use labby_gateway::upstream::pool::UpstreamPool;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
use std::time::Duration;

#[tokio::test]
async fn discovery_scope_does_not_contact_an_excluded_skill_upstream() {
    // No response is served. An erroneous discovery call must stall rather
    // than accidentally pass because a mock immediately returned an error.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: "excluded".to_string(),
        url: Some(format!("http://{address}/mcp")),
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
        command: None,
        args: Vec::new(),
        env: Default::default(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: true,
        proxy_apps: false,
        share_with_members: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    };
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(Arc::new(UpstreamPool::new()))).await;
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(GatewayManager::new(
        root.path().join("config.toml"),
        runtime,
    ));
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            upstream: vec![upstream],
            ..GatewayConfig::default()
        })
        .await;
    let guard = register_code_mode_skill_context(SkillRegistryContext::with_manager(
        manager,
        SkillCallerScope::root(Some("alice".to_string()), ToolAccess::CodeModeOnly),
    ));
    let caller = CodeModeCaller::Scoped {
        host_context: labby_codemode::CodeModeHostContext {
            skill_context_token: Some(guard.token().to_string()),
            ..Default::default()
        },

        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            ..Default::default()
        },
        sub: Some("alice".to_string()),
    };
    let scope = ToolScope::new(vec!["macpoo".to_string()], Vec::new());
    let skills = tokio::time::timeout(
        Duration::from_secs(1),
        CanonicalCodeModeSkillProvider.list(&caller, &scope),
    )
    .await
    .expect("out-of-scope discovery must not delay the Code Mode call")
    .unwrap();
    assert!(
        skills["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|skill| skill["name"] == "using-labby")
    );
    assert!(skills["truncated"].is_boolean());
    let bound = scope
        .clone()
        .with_request_skill_context(Some(guard.token()));
    assert_eq!(
        CanonicalCodeModeSkillProvider
            .list(&CodeModeCaller::TrustedLocal, &bound)
            .await
            .unwrap(),
        skills
    );
    for token in [None, Some("expired")] {
        assert_eq!(
            CanonicalCodeModeSkillProvider
                .list(
                    &CodeModeCaller::TrustedLocal,
                    &scope.clone().with_request_skill_context(token)
                )
                .await
                .unwrap_err()
                .kind(),
            "forbidden"
        );
    }
    for request in [
        CanonicalCodeModeSkillProvider.get("skill://excluded/demo/SKILL.md", &caller, &scope),
        CanonicalCodeModeSkillProvider.read("skill://excluded/demo/readme.md", &caller, &scope),
    ] {
        assert_eq!(request.await.unwrap_err().kind(), "forbidden");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "the excluded upstream must receive zero TCP connections"
    );
}

#[test]
fn an_invalid_uri_is_reported_in_one_readable_sentence() {
    let error = uri_allowed(
        "nope",
        &ToolScope::default(),
        &SkillRegistryContext::first_party_only(),
    )
    .unwrap_err();
    assert_eq!(error.kind(), "invalid_param");
    assert_eq!(
        error.user_message(),
        "invalid skill URI `nope`: expected a `<scheme>://` prefix"
    );
    assert_eq!(error.to_agent_value()["param"], "uri");
}
