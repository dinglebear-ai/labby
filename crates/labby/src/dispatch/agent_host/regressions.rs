use super::*;

#[tokio::test]
async fn a_token_that_only_resembles_a_reference_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let context = context(&dir);
    let add = |token: &str| {
        let params = json!({ "provider": "claude", "label": "x", "token": token });
        dispatch(&context, "agent_host.accounts.add", params)
    };
    // Read as a reference with the space around it gone, so its shape is
    // refused before `op` runs.
    for reference in [" op://Pool/item", "op://Pool/item\r\n"] {
        let error = add(reference).await.unwrap_err();
        let ToolError::InvalidParam { message, param } = &error else {
            panic!("{reference:?}: {error:?}");
        };
        assert_eq!(param, "token");
        assert!(message.starts_with("not a 1Password secret reference"));
    }
    for typo in [
        "OP://Pool/item/field",
        "op:/Pool",
        "\"op://Pool/item/field\"",
    ] {
        let error = add(typo).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{typo}");
        assert!(!format!("{error:?}").contains("Pool"), "{error:?}");
    }
    let listed = dispatch(&context, "agent_host.accounts.list", json!({}))
        .await
        .unwrap();
    assert_eq!(listed, json!([]));
    add(&format!(" {NOT_A_REAL_TOKEN}\n")).await.unwrap();
}

/// What is wrong with a request for chats is said before an agent starts,
/// and only the caller's own account on the machine's login will do.
#[tokio::test]
async fn chats_are_only_for_who_may_use_the_machines_login() {
    let dir = tempfile::tempdir().unwrap();
    let named = ["user-test".to_owned()];
    let accounts = open_accounts(&dir.path().join("agent-host"), &named, &BTreeMap::new()).unwrap();
    let (events, _received) = tokio::sync::mpsc::channel(1);
    let none = labby_agent_host::provider::LaunchSpec {
        command: "no-agent-here".into(),
        ..ProviderConfig::default().claude
    };
    let config = ProviderConfig {
        claude: none,
        ..ProviderConfig::default()
    };
    let runtime = Arc::new(AcpProviderRuntime::new(config, events.clone()));
    let host = Host::with_agents(
        AgentHostPreferences::default().limits(),
        labby_agent_host::host::default_agents(),
        SqliteSessionStore::memory().unwrap(),
        runtime,
        Arc::clone(&accounts),
        AcpMapper::new(events),
    );
    let mut context = AgentHostDispatchContext {
        owner: OwnerId::new("user-test"),
        accounts,
        links: peers::Links::new(None, "user-test", None),
        actor: None,
        caller: usage::UsageCaller::default(),
        devices: Ok(devices::Devices::open(dir.path(), "no-ssh-here".into()).unwrap()),
        approvals: Ok(approvals::at(dir.path())),
        host: Some(host),
        made_by: None,
        relay: None,
    };
    let add = json!({ "provider": "claude", "label": "here", "machine_login": true });
    let added = dispatch(&context, "agent_host.accounts.add", add).await;
    let id = added.unwrap()["account"]["id"].clone();
    for (action, params) in [
        ("list", json!({ "account_id": id, "limit": 0 })),
        ("list", json!({ "account_id": id, "limit": 201 })),
        ("list", json!({ "account_id": id, "limit": "10" })),
        ("import", json!({ "account_id": id })),
        ("import", json!({ "account_id": id, "ids": [] })),
        ("import", json!({ "account_id": id, "ids": "a" })),
        ("import", json!({ "account_id": id, "ids": [1] })),
    ] {
        let action = format!("agent_host.chats.{action}");
        let error = dispatch(&context, &action, params.clone()).await;
        assert_eq!(error.unwrap_err().kind(), "invalid_param", "{params}");
    }
    context.owner = OwnerId::new("user-other");
    for (action, params) in [
        ("agent_host.chats.list", json!({ "account_id": id })),
        (
            "agent_host.chats.import",
            json!({ "account_id": id, "ids": ["a"] }),
        ),
    ] {
        let error = dispatch(&context, action, params).await.unwrap_err();
        assert_eq!(error.kind(), "not_found");
    }
}

#[tokio::test]
async fn a_sign_in_with_claude_code_is_for_one_claude_account() {
    let dir = tempfile::tempdir().unwrap();
    let context = context(&dir);
    for (params, kind) in [
        (
            json!({ "provider": "codex", "label": "x" }),
            "invalid_param",
        ),
        (json!({ "provider": "claude" }), "missing_param"),
        (json!({ "account_id": "missing" }), "not_found"),
        (
            json!({ "account_id": "id-1", "label": "x" }),
            "invalid_param",
        ),
    ] {
        let mut params = params;
        params["method"] = json!("claude_code");
        let error = dispatch(&context, "agent_host.accounts.sign_in", params.clone())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), kind, "{params}");
    }
}
