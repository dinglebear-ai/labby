//! Agents on a Codex account that is removed while they run: they go on, and
//! once the last of them has stopped nothing of the account is left.

use std::sync::Arc;

use super::conformance_tests::{NoSecrets, eventually};
use super::*;
use crate::accounts::Accounts;
use crate::{AccountResolver as _, OwnerId};

/// Renews its login in `CODEX_HOME` at each prompt and as it stops. It leaves
/// at once when it is asked to `crash`.
const AGENT: &str = r#"
import json, os, pathlib, sys, uuid
home = pathlib.Path(os.environ["CODEX_HOME"])
def renew():
    home.mkdir(parents=True, exist_ok=True)
    (home / "auth.json").write_text("{}")
for line in sys.stdin:
    message = json.loads(line)
    if message.get("id") is None:
        continue
    result = {}
    if message["method"] == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"close": {}}}}
    elif message["method"] == "session/new":
        result = {"sessionId": str(uuid.uuid4())}
    elif message["method"] == "session/prompt":
        renew()
        if message["params"]["prompt"][0]["text"] == "crash":
            os._exit(1)
        result = {"stopReason": "end_turn"}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
renew()
"#;

struct Agents {
    dir: tempfile::TempDir,
    accounts: Accounts,
    runtime: AcpProviderRuntime,
    _events: tokio::sync::mpsc::Receiver<ProviderEvent>,
}

fn jake() -> OwnerId {
    OwnerId::new("jake")
}

fn agents(own: impl FnOnce(Accounts, &std::path::Path) -> Accounts) -> Agents {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("agent.py");
    std::fs::write(&script, AGENT).unwrap();
    let accounts = Accounts::memory(dir.path().join("codex"), Arc::new(NoSecrets)).unwrap();
    let accounts = own(accounts, dir.path());
    let config = ProviderConfig {
        codex: LaunchSpec {
            command: "python3".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: BTreeMap::new(),
        },
        ..ProviderConfig::default()
    };
    let (sink, events) = tokio::sync::mpsc::channel(64);
    let runtime = AcpProviderRuntime::new(config, sink).with_accounts(accounts.clone());
    Agents {
        dir,
        accounts,
        runtime,
        _events: events,
    }
}

impl Agents {
    /// Start session `name`. One with an `option` of its own has a process of
    /// its own.
    async fn start(&self, name: &str, account: &AccountId, option: Option<u32>) -> SessionId {
        let account = self
            .accounts
            .resolve(&jake(), ProviderKind::Codex, Some(account))
            .await
            .unwrap();
        let mut extras = crate::SessionExtras::default();
        if let Some(limit) = option {
            let limit = json!(limit);
            extras
                .agent_options
                .insert("tool_output_token_limit".into(), limit);
        }
        let session_id = SessionId::new(name);
        let request = StartSession {
            session_id: session_id.clone(),
            owner: jake(),
            provider: ProviderKind::Codex,
            account,
            cwd: self.dir.path().to_path_buf(),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            resume: None,
            fork: None,
            extras,
        };
        self.runtime.start(request).await.unwrap();
        session_id
    }

    async fn say(&self, session: &SessionId, text: &str) -> Result<Value> {
        let prompt = json!({"prompt": [{"type": "text", "text": text}]});
        self.runtime
            .request(session, "session/prompt", prompt)
            .await
    }
}

#[tokio::test]
async fn a_running_agent_goes_on_and_its_removed_account_is_cleared_when_it_stops() {
    let agents = agents(|accounts, _| accounts);
    let (account, login) = agents.accounts.add_codex(&jake(), "work").await.unwrap();
    let home = login.codex_home;
    let session = agents.start("s1", &account.id, None).await;
    agents.accounts.remove(&jake(), &account.id).await.unwrap();
    assert!(!home.exists());

    let answer = agents.say(&session, "hello").await.unwrap();
    assert_eq!(answer["stopReason"], "end_turn");
    assert!(home.join("auth.json").is_file(), "the agent renewed it");

    agents.runtime.close(&session).await.unwrap();
    eventually(|| !home.exists()).await;
}

