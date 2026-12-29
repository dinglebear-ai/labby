//! Chats an agent has from outside Labby: listing and adding them.

use super::*;
use crate::host::{ImportedChat, Skipped};
use crate::provider::StoredChat;

const CLAUDE: ProviderKind = ProviderKind::Claude;

fn chat(id: &str, archived: bool) -> StoredChat {
    StoredChat {
        status: Default::default(),
        id: id.into(),
        folder: "/work/app".into(),
        title: Some(format!("Chat {id}")),
        updated_at: Some("2026-03-01T10:00:00Z".parse().unwrap()),
        archived,
    }
}

fn has(provider: &Provider, chats: Vec<StoredChat>) {
    *provider.1.stored.lock().unwrap() = chats;
}

async fn import(host: &TestHost, owner: &str, ids: &[&str]) -> Result<Vec<ImportedChat>> {
    let ids = ids.iter().map(|id| (*id).to_owned()).collect();
    let account = AccountId::new("machine-1");
    host.import_chats(&OwnerId::new(owner), CLAUDE, &account, ids)
        .await
}

fn skips(results: &[ImportedChat]) -> Vec<Option<Skipped>> {
    results.iter().map(|one| one.skipped).collect()
}

async fn sessions(client: &mut Client) -> Vec<Value> {
    let answer = client
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    answer["result"]["items"].as_array().unwrap().clone()
}

/// An import runs no agent, and shows up for clients that are connected.
#[tokio::test]
async fn chosen_chats_become_sessions_without_an_agent() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false), chat("b", true)]);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;

    let results = import(&host, "alice", &["a", "b", "gone"]).await.unwrap();
    assert_eq!(skips(&results), [None, None, Some(Skipped::NotFound)]);
    assert_eq!(provider.calls(), ["list claude machine-1"]);

    let uri = results[0].session.clone().unwrap();
    let news = alice
        .wait(|m| m["method"] == "root/sessionAdded" && m["params"]["summary"]["resource"] == uri)
        .await;
    let summary = &news["params"]["summary"];
    assert_eq!(summary["title"], "Chat a");
    assert_eq!(summary["modifiedAt"], "2026-03-01T10:00:00Z");
    assert_eq!(summary["workingDirectories"], json!(["file:///work/app"]));
    let archived = ahp_types::state::SessionStatus::IsArchived.0;
    let mut kept: Vec<bool> = sessions(&mut alice)
        .await
        .iter()
        .map(|one| one["status"].as_u64().unwrap() & u64::from(archived) != 0)
        .collect();
    kept.sort_unstable();
    assert_eq!(kept, [false, true]);
    // Nor is the agent told to archive what it has in its archive.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(provider.calls(), ["list claude machine-1"]);

    // The first message goes on with the agent's own chat.
    let snapshot = alice.call("subscribe", json!({"channel": uri})).await;
    let state = &snapshot["result"]["snapshot"]["state"];
    assert_eq!(
        state["_meta"],
        json!({"account": "machine-1", "historyUnread": true})
    );
    let own = state["defaultChat"].clone();
    alice.call("subscribe", json!({"channel": own})).await;
    alice.dispatch(own.as_str().unwrap(), 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    let started = |call: &String| call.contains("Some(\"a\") machine-1");
    assert!(
        provider.calls().iter().any(started),
        "{:?}",
        provider.calls()
    );
    assert_eq!(store.0.lock().unwrap().len(), 2);
}

/// Stopped or sent twice, also at the same time, a chat is added once.
#[tokio::test]
async fn a_chat_is_added_once() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false), chat("b", false)]);
    let (one, two) = tokio::join!(
        import(&host, "alice", &["a", "b"]),
        import(&host, "alice", &["b", "a"])
    );
    let added = [one.unwrap(), two.unwrap()].concat();
    assert_eq!(added.iter().filter(|one| one.skipped.is_none()).count(), 2);
    assert_eq!(store.0.lock().unwrap().len(), 2);

    let again = import(&host, "alice", &["a"]).await.unwrap();
    assert_eq!(skips(&again), [Some(Skipped::AlreadyHere)]);
    let first = added
        .iter()
        .find(|one| one.id == "a" && one.skipped.is_none());
    assert_eq!(again[0].session, first.unwrap().session);

    // After a restart as well.
    let restarted = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let again = import(&restarted, "alice", &["a", "b"]).await.unwrap();
    assert_eq!(skips(&again), [Some(Skipped::AlreadyHere); 2]);
}

