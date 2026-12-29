//! What an "@" offers a client, in the folders of a real chat.

#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use super::*;
use crate::host::dispatchable::file_uri;
use crate::host::resources::changesets::git::tests::git;
use crate::host::resources::changesets::patiently;

/// Alice with one session in the repository `work` and in `more docs`.
struct Desk {
    host: TestHost,
    alice: Client,
    top: PathBuf,
    chat: String,
    _keep: tempfile::TempDir,
}

const SESSION: &str = "ahp-session:/s1";

async fn desk() -> Desk {
    let keep = tempfile::tempdir().unwrap();
    let top = keep.path().canonicalize().unwrap();
    for file in [
        "work/src/main.rs",
        "work/src/my notes.md",
        "work/target/main.o",
        "work/domain.rs",
        "more docs/manual.md",
        "outside/main.secret",
        "labby/agent-host/workspaces/x",
        "labby/main.db",
    ] {
        std::fs::create_dir_all(top.join(file).parent().unwrap()).unwrap();
        std::fs::write(top.join(file), "").unwrap();
    }
    std::fs::write(top.join("work/.gitignore"), "target\n").unwrap();
    git(&top.join("work"), &["init", "-q"]);
    std::os::unix::fs::symlink(top.join("outside"), top.join("work/main-away")).unwrap();
    std::os::unix::fs::symlink("main.rs", top.join("work/src/mainly")).unwrap();
    let (host, _, _, _) = host(Limits::default());
    host.set_session_workspaces(top.join("labby/agent-host/workspaces"));
    host.set_private_folder(top.join("labby"));
    let mut alice = Client::new(&host, "alice");
    let hello = alice.initialize("c1").await;
    assert_eq!(
        hello["result"]["completionTriggerCharacters"],
        json!(["/", "@"])
    );
    let folders = ["work", "more docs"].map(|folder| file_uri(&top.join(folder)));
    let create = json!({"channel": SESSION, "provider": "claude", "workingDirectories": folders});
    let created = alice.call("createSession", create).await;
    assert!(created.get("error").is_none(), "{created}");
    let shown = alice.call("subscribe", json!({"channel": SESSION})).await;
    let state = &shown["result"]["snapshot"]["state"];
    if state["lifecycle"] != "ready" {
        alice.wait(|m| action_of(m, "session/ready")).await;
    }
    let chat = state["defaultChat"].as_str().unwrap().to_owned();
    Desk {
        host,
        alice,
        top,
        chat,
        _keep: keep,
    }
}

async fn completed(client: &mut Client, channel: &str, text: &str) -> Vec<Value> {
    let ask = json!({"channel": channel, "kind": "userMessage", "text": text,
        "offset": text.encode_utf16().count()});
    let answer = client.call("completions", ask).await;
    assert!(answer["result"]["items"].is_array(), "{answer}");
    answer["result"]["items"].as_array().unwrap().clone()
}