#[tokio::test]
async fn a_removed_accounts_folder_stays_until_its_last_agent_stops() {
    let agents = agents(|accounts, _| accounts);
    let (account, login) = agents.accounts.add_codex(&jake(), "work").await.unwrap();
    let home = login.codex_home;
    let first = agents.start("s1", &account.id, None).await;
    let second = agents.start("s2", &account.id, Some(1000)).await;
    agents.accounts.remove(&jake(), &account.id).await.unwrap();
    agents.say(&second, "hello").await.unwrap();

    agents.runtime.close(&first).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(home.join("auth.json").is_file(), "the other one runs on it");

    agents.runtime.close(&second).await.unwrap();
    eventually(|| !home.exists()).await;
}

#[tokio::test]
async fn an_agent_that_exits_by_itself_leaves_nothing_of_a_removed_account() {
    let agents = agents(|accounts, _| accounts);
    let (account, login) = agents.accounts.add_codex(&jake(), "work").await.unwrap();
    let session = agents.start("s1", &account.id, None).await;
    agents.accounts.remove(&jake(), &account.id).await.unwrap();
    agents.say(&session, "crash").await.unwrap_err();
    eventually(|| !login.codex_home.exists()).await;
}

#[tokio::test]
async fn a_shutdown_clears_removed_accounts_before_it_is_done() {
    let agents = agents(|accounts, _| accounts);
    let (gone, gone_login) = agents.accounts.add_codex(&jake(), "gone").await.unwrap();
    let (kept, kept_login) = agents.accounts.add_codex(&jake(), "kept").await.unwrap();
    agents.start("s1", &gone.id, None).await;
    agents.start("s2", &kept.id, None).await;
    agents.accounts.remove(&jake(), &gone.id).await.unwrap();

    agents.runtime.shutdown().await;
    assert!(!gone_login.codex_home.exists());
    let kept = kept_login.codex_home;
    assert!(kept.join("auth.json").is_file(), "an account Labby has");
    assert!(kept.join("config.toml").is_file());
}

#[tokio::test]
async fn the_machines_own_login_stays_when_its_account_is_removed() {
    let agents = agents(|accounts, dir| accounts.on_machine(jake(), &dir.join("home")));
    let account = agents
        .accounts
        .add_machine_login(&jake(), ProviderKind::Codex, "machine")
        .await
        .unwrap();
    let session = agents.start("s1", &account.id, None).await;
    agents.accounts.remove(&jake(), &account.id).await.unwrap();
    agents.say(&session, "hello").await.unwrap();
    agents.runtime.close(&session).await.unwrap();
    agents.runtime.shutdown().await;
    assert!(agents.dir.path().join("home/.codex/auth.json").is_file());
}

#[tokio::test]
async fn an_agent_that_cannot_start_clears_what_another_left() {
    let agents = agents(|accounts, _| accounts);
    let (account, login) = agents.accounts.add_codex(&jake(), "work").await.unwrap();
    let home = login.codex_home;
    let launch = agents
        .accounts
        .resolve(&jake(), ProviderKind::Codex, Some(&account.id))
        .await
        .unwrap();
    agents.accounts.remove(&jake(), &account.id).await.unwrap();
    // Left by an agent that stopped while this one was about to start.
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("auth.json"), "{}").unwrap();
    let (sink, _events) = tokio::sync::mpsc::channel(64);
    let mut config = agents.runtime.config.clone();
    config.codex.command = agents.dir.path().join("none").to_string_lossy().into();
    let runtime = AcpProviderRuntime::new(config, sink).with_accounts(agents.accounts.clone());
    runtime
        .list_sessions(ProviderKind::Codex, &launch, json!({}))
        .await
        .unwrap_err();
    assert!(!home.exists());
}
