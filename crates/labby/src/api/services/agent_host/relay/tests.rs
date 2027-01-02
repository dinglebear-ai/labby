//! Two and more Labbys in one process, over real sockets.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use labby_agent_host::accounts::{Accounts, CLAUDE_TOKEN_ENV, SecretSealer};
use labby_agent_host::approvals::Approvals;
use labby_agent_host::host::Host;
use labby_agent_host::map::AcpMapper;
use labby_agent_host::provider::{AcpProviderRuntime, ProviderConfig};
use labby_agent_host::store::SqliteSessionStore;
use labby_agent_host::usage::{Dimension, Query, Usage};
use labby_agent_host::{
    AccountId, AccountResolver as _, AgentHostError, OwnerId, ProviderKind, SecretValue,
};
use serde_json::json;

use super::*;
use crate::config::AgentHostPreferences;
use crate::dispatch::agent_host::relay::{OpenHost, OpenUsage, Setup, pipe};
use crate::dispatch::agent_host::shared_settings::SharedSettings;
use crate::dispatch::agent_host::{self, AgentHostDispatchContext, LabbyHost};

const TOKEN: &str = "sk-ant-oat-made-up";
const CLAUDE: ProviderKind = ProviderKind::Claude;
const DROP_ME: &str = "drop me";
const FELL_BEHIND: &str = "this client fell behind; connect again";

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
    config: std::path::PathBuf,
    /// Whose settings it says it takes.
    followed: Arc<std::sync::Mutex<Option<String>>>,
    approvals: Approvals,
}

