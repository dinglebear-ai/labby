//! The `instructions` a caller receives name only what that caller can use.
use super::{
    code_mode_manager, code_mode_manager_without_read_tool, primary_static_bearer_identity,
    scoped_context, test_server,
};
use crate::dispatch::gateway::manager::GatewayManager;
use crate::mcp::route_scope::McpRouteScope;
use rmcp::{RoleServer, ServerHandler};
use std::sync::Arc;

/// The caller's instructions and the tools listed for the same caller.
async fn described(
    manager: Option<Arc<GatewayManager>>,
    route: McpRouteScope,
    scopes: &[&str],
    identity: bool,
) -> (String, Vec<String>) {
    let mut server = test_server(crate::registry::build_default_registry(), manager, route);
    server.transport_label = "http";
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let mut context = scoped_context(running.peer().clone(), scopes);
    if identity {
        context.extensions.insert(primary_static_bearer_identity());
    }
    let contract = running.service().peer_contract_for_request(&context);
    let tools = contract
        .visible_tool_descriptors()
        .await
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect::<Vec<_>>();
    let text = running
        .service()
        .caller_instructions(&context)
        .await
        .expect("instructions");

    // Whatever the caller, the text and the tool list agree.
    let native = contract.code_mode_native_reachable().await;
    let has = |name: &str| tools.iter().any(|tool| tool == name);
    assert_eq!(
        text.contains("`codemode`"),
        has("codemode"),
        "{tools:?}\n{text}"
    );
    assert_eq!(
        text.contains("`codemode_read`"),
        has("codemode_read"),
        "{tools:?}\n{text}"
    );
    assert!(
        !text.contains("`stash` tool") || has("stash"),
        "{tools:?}\n{text}"
    );
    assert!(
        !text.contains("labby::stash") || (native && has("codemode")),
        "{text}"
    );
    assert_eq!(
        text.contains("{ stash: id }"),
        text.contains("labby::stash")
    );
    (text, tools)
}

fn protected(code_mode: bool) -> McpRouteScope {
    McpRouteScope::protected_subset("ops", ["unifi"], ["stash"], code_mode)
}

#[tokio::test]
async fn an_administrator_is_told_everything_within_the_shortest_cut() {
    let manager = code_mode_manager(true).await;
    let mut config = manager.current_config().await;
    config.code_mode.timeout_ms = 180_000;
    config.code_mode.max_response_bytes = 65_536;
    manager.seed_config_unchecked_for_tests(config).await;
    let (text, _) = described(Some(manager), McpRouteScope::Root, &["lab:admin"], true).await;
    assert!(text.contains("saved snippets."), "{text}");
    assert!(text.contains("pass `\"labby\"`"), "{text}");
    assert!(text.contains("180000 ms"), "{text}");
    assert!(text.encode_utf16().count() <= 2048, "{text}");
    assert!(text.contains("65536 bytes"), "{text}");
    if cfg!(target_os = "linux") {
        assert!(text.contains("`labby::stash`"), "{text}");
    }
}

#[tokio::test]
async fn a_caller_with_less_authority_is_told_less() {
    let (lab, _) = described(
        Some(code_mode_manager(true).await),
        McpRouteScope::Root,
        &["lab"],
        true,
    )
    .await;
    assert!(!lab.contains("pass `\"labby\"`"), "{lab}");

    let (read, _) = described(
        Some(code_mode_manager(true).await),
        McpRouteScope::Root,
        &["lab:read"],
        true,
    )
    .await;
    assert!(!read.contains("writeArtifact"), "{read}");
    if cfg!(target_os = "linux") {
        assert!(read.contains("The `stash` tool opens"), "{read}");
        assert!(!read.contains("To keep a file"), "{read}");
    }

    let (no_entry, _) = described(
        Some(code_mode_manager_without_read_tool().await),
        McpRouteScope::Root,
        &["lab:read"],
        true,
    )
    .await;
    assert!(!no_entry.contains("codemode.search()"), "{no_entry}");

    let (no_identity, _) = described(
        Some(code_mode_manager(true).await),
        McpRouteScope::Root,
        &["lab"],
        false,
    )
    .await;
    assert!(
        !no_identity.to_lowercase().contains("stash"),
        "{no_identity}"
    );
}

