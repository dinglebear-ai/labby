//! Changesets: what a client is shown of a session's folder, and that putting
//! a file back never loses an edit the client has not seen. These run the real
//! `git`.

use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;

use ahp_types::errors::ahp_error_codes as ahp;
use ahp_types::errors::json_rpc_error_codes as rpc;

use super::*;
use crate::host::dispatchable::file_uri;
use crate::host::resources::changesets::git::tests::{git, repository};
use crate::host::resources::changesets::patiently;

const SESSION: &str = "ahp-session:/s1";

/// Alice with a session in a repository that has `a.txt` and `sub/b.txt`.
struct Desk {
    host: TestHost,
    alice: Client,
    top: PathBuf,
    changeset: String,
    _keep: [tempfile::TempDir; 2],
}

/// The session's changesets, from a new look at the session.
async fn catalogue(client: &mut Client, session: &str) -> Vec<Value> {
    let answer = client.call("subscribe", json!({"channel": session})).await;
    let listed = &answer["result"]["snapshot"]["state"]["changesets"];
    listed.as_array().cloned().unwrap_or_default()
}

async fn create(client: &mut Client, session: &str, folders: &[String]) {
    let params = json!({"channel": session, "provider": "claude", "workingDirectories": folders});
    let created = client.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
}

/// Look at a changeset until its state is as `wanted` says.
async fn until(client: &mut Client, uri: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let mut state = Value::Null;
    for _ in 0..200 {
        let answer = client.call("subscribe", json!({"channel": uri})).await;
        state = answer["result"]["snapshot"]["state"].clone();
        if wanted(&state) {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    unreachable!("the changeset never got there: {state}");
}

fn file<'a>(state: &'a Value, uri: &str) -> Option<&'a Value> {
    state["files"].as_array()?.iter().find(|f| f["id"] == uri)
}

impl Desk {
    async fn new() -> Self {
        let (keep, top) = repository();
        let (host, _, _, _) = host(Limits::default());
        let labby = tempfile::tempdir().unwrap();
        host.set_private_folder(labby.path().to_owned());
        let mut alice = Client::new(&host, "alice");
        alice.initialize("c1").await;
        create(&mut alice, SESSION, &[file_uri(&top)]).await;
        let listed = catalogue(&mut alice, SESSION).await;
        assert_eq!(listed.len(), 1, "{listed:?}");
        let changeset = listed[0]["uriTemplate"].as_str().unwrap().to_owned();
        Self {
            host,
            alice,
            top,
            changeset,
            _keep: [keep, labby],
        }
    }

    fn uri(&self, path: &str) -> String {
        file_uri(&self.top.join(path))
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.top.join(path), text).unwrap();
    }

    fn text(&self, path: &str) -> String {
        std::fs::read_to_string(self.top.join(path)).unwrap()
    }

    /// The changeset once it lists `path`, and its entry for it.
    async fn shows(&mut self, path: &str) -> Value {
        let (changeset, uri) = (self.changeset.clone(), self.uri(path));
        let state = until(&mut self.alice, &changeset, |state| {
            state["status"] == "ready" && file(state, &uri).is_some()
        })
        .await;
        file(&state, &uri).unwrap().clone()
    }

    /// Wait until the changeset no longer lists `path`.
    async fn drops(&mut self, path: &str) {
        let (changeset, uri) = (self.changeset.clone(), self.uri(path));
        until(&mut self.alice, &changeset, |state| {
            state["status"] == "ready" && file(state, &uri).is_none()
        })
        .await;
    }

    async fn invoke(&mut self, target: Value) -> Value {
        let mut params = json!({"channel": self.changeset, "operationId": "revert"});
        if !target.is_null() {
            params["target"] = target;
        }
        self.alice.call("invokeChangesetOperation", params).await
    }

    async fn revert(&mut self, file: &Value) -> Value {
        self.invoke(json!({
            "kind": "resource", "resource": file["id"], "nonce": file["nonce"],
        }))
        .await
    }

    async fn reverted(&mut self, path: &str) {
        let file = self.shows(path).await;
        let answer = self.revert(&file).await;
        assert!(answer.get("error").is_none(), "{path}: {answer}");
        self.drops(path).await;
    }
}

