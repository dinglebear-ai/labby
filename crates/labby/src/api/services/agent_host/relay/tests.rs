//! Two and more Labbys in one process, over real sockets.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use labby_agent_host::accounts::{Accounts, CLAUDE_TOKEN_ENV, SecretSealer};
use labby_agent_host::usage::{Dimension, Query, Usage};
use labby_agent_host::{
    AccountId, AccountResolver as _, AgentHostError, OwnerId, ProviderKind, SecretValue,
};
use serde_json::json;

use super::*;
use crate::dispatch::agent_host::relay::{OpenHost, OpenUsage, Setup, pipe};
use crate::dispatch::agent_host::{self, AgentHostDispatchContext};

const TOKEN: &str = "sk-ant-oat-made-up";
const CLAUDE: ProviderKind = ProviderKind::Claude;

/// Binds a value to its account and nothing more.
struct Plain;

impl SecretSealer for Plain {
    fn seal(&self, aad: &[u8], secret: &[u8]) -> labby_agent_host::Result<Vec<u8>> {
        Ok([aad, uuid::Uuid::new_v4().as_bytes(), secret].concat())
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> labby_agent_host::Result<SecretValue> {
        let secret = sealed.strip_prefix(aad).and_then(|rest| rest.get(16..));
        let secret = secret.ok_or(AgentHostError::Forbidden)?;
        Ok(SecretValue::new(String::from_utf8_lossy(secret)))
    }
}

/// One Labby: its folder outlives it, as when it crashes and starts again.
struct Labby {
    relay: Arc<Relay>,
    accounts: Arc<Accounts>,
    owner: OwnerId,
    admin: Arc<AtomicBool>,
    /// Its record of token use opens.
    records: Arc<AtomicBool>,
    open_usage: OpenUsage,
}

impl Labby {
    fn start(folder: &tempfile::TempDir, name: &'static str) -> Self {
        drop(rustls::crypto::ring::default_provider().install_default());
        let database = folder.path().join(format!("{name}.sqlite3"));
        let accounts = Accounts::open(&database, folder.path().join(name), Arc::new(Plain));
        let accounts = Arc::new(accounts.unwrap());
        // Says whose chats these are and then repeats what it hears.
        let open_host: OpenHost = Arc::new(move |owner| {
            Box::pin(async move {
                let (client, mut host) = pipe();
                tokio::spawn(async move {
                    host.inbound.send(format!("{owner} on {name}")).await.ok();
                    while let Some(text) = host.outbound.recv().await {
                        if host.inbound.send(text).await.is_err() {
                            break;
                        }
                    }
                });
                Ok(client)
            })
        });
        let records = Arc::new(AtomicBool::new(true));
        let opened = Arc::new(tokio::sync::OnceCell::<Usage>::new());
        let usage_folder = folder.path().join(format!("usage-{name}"));
        std::fs::create_dir_all(&usage_folder).unwrap();
        let (works, theirs) = (Arc::clone(&records), Arc::clone(&accounts));
        let open_usage: OpenUsage = Arc::new(move || {
            let (works, opened) = (Arc::clone(&works), Arc::clone(&opened));
            let (folder, theirs) = (usage_folder.clone(), Arc::clone(&theirs));
            Box::pin(async move {
                if !works.load(Ordering::Relaxed) {
                    return Err(ToolError::Sdk {
                        sdk_kind: "service_unavailable".into(),
                        message: "the disk is full".into(),
                    });
                }
                let machine = format!("installation-{name}");
                let start = || async { Usage::start(&folder, &machine, Some(theirs)).await };
                Ok(opened.get_or_init(start).await.clone())
            })
        });
        let relay = Relay::new(Setup {
            accounts: Arc::clone(&accounts),
            installation: format!("installation-{name}"),
            name: name.into(),
            public_url: None,
            open_host,
            open_usage: Arc::clone(&open_usage),
        });
        let owner = OwnerId::new(format!("jake-{name}"));
        Self {
            relay: relay.unwrap(),
            accounts,
            owner,
            admin: Arc::new(true.into()),
            records,
            open_usage,
        }
    }

