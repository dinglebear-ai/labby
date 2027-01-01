//! A mistyped action is reported as one, by services that decide a caller's
//! authority from the action's name.
use super::{code_mode_manager, scoped_context, test_server};
use rmcp::model::{CallToolRequestParams, CallToolResponse};
use rmcp::{RoleServer, ServerHandler};
use serde_json::{Value, json};

async fn call(scopes: &[&str], service: &str, action: &str) -> (Option<bool>, String) {
    let server = test_server(
        crate::registry::build_default_registry(),
        Some(code_mode_manager(false).await),
        crate::mcp::route_scope::McpRouteScope::Root,
    );
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let arguments = json!({ "action": action, "params": {} });
    let request = CallToolRequestParams::new(service.to_owned())
        .with_arguments(arguments.as_object().unwrap().clone());
    let context = scoped_context(running.peer().clone(), scopes);
    let answer = Box::pin(running.service().call_tool(request, context))
        .await
        .unwrap();
    let CallToolResponse::Complete(answer) = answer else {
        panic!("{service} {action} asked for input: {answer:?}");
    };
    let text = answer.content[0].as_text().unwrap().text.clone();
    (answer.is_error, text)
}

#[tokio::test]
async fn a_mistyped_action_is_unknown_whatever_the_caller_may_do() {
    for (service, action, listed) in [
        ("stash", "stash.lst", "stash.list"),
        ("stash", "list", "stash.list"),
        ("gateway", "lst", "gateway.list"),
        ("gateway", "gateway.lst", "gateway.list"),
        ("gateway", "gateway.loadout.lst", "gateway.loadout.list"),
        ("artifacts", "lst", "artifacts.list"),
    ] {
        // Only Linux has the Stash.
        if service == "stash" && !cfg!(target_os = "linux") {
            continue;
        }
        for scopes in [&["lab:admin"][..], &["lab"], &["lab:read"]] {
            let (failed, text) = call(scopes, service, action).await;
            assert_eq!(failed, Some(true), "{text}");
            let envelope: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(envelope["error"]["kind"], "unknown_action", "{text}");
            let valid = envelope["error"]["valid"].as_array().unwrap();
            for name in [listed, "help", "schema"] {
                assert!(valid.contains(&json!(name)), "{name} in {text}");
            }
        }
    }
}

/// The check for the name decides nothing else: an action that exists is still
/// refused to a caller who may not use it.
#[tokio::test]
async fn an_action_that_exists_keeps_its_own_refusal() {
    let (failed, text) = call(&["lab"], "gateway", "gateway.add").await;
    assert_eq!(failed, Some(true), "{text}");
    let envelope: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(envelope["error"]["kind"], "forbidden", "{text}");
}