/// The folder is the session's, however many chats work in it, and a chat that
/// becomes a session of its own gets its own changeset.
#[tokio::test]
async fn a_second_chat_has_no_changeset_until_it_is_a_session() {
    let mut desk = Desk::new().await;
    let new = json!({"channel": SESSION, "chat": "ahp-chat:/two"});
    let made = desk.alice.call("createChat", new).await;
    assert!(made.get("error").is_none(), "{made}");
    assert_eq!(desk.host.dispatcher().lock().changesets_open(), 1);
    assert_eq!(catalogue(&mut desk.alice, SESSION).await.len(), 1);

    let out = json!({"channel": "ahp-chat:/two", "destination": {"kind": "newSession"}});
    let moved = desk.alice.call("moveChat", out).await;
    let session = moved["result"]["session"].as_str().unwrap().to_owned();
    let listed = catalogue(&mut desk.alice, &session).await;
    assert_eq!(listed.len(), 1, "{moved}");
    assert_eq!(desk.host.dispatcher().lock().changesets_open(), 2);
    desk.write("a.txt", "changed\n");
    desk.changeset = listed[0]["uriTemplate"].as_str().unwrap().to_owned();
    desk.reverted("a.txt").await;
}

#[tokio::test]
async fn a_change_is_listed_with_what_was_there_before() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "one\n2\n3\n");
    desk.write("new.txt", "n\nm");
    let changed = desk.shows("a.txt").await;
    assert_eq!(changed["edit"]["diff"], json!({"added": 2, "removed": 1}));
    assert_eq!(
        changed["edit"]["after"]["content"]["uri"],
        desk.uri("a.txt")
    );
    let new = desk.shows("new.txt").await;
    assert_eq!(new["edit"]["diff"], json!({"added": 2, "removed": 0}));
    assert!(new["edit"].get("before").is_none(), "{new}");
    // One question for every file, so it says what becomes of such a one.
    let shown = json!({"channel": desk.changeset});
    let shown = desk.alice.call("subscribe", shown).await;
    let question = &shown["result"]["snapshot"]["state"]["operations"][0]["confirmation"];
    let question = question.as_str().unwrap();
    assert!(
        question.contains("a new file is deleted for good"),
        "{question}"
    );
    assert!(question.contains("staged"), "{question}");

    // What was there before can be read, by who may see the changeset.
    let before = changed["edit"]["before"]["content"]["uri"].clone();
    let read = json!({"channel": "ahp-root://", "uri": before, "encoding": "utf-8"});
    let answer = desk.alice.call("resourceRead", read.clone()).await;
    assert_eq!(answer["result"]["data"], "one\ntwo\n", "{answer}");
    let mut bob = Client::new(&desk.host, "bob");
    bob.initialize("c2").await;
    let answer = bob.call("resourceRead", read.clone()).await;
    assert_eq!(answer["error"]["code"], ahp::NOT_FOUND, "{answer}");

    // Another blob of the repository cannot.
    let other = git(&desk.top, &["rev-parse", "HEAD:sub/b.txt"]);
    let (start, _) = before.as_str().unwrap().rsplit_once('/').unwrap();
    let other = json!({"channel": "ahp-root://", "uri": format!("{start}/{}", other.trim())});
    let answer = desk.alice.call("resourceRead", other).await;
    assert_eq!(answer["error"]["code"], ahp::NOT_FOUND, "{answer}");

    // A commit made elsewhere empties the list.
    git(&desk.top, &["add", "."]);
    git(&desk.top, &["commit", "-qm", "second"]);
    desk.drops("a.txt").await;
}

