//! File requests and watches: what they do, and what they may not reach.

use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;

use ahp_types::errors::ahp_error_codes as ahp;
use ahp_types::errors::json_rpc_error_codes as rpc;

use super::*;
use crate::host::dispatchable::file_uri;

/// Alice with one session in `work`, beside folders that are not hers.
struct Desk {
    host: TestHost,
    alice: Client,
    top: PathBuf,
    _keep: tempfile::TempDir,
}

const SESSION: &str = "ahp-session:/s1";

/// macOS can still tell a new watch of what was made just before it.
async fn told_of_earlier_changes() {
    if cfg!(target_os = "macos") {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

impl Desk {
    async fn new() -> Self {
        Self::with(Limits::default()).await
    }

    async fn with(limits: Limits) -> Self {
        let keep = tempfile::tempdir().unwrap();
        let top = keep.path().canonicalize().unwrap();
        for folder in ["work/src", "outside", "labby/agent-host/workspaces"] {
            std::fs::create_dir_all(top.join(folder)).unwrap();
        }
        std::fs::write(top.join("work/a.txt"), "hello").unwrap();
        std::fs::write(top.join("work/src/b.txt"), "bee").unwrap();
        std::fs::write(top.join("outside/secret"), "secret").unwrap();
        std::fs::write(top.join("labby/auth.db"), "logins").unwrap();
        let (host, _, _, _) = host(limits);
        host.set_session_workspaces(top.join("labby/agent-host/workspaces"));
        host.set_private_folder(top.join("labby"));
        let mut alice = Client::new(&host, "alice");
        alice.initialize("c1").await;
        let mut desk = Self {
            host,
            alice,
            top,
            _keep: keep,
        };
        desk.session(SESSION, &["work"]).await;
        desk
    }

    async fn session(&mut self, uri: &str, folders: &[&str]) {
        let folders: Vec<String> = folders.iter().map(|f| self.uri(f)).collect();
        let mut params = json!({"channel": uri, "provider": "claude"});
        if !folders.is_empty() {
            params["workingDirectories"] = json!(folders);
        }
        let created = self.alice.call("createSession", params).await;
        assert!(created.get("error").is_none(), "{created}");
    }

    fn uri(&self, path: &str) -> String {
        file_uri(&self.top.join(path).components().collect::<PathBuf>())
    }

    fn text(&self, path: &str) -> String {
        std::fs::read_to_string(self.top.join(path)).unwrap()
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.top.join(path), text).unwrap();
    }

    async fn ask(&mut self, method: &str, mut params: Value) -> Value {
        params["channel"] = json!("ahp-root://");
        self.alice.call(method, params).await
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let answer = self.ask(method, params.clone()).await;
        assert!(answer.get("error").is_none(), "{method} {params}: {answer}");
        answer["result"].clone()
    }

    async fn code(&mut self, method: &str, params: Value) -> i32 {
        let answer = self.ask(method, params.clone()).await;
        assert!(
            answer.get("error").is_some(),
            "{method} {params} worked: {answer}"
        );
        i32::try_from(answer["error"]["code"].as_i64().unwrap()).unwrap()
    }

    async fn read(&mut self, path: &str) -> Value {
        let uri = self.uri(path);
        self.ok("resourceRead", json!({"uri": uri})).await
    }

    /// Every request that takes one path, asked for `uri`.
    async fn codes(&mut self, uri: &str) -> Vec<(&'static str, i32)> {
        let into = self.uri("work/taken");
        let mine = self.uri("work/a.txt");
        let mut codes = Vec::new();
        for (method, params) in [
            ("resourceRead", json!({"uri": uri})),
            (
                "resourceWrite",
                json!({"uri": uri, "data": "x", "encoding": "utf-8"}),
            ),
            ("resourceList", json!({"uri": uri})),
            ("resourceCopy", json!({"source": uri, "destination": into})),
            ("resourceCopy", json!({"source": mine, "destination": uri})),
            ("resourceMove", json!({"source": uri, "destination": into})),
            ("resourceMove", json!({"source": mine, "destination": uri})),
            ("resourceDelete", json!({"uri": uri, "recursive": true})),
            ("resourceResolve", json!({"uri": uri})),
            (
                "resourceResolve",
                json!({"uri": uri, "followSymlinks": false}),
            ),
            ("resourceMkdir", json!({"uri": uri})),
            ("resourceRequest", json!({"uri": uri, "read": true})),
            ("createResourceWatch", json!({"uri": uri})),
        ] {
            codes.push((method, self.code(method, params).await));
        }
        codes
    }

    async fn all_denied(&mut self, uri: &str) {
        for (method, code) in self.codes(uri).await {
            assert_eq!(code, ahp::PERMISSION_DENIED, "{method} {uri}");
        }
        assert!(!self.top.join("work/taken").exists());
        assert_eq!(self.text("outside/secret"), "secret");
        assert_eq!(self.text("labby/auth.db"), "logins");
    }

    async fn watch(&mut self, params: Value) -> String {
        told_of_earlier_changes().await;
        let made = self.ok("createResourceWatch", params).await;
        let channel = made["channel"].as_str().unwrap().to_owned();
        let answer = self
            .alice
            .call("subscribe", json!({"channel": channel}))
            .await;
        assert!(answer.get("error").is_none(), "{answer}");
        self.alice.seen.clear();
        channel
    }

    async fn no_watches(&self) {
        for _ in 0..200 {
            if self.host.dispatcher().lock().watch_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(self.host.dispatcher().lock().watch_count(), 0);
    }

    /// The next changes `channel` reports.
    async fn batch(&mut self, channel: &str) -> Vec<(String, String)> {
        let base = self.uri("work");
        loop {
            let message = self.alice.next().await;
            if message["params"]["channel"] != channel {
                continue;
            }
            assert!(action_of(&message, "resourceWatch/changed"), "{message}");
            let action = &message["params"]["action"];
            // It is what the client library reads.
            serde_json::from_value::<StateAction>(action.clone()).unwrap();
            let items = action["changes"]["items"].as_array().unwrap();
            return items
                .iter()
                .map(|item| {
                    let uri = item["uri"].as_str().unwrap();
                    let path = uri.strip_prefix(&base).unwrap().trim_start_matches('/');
                    let path = path.replace("%5B", "[").replace("%5D", "]");
                    (path, item["type"].as_str().unwrap().to_owned())
                })
                .collect();
        }
    }

    /// The changes `channel` reports until one of them is `last`.
    async fn changes(&mut self, channel: &str, last: (&str, &str)) -> Vec<(String, String)> {
        let mut found = Vec::new();
        while !found
            .iter()
            .any(|(p, k): &(String, String)| (p.as_str(), k.as_str()) == last)
        {
            found.extend(self.batch(channel).await);
        }
        found
    }
}

#[tokio::test]
async fn files_are_read_whole_in_parts_and_as_bytes() {
    let mut desk = Desk::new().await;
    assert_eq!(
        desk.read("work/a.txt").await,
        json!({"data": "hello", "encoding": "utf-8"})
    );
    let uri = desk.uri("work/a.txt");
    for (range, data, encoding) in [
        (json!({"position": 1, "length": 3}), "ell", "utf-8"),
        (json!({"position": 3}), "lo", "utf-8"),
        (json!({"length": 0}), "", "utf-8"),
        (json!({"position": 99}), "", "utf-8"),
        (json!({"length": 2, "encoding": "base64"}), "aGU=", "base64"),
    ] {
        let mut params = range.clone();
        params["uri"] = json!(uri);
        assert_eq!(
            desk.ok("resourceRead", params).await,
            json!({"data": data, "encoding": encoding, "size": 5}),
            "{range}"
        );
    }
    for range in [json!({"position": -1}), json!({"length": -1})] {
        let mut params = range;
        params["uri"] = json!(uri);
        assert_eq!(desk.code("resourceRead", params).await, rpc::INVALID_PARAMS);
    }
    std::fs::write(desk.top.join("work/bin"), [0xff, 0, 1]).unwrap();
    assert_eq!(
        desk.read("work/bin").await,
        json!({"data": "/wAB", "encoding": "base64"})
    );
    // A part that ends inside a character leaves that character to the next.
    desk.write("work/u", "aü");
    let uri = desk.uri("work/u");
    let part = desk
        .ok("resourceRead", json!({"uri": uri, "length": 2}))
        .await;
    assert_eq!(part, json!({"data": "a", "encoding": "utf-8", "size": 3}));
    // One that starts inside it is bytes.
    let part = desk
        .ok("resourceRead", json!({"uri": uri, "position": 2}))
        .await;
    assert_eq!(part["encoding"], "base64");
}

#[tokio::test]
async fn a_file_too_large_for_one_answer_is_read_in_parts() {
    let mut desk = Desk::new().await;
    let whole = "x".repeat((4 << 20) + 10);
    desk.write("work/big", &whole);
    let uri = desk.uri("work/big");
    let code = desk.code("resourceRead", json!({"uri": uri})).await;
    assert_eq!(code, rpc::INVALID_PARAMS);
    let mut read = String::new();
    while read.len() < whole.len() {
        let part = desk
            .ok("resourceRead", json!({"uri": uri, "position": read.len()}))
            .await;
        assert_eq!(part["size"], whole.len());
        read.push_str(part["data"].as_str().unwrap());
    }
    assert_eq!(read, whole);
}

#[tokio::test]
async fn files_are_written_in_every_mode() {
    let mut desk = Desk::new().await;
    let uri = desk.uri("work/w");
    for (params, after) in [
        (json!({"data": "one"}), "one"),
        (json!({"data": "", "mode": "append"}), "one"),
        (json!({"data": "123456"}), "123456"),
        (json!({"data": "ab"}), "ab"),
        (json!({"data": "cdef", "mode": "append"}), "abcdef"),
        (json!({"data": "X", "position": 2}), "abX"),
        (json!({"data": "-", "position": 3}), "abX-"),
        (json!({"data": "^", "mode": "insert"}), "^abX-"),
        (
            json!({"data": "..", "mode": "insert", "position": 1}),
            "^..abX-",
        ),
        // Counted back from the end.
        (
            json!({"data": "!", "mode": "append", "position": 1}),
            "^..abX!-",
        ),
        (json!({"data": "aGk=", "encoding": "base64"}), "hi"),
    ] {
        let mut sent = json!({"uri": uri, "encoding": "utf-8"});
        for (key, value) in params.as_object().unwrap() {
            sent[key] = value.clone();
        }
        assert_eq!(desk.ok("resourceWrite", sent).await, json!({}));
        assert_eq!(desk.text("work/w"), after, "{params}");
    }
    for (params, code) in [
        (
            json!({"data": "!!", "encoding": "base64"}),
            rpc::INVALID_PARAMS,
        ),
        (json!({"data": "x", "position": 3}), rpc::INVALID_PARAMS),
        (json!({"data": "x", "position": -1}), rpc::INVALID_PARAMS),
        (
            json!({"data": "x", "position": 3, "mode": "append"}),
            rpc::INVALID_PARAMS,
        ),
        (
            json!({"data": "x", "position": 3, "mode": "insert"}),
            rpc::INVALID_PARAMS,
        ),
        (
            json!({"data": "x", "createOnly": true}),
            ahp::ALREADY_EXISTS,
        ),
        (json!({"data": "x", "ifMatch": "W/\"no\""}), ahp::CONFLICT),
    ] {
        let mut sent = json!({"uri": uri, "encoding": "utf-8"});
        for (key, value) in params.as_object().unwrap() {
            sent[key] = value.clone();
        }
        assert_eq!(desk.code("resourceWrite", sent).await, code, "{params}");
        assert_eq!(desk.text("work/w"), "hi", "{params}");
    }
    // No parent folders are made, and a folder is not a file.
    for (path, code) in [
        ("work/none/x", ahp::NOT_FOUND),
        ("work/src", rpc::INVALID_PARAMS),
    ] {
        let uri = desk.uri(path);
        let sent = json!({"uri": uri, "data": "x", "encoding": "utf-8"});
        assert_eq!(desk.code("resourceWrite", sent).await, code, "{path}");
    }
}

#[tokio::test]
async fn an_etag_guards_a_write_against_other_changes() {
    let mut desk = Desk::new().await;
    let uri = desk.uri("work/a.txt");
    let seen = desk.ok("resourceResolve", json!({"uri": uri})).await;
    let write = json!({
        "uri": uri, "data": "mine", "encoding": "utf-8", "ifMatch": seen["etag"],
    });
    desk.ok("resourceWrite", write.clone()).await;
    assert_eq!(desk.text("work/a.txt"), "mine");
    // The same etag no longer holds.
    assert_eq!(
        desk.code("resourceWrite", write.clone()).await,
        ahp::CONFLICT
    );
    // Nor does any for a file that is gone, which stays gone.
    std::fs::remove_file(desk.top.join("work/a.txt")).unwrap();
    assert_eq!(desk.code("resourceWrite", write).await, ahp::CONFLICT);
    assert!(!desk.top.join("work/a.txt").exists());
}

#[tokio::test]
async fn folders_are_made_listed_and_resolved() {
    let mut desk = Desk::new().await;
    let deep = desk.uri("work/x/y/z");
    for _ in 0..2 {
        desk.ok("resourceMkdir", json!({"uri": deep})).await;
    }
    assert!(desk.top.join("work/x/y/z").is_dir());
    let file = desk.uri("work/a.txt");
    let code = desk.code("resourceMkdir", json!({"uri": file})).await;
    assert_eq!(code, ahp::ALREADY_EXISTS);
    let below = desk.uri("work/a.txt/sub");
    desk.code("resourceMkdir", json!({"uri": below})).await;

    symlink("src", desk.top.join("work/to-src")).unwrap();
    symlink("a.txt", desk.top.join("work/to-a")).unwrap();
    symlink(desk.top.join("outside"), desk.top.join("work/out")).unwrap();
    let work = desk.uri("work");
    let listed = desk.ok("resourceList", json!({"uri": work})).await;
    assert_eq!(
        listed,
        json!({"entries": [
            {"name": "a.txt", "type": "file"},
            // It leads out of the session's folder, so nothing more is told.
            {"name": "out", "type": "file"},
            {"name": "src", "type": "directory"},
            {"name": "to-a", "type": "file"},
            {"name": "to-src", "type": "directory"},
            {"name": "x", "type": "directory"},
        ]})
    );
    let code = desk.code("resourceList", json!({"uri": file})).await;
    assert_eq!(code, rpc::INVALID_PARAMS);

    let link = desk.uri("work/to-src/b.txt");
    let found = desk.ok("resourceResolve", json!({"uri": link})).await;
    assert_eq!(found["uri"], desk.uri("work/src/b.txt"));
    assert_eq!(found["type"], "file");
    assert_eq!(found["size"], 3);
    let mtime: jiff::Timestamp = found["mtime"].as_str().unwrap().parse().unwrap();
    assert!(jiff::Timestamp::now().duration_since(mtime).as_secs() < 600);
    let link = desk.uri("work/to-a");
    let found = desk
        .ok(
            "resourceResolve",
            json!({"uri": link, "followSymlinks": false}),
        )
        .await;
    assert_eq!(found["type"], "symlink");
    assert_eq!(found["uri"], link);
    let found = desk.ok("resourceResolve", json!({"uri": work})).await;
    assert_eq!(found["type"], "directory");
    let gone = desk.uri("work/gone");
    let code = desk.code("resourceResolve", json!({"uri": gone})).await;
    assert_eq!(code, ahp::NOT_FOUND);
    // Asking for access to a file still to be made is fine.
    desk.ok("resourceRequest", json!({"uri": gone, "write": true}))
        .await;
}

#[tokio::test]
async fn files_and_folders_are_copied() {
    let mut desk = Desk::new().await;
    let (a, src) = (desk.uri("work/a.txt"), desk.uri("work/src"));
    symlink("b.txt", desk.top.join("work/src/link")).unwrap();
    symlink(
        desk.top.join("outside/secret"),
        desk.top.join("work/src/out"),
    )
    .unwrap();
    let mode = std::fs::Permissions::from_mode(0o4750);
    std::fs::set_permissions(desk.top.join("work/src/b.txt"), mode).unwrap();
    let mode = std::fs::Permissions::from_mode(0o500);
    std::fs::set_permissions(desk.top.join("work/src"), mode).unwrap();

    let copy = desk.uri("work/copy");
    let both = json!({"source": src, "destination": copy});
    desk.ok("resourceCopy", both.clone()).await;
    assert_eq!(desk.text("work/copy/b.txt"), "bee");
    let mode = std::fs::metadata(desk.top.join("work/copy/b.txt")).unwrap();
    assert_eq!(mode.permissions().mode() & 0o7777, 0o750);
    let mode = std::fs::metadata(desk.top.join("work/copy")).unwrap();
    assert_eq!(mode.permissions().mode() & 0o7777, 0o500);
    for folder in ["work/src", "work/copy"] {
        let mode = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(desk.top.join(folder), mode).unwrap();
    }
    // Links stay links, so nothing outside is copied in.
    for link in ["link", "out"] {
        let copied = std::fs::read_link(desk.top.join("work/copy").join(link));
        let original = std::fs::read_link(desk.top.join("work/src").join(link));
        assert_eq!(copied.unwrap(), original.unwrap());
    }
    assert_eq!(desk.code("resourceCopy", both).await, ahp::ALREADY_EXISTS);

    let inside = desk.uri("work/src/again");
    let into_itself = json!({"source": src, "destination": inside});
    let code = desk.code("resourceCopy", into_itself).await;
    assert_eq!(code, rpc::INVALID_PARAMS);
    assert!(!desk.top.join("work/src/again").exists());

    // Onto itself, also by another name, a file keeps its content.
    std::fs::hard_link(desk.top.join("work/a.txt"), desk.top.join("work/same")).unwrap();
    symlink("a.txt", desk.top.join("work/to-a")).unwrap();
    for name in ["a.txt", "same", "to-a"] {
        let to = desk.uri(&format!("work/{name}"));
        desk.ok("resourceCopy", json!({"source": a, "destination": to}))
            .await;
        assert_eq!(desk.text("work/a.txt"), "hello", "{name}");
    }
    let b = desk.uri("work/copy/b.txt");
    let guarded = json!({"source": a, "destination": b, "failIfExists": true});
    let code = desk.code("resourceCopy", guarded).await;
    assert_eq!(code, ahp::ALREADY_EXISTS);
    desk.ok("resourceCopy", json!({"source": a, "destination": b}))
        .await;
    assert_eq!(desk.text("work/copy/b.txt"), "hello");
}

#[tokio::test]
async fn files_and_folders_are_moved_and_deleted() {
    let mut desk = Desk::new().await;
    let (a, src) = (desk.uri("work/a.txt"), desk.uri("work/src"));
    let b = desk.uri("work/src/b.txt");
    let guarded = json!({"source": a, "destination": b, "failIfExists": true});
    let code = desk.code("resourceMove", guarded).await;
    assert_eq!(code, ahp::ALREADY_EXISTS);
    desk.ok("resourceMove", json!({"source": a, "destination": b}))
        .await;
    assert_eq!(desk.text("work/src/b.txt"), "hello");
    assert!(!desk.top.join("work/a.txt").exists());

    let code = desk.code("resourceDelete", json!({"uri": src})).await;
    assert_eq!(code, rpc::INVALID_PARAMS);
    // A link goes, not what it leads to.
    symlink("src", desk.top.join("work/link")).unwrap();
    let link = desk.uri("work/link");
    desk.ok("resourceDelete", json!({"uri": link, "recursive": true}))
        .await;
    assert_eq!(desk.text("work/src/b.txt"), "hello");
    symlink(desk.top.join("outside"), desk.top.join("work/src/out")).unwrap();
    desk.ok("resourceDelete", json!({"uri": src, "recursive": true}))
        .await;
    assert!(!desk.top.join("work/src").exists());
    assert_eq!(desk.text("outside/secret"), "secret");
    let code = desk.code("resourceDelete", json!({"uri": src})).await;
    assert_eq!(code, ahp::NOT_FOUND);

    // The session's folder itself stays where it is.
    let (work, new) = (desk.uri("work"), desk.uri("work/new"));
    for (method, params) in [
        ("resourceDelete", json!({"uri": work, "recursive": true})),
        ("resourceMove", json!({"source": work, "destination": new})),
    ] {
        assert_eq!(desk.code(method, params).await, ahp::PERMISSION_DENIED);
    }
}

#[tokio::test]
async fn nothing_outside_a_sessions_folder_is_reached() {
    let mut desk = Desk::new().await;
    let top = desk.top.clone();
    symlink(top.join("outside"), top.join("work/abs")).unwrap();
    symlink("../outside", top.join("work/rel")).unwrap();
    symlink("../outside/secret", top.join("work/src/file")).unwrap();
    symlink("abs", top.join("work/twice")).unwrap();
    let outside = desk.uri("outside/secret");
    for uri in [
        outside.clone(),
        desk.uri("outside/missing"),
        desk.uri(""),
        "file:///".to_owned(),
        "file:///etc/passwd".to_owned(),
        desk.uri("work-other"),
        format!("{}/../outside/secret", desk.uri("work")),
        format!("{}/%2e%2e/outside/secret", desk.uri("work")),
        format!("{}/..%2Foutside%2Fsecret", desk.uri("work")),
        format!("{}/src/../../outside/secret", desk.uri("work")),
        format!("{}/src/../a.txt", desk.uri("work")),
        top.join("outside/secret").to_str().unwrap().to_owned(),
        desk.uri("work/abs/secret"),
        desk.uri("work/rel/secret"),
        desk.uri("work/twice/secret"),
        desk.uri("work/abs/new"),
    ] {
        desk.all_denied(&uri).await;
    }
    // A link that leads out: what it leads to is out of reach, though the
    // link itself is a file of the folder.
    let link = desk.uri("work/src/file");
    for (method, params) in [
        ("resourceRead", json!({"uri": link})),
        (
            "resourceWrite",
            json!({"uri": link, "data": "x", "encoding": "utf-8"}),
        ),
        (
            "resourceWrite",
            json!({"uri": link, "data": "x", "encoding": "utf-8", "createOnly": true}),
        ),
        ("resourceResolve", json!({"uri": link})),
        ("createResourceWatch", json!({"uri": link})),
    ] {
        assert_eq!(
            desk.code(method, params).await,
            ahp::PERMISSION_DENIED,
            "{method}"
        );
    }
    assert_eq!(desk.text("outside/secret"), "secret");
    // A write through a link to a file still to be made does not make it.
    symlink("../outside/new", top.join("work/dangling")).unwrap();
    let uri = desk.uri("work/dangling");
    desk.code(
        "resourceWrite",
        json!({"uri": uri, "data": "x", "encoding": "utf-8"}),
    )
    .await;
    desk.code("resourceMkdir", json!({"uri": uri})).await;
    assert!(!top.join("outside/new").exists());
    // Other schemes name nothing here.
    for uri in ["http://example.com/x", "virtual://s1/x", "work/a.txt", ""] {
        for (method, code) in desk.codes(uri).await {
            let expected = if method == "resourceRequest" {
                ahp::PERMISSION_DENIED
            } else {
                ahp::NOT_FOUND
            };
            assert_eq!(code, expected, "{method} {uri}");
        }
    }
    let nul = format!("{}/a%00", desk.uri("work"));
    let code = desk.code("resourceRead", json!({"uri": nul})).await;
    assert_eq!(code, rpc::INVALID_PARAMS);
}

/// A folder swapped for a link again and again, while requests go through it.
#[tokio::test(flavor = "multi_thread")]
async fn swapping_a_folder_for_a_link_does_not_let_a_request_out() {
    let mut desk = Desk::new().await;
    let top = desk.top.clone();
    std::fs::write(top.join("work/src/secret"), "mine").unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let swapper = std::thread::spawn({
        let (top, stop) = (top.clone(), Arc::clone(&stop));
        move || {
            let (src, aside) = (top.join("work/src"), top.join("work/aside"));
            // `resourceMkdir` makes the folder anew when it finds it missing.
            let until_done = |step: &dyn Fn() -> std::io::Result<()>| {
                while step().is_err() {
                    drop(std::fs::remove_dir_all(&src));
                }
            };
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::fs::rename(&src, &aside).unwrap();
                until_done(&|| symlink("../outside", &src));
                std::fs::remove_file(&src).unwrap();
                until_done(&|| std::fs::rename(&aside, &src));
            }
        }
    });
    let uri = desk.uri("work/src/secret");
    for round in 0..400 {
        let read = desk.ask("resourceRead", json!({"uri": uri})).await;
        assert_ne!(read["result"]["data"], "secret");
        desk.ask(
            "resourceWrite",
            json!({"uri": uri, "data": "mine", "encoding": "utf-8"}),
        )
        .await;
        let new = desk.uri(&format!("work/src/new{round}"));
        desk.ask("resourceMkdir", json!({"uri": new})).await;
        desk.ask("resourceDelete", json!({"uri": new})).await;
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    swapper.join().unwrap();
    assert_eq!(desk.text("outside/secret"), "secret");
    assert_eq!(std::fs::read_dir(top.join("outside")).unwrap().count(), 1);
}

#[tokio::test]
async fn another_owner_reaches_nothing_and_a_disposed_session_takes_its_folder_along() {
    let mut desk = Desk::new().await;
    let work = desk.uri("work");
    let channel = desk.watch(json!({"uri": work})).await;

    let mut bob = Client::new(&desk.host, "bob");
    bob.initialize("c1").await;
    std::mem::swap(&mut desk.alice, &mut bob);
    for path in ["work", "work/a.txt", "work/missing"] {
        let uri = desk.uri(path);
        desk.all_denied(&uri).await;
    }
    let joined = desk
        .alice
        .call("subscribe", json!({"channel": channel}))
        .await;
    assert_eq!(joined["error"]["code"], ahp::NOT_FOUND, "{joined}");
    std::mem::swap(&mut desk.alice, &mut bob);

    desk.read("work/a.txt").await;
    desk.alice
        .call("disposeSession", json!({"channel": SESSION}))
        .await;
    let uri = desk.uri("work/a.txt");
    desk.all_denied(&uri).await;
    desk.no_watches().await;
}

/// Labby's logins and other sessions' folders stay out of reach, even for a
/// session whose folder has them in it.
#[tokio::test]
async fn labbys_own_state_is_out_of_reach() {
    let mut desk = Desk::new().await;
    desk.session("ahp-session:/home", &[""]).await;
    desk.read("outside/secret").await;
    symlink(desk.top.join("labby"), desk.top.join("work/labby-link")).unwrap();
    for path in [
        "labby",
        "labby/auth.db",
        "labby/new",
        "labby/agent-host/workspaces",
        "work/labby-link/auth.db",
    ] {
        let uri = desk.uri(path);
        desk.all_denied(&uri).await;
    }
    // Nor can a folder around it be taken away or copied.
    std::fs::create_dir(desk.top.join("around")).unwrap();
    let (around, taken) = (desk.uri("around"), desk.uri("work/taken"));
    std::fs::rename(desk.top.join("labby"), desk.top.join("around/labby")).unwrap();
    desk.host.set_private_folder(desk.top.join("around/labby"));
    symlink("around/labby", desk.top.join("labby")).unwrap();
    for (method, params) in [
        ("resourceDelete", json!({"uri": around, "recursive": true})),
        (
            "resourceMove",
            json!({"source": around, "destination": taken}),
        ),
        (
            "resourceCopy",
            json!({"source": around, "destination": taken}),
        ),
    ] {
        let code = desk.code(method, params).await;
        assert_eq!(code, ahp::PERMISSION_DENIED, "{method}");
    }
    assert_eq!(desk.text("around/labby/auth.db"), "logins");
    // A session put right into Labby's state gets no files there either.
    desk.session("ahp-session:/in", &["around/labby"]).await;
    let uri = desk.uri("around/labby/auth.db");
    let code = desk.code("resourceRead", json!({"uri": uri})).await;
    assert_eq!(code, ahp::PERMISSION_DENIED);
}

#[tokio::test]
async fn a_sessions_own_folder_is_open_to_its_owner_only() {
    let mut desk = Desk::new().await;
    desk.session("ahp-session:/s2", &[]).await;
    // "s2" in hex.
    let own = "labby/agent-host/workspaces/7332";
    let session = json!({"channel": "ahp-session:/s2"});
    let snapshot = desk.alice.call("subscribe", session).await;
    if snapshot["result"]["snapshot"]["state"]["lifecycle"] != "ready" {
        desk.alice.wait(|m| action_of(m, "session/ready")).await;
    }
    // Another chat there opens no second way in.
    let chat = json!({"channel": "ahp-session:/s2", "chat": "ahp-chat:/two"});
    let added = desk.alice.call("createChat", chat).await;
    assert!(added.get("error").is_none(), "{added}");
    let note = desk.uri(&format!("{own}/note"));
    let write = json!({"uri": note, "data": "n", "encoding": "utf-8"});
    desk.ok("resourceWrite", write.clone()).await;
    let folder = desk.uri(own);
    let channel = desk.watch(json!({"uri": folder})).await;
    std::fs::write(desk.top.join(own).join("seen"), "").unwrap();
    let heard = desk.alice.wait(|m| m["params"]["channel"] == *channel);
    assert!(heard.await.to_string().contains("/seen"));

    let mut bob = Client::new(&desk.host, "bob");
    bob.initialize("c2").await;
    let read = bob
        .call(
            "resourceRead",
            json!({"channel": "ahp-root://", "uri": note}),
        )
        .await;
    assert_eq!(read["error"]["code"], ahp::PERMISSION_DENIED);
    // The agent swaps its folder for a link to Labby's state, or to the folder
    // of someone else's session.
    std::fs::remove_dir_all(desk.top.join(own)).unwrap();
    let other = desk.top.join("labby/agent-host/workspaces/7333");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("note"), "theirs").unwrap();
    for target in [desk.top.join("labby"), other, "7333".into()] {
        symlink(&target, desk.top.join(own)).unwrap();
        for name in ["note", "auth.db"] {
            let uri = desk.uri(&format!("{own}/{name}"));
            desk.all_denied(&uri).await;
        }
        std::fs::remove_file(desk.top.join(own)).unwrap();
    }
}

// `rustix` has no `mknodat` for macOS.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn pipes_and_devices_are_not_opened() {
    let mut desk = Desk::new().await;
    let pipe = desk.top.join("work/pipe");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &pipe,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RWXU,
        0,
    )
    .unwrap();
    let (uri, a) = (desk.uri("work/pipe"), desk.uri("work/a.txt"));
    for (method, params) in [
        ("resourceRead", json!({"uri": uri})),
        (
            "resourceWrite",
            json!({"uri": uri, "data": "x", "encoding": "utf-8"}),
        ),
        ("resourceCopy", json!({"source": uri, "destination": a})),
        ("resourceCopy", json!({"source": a, "destination": uri})),
    ] {
        assert_eq!(
            desk.code(method, params).await,
            rpc::INVALID_PARAMS,
            "{method}"
        );
    }
    assert_eq!(desk.text("work/a.txt"), "hello");
    // They are there all the same.
    let found = desk.ok("resourceResolve", json!({"uri": uri})).await;
    assert_eq!(found["type"], "file");
    let code = desk.code("resourceMkdir", json!({"uri": uri})).await;
    assert_eq!(code, ahp::ALREADY_EXISTS);
    // Through a link and as a folder, neither waits for a writer.
    symlink("pipe", desk.top.join("work/to-pipe")).unwrap();
    for path in ["work/to-pipe", "work/pipe/x"] {
        let uri = desk.uri(path);
        desk.code("resourceRead", json!({"uri": uri})).await;
    }
}

