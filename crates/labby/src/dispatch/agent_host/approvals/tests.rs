use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use labby_agent_host::OwnerId;
use labby_agent_host::accounts::Accounts;
use labby_auth::upstream::encryption::load_key;
use serde_json::{Value, json};

use super::{at, changes};
use crate::dispatch::agent_host::{
    ACTIONS, AgentHostDispatchContext, InstallationSealer, dispatch, peers, usage,
};
use crate::dispatch::error::ToolError;

fn context(folder: &std::path::Path, owner: &str) -> AgentHostDispatchContext {
    std::fs::create_dir_all(folder.join("labby/agent-host")).unwrap();
    std::fs::create_dir_all(folder.join("app/.git")).unwrap();
    let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
    let accounts = Accounts::memory(folder.join("codex"), Arc::new(InstallationSealer(key)));
    AgentHostDispatchContext {
        owner: OwnerId::new(owner),
        accounts: Arc::new(accounts.unwrap()),
        made_by: None,
        relay: None,
        links: peers::Links::new(None, owner, None),
        actor: None,
        caller: usage::UsageCaller::default(),
        devices: Err(ToolError::internal_message("no devices here")),
        approvals: Ok(at(&folder.join("labby"))),
        host: None,
    }
}

async fn act(
    context: &AgentHostDispatchContext,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    dispatch(context, &format!("agent_host.approvals.{action}"), params).await
}

#[tokio::test]
async fn a_rule_and_a_folder_are_added_switched_and_removed() {
    let folder = tempfile::tempdir().unwrap();
    let me = context(folder.path(), "made-up-me");
    let empty = act(&me, "list", json!({})).await.unwrap();
    assert_eq!(
        empty,
        json!({"rules": [], "folders": [], "agents": ["claude"]})
    );

    let new = json!({"tool": "Bash", "match": "git status", "made_in": "made-up app"});
    let rule = act(&me, "add", new).await.unwrap();
    assert_eq!(
        (&rule["match"], &rule["on"]),
        (&json!("git status"), &json!(true))
    );
    assert_eq!(
        (&rule["agent"], &rule["made_in"]),
        (&json!("claude"), &json!("made-up app"))
    );
    let trusted = act(&me, "add", json!({"folder": folder.path().join("app")}))
        .await
        .unwrap();

    let off = json!({"id": rule["id"], "on": false});
    act(&me, "set", off).await.unwrap();
    act(&me, "set", json!({"folder": trusted["path"], "on": false}))
        .await
        .unwrap();
    let list = act(&me, "list", json!({})).await.unwrap();
    assert_eq!(
        (&list["rules"][0]["on"], &list["folders"][0]["on"]),
        (&json!(false), &json!(false))
    );
    // Each person has their own.
    let other = context(folder.path(), "made-up-other");
    assert_eq!(act(&other, "list", json!({})).await.unwrap(), empty);
    let theirs = act(&other, "remove", json!({"id": rule["id"]})).await;
    assert_eq!(theirs.unwrap_err().kind(), "not_found");

    act(&me, "remove", json!({"id": rule["id"]})).await.unwrap();
    act(&me, "remove", json!({"folder": trusted["path"]}))
        .await
        .unwrap();
    assert_eq!(act(&me, "list", json!({})).await.unwrap(), empty);
}

#[tokio::test]
async fn what_is_unclear_or_unsafe_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let me = context(folder.path(), "made-up-me");
    for (action, params) in [
        ("add", json!({})),
        ("add", json!({"tool": "Bash", "folder": "/x"})),
        ("add", json!({"tool": "Bash"})),
        ("add", json!({"tool": "Bash", "match": "sudo ls"})),
        (
            "add",
            json!({"tool": "Bash", "match": "git status", "agent": "codex"}),
        ),
        ("add", json!({"folder": "/"})),
        ("add", json!({"folder": folder.path().join("app/.git")})),
        ("add", json!({"folder": folder.path().join("labby")})),
        ("set", json!({"on": true})),
        ("set", json!({"id": "a", "folder": "/x", "on": true})),
        ("set", json!({"id": "a", "on": "yes"})),
        ("remove", json!({})),
        ("import", json!({"rules": "all"})),
    ] {
        let refused = act(&me, action, params.clone()).await.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param", "{action} {params}");
    }
    let unsaid = act(&me, "set", json!({"id": "a"})).await.unwrap_err();
    assert_eq!(unsaid.kind(), "missing_param");
    let odd = act(&me, "made-up", json!({})).await.unwrap_err();
    assert_eq!(odd.kind(), "unknown_action");
}

#[tokio::test]
async fn an_import_says_what_it_left_out() {
    let folder = tempfile::tempdir().unwrap();
    let me = context(folder.path(), "made-up-me");
    let given = json!({
        "rules": [{"tool": "Bash", "match": "git log", "on": true, "made": 5}, {"tool": "WebFetch", "match": "", "on": true}],
        "made_in": "made-up app",
    });
    let done = act(&me, "import", given).await.unwrap();
    assert_eq!(
        (&done["rules"], &done["skipped"][0]["what"]),
        (&json!(1), &json!("WebFetch"))
    );
    let list = act(&me, "list", json!({})).await.unwrap();
    assert_eq!(list["rules"][0]["made_in"], "made-up app");
}

#[test]
fn every_action_but_the_list_needs_a_person_who_signed_in() {
    let mine = ACTIONS
        .iter()
        .filter(|spec| spec.name.starts_with(super::PREFIX));
    let (changing, rest): (Vec<_>, Vec<_>) =
        mine.partition(|spec| changes(spec.name, &Value::Null));
    assert!(
        changing
            .iter()
            .chain(&rest)
            .all(|spec: &&labby_primitives::action::ActionSpec| spec.requires_admin)
    );
    assert_eq!(
        rest.iter().map(|spec| spec.name).collect::<Vec<_>>(),
        ["agent_host.approvals.list"]
    );
    assert_eq!(changing.len(), 4);
    // One that is added later counts as a change too.
    assert!(
        changes("agent_host.approvals.made-up", &Value::Null)
            && !changes("agent_host.accounts.add", &Value::Null)
    );
}