#[tokio::test]
async fn each_kind_of_change_is_put_back() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    desk.reverted("a.txt").await;
    assert_eq!(desk.text("a.txt"), "one\ntwo\n");

    std::fs::remove_dir_all(desk.top.join("sub")).unwrap();
    desk.reverted("sub/b.txt").await;
    assert_eq!(desk.text("sub/b.txt"), "b\n");

    desk.write("new.txt", "n");
    git(&desk.top, &["add", "new.txt"]);
    desk.reverted("new.txt").await;
    assert!(!desk.top.join("new.txt").exists());

    // Staged and then changed again: both are undone.
    desk.write("a.txt", "staged\n");
    git(&desk.top, &["add", "a.txt"]);
    desk.write("a.txt", "and more\n");
    desk.reverted("a.txt").await;
    assert_eq!(desk.text("a.txt"), "one\ntwo\n");

    let mode = |desk: &Desk| {
        let meta = std::fs::metadata(desk.top.join("a.txt")).unwrap();
        meta.permissions().mode() & 0o777
    };
    let private = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(desk.top.join("a.txt"), private).unwrap();
    desk.reverted("a.txt").await;
    assert_eq!(mode(&desk), 0o600);
    assert_eq!(git(&desk.top, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn putting_a_file_back_touches_no_other_name_of_it() {
    let mut desk = Desk::new().await;
    let outside = tempfile::tempdir_in(desk.top.parent().unwrap()).unwrap();
    let other = outside.path().join("other");
    std::fs::write(&other, "not yours\n").unwrap();
    let set = |mode| std::fs::set_permissions(&other, std::fs::Permissions::from_mode(mode));

    // The same file under another name, as package stores make them.
    set(0o600).unwrap();
    std::fs::remove_file(desk.top.join("a.txt")).unwrap();
    std::fs::hard_link(&other, desk.top.join("a.txt")).unwrap();
    desk.reverted("a.txt").await;
    assert_eq!(desk.text("a.txt"), "one\ntwo\n");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "not yours\n");
    let mode = std::fs::metadata(desk.top.join("a.txt")).unwrap();
    assert_eq!(mode.permissions().mode() & 0o777, 0o600);

    // A link to it.
    std::fs::remove_file(desk.top.join("a.txt")).unwrap();
    symlink(&other, desk.top.join("a.txt")).unwrap();
    desk.reverted("a.txt").await;
    assert_eq!(desk.text("a.txt"), "one\ntwo\n");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "not yours\n");
    assert_eq!(git(&desk.top, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn unusual_files_are_put_back_too() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "read only\n");
    let read_only = std::fs::Permissions::from_mode(0o444);
    std::fs::set_permissions(desk.top.join("a.txt"), read_only).unwrap();
    desk.reverted("a.txt").await;
    assert_eq!(desk.text("a.txt"), "one\ntwo\n");

    desk.write("later.txt", "n");
    git(&desk.top, &["add", "--intent-to-add", "later.txt"]);
    desk.reverted("later.txt").await;
    assert!(!desk.top.join("later.txt").exists());

    desk.write("new [x] é%20.txt", "n");
    desk.reverted("new [x] é%20.txt").await;

    // Before the first commit.
    git(&desk.top, &["checkout", "-q", "--orphan", "other"]);
    desk.reverted("a.txt").await;
    assert!(!desk.top.join("a.txt").exists());
    assert_eq!(git(&desk.top, &["ls-files"]), "sub/b.txt\n");
}

#[tokio::test]
async fn a_newer_edit_is_never_lost() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "seen\n");
    let seen = desk.shows("a.txt").await;

    // Newer on the disk, and not yet shown.
    desk.write("a.txt", "newer\n");
    for target in [
        json!({"kind": "resource", "resource": seen["id"], "nonce": seen["nonce"]}),
        json!({"kind": "resource", "resource": seen["id"], "nonce": "made up"}),
    ] {
        let answer = desk.invoke(target).await;
        assert_eq!(answer["error"]["code"], ahp::CONFLICT, "{answer}");
        assert_eq!(desk.text("a.txt"), "newer\n");
    }

    // Newer in the index only.
    desk.write("a.txt", "seen again\n");
    let changeset = desk.changeset.clone();
    let uri = desk.uri("a.txt");
    let old = seen["nonce"].clone();
    let state = until(&mut desk.alice, &changeset, |state| {
        file(state, &uri).is_some_and(|f| f["nonce"] != old && f["edit"]["after"].is_object())
    })
    .await;
    let seen = file(&state, &uri).unwrap().clone();
    git(&desk.top, &["add", "a.txt"]);
    let staged = git(&desk.top, &["ls-files", "-s", "a.txt"]);
    let answer = desk.revert(&seen).await;
    assert_eq!(answer["error"]["code"], ahp::CONFLICT, "{answer}");
    assert_eq!(git(&desk.top, &["ls-files", "-s", "a.txt"]), staged);
}

#[tokio::test]
async fn a_client_that_sends_no_nonce_is_held_to_what_it_was_shown() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "seen\n");
    let seen = desk.shows("a.txt").await;
    // Nobody is told of the newer edit: with no subscriber there is no look.
    let leave = json!({"channel": desk.changeset});
    let leave = json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": leave});
    desk.alice.send(leave).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    desk.write("a.txt", "newer\n");
    let target = json!({"kind": "resource", "resource": seen["id"]});
    let answer = desk.invoke(target).await;
    assert_eq!(answer["error"]["code"], ahp::CONFLICT, "{answer}");
    assert_eq!(desk.text("a.txt"), "newer\n");
}