#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS merges a path's events, also from before the watch, so it cannot tell these apart"
)]
async fn a_watch_reports_changes_below_its_folder() {
    let mut desk = Desk::new().await;
    let work = desk.uri("work");
    let channel = desk.watch(json!({"uri": work, "recursive": true})).await;
    desk.write("work/new", "1");
    assert!(
        desk.changes(&channel, ("new", "added"))
            .await
            .iter()
            .all(|(path, _)| path == "new")
    );
    desk.write("work/src/b.txt", "changed");
    desk.changes(&channel, ("src/b.txt", "updated")).await;
    std::fs::rename(desk.top.join("work/new"), desk.top.join("work/src/moved")).unwrap();
    let changes = desk.changes(&channel, ("src/moved", "added")).await;
    assert!(
        changes.contains(&("new".into(), "deleted".into())),
        "{changes:?}"
    );
    // Folders made later are watched as well.
    std::fs::create_dir(desk.top.join("work/later")).unwrap();
    desk.changes(&channel, ("later", "added")).await;
    desk.write("work/later/f", "1");
    desk.changes(&channel, ("later/f", "added")).await;
    std::fs::remove_file(desk.top.join("work/later/f")).unwrap();
    desk.changes(&channel, ("later/f", "deleted")).await;
}

#[tokio::test]
async fn a_watch_keeps_to_its_file_its_level_and_its_patterns() {
    let mut desk = Desk::new().await;
    let (work, a) = (desk.uri("work"), desk.uri("work/a.txt"));
    let file = desk.watch(json!({"uri": a, "recursive": true})).await;
    let flat = desk.watch(json!({"uri": work, "recursive": false})).await;
    let some = desk
        .watch(json!({
            "uri": work,
            "recursive": true,
            "includes": {"items": ["**/*.{rs,txt}", "keep/"]},
            "excludes": {"items": ["**/skip"]},
        }))
        .await;
    for folder in ["keep", "skip"] {
        std::fs::create_dir(desk.top.join("work").join(folder)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for path in ["src/deep.rs", "src/no.md", "skip/x.rs", "keep/any", "a.txt"] {
        desk.write(&format!("work/{path}"), "1");
    }
    desk.alice.seen.clear();
    // Each on its own: `changes` drops what other channels say.
    let mut heard: HashMap<String, Vec<String>> = HashMap::new();
    let mut quiet = false;
    while !quiet {
        let next = tokio::time::timeout(Duration::from_secs(1), desk.alice.conn.outbound.recv());
        let Ok(message) = next.await else {
            quiet = true;
            continue;
        };
        let message: Value = serde_json::from_str(&message.unwrap()).unwrap();
        let channel = message["params"]["channel"].as_str().unwrap().to_owned();
        for item in message["params"]["action"]["changes"]["items"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let uri = item["uri"].as_str().unwrap();
            let path = uri.strip_prefix(&work).unwrap().trim_start_matches('/');
            heard
                .entry(channel.clone())
                .or_default()
                .push(path.to_owned());
        }
    }
    for paths in heard.values_mut() {
        paths.sort();
        paths.dedup();
    }
    assert_eq!(heard[&file], ["a.txt"]);
    assert_eq!(heard[&flat], ["a.txt", "keep", "skip"]);
    assert_eq!(heard[&some], ["a.txt", "keep", "keep/any", "src/deep.rs"]);

    for patterns in [json!({"items": ["["]}), json!(["*"]), json!({"items": [1]})] {
        let params = json!({"uri": work, "recursive": true, "includes": patterns});
        let code = desk.code("createResourceWatch", params).await;
        assert_eq!(code, rpc::INVALID_PARAMS);
    }
}

#[tokio::test]
async fn a_watch_does_not_report_labbys_own_state_or_what_links_lead_to() {
    let mut desk = Desk::new().await;
    symlink("../outside", desk.top.join("work/out")).unwrap();
    desk.session("ahp-session:/home", &[""]).await;
    let (top, work) = (desk.uri(""), desk.uri("work"));
    let all = desk.watch(json!({"uri": top, "recursive": true})).await;
    let below = desk.watch(json!({"uri": work, "recursive": true})).await;
    desk.write("labby/auth.db", "new login");
    desk.write("outside/secret", "x");
    desk.write("work/a.txt", "x");
    let mut heard = String::new();
    while !(heard.contains(&all) && heard.contains(&below)) {
        heard.push_str(&desk.alice.next().await.to_string());
    }
    assert!(!heard.contains("labby/auth.db"), "{heard}");
    assert!(!heard.contains("work/out"), "{heard}");
}

#[tokio::test]
async fn a_watch_ends_with_its_last_subscriber_and_watches_are_limited() {
    let mut desk = Desk::new().await;
    let work = desk.uri("work");
    let dispatcher = desk.host.dispatcher();
    let count = || dispatcher.lock().watch_count();
    let params = json!({"uri": work, "recursive": false});
    let first = desk.watch(params.clone()).await;
    assert_eq!(count(), 1);
    desk.alice
        .send(json!({
            "jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": first},
        }))
        .await;
    for _ in 1..=16 {
        desk.watch(params.clone()).await;
    }
    assert_eq!(count(), 16);
    let code = desk.code("createResourceWatch", params).await;
    assert_eq!(code, ahp::CONFLICT);
    // One nobody subscribed to goes with the connection that made it.
    let gone = Client::new(&desk.host, "alice");
    drop(std::mem::replace(&mut desk.alice, gone));
    desk.no_watches().await;
}

/// Answers a client does not read hold up its next file request, not memory.
#[tokio::test]
async fn unread_answers_hold_up_the_next_file_request() {
    let mut desk = Desk::new().await;
    desk.write("work/big", &"x".repeat(1 << 20));
    let uri = desk.uri("work/big");
    let ask = |id: i64| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "resourceRead",
            "params": {"channel": "ahp-root://", "uri": uri},
        })
    };
    for id in 1000..1020 {
        desk.alice.send(ask(id)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(desk.alice.conn.outbound.len() <= 10);
    for id in 1000..1020 {
        desk.alice.wait(|m| m["id"] == id).await;
    }
}

/// `/proc` has Labby's environment and memory in it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn proc_is_closed_to_a_session_that_has_it() {
    let mut desk = Desk::new().await;
    for (session, folder) in [
        ("ahp-session:/top", "file:///"),
        ("ahp-session:/proc", "file:///proc/self"),
    ] {
        let params = json!({
            "channel": session, "provider": "claude", "workingDirectories": [folder],
        });
        let created = desk.alice.call("createSession", params).await;
        assert!(created.get("error").is_none(), "{created}");
        for uri in [
            "file:///proc",
            "file:///proc/self/environ",
            "file:///proc/1",
        ] {
            desk.all_denied(uri).await;
        }
    }
    let logins = desk.uri("labby/auth.db");
    let code = desk.code("resourceRead", json!({"uri": logins})).await;
    assert_eq!(code, ahp::PERMISSION_DENIED);
}

