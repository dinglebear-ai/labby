//! What an agent offers is known before a person's first session with it.

#![allow(clippy::panic)] // a test's own failure

use super::automations::Gate;
use super::*;
use crate::host::Admission;
use crate::store::SqliteSessionStore;
use crate::{Result, UsableAccount};

struct PlainSealer;

impl crate::accounts::SecretSealer for PlainSealer {
    fn seal(&self, _: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
        Ok(secret.to_vec())
    }
    fn open(&self, _: &[u8], sealed: &[u8]) -> Result<SecretValue> {
        Ok(SecretValue::new(
            String::from_utf8(sealed.to_vec()).unwrap(),
        ))
    }
}

/// Accounts by owner, each with what stands for its sign-in. The first one of
/// an owner is the default.
#[derive(Clone, Default)]
struct Signed(Arc<Mutex<Vec<(&'static str, &'static str, &'static str)>>>);

impl Signed {
    fn of(accounts: &[(&'static str, &'static str, &'static str)]) -> Self {
        Self(Arc::new(Mutex::new(accounts.to_vec())))
    }
}

impl AccountResolver for Signed {
    async fn resolve(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Result<AccountLaunch> {
        let account = self.runs_under(owner, provider, requested).await;
        Ok(AccountLaunch {
            account_id: account.ok_or_else(|| crate::AgentHostError::NotFound("account".into()))?,
            env: Default::default(),
        })
    }

    async fn session_config(
        &self,
        owner: &OwnerId,
        _: ProviderKind,
    ) -> Result<Option<ahp_types::state::SessionConfigPropertySchema>> {
        let all = self.0.lock().unwrap();
        let own = all.iter().filter(|one| one.0 == owner.as_str());
        let own: Vec<&str> = own.map(|one| one.1).collect();
        let property =
            json!({"type": "string", "title": "Account", "default": own.first(), "enum": own});
        Ok(Some(serde_json::from_value(property).unwrap()))
    }

    async fn runs_under(
        &self,
        owner: &OwnerId,
        _: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Option<AccountId> {
        let all = self.0.lock().unwrap();
        let mut own = all.iter().filter(|one| one.0 == owner.as_str());
        let found = own.find(|one| requested.is_none_or(|id| id.as_str() == one.1))?;
        Some(AccountId::new(found.1))
    }

    async fn usable(&self) -> Result<Vec<UsableAccount>> {
        let all = self.0.lock().unwrap();
        let usable = all.iter().map(|(owner, account, login)| UsableAccount {
            owner: OwnerId::new(*owner),
            provider: ProviderKind::Claude,
            account: AccountId::new(*account),
            login: (*login).to_owned(),
            reachable: true,
        });
        Ok(usable.collect())
    }
}

/// An agent that offers these models.
fn offers(models: &[&str]) -> Looked {
    let options: Vec<Value> = models
        .iter()
        .map(|model| json!({"value": model, "name": model}))
        .collect();
    Looked {
        offers: Some(
            json!({"configOptions": [{"id": "model", "name": "Model", "type": "select",
            "currentValue": models[0], "options": options}]}),
        ),
        agent: json!({"name": "claude-agent-acp", "version": "1"}),
    }
}

struct Rig<S = Store> {
    host: Host<S, Provider, Signed, Recorder>,
    provider: Provider,
    accounts: Signed,
    gate: Gate,
    _folder: tempfile::TempDir,
}

impl<S: SessionStore + 'static> Rig<S> {
    fn start(store: S, provider: Provider, accounts: Signed) -> Self {
        Self::gated(store, provider, accounts, Gate::default())
    }

    fn gated(store: S, provider: Provider, accounts: Signed, gate: Gate) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let host = Host::new(
            Limits::default(),
            store,
            provider.clone(),
            accounts.clone(),
            Recorder::default(),
        );
        host.set_session_workspaces(folder.path().join("workspaces"));
        drop(host.run_looks(Arc::new(gate.clone())));
        Self {
            host,
            provider,
            accounts,
            gate,
            _folder: folder,
        }
    }

    async fn client(&self, owner: &str) -> Client {
        let mut client = Client {
            conn: self.host.connect(OwnerId::new(owner)),
            next_id: 0,
            seen: Vec::new(),
            patience: Duration::from_secs(5),
        };
        client.initialize("c1").await;
        client
    }

    /// Have the accounts read again at once, as someone who connects does.
    fn wake(&self) {
        drop(self.host.connect(OwnerId::new("someone")));
    }

    fn count(&self, call: &str) -> usize {
        let calls = self.provider.calls();
        calls.iter().filter(|one| *one == call).count()
    }

    async fn until(&self, call: &str, times: usize) {
        for _ in 0..300 {
            if self.count(call) >= times {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{call} {times} times: {:?}", self.provider.calls());
    }
}

fn saying(looks: &[(&str, &[&str])]) -> Provider {
    let provider = Provider::default();
    for (account, models) in looks {
        let said = offers(models);
        provider
            .1
            .looks
            .lock()
            .unwrap()
            .insert((*account).to_owned(), said);
    }
    provider
}

/// The models `resolveSessionConfig` offers for `config`.
async fn models(client: &mut Client, config: Value) -> Value {
    let params = json!({"channel": "ahp-root://", "provider": "claude", "config": config});
    let resolved = client.call("resolveSessionConfig", params).await;
    assert!(resolved.get("error").is_none(), "{resolved}");
    resolved["result"]["schema"]["properties"]["model"]["enum"].clone()
}

async fn until_models(client: &mut Client, config: Value, wanted: Value) {
    let mut last = Value::Null;
    for _ in 0..300 {
        last = models(client, config.clone()).await;
        if last == wanted {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{wanted}, not {last}");
}

#[tokio::test]
async fn a_first_session_shows_the_settings_of_its_account_and_of_nobody_else() {
    let provider = saying(&[
        ("max", &["opus", "sonnet"]),
        ("pro", &["sonnet"]),
        ("his", &["haiku"]),
    ]);
    let accounts = Signed::of(&[
        ("alice", "max", "1"),
        ("alice", "pro", "1"),
        ("bob", "his", "1"),
    ]);
    let rig = Rig::start(Store::default(), provider, accounts);
    let mut alice = rig.client("alice").await;
    until_models(&mut alice, json!({}), json!(["opus", "sonnet"])).await;
    until_models(&mut alice, json!({"account": "pro"}), json!(["sonnet"])).await;
    // Someone else's account is not hers to ask about.
    assert_eq!(
        models(&mut alice, json!({"account": "his"})).await,
        json!(["opus", "sonnet"])
    );
    let mut bob = rig.client("bob").await;
    until_models(&mut bob, json!({}), json!(["haiku"])).await;
    let mut eve = rig.client("eve").await;
    assert_eq!(models(&mut eve, json!({})).await, Value::Null);

    // It is searched like any other, and a session that starts has it already.
    let params = json!({"channel": "ahp-root://", "provider": "claude", "property": "model",
        "query": "son", "config": {"account": "pro"}});
    let found = alice.call("sessionConfigCompletions", params).await;
    assert_eq!(
        found["result"]["items"],
        json!([{"value": "sonnet", "label": "sonnet"}]),
        "{found}"
    );
    let _gate = rig.provider.hold_starts();
    let uri = "ahp-session:/first";
    let create = json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"],
        "config": {"account": "pro"}});
    alice.call("createSession", create).await;
    let shown = alice.call("subscribe", json!({"channel": uri})).await;
    let state = &shown["result"]["snapshot"]["state"];
    assert_eq!(state["lifecycle"], "creating", "{shown}");
    assert_eq!(
        state["config"]["schema"]["properties"]["model"]["enum"],
        json!(["sonnet"]),
        "{shown}"
    );

    // The looks themselves are no sessions.
    let list = json!({"channel": "ahp-root://"});
    assert_eq!(
        bob.call("listSessions", list).await["result"]["items"],
        json!([])
    );
}

/// The ids of Claude's models in `agents`, as the root state lists them.
fn listed(agents: &Value) -> Vec<String> {
    let claude = agents
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["provider"] == "claude");
    let models = claude.unwrap()["models"].as_array().unwrap();
    models
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Wait until the client was told that these are its models.
async fn until_listed(client: &mut Client, wanted: &[&str]) -> Value {
    let told = |m: &Value| {
        action_of(m, "root/agentsChanged") && listed(&m["params"]["action"]["agents"]) == wanted
    };
    client.wait(told).await
}

async fn root(client: &mut Client) -> Value {
    let root = client
        .call("subscribe", json!({"channel": "ahp-root://"}))
        .await;
    root["result"]["snapshot"]["state"]["agents"].clone()
}

/// [`until_listed`], also if the agent had answered before the client came.
async fn until_root(client: &mut Client, wanted: &[&str]) -> Value {
    let mut last = Value::Null;
    for _ in 0..300 {
        last = root(client).await;
        if listed(&last) == wanted {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{wanted:?}, not {last}");
}

#[tokio::test]
async fn the_root_lists_the_models_of_a_persons_own_accounts() {
    let provider = saying(&[
        ("max", &["opus", "sonnet"]),
        ("pro", &["sonnet", "haiku"]),
        ("his", &["mini"]),
    ]);
    let accounts = Signed::of(&[
        ("alice", "pro", "1"),
        ("alice", "max", "1"),
        ("bob", "his", "1"),
    ]);
    let rig = Rig::start(Store::default(), provider, accounts);
    let mut alice = rig.client("alice").await;
    // Those of all her accounts, each once.
    let agents = until_root(&mut alice, &["opus", "sonnet", "haiku"]).await;
    let mut agents = agents.as_array().unwrap().iter();
    let claude = agents.find(|agent| agent["provider"] == "claude").unwrap();
    // Nothing the agent does not say.
    assert_eq!(
        claude["models"][0],
        json!({"id": "opus", "provider": "claude", "name": "opus"})
    );

    let mut bob = rig.client("bob").await;
    until_root(&mut bob, &["mini"]).await;
    let mut eve = rig.client("eve").await;
    assert_eq!(listed(&root(&mut eve).await), Vec::<String>::new());
    for (client, other) in [(&alice, "mini"), (&bob, "opus"), (&eve, "sonnet")] {
        let seen = Value::from(client.seen.clone()).to_string();
        assert!(!seen.contains(other), "{other}: {seen}");
    }

    // An account that is gone takes its models along.
    rig.accounts.0.lock().unwrap().remove(1);
    rig.wake();
    until_listed(&mut alice, &["sonnet", "haiku"]).await;
}

#[tokio::test]
async fn a_client_that_comes_back_hears_of_its_new_models_once() {
    let rig = Rig::start(
        Store::default(),
        saying(&[("a", &["old"]), ("b", &["his"])]),
        Signed::of(&[("alice", "a", "1"), ("bob", "b", "1")]),
    );
    let mut here = rig.client("alice").await;
    until_root(&mut here, &["old"]).await;
    let mut bob = rig.client("bob").await;
    until_root(&mut bob, &["his"]).await;
    let mut away = Client {
        conn: rig.host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    let hello = away.initialize("away").await;
    let seen = hello["result"]["serverSeq"].as_i64().unwrap();
    drop(away);

    for (login, model) in [("2", "newer"), ("3", "newest")] {
        let new = ("a".to_owned(), offers(&[model]));
        rig.provider.1.looks.lock().unwrap().extend([new]);
        rig.accounts.0.lock().unwrap()[0].2 = login;
        rig.wake();
        until_listed(&mut here, &[model]).await;
    }
    let back = async |last: i64| {
        let mut away = Client {
            conn: rig.host.connect(OwnerId::new("alice")),
            next_id: 0,
            seen: Vec::new(),
            patience: Duration::from_secs(5),
        };
        let params = json!({"channel": "ahp-root://", "clientId": "away",
            "lastSeenServerSeq": last, "subscriptions": ["ahp-root://"]});
        let answer = away.call("reconnect", params).await;
        assert_eq!(answer["result"]["type"], "replay", "{answer}");
        answer["result"]["actions"].as_array().unwrap().clone()
    };
    let missed = back(seen).await;
    assert_eq!(missed.len(), 1, "{missed:?}");
    assert_eq!(listed(&missed[0]["action"]["agents"]), ["newest"]);
    let at = missed[0]["serverSeq"].as_i64().unwrap();
    assert!(at > seen);
    assert_eq!(back(at).await, Vec::<Value>::new());
}

#[tokio::test]
async fn looks_are_taken_one_at_a_time_and_hold_up_no_session() {
    let provider = saying(&[("a", &["m"]), ("b", &["m"])]);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *provider.1.look_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let accounts = Signed::of(&[("alice", "a", "1"), ("alice", "b", "1")]);
    let rig = Rig::start(Store::default(), provider, accounts);
    let mut alice = rig.client("alice").await;
    let begun = |rig: &Rig| rig.count("look claude a") + rig.count("look claude b");
    while begun(&rig) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let create = json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", create).await;
    alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    rig.until("start s1 /tmp/work None a", 1).await;
    models(&mut alice, json!({"account": "b"})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(begun(&rig), 1);
    gate.add_permits(2);
    rig.until("looked a", 1).await;
    rig.until("looked b", 1).await;
}

#[tokio::test]
async fn a_new_sign_in_and_another_version_are_looked_at_again() {
    let provider = saying(&[("a", &["old"])]);
    let rig = Rig::start(
        Store::default(),
        provider,
        Signed::of(&[("alice", "a", "1")]),
    );
    let mut alice = rig.client("alice").await;
    until_models(&mut alice, json!({}), json!(["old"])).await;
    let say = |look: Looked| {
        let mut looks = rig.provider.1.looks.lock().unwrap();
        looks.insert("a".to_owned(), look);
    };

    say(offers(&["new"]));
    rig.accounts.0.lock().unwrap()[0].2 = "2";
    rig.wake();
    until_models(&mut alice, json!({}), json!(["new"])).await;

    // The same agent changes nothing, another version does.
    *rig.provider.1.agent.lock().unwrap() = Some(offers(&["new"]).agent);
    let start = |id: &str| json!({"channel": format!("ahp-session:/{id}"), "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", start("s1")).await;
    rig.until("start s1 /tmp/work None a", 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(rig.count("look claude a"), 2);
    let mut newer = offers(&["newer"]);
    newer.agent["version"] = json!("2");
    *rig.provider.1.agent.lock().unwrap() = Some(newer.agent.clone());
    say(newer);
    alice.call("createSession", start("s2")).await;
    until_models(&mut alice, json!({}), json!(["newer"])).await;
    assert_eq!(rig.count("look claude a"), 3);
}

#[tokio::test]
async fn what_failed_is_left_alone_and_what_was_known_stays() {
    let accounts = Signed::of(&[("alice", "a", "1")]);
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(PlainSealer));
    let first = Rig::start(store.clone(), saying(&[("a", &["m"])]), accounts.clone());
    let mut alice = first.client("alice").await;
    until_models(&mut alice, json!({}), json!(["m"])).await;
    for _ in 0..200 {
        if !store.looks().await.unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // After a restart it is shown at once, also while the agent fails.
    let again = Rig::start(store.clone(), Provider::default(), accounts);
    let mut alice = again.client("alice").await;
    again.until("looked a", 1).await;
    for _ in 0..3 {
        again.wake();
        assert_eq!(models(&mut alice, json!({})).await, json!(["m"]));
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(again.count("look claude a"), 1);

    // A removed account's is forgotten.
    again.accounts.0.lock().unwrap().clear();
    again.wake();
    for _ in 0..200 {
        if store.looks().await.unwrap().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the look is still kept");
}

#[tokio::test]
async fn an_agent_that_says_nothing_leaves_the_last_sessions_settings() {
    let provider = Provider::default();
    let nothing = Looked::default();
    provider
        .1
        .looks
        .lock()
        .unwrap()
        .insert("a".to_owned(), nothing.clone());
    provider
        .1
        .looks
        .lock()
        .unwrap()
        .insert("b".to_owned(), nothing);
    let accounts = Signed::of(&[("alice", "a", "1"), ("alice", "b", "1")]);
    let rig = Rig::start(Store::default(), provider, accounts);
    let mut alice = rig.client("alice").await;
    rig.until("looked a", 1).await;
    ready_session(&mut alice, "ahp-session:/modes1").await;
    let mut modes = async |account: &str| {
        let params =
            json!({"channel": "ahp-root://", "provider": "claude", "config": {"account": account}});
        let resolved = alice.call("resolveSessionConfig", params).await;
        resolved["result"]["schema"]["properties"]["mode"]["enum"].clone()
    };
    assert_eq!(modes("a").await, json!(["ask", "code"]));
    // Another account can have another plan.
    assert_eq!(modes("b").await, Value::Null);
}

/// A client that is there while a first session starts has its settings, and
/// their values once it runs, as the protocol's own reducer keeps them.
#[tokio::test]
async fn a_client_that_follows_a_first_start_ends_with_its_settings() {
    let provider = Provider::default();
    let said = Looked {
        offers: Some(modes_result(
            &SessionId::new("modes"),
            std::path::Path::new("/"),
        )),
        agent: Value::Null,
    };
    provider
        .1
        .looks
        .lock()
        .unwrap()
        .insert("a".to_owned(), said);
    let accounts = Signed::of(&[("alice", "a", "1")]);
    let rig = Rig::start(Store::default(), provider, accounts);
    let mut alice = rig.client("alice").await;
    let params = json!({"channel": "ahp-root://", "provider": "claude"});
    for _ in 0..300 {
        let resolved = alice.call("resolveSessionConfig", params.clone()).await;
        if resolved["result"]["schema"]["properties"]["mode"].is_object() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let gate = rig.provider.hold_starts();
    let uri = "ahp-session:/modes1";
    let create =
        json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", create).await;
    let early = alice.call("subscribe", json!({"channel": uri})).await;
    let snapshot = early["result"]["snapshot"].clone();
    assert_eq!(snapshot["state"]["lifecycle"], "creating", "{early}");
    let at = alice.seen.len();
    gate.add_permits(1);
    alice
        .wait(|message| action_of(message, "session/ready"))
        .await;
    in_step(&mut alice, at, uri, &snapshot).await;
    let now = followed(&alice, at, uri, &snapshot);
    assert_eq!(now["config"]["values"], json!({"mode": "ask"}), "{now}");
}

/// Someone who may no longer use Labby has their account left alone, and what
/// is known of it kept for when they may again. A connection proves that they may.
#[tokio::test]
async fn who_may_not_use_labby_is_not_asked_for() {
    let accounts = Signed::of(&[("alice", "a", "1"), ("bob", "b", "1"), ("carol", "c", "1")]);
    let gate = Gate::default();
    gate.0.lock().unwrap().extend([
        ("alice", Admission::No("not an admin".into())),
        ("bob", Admission::Unknown("the database is busy".into())),
    ]);
    let provider = saying(&[("a", &["m"]), ("b", &["n"]), ("c", &["o"])]);
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(PlainSealer));
    let rig = Rig::gated(store.clone(), provider, accounts, gate);
    rig.until("looked c", 1).await;
    for _ in 0..3 {
        rig.wake();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        (rig.count("look claude a"), rig.count("look claude b")),
        (0, 0)
    );

    rig.gate.0.lock().unwrap().remove("bob");
    rig.wake();
    rig.until("looked b", 1).await;
    let mut alice = rig.client("alice").await;
    until_models(&mut alice, json!({}), json!(["m"])).await;

    // Kept over a new sign-in that is not tried.
    drop(alice);
    rig.accounts.0.lock().unwrap()[0].2 = "2";
    rig.wake();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(rig.count("look claude a"), 1);
    let kept = store.looks().await.unwrap();
    assert!(kept.iter().any(|look| look.owner.as_str() == "alice"));
}