#[tokio::test]
async fn what_cannot_be_done_is_refused_and_changes_nothing() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    let shown = desk.shows("a.txt").await;
    let id = shown["id"].clone();
    let range = json!({"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 0}});
    for target in [
        Value::Null,
        json!({"kind": "range", "resource": id, "range": range}),
        json!({"kind": "sideways", "resource": id}),
        json!({"kind": "resource", "resource": id, "side": "middle"}),
        json!({"kind": "resource", "resource": desk.uri("sub/b.txt")}),
        json!({"kind": "resource", "resource": "file:///etc/passwd"}),
    ] {
        let answer = desk.invoke(target.clone()).await;
        assert_eq!(
            answer["error"]["code"],
            rpc::INVALID_PARAMS,
            "{target}: {answer}"
        );
        assert_ne!(answer["error"]["message"], "");
    }
    let unknown = json!({"channel": desk.changeset, "operationId": "commit"});
    let answer = desk.alice.call("invokeChangesetOperation", unknown).await;
    assert_eq!(answer["error"]["code"], rpc::INVALID_PARAMS, "{answer}");
    assert_eq!(desk.text("a.txt"), "changed\n");
}

/// Only plain files are put back, and a new link is none.
#[tokio::test]
async fn a_new_link_stays() {
    let mut desk = Desk::new().await;
    let link = desk.top.join("new-link");
    symlink("a.txt", &link).unwrap();
    let shown = desk.shows("new-link").await;
    let answer = desk.revert(&shown).await;
    assert_eq!(answer["error"]["code"], rpc::INVALID_REQUEST, "{answer}");
    assert!(link.is_symlink());
    // Also one that is only staged by now.
    git(&desk.top, &["add", "new-link"]);
    std::fs::remove_file(&link).unwrap();
    let (changeset, uri) = (desk.changeset.clone(), desk.uri("new-link"));
    let state = until(&mut desk.alice, &changeset, |state| {
        file(state, &uri).is_some_and(|file| file["edit"].get("after").is_none())
    })
    .await;
    let shown = file(&state, &uri).unwrap().clone();
    let answer = desk.revert(&shown).await;
    assert_eq!(answer["error"]["code"], rpc::INVALID_REQUEST, "{answer}");
    assert_eq!(git(&desk.top, &["ls-files", "new-link"]), "new-link\n");
}

#[tokio::test]
async fn a_folder_that_became_a_link_leads_nowhere() {
    let mut desk = Desk::new().await;
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("b.txt"), "not yours\n").unwrap();
    desk.write("sub/b.txt", "changed\n");
    let shown = desk.shows("sub/b.txt").await;
    std::fs::rename(desk.top.join("sub"), desk.top.join("was")).unwrap();
    symlink(outside.path(), desk.top.join("sub")).unwrap();
    let answer = desk.revert(&shown).await;
    assert!(answer.get("error").is_some(), "{answer}");
    let kept = std::fs::read_to_string(outside.path().join("b.txt")).unwrap();
    assert_eq!(kept, "not yours\n");
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn lists_do_not_pile_up_for_a_client_that_does_not_read() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    desk.shows("a.txt").await;
    let subscribe = json!({"channel": desk.changeset});
    for id in 100..120 {
        let ask = json!({"jsonrpc": "2.0", "id": id, "method": "subscribe", "params": subscribe});
        desk.alice.send(ask).await;
    }
    for n in 0..5 {
        desk.write(&format!("new{n}.txt"), "n");
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    let sent = |m: &Value| action_of(m, "changeset/fileSet");
    let before = desk.alice.seen.iter().filter(|m| sent(m)).count();
    while desk.alice.conn.outbound.len() > 0 {
        let text = desk.alice.conn.outbound.recv().await.unwrap();
        desk.alice.seen.push(serde_json::from_str(&text).unwrap());
    }
    // Those looks waited for it; one may have been under way.
    let after = desk.alice.seen.iter().filter(|m| sent(m)).count();
    assert!(after - before <= 2, "{before} {after}");
    desk.shows("new4.txt").await;
}

#[tokio::test]
async fn a_changeset_waits_for_the_credit_of_a_window() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    desk.shows("a.txt").await;
    let mut slow = Client::new(&desk.host, "alice");
    slow.initialize("c2").await;
    let changeset = desk.changeset.clone();
    let offer = json!({"receive": {"windowBytes": 1024, "maxFrameBytes": 1024}});
    slow.call(
        "subscribe",
        json!({"channel": changeset, "flowControl": offer}),
    )
    .await;
    for name in ["one.txt", "two.txt"] {
        desk.write(name, "n");
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    // One look may have been under way.
    let two = desk.uri("two.txt");
    let now = desk.host.dispatcher().lock().changeset_state(&changeset);
    assert!(file(&now.unwrap(), &two).is_none());
    let done = json!({"channel": changeset});
    slow.send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": done}))
        .await;
    desk.shows("two.txt").await;
}

/// The replay ring does not hold what changed in a changeset.
#[tokio::test]
async fn a_changeset_on_a_window_starts_over_when_it_changed_meanwhile() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    desk.shows("a.txt").await;
    let mut away = Client::new(&desk.host, "alice");
    away.initialize("c2").await;
    let changeset = desk.changeset.clone();
    let offer = json!({"receive": {"windowBytes": 65536, "maxFrameBytes": 65536}});
    let wants = json!({"channel": changeset, "flowControl": offer});
    away.call("subscribe", wants).await;
    let first = away.wait(|m| m["method"] == "channel/snapshot").await;
    let applied = first["params"]["snapshot"]["fromSeq"].clone();
    drop(away);
    desk.write("one.txt", "n");
    desk.shows("one.txt").await;
    let mut back = Client::new(&desk.host, "alice");
    let item = json!({"channel": changeset, "flowControl": offer, "lastAppliedServerSeq": applied});
    let params = json!({"channel": "ahp-root://", "clientId": "c2", "lastSeenServerSeq": applied,
        "subscriptions": [changeset], "windows": {"items": [item]}});
    let answer = back.call("reconnect", params).await;
    let kept = &answer["result"]["windows"]["items"][0];
    assert_eq!(kept["recovery"], "snapshot", "{answer}");
}