/// A tree as deep as an agent can make it must not take the host down.
#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS watches a whole tree by itself, also what Labby cannot open"
)]
async fn very_deep_folders_are_survived() {
    let mut desk = Desk::new().await;
    let mut dir =
        cap_std::fs::Dir::open_ambient_dir(desk.top.join("work"), cap_std::ambient_authority())
            .unwrap();
    for _ in 0..5_000 {
        dir.create_dir("d").unwrap();
        dir = dir.open_dir("d").unwrap();
    }
    let (deep, copy) = (desk.uri("work/d"), desk.uri("work/copy"));
    for (method, params) in [
        ("resourceCopy", json!({"source": deep, "destination": copy})),
        ("resourceDelete", json!({"uri": deep, "recursive": true})),
    ] {
        let code = desk.code(method, params).await;
        assert_eq!(code, rpc::INVALID_PARAMS, "{method}");
    }
    let work = desk.uri("work");
    // The OS takes no path that long, so nobody could watch the end of it.
    // It takes seconds on a busy machine to look up those that just fit.
    desk.alice.patience = Duration::from_secs(60);
    let params = json!({"uri": work, "recursive": true});
    let code = desk.code("createResourceWatch", params).await;
    assert_eq!(code, rpc::INVALID_PARAMS);
    desk.read("work/a.txt").await;
    // `tempfile` would recurse as deep.
    std::process::Command::new("rm")
        .arg("-rf")
        .arg(desk.top.join("work"))
        .status()
        .unwrap();
}