#[tokio::test]
async fn code_mode_is_named_only_where_it_is_served() {
    for (manager, route) in [
        (None, McpRouteScope::Root),
        (Some(code_mode_manager(false).await), McpRouteScope::Root),
        (Some(code_mode_manager(true).await), protected(false)),
    ] {
        let (text, _) = described(manager, route, &["lab:admin"], true).await;
        assert!(!text.contains("codemode"), "{text}");
        assert!(text.contains("Access is not permission"), "{text}");
    }
    let (text, _) = described(
        Some(code_mode_manager(true).await),
        protected(true),
        &["lab:admin"],
        true,
    )
    .await;
    assert!(text.contains("codemode.search()"), "{text}");
    assert!(!text.contains("pass `\"labby\"`"), "{text}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_team_route_says_its_stash_is_shared() {
    let mut route = protected(true);
    if let McpRouteScope::ProtectedSubset { team_id, .. } = &mut route {
        *team_id = Some("team-1".to_owned());
    }
    let (text, _) = described(
        Some(code_mode_manager(true).await),
        route,
        &["lab:admin"],
        true,
    )
    .await;
    assert!(text.contains("every member can read"), "{text}");
    assert!(!text.contains("To keep a file for the user"), "{text}");
    assert!(!text.contains("artifact_id"), "{text}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_upstream_named_labby_keeps_the_stash_tool() {
    let manager = code_mode_manager(true).await;
    let mut config = manager.current_config().await;
    config.upstream = vec![super::fixture_upstream_config("labby")];
    manager.seed_config_unchecked_for_tests(config).await;
    let (text, _) = described(Some(manager), McpRouteScope::Root, &["lab:admin"], true).await;
    assert!(text.contains("the `stash` tool"), "{text}");
}

#[tokio::test]
async fn a_route_without_tools_does_not_name_the_stash_tool() {
    let route = McpRouteScope::protected_subset_with_capabilities(
        "ops",
        ["unifi"],
        ["stash"],
        crate::mcp::route_scope::McpRouteCapabilityGates::from_loadout(
            &crate::config::GatewayLoadoutConfig {
                expose_tools: false,
                expose_code_mode: true,
                ..Default::default()
            },
        ),
    );
    let (text, _) = described(
        Some(code_mode_manager(true).await),
        route,
        &["lab:admin"],
        true,
    )
    .await;
    assert!(text.contains("codemode.search()"), "{text}");
    assert!(!text.to_lowercase().contains("stash"), "{text}");
}

#[tokio::test]
async fn both_handshakes_send_the_callers_instructions() {
    let mut server = test_server(
        crate::registry::build_default_registry(),
        Some(code_mode_manager(true).await),
        McpRouteScope::Root,
    );
    server.transport_label = "http";
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let server = running.service();
    let mut seen = Vec::new();
    for scope in ["lab:admin", "lab:read"] {
        let context = || {
            let mut context = scoped_context(running.peer().clone(), &[scope]);
            context.extensions.insert(primary_static_bearer_identity());
            context
        };
        let view = server.for_caller(&context().extensions).await;
        let expected = view.caller_instructions(&context()).await;
        assert!(expected.is_some());
        let discovered = server.discover(context()).await.expect("discover");
        assert_eq!(discovered.instructions, expected);
        assert_eq!(discovered.ttl_ms, 0);
        let request = rmcp::model::InitializeRequestParams::new(
            Default::default(),
            rmcp::model::Implementation::new("test", "1"),
        );
        let initialized = server
            .initialize(request, context())
            .await
            .expect("initialize");
        assert_eq!(initialized.instructions, expected);
        seen.push(expected);
    }
    assert_ne!(seen[0], seen[1], "each caller gets its own text");
}
