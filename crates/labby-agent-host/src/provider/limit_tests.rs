//! Chats that reach a limit of their account, end to end over a stand-in
//! `codex-acp` that keeps its sessions in `CODEX_HOME`, as Codex does.

use std::sync::Arc;

use ahp_types::state::SessionLifecycle;

use super::conformance_tests::{CustomAgent, NoSecrets, connect_with, eventually, open_chat};
use super::v2_tests::{ask, turns};
use super::*;
use crate::accounts::{Accounts, PoolChange};
use crate::store::SqliteSessionStore;
use crate::{OwnerId, SessionId, SessionStore as _};

/// Its account is at its limit while `full` is in its home.
const AGENT: &str = r#"
import json, os, pathlib, sys, time, uuid
home = pathlib.Path(os.environ["CODEX_HOME"])
def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)
for line in sys.stdin:
    message = json.loads(line)
    method, id, params = message.get("method"), message.get("id"), message.get("params") or {}
    if id is None or method is None:
        continue
    session = params.get("sessionId")
    if method == "initialize":
        send(id=id, result={"protocolVersion": 1, "agentCapabilities": {"loadSession": True, "sessionCapabilities": {"delete": {}, "close": {}}}})
    elif method == "session/new":
        session = str(uuid.uuid4())
        day = home / "sessions/2026/12/25"
        day.mkdir(parents=True)
        (day / f"rollout-2026-12-25T00-00-00-{session}.jsonl").write_text("{}\n")
        send(id=id, result={"sessionId": session})
    elif method in ("session/load", "session/resume") and not list(home.glob(f"sessions/*/*/*/*-{session}.jsonl")):
        send(id=id, error={"code": -32600, "message": "no rollout found"})
    elif method == "session/delete":
        for file in home.glob(f"sessions/*/*/*/*-{session}.jsonl"):
            file.unlink()
        send(id=id, result={})
    elif method != "session/prompt":
        send(id=id, result={})
    elif (home / "full").exists():
        with open(home.parent.parent / "prompts", "a") as log: log.write(f"{home.name} {json.dumps(params['prompt'])}\n")
        time.sleep(1 if (home / "slow").exists() else 0)
        send(id=id, error={"code": -32003, "message": "You've hit your usage limit"})
    else:
        with open(home.parent.parent / "prompts", "a") as log: log.write(f"{home.name} {json.dumps(params['prompt'])}\n")
        send(method="session/update", params={"sessionId": session, "update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"from {home.name}"}}})
        send(id=id, result={"stopReason": "end_turn"})
"#;

/// Signed in, and says how much is used.
const CODEX: &str = r#"#!/bin/sh
[ "$1" = login ] && exit 0
read -r line; echo '{"id":1,"result":{}}'; read -r line; read -r line
used=12; [ -e "$CODEX_HOME/full" ] && used=100
echo '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":'$used',"resetsAt":4102448400}}}}'
"#;

/// A chat under the first of two pooled accounts, whose limit is reached.
async fn at_limit(
    switch: bool,
    second_full: bool,
) -> (
    tempfile::TempDir,
    CustomAgent,
    SqliteSessionStore,
    [String; 2],
) {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let (agent, codex) = (dir.path().join("agent.py"), dir.path().join("codex-cli"));
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::write(&codex, CODEX).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let accounts = Accounts::memory(dir.path().join("codex"), Arc::new(NoSecrets))
        .unwrap()
        .with_codex_program(&codex);
    let jake = OwnerId::new("jake");
    let mut ids = Vec::new();
    for (label, full) in [("one", true), ("two", second_full)] {
        let (account, login) = accounts.add_codex(&jake, label).await.unwrap();
        std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();
        if full {
            std::fs::write(login.codex_home.join("full"), "").unwrap();
        }
        ids.push(account.id);
    }
    let names = [ids[0].to_string(), ids[1].to_string()];
    let pool = accounts.create_pool(&jake, "main", ids).await.unwrap();
    let change = PoolChange {
        switch_at_limit: Some(switch),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, change).await.unwrap();

    let config = ProviderConfig {
        codex: LaunchSpec {
            command: "python3".into(),
            args: vec![agent.to_string_lossy().into_owned()],
            env: BTreeMap::new(),
        },
        shutdown_grace: Duration::from_millis(500),
        ..ProviderConfig::default()
    };
    let store = SqliteSessionStore::memory().unwrap();
    let mut agent = connect_with(dir.path(), store.clone(), config, accounts, "codex").await;
    let created = agent
        .call(
            "createSession",
            json!({"channel": CustomAgent::SESSION, "provider": "codex",
                "workingDirectories": ["file:///tmp"], "config": {"account": pool.id}}),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    open_chat(&mut agent).await;
    let dispatcher = agent.dispatcher.clone();
    eventually(|| {
        dispatcher
            .session_state(CustomAgent::SESSION)
            .is_some_and(|state| state.lifecycle == SessionLifecycle::Ready)
    })
    .await;
    ask(&mut agent, "t1").await;
    let refused = turns(&agent, 1).await.remove(0);
    assert_eq!(refused["state"], "error", "{refused}");
    (dir, agent, store, names)
}

#[tokio::test]
async fn a_codex_chat_goes_on_under_the_next_account_with_its_history() {
    let (_dir, mut agent, store, [_, two]) = at_limit(true, false).await;
    let said = turns(&agent, 2).await.remove(1).to_string();
    assert!(said.contains("one has reached its limit"), "{said}");
    assert!(said.contains("goes on under two"), "{said}");
    ask(&mut agent, "t2").await;
    let answered = turns(&agent, 3).await.remove(2);
    assert_eq!(answered["state"], "complete", "{answered}");
    assert_eq!(
        answered["responseParts"][0]["content"],
        format!("from {two}")
    );
    // A restarted Labby finds it there too.
    let stored = store.get_session(&SessionId::new("e2e")).await.unwrap();
    assert_eq!(stored.unwrap().account.unwrap().as_str(), two);
    agent.runtime.shutdown().await;
}

#[tokio::test]
async fn a_codex_chat_with_nowhere_to_go_stays_and_says_so() {
    let (_dir, agent, _, _) = at_limit(true, true).await;
    let said = turns(&agent, 2).await.remove(1).to_string();
    assert!(said.contains("No other account in the pool main"), "{said}");
    assert!(
        said.contains("The first one to try again is one, from Jan 1, 01:00 UTC."),
        "{said}"
    );
    agent.runtime.shutdown().await;
}

#[tokio::test]
async fn a_codex_chat_stays_where_the_pool_does_not_switch() {
    let (_dir, mut agent, _, _) = at_limit(false, false).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    ask(&mut agent, "t2").await;
    let again = turns(&agent, 2).await;
    assert_eq!((again.len(), &again[1]["state"]), (2, &json!("error")));
    // With whose limit it is.
    let said = again[1].to_string();
    assert!(
        said.contains("You've hit your usage limit. This chat runs on your account `one`"),
        "{said}"
    );
    agent.runtime.shutdown().await;
}

/// A message that waits while the turn before it is refused is sent once, to
/// the next account.
#[tokio::test]
async fn a_waiting_message_goes_to_the_next_account_once() {
    let (dir, mut agent, _, [one, two]) = at_limit(true, true).await;
    turns(&agent, 2).await;
    std::fs::remove_file(dir.path().join("codex").join(&two).join("full")).unwrap();
    std::fs::write(dir.path().join("codex").join(&one).join("slow"), "").unwrap();
    std::fs::remove_file(dir.path().join("prompts")).unwrap();
    ask(&mut agent, "t2").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let chat = agent.chat.clone();
    let waits = json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q1",
        "message": {"text": "next", "origin": {"kind": "user"}}});
    assert_eq!(agent.dispatch(&chat, waits).await, None);
    let sent = || std::fs::read_to_string(dir.path().join("prompts")).unwrap();
    eventually(|| sent().contains(&two)).await;
    // Time for one too many.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let seen = sent();
    let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
    let shown = serde_json::to_string_pretty(&state).unwrap();
    let to_two = seen.lines().filter(|line| line.starts_with(&two)).count();
    assert_eq!((seen.lines().count(), to_two), (2, 1), "{seen}\n{shown}");
    agent.runtime.shutdown().await;
}

/// Deleting a chat deletes what it left with the account it moved from.
#[tokio::test]
async fn a_deleted_chat_leaves_nothing_with_its_old_account() {
    let (dir, mut agent, _, [one, two]) = at_limit(true, false).await;
    turns(&agent, 2).await;
    let left = |account: &str| {
        let mut folders = vec![dir.path().join("codex").join(account).join("sessions")];
        let mut files = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    folders.push(entry.path());
                } else {
                    files.push(entry.path());
                }
            }
        }
        files
    };
    assert_eq!((left(&one).len(), left(&two).len()), (1, 1));
    let params = json!({"channel": CustomAgent::SESSION, "_meta": {"acp": {"delete": true}}});
    let answer = agent.call("disposeSession", params).await;
    assert!(answer.get("error").is_none(), "{answer}");
    assert_eq!(left(&two), Vec::<PathBuf>::new());
    assert_eq!(left(&one), Vec::<PathBuf>::new());
    agent.runtime.shutdown().await;
}