#[tokio::test]
async fn a_folder_of_another_session_stays_in_place() {
    let mut desk = Desk::new().await;
    std::fs::create_dir_all(desk.top.join("work/x/y")).unwrap();
    desk.session("ahp-session:/in", &["work/src"]).await;
    desk.session("ahp-session:/deep", &["work/x/y"]).await;
    // Another name for the same folder.
    symlink(".", desk.top.join("work/self")).unwrap();
    std::fs::create_dir(desk.top.join("work/empty")).unwrap();
    let (new, empty) = (desk.uri("work/new"), desk.uri("work/empty"));
    for path in ["work/src", "work/self/src", "work/x", "work/x/y"] {
        let uri = desk.uri(path);
        for (method, params) in [
            ("resourceDelete", json!({"uri": uri, "recursive": true})),
            ("resourceMove", json!({"source": uri, "destination": new})),
        ] {
            let code = desk.code(method, params).await;
            assert_eq!(code, ahp::PERMISSION_DENIED, "{method} {path}");
        }
    }
    let over = desk.uri("work/self/x/y");
    let params = json!({"source": empty, "destination": over});
    let code = desk.code("resourceMove", params).await;
    assert_eq!(code, ahp::PERMISSION_DENIED);
    assert!(desk.top.join("work/src/b.txt").exists());
    assert!(desk.top.join("work/x/y").exists());
    // What is in them is free to go.
    let uri = desk.uri("work/src/b.txt");
    desk.ok("resourceDelete", json!({"uri": uri})).await;
}

