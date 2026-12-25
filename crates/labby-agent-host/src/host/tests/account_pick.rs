//! The account a client picks for a session, and the one it is shown.

use super::*;

const S1: &str = "ahp-session:/s1";

fn asks(channel: &str, provider: &str, config: Value) -> Value {
    json!({"channel": channel, "provider": provider,
        "workingDirectories": ["file:///tmp/work"], "config": config})
}

async fn state(client: &mut Client, uri: &str) -> Value {
    let answer = client.call("subscribe", json!({"channel": uri})).await;
    assert!(answer.get("error").is_none(), "{answer}");
    answer["result"]["snapshot"]["state"].clone()
}

#[tokio::test]
async fn an_account_that_is_not_an_id_is_refused_and_starts_nothing() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    for bad in [
        json!({"id": "work"}),
        json!(["work"]),
        json!(5),
        json!(true),
        json!(""),
    ] {
        let params = asks(S1, "claude", json!({"account": bad}));
        let refused = alice.call("createSession", params).await;
        assert_eq!(refused["error"]["code"], -32602, "{bad}: {refused}");
        let why = refused["error"]["message"].as_str().unwrap();
        assert!(why.contains("config.account"), "{why}");
    }
    assert_eq!(provider.calls(), Vec::<String>::new());

    // The id is still free, and `null` picks no account.
    let params = asks(S1, "claude", json!({"account": null}));
    let created = alice.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    provider_saw(&provider, "start s1 /tmp/work None default").await;

    let mut fork = asks("ahp-session:/s2", "claude", json!({"account": {"id": "x"}}));
    fork["_meta"] = json!({"acp": {"fork": {"session": S1}}});
    assert!(wait_ready(&mut alice, S1).await);
    let refused = alice.call("createSession", fork).await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
}

#[tokio::test]
async fn a_session_names_its_account_also_after_a_restart() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    for (uri, config, account) in [
        (S1, json!({"account": "work"}), "work"),
        ("ahp-session:/s2", json!({}), "default"),
    ] {
        alice
            .call("createSession", asks(uri, "claude", config))
            .await;
        assert!(wait_ready(&mut alice, uri).await);
        assert_eq!(state(&mut alice, uri).await["_meta"]["account"], account);
    }
    // The agent of an added chat can be another provider's, with its own.
    let chat = json!({"channel": S1, "chat": "ahp-chat:/two", "provider": "codex"});
    let created = alice.call("createChat", chat).await;
    assert!(created.get("error").is_none(), "{created}");
    let chats = |state: &Value| state["_meta"]["chats"]["ahp-chat:/two"]["account"].clone();
    assert_eq!(chats(&state(&mut alice, S1).await), "default");

    let again = Host::new(
        Limits::default(),
        store,
        provider,
        Accounts,
        Recorder::default(),
    );
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c2").await;
    let shown = state(&mut alice, S1).await;
    assert_eq!(shown["_meta"]["account"], "work", "{shown}");
    assert_eq!(chats(&shown), "default", "{shown}");
    let mut bob = Client::new(&again, "bob");
    bob.initialize("b1").await;
    let hidden = bob.call("subscribe", json!({"channel": S1})).await;
    assert!(hidden.get("error").is_some(), "{hidden}");
}

#[tokio::test]
async fn an_agent_with_its_own_login_names_no_account() {
    let own = ProviderKind::from_name("pick-test").unwrap();
    let host = Host::with_agents(
        Limits::default(),
        crate::host::agent_info(own, "Own", "Its own login")
            .into_iter()
            .collect(),
        Store::default(),
        Provider::default(),
        Accounts,
        Recorder::default(),
    );
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call("createSession", asks(S1, "pick-test", json!({})))
        .await;
    assert!(wait_ready(&mut alice, S1).await);
    let shown = state(&mut alice, S1).await;
    assert!(shown["_meta"].get("account").is_none(), "{shown}");
}

/// The first account is gone: its id stays shown, since no other took over.
#[derive(Clone)]
struct Gone;

impl AccountResolver for Gone {
    async fn resolve(
        &self,
        _: &OwnerId,
        _: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Result<AccountLaunch> {
        Err(crate::AgentHostError::NotFound(format!("{requested:?}")))
    }
}

#[tokio::test]
async fn a_session_whose_account_was_removed_still_names_it() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    alice
        .call(
            "createSession",
            asks(S1, "claude", json!({"account": "work"})),
        )
        .await;
    assert!(wait_ready(&mut alice, S1).await);

    let again = Host::new(
        Limits::default(),
        store,
        provider.clone(),
        Gone,
        Recorder::default(),
    );
    let mut alice = Client {
        conn: again.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    alice.initialize("c2").await;
    let chat = state(&mut alice, S1).await["defaultChat"].clone();
    state(&mut alice, chat.as_str().unwrap()).await;
    let before = provider.calls();
    alice.dispatch(chat.as_str().unwrap(), 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/error")).await;
    assert_eq!(provider.calls(), before);
    assert_eq!(state(&mut alice, S1).await["_meta"]["account"], "work");
}

#[tokio::test]
async fn a_moved_chat_takes_its_account_along() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    const S2: &str = "ahp-session:/s2";
    const TWO: &str = "ahp-chat:/two";
    for (uri, account) in [(S1, "work"), (S2, "personal")] {
        let params = asks(uri, "claude", json!({"account": account}));
        alice.call("createSession", params).await;
        assert!(wait_ready(&mut alice, uri).await);
    }
    let chat = json!({"channel": S1, "chat": TWO});
    let created = alice.call("createChat", chat).await;
    assert!(created.get("error").is_none(), "{created}");
    let shown = state(&mut alice, S1).await;
    assert_eq!(shown["_meta"]["chats"][TWO]["account"], "work", "{shown}");

    let to = json!({"channel": TWO, "destination": {"kind": "session", "session": S2}});
    let moved = alice.call("moveChat", to).await;
    assert!(moved.get("error").is_none(), "{moved}");
    let left = state(&mut alice, S1).await;
    assert!(left["_meta"].get("chats").is_none(), "{left}");
    let into = state(&mut alice, S2).await;
    assert_eq!(into["_meta"]["account"], "personal", "{into}");
    assert_eq!(into["_meta"]["chats"][TWO]["account"], "work", "{into}");

    let out = json!({"channel": TWO, "destination": {"kind": "newSession"}});
    let moved = alice.call("moveChat", out).await;
    let new = moved["result"]["session"].as_str().unwrap().to_owned();
    assert_eq!(state(&mut alice, &new).await["_meta"]["account"], "work");
}