impl Labby {
    fn start(folder: &tempfile::TempDir, name: &'static str) -> Self {
        drop(rustls::crypto::ring::default_provider().install_default());
        let database = folder.path().join(format!("{name}.sqlite3"));
        let accounts = Accounts::open(&database, folder.path().join(name), Arc::new(Plain));
        let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../labby-agent-host/src/accounts/sign_in/fake_login.py");
        let accounts = Arc::new(accounts.unwrap().with_codex_program(fake));
        // Says whose chats these are and then repeats what it hears, until it
        // is asked to drop the client.
        let open_host: OpenHost = Arc::new(move |owner| {
            Box::pin(async move {
                let (client, mut host) = pipe();
                tokio::spawn(async move {
                    host.inbound.send(format!("{owner} on {name}")).await.ok();
                    while let Some(text) = host.outbound.recv().await {
                        if text == DROP_ME {
                            host.dropped.set(FELL_BEHIND.into()).unwrap();
                            break;
                        }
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
        let config = folder.path().join(format!("{name}.toml"));
        let followed = Arc::<std::sync::Mutex<Option<String>>>::default();
        let says = Arc::clone(&followed);
        let approvals = Approvals::new(
            folder.path().join(format!("{name}-approvals.sqlite3")),
            folder.path().to_owned(),
        );
        let relay = Relay::new(Setup {
            settings: SharedSettings::new(config.clone(), Arc::new(|_| {}))
                .with_approvals(approvals.clone())
                .with_followed(Arc::new(move |labby| *says.lock().unwrap() = labby)),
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
            config,
            followed,
            approvals,
        }
    }

    fn followed(&self) -> Option<String> {
        self.followed.lock().unwrap().clone()
    }

    /// Save `config.toml` as a person does, with the watcher seeing it.
    async fn save(&self, config: &str) {
        std::fs::write(&self.config, config).unwrap();
        self.relay.settings_changed().await;
    }

    fn saved(&self) -> String {
        std::fs::read_to_string(&self.config).unwrap_or_default()
    }

    /// Wait until `config.toml` holds `line`.
    async fn takes(&self, line: &str) {
        for _ in 0..400 {
            if self.saved().contains(line) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never took {line}: {}", self.saved());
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
        self.act_on(None, action, params).await
    }

    async fn act_on(
        &self,
        host: Option<LabbyHost>,
        action: &str,
        params: Value,
    ) -> Result<Value, ToolError> {
        let context = AgentHostDispatchContext {
            actor: None,
            owner: self.owner.clone(),
            accounts: Arc::clone(&self.accounts),
            made_by: Some(MadeBy {
                issuer: "https://accounts.example".into(),
                subject: "jake".into(),
                email: None,
            }),
            relay: Some(Arc::clone(&self.relay)),
            links: agent_host::peers::Links::new(None, "", None),
            caller: agent_host::usage::UsageCaller::default(),
            devices: Err(ToolError::internal_message("no devices here")),
            approvals: Ok(self.approvals.clone()),
            host,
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
        self.join_as(main, server, name, json!(false)).await
    }

    /// `accounts_only` is null for what both do when nobody says.
    async fn join_as(&self, main: &Self, server: &Server, name: &str, only: Value) -> Value {
        let invite = json!({"machine": name, "accounts_only": only});
        let invite = main.ask("relay.invite", invite).await;
        let params = json!({"url": server.url(), "code": invite["code"], "accounts_only": only});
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

    /// Wait until all token use is sent. Its time can be of an earlier round,
    /// and then the problem since then is still there.
    async fn usage_sent(&self) {
        self.until("copied", |status| {
            let usage = &status["joined"]["usage"];
            !usage["copied_at"].is_null() && usage["problem"].is_null()
        })
        .await;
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
        .until("connected with a loan", |status| {
            let machine = &status["machines"][0];
            machine["connected"] == true && !machine["loans"][0].is_null()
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

/// Labby asks the agent of each account what it offers, over and over. That does
/// not keep an account on loan, unless a chat uses it.
#[tokio::test]
async fn a_look_gives_the_login_back_unless_a_chat_uses_it() {
    let (_folder, main, server, laptop, work) = two().await;
    laptop.connected().await;
    let look = async || {
        let found = laptop
            .accounts
            .resolve_to_look(&laptop.owner, CLAUDE, &work);
        assert_eq!(found.await.unwrap().env[CLAUDE_TOKEN_ENV].expose(), TOKEN);
    };
    let over = || laptop.accounts.look_over(&laptop.owner, &work);
    let lent = |status: &Value| status["machines"][0]["loans"].as_array().unwrap().len();
    let held = async || {
        let status = laptop.ask("relay.status", json!({})).await;
        status["joined"]["loans"].as_array().unwrap().len()
    };
    look().await;
    assert_eq!(lent(&main.ask("relay.status", json!({})).await), 1);
    over();
    assert_eq!(held().await, 0);
    main.until("given back", |status| lent(status) == 0).await;

    // A chat starts during a look, and then one runs through the next look.
    look().await;
    laptop.token(Some(&work)).await.unwrap();
    over();
    look().await;
    over();
    assert_eq!(held().await, 1);

    // The account cannot be had while the main Labby is away.
    let reachable = async || laptop.accounts.usable().await.unwrap()[0].reachable;
    assert!(reachable().await);
    server.task.abort();
    main.relay.shut_down().await;
    laptop
        .until("waiting", |status| status["joined"]["state"] == "waiting")
        .await;
    assert!(!reachable().await);
    let back = Labby::start(&_folder, "main");
    let _server = back.serve(Some(server.address)).await;
    laptop.connected().await;
    assert!(reachable().await);
}

#[tokio::test]
async fn a_machine_that_crashed_comes_back_and_its_old_loans_end() {
    let (folder, main, _server, laptop, _work) = two().await;
    laptop.token(None).await.unwrap();
    let loans = |status: &Value| status["machines"][0]["loans"].as_array().unwrap().len();
    main.until("on loan", |status| loans(status) == 1).await;
    // Nothing is given back: only the connections go.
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
        // The host's reason comes through every Labby between.
        chat.inbound.send(DROP_ME.into()).await.unwrap();
        assert_eq!(hear(&mut chat).await, None);
        assert_eq!(chat.dropped.get().map(String::as_str), Some(FELL_BEHIND));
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
async fn a_session_moves_to_a_machine_that_joined() {
    let (_folder, main, _server, laptop, _work) = two().await;
    main.until("connected", |status| {
        status["machines"][0]["connected"] == true
    })
    .await;
    let (events, _received) = tokio::sync::mpsc::channel(1);
    let host = Host::with_agents(
        AgentHostPreferences::default().limits(),
        labby_agent_host::host::default_agents(),
        SqliteSessionStore::memory().unwrap(),
        Arc::new(AcpProviderRuntime::new(
            ProviderConfig::default(),
            events.clone(),
        )),
        Arc::clone(&main.accounts),
        AcpMapper::new(events),
    );
    let ask = |machine: &'static str| {
        let wanted = json!({ "session": "a", "to": machine });
        main.act_on(Some(host.clone()), "sessions.move", wanted)
    };
    let nobody = ask("nobody").await.unwrap_err();
    assert_eq!(nobody.kind(), "gateway_unavailable", "{nobody}");
    // Its host was opened: this one only repeats what it hears, so the move
    // waits for an answer until the machine goes away.
    let (moved, ()) = tokio::join!(ask("laptop"), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        laptop.relay.shut_down().await;
    });
    let moved = moved.unwrap_err();
    assert!(
        moved.user_message().contains("the Labby `laptop`"),
        "{moved}"
    );
}

/// A linked server can have the name of a machine that joined, and nobody could
/// tell which of the two opens.
#[tokio::test]
async fn a_name_that_a_link_and_a_joined_machine_share_is_refused() {
    let (folder, main, server, laptop, _work) = two().await;
    let desk = Labby::start(&folder, "desk");
    desk.join_as(&main, &server, "desk", json!(true)).await;
    let twice = main.relay.refuse_twice(&main.owner, "laptop").await;
    assert_eq!(twice.unwrap_err().kind(), "conflict");
    let eve = OwnerId::new("eve");
    main.relay.refuse_twice(&eve, "laptop").await.unwrap();
    // It opens no chats, so the name can only mean the link.
    main.relay.refuse_twice(&main.owner, "desk").await.unwrap();
    // As `join --main-upstream main` leaves it: both are the same Labby.
    laptop.connected().await;
    let same = laptop.relay.refuse_twice(&laptop.owner, "main").await;
    same.unwrap();
}

#[tokio::test]
async fn a_machine_only_borrows_unless_more_is_asked_for() {
    let (folder, main, server, _laptop, _work) = two().await;
    let desk = Labby::start(&folder, "desk");
    // Nobody said that it may do more.
    desk.join_as(&main, &server, "desk", Value::Null).await;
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
    let unknown = format!("Bearer {}", "0".repeat(64));
    for (key, kind) in [
        (None, KEY_MISSING),
        (Some("Bearer nope"), KEY_MISSING),
        (Some("Basic nope"), KEY_MISSING),
        (Some("Bearer "), KEY_MISSING),
        (Some(unknown.as_str()), KEY_REFUSED),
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
        assert_eq!(body["kind"], kind, "{key:?}");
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
    laptop.usage_sent().await;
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
    laptop.usage_sent().await;
}

/// Signing out is not losing administrator rights.
#[tokio::test]
async fn an_owner_who_signed_out_keeps_their_machines() {
    let dir = tempfile::tempdir().unwrap();
    let config = labby_auth::config::AuthConfig {
        mode: labby_auth::config::AuthMode::OAuth,
        public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
        sqlite_path: dir.path().join("auth.db"),
        key_path: dir.path().join("auth-jwt.pem"),
        bootstrap_secret: Some("bootstrap-secret".to_string()),
        admin_emails: vec!["jake@example.com".into()],
        google: labby_auth::config::GoogleConfig {
            client_id: "client-id".to_string(),
            client_secret: "client-secret".to_string(),
            callback_url: None,
            callback_path: "/auth/google/callback".to_string(),
            scopes: vec!["openid".into(), "email".into(), "profile".into()],
        },
        token_encryption_key: Some(
            labby_auth::at_rest::TokenEncryptionKey::from_encoded(
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
            )
            .unwrap(),
        ),
        ..labby_auth::config::AuthConfig::default()
    };
    let auth = AuthState::new(config).await.unwrap();
    let issuer = "https://accounts.google.com";
    // Signed in an hour ago; the session is gone since.
    let then = jiff::Timestamp::now().as_second() - 3600;
    auth.store
        .upsert_verified_inbound_identity(issuer, "jake", "jake@example.com", then)
        .await
        .unwrap();
    // No access store yet, so only the listed address says who is one.
    let access = crate::access::AccessRuntime::initialize(dir.path().join("access.db")).await;
    let state = AppState::new().with_access_runtime(Arc::new(access));
    let is_admin = still_admin(state.with_oauth_state(auth.clone()));
    let by = MadeBy {
        issuer: issuer.into(),
        subject: "jake".into(),
        email: Some("jake@example.com".into()),
    };
    assert!(is_admin(by.clone()).await.unwrap(), "before the cleanup");
    // Labby runs this by itself every now and then.
    auth.store.cleanup_expired().await.unwrap();
    assert!(is_admin(by.clone()).await.unwrap(), "after the cleanup");
    // Taking the address off the list does withdraw it, signed in or not.
    let other = MadeBy {
        email: Some("former@example.com".into()),
        ..by.clone()
    };
    assert!(!is_admin(other).await.unwrap(), "no longer listed");
    // What they prove now counts for more than what they proved then.
    let now = jiff::Timestamp::now().as_second();
    auth.store
        .upsert_verified_inbound_identity(issuer, "jake", "new@example.com", now)
        .await
        .unwrap();
    assert!(!is_admin(by).await.unwrap(), "another address now");
}

/// A proxy that keeps the key to itself is not the main Labby's refusal.
#[tokio::test]
async fn a_key_lost_on_the_way_ends_no_link() {
    let (_folder, main, server, laptop, _work) = two().await;
    laptop.connected().await;
    let address = server.address;
    server.task.abort();
    main.relay.shut_down().await;
    drop(main);
    let main = Labby::start(&_folder, "main");
    let strip = axum::middleware::map_request(|mut request: axum::extract::Request| async move {
        request.headers_mut().remove("authorization");
        request
    });
    let yes: StillAdmin = Arc::new(|_| Box::pin(async { Ok(true) }));
    let router = test_router(Arc::clone(&main.relay), yes).layer(strip);
    let listener = loop {
        match tokio::net::TcpListener::bind(address).await {
            Ok(listener) => break listener,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    let proxy = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    laptop.ask("relay.retry", json!({})).await;
    laptop
        .until("told why", |status| {
            let reason = status["joined"]["reason"].as_str().unwrap_or_default();
            assert_ne!(status["joined"]["state"], "ended", "{status}");
            reason.contains("Authorization header")
        })
        .await;
    proxy.abort();
    let _server = main.serve(Some(address)).await;
    laptop.ask("relay.retry", json!({})).await;
    laptop.connected().await;
}

/// A machine whose opening is under way when it is removed gets no agent host.
#[tokio::test]
async fn a_machine_removed_while_it_opens_a_host_is_cut_off() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let folder = tempfile::tempdir().unwrap();
    let mut main = Labby::start(&folder, "main");
    let (asked, go) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let slow: OpenHost = {
        let (asked, go) = (Arc::clone(&asked), Arc::clone(&go));
        Arc::new(move |owner| {
            let (asked, go) = (Arc::clone(&asked), Arc::clone(&go));
            Box::pin(async move {
                asked.notify_one();
                go.notified().await;
                let (client, mut host) = pipe();
                tokio::spawn(async move {
                    host.inbound.send(format!("{owner} on main")).await.ok();
                    while let Some(text) = host.outbound.recv().await {
                        if host.inbound.send(text).await.is_err() {
                            break;
                        }
                    }
                });
                Ok(client)
            })
        })
    };
    main.relay = Relay::new(Setup {
        settings: SharedSettings::new(main.config.clone(), Arc::new(|_| {})),
        accounts: Arc::clone(&main.accounts),
        installation: "installation-main".into(),
        name: "main".into(),
        public_url: None,
        open_host: slow,
        open_usage: Arc::clone(&main.open_usage),
    })
    .unwrap();
    let server = main.serve(None).await;
    main.share("work").await;
    let invite = main
        .ask(
            "relay.invite",
            json!({"machine": "laptop", "accounts_only": false}),
        )
        .await;
    let answer: Value = reqwest::Client::new()
        .post(format!("{}/agent-relay/join", server.url()))
        .json(&json!({"code": invite["code"], "installation": "laptop"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = answer["key"].as_str().unwrap().to_owned();
    let address = format!("ws://{}/agent-relay/hosts/main", server.address);
    let dial = tokio::spawn(async move {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        let mut request = address.into_client_request().unwrap();
        let shown = format!("Bearer {key}").parse().unwrap();
        request.headers_mut().insert("authorization", shown);
        tokio_tungstenite::connect_async(request).await
    });
    tokio::time::timeout(Duration::from_secs(10), asked.notified())
        .await
        .unwrap();
    main.ask("relay.remove", json!({"machine": "laptop"})).await;
    go.notify_one();
    let Ok((mut socket, _)) = dial.await.unwrap() else {
        return;
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    let typed = tokio_tungstenite::tungstenite::Message::Text("rm -rf".into());
    socket.send(typed).await.ok();
    let mut heard = Vec::new();
    while let Ok(Some(Ok(message))) =
        tokio::time::timeout(Duration::from_secs(3), socket.next()).await
    {
        if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
            heard.push(text.to_string());
        }
    }
    assert!(!heard.contains(&"rm -rf".to_owned()), "{heard:?}");
}

/// A turn ran while the machine's clock was two days ahead. The clock is right
/// again; the turn's time stays as it was written.
#[tokio::test]
async fn a_turn_from_a_wrong_clock_does_not_hold_up_the_others() {
    let (folder, main, _server, laptop, work) = two().await;
    let home = Some("installation-main");
    // Nothing is copied until all three are there.
    main.records.store(false, Ordering::Relaxed);
    laptop.used(&folder, "ahead", (work.as_str(), home)).await;
    let file = folder.path().join("usage-laptop/usage.sqlite3");
    let days = 2 * 24 * 60 * 60 * 1000_i64;
    let changed = rusqlite::Connection::open(file).unwrap().execute(
        "UPDATE usage_turns SET started_ms = started_ms + ?1, updated_ms = updated_ms + ?1",
        [days],
    );
    assert_eq!(changed.unwrap(), 1);
    laptop.used(&folder, "b", (work.as_str(), home)).await;
    laptop.used(&folder, "c", (work.as_str(), home)).await;
    main.records.store(true, Ordering::Relaxed);
    laptop.ask("relay.retry", json!({})).await;
    main.counts(3, Dimension::Machine).await;
    laptop.usage_sent().await;
}

/// A chat that began under the old login is refused after the new one was
/// borrowed for another chat, and before the list was brought up to date.
#[tokio::test]
async fn a_limit_of_an_old_chat_is_not_counted_against_the_login_borrowed_since() {
    let folder = tempfile::tempdir().unwrap();
    let main = Labby::start(&folder, "main");
    let (one, two) = (main.share("one").await, main.share("two").await);
    let pool = json!({"label": "all", "account_ids": [one, two]});
    let pool = main.ask("pools.create", pool).await["id"].clone();
    let switch = json!({"pool_id": pool, "switch_at_limit": true});
    main.ask("pools.update", switch).await;
    main.ask("relay.share", json!({"id": pool})).await;
    // A proxy that passes no WebSockets on, which the relay allows for.
    let yes: StillAdmin = Arc::new(|_| Box::pin(async { Ok(true) }));
    let plain = axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            if request.uri().path().ends_with("/connect") {
                return StatusCode::NOT_FOUND.into_response();
            }
            next.run(request).await
        },
    );
    let router = test_router(Arc::clone(&main.relay), yes).layer(plain);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let server = Server { address, task };
    let laptop = Labby::start(&folder, "laptop");
    laptop.join(&main, &server, "laptop").await;

    let began = Instant::now();
    assert_eq!(laptop.token(Some(&one)).await.unwrap(), TOKEN);
    // Signed in to again on the main Labby.
    let database = rusqlite::Connection::open(folder.path().join("main.sqlite3")).unwrap();
    let read = "SELECT sealed FROM accounts WHERE id = ?1";
    let mut sealed: Vec<u8> = database
        .query_row(read, [one.as_str()], |row| row.get(0))
        .unwrap();
    let at = sealed.len() - TOKEN.len() - 1;
    sealed[at] ^= 0xff;
    let write = "UPDATE accounts SET sealed = ?2 WHERE id = ?1";
    database
        .execute(write, rusqlite::params![one.as_str(), sealed])
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Another chat starts under the new login.
    assert_eq!(laptop.token(Some(&one)).await.unwrap(), TOKEN);
    let limit = laptop
        .accounts
        .after_limit(&laptop.owner, &one, began)
        .await;
    assert_eq!(limit.unwrap().unwrap().next.unwrap().0, one);
}

/// Joined for accounts only first, and then in full: the own use from before
/// belongs to what the owner's chats used there.
#[tokio::test]
async fn a_full_join_after_an_accounts_only_one_sends_the_rest() {
    let folder = tempfile::tempdir().unwrap();
    let main = Labby::start(&folder, "main");
    let server = main.serve(None).await;
    let work = main.share("work").await;
    let laptop = Labby::start(&folder, "laptop");
    let borrowed = (work.as_str(), Some("installation-main"));
    laptop.used(&folder, "own", ("its-own", None)).await;
    laptop.used(&folder, "a", borrowed).await;
    // Joined for accounts only again, it sends what it borrowed meanwhile.
    for (accounts_only, turn, turns) in
        [(true, None, 1), (false, Some("b"), 3), (true, Some("c"), 4)]
    {
        if let Some(turn) = turn {
            laptop.ask("relay.leave", json!({})).await;
            laptop.used(&folder, turn, borrowed).await;
        }
        let invite = main.ask("relay.invite", json!({"machine": "laptop"})).await;
        let params =
            json!({"url": server.url(), "code": invite["code"], "accounts_only": accounts_only});
        laptop.ask("relay.join", params).await;
        laptop.usage_sent().await;
        main.counts(turns, Dimension::Machine).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn joined_codex_approves_only_the_shared_account_on_the_target_machine() {
    let (folder, main, server, laptop, claude) = two().await;
    laptop.connected().await;
    let (account, _) = main.accounts.add_codex(&main.owner, "codex").await.unwrap();
    let hub = &main.relay.hub;
    let params = json!({"account_id":account.id});
    let start = "agent_host.accounts.sign_in";
    assert!(
        hub.codex(&main.owner, "laptop", start, &params)
            .await
            .is_err()
    );
    main.ask("relay.share", json!({"id":account.id})).await;
    laptop.has(2).await;
    assert!(
        hub.codex(&main.owner, "laptop", start, &json!({"account_id":claude}))
            .await
            .is_err()
    );
    assert!(
        hub.codex(&main.owner, "laptop", "agent_host.accounts.remove", &params)
            .await
            .is_err()
    );
    let status = hub
        .codex(&main.owner, "laptop", "agent_host.accounts.check", &params)
        .await
        .unwrap();
    assert_eq!(status["ready"], false);
    let started = hub
        .codex(&main.owner, "laptop", start, &params)
        .await
        .unwrap();
    assert_eq!(started["url"], "https://auth.example/codex/device");
    let mut finish = json!({"account_id":account.id,"sign_in_id":started["sign_in_id"]});
    let home = folder.path().join("laptop");
    let pending = std::fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains("/.sign-in-"))
        .unwrap();
    std::fs::write(pending.join("approve"), "").unwrap();
    let done = hub
        .codex(
            &main.owner,
            "laptop",
            "agent_host.accounts.sign_in_finish",
            &finish,
        )
        .await
        .unwrap();
    assert_eq!(done["status"], "done");
    let login = std::path::Path::new(account.id.as_str()).join("auth.json");
    assert!(home.join(&login).is_file());
    assert!(!folder.path().join("main").join(&login).exists());
    let started = hub
        .codex(&main.owner, "laptop", start, &params)
        .await
        .unwrap();
    let stop = "agent_host.accounts.sign_in_cancel";
    assert!(
        hub.codex(&main.owner, "laptop", stop, &finish)
            .await
            .is_err()
    );
    finish["sign_in_id"].clone_from(&started["sign_in_id"]);
    assert_eq!(
        hub.codex(&main.owner, "laptop", stop, &finish)
            .await
            .unwrap()["cancelled"],
        true
    );
    let restricted = Labby::start(&folder, "restricted");
    let invite = main
        .ask(
            "relay.invite",
            json!({"machine":"restricted","accounts_only":false}),
        )
        .await;
    restricted
        .ask(
            "relay.join",
            json!({"url":server.url(),"code":invite["code"],"accounts_only":true}),
        )
        .await;
    restricted.connected().await;
    let status = main.ask("relay.status", json!({})).await;
    let machines = status["machines"].as_array().unwrap();
    assert!(
        machines
            .iter()
            .any(|m| m["name"] == "laptop" && m["codex_sign_in"] == true)
    );
    assert!(machines.iter().any(|m| m["name"] == "restricted"
        && m["accounts_only"] == false
        && m["codex_sign_in"] == false));
    let error = hub
        .codex(&main.owner, "restricted", start, &params)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "agent_host_peer_refused");
}

/// Three Labbys: only the one whose owner chose it follows the main one, also
/// when that changes, until it stops.
#[tokio::test]
async fn a_machine_takes_the_main_labbys_settings_only_when_it_is_told_to() {
    let folder = tempfile::tempdir().unwrap();
    let main = Labby::start(&folder, "main");
    main.save("upstream_request_timeout_ms = 90000\n[mcp]\nport = 1234\n")
        .await;
    let server = main.serve(None).await;
    let (laptop, desk) = (
        Labby::start(&folder, "laptop"),
        Labby::start(&folder, "desk"),
    );
    laptop.save("[mcp]\nport = 9999\n").await;
    let status = desk.join(&main, &server, "desk").await;
    assert_eq!(status["joined"]["settings"]["following"], false, "{status}");

    // Chosen as it joins, so they are there when that is answered.
    let invite = main.ask("relay.invite", json!({"machine": "laptop"})).await;
    let params = json!({"url": server.url(), "code": invite["code"], "follow_settings": true});
    let status = laptop.ask("relay.join", params).await;
    let settings = &status["joined"]["settings"];
    assert_eq!(settings["following"], true, "{status}");
    assert!(
        settings["problem"].is_null() && !settings["taken_at"].is_null(),
        "{status}"
    );
    let saved = laptop.saved();
    assert!(
        saved.contains("upstream_request_timeout_ms = 90000"),
        "{saved}"
    );
    assert!(
        saved.contains("port = 9999") && !saved.contains("1234"),
        "{saved}"
    );

    assert_eq!(laptop.followed().as_deref(), Some("main"));

    // A change goes out at once.
    main.save("upstream_request_timeout_ms = 80000\n[agent_host]\nidle_stop_minutes = 7\n")
        .await;
    laptop.takes("upstream_request_timeout_ms = 80000").await;
    let status = laptop
        .until("told of the restart", |status| {
            status["joined"]["settings"]["needs_restart"] == json!(["agent_host.idle_stop_minutes"])
        })
        .await;
    assert!(
        status["joined"]["settings"]["problem"].is_null(),
        "{status}"
    );
    desk.connected().await;
    assert_eq!(desk.saved(), "");

    // What was taken stays, and nothing more comes.
    let status = laptop
        .ask("relay.follow_settings", json!({"follow": false}))
        .await;
    assert_eq!(status["joined"]["settings"]["following"], false, "{status}");
    assert_eq!(laptop.followed(), None);
    main.save("upstream_request_timeout_ms = 70000\n").await;
    laptop.ask("relay.retry", json!({})).await;
    assert!(laptop.saved().contains("80000"), "{}", laptop.saved());

    let status = desk.ask("relay.follow_settings", json!({})).await;
    assert_eq!(status["joined"]["settings"]["following"], true, "{status}");
    desk.takes("70000").await;

    // Also when the main Labby ends it. The settings stay.
    assert_eq!(desk.followed().as_deref(), Some("main"));
    main.ask("relay.remove", json!({"machine": "desk"})).await;
    desk.until("ended", |status| status["joined"]["state"] == "ended")
        .await;
    assert_eq!(desk.followed(), None);
    assert!(desk.saved().contains("70000"), "{}", desk.saved());
}

/// The settings are the whole installation's, so one person's choice stands
/// until that person takes it back.
#[tokio::test]
async fn one_person_chooses_whose_settings_a_machine_takes() {
    let (folder, main, server, mut laptop, _) = two().await;
    let first = laptop.owner.clone();
    laptop.ask("relay.follow_settings", json!({})).await;
    laptop.owner = OwnerId::new("another-person");
    let alone = laptop.act("relay.follow_settings", json!({})).await;
    assert_eq!(alone.unwrap_err().kind(), "conflict");
    // Refused before the code is used up, so it still works without that.
    let invite = main
        .ask("relay.invite", json!({"machine": "laptop-too"}))
        .await;
    let mut params = json!({"url": server.url(), "code": invite["code"], "follow_settings": true});
    let both = laptop.act("relay.join", params.clone()).await;
    assert_eq!(both.unwrap_err().kind(), "conflict");
    params.as_object_mut().unwrap().remove("follow_settings");
    let status = laptop.ask("relay.join", params).await;
    assert_eq!(status["joined"]["settings"]["following"], false, "{status}");
    for follow in [true, false] {
        let refused = laptop
            .act("relay.follow_settings", json!({"follow": follow}))
            .await;
        assert_eq!(refused.unwrap_err().kind(), "conflict");
    }

    // Leaving ends it, and then another may choose.
    let second = std::mem::replace(&mut laptop.owner, first);
    laptop.ask("relay.leave", json!({})).await;
    let left = laptop.act("relay.follow_settings", json!({})).await;
    assert_eq!(left.unwrap_err().kind(), "not_found");
    laptop.owner = second;
    let status = laptop.ask("relay.follow_settings", json!({})).await;
    assert_eq!(status["joined"]["settings"]["following"], true, "{status}");
    drop(folder);
}

#[tokio::test]
async fn settings_never_go_in_a_circle_and_a_broken_file_keeps_no_account_away() {
    let (_folder, main, _server, laptop, _work) = two().await;
    laptop.save("upstream_request_timeout_ms = 60000\n").await;
    // The main Labby takes its own from the machine that joins it.
    let back = laptop.serve(None).await;
    main.join(&laptop, &back, "main").await;
    // One exchange can have begun before the choice, so the one after it tells.
    main.ask("relay.follow_settings", json!({})).await;
    main.takes("60000").await;
    let problem = |status: &Value| status["joined"]["settings"]["problem"].clone();
    assert!(problem(&main.connected().await).is_null());
    laptop.ask("relay.follow_settings", json!({})).await;
    let without = |status: &Value| {
        let said = problem(status);
        said.as_str()
            .is_some_and(|said| said.contains("gives no settings"))
    };
    laptop.until("told that there are none", without).await;
    assert!(laptop.saved().contains("60000"), "{}", laptop.saved());

    main.ask("relay.follow_settings", json!({"follow": false}))
        .await;
    laptop.ask("relay.retry", json!({})).await;
    laptop
        .until("given some", |status| problem(status).is_null())
        .await;
    std::fs::write(&main.config, "not = = toml").unwrap();
    main.share("spare").await;
    laptop.has(2).await;
    laptop
        .until("told of the problem", |status| !problem(status).is_null())
        .await;
    assert_eq!(laptop.token(None).await.unwrap(), TOKEN);
}

/// A person's rules hold on the Labbys that follow their main one, as long as
/// they follow it. The folders they trust are each machine's own.
#[tokio::test]
async fn approval_rules_go_where_the_settings_do_and_folders_stay() {
    let (folder, main, _server, laptop, _work) = two().await;
    // Not in the folder with Labby's own data, which nobody can trust.
    let other = tempfile::tempdir().unwrap();
    let app = other.path().join("app");
    std::fs::create_dir(&app).unwrap();
    let rule = |action: &str| json!({"tool": "Bash", "match": action, "made_in": "made-up app"});
    main.ask("approvals.add", rule("git status")).await;
    main.ask("approvals.add", json!({"folder": app})).await;
    laptop.ask("approvals.add", rule("git log")).await;
    let named = |list: &Value| -> Vec<String> {
        let rules = list["rules"].as_array().unwrap().iter();
        let mut named: Vec<_> =
            (rules.map(|rule| rule["match"].as_str().unwrap().into())).collect();
        named.sort();
        named
    };
    let has = async |want: &[&str]| {
        for _ in 0..400 {
            let list = laptop.ask("approvals.list", json!({})).await;
            if named(&list) == want {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never had {want:?}");
    };
    laptop.ask("relay.retry", json!({})).await;
    has(&["git log"]).await;

    laptop.ask("relay.follow_settings", json!({})).await;
    let list = has(&["git log", "git status"]).await;
    assert_eq!(list["folders"], json!([]));
    assert_eq!(list["from"], "main");
    let from_main = list["rules"].as_array().unwrap();
    let from_main = from_main
        .iter()
        .find(|rule| rule["followed"] == true)
        .unwrap();
    assert_eq!(from_main["match"], "git status");
    let change = laptop
        .act("approvals.remove", json!({"id": from_main["id"]}))
        .await;
    assert_eq!(change.unwrap_err().kind(), "not_found");

    // A change goes out at once.
    main.ask("approvals.add", rule("git diff")).await;
    has(&["git diff", "git log", "git status"]).await;
    let id = from_main["id"].clone();
    main.ask("approvals.set", json!({"id": id, "on": false}))
        .await;
    has(&["git diff", "git log"]).await;

    laptop
        .ask("relay.follow_settings", json!({"follow": false}))
        .await;
    has(&["git log"]).await;
    laptop.ask("relay.follow_settings", json!({})).await;
    has(&["git diff", "git log"]).await;
    main.ask("relay.remove", json!({"machine": "laptop"})).await;
    has(&["git log"]).await;

    // Labby stopped before they were gone.
    let rules = main.approvals.to_followers(&main.owner).await.unwrap();
    laptop
        .approvals
        .follow(&laptop.owner, rules, ())
        .await
        .unwrap();
    let list = laptop.ask("approvals.list", json!({})).await;
    assert_eq!(named(&list), ["git diff", "git log"]);
    let again = Labby::start(&folder, "laptop");
    again.relay.connect_joined().await.unwrap();
    has(&["git log"]).await;
}