/// A closed folder does not tell which names are in it.
#[tokio::test]
async fn closed_folders_answer_the_same_for_missing_files() {
    let mut desk = Desk::new().await;
    desk.session("ahp-session:/home", &[""]).await;
    for path in [
        "labby/agent-host/x",
        "labby/agent-host/x/y",
        "labby/missing/x/y",
        "labby/auth.db/x",
    ] {
        let uri = desk.uri(path);
        desk.all_denied(&uri).await;
    }
    let uri = desk.uri("outside/missing/x");
    let code = desk.code("resourceResolve", json!({"uri": uri})).await;
    assert_eq!(code, ahp::NOT_FOUND);
}

/// `failIfExists` and `ifMatch` hold between an owner's connections.
#[tokio::test(flavor = "multi_thread")]
async fn two_clients_do_not_undo_each_others_guarded_changes() {
    let mut desk = Desk::new().await;
    let mut other = Client::new(&desk.host, "alice");
    other.initialize("c2").await;
    let (moved, a, to) = (
        desk.uri("work/moved"),
        desk.uri("work/a.txt"),
        desk.uri("work/to"),
    );
    let root = "ahp-root://";
    for _ in 0..300 {
        desk.write("work/moved", "moved");
        drop(std::fs::remove_file(desk.top.join("work/to")));
        let (x, y) = tokio::join!(
            desk.alice.call(
                "resourceMove",
                json!({"channel": root, "source": moved, "destination": to, "failIfExists": true}),
            ),
            other.call(
                "resourceCopy",
                json!({"channel": root, "source": a, "destination": to, "failIfExists": true}),
            ),
        );
        assert_ne!(x.get("error").is_some(), y.get("error").is_some());

        // Of another size: an etag may miss a change within one clock tick.
        desk.write("work/to", "at the start");
        let etag = desk.ok("resourceResolve", json!({"uri": to})).await["etag"].clone();
        let (x, y) = tokio::join!(
            desk.alice.call(
                "resourceWrite",
                json!({
                    "channel": root, "uri": to, "data": "0123456789",
                    "encoding": "utf-8", "ifMatch": etag,
                }),
            ),
            other.call(
                "resourceCopy",
                json!({"channel": root, "source": a, "destination": to}),
            ),
        );
        // The copy came last, or the write was refused.
        assert!(y.get("error").is_none(), "{x} {y}");
        assert_eq!(desk.text("work/to"), "hello");
    }
}

/// A full disk costs an insert, not what was in the file.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_insert_on_a_full_disk_leaves_the_file_as_it_was() {
    use std::io::Write as _;
    let mut desk = Desk::new().await;
    // The only disk small enough to fill, where there is one.
    let shm = std::path::Path::new("/dev/shm");
    let free = rustix::fs::statvfs(shm).map_or(u64::MAX, |s| s.f_bavail * s.f_frsize);
    if free > 256 << 20 {
        return;
    }
    let disk = tempfile::tempdir_in(shm).unwrap();
    let old = "abcdefgh".repeat(25_000);
    std::fs::write(disk.path().join("f"), &old).unwrap();
    let uri = file_uri(disk.path());
    let params = json!({
        "channel": "ahp-session:/shm", "provider": "claude", "workingDirectories": [uri],
    });
    desk.alice.call("createSession", params).await;
    let mut fill = std::fs::File::create(disk.path().join("fill")).unwrap();
    while fill.write_all(&[1; 4096]).is_ok() {}
    let insert = json!({
        "uri": format!("{uri}/f"), "data": "#".repeat(100_000), "encoding": "utf-8",
        "mode": "insert", "position": 0,
    });
    let code = desk.code("resourceWrite", insert).await;
    assert_eq!(code, rpc::INTERNAL_ERROR);
    let now = std::fs::read_to_string(disk.path().join("f")).unwrap();
    assert_eq!(now, old);
}

/// A new session does not show what an earlier one with its id left behind.
#[tokio::test]
async fn a_session_that_never_started_opens_no_folder() {
    let desk = Desk::new().await;
    let limits = Limits {
        max_running_sessions: 0,
        ..Limits::default()
    };
    let (host, _, _, _) = host(limits);
    let workspaces = desk.top.join("labby/agent-host/workspaces");
    host.set_session_workspaces(workspaces.clone());
    std::fs::create_dir(workspaces.join("7333")).unwrap();
    std::fs::write(workspaces.join("7333/note"), "alice's").unwrap();
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    let session = json!({"channel": "ahp-session:/s3", "provider": "claude"});
    bob.call("createSession", session).await;
    let note = file_uri(&workspaces.join("7333/note"));
    for _ in 0..20 {
        let read = json!({"channel": "ahp-root://", "uri": note});
        let read = bob.call("resourceRead", read).await;
        assert_eq!(read["error"]["code"], ahp::PERMISSION_DENIED);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_watch_reports_what_new_folders_already_hold() {
    let mut desk = Desk::new().await;
    let work = desk.uri("work");
    let channel = desk
        .watch(json!({
            "uri": work, "recursive": true, "excludes": {"items": ["**/skip"]},
        }))
        .await;
    for n in 0..20 {
        let deep = desk.top.join(format!("work/n{n}/a/b"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir(deep.join("skip")).unwrap();
        std::fs::write(deep.join("skip/no"), "x").unwrap();
        std::fs::write(deep.join("f.rs"), "x").unwrap();
    }
    std::fs::create_dir_all(desk.top.join("outside/tree/a")).unwrap();
    std::fs::write(desk.top.join("outside/tree/a/g.rs"), "x").unwrap();
    std::fs::rename(desk.top.join("outside/tree"), desk.top.join("work/tree")).unwrap();
    let mut wanted: std::collections::HashSet<String> =
        (0..20).map(|n| format!("n{n}/a/b/f.rs")).collect();
    wanted.insert("tree/a/g.rs".to_owned());
    while !wanted.is_empty() {
        for (path, kind) in desk.batch(&channel).await {
            assert!(!path.contains("skip"), "{path}");
            assert!(kind != "deleted", "{path}");
            wanted.remove(&path);
        }
    }
}

#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS merges a path's events, also from before the watch, so it cannot tell these apart"
)]
async fn a_watch_tells_replaced_files_and_folders_apart() {
    let mut desk = Desk::new().await;
    let (work, a) = (desk.uri("work"), desk.uri("work/a.txt"));
    let save = |desk: &Desk| {
        desk.write("outside/tmp", "new");
        std::fs::rename(desk.top.join("outside/tmp"), desk.top.join("work/a.txt")).unwrap();
    };
    let file = desk.watch(json!({"uri": a})).await;
    save(&desk);
    let heard = desk.batch(&file).await;
    assert_eq!(heard, [("a.txt".to_owned(), "updated".to_owned())]);
    let folder = desk.watch(json!({"uri": work})).await;
    save(&desk);
    std::fs::remove_file(desk.top.join("work/a.txt")).unwrap();
    let heard = desk.batch(&folder).await;
    assert_eq!(heard, [("a.txt".to_owned(), "deleted".to_owned())]);
    // With patterns, a rename of something else stays unsaid.
    let text = json!({"uri": work, "recursive": true, "includes": {"items": ["**/*.txt"]}});
    let channel = desk.watch(text).await;
    desk.write("work/a.tmp", "1");
    desk.write("work/b.tmp", "1");
    std::fs::rename(desk.top.join("work/a.tmp"), desk.top.join("work/a.txt")).unwrap();
    std::fs::rename(desk.top.join("work/b.tmp"), desk.top.join("work/b.o")).unwrap();
    let heard = desk.batch(&channel).await;
    assert_eq!(heard, [("a.txt".to_owned(), "added".to_owned())]);
    // Wanted files left with a folder that is not itself asked for.
    let text = json!({"uri": work, "recursive": true, "includes": {"items": ["**/*.txt"]}});
    let text = desk.watch(text).await;
    std::fs::rename(desk.top.join("work/src"), desk.top.join("outside/src")).unwrap();
    let heard = desk.batch(&text).await;
    assert_eq!(heard, [(String::new(), "updated".to_owned())]);
    // A plain path with brackets in it.
    std::fs::create_dir(desk.top.join("work/[id]")).unwrap();
    let path = json!({"uri": work, "recursive": true, "includes": {"items": ["[id]/p.tsx"]}});
    let path = desk.watch(path).await;
    desk.write("work/[id]/p.tsx", "x");
    let heard = desk.batch(&path).await;
    assert_eq!(heard, [("[id]/p.tsx".to_owned(), "added".to_owned())]);
}

#[tokio::test]
async fn a_watch_keeps_changes_for_its_first_subscriber_and_ends_with_its_folder() {
    let mut desk = Desk::new().await;
    let src = desk.uri("work/src");
    told_of_earlier_changes().await;
    let made = desk
        .ok(
            "createResourceWatch",
            json!({"uri": src, "recursive": true}),
        )
        .await;
    let channel = made["channel"].as_str().unwrap().to_owned();
    desk.write("work/src/early", "1");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let subscribe = json!({"channel": channel});
    desk.alice.call("subscribe", subscribe).await;
    let heard = desk.changes(&channel, ("src/early", "added")).await;
    assert_eq!(heard.len(), 1, "{heard:?}");

    // It does not follow the folder out.
    std::fs::rename(desk.top.join("work/src"), desk.top.join("outside/src")).unwrap();
    desk.changes(&channel, ("src", "deleted")).await;
    desk.no_watches().await;
}

#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS watches a whole tree by itself, also what Labby cannot open"
)]
async fn a_watch_that_cannot_reach_all_says_so() {
    let mut desk = Desk::new().await;
    if rustix::process::getuid().is_root() {
        return;
    }
    let locked = desk.top.join("work/locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let work = desk.uri("work");
    let params = json!({"uri": work, "recursive": true, "channel": "ahp-root://"});
    let answer = desk.alice.call("createResourceWatch", params).await;
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.contains("no access to a folder in it"), "{message}");
}