/// The caller going away stops nothing halfway.
#[tokio::test]
async fn an_import_goes_on_when_its_caller_leaves() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false)]);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *store.4.lock().unwrap() = Some(Arc::clone(&gate));
    let importing = import(&host, "alice", &["a"]);
    let left = tokio::time::timeout(Duration::from_millis(50), importing).await;
    assert!(left.is_err());
    *store.4.lock().unwrap() = None;
    gate.add_permits(1);
    for _ in 0..200 {
        if store.0.lock().unwrap().len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let again = import(&host, "alice", &["a"]).await.unwrap();
    assert_eq!(skips(&again), [Some(Skipped::AlreadyHere)]);
}

/// A chat that cannot be added does not keep the others out, and one that could
/// not be written can be tried again.
#[tokio::test]
async fn a_bad_chat_or_a_full_disk_does_not_spoil_the_rest() {
    let (host, store, provider, _) = host(Limits::default());
    let nowhere = StoredChat {
        folder: "".into(),
        ..chat("nowhere", false)
    };
    has(&provider, vec![nowhere, chat("a", false)]);
    store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    let error = import(&host, "alice", &["a"]).await.unwrap_err();
    assert!(error.to_string().contains("unwritable"), "{error}");
    store.2.store(false, std::sync::atomic::Ordering::SeqCst);

    let results = import(&host, "alice", &["nowhere", "a"]).await.unwrap();
    assert_eq!(skips(&results), [Some(Skipped::NoFolder), None]);
    assert!(results[0].message.as_deref().unwrap().contains("folder"));
}

/// Another person's sessions are neither listed nor told apart from chats that
/// are not there, and their chat cannot be taken.
#[tokio::test]
async fn another_owners_session_is_not_disclosed() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false), chat("b", false)]);
    import(&host, "bob", &["a"]).await.unwrap();

    let results = import(&host, "alice", &["a", "b"]).await.unwrap();
    assert_eq!(skips(&results), [Some(Skipped::NotFound), None]);
    assert_eq!(results[0].session, None);
    let (alice, account) = (OwnerId::new("alice"), AccountId::new("machine-1"));
    let page = host.list_chats(&alice, CLAUDE, &account, None, 200);
    let page = page.await.unwrap();
    let listed: Vec<_> = page.chats.iter().map(|chat| chat.id.as_str()).collect();
    assert_eq!(listed, ["b"]);
    assert_eq!(page.chats[0].session, results[1].session);
    assert_eq!(store.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn pages_go_on_where_the_last_one_ended() {
    let (host, _, provider, _) = host(Limits::default());
    has(
        &provider,
        (0..5).map(|n| chat(&n.to_string(), n == 4)).collect(),
    );
    let (alice, account) = (OwnerId::new("alice"), AccountId::new("machine-1"));
    let (mut cursor, mut seen) = (None, Vec::new());
    loop {
        let page = host.list_chats(&alice, CLAUDE, &account, cursor.as_deref(), 2);
        let page = page.await.unwrap();
        seen.extend(page.chats.into_iter().map(|chat| (chat.id, chat.archived)));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let wanted: Vec<_> = (0..5).map(|n| (n.to_string(), n == 4)).collect();
    assert_eq!(seen, wanted);

    // One whose folder is gone is listed, and says so.
    let there = StoredChat {
        folder: std::env::temp_dir(),
        ..chat("there", false)
    };
    has(&provider, vec![there, chat("gone", false)]);
    let page = host.list_chats(&alice, CLAUDE, &account, None, 2);
    let page = page.await.unwrap();
    let exists: Vec<bool> = page.chats.iter().map(|chat| chat.folder_exists).collect();
    assert_eq!(exists, [true, false]);
}

/// Only the machine's own login has chats from outside Labby, and what is asked
/// is checked before an agent starts.
#[tokio::test]
async fn a_wrong_request_starts_nothing() {
    let (host, _, provider, _) = host(Limits::default());
    let (alice, own) = (OwnerId::new("alice"), AccountId::new("machine-1"));
    let other = AccountId::new("work");
    let error = host.list_chats(&alice, CLAUDE, &other, None, 10).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("machine's own login"), "{error}");
    for limit in [0, 201] {
        let error = host.list_chats(&alice, CLAUDE, &own, None, limit).await;
        assert_eq!(error.unwrap_err().kind(), "invalid_param");
    }
    let many: Vec<String> = (0..201).map(|n| n.to_string()).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    for ids in [&[][..], &["a", "a"], &["a", " "], &many] {
        let error = import(&host, "alice", ids).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
    }
    assert_eq!(provider.calls(), Vec::<String>::new());
}

/// Hundreds of chats at once are no storm of new sessions.
#[tokio::test]
async fn an_import_does_not_use_up_new_sessions() {
    let limits = Limits {
        storm_max_creations: 1,
        ..Limits::default()
    };
    let (host, _, provider, _) = host(limits);
    let ids: Vec<String> = (0..200).map(|n| format!("c{n}")).collect();
    has(&provider, ids.iter().map(|id| chat(id, false)).collect());
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let results = import(&host, "alice", &ids).await.unwrap();
    assert!(results.iter().all(|one| one.skipped.is_none()));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/new").await;
}

/// The log counts chats and names none of their titles.
#[tokio::test]
async fn an_import_is_logged_without_titles() {
    let log = crate::test_log::TestLog::start();
    let (host, _, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false)]);
    import(&host, "alice", &["a", "gone"]).await.unwrap();
    log.line(&["import_chats", "added=1", "not_found=1"]);
    assert!(!log.text().contains("Chat a"), "{}", log.text());
}

