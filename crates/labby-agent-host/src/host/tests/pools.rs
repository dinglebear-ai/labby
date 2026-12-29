//! Sessions that ask for a pool.

use super::*;

/// "pool" stands for the account it names now, or for none.
/// A chat that reaches a limit goes on under "personal" when `1` is set, unless
/// it seems to have begun before `2`, when the login was first picked.
#[derive(Clone)]
struct Pool(
    Arc<Mutex<Option<&'static str>>>,
    Arc<Mutex<bool>>,
    Arc<Mutex<Option<Instant>>>,
);

impl AccountResolver for Pool {
    async fn resolve(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Result<AccountLaunch> {
        let active = *self.0.lock().unwrap();
        let account = match requested.map(AccountId::as_str) {
            Some("pool") => Some(AccountId::new(active.ok_or_else(|| {
                crate::AgentHostError::NotFound("an account in the pool".into())
            })?)),
            _ => requested.cloned(),
        };
        self.2.lock().unwrap().get_or_insert_with(Instant::now);
        Accounts.resolve(owner, provider, account.as_ref()).await
    }

    async fn label_of(&self, _: &OwnerId, account: &AccountId) -> Option<String> {
        Some(format!("my {account}"))
    }

    async fn login_refused(&self, _: &OwnerId, account: &AccountId, why: &str) -> Option<String> {
        Some(format!("{why}: sign in to {account} again"))
    }

    async fn after_limit(
        &self,
        _: &OwnerId,
        account: &AccountId,
        began: Instant,
    ) -> Result<Option<crate::LimitReached>> {
        let of_this_login = self.2.lock().unwrap().is_some_and(|picked| began >= picked);
        Ok(
            (of_this_login && *self.1.lock().unwrap()).then(|| crate::LimitReached {
                account: account.to_string(),
                pool: "main".into(),
                next: (account.as_str() != "personal")
                    .then(|| (AccountId::new("personal"), "Personal".into())),
                first_free: None,
            }),
        )
    }
}

async fn pooled(
    active: Option<&'static str>,
) -> (
    Host<Store, Provider, Pool, Recorder>,
    Store,
    Provider,
    Pool,
    Client,
) {
    let (host, store, provider, pool, alice, _) = recorded(active, "s1").await;
    (host, store, provider, pool, alice)
}

async fn recorded(
    active: Option<&'static str>,
    session: &str,
) -> (
    Host<Store, Provider, Pool, Recorder>,
    Store,
    Provider,
    Pool,
    Client,
    Recorder,
) {
    let (store, provider, recorder) = (Store::default(), Provider::default(), Recorder::default());
    let pool = Pool(Arc::new(Mutex::new(active)), Arc::default(), Arc::default());
    let host = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        pool.clone(),
        recorder.clone(),
    );
    let mut alice = Client {
        conn: host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    alice.initialize("c1").await;
    let params = json!({
        "channel": format!("ahp-session:/{session}"),
        "provider": "codex",
        "workingDirectories": ["file:///tmp/work"],
        "config": {"account": "pool"},
    });
    let created = alice.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    (host, store, provider, pool, alice, recorder)
}

#[tokio::test]
async fn a_session_stays_on_the_account_its_pool_gave_it() {
    let (host, store, provider, pool, mut alice) = pooled(Some("work")).await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let stored = store.0.lock().unwrap()[&SessionId::new("s1")].clone();
    assert_eq!(stored.account, Some(AccountId::new("work")));

    *pool.0.lock().unwrap() = Some("personal");
    let fork = json!({"channel": "ahp-session:/s2",
        "_meta": {"acp": {"fork": {"session": "ahp-session:/s1"}}}});
    let answer = alice.call("createSession", fork).await;
    assert!(answer.get("error").is_none(), "{answer}");
    provider_saw(&provider, "start s2 /tmp/work None work").await;

    // Its agent stops, and the next message starts it again.
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let exited = ProviderEvent::Exited {
        session_id: SessionId::new("s1"),
        reason: "killed".into(),
    };
    events.send(exited).await.unwrap();
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"].clone();
    for _ in 0..200 {
        if host.dispatcher().lock().sessions["ahp-session:/s1"].exits == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    alice.dispatch(chat.as_str().unwrap(), 1, turn("t1")).await;
    provider_saw(&provider, "start s1 /tmp/work Some(\"acp-s1\") work").await;
}

/// Its pool was empty, so it must not run under the default account instead.
#[tokio::test]
async fn a_session_that_never_started_is_not_started_by_a_message() {
    let (_host, _, provider, _, mut alice) = pooled(None).await;
    assert!(!wait_ready(&mut alice, "ahp-session:/s1").await);
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"].clone();
    let steer = json!({"type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": "go on", "origin": {"kind": "user"}}});
    alice.dispatch(chat.as_str().unwrap(), 1, steer).await;
    alice
        .wait(|m| m.to_string().contains("the session never started"))
        .await;
    assert_eq!(provider.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_session_whose_turn_is_refused_at_a_limit_moves_once_to_the_next_account() {
    let (host, store, provider, pool, mut alice, recorder) = recorded(Some("work"), "s1").await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let refused = |data: Value| ProviderEvent::Notification {
        session_id: SessionId::new("s1"),
        method: crate::provider::RATE_LIMITED_METHOD.into(),
        params: json!({"error": data}),
    };
    let quota = || refused(json!({"code": -32003, "data": {"rateLimit": null}}));
    let account = || {
        store.0.lock().unwrap()[&SessionId::new("s1")]
            .account
            .clone()
    };
    let closes = || {
        provider
            .calls()
            .iter()
            .filter(|call| *call == "close s1")
            .count()
    };
    let settle = || tokio::time::sleep(Duration::from_millis(200));

    // No pool of its switches.
    events.send(quota()).await.unwrap();
    settle().await;
    // A limit that work goes on beyond.
    *pool.1.lock().unwrap() = true;
    let warned = json!({"code": -32000, "data": {"rateLimit": {"status": "allowed_warning"}}});
    events.send(refused(warned)).await.unwrap();
    settle().await;
    assert_eq!((account(), closes()), (Some(AccountId::new("work")), 0));

    // A title of a client's own goes along.
    let named = json!({"type": "session/titleChanged", "title": "Mine"});
    alice.dispatch("ahp-session:/s1", 1, named).await;
    provider_saw(&provider, "title acp-s1 Mine work").await;
    settle().await;
    // It moves when the turn is over, and only once for two refusals.
    recorder.0.lock().unwrap().push("working".into());
    events.send(quota()).await.unwrap();
    events.send(quota()).await.unwrap();
    settle().await;
    assert_eq!(closes(), 0);
    recorder.0.lock().unwrap().clear();
    provider_saw(&provider, "close s1").await;
    settle().await;
    let seen = recorder.0.lock().unwrap().clone();
    let notices = seen.iter().filter(|event| event.contains("notice"));
    assert_eq!(notices.count(), 1);
    assert_eq!(account(), Some(AccountId::new("personal")));
    // The next one has nowhere to go.
    events.send(quota()).await.unwrap();
    settle().await;
    assert_eq!((account(), closes()), (Some(AccountId::new("personal")), 1));

    // A client that follows it is told of the new account, and one that opens
    // it now sees it.
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let shown = &snapshot["result"]["snapshot"]["state"];
    assert_eq!(shown["_meta"]["account"], "personal", "{shown}");
    let chat = shown["defaultChat"].clone();
    alice.dispatch(chat.as_str().unwrap(), 2, turn("t1")).await;
    provider_saw(&provider, "start s1 /tmp/work Some(\"acp-s1\") personal").await;
    provider_saw(&provider, "title acp-s1 Mine personal").await;
}

/// The running agent read the old login, so only a new one takes the next.
#[tokio::test]
async fn a_refused_login_is_named_in_the_chat_and_the_next_message_starts_the_agent_again() {
    let (host, _, provider, _, mut alice, recorder) = recorded(Some("work"), "s1").await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let answer = |params: Value| ProviderEvent::Notification {
        session_id: SessionId::new("s1"),
        method: crate::map::PROMPT_RESULT_METHOD.into(),
        params,
    };
    let settle = || tokio::time::sleep(Duration::from_millis(200));
    let closes = || {
        let calls = provider.calls();
        calls.iter().filter(|call| *call == "close s1").count()
    };
    let last = || recorder.0.lock().unwrap().last().cloned().unwrap();

    // Another error stays as it is.
    let other = "agent provider failed: not now";
    events
        .send(answer(json!({"turnId": "t0", "error": other})))
        .await
        .unwrap();
    settle().await;
    assert!(last().contains("not now"), "{}", last());
    assert_eq!(closes(), 0);

    let v1 = "agent provider failed: Authentication required";
    events
        .send(answer(
            json!({"turnId": "t0", "error": v1, "loginRefused": "revoked"}),
        ))
        .await
        .unwrap();
    provider_saw(&provider, "close s1").await;
    settle().await;
    assert!(
        last().contains("revoked: sign in to work again"),
        "{}",
        last()
    );
    assert!(provider.calls().contains(&"retire s1".to_owned()));
    assert!(!last().contains("Authentication required"), "{}", last());

    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"].clone();
    alice.dispatch(chat.as_str().unwrap(), 1, turn("t1")).await;
    provider_saw(&provider, "start s1 /tmp/work Some(\"acp-s1\") work").await;
    settle().await;

    // ACP v2 has it in an answer that is no error itself.
    let v2 = json!({"stopReason": "error",
        "error": {"code": -32000, "message": "Authentication required"}});
    events
        .send(answer(json!({"turnId": "t1", "result": v2})))
        .await
        .unwrap();
    settle().await;
    assert!(last().contains("sign in to work again"), "{}", last());
    assert_eq!(closes(), 2);
}

/// A session can be under another account than the person thinks, as after a
/// move, so the refusal says which one it is about.
#[tokio::test]
async fn a_turn_refused_at_a_limit_says_whose_it_is() {
    let (host, _, _, _, mut alice, recorder) = recorded(Some("work"), "s1").await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let v1 =
        json!({"turnId": "t0", "error": "agent provider failed: Weekly limit.", "atLimit": true});
    // ACP v2 has it in an answer that is no error itself.
    let v2 = json!({"turnId": "t0", "result": {"stopReason": "error",
        "error": {"code": -32003, "message": "Weekly limit"}}});
    let other = json!({"turnId": "t0", "error": "agent provider failed: Weekly limit"});
    for (params, is_named) in [(v1, true), (v2, true), (other, false)] {
        let count = recorder.0.lock().unwrap().len();
        let answer = ProviderEvent::Notification {
            session_id: SessionId::new("s1"),
            method: crate::map::PROMPT_RESULT_METHOD.into(),
            params,
        };
        events.send(answer).await.unwrap();
        for _ in 0..200 {
            if recorder.0.lock().unwrap().len() > count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let last = recorder.0.lock().unwrap().last().cloned().unwrap();
        assert!(last.contains("Weekly limit"), "{last}");
        let named = last.contains("Weekly limit. This chat runs on your account `my work`");
        assert_eq!(named, is_named, "{last}");
    }
}

fn quota(session: &str, of: Option<&str>) -> ProviderEvent {
    ProviderEvent::Notification {
        session_id: SessionId::new(session),
        method: crate::provider::AGENT_STATE_METHOD.into(),
        params: json!({"sessionId": of, "error": {"code": -32003}}),
    }
}

/// `spoil` breaks one step of the move; the session then goes on where it was.
async fn stays(session: &str, spoil: impl Fn(&Store, &Recorder), of: Option<&str>) -> String {
    let (host, store, provider, pool, mut alice, recorder) = recorded(Some("work"), session).await;
    let uri = format!("ahp-session:/{session}");
    assert!(wait_ready(&mut alice, &uri).await);
    *pool.1.lock().unwrap() = true;
    spoil(&store, &recorder);
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    events.send(quota(session, of)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let closed = provider.calls().contains(&format!("close {session}"));
    store.2.store(false, std::sync::atomic::Ordering::SeqCst);
    let snapshot = alice.call("subscribe", json!({"channel": uri})).await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"].clone();
    if closed {
        alice.dispatch(chat.as_str().unwrap(), 1, turn("t1")).await;
        let again = format!("start {session} /tmp/work Some(\"acp-{session}\") work");
        provider_saw(&provider, &again).await;
    }
    let seen = recorder.0.lock().unwrap();
    let said = seen.iter().filter(|event| event.contains("notice"));
    format!("{closed} {}", said.cloned().collect::<String>())
}

#[tokio::test]
async fn a_session_that_cannot_move_goes_on_under_its_account() {
    let unwritable = |store: &Store, _: &Recorder| {
        store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let nothing = |_: &Store, _: &Recorder| {};
    for said in [
        stays("s1", unwritable, None).await,
        // Its agent does not say that it closed.
        stays("stuck1", nothing, None).await,
    ] {
        assert!(
            said.starts_with("true") && said.contains("could not move to Personal"),
            "{said}"
        );
    }
}

#[tokio::test]
async fn an_agent_at_work_is_not_stopped_at_a_limit() {
    let working = |_: &Store, recorder: &Recorder| {
        recorder.0.lock().unwrap().push("working".into());
    };
    assert_eq!(stays("s1", working, None).await, "false ");
    // Nor when a subagent of its was refused.
    assert_eq!(stays("s1", |_, _| {}, Some("child")).await, "false ");
}

/// Each chat of a session has an agent of its own, and only one was refused.
#[tokio::test]
async fn an_added_chat_moves_by_itself_and_later_ones_follow_the_first() {
    let (host, store, provider, pool, mut alice, _) = recorded(Some("work"), "s1").await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let mut add = async |chat: &str| {
        let before = store.0.lock().unwrap().clone();
        let params = json!({"channel": "ahp-session:/s1", "chat": chat});
        let answer = alice.call("createChat", params).await;
        assert!(answer.get("error").is_none(), "{answer}");
        let added = store.0.lock().unwrap().clone();
        let mut added = added.into_keys().filter(|id| !before.contains_key(id));
        added.next().unwrap()
    };
    let account = |id: &SessionId| {
        let stored = store.0.lock().unwrap()[id].clone();
        stored.account.unwrap().to_string()
    };
    let first = SessionId::new("s1");
    let second = add("ahp-chat:/two").await;
    assert_eq!(account(&second), "work");

    *pool.1.lock().unwrap() = true;
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    events.send(quota(second.as_str(), None)).await.unwrap();
    provider_saw(&provider, &format!("close {second}")).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        (account(&first), account(&second)),
        ("work".into(), "personal".into())
    );
    assert!(!provider.calls().contains(&"close s1".to_owned()));

    events.send(quota("s1", None)).await.unwrap();
    provider_saw(&provider, "close s1").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(account(&first), "personal");
    let third = add("ahp-chat:/three").await;
    assert_eq!(account(&third), "personal");
}

/// What the old account's agent said last must not count against the new one.
#[tokio::test]
async fn a_late_refusal_of_the_old_agent_is_not_the_new_accounts() {
    #[derive(Clone)]
    struct Three(Arc<Mutex<Vec<String>>>);
    impl AccountResolver for Three {
        async fn resolve(
            &self,
            owner: &OwnerId,
            provider: ProviderKind,
            requested: Option<&AccountId>,
        ) -> Result<AccountLaunch> {
            Accounts.resolve(owner, provider, requested).await
        }
        fn note_update(&self, account: &AccountId, _: Instant, _: &Value) {
            self.0.lock().unwrap().push(format!("noted {account}"));
        }
        async fn after_limit(
            &self,
            _: &OwnerId,
            account: &AccountId,
            _: Instant,
        ) -> Result<Option<crate::LimitReached>> {
            self.0.lock().unwrap().push(format!("refused {account}"));
            let next = if account.as_str() == "work" {
                "personal"
            } else {
                "third"
            };
            Ok(Some(crate::LimitReached {
                account: account.to_string(),
                pool: "main".into(),
                next: Some((AccountId::new(next), next.into())),
                first_free: None,
            }))
        }
    }
    let (store, provider, recorder) = (Store::default(), Provider::default(), Recorder::default());
    let accounts = Three(Arc::default());
    let host = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        accounts.clone(),
        recorder,
    );
    let mut alice = Client {
        conn: host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    alice.initialize("c1").await;
    let params = json!({"channel": "ahp-session:/s1", "provider": "codex",
        "workingDirectories": ["file:///tmp/work"], "config": {"account": "work"}});
    alice.call("createSession", params).await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    events.send(quota("s1", None)).await.unwrap();
    provider_saw(&provider, "close s1").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The same agent's, read only now. No agent has started since.
    events.send(quota("s1", None)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let account = store.0.lock().unwrap()[&SessionId::new("s1")]
        .account
        .clone();
    assert_eq!(
        account,
        Some(AccountId::new("personal")),
        "{:?}",
        accounts.0
    );
    let seen = accounts.0.lock().unwrap().join(" ");
    assert!(!seen.contains("personal"), "{seen}");
}

/// A delete waits for a move, whose copy it would miss, and then deletes what
/// is left with the first account though the newest was removed.
#[tokio::test]
async fn a_moving_session_is_deleted_from_every_account_once_it_moved() {
    /// Whether the pool was asked, whether it answers, and whether "personal"
    /// was removed.
    #[derive(Clone, Default)]
    struct Slow(Arc<Mutex<(bool, bool, bool)>>);
    impl AccountResolver for Slow {
        async fn resolve(
            &self,
            owner: &OwnerId,
            provider: ProviderKind,
            requested: Option<&AccountId>,
        ) -> Result<AccountLaunch> {
            if self.0.lock().unwrap().2 && requested == Some(&AccountId::new("personal")) {
                return Err(crate::AgentHostError::NotFound("account personal".into()));
            }
            Accounts.resolve(owner, provider, requested).await
        }
        async fn after_limit(
            &self,
            _: &OwnerId,
            account: &AccountId,
            _: Instant,
        ) -> Result<Option<crate::LimitReached>> {
            self.0.lock().unwrap().0 = true;
            while !self.0.lock().unwrap().1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok(Some(crate::LimitReached {
                account: account.to_string(),
                pool: "main".into(),
                next: Some((AccountId::new("personal"), "Personal".into())),
                first_free: None,
            }))
        }
        async fn copies(
            &self,
            owner: &OwnerId,
            provider: ProviderKind,
            account: &AccountId,
            _: &str,
            _: &[String],
        ) -> Result<Vec<AccountLaunch>> {
            assert_eq!(account.as_str(), "personal");
            let work = AccountId::new("work");
            Ok(vec![self.resolve(owner, provider, Some(&work)).await?])
        }
    }
    let (store, provider, recorder) = (Store::default(), Provider::default(), Recorder::default());
    let accounts = Slow::default();
    let host = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        accounts.clone(),
        recorder,
    );
    let mut alice = Client {
        conn: host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    alice.initialize("c1").await;
    let params = json!({"channel": "ahp-session:/s1", "provider": "codex",
        "workingDirectories": ["file:///tmp/work"], "config": {"account": "work"}});
    alice.call("createSession", params).await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    events.send(quota("s1", None)).await.unwrap();
    while !accounts.0.lock().unwrap().0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let deletes = || {
        let calls = provider.calls();
        calls
            .iter()
            .filter(|call| call.starts_with("delete "))
            .count()
    };
    let delete = json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"delete": true}}});
    let refused = alice.call("disposeSession", delete.clone()).await;
    assert!(
        refused.to_string().contains("moving to another account"),
        "{refused}"
    );
    assert_eq!(deletes(), 0);

    accounts.0.lock().unwrap().1 = true;
    provider_saw(&provider, "close s1").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    accounts.0.lock().unwrap().2 = true;
    let deleted = alice.call("disposeSession", delete).await;
    assert!(deleted.get("error").is_none(), "{deleted}");
    assert_eq!(deletes(), 1);
}