/// New folders are looked into later, when a link may be in their place.
#[tokio::test]
async fn a_watch_does_not_look_through_a_link_put_in_place_of_a_new_folder() {
    let mut desk = Desk::new().await;
    desk.write("labby/agent-host/secret-name", "");
    symlink("../labby", desk.top.join("work/link")).unwrap();
    let work = desk.uri("work");
    let params = json!({"uri": work, "recursive": true});
    let made = desk.ok("createResourceWatch", params).await;
    let channel = made["channel"].as_str().unwrap().to_owned();
    let (b, inner, link) = (
        desk.uri("work/b"),
        desk.uri("work/b/agent-host"),
        desk.uri("work/link"),
    );
    // One at a time, so that the watch sees both.
    for folder in [&b, &inner] {
        desk.ok("resourceMkdir", json!({"uri": folder})).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    desk.ok("resourceDelete", json!({"uri": b, "recursive": true}))
        .await;
    desk.ok("resourceMove", json!({"source": link, "destination": b}))
        .await;
    desk.alice
        .call("subscribe", json!({"channel": channel}))
        .await;
    // The rest may come as one change of the whole folder.
    tokio::time::sleep(Duration::from_millis(300)).await;
    desk.write("work/last", "");
    let mut heard = desk.changes(&channel, ("last", "added")).await;
    heard.retain(|(path, _)| path.contains("secret") || path.contains("workspaces"));
    assert_eq!(heard, []);
}

#[tokio::test]
async fn a_folder_made_again_is_reported_as_it_is_now() {
    let mut desk = Desk::new().await;
    let work = desk.uri("work");
    let channel = desk.watch(json!({"uri": work, "recursive": true})).await;
    let dist = desk.top.join("work/dist");
    for round in 0..15 {
        drop(std::fs::remove_dir_all(&dist));
        std::fs::create_dir(&dist).unwrap();
        std::fs::write(dist.join("f.js"), "x").unwrap();
        let done = format!("done{round}");
        desk.write(&format!("work/{done}"), "");
        // The next batches hold all of this round.
        tokio::time::sleep(Duration::from_millis(250)).await;
        let heard = desk.changes(&channel, (&done, "added")).await;
        let last = heard.iter().rfind(|(path, _)| path == "dist/f.js");
        assert_ne!(last.unwrap().1, "deleted", "{heard:?}");
    }
}

#[tokio::test]
async fn a_watched_file_that_leaves_with_its_folder_is_reported() {
    let mut desk = Desk::new().await;
    let file = desk.uri("work/src/b.txt");
    let channel = desk.watch(json!({"uri": file})).await;
    std::fs::rename(desk.top.join("work/src"), desk.top.join("work/away")).unwrap();
    let heard = desk.batch(&channel).await;
    assert_eq!(heard, [("src/b.txt".to_owned(), "deleted".to_owned())]);
    desk.no_watches().await;
}

#[tokio::test]
async fn a_watch_ends_when_its_folder_is_deleted_and_made_again() {
    let mut desk = Desk::new().await;
    let src = desk.uri("work/src");
    for _ in 0..10 {
        let channel = desk.watch(json!({"uri": src, "recursive": true})).await;
        std::fs::remove_dir_all(desk.top.join("work/src")).unwrap();
        std::fs::create_dir(desk.top.join("work/src")).unwrap();
        desk.changes(&channel, ("src", "deleted")).await;
        desk.no_watches().await;
    }
}

#[tokio::test]
async fn a_watch_on_a_window_merges_changes_until_there_is_credit() {
    let mut desk = Desk::new().await;
    let work = desk.uri("work");
    let made = desk
        .ok(
            "createResourceWatch",
            json!({"channel": "ahp-root://", "uri": work}),
        )
        .await;
    let channel = made["channel"].as_str().unwrap().to_owned();
    let offer = json!({"receive": {"windowBytes": 1024, "maxFrameBytes": 1024}});
    desk.alice
        .call(
            "subscribe",
            json!({"channel": channel, "flowControl": offer}),
        )
        .await;
    // Until the snapshot is out, changes are held back and merged.
    for n in 0..30 {
        desk.write(&format!("work/{n}"), "1");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(desk.host.dispatcher().lock().waiting_on_windows(), 0);
    let mut texts = Vec::new();
    let mut joined = String::new();
    let mut consumed = 0;
    while !texts
        .iter()
        .any(|text: &String| text.contains("resourceWatch/changed"))
    {
        let text = desk.alice.conn.outbound.recv().await.unwrap();
        let message: Value = serde_json::from_str(&text).unwrap();
        if message["params"]["channel"] != *channel {
            continue;
        }
        consumed += crate::host::window::size(&text);
        assert!(
            crate::host::window::size(&text) <= 1024,
            "too large: {text}"
        );
        if message["method"] == "channel/frame" {
            joined.push_str(message["params"]["data"].as_str().unwrap());
            if message["params"]["final"] == true {
                texts.push(std::mem::take(&mut joined));
            }
        } else {
            texts.push(text);
        }
        let credit = json!({"channel": channel, "consumedBytes": consumed});
        desk.alice
            .send(json!({"jsonrpc": "2.0", "method": "channel/credit", "params": credit}))
            .await;
    }
    let changes: Value = serde_json::from_str(texts.last().unwrap()).unwrap();
    let items = &changes["params"]["action"]["changes"]["items"];
    assert_eq!(items.as_array().unwrap().len(), 30, "{items}");
}

#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS merges a path's events, also from before the watch, so it cannot tell these apart"
)]
async fn a_watch_does_not_follow_a_folder_that_is_moved_out() {
    let mut desk = Desk::new().await;
    for folder in ["work/a/gone", "work/a/live"] {
        std::fs::create_dir_all(desk.top.join(folder)).unwrap();
    }
    for n in 0..8 {
        std::fs::create_dir(desk.top.join(format!("work/a/live{n}"))).unwrap();
    }
    let work = desk.uri("work");
    let channel = desk.watch(json!({"uri": work, "recursive": true})).await;
    std::fs::remove_dir(desk.top.join("work/a/gone")).unwrap();
    desk.changes(&channel, ("a/gone", "deleted")).await;
    std::fs::rename(desk.top.join("work/a"), desk.top.join("outside/a")).unwrap();
    desk.changes(&channel, ("a", "deleted")).await;
    for n in 0..8 {
        desk.write(&format!("outside/a/live{n}/secret"), "1");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    desk.write("work/last", "");
    let heard = desk.changes(&channel, ("last", "added")).await;
    assert_eq!(heard, [("last".to_owned(), "added".to_owned())]);
}

#[tokio::test]
async fn a_watch_ends_when_its_path_leads_elsewhere() {
    let mut desk = Desk::new().await;
    std::fs::create_dir_all(desk.top.join("work/p/src")).unwrap();
    std::fs::create_dir_all(desk.top.join("work/q/src")).unwrap();
    desk.write("work/p/src/f", "");
    symlink("p", desk.top.join("work/link")).unwrap();
    let parent_moved = |top: &std::path::Path| {
        std::fs::rename(top.join("work/p"), top.join("work/old")).unwrap();
    };
    let parent_back = |top: &std::path::Path| {
        std::fs::rename(top.join("work/old"), top.join("work/p")).unwrap();
    };
    let link_moved = |top: &std::path::Path| {
        std::fs::remove_file(top.join("work/link")).unwrap();
        symlink("q", top.join("work/link")).unwrap();
    };
    for path in ["p/src", "p/src/f", "link/src"] {
        let uri = desk.uri(&format!("work/{path}"));
        let channel = desk.watch(json!({"uri": uri})).await;
        if path.starts_with("link") {
            link_moved(&desk.top);
        } else {
            parent_moved(&desk.top);
        }
        let heard = desk.batch(&channel).await;
        assert_eq!(heard, [(path.to_owned(), "deleted".to_owned())]);
        desk.no_watches().await;
        if !path.starts_with("link") {
            parent_back(&desk.top);
        }
    }
}

#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS merges a path's events, also from before the watch, so it cannot tell these apart"
)]
async fn a_folder_that_was_away_for_a_moment_is_not_deleted() {
    let mut desk = Desk::new().await;
    let src = desk.uri("work/src");
    let channel = desk.watch(json!({"uri": src, "recursive": true})).await;
    let (here, away) = (desk.top.join("work/src"), desk.top.join("work/away"));
    std::fs::rename(&here, &away).unwrap();
    std::fs::rename(&away, &here).unwrap();
    let heard = desk.batch(&channel).await;
    assert_eq!(heard, [("src".to_owned(), "updated".to_owned())]);
    desk.write("work/src/after", "");
    desk.changes(&channel, ("src/after", "added")).await;
}