/// Looking at a chat in the agent's archive leaves it there; a message takes it
/// out.
#[tokio::test]
async fn an_archived_chat_is_read_where_it_is_and_a_message_takes_it_out() {
    let (host, store, provider, _) = host(Limits::default());
    let now = jiff::Timestamp::now();
    store.0.lock().unwrap().insert(
        SessionId::new("old"),
        SessionRecord {
            id: SessionId::new("old"),
            owner: OwnerId::new("alice"),
            provider: ProviderKind::Codex,
            account: Some(AccountId::new("machine-1")),
            provider_session_id: Some("filed".into()),
            working_directories: vec!["/srv/repo".into()],
            title: None,
            created_at: now,
            updated_at: now,
            read_only: false,
        },
    );
    let filed = SessionExtras {
        archived: true,
        agent_archived: true,
        ..SessionExtras::default()
    };
    let old = SessionId::new("old");
    store.1.lock().unwrap().insert(old, filed);
    provider.1.archived.lock().unwrap().insert("filed".into());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/old"}))
        .await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"].clone();
    let start = r#"start old /srv/repo Some("filed") machine-1"#;
    let calls = || {
        let mut calls = provider.calls();
        calls.retain(|call| !call.starts_with("extras"));
        calls
    };
    alice.call("subscribe", json!({"channel": chat})).await;
    provider_saw(&provider, "read filed").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(calls(), [start, "read filed"]);
    alice.dispatch(chat.as_str().unwrap(), 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert_eq!(
        calls(),
        [start, "read filed", start, "unarchive filed", start]
    );
}

/// Opens the imported chat and returns the URI of its messages.
async fn open(client: &mut Client, added: &ImportedChat) -> String {
    let uri = added.session.clone().unwrap();
    let snapshot = client.call("subscribe", json!({"channel": uri})).await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"].clone();
    client.call("subscribe", json!({"channel": chat})).await;
    chat.as_str().unwrap().to_owned()
}

/// Agents write to a chat that they open, so one from outside Labby is only
/// read, also after a restart, until it has a message here.
#[tokio::test]
async fn looking_at_an_imported_chat_does_not_open_it() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false), chat("old", false)]);
    let added = import(&host, "alice", &["a", "old"]).await.unwrap();
    let restarted = || {
        let (store, provider) = (store.clone(), provider.clone());
        Host::new(
            Limits::default(),
            store,
            provider,
            Accounts,
            Recorder::default(),
        )
    };
    let started = |id: &str| {
        let resumed = format!("Some(\"{id}\")");
        let calls = provider.calls();
        calls.iter().filter(|call| call.contains(&resumed)).count()
    };
    let read = || provider.calls().iter().filter(|c| *c == "read a").count();
    for (round, host) in [host, restarted()].iter().enumerate() {
        let mut alice = Client::new(host, "alice");
        alice.initialize("c1").await;
        let chat = open(&mut alice, &added[0]).await;
        for _ in 0..200 {
            if read() == round + 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!((read(), started("a")), (round + 1, 0));
        if round == 1 {
            alice.dispatch(&chat, 1, turn("t1")).await;
            alice.wait(|m| action_of(m, "chat/turnComplete")).await;
            assert_eq!(started("a"), 1);
            // Its adapter can only open one to read it.
            open(&mut alice, &added[1]).await;
            for _ in 0..200 {
                if started("old") == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(started("old"), 1);
        }
    }
    let id = added[0].session.as_deref().unwrap();
    let id = id.strip_prefix("ahp-session:/").unwrap();
    keeps_extras(&store, id, |extras| !extras.unopened).await;
}

/// One that is open elsewhere goes on there, so what it shows now would soon be
/// old: it is read once it is free.
#[tokio::test]
async fn a_chat_open_elsewhere_is_read_once_it_is_free() {
    let (host, _, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false)]);
    let added = import(&host, "alice", &["a"]).await.unwrap();
    provider.1.held.lock().unwrap().insert("a".into());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    open(&mut alice, &added[0]).await;
    alice
        .wait(|m| m.to_string().contains("open in another Claude Code"))
        .await;
    assert_eq!(provider.calls(), ["list claude machine-1"]);
    provider.1.held.lock().unwrap().clear();
    let gate = provider.hold_starts();
    open(&mut alice, &added[0]).await;
    provider_saw(&provider, "read a").await;
    // While it is read again, why it failed before no longer holds.
    let uri = added[0].session.as_deref().unwrap();
    let meta = host.dispatcher().session_state(uri).unwrap().meta.unwrap();
    assert_eq!(meta.get("acp"), None);
    gate.add_permits(1);
}