fn labels(items: &[Value]) -> Vec<&str> {
    items
        .iter()
        .map(|item| item["attachment"]["label"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn files_come_by_their_names_and_then_by_their_paths() {
    let mut desk = desk().await;
    let chat = desk.chat.clone();
    let found = completed(&mut desk.alice, &chat, "look at @MAin").await;
    // Not what is ignored, nor what a link leads out to.
    assert_eq!(labels(&found), ["src/mainly", "src/main.rs", "domain.rs"]);
    let uri = file_uri(&desk.top.join("work/src/main.rs"));
    assert_eq!(
        found[1],
        json!({"insertText": "@src/main.rs", "rangeStart": 8, "rangeEnd": 13,
            "attachment": {"type": "resource", "uri": uri, "label": "src/main.rs", "displayKind": "document"}})
    );
    // The folders are the session's too.
    assert_eq!(
        completed(&mut desk.alice, SESSION, "look at @MAin").await,
        found
    );

    let found = completed(&mut desk.alice, &chat, "@src/").await;
    assert_eq!(
        labels(&found),
        ["src/mainly", "src/main.rs", "src/my notes.md"]
    );
    assert_eq!(found[2]["insertText"], "@\"src/my notes.md\"");
    let found = completed(&mut desk.alice, &chat, "@\"src/my no").await;
    assert_eq!(labels(&found), ["src/my notes.md"]);
    let found = completed(&mut desk.alice, &chat, "@sr").await;
    assert_eq!(
        found[0]["attachment"]["displayKind"], "directory",
        "{found:?}"
    );
    assert_eq!(found[0]["insertText"], "@src");
    // The closest first, when nothing is typed yet.
    let found = completed(&mut desk.alice, &chat, "@").await;
    assert_eq!(labels(&found)[..2], ["src", "domain.rs"]);

    // The names of another folder of the chat start with its own.
    let found = completed(&mut desk.alice, &chat, "@manual").await;
    assert_eq!(labels(&found), ["more docs/manual.md"]);
    assert_eq!(
        found[0]["attachment"]["uri"],
        file_uri(&desk.top.join("more docs/manual.md"))
    );
    // Letters in their order are enough, after names that have the text.
    let found = completed(&mut desk.alice, &chat, "@mnual").await;
    assert_eq!(labels(&found), ["more docs/manual.md"]);
    let found = completed(&mut desk.alice, &chat, "@man").await;
    assert_eq!(
        labels(&found),
        [
            "more docs/manual.md",
            "domain.rs",
            "src/mainly",
            "src/main.rs"
        ]
    );
    let none = completed(&mut desk.alice, &chat, "@nothing").await;
    assert_eq!(none, Vec::<Value>::new());
}

/// A folder on a disk that hangs offers nothing until it answers, and keeps
/// nobody waiting for the names of another.
#[tokio::test]
async fn a_folder_that_does_not_answer_holds_up_no_other() {
    let mut desk = desk().await;
    let chat = desk.chat.clone();
    let (answer, disk) = std::sync::mpsc::channel::<()>();
    let ask = move || {
        disk.recv().ok();
        Ok(())
    };
    let hung = desk.top.join("more docs");
    let asked = patiently(&hung, Duration::from_millis(50), ask).await;
    assert_eq!(asked.unwrap_err()["errorType"], "timedOut");
    let found = completed(&mut desk.alice, &chat, "@man");
    let found = tokio::time::timeout(Duration::from_secs(5), found).await;
    let others = ["domain.rs", "src/mainly", "src/main.rs"];
    assert_eq!(labels(&found.unwrap()), others);
    drop(answer);
    for _ in 0..200 {
        let found = completed(&mut desk.alice, &chat, "@man").await;
        if labels(&found)[0] == "more docs/manual.md" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    unreachable!("the folder was never looked at again");
}

/// What a list shows is what is there: no name turns the text around, or goes on
/// in another line.
#[tokio::test]
async fn names_have_nothing_in_them_that_is_not_seen() {
    let mut desk = desk().await;
    for odd in [
        "tricky\u{202e}sr.txt",
        "tricky\u{2028}.rs",
        "tricky\u{2067}.rs",
    ] {
        std::fs::write(desk.top.join("work").join(odd), "").unwrap();
    }
    std::fs::write(desk.top.join("work/tricky é.rs"), "").unwrap();
    let uri = "ahp-session:/odd";
    let other = ready_session(&mut desk.alice, uri).await;
    let title = "Tricky\u{202e}\u{2028} one\u{2066}!";
    let titled = json!({"type": "session/titleChanged", "title": title});
    desk.alice.dispatch(uri, 1, titled).await;
    desk.alice
        .call("subscribe", json!({"channel": other}))
        .await;
    desk.alice.dispatch(&other, 2, turn("t1")).await;
    desk.alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    let chat = desk.chat.clone();
    let found = completed(&mut desk.alice, &chat, "@tricky").await;
    assert_eq!(labels(&found), ["tricky é.rs", "Tricky   one !"]);
    assert_eq!(found[1]["insertText"], "@\"Tricky one !\"");
}

#[tokio::test]
async fn a_new_file_is_found_soon_and_a_deleted_one_is_not() {
    let mut desk = desk().await;
    let chat = desk.chat.clone();
    assert_eq!(completed(&mut desk.alice, &chat, "@domain").await.len(), 1);
    std::fs::remove_file(desk.top.join("work/domain.rs")).unwrap();
    std::fs::write(desk.top.join("work/fresh.rs"), "").unwrap();
    assert_eq!(
        completed(&mut desk.alice, &chat, "@domain").await,
        Vec::<Value>::new()
    );
    for _ in 0..100 {
        if completed(&mut desk.alice, &chat, "@fresh").await.len() == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(completed(&mut desk.alice, &chat, "@fresh").await.len(), 1);
}

#[tokio::test]
async fn a_session_of_its_own_folder_finds_the_files_in_it() {
    let mut desk = desk().await;
    let own = "ahp-session:/own";
    let create = json!({"channel": own, "provider": "claude"});
    let created = desk.alice.call("createSession", create).await;
    assert!(created.get("error").is_none(), "{created}");
    let folder = desk.top.join("labby/agent-host/workspaces");
    let hex: String = "own".bytes().map(|byte| format!("{byte:02x}")).collect();
    let folder = folder.join(hex);
    for _ in 0..200 {
        if folder.exists() && !completed(&mut desk.alice, own, "@").await.is_empty() {
            break;
        }
        if folder.exists() {
            std::fs::write(folder.join("made.txt"), "").unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let found = completed(&mut desk.alice, own, "@").await;
    assert_eq!(labels(&found), ["made.txt"]);
}

#[tokio::test]
async fn ones_own_other_chats_come_after_the_files() {
    let mut desk = desk().await;
    let mut chats = Vec::new();
    for (at, title) in [(1, "Mainly \"docs\""), (2, "The main one"), (3, "Other")] {
        let uri = format!("ahp-session:/t{at}");
        chats.push(ready_session(&mut desk.alice, &uri).await);
        let titled = json!({"type": "session/titleChanged", "title": title});
        desk.alice.dispatch(&uri, 2 * at, titled).await;
        let id = format!("t{at}");
        let chat = chats.last().unwrap();
        desk.alice.call("subscribe", json!({"channel": chat})).await;
        desk.alice.dispatch(chat, 2 * at + 1, turn(&id)).await;
        let done =
            |m: &Value| action_of(m, "chat/turnComplete") && m["params"]["action"]["turnId"] == id;
        desk.alice.wait(done).await;
    }
    // Nothing was said in this one yet that a message could attach.
    ready_session(&mut desk.alice, "ahp-session:/empty").await;
    let titled = json!({"type": "session/titleChanged", "title": "Mainly empty"});
    desk.alice.dispatch("ahp-session:/empty", 8, titled).await;
    let titled = json!({"type": "session/titleChanged", "title": "Main chat"});
    desk.alice.dispatch(SESSION, 9, titled).await;
    let chat = desk.chat.clone();
    let found = completed(&mut desk.alice, &chat, "see @main now"[..9].as_ref()).await;
    // The chat itself is not one of them.
    assert_eq!(
        labels(&found)[3..],
        ["Mainly \"docs\"", "The main one"],
        "{found:?}"
    );
    assert_eq!(found[3]["insertText"], "@\"Mainly 'docs'\"");
    assert_eq!(found[3]["attachment"]["resource"], chats[0]);

    // Another person has neither her chats nor her files.
    let mut bob = Client::new(&desk.host, "bob");
    bob.initialize("c2").await;
    let his = ready_session(&mut bob, "ahp-session:/his").await;
    assert_eq!(
        completed(&mut bob, &his, "@main").await,
        Vec::<Value>::new()
    );
    let ask = json!({"channel": chat, "kind": "userMessage", "text": "@main", "offset": 5});
    let refused = bob.call("completions", ask).await;
    assert_eq!(refused["error"]["code"], -32008, "{refused}");
}

fn attaching(id: &str, chat: &str) -> Value {
    let mut turn = turn(id);
    turn["message"]["attachments"] = json!([{"type": "chat", "label": "Other", "resource": chat}]);
    turn
}

#[tokio::test]
async fn another_persons_chat_cannot_be_attached() {
    let desk = desk().await;
    let mut bob = Client::new(&desk.host, "bob");
    bob.initialize("c2").await;
    let his = ready_session(&mut bob, "ahp-session:/his").await;
    bob.dispatch(&his, 1, attaching("t1", &desk.chat)).await;
    let answer = bob.wait(|m| action_of(m, "chat/turnStarted")).await;
    // As for one that does not exist.
    let why = format!("there is no chat {} to attach", desk.chat);
    assert_eq!(answer["params"]["rejectionReason"], why, "{answer}");
}

/// After a restart only the agent has a chat's history, so a message that
/// attaches the chat waits for that.
#[tokio::test]
async fn a_message_waits_for_the_history_of_the_chat_it_attaches() {
    let (_host, provider, mut alice, unread) = restarted_with_a_chat("s1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s2").await;
    let gate = provider.hold_starts();
    alice.dispatch(&chat, 1, attaching("t1", &unread)).await;
    // What comes next stays behind it.
    let mark = json!({"type": "chat/isReadChanged", "isRead": true});
    alice.dispatch(&chat, 2, mark).await;
    provider_saw(&provider, r#"start s1 /tmp/work Some("acp-s1") default"#).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.add_permits(5);
    let answer = alice.wait(|m| action_of(m, "chat/turnStarted")).await;
    assert!(
        answer["params"].get("rejectionReason").is_none(),
        "{answer}"
    );
    let seen = |kind: &str| alice.seen.iter().position(|m| action_of(m, kind));
    assert!(seen("chat/isReadChanged").is_none_or(|read| Some(read) > seen("chat/turnStarted")));
}

/// Nor does Labby know then what was said in it, so it is offered.
#[tokio::test]
async fn a_chat_that_was_not_read_since_a_restart_is_offered() {
    let (_host, _, mut alice, unread) = restarted_with_a_chat("s1").await;
    let titled = json!({"type": "session/titleChanged", "title": "Earlier"});
    alice.dispatch("ahp-session:/s1", 1, titled).await;
    let chat = ready_session(&mut alice, "ahp-session:/s2").await;
    let found = completed(&mut alice, &chat, "@earl").await;
    assert_eq!(labels(&found), ["Earlier"]);
    assert_eq!(found[0]["attachment"]["resource"], unread);
}

/// Strangers write in a webhook's session, so its agent only reads. What they
/// wrote does not get to an agent that can do more.
#[tokio::test]
async fn a_chat_that_only_reads_is_attached_only_to_another_one() {
    let mut desk = desk().await;
    let reader = "ahp-session:/hook";
    let hook = ready_session(&mut desk.alice, reader).await;
    let titled = json!({"type": "session/titleChanged", "title": "Hooked"});
    desk.alice.dispatch(reader, 1, titled).await;
    desk.alice.call("subscribe", json!({"channel": hook})).await;
    desk.alice.dispatch(&hook, 2, turn("h1")).await;
    desk.alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    let only_reads = |uri: &str| {
        let core = desk.host.dispatcher();
        let mut core = core.lock();
        core.sessions.get_mut(uri).unwrap().extras.read_only = true;
    };
    only_reads(reader);

    let chat = desk.chat.clone();
    let none = completed(&mut desk.alice, &chat, "@hook").await;
    assert_eq!(none, Vec::<Value>::new());
    assert_eq!(completed(&mut desk.alice, SESSION, "@hook").await, none);
    let mut queued = attaching("t1", &hook)["message"].clone();
    queued =
        json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q1", "message": queued});
    for (seq, action) in [(3, attaching("t1", &hook)), (4, queued)] {
        let kind = action["type"].as_str().unwrap().to_owned();
        desk.alice.dispatch(&chat, seq, action).await;
        let sent = |m: &Value| action_of(m, &kind) && m["params"]["channel"] == chat.as_str();
        let answer = desk.alice.wait(sent).await;
        let why = answer["params"]["rejectionReason"].as_str();
        assert!(
            why.is_some_and(|why| why.contains("only reads")),
            "{answer}"
        );
    }
    let new = |session: &str, chat: &str| json!({"channel": session, "chat": chat, "initialMessage": attaching("t1", &hook)["message"]});
    let refused = desk
        .alice
        .call("createChat", new(SESSION, "ahp-chat:/new"))
        .await;
    assert!(
        refused["error"]["message"]
            .to_string()
            .contains("only reads"),
        "{refused}"
    );

    // Neither does another one that only reads do more with it.
    let made = desk
        .alice
        .call("createChat", new(reader, "ahp-chat:/beside"))
        .await;
    assert!(made.get("error").is_none(), "{made}");
    let found = completed(&mut desk.alice, "ahp-chat:/beside", "@hook").await;
    assert_eq!(labels(&found), ["Hooked"]);
}