/// Files made in a big new tree while its folders are still being added.
#[tokio::test]
async fn a_big_new_tree_is_reported_whole() {
    let mut desk = Desk::new().await;
    for n in 0..12_000 {
        let folder = desk.top.join(format!("outside/big/{}/{n}", n / 100));
        std::fs::create_dir_all(folder).unwrap();
    }
    let work = desk.uri("work");
    let params = json!({"uri": work, "recursive": true, "includes": {"items": ["**/*.txt"]}});
    let channel = desk.watch(params).await;
    std::fs::rename(desk.top.join("outside/big"), desk.top.join("work/big")).unwrap();
    let mut made = Vec::new();
    for n in (0..12_000).step_by(100) {
        let path = format!("big/{}/{n}/x.txt", n / 100);
        desk.write(&format!("work/{path}"), "");
        made.push(path);
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    desk.write("work/last.txt", "");
    let heard = desk.changes(&channel, ("last.txt", "added")).await;
    let told = |path: &String| heard.iter().any(|(p, _)| p == path || p.is_empty());
    made.retain(|path| !told(path));
    assert_eq!(made, Vec::<String>::new());
}

#[tokio::test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS watches a whole tree by itself, also what Labby cannot open"
)]
async fn a_new_folder_labby_cannot_read_does_not_hide_the_rest() {
    let mut desk = Desk::new().await;
    if rustix::process::getuid().is_root() {
        return;
    }
    let work = desk.uri("work");
    let channel = desk.watch(json!({"uri": work, "recursive": true})).await;
    let new = desk.top.join("outside/new");
    std::fs::create_dir_all(new.join("locked")).unwrap();
    std::fs::set_permissions(new.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::rename(&new, desk.top.join("work/new")).unwrap();
    // Again and again, since it may be anything that is not seen.
    for _ in 0..3 {
        desk.changes(&channel, ("", "updated")).await;
    }
    std::fs::remove_dir(desk.top.join("work/new/locked")).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    desk.write("work/new/f", "");
    desk.changes(&channel, ("new/f", "added")).await;
}

#[tokio::test]
async fn a_watch_lasts_while_any_session_has_its_folder() {
    // Which session it is made through is down to chance.
    for _ in 0..8 {
        let mut desk = Desk::new().await;
        let twin = "ahp-session:/twin";
        desk.session(twin, &["work"]).await;
        let work = desk.uri("work");
        let channel = desk.watch(json!({"uri": work, "recursive": true})).await;
        // One that starts later counts too, also with a folder above.
        desk.session("ahp-session:/top", &[""]).await;
        for session in [SESSION, twin] {
            desk.alice
                .call("disposeSession", json!({"channel": session}))
                .await;
            let file = format!("after-{}", session.rsplit('/').next().unwrap());
            desk.write(&format!("work/{file}"), "");
            desk.changes(&channel, (&file, "added")).await;
        }
        desk.alice
            .call("disposeSession", json!({"channel": "ahp-session:/top"}))
            .await;
        desk.no_watches().await;
    }
}

/// A folder that only looks like it is in another session's one.
#[tokio::test]
async fn a_watch_does_not_last_for_a_session_that_only_has_a_link_to_its_folder() {
    let mut desk = Desk::new().await;
    symlink("../outside", desk.top.join("work/link")).unwrap();
    let linked = "ahp-session:/linked";
    desk.session(linked, &["work/link"]).await;
    let uri = desk.uri("work/link");
    desk.watch(json!({"uri": uri})).await;
    desk.alice
        .call("disposeSession", json!({"channel": linked}))
        .await;
    desk.no_watches().await;
    let uri = desk.uri("work/link/secret");
    desk.all_denied(&uri).await;
}

/// The canvases of the desk's chat: title, address.
async fn shown(desk: &mut Desk) -> Vec<(String, Option<String>)> {
    let session = desk.host.dispatcher().session_state(SESSION).unwrap();
    let chat = session.default_chat.unwrap();
    let chat = desk.host.dispatcher().chat_state(&chat).unwrap();
    let mut shown = Vec::new();
    for canvas in chat.canvases.unwrap_or_default() {
        let canvas = desk.host.dispatcher().lock().canvas_state(&canvas.resource);
        let canvas = canvas.unwrap();
        shown.push((canvas.title.unwrap(), canvas.uri));
    }
    shown
}

fn save(desk: &Desk, run: &str, path: &str, declared: &str, text: &str) {
    let folder = desk.top.join("labby/code-mode-artifacts").join(run);
    std::fs::create_dir_all(folder.join(path).parent().unwrap()).unwrap();
    std::fs::write(folder.join(path), text).unwrap();
    let session = SessionId::new("s1");
    let dispatcher = desk.host.dispatcher();
    dispatcher.show_saved(&session, &folder, path, declared, true);
}

#[tokio::test]
async fn a_page_that_code_mode_saved_shows_beside_its_chat() {
    let mut desk = Desk::new().await;
    desk.session("ahp-session:/s2", &["work"]).await;
    save(&desk, "run1", "out/report.html", "text/plain", "one");
    save(&desk, "run1", "data.json", "text/html", "{}");
    save(&desk, "run1", "data", "application/json", "{}");
    save(
        &desk,
        "run2",
        "chart",
        "IMAGE/SVG+XML; charset=utf-8",
        "<svg/>",
    );
    let first = shown(&mut desk).await;
    let titles: Vec<&str> = first.iter().map(|(title, _)| title.as_str()).collect();
    assert_eq!(titles, ["report.html", "chart"]);
    let other = desk.host.dispatcher().session_state("ahp-session:/s2");
    let other = other.unwrap().default_chat.unwrap();
    let other = desk.host.dispatcher().chat_state(&other).unwrap();
    assert_eq!(other.canvases, None);

    // A later run's file at the same path is its next version.
    save(&desk, "run3", "out/report.html", "text/plain", "two");
    let now = shown(&mut desk).await;
    assert_eq!(now.len(), 2);
    let old = first[0].1.clone().unwrap();
    let (page, chart) = (now[0].1.clone().unwrap(), now[1].1.clone().unwrap());
    assert_eq!(
        desk.code("resourceRead", json!({"uri": old})).await,
        ahp::NOT_FOUND
    );
    let read = desk.ok("resourceRead", json!({"uri": page})).await;
    assert_eq!(
        (&read["data"], &read["contentType"]),
        (&json!("two"), &json!("text/html"))
    );
    let read = desk.ok("resourceRead", json!({"uri": chart})).await;
    assert_eq!(read["contentType"], "image/svg+xml");

    // Only at its address, and only for the owner of the session.
    let file = desk.uri("labby/code-mode-artifacts/run3/out/report.html");
    desk.all_denied(&file).await;
    let mut bob = Client::new(&desk.host, "bob");
    bob.initialize("b1").await;
    let params = json!({"channel": "ahp-root://", "uri": page});
    let refused = bob.call("resourceRead", params).await;
    assert_eq!(refused["error"]["code"], ahp::NOT_FOUND, "{refused}");

    // Labby keeps these for a while only.
    std::fs::remove_dir_all(desk.top.join("labby/code-mode-artifacts/run3")).unwrap();
    assert_eq!(
        desk.code("resourceRead", json!({"uri": page})).await,
        ahp::NOT_FOUND
    );
    assert_eq!(shown(&mut desk).await[0], ("report.html".to_owned(), None));
}

#[tokio::test]
async fn saved_files_do_not_crowd_out_what_an_agent_shows() {
    let mut desk = Desk::new().await;
    let dispatcher = desk.host.dispatcher();
    let show = async |number: usize| {
        let path = desk.top.join(format!("work/{number}.md"));
        std::fs::write(&path, "x").unwrap();
        let asked = json!({"arguments": {"path": path, "title": format!("shown {number}")}});
        let answer = crate::host::canvases::show(&dispatcher, SESSION, None, &asked).await;
        assert_eq!(answer["isError"], false, "{answer}");
    };
    show(0).await;
    for number in 0..50 {
        save(&desk, "run", &format!("{number}.md"), "text/plain", "x");
    }
    for number in 1..16 {
        show(number).await;
    }
    let titles = async |desk: &mut Desk| {
        let shown = shown(desk).await.into_iter();
        shown.map(|(title, _)| title).collect::<Vec<_>>()
    };
    let all: Vec<String> = (0..16).map(|number| format!("shown {number}")).collect();
    assert_eq!(titles(&mut desk).await, all);
    save(&desk, "run", "late.md", "text/plain", "x");
    assert_eq!(titles(&mut desk).await, all);

    let mut desk = Desk::new().await;
    for number in 0..50 {
        save(&desk, "run", &format!("{number}.md"), "text/plain", "x");
    }
    let last: Vec<String> = (42..50).map(|number| format!("{number}.md")).collect();
    assert_eq!(titles(&mut desk).await, last);
}

/// What an agent works on goes on showing while it saves other pages.
#[tokio::test]
async fn the_page_that_was_not_saved_for_longest_goes_first() {
    let mut desk = Desk::new().await;
    for name in 0..8 {
        save(&desk, "run1", &format!("{name}.md"), "text/plain", "x");
    }
    save(&desk, "run2", "0.md", "text/plain", "y");
    save(&desk, "run2", "8.md", "text/plain", "x");
    let titles = shown(&mut desk).await.into_iter().map(|(title, _)| title);
    let titles: Vec<String> = titles.collect();
    assert_eq!(titles.len(), 8);
    assert!(titles.contains(&"0.md".to_owned()), "{titles:?}");
    assert!(!titles.contains(&"1.md".to_owned()), "{titles:?}");
}

#[tokio::test]
async fn a_page_saved_over_with_something_else_is_over() {
    let mut desk = Desk::new().await;
    save(&desk, "run1", "report", "text/html", "one");
    let page = shown(&mut desk).await[0].1.clone().unwrap();
    save(&desk, "run2", "report", "application/json", "{}");
    assert_eq!(
        desk.code("resourceRead", json!({"uri": page})).await,
        ahp::NOT_FOUND
    );
    assert_eq!(shown(&mut desk).await, [("report".to_owned(), None)]);
}

async fn shown_in(desk: &mut Desk, chat: &str) -> Vec<String> {
    let chat = desk.host.dispatcher().chat_state(chat).unwrap();
    let mut titles = Vec::new();
    for canvas in chat.canvases.unwrap_or_default() {
        let canvas = desk.host.dispatcher().lock().canvas_state(&canvas.resource);
        titles.push(canvas.unwrap().title.unwrap());
    }
    titles
}

#[tokio::test]
async fn what_a_second_chats_agent_saves_shows_in_that_chat_also_once_moved() {
    let mut desk = Desk::new().await;
    desk.session("ahp-session:/s2", &["work"]).await;
    for session in [SESSION, "ahp-session:/s2"] {
        assert!(wait_ready(&mut desk.alice, session).await);
    }
    let new = json!({"channel": SESSION, "chat": "ahp-chat:/two"});
    let made = desk.alice.call("createChat", new).await;
    assert!(made.get("error").is_none(), "{made}");
    let folder = desk.top.join("labby/code-mode-artifacts/run1");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.html"), "x").unwrap();
    let run = {
        let dispatcher = desk.host.dispatcher();
        let core = dispatcher.lock();
        let mut all = core.sessions.values();
        all.find(|e| e.state.default_chat.as_deref() == Some("ahp-chat:/two"))
            .unwrap()
            .id
            .clone()
    };
    let show = |name: &str| {
        desk.host
            .dispatcher()
            .show_saved(&run, &folder, name, "text/html", true)
    };
    show("a.html");
    let moved = json!({"channel": "ahp-chat:/two",
        "destination": {"kind": "session", "session": "ahp-session:/s2"}});
    let moved = desk.alice.call("moveChat", moved).await;
    assert!(moved.get("error").is_none(), "{moved}");
    desk.host
        .dispatcher()
        .show_saved(&run, &folder, "b.html", "text/html", true);
    assert_eq!(
        shown_in(&mut desk, "ahp-chat:/two").await,
        ["a.html", "b.html"]
    );
    assert_eq!(shown(&mut desk).await.len(), 0);
}

#[tokio::test]
async fn a_saved_file_swapped_for_a_link_opens_nothing_else() {
    let mut desk = Desk::new().await;
    save(&desk, "run1", "a.html", "text/html", "one");
    save(&desk, "run2", "b.html", "text/html", "other run");
    let at = desk.top.join("labby/code-mode-artifacts/run1/a.html");
    std::fs::remove_file(&at).unwrap();
    symlink("../run2/b.html", &at).unwrap();
    let page = shown(&mut desk).await[0].1.clone().unwrap();
    assert_eq!(
        desk.code("resourceRead", json!({"uri": page})).await,
        ahp::NOT_FOUND
    );
}

struct Shelf(mpsc::UnboundedSender<crate::host::MadeArtifact>);

impl crate::host::Keeper for Shelf {
    fn max_bytes(&self) -> u64 {
        10
    }

    fn keep(
        &self,
        made: crate::host::MadeArtifact,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.0.send(made).unwrap();
        Box::pin(std::future::ready(()))
    }
}

#[tokio::test]
async fn a_keeper_gets_each_version_as_it_was_when_shown() {
    let desk = Desk::new().await;
    let (kept, mut made) = mpsc::unbounded_channel();
    desk.host.set_keeper(Arc::new(Shelf(kept)));
    let dispatcher = desk.host.dispatcher();
    let show = async |text: &str| {
        desk.write("work/a.html", text);
        let asked = json!({"arguments": {"path": "a.html", "title": "Plan"}});
        let answer = crate::host::canvases::show(&dispatcher, SESSION, None, &asked).await;
        assert_eq!(answer["isError"], false, "{answer}");
    };
    show("one").await;
    show("two").await;
    // Too large to keep, but shown all the same.
    show("more than ten bytes").await;
    save(&desk, "run1", "out/a.html", "text/html", "three");
    save(&desk, "run1", "data.json", "application/json", "{}");
    save(&desk, "run2", "out/a.html", "text/html", "four");
    // Code Mode can delete a run while its files wait.
    std::fs::remove_dir_all(desk.top.join("labby/code-mode-artifacts/run2")).unwrap();

    let mut all = Vec::new();
    for _ in 0..4 {
        let next = tokio::time::timeout(Duration::from_secs(5), made.recv()).await;
        let mut one = next.unwrap().unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut one.file, &mut text).unwrap();
        assert_eq!(one.size, text.len() as u64);
        all.push((text, one));
    }
    // One that its agent wants no copy of is shown all the same.
    let folder = desk.top.join("labby/code-mode-artifacts/run3");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("b.html"), "five").unwrap();
    let session = SessionId::new("s1");
    let kept = dispatcher.show_saved(&session, &folder, "b.html", "text/html", false);
    assert_eq!(kept, None);
    assert!(made.try_recv().is_err());
    let texts: Vec<&str> = all.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(texts, ["one", "two", "three", "four"]);
    let (first, third) = (&all[0].1, &all[2].1);
    assert_eq!(
        (first.title.as_str(), first.name.as_str()),
        ("Plan", "a.html")
    );
    assert_eq!((first.owner.as_str(), first.agent), ("alice", "claude"));
    assert_eq!(first.session, SESSION);
    let chat = desk.host.dispatcher().session_state(SESSION).unwrap();
    assert_eq!(Some(&first.chat), chat.default_chat.as_ref());
    assert_eq!(first.id, all[1].1.id);
    assert_eq!(third.id, all[3].1.id);
    assert_ne!(first.id, third.id);

    // Its canvas names it the same way.
    let chat = desk.host.dispatcher().chat_state(&first.chat).unwrap();
    let canvases = chat.canvases.unwrap();
    let ids: Vec<String> = (canvases.iter())
        .map(|one| desk.host.dispatcher().lock().canvas_state(&one.resource))
        .map(|state| state.unwrap().instance_id)
        .collect();
    assert_eq!(ids[..2], [first.id.clone(), third.id.clone()]);
    assert_eq!(ids.len(), 3);
}