/// What Bob had in Labby stays his after it left Labby, and he can have it back.
#[tokio::test]
async fn a_chat_that_left_labby_is_still_its_owners() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false)]);
    let added = import(&host, "bob", &["a"]).await.unwrap();
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    let uri = added[0].session.clone().unwrap();
    bob.call("disposeSession", json!({"channel": uri})).await;
    for _ in 0..200 {
        if store.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let results = import(&host, "alice", &["a"]).await.unwrap();
    assert_eq!(skips(&results), [Some(Skipped::NotFound)]);
    let (owner, account) = (OwnerId::new("alice"), AccountId::new("machine-1"));
    let page = host.list_chats(&owner, CLAUDE, &account, None, 200).await;
    assert!(page.unwrap().chats.is_empty());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c2").await;
    let resume = json!({"channel": "ahp-session:/s1", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"], "_meta": {"acp": {"sessionId": "a"}}});
    let refused = alice.call("createSession", resume).await;
    assert!(refused["error"].is_object(), "{refused}");
    assert!(!refused.to_string().contains("bob"), "{refused}");

    let results = import(&host, "bob", &["a"]).await.unwrap();
    assert_eq!(skips(&results), [None]);
}

/// The same chats sent again while the first import still writes: whatever
/// becomes of that, the second answer is true.
#[tokio::test]
async fn an_import_sent_again_does_not_answer_for_one_that_fails() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false)]);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *store.4.lock().unwrap() = Some(Arc::clone(&gate));
    let full = |yes| store.2.store(yes, std::sync::atomic::Ordering::SeqCst);
    let soon = || tokio::time::sleep(Duration::from_millis(50));
    let again = async {
        soon().await;
        import(&host, "alice", &["a"]).await
    };
    let disk = async {
        soon().await;
        soon().await;
        full(true);
        gate.add_permits(1);
        soon().await;
        full(false);
        gate.add_permits(1);
    };
    let (first, again, ()) = tokio::join!(import(&host, "alice", &["a"]), again, disk);
    assert!(first.unwrap_err().to_string().contains("unwritable"));
    assert_eq!(skips(&again.unwrap()), [None]);
    assert_eq!(store.0.lock().unwrap().len(), 1);
}

/// One that a client was just resuming, in vain, is not said to be missing.
#[tokio::test]
async fn a_chat_that_is_free_again_is_not_said_to_be_missing() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false)]);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let starts = provider.hold_starts();
    provider.1.fail_once.lock().unwrap().insert("a".into());
    let resume = json!({"channel": "ahp-session:/s1", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"], "_meta": {"acp": {"sessionId": "a"}}});
    alice.call("createSession", resume).await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *store.4.lock().unwrap() = Some(Arc::clone(&gate));
    let frees = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        starts.add_permits(1);
        assert!(!wait_ready(&mut alice, "ahp-session:/s1").await);
        gate.add_permits(1);
    };
    let (answer, ()) = tokio::join!(import(&host, "alice", &["a"]), frees);
    let error = answer.unwrap_err().to_string();
    assert!(error.contains("send the same ids again"), "{error}");
}

