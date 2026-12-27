//! `authenticate`: this host asks for no sign-in, says so, and never repeats
//! the token.

use super::*;

const TOKEN: &str = "sk-very-secret-1234567890";

async fn refused(client: &mut Client, params: Value) -> String {
    let answer = client.call("authenticate", params).await;
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert!(!answer.to_string().contains(TOKEN), "{answer}");
    answer["error"]["message"].as_str().unwrap().to_owned()
}

fn sign_in(changes: Value) -> Value {
    let mut params =
        json!({"channel": "ahp-root://", "resource": "https://api.example.com", "token": TOKEN});
    for (key, value) in changes.as_object().unwrap() {
        params[key] = value.clone();
    }
    params
}

#[tokio::test]
async fn a_token_nobody_asked_for_is_refused_with_the_reason() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let why = refused(&mut alice, sign_in(json!({}))).await;
    assert!(why.contains("Labby account"), "{why}");
    // Taking a token back is refused too: there is none.
    let why = refused(&mut alice, sign_in(json!({"token": ""}))).await;
    assert!(why.contains("Labby account"), "{why}");
}

#[tokio::test]
async fn a_token_for_an_mcp_server_needs_one_that_asks() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let mut target =
        json!({"kind": "mcpServer", "session": "ahp-session:/s1", "customizationId": "x"});
    let why = refused(&mut alice, sign_in(json!({"target": target}))).await;
    assert!(why.contains("MCP server"), "{why}");
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    let hidden = refused(&mut bob, sign_in(json!({"target": target}))).await;
    target["session"] = json!("ahp-session:/none");
    let none = refused(&mut bob, sign_in(json!({"target": target}))).await;
    assert_eq!(hidden, none);
}

#[tokio::test]
async fn a_malformed_sign_in_never_repeats_its_token() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    for bad in [
        json!({"expiresIn": TOKEN}),
        json!({"expiresIn": 0}),
        json!({"accountId": ""}),
        json!({"resource": ""}),
        json!({"channel": "ahp-session:/s1"}),
        json!({"channel": TOKEN}),
        json!({"resource": TOKEN}),
        json!({"scopes": TOKEN}),
        json!({"target": {"kind": TOKEN}}),
        json!({"token": {"value": TOKEN}}),
        json!({"token": [TOKEN]}),
    ] {
        refused(&mut alice, sign_in(bad)).await;
    }
    // Serde says a number back when it wanted a string.
    let number = alice
        .call("authenticate", sign_in(json!({"token": 987_654_321})))
        .await;
    assert!(!number.to_string().contains("987654321"), "{number}");
}