/// A chat of an account that was removed cannot be deleted from its agent, and
/// that says what to do. The machine's own login, added again, has it back.
#[tokio::test]
async fn a_chat_is_deleted_once_the_machines_login_is_back() {
    let dir = tempfile::tempdir().unwrap();
    let (script, home) = (dir.path().join("agent.py"), dir.path().join("home"));
    std::fs::write(&script, AGENT).unwrap();
    let jake = OwnerId::new("jake");
    let accounts = Accounts::memory(dir.path().join("codex"), Arc::new(NoSecrets))
        .unwrap()
        .on_machine(jake.clone(), &home);
    let add = |label| accounts.add_machine_login(&jake, ProviderKind::Codex, label);
    let account = add("machine").await.unwrap().id;
    let config = ProviderConfig {
        codex: LaunchSpec {
            command: "python3".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: BTreeMap::new(),
        },
        shutdown_grace: Duration::from_millis(500),
        ..ProviderConfig::default()
    };
    let store = SqliteSessionStore::memory().unwrap();
    let mut agent = connect_with(dir.path(), store, config, accounts.clone(), "codex").await;
    let params = json!({"channel": CustomAgent::SESSION, "provider": "codex",
        "workingDirectories": ["file:///tmp"], "config": {"account": account}});
    let created = agent.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    let dispatcher = agent.dispatcher.clone();
    eventually(|| {
        dispatcher
            .session_state(CustomAgent::SESSION)
            .is_some_and(|state| state.lifecycle == SessionLifecycle::Ready)
    })
    .await;
    let day = home.join(".codex/sessions/2026/12/25");
    let files = || std::fs::read_dir(&day).unwrap().count();
    assert_eq!(files(), 1);

    accounts.remove(&jake, &account).await.unwrap();
    let delete = json!({"channel": CustomAgent::SESSION, "_meta": {"acp": {"delete": true}}});
    let refused = agent.call("disposeSession", delete.clone()).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("was removed from Labby"), "{why}");
    assert!(why.contains("add codex NAME --machine-login"), "{why}");
    assert_eq!(files(), 1);
    assert!(dispatcher.session_state(CustomAgent::SESSION).is_some());

    add("machine again").await.unwrap();
    let answer = agent.call("disposeSession", delete).await;
    assert!(answer.get("error").is_none(), "{answer}");
    assert_eq!(files(), 0);
    agent.runtime.shutdown().await;
}