    async fn serve(&self, at: Option<SocketAddr>) -> Server {
        let at = at.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap());
        let listener = loop {
            match tokio::net::TcpListener::bind(at).await {
                Ok(listener) => break listener,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        let address = listener.local_addr().unwrap();
        let admin = Arc::clone(&self.admin);
        let still_admin: StillAdmin = Arc::new(move |by| {
            assert_eq!(by.subject, "jake");
            let admin = admin.load(Ordering::Relaxed);
            Box::pin(async move { Ok(admin) })
        });
        let router = test_router(Arc::clone(&self.relay), still_admin);
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Server { address, task }
    }

    async fn act(&self, action: &str, params: Value) -> Result<Value, ToolError> {
        let context = AgentHostDispatchContext {
            owner: self.owner.clone(),
            accounts: Arc::clone(&self.accounts),
            made_by: Some(MadeBy {
                issuer: "https://accounts.example".into(),
                subject: "jake".into(),
            }),
            relay: Some(Arc::clone(&self.relay)),
            caller: agent_host::usage::UsageCaller::default(),
        };
        agent_host::dispatch(&context, &format!("agent_host.{action}"), params).await
    }

    async fn ask(&self, action: &str, params: Value) -> Value {
        self.act(action, params).await.unwrap()
    }

    /// Add a Claude account and share it.
    async fn share(&self, label: &str) -> AccountId {
        let params = json!({"provider": "claude", "label": label, "token": TOKEN});
        let added = self.ask("accounts.add", params).await;
        let id = added["account"]["id"].as_str().unwrap().to_owned();
        self.ask("relay.share", json!({"id": id})).await;
        AccountId::new(id)
    }

    async fn join(&self, main: &Self, server: &Server, name: &str) -> Value {
        let invite = main.ask("relay.invite", json!({"machine": name})).await;
        let params = json!({"url": server.url(), "code": invite["code"]});
        self.ask("relay.join", params).await
    }

    async fn token(&self, account: Option<&AccountId>) -> Result<String, String> {
        let launch = self.accounts.resolve(&self.owner, CLAUDE, account).await;
        let launch = launch.map_err(|error| error.to_string())?;
        Ok(launch.env[CLAUDE_TOKEN_ENV].expose().to_owned())
    }

    /// Wait until the relay's status is as `wanted` says.
    async fn until(&self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let mut status = Value::Null;
        for _ in 0..400 {
            status = self.ask("relay.status", json!({})).await;
            if wanted(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never {what}: {status}");
    }

    /// Wait until `count` accounts are here.
    async fn has(&self, count: usize) {
        for _ in 0..400 {
            if self.accounts.list(&self.owner, None).await.unwrap().len() == count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never had {count} accounts");
    }

    async fn usage(&self) -> Usage {
        (self.open_usage)().await.unwrap()
    }

    /// Record a turn of 10 tokens that ran on this Labby, as its host does.
    async fn used(&self, folder: &tempfile::TempDir, id: &str, account: (&str, Option<&str>)) {
        let usage = self.usage().await;
        let machine = usage.machine().to_owned();
        let name = machine.strip_prefix("installation-").unwrap();
        let folder = folder.path().join(format!("usage-{name}"));
        let now = jiff::Timestamp::now().as_millisecond();
        let row = serde_json::from_value(json!({
            "machine": machine, "id": id, "rev": 1, "owner": self.owner, "session": "chat",
            "chat": "chat", "turn": id, "subagent": false, "provider": "claude",
            "account": account.0, "account_home": account.1, "pool": null, "started_ms": now,
            "updated_ms": now, "state": "ended", "problem": null, "cost_micros": null,
            "models": [{"model": "big", "input": 10, "cache_read": null, "cache_write": null, "output": null}],
        }));
        let writer = Usage::start(&folder, "writer", None).await;
        let nobody = std::collections::HashSet::new();
        let saved = writer.save_copies(&machine, &self.owner, &nobody, vec![row.unwrap()]);
        assert_eq!(saved.await.unwrap(), 1);
    }

    /// Wait until this Labby counts `turns` of its owner, and split them.
    async fn counts(&self, turns: u64, by: Dimension) -> Vec<(Option<String>, Option<u64>)> {
        let mut report = None;
        for _ in 0..400 {
            let now = jiff::Timestamp::now();
            let query = Query {
                owner: Some(self.owner.clone()),
                since: now - jiff::SignedDuration::from_hours(1),
                until: now + jiff::SignedDuration::from_hours(1),
                by,
                only: Vec::new(),
                time_zone: jiff::tz::TimeZone::UTC,
                limit: 50,
            };
            let found = self.usage().await.report(query).await.unwrap();
            if found.totals.turns == turns {
                let groups = found.groups.into_iter();
                return groups
                    .map(|group| (group.key, group.used.total_tokens))
                    .collect();
            }
            report = Some(found.totals.turns);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never had {turns} turns: {report:?}");
    }

    async fn connected(&self) -> Value {
        self.until("connected", |status| {
            status["joined"]["state"] == "connected" && !status["joined"]["synced_at"].is_null()
        })
        .await
    }

    async fn open(&self, machine: &str) -> Result<Connection, ToolError> {
        let opened = self.relay.open(&self.owner, machine).await?;
        Ok(opened.unwrap_or_else(|| panic!("{machine} is not known")))
    }
}

struct Server {
    address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    fn url(&self) -> String {
        format!("http://{}", self.address)
    }
}

async fn hear(connection: &mut Connection) -> Option<String> {
    let heard = connection.outbound.recv();
    tokio::time::timeout(Duration::from_secs(5), heard)
        .await
        .expect("nothing was heard")
}

/// A main Labby that shares one account, and a machine that joined it.
async fn two() -> (tempfile::TempDir, Labby, Server, Labby, AccountId) {
    let folder = tempfile::tempdir().unwrap();
    let main = Labby::start(&folder, "main");
    let server = main.serve(None).await;
    let work = main.share("work").await;
    let laptop = Labby::start(&folder, "laptop");
    let status = laptop.join(&main, &server, "laptop").await;
    assert_eq!(status["joined"]["labby"], "main", "{status}");
    (folder, main, server, laptop, work)
}

#[tokio::test]
async fn a_machine_joins_borrows_and_leaves() {
    let (_folder, main, _server, laptop, work) = two().await;
    // The account is there as soon as the join is answered.
    let listed = laptop.ask("accounts.list", json!({})).await;
    assert_eq!(listed[0]["borrowed"]["name"], "main", "{listed}");
    assert_eq!(laptop.token(None).await.unwrap(), TOKEN);
    let status = main
        .until("connected", |status| {
            status["machines"][0]["connected"] == true
        })
        .await;
    assert_eq!(
        status["machines"][0]["loans"][0]["label"], "work",
        "{status}"
    );
    for shown in [&status, &laptop.connected().await, &listed] {
        assert!(!shown.to_string().contains(TOKEN));
    }

    // Shared and unshared while it is connected.
    let home = main.share("home").await;
    laptop.has(2).await;
    assert_eq!(laptop.token(Some(&home)).await.unwrap(), TOKEN);
    main.ask("relay.share", json!({"id": work, "shared": false}))
        .await;
    laptop
        .until("without it", |status| {
            status["joined"]["loans"].as_array().unwrap().len() == 1
        })
        .await;
    let refused = laptop.token(Some(&work)).await.unwrap_err();
    assert!(refused.contains("main does not share `work`"), "{refused}");

    let left = laptop.ask("relay.leave", json!({})).await;
    assert_eq!(left["told"], true);
    assert_eq!(
        main.ask("relay.status", json!({})).await["machines"],
        json!([])
    );
    assert!(laptop.ask("relay.status", json!({})).await["joined"].is_null());
    assert!(laptop.token(Some(&home)).await.is_err());
}

#[tokio::test]
async fn while_the_main_labby_is_away_loans_last_and_errors_say_when_it_is_tried_again() {
    let (_folder, main, server, laptop, work) = two().await;
    let home = main.share("home").await;
    laptop.token(Some(&work)).await.unwrap();
    laptop.connected().await;
    laptop.has(2).await;
    let address = server.address;
    // The machine loses its connection as when the main Labby's host dies.
    server.task.abort();
    main.relay.shut_down().await;
    laptop
        .until("waiting", |status| status["joined"]["state"] == "waiting")
        .await;
    assert_eq!(laptop.token(Some(&work)).await.unwrap(), TOKEN);
    let refused = laptop.token(Some(&home)).await.unwrap_err();
    for part in [
        "`home` is borrowed from main",
        "next try is in",
        "own accounts",
    ] {
        assert!(refused.contains(part), "{refused}");
    }
    let status = laptop.ask("relay.status", json!({})).await;
    assert_eq!(status["joined"]["calls"]["state"], "open", "{status}");
    assert!(status["joined"]["reason"].is_string());
    // A chat that named no account goes on with this machine's own.
    let own = json!({"provider": "claude", "label": "own", "token": "own-made-up"});
    laptop.ask("accounts.add", own).await;
    laptop
        .accounts
        .set_default(&laptop.owner, &home)
        .await
        .unwrap();
    assert_eq!(laptop.token(None).await.unwrap(), "own-made-up");

    // Back, as a new process with the same files.
    let back = Labby::start(&_folder, "main");
    let _server = back.serve(Some(address)).await;
    // Nobody has to ask for it: once it is connected, calls go through.
    laptop.connected().await;
    assert_eq!(laptop.token(Some(&home)).await.unwrap(), TOKEN);
    let status = laptop.connected().await;
    assert_eq!(status["joined"]["loans"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_machine_that_crashed_comes_back_and_its_old_loans_end() {
    let (folder, main, _server, laptop, _work) = two().await;
    laptop.token(None).await.unwrap();
    let loans = |status: &Value| status["machines"][0]["loans"].as_array().unwrap().len();
    main.until("on loan", |status| loans(status) == 1).await;
    // Nothing is given back: only the connections go.
    laptop
        .relay
        .hub
        .leash(&main.accounts.machines(&main.owner).await.unwrap()[0]);
    drop(laptop);

    let laptop = Labby::start(&folder, "laptop");
    assert_eq!(laptop.relay.connect_joined().await.unwrap(), 1);
    laptop.connected().await;
    main.until("given back", |status| loans(status) == 0).await;
    assert_eq!(laptop.token(None).await.unwrap(), TOKEN);
    main.until("on loan again", |status| loans(status) == 1)
        .await;
    laptop.relay.shut_down().await;
    main.until("returned", |status| loans(status) == 0).await;
}

#[tokio::test]
async fn a_removed_machine_is_cut_off_and_can_join_again() {
    let (_folder, main, server, laptop, work) = two().await;
    laptop.connected().await;
    main.until("connected", |status| {
        status["machines"][0]["connected"] == true
    })
    .await;
    let mut chat = main.open("laptop").await.unwrap();
    assert_eq!(hear(&mut chat).await.unwrap(), "jake-laptop on laptop");
    main.ask("relay.remove", json!({"machine": "laptop"})).await;
    assert_eq!(hear(&mut chat).await, None);
    let status = laptop
        .until("ended", |status| status["joined"]["state"] == "ended")
        .await;
    assert!(
        status["joined"]["reason"]
            .as_str()
            .unwrap()
            .contains("relay.invite"),
        "{status}"
    );
    let refused = laptop.token(Some(&work)).await.unwrap_err();
    assert!(refused.contains("does not share"), "{refused}");

    laptop.join(&main, &server, "laptop").await;
    laptop.connected().await;
    assert_eq!(laptop.token(Some(&work)).await.unwrap(), TOKEN);
}

#[tokio::test]
async fn machines_open_each_others_agent_hosts_through_the_main_labby() {
    let (folder, main, server, laptop, _work) = two().await;
    let desk = Labby::start(&folder, "desk");
    desk.join(&main, &server, "desk").await;
    desk.connected().await;
    // The others hear of it by themselves.
    laptop
        .until("desk is known", |status| {
            let machines = status["joined"]["machines"].as_array().unwrap();
            machines.len() == 2 && machines.iter().all(|machine| machine["connected"] == true)
        })
        .await;
    main.until("both connected", |status| {
        let machines = status["machines"].as_array().unwrap();
        machines.len() == 2 && machines.iter().all(|machine| machine["connected"] == true)
    })
    .await;

    for (from, to, greeting) in [
        (&main, "laptop", "jake-laptop on laptop"),
        (&laptop, "main", "jake-main on main"),
        (&laptop, "desk", "jake-desk on desk"),
    ] {
        let mut chat = from.open(to).await.unwrap();
        assert_eq!(hear(&mut chat).await.unwrap(), greeting);
        // As large as a chat with pictures can be.
        for text in ["{\"id\":1}".to_owned(), "x".repeat(20 << 20)] {
            chat.inbound.send(text.clone()).await.unwrap();
            let same = hear(&mut chat).await.unwrap() == text;
            assert!(same, "{to} did not repeat it");
        }
    }
    let nobody = main.relay.open(&main.owner, "nobody").await.unwrap();
    assert!(nobody.is_none());
    let eve = main
        .relay
        .open(&OwnerId::new("eve"), "laptop")
        .await
        .unwrap();
    assert!(eve.is_none());

    desk.relay.shut_down().await;
    main.until("one gone", |status| {
        status["machines"][0]["connected"] == false
    })
    .await;
    let away = laptop.open("desk").await.unwrap_err();
    assert!(away.user_message().contains("not connected"), "{away}");
}

#[tokio::test]
async fn a_machine_that_only_borrows_opens_nothing_and_is_not_opened() {
    let (folder, main, server, _laptop, _work) = two().await;
    let desk = Labby::start(&folder, "desk");
    let invite = json!({"machine": "desk", "accounts_only": true});
    let code = main.ask("relay.invite", invite).await["code"].clone();
    let join = json!({"url": server.url(), "code": code, "accounts_only": true});
    desk.ask("relay.join", join).await;
    let status = desk.connected().await;
    assert_eq!(status["joined"]["machines"], json!([]));
    let refused = desk.open("main").await.unwrap_err();
    assert_eq!(refused.kind(), "forbidden", "{refused}");
    main.until("connected", |status| {
        status["machines"][0]["connected"] == true
    })
    .await;
    let refused = main.open("desk").await.unwrap_err();
    assert!(
        refused.user_message().contains("borrow accounts only"),
        "{refused}"
    );
    assert_eq!(desk.token(None).await.unwrap(), TOKEN);
}

#[tokio::test]
async fn a_limit_on_one_machine_moves_the_pool_on_all() {
    let folder = tempfile::tempdir().unwrap();
    let main = Labby::start(&folder, "main");
    let server = main.serve(None).await;
    let (one, two) = (main.share("one").await, main.share("two").await);
    let pool = json!({"label": "all", "account_ids": [one, two]});
    let pool = main.ask("pools.create", pool).await["id"].clone();
    main.ask(
        "pools.update",
        json!({"pool_id": pool, "switch_at_limit": true}),
    )
    .await;
    main.ask("relay.share", json!({"id": pool})).await;
    let laptop = Labby::start(&folder, "laptop");
    laptop.join(&main, &server, "laptop").await;
    let desk = Labby::start(&folder, "desk");
    desk.join(&main, &server, "desk").await;
    desk.connected().await;

    let began = Instant::now();
    let limit = laptop
        .accounts
        .after_limit(&laptop.owner, &one, began)
        .await;
    let limit = limit.unwrap().unwrap();
    assert_eq!(limit.next.unwrap(), (two.clone(), "two".into()));
    let pools = main.accounts.pools(&main.owner).await.unwrap();
    assert_eq!(pools[0].active.as_ref(), Some(&two));
    // The other machine hears of it without asking.
    for tries in 0.. {
        let pools = desk.accounts.pools(&desk.owner).await.unwrap();
        if pools[0].active.as_ref() == Some(&two) {
            break;
        }
        assert!(tries < 200, "{pools:?}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn joining_says_what_is_wrong() {
    let (_folder, main, server, laptop, _work) = two().await;
    let join =
        |url: String, code: &str| laptop.act("relay.join", json!({"url": url, "code": code}));
    let elsewhere = join("https://other.example".into(), "abc")
        .await
        .unwrap_err();
    assert_eq!(elsewhere.kind(), "conflict");
    assert!(
        elsewhere.user_message().contains("Leave it first"),
        "{elsewhere}"
    );
    let wrong = join(server.url(), "abc").await.unwrap_err();
    assert_eq!(wrong.kind(), "not_found");
    assert!(
        wrong.user_message().contains("older than 10 minutes"),
        "{wrong}"
    );
    let own = main.ask("relay.invite", json!({"machine": "x"})).await["code"].clone();
    let own = json!({"url": server.url(), "code": own});
    let own = main.act("relay.join", own).await.unwrap_err();
    assert!(own.user_message().contains("this same Labby"), "{own}");
    let taken = main
        .act("relay.invite", json!({"machine": "main"}))
        .await
        .unwrap_err();
    assert_eq!(taken.kind(), "invalid_param");
    // The link from before still works.
    laptop.connected().await;
}

#[tokio::test]
async fn a_key_is_needed_and_good_for_the_relay_only() {
    let (_folder, _main, server, _laptop, _work) = two().await;
    let client = reqwest::Client::new();
    for key in [
        None,
        Some("Bearer nope"),
        Some("Basic nope"),
        Some("Bearer "),
    ] {
        let mut request = client
            .post(format!("{}/agent-relay/call", server.url()))
            .body("not json");
        if let Some(key) = key {
            request = request.header("authorization", key);
        }
        let answer = request.send().await.unwrap();
        assert_eq!(answer.status(), 401);
        let body: Value = answer.json().await.unwrap();
        assert_eq!(body["kind"], KEY_REFUSED);
    }
}

/// Answers all calls as a main Labby that is overloaded, or as a proxy.
#[tokio::test]
async fn an_overloaded_labby_is_left_alone_for_as_long_as_it_asks() {
    let (_folder, _main, server, laptop, _work) = two().await;
    laptop.connected().await;
    let address = server.address;
    server.task.abort();
    _main.relay.shut_down().await;
    drop(server);
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let busy = Router::new().fallback(move || {
        counted.fetch_add(1, Ordering::Relaxed);
        async {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [("retry-after", "120")],
                "busy",
            )
        }
    });
    let listener = loop {
        match tokio::net::TcpListener::bind(address).await {
            Ok(listener) => break listener,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    tokio::spawn(async move { axum::serve(listener, busy).await.unwrap() });
    laptop.ask("relay.retry", json!({})).await;
    let long = |view: &Value| {
        view["retry_in_seconds"]
            .as_u64()
            .is_some_and(|wait| wait > 100)
    };
    laptop
        .until("told to wait", |status| {
            long(&status["joined"]) && long(&status["joined"]["calls"])
        })
        .await;
    let before = asked.load(Ordering::Relaxed);
    for _ in 0..20 {
        assert!(laptop.token(None).await.is_err());
    }
    assert_eq!(asked.load(Ordering::Relaxed), before);
}

#[tokio::test]
async fn a_machine_loses_its_access_with_its_owner() {
    let (_folder, main, _server, laptop, work) = two().await;
    laptop.connected().await;
    main.admin.store(false, Ordering::Relaxed);
    laptop.token(Some(&work)).await.unwrap_err();
    laptop
        .until("ended", |status| status["joined"]["state"] == "ended")
        .await;
    let status = main.ask("relay.status", json!({})).await;
    assert_eq!(status["machines"], json!([]), "{status}");
}

#[tokio::test]
async fn use_of_a_borrowed_account_also_counts_on_its_own_labby_once() {
    let (folder, main, server, laptop, work) = two().await;
    let home = Some("installation-main");
    main.used(&folder, "own", (work.as_str(), None)).await;
    laptop.used(&folder, "a", (work.as_str(), home)).await;
    laptop.used(&folder, "b", ("its-own", None)).await;
    laptop.ask("relay.retry", json!({})).await;
    let of = |name: &str| Some(format!("installation-{name}"));
    let machines = main.counts(3, Dimension::Machine).await;
    assert_eq!(machines, [(of("laptop"), Some(20)), (of("main"), Some(10))]);
    // Both chats ran under the one account.
    let accounts = main.counts(3, Dimension::Account).await;
    assert_eq!(accounts[0], (Some(work.to_string()), Some(20)));
    laptop.counts(2, Dimension::Machine).await;

    // While the main Labby cannot save, chats still borrow and nothing is lost.
    main.records.store(false, Ordering::Relaxed);
    laptop.used(&folder, "c", (work.as_str(), home)).await;
    laptop.ask("relay.retry", json!({})).await;
    let status = laptop
        .until("said why", |status| {
            !status["joined"]["usage"]["problem"].is_null()
        })
        .await;
    let why = &status["joined"]["usage"]["problem"];
    assert!(why.as_str().unwrap().contains("the disk is full"), "{why}");
    assert_eq!(status["joined"]["calls"]["state"], "closed", "{status}");
    assert_eq!(laptop.token(Some(&work)).await.unwrap(), TOKEN);
    main.records.store(true, Ordering::Relaxed);
    laptop.ask("relay.retry", json!({})).await;
    main.counts(4, Dimension::Machine).await;

    // Nor is anything lost, or sent twice, when either of them starts again.
    drop(laptop);
    let laptop = Labby::start(&folder, "laptop");
    laptop.used(&folder, "d", (work.as_str(), home)).await;
    laptop.relay.connect_joined().await.unwrap();
    main.counts(5, Dimension::Machine).await;
    let status = laptop
        .until("copied", |status| {
            !status["joined"]["usage"]["copied_at"].is_null()
        })
        .await;
    assert!(status["joined"]["usage"]["problem"].is_null(), "{status}");
    drop(server);
}

#[tokio::test]
async fn use_counts_when_the_account_is_gone_or_the_machine_only_borrows() {
    let folder = tempfile::tempdir().unwrap();
    let main = Labby::start(&folder, "main");
    let server = main.serve(None).await;
    let work = main.share("work").await;
    let laptop = Labby::start(&folder, "laptop");
    let invite = main.ask("relay.invite", json!({"machine": "laptop"})).await;
    let params = json!({"url": server.url(), "code": invite["code"], "accounts_only": true});
    laptop.ask("relay.join", params).await;
    let home = Some("installation-main");
    laptop.used(&folder, "a", (work.as_str(), home)).await;
    laptop.used(&folder, "b", ("its-own", None)).await;
    laptop.used(&folder, "c", ("removed", home)).await;
    laptop.ask("relay.retry", json!({})).await;
    let mut accounts = main.counts(2, Dimension::Account).await;
    accounts.sort();
    // Its own account's use stays on the machine.
    let expected = [(None, Some(10)), (Some(work.to_string()), Some(10))];
    assert_eq!(accounts, expected);
}

#[tokio::test]
async fn a_turn_the_main_labby_refuses_does_not_hold_up_the_others() {
    let (folder, main, _server, laptop, work) = two().await;
    let home = Some("installation-main");
    laptop.used(&folder, "a", (work.as_str(), home)).await;
    laptop.used(&folder, "bad", (work.as_str(), home)).await;
    // The clock was set back while it ran.
    let file = folder.path().join("usage-laptop/usage.sqlite3");
    let changed = rusqlite::Connection::open(file).unwrap().execute(
        "UPDATE usage_turns SET updated_ms = started_ms - 1 WHERE id = 'bad'",
        [],
    );
    assert_eq!(changed.unwrap(), 1);
    laptop.used(&folder, "c", (work.as_str(), home)).await;
    laptop.ask("relay.retry", json!({})).await;
    main.counts(2, Dimension::Machine).await;
    let status = laptop
        .until("copied", |status| {
            !status["joined"]["usage"]["copied_at"].is_null()
        })
        .await;
    assert!(status["joined"]["usage"]["problem"].is_null(), "{status}");
}
