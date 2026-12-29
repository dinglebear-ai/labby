//! What the list of sessions says of their folders: the project, and how much
//! is changed there. These run the real `git`.

#![allow(clippy::panic)] // a test's own failure

use std::path::Path;

use super::*;
use crate::host::dispatchable::file_uri;
use crate::host::resources::changesets::git::tests::{git, repository};
use crate::host::resources::{Files, changesets};

/// A host with a folder of its own, and Alice.
async fn desk() -> (TestHost, Client, tempfile::TempDir) {
    let (host, ..) = host(Limits::default());
    let labby = tempfile::tempdir().unwrap();
    host.set_private_folder(labby.path().canonicalize().unwrap());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    (host, alice, labby)
}

/// A session in these folders, and its chat.
async fn session(client: &mut Client, uri: &str, folders: &[&Path]) -> String {
    let folders: Vec<String> = folders.iter().map(|folder| file_uri(folder)).collect();
    let params = json!({"channel": uri, "provider": "claude", "workingDirectories": folders});
    let created = client.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    let snapshot = client.call("subscribe", json!({"channel": uri})).await;
    let state = &snapshot["result"]["snapshot"]["state"];
    if state["lifecycle"] != "ready" {
        let ready = |m: &Value| action_of(m, "session/ready") && m["params"]["channel"] == uri;
        client.wait(ready).await;
    }
    state["defaultChat"].as_str().unwrap().to_owned()
}

