//! What a Labby that links to this one may list and call, by who asks.
use super::member_access::{Gateway, gateway};
use crate::mcp::route_scope::McpRouteScope;
use rmcp::ServerHandler as _;
use rmcp::model::{CallToolRequestParams, CustomRequest};
use serde_json::{Value, json};

const KEY: &str = "ai.dinglebear.labby/linked";

impl Gateway {
    /// Ids that the linked list shows, or why there is none.
    async fn linked(&self, scopes: Option<&[&str]>, params: Value) -> Result<Vec<String>, String> {
        let request = CustomRequest::new("ai.dinglebear.labby/linked/list", Some(params));
        let answer = Box::pin(
            self.running
                .service()
                .on_custom_request(request, self.context(scopes)),
        )
        .await
        .map_err(|error| error.message.to_string())?
        .0;
        Ok(answer["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["kind"] == "tool")
            .map(|entry| {
                let text = |value: &Value| value.as_str().unwrap().to_owned();
                format!(
                    "{}::{}",
                    text(&entry["namespace"]),
                    text(&entry["tool"]["name"])
                )
            })
            .collect())
    }

    async fn marked(&self, scopes: Option<&[&str]>, id: &str, hops: u64) -> String {
        let mut request = CallToolRequestParams::new(id.to_owned());
        request.meta = serde_json::from_value(json!({ KEY: { "hops": hops } })).unwrap();
        let answer = Box::pin(
            self.running
                .service()
                .call_tool(request, self.context(scopes)),
        )
        .await;
        format!("{answer:?}")
    }
}

#[tokio::test]
async fn each_caller_lists_and_calls_what_codemode_shows_them() {
    let gateway = gateway(true, McpRouteScope::Root).await;
    let all = [
        "kept::kept_change",
        "kept::kept_tool",
        "lent::lent_change",
        "lent::lent_tool",
        "open::open_change",
        "open::open_tool",
    ];
    assert_eq!(gateway.linked(None, json!({})).await.unwrap(), all);
    // A member goes without the installation's own upstream, a reader also
    // without what can change something.
    for (scopes, listed) in [
        (["lab"], vec![all[2], all[3], all[4], all[5]]),
        (["lab:read"], vec![all[3], all[5]]),
    ] {
        assert_eq!(
            gateway.linked(Some(&scopes), json!({})).await.unwrap(),
            listed,
            "{scopes:?}"
        );
        for id in all {
            let answer = gateway.marked(Some(&scopes), id, 1).await;
            assert_eq!(
                answer.contains("-answered"),
                listed.contains(&id),
                "{scopes:?} {id}: {answer}"
            );
        }
    }
    let denied = gateway.linked(Some(&["other"]), json!({})).await;
    assert!(denied.is_err(), "{denied:?}");
    let answer = gateway.marked(Some(&["other"]), all[5], 1).await;
    assert!(!answer.contains("-answered"), "{answer}");
}

#[tokio::test]
async fn a_protected_route_lists_and_calls_only_its_own_upstreams() {
    let route = McpRouteScope::protected_subset("team", ["open"], Vec::<String>::new(), true);
    let gateway = gateway(true, route).await;
    let member: Option<&[&str]> = Some(&["lab"]);
    assert_eq!(
        gateway.linked(member, json!({})).await.unwrap(),
        ["open::open_change", "open::open_tool"]
    );
    let answer = gateway.marked(member, "open::open_tool", 1).await;
    assert!(answer.contains("open-answered"), "{answer}");
    let answer = gateway.marked(member, "lent::lent_tool", 1).await;
    assert!(!answer.contains("lent-answered"), "{answer}");
}

#[tokio::test]
async fn a_loop_ends() {
    let gateway = gateway(true, McpRouteScope::Root).await;
    // This Labby is already on the way there: it has nothing new to show.
    let own = labby_gateway::upstream::pool::linked_wire::instance_id();
    let listed = gateway.linked(None, json!({ "via": [own] })).await;
    assert_eq!(listed.unwrap(), Vec::<String>::new());
    let answer = gateway.marked(None, "open::open_tool", 9).await;
    assert!(answer.contains("check them for a loop"), "{answer}");
}

/// Without Code Mode, `tools/list` holds every tool already.
#[tokio::test]
async fn a_labby_without_code_mode_lists_nothing_extra() {
    let gateway = gateway(false, McpRouteScope::Root).await;
    let listed = gateway.linked(None, json!({})).await;
    assert_eq!(listed.unwrap(), Vec::<String>::new());
}