#[tokio::test]
async fn another_owner_sees_no_changeset() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    let shown = desk.shows("a.txt").await;
    let mut bob = Client::new(&desk.host, "bob");
    bob.initialize("c2").await;
    let channel = desk.changeset.clone();
    let answer = bob.call("subscribe", json!({"channel": channel})).await;
    assert_eq!(answer["error"]["code"], ahp::NOT_FOUND, "{answer}");
    let params = json!({
        "channel": channel, "operationId": "revert",
        "target": {"kind": "resource", "resource": shown["id"], "nonce": shown["nonce"]},
    });
    let answer = bob.call("invokeChangesetOperation", params).await;
    assert_eq!(answer["error"]["code"], ahp::NOT_FOUND, "{answer}");
    assert_eq!(desk.text("a.txt"), "changed\n");
}

#[tokio::test]
async fn a_review_mark_lasts_until_the_file_changes() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    desk.shows("a.txt").await;
    let (changeset, uri) = (desk.changeset.clone(), desk.uri("a.txt"));
    let mark = json!({
        "type": "changeset/filesReviewChanged", "files": [uri, "file:///nowhere"],
        "reviewed": true,
    });
    desk.alice.dispatch(&changeset, 1, mark).await;
    desk.alice
        .wait(|m| action_of(m, "changeset/filesReviewChanged"))
        .await;
    // Another file changing does not take the mark away.
    desk.write("new.txt", "n");
    desk.shows("new.txt").await;
    assert_eq!(desk.shows("a.txt").await["reviewed"], true);
    desk.write("a.txt", "changed again\n");
    until(&mut desk.alice, &changeset, |state| {
        file(state, &uri).is_some_and(|f| f["reviewed"] != true)
    })
    .await;

    // Only the host says what the files are.
    let clear = json!({"type": "changeset/cleared"});
    desk.alice.dispatch(&changeset, 2, clear).await;
    let refusal = desk
        .alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 2)
        .await;
    assert!(
        refusal["params"]["rejectionReason"].is_string(),
        "{refusal}"
    );
}

