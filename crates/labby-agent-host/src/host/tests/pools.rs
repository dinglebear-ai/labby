//! Sessions that ask for a pool.

use super::*;

/// "pool" stands for the account it names now, or for none.
#[derive(Clone)]
struct Pool(Arc<Mutex<Option<&'static str>>>);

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
        Accounts.resolve(owner, provider, account.as_ref()).await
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
    let (store, provider) = (Store::default(), Provider::default());
    let pool = Pool(Arc::new(Mutex::new(active)));
    let host = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        pool.clone(),
        Recorder::default(),
    );
    let mut alice = Client {
        conn: host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
    };
    alice.initialize("c1").await;
    let params = json!({
        "channel": "ahp-session:/s1",
        "provider": "claude",
        "workingDirectories": ["file:///tmp/work"],
        "config": {"account": "pool"},
    });
    let created = alice.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    (host, store, provider, pool, alice)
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