/// The entry of a session in the list, once it is as `wanted` says.
async fn listed(client: &mut Client, uri: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let mut entry = Value::Null;
    for _ in 0..300 {
        let list = client.call("listSessions", json!({"channel": "ahp-root://"}));
        let list = list.await;
        let items = list["result"]["items"].as_array().unwrap();
        entry = items.iter().find(|i| i["resource"] == uri).unwrap().clone();
        if wanted(&entry) {
            return entry;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the list never got there: {entry}");
}

fn counts(files: i64, additions: i64, deletions: i64) -> Value {
    json!({"files": files, "additions": additions, "deletions": deletions})
}

#[tokio::test]
async fn a_turns_end_counts_what_is_changed() {
    let (_keep, top) = repository();
    let (host, mut alice, _labby) = desk().await;
    let chat = session(&mut alice, "ahp-session:/s1", &[&top]).await;
    session(&mut alice, "ahp-session:/s2", &[&top.join("sub"), &top]).await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    session(&mut bob, "ahp-session:/b1", &[&top]).await;
    std::fs::write(top.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    std::fs::write(top.join("sub/new.txt"), "1\n2\n3\n").unwrap();
    // Nobody has looked yet, so nothing is said.
    let named = |entry: &Value| entry["project"].is_object();
    let entry = listed(&mut alice, "ahp-session:/s1", named).await;
    assert_eq!(entry["project"]["uri"], file_uri(&top));
    let name = top.file_name().unwrap().to_str().unwrap();
    assert_eq!(entry["project"]["displayName"], name);
    assert!(entry.get("changes").is_none(), "{entry}");

    alice.dispatch(&chat, 1, turn("t1")).await;
    let told = alice
        .wait(|m| {
            m["method"] == "root/sessionSummaryChanged"
                && m["params"]["session"] == "ahp-session:/s1"
                && m["params"]["changes"]["changes"].is_object()
        })
        .await;
    assert_eq!(told["params"]["changes"]["changes"], counts(2, 5, 1));
    // The other session has that folder too, and one more in it, whose own look
    // is still to come.
    let entry = listed(&mut alice, "ahp-session:/s2", named).await;
    assert!(entry.get("changes").is_none(), "{entry}");
    let state = host.dispatcher().session_state("ahp-session:/s2").unwrap();
    let second = state.default_chat.unwrap();
    alice.dispatch(&second, 2, turn("t2")).await;
    let known = |entry: &Value| entry["changes"].is_object();
    let entry = listed(&mut alice, "ahp-session:/s2", known).await;
    assert_eq!(entry["changes"], counts(2, 5, 1), "{entry}");
    // Bob's session is of the same folder, and what others do shows nothing.
    let entry = listed(&mut bob, "ahp-session:/b1", named).await;
    assert!(entry.get("changes").is_none(), "{entry}");

    // A commit leaves nothing, which is not the same as not knowing.
    git(&top, &["add", "."]);
    git(&top, &["commit", "-qm", "more"]);
    alice.dispatch(&chat, 3, turn("t3")).await;
    let none = |entry: &Value| entry["changes"] == counts(0, 0, 0);
    listed(&mut alice, "ahp-session:/s1", none).await;
}

#[tokio::test]
async fn a_watched_changeset_keeps_the_list_up_to_date() {
    let (_keep, top) = repository();
    let (_host, mut alice, _labby) = desk().await;
    session(&mut alice, "ahp-session:/s1", &[&top]).await;
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let listed_in = &snapshot["result"]["snapshot"]["state"]["changesets"];
    let changeset = listed_in[0]["uriTemplate"].clone();
    alice.call("subscribe", json!({"channel": changeset})).await;
    let has = |counts: Value| move |entry: &Value| entry["changes"] == counts;
    listed(&mut alice, "ahp-session:/s1", has(counts(0, 0, 0))).await;
    std::fs::remove_file(top.join("sub/b.txt")).unwrap();
    listed(&mut alice, "ahp-session:/s1", has(counts(1, 0, 1))).await;
}

#[tokio::test]
async fn a_worktree_belongs_to_its_repository_and_a_plain_folder_to_itself() {
    let (_keep, top) = repository();
    let away = tempfile::tempdir().unwrap();
    let away = away.path().canonicalize().unwrap();
    let tree = away.join("fix");
    git(
        &top,
        &["worktree", "add", "-q", tree.to_str().unwrap(), "-b", "fix"],
    );
    let (_host, mut alice, _labby) = desk().await;
    let chat = session(&mut alice, "ahp-session:/s1", &[&tree]).await;
    let named = |entry: &Value| entry["project"].is_object();
    let entry = listed(&mut alice, "ahp-session:/s1", named).await;
    assert_eq!(entry["project"]["uri"], file_uri(&top), "{entry}");
    assert_eq!(entry["workingDirectories"], json!([file_uri(&tree)]));
    std::fs::write(tree.join("a.txt"), "one\n").unwrap();
    alice.dispatch(&chat, 1, turn("t1")).await;
    let known = |entry: &Value| entry["changes"].is_object();
    let entry = listed(&mut alice, "ahp-session:/s1", known).await;
    assert_eq!(entry["changes"], counts(1, 0, 1), "{entry}");

    let plain = away.join("notes");
    std::fs::create_dir(&plain).unwrap();
    let chat = session(&mut alice, "ahp-session:/s2", &[&plain]).await;
    let entry = listed(&mut alice, "ahp-session:/s2", named).await;
    assert_eq!(entry["project"]["displayName"], "notes");
    alice.dispatch(&chat, 2, turn("t2")).await;
    // Until its agent makes it a repository.
    git(&plain, &["init", "-q"]);
    std::fs::write(plain.join("new.txt"), "1\n").unwrap();
    alice.dispatch(&chat, 3, turn("t3")).await;
    let made = |entry: &Value| entry["changes"] == counts(1, 1, 0);
    listed(&mut alice, "ahp-session:/s2", made).await;
}

/// After a restart the project shows again at once, and nothing that ran before
/// is said to run.
#[tokio::test]
async fn a_restored_session_has_its_project_and_no_activity() {
    let (_keep, top) = repository();
    let (first, store, ..) = host(Limits::default());
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    let chat = session(&mut alice, "ahp-session:/s1", &[&top]).await;
    let mut start = turn("t1");
    start["message"]["text"] = json!("hold");
    alice.dispatch(&chat, 1, start).await;
    let busy = |entry: &Value| entry["activity"] == "Thinking";
    listed(&mut alice, "ahp-session:/s1", busy).await;
    drop((alice, first));

    let again = Host::new(
        Limits::default(),
        store,
        Provider::default(),
        Accounts,
        Recorder::default(),
    );
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    let named = |entry: &Value| entry["project"]["uri"] == file_uri(&top);
    let entry = listed(&mut alice, "ahp-session:/s1", named).await;
    assert!(entry.get("activity").is_none(), "{entry}");
    assert!(entry.get("changes").is_none(), "{entry}");
}

#[tokio::test]
async fn a_client_is_told_paths_and_where_to_start() {
    let (host, mut alice, labby) = desk().await;
    let folders = tempfile::tempdir().unwrap();
    let folders = folders.path().canonicalize().unwrap();
    let (first, second) = (folders.join("first"), folders.join("second"));
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let mut bob = Client::new(&host, "bob");
    let hello = bob.initialize("c1").await;
    assert_eq!(
        hello["result"]["environment"],
        json!({"pathStyle": "posix"})
    );
    assert!(hello["result"].get("defaultDirectory").is_none());

    let chat = session(&mut alice, "ahp-session:/s1", &[&first]).await;
    session(&mut alice, "ahp-session:/s2", &[&second]).await;
    // One around Labby's own folder, and one that is not there.
    let around = labby.path().canonicalize().unwrap();
    let around = around.parent().unwrap();
    session(&mut alice, "ahp-session:/s3", &[around]).await;
    session(&mut alice, "ahp-session:/s4", &[&folders.join("gone")]).await;
    let start = async |owner: &str| {
        let mut client = Client::new(&host, owner);
        let hello = client.initialize("again").await;
        let start = hello["result"]["defaultDirectory"].clone();
        if start.is_string() {
            // A client can list it.
            let params = json!({"channel": "ahp-root://", "uri": start});
            let there = client.call("resourceList", params).await;
            assert!(there.get("error").is_none(), "{there}");
        }
        start
    };
    assert_eq!(start("alice").await, file_uri(&second));
    alice.dispatch(&chat, 1, turn("t1")).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    let list = |entry: &Value| entry["modifiedAt"].as_str() > entry["createdAt"].as_str();
    listed(&mut alice, "ahp-session:/s1", list).await;
    assert_eq!(start("alice").await, file_uri(&first));
    // Only what is one's own.
    assert_eq!(start("bob").await, Value::Null);
}

/// A disk that hangs keeps one thread of each owner, and not one more for each
/// time that they connect.
#[tokio::test]
async fn a_look_for_where_to_start_waits_for_the_one_before() {
    let (host, mut alice, _labby) = desk().await;
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    session(&mut alice, "ahp-session:/s1", &[&folder]).await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    session(&mut bob, "ahp-session:/b1", &[&folder]).await;
    let start = async |owner: &str| {
        let hello = Client::new(&host, owner).initialize("again").await;
        hello["result"]["defaultDirectory"].clone()
    };
    let hangs = host.start_look(&OwnerId::new("alice")).lock_owned().await;
    assert_eq!(start("alice").await, Value::Null);
    assert_eq!(start("bob").await, file_uri(&folder));
    drop(hangs);
    assert_eq!(start("alice").await, file_uri(&folder));
}

/// Alice's session in a repository, for looks at it.
async fn counted() -> (
    Arc<Files>,
    impl Fn() -> crate::host::state::ChangesetSource,
    impl Sized,
) {
    let (keep, top) = repository();
    let (host, mut alice, labby) = desk().await;
    session(&mut alice, "ahp-session:/s1", &[&top]).await;
    let files = Arc::new(Files {
        dispatcher: host.dispatcher().clone(),
        workspaces: None,
        private: Some(labby.path().canonicalize().unwrap()),
        writes: Arc::default(),
        lists: Arc::default(),
    });
    let (desk, folder) = (Arc::clone(&files), file_uri(&top));
    let source = move || {
        let core = desk.dispatcher.lock();
        core.source_of_folder(&OwnerId::new("alice"), &folder)
            .unwrap()
    };
    (files, source, (keep, host, alice, labby))
}

/// The pause until the next look is for a slow disk, not for a busy host.
#[tokio::test]
async fn the_wait_for_its_turn_does_not_make_a_look_slow() {
    let (files, source, _keep) = counted().await;
    let wait = Duration::from_secs(2);
    let all = changesets::LOOKS.acquire_many(8).await.unwrap();
    let release = async {
        tokio::time::sleep(wait).await;
        drop(all);
    };
    let source = source();
    let ((changes, took), ()) = tokio::join!(changesets::count(&files, &source), release);
    assert!(changes.is_some());
    assert!(took < wait, "{took:?}");
}

/// Folders on a disk that hangs keep no turn from the others.
#[tokio::test]
async fn a_folder_that_does_not_answer_holds_no_turn() {
    let (files, source, _keep) = counted().await;
    let folder = source().grant.folder;
    let (answer, disk) = std::sync::mpsc::channel::<()>();
    let ask = move || {
        drop(disk.recv());
        Ok(())
    };
    let asked = changesets::patiently(&folder, Duration::from_millis(50), ask).await;
    assert_eq!(asked.unwrap_err()["errorType"], "timedOut");
    for _ in 0..5 {
        let (changes, took) = changesets::count(&files, &source()).await;
        assert!(changes.is_none());
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
    assert_eq!(changesets::LOOKS.available_permits(), 8);
    drop(answer);
    for _ in 0..200 {
        if changesets::count(&files, &source()).await.0.is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    unreachable!("the folder was never looked at again");
}

/// However many folders wait to be counted, a changeset that somebody watches
/// gets its turn.
#[tokio::test]
async fn counts_leave_room_for_watched_changesets() {
    let (files, source, _keep) = counted().await;
    let mut all = changesets::LOOKS.acquire_many(8).await.unwrap();
    for _ in 0..12 {
        let (files, source) = (Arc::clone(&files), source());
        tokio::spawn(async move { changesets::count(&files, &source).await });
    }
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    let mut watched = std::pin::pin!(changesets::LOOKS.acquire());
    let mut now = async || tokio::time::timeout(Duration::ZERO, &mut watched).await;
    assert!(now().await.is_err());
    drop(all.split(5));
    assert!(now().await.is_ok(), "the counts took every turn");
}
