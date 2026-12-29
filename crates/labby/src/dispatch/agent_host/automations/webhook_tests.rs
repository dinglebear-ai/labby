use serde_json::{Value, json};

use super::webhook_call;
use crate::dispatch::agent_host::mcp_tokens::static_token_tests::main_labby;

#[tokio::test]
async fn webhook_uses_the_gateway_only_when_the_owner_has_no_sign_in() {
    let fixture = main_labby().await;
    let answer = json!({"threadTimestamp": "first", "text": "Done"});
    let post = async || {
        webhook_call(
            &fixture.manager,
            "ana",
            "den::shared_tool",
            answer.as_object().unwrap().clone(),
        )
        .await
    };
    post().await.unwrap();

    // The upstream rejects Ana's own sign-in. Don't resend as the gateway.
    fixture.stored("ana", "personal").await;
    assert!(post().await.is_err());

    let requests = fixture.peer.received_requests().await.unwrap();
    assert!(requests.iter().any(|r| {
        r.headers
            .get("authorization")
            .is_some_and(|value| value == "Bearer personal")
    }));
    let posts: Vec<_> = requests
        .iter()
        .filter_map(|request| {
            let call = request.body_json::<Value>().ok()?;
            (call["method"] == "tools/call").then(|| call["params"]["arguments"].clone())
        })
        .collect();
    assert_eq!(posts, [answer]);
}