#[tokio::test]
async fn a_chat_whose_session_is_being_removed_says_so() {
    let (host, _, provider, _) = host(Limits::default());
    has(&provider, vec![chat("acp-slow1", false)]);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/slow1").await;
    alice
        .send(json!({"jsonrpc": "2.0", "id": 90, "method": "disposeSession", "params": {"channel": "ahp-session:/slow1"}}))
        .await;
    provider_saw(&provider, "close slow1").await;
    let results = import(&host, "alice", &["acp-slow1"]).await.unwrap();
    assert_eq!(skips(&results), [Some(Skipped::Leaving)]);
    assert_eq!(results[0].session, None);
}

/// The agent has a new session before Labby's index does. If an import takes it
/// just then, it is not a second session.
#[tokio::test]
async fn a_session_taken_by_an_import_as_it_starts_is_not_there_twice() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("acp-s1", false)]);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let gate = provider.hold_starts();
    alice
        .call("createSession", json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"]}))
        .await;
    let results = import(&host, "alice", &["acp-s1"]).await.unwrap();
    assert_eq!(skips(&results), [None]);
    gate.add_permits(1);
    assert!(!wait_ready(&mut alice, "ahp-session:/s1").await);
    assert_eq!(store.0.lock().unwrap().len(), 1);
}

/// The two notice each other, but one of them has to keep the chat.
#[tokio::test]
async fn a_new_session_and_an_import_do_not_both_give_a_chat_up() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("acp-s1", false)]);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let starts = provider.hold_starts();
    alice
        .call("createSession", json!({"channel": "ahp-session:/s1", "provider": "claude", "workingDirectories": ["file:///tmp/work"]}))
        .await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *store.4.lock().unwrap() = Some(Arc::clone(&gate));
    let meet = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        starts.add_permits(1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.add_permits(2);
    };
    let (results, ()) = tokio::join!(import(&host, "alice", &["acp-s1"]), meet);
    assert_eq!(skips(&results.unwrap()), [None]);
    assert!(!wait_ready(&mut alice, "ahp-session:/s1").await);
    assert_eq!(store.0.lock().unwrap().len(), 1);
}

/// Imported chats often have the same time, and every page goes on after the
/// last one.
#[tokio::test]
async fn pages_of_sessions_of_the_same_time_miss_none() {
    let (host, _, provider, _) = host(Limits::default());
    let ids = ["a", "b", "c", "d", "e"];
    has(&provider, ids.iter().map(|id| chat(id, false)).collect());
    import(&host, "alice", &ids).await.unwrap();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let (mut seen, mut sizes) = (std::collections::BTreeSet::new(), Vec::new());
    let mut ask = json!({"channel": "ahp-root://", "limit": 2});
    loop {
        let page = alice.call("listSessions", ask.clone()).await["result"].clone();
        let items = page["items"].as_array().unwrap();
        sizes.push(items.len());
        seen.extend(items.iter().map(|one| one["resource"].to_string()));
        if page["nextCursor"].is_null() {
            break;
        }
        ask["cursor"] = page["nextCursor"].clone();
    }
    assert_eq!((sizes, seen.len()), (vec![2, 2, 1], 5));
}

/// How claude-agent-acp marks an archived chat is not part of its title.
#[tokio::test]
async fn an_archived_claude_chat_keeps_its_title() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let dispatcher = host.dispatcher();
    dispatcher.agent_titled("ahp-session:/s1", "[archived] Fix login", false);
    let state = dispatcher.session_state("ahp-session:/s1").unwrap();
    assert_eq!(state.title, "Fix login");
}

#[tokio::test]
async fn importing_a_read_only_chat_preserves_the_restriction() {
    let (host, store, provider, _) = host(Limits::default());
    has(&provider, vec![chat("a", false)]);
    store.5.lock().unwrap().insert("a".into());
    let results = import(&host, "alice", &["a"]).await.unwrap();
    assert_eq!(skips(&results), [None]);
    let saved = store.list_sessions(&OwnerId::new("alice")).await.unwrap();
    assert!(saved[0].read_only);
}

#[tokio::test]
async fn discovery_leaves_out_both_my_sessions_and_other_owners_sessions() {
    let (host, _, provider, _) = host(Limits::default());
    has(
        &provider,
        vec![chat("a", false), chat("b", false), chat("c", false)],
    );
    import(&host, "alice", &["a"]).await.unwrap();
    import(&host, "bob", &["b"]).await.unwrap();
    let page = host
        .outside_chats(
            &OwnerId::new("alice"),
            CLAUDE,
            &AccountId::new("machine-1"),
            None,
            10,
            false,
        )
        .await
        .unwrap();
    assert_eq!(page.chats.len(), 1);
    assert_eq!(page.chats[0].id, "c");
}