#[tokio::test]
async fn a_changeset_on_a_disk_that_hangs_shows_an_error_until_it_answers() {
    let mut desk = Desk::new().await;
    let (answer, disk) = std::sync::mpsc::channel::<()>();
    let ask = move || {
        drop(disk.recv());
        Ok(())
    };
    let asked = patiently(&desk.top, Duration::from_millis(50), ask).await;
    assert_eq!(asked.unwrap_err()["errorType"], "timedOut");
    let changeset = desk.changeset.clone();
    let state = until(&mut desk.alice, &changeset, |state| {
        state["status"] == "error"
    })
    .await;
    assert_eq!(state["error"]["errorType"], "timedOut", "{state}");
    // Only that folder.
    let elsewhere = patiently(std::path::Path::new("/"), Duration::from_secs(10), || Ok(1));
    assert_eq!(elsewhere.await, Ok(1));
    drop(answer);
    desk.write("a.txt", "two\n");
    desk.shows("a.txt").await;
}

#[tokio::test]
async fn a_changeset_follows_the_sessions_folder() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let plain = |dir: &tempfile::TempDir| file_uri(&dir.path().canonicalize().unwrap());
    let mut desk = Desk::new().await;
    let kept = desk.changeset.clone();
    let others = |listed: Vec<Value>| {
        let uris = listed
            .iter()
            .map(|one| one["uriTemplate"].as_str().unwrap());
        let others = uris.filter(|uri| *uri != kept).map(str::to_owned);
        others.collect::<Vec<_>>()
    };
    let add = json!({"type": "session/workingDirectorySet", "directory": plain(&first)});
    desk.alice.dispatch(SESSION, 1, add).await;
    let changed = |m: &Value| action_of(m, "session/changesetsChanged");
    desk.alice.wait(changed).await;
    let before = others(catalogue(&mut desk.alice, SESSION).await);
    assert_eq!(before.len(), 1, "{before:?}");
    // A folder without a repository says so.
    let failed = |state: &Value| state["status"] == "error";
    let state = until(&mut desk.alice, &before[0], failed).await;
    assert_ne!(state["error"]["message"], "");

    let replace = json!({
        "type": "session/workingDirectoryReplaced",
        "directory": plain(&first), "replacement": plain(&second),
    });
    desk.alice.dispatch(SESSION, 2, replace).await;
    desk.alice.wait(|m| action_of(m, "changeset/cleared")).await;
    let gone = json!({"channel": before[0]});
    let answer = desk.alice.call("subscribe", gone).await;
    assert_eq!(answer["error"]["code"], ahp::NOT_FOUND, "{answer}");
    let after = others(catalogue(&mut desk.alice, SESSION).await);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_ne!(after, before);
}

#[tokio::test]
async fn a_client_that_comes_back_gets_what_it_missed() {
    let mut desk = Desk::new().await;
    desk.write("a.txt", "changed\n");
    desk.shows("a.txt").await;
    let seen = desk.alice.seen.iter();
    let seen = seen.filter_map(|m| m["params"]["serverSeq"].as_i64()).max();
    let mut other = Client::new(&desk.host, "alice");
    other.initialize("c3").await;
    let changeset = desk.changeset.clone();
    other.call("subscribe", json!({"channel": changeset})).await;
    desk.alice = Client::new(&desk.host, "alice");
    desk.write("new.txt", "n");
    let new = desk.uri("new.txt");
    until(&mut other, &changeset, |state| file(state, &new).is_some()).await;
    let back = json!({
        "channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": seen,
        "subscriptions": [changeset],
    });
    let answer = desk.alice.call("reconnect", back).await;
    let result = &answer["result"];
    assert_eq!(result["type"], "snapshot", "{answer}");
    assert!(file(&result["snapshots"][0]["state"], &new).is_some());
}

#[tokio::test]
async fn the_end_of_a_session_closes_its_changeset() {
    let mut desk = Desk::new().await;
    let changeset = desk.changeset.clone();
    // Also one with nothing in it.
    until(&mut desk.alice, &changeset, |s| s["status"] == "ready").await;
    let gone = json!({"channel": SESSION});
    let answer = desk.alice.call("disposeSession", gone).await;
    assert!(answer.get("error").is_none(), "{answer}");
    desk.alice.wait(|m| action_of(m, "changeset/cleared")).await;
    let again = json!({"channel": desk.changeset});
    let answer = desk.alice.call("subscribe", again).await;
    assert_eq!(answer["error"]["code"], ahp::NOT_FOUND, "{answer}");
}
