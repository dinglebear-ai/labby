//! `sessionConfigCompletions` finds the values `resolveSessionConfig` offers.

use super::*;

const INVALID_PARAMS: i64 = -32602;

async fn search(client: &mut Client, params: Value) -> Value {
    let mut all = json!({"channel": "ahp-root://"});
    for (key, value) in params.as_object().unwrap() {
        all[key] = value.clone();
    }
    client.call("sessionConfigCompletions", all).await
}

#[tokio::test]
async fn accounts_are_found_by_value_and_label() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let all = search(
        &mut alice,
        json!({"provider": "claude", "property": "account"}),
    )
    .await;
    assert_eq!(
        all["result"]["items"],
        json!([{"value": "personal", "label": "personal"}, {"value": "work", "label": "work"}]),
        "{all}"
    );
    let some = search(&mut alice, json!({"property": "account", "query": "WOR"})).await;
    assert_eq!(
        some["result"]["items"],
        json!([{"value": "work", "label": "work"}])
    );
    let none = search(&mut alice, json!({"property": "account", "query": "zzz"})).await;
    assert_eq!(none["result"], json!({"items": []}));
}

#[tokio::test]
async fn what_an_agent_offered_last_is_found_by_its_label() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes1").await;
    let found = search(&mut alice, json!({"property": "mode", "query": "Cod"})).await;
    assert_eq!(
        found["result"]["items"],
        json!([{"value": "code", "label": "Code"}]),
        "{found}"
    );
    // Another person's sessions say nothing here.
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    let other = search(&mut bob, json!({"property": "mode"})).await;
    assert_eq!(other["error"]["code"], INVALID_PARAMS, "{other}");
}

#[tokio::test]
async fn unknown_names_are_refused_with_the_reason() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let property = search(&mut alice, json!({"property": "nope"})).await;
    assert_eq!(property["error"]["code"], INVALID_PARAMS, "{property}");
    let why = property["error"]["message"].as_str().unwrap();
    assert!(why.contains("\"nope\""), "{why}");
    let provider = search(&mut alice, json!({"provider": "nope", "property": "mode"})).await;
    let code = ahp_types::errors::ahp_error_codes::PROVIDER_NOT_FOUND;
    assert_eq!(provider["error"]["code"], code, "{provider}");
}

#[tokio::test]
async fn a_list_too_long_for_the_schema_is_searched_whole() {
    let models: Vec<Value> = (0..600)
        .map(|n| json!({"value": format!("m{n}"), "name": format!("Model {n}")}))
        .collect();
    let result = json!({"configOptions": [
        {"id": "model", "name": "Model", "type": "select", "currentValue": "m0", "options": models},
    ]});
    let config = crate::map::config::session_config(&result).unwrap();
    let property = &config.schema.properties["model"];
    assert_eq!(property.r#enum.as_ref().unwrap().len(), 512);
    // The client is told that there is more to search for.
    assert_eq!(property.enum_dynamic, Some(true));

    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let dispatcher = host.dispatcher();
    let uri = "ahp-session:/s1";
    dispatcher.set_session_config(uri, config, &Default::default());
    dispatcher
        .update_meta(uri, |meta| {
            meta.insert("acpSession".to_owned(), result);
        })
        .unwrap();
    // A newer session whose agent still starts does not have the whole list.
    let _gate = provider.hold_starts();
    let create = json!({"channel": "ahp-session:/s2", "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", create).await;
    let found = search(
        &mut alice,
        json!({"property": "model", "query": "model 599"}),
    )
    .await;
    assert_eq!(
        found["result"]["items"],
        json!([{"value": "m599", "label": "Model 599"}]),
        "{found}"
    );
}