/// An approval refers to the text of a file change this way.
#[tokio::test]
async fn text_in_its_own_address_reads_as_that_text() {
    let mut desk = Desk::new().await;
    let uri = crate::host::text_uri("one\ntwo é");
    let read = desk.ok("resourceRead", json!({"uri": uri})).await;
    assert_eq!(read["data"], "one\ntwo é");
    assert_eq!(read["encoding"], "utf-8");
    let part = desk
        .ok(
            "resourceRead",
            json!({"uri": uri, "position": 4, "length": 3}),
        )
        .await;
    assert_eq!(part["data"], "two");
    for bad in ["data:text/plain;charset=utf-8;base64,%", "data:,x"] {
        let refused = desk.ask("resourceRead", json!({"uri": bad})).await;
        assert!(refused.get("error").is_some(), "{refused}");
    }
}

#[tokio::test]
async fn file_requests_wait_while_a_client_leaves_large_answers() {
    let limits = Limits {
        outbound_bytes: 25_000,
        ..Limits::default()
    };
    let mut desk = Desk::with(limits).await;
    desk.write("work/a.txt", &"x".repeat(10_000));
    let params = json!({"channel": "ahp-root://", "uri": desk.uri("work/a.txt")});
    for id in 101..=108 {
        desk.alice
            .send(json!({"jsonrpc": "2.0", "id": id, "method": "resourceRead", "params": params}))
            .await;
    }
    let several = async {
        while desk.alice.conn.outbound.len() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), several)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let waiting = desk.alice.conn.outbound.len();
    assert!(waiting <= 4, "{waiting} answers wait");
    for id in 101..=108 {
        desk.alice.wait(|m| m["id"] == id).await;
    }
}

#[tokio::test]
async fn unsubscribing_from_root_keeps_a_watch_awaiting_its_first_subscriber() {
    let mut desk = Desk::new().await;
    let made = desk
        .ok("createResourceWatch", json!({"uri": desk.uri("work")}))
        .await;
    desk.alice
        .send(json!({
            "jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": "ahp-root://"},
        }))
        .await;
    let answer = desk
        .alice
        .call("subscribe", json!({"channel": made["channel"]}))
        .await;
    assert!(answer["result"]["snapshot"].is_object(), "{answer}");
}

#[tokio::test]
async fn a_watch_awaiting_its_first_subscriber_ends_with_an_unsubscribed_creator() {
    let mut desk = Desk::new().await;
    desk.alice
        .send(json!({
            "jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": "ahp-root://"},
        }))
        .await;
    desk.ok("createResourceWatch", json!({"uri": desk.uri("work")}))
        .await;
    let gone = Client::new(&desk.host, "alice");
    drop(std::mem::replace(&mut desk.alice, gone));
    desk.no_watches().await;
}
