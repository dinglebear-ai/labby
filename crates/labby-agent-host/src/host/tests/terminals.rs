//! Terminals: a client's own shell, out of everybody else's reach, that leaves
//! nothing behind and cannot flood the host. These run real shells.

use std::time::Instant;

use super::*;

mod startup;

const T1: &str = "ahp-terminal:/t1";

fn by_client(id: &str) -> Value {
    json!({"kind": "client", "clientId": id})
}

fn by_chat(session: &str, chat: &str) -> Value {
    json!({"kind": "session", "session": session, "chat": chat})
}

fn input(keys: &str) -> Value {
    json!({"type": "terminal/input", "data": keys})
}

async fn open(client: &mut Client, uri: &str, claim: Value) {
    let params = json!({"channel": uri, "claim": claim, "cwd": "file:///tmp"});
    let answer = client.call("createTerminal", params).await;
    assert_eq!(answer["result"], Value::Null, "{answer}");
    assert!(answer.get("error").is_none(), "{answer}");
    let snapshot = client.call("subscribe", json!({"channel": uri})).await;
    assert!(snapshot.get("error").is_none(), "{snapshot}");
}

/// A client of `owner` with terminal [`T1`] open.
async fn with_terminal(host: &TestHost, owner: &str) -> Client {
    let mut client = Client::new(host, owner);
    client.initialize("c1").await;
    open(&mut client, T1, by_client("c1")).await;
    client
}

fn output(client: &Client, uri: &str) -> String {
    client
        .seen
        .iter()
        .filter(|m| action_of(m, "terminal/data") && m["params"]["channel"] == uri)
        .filter_map(|m| m["params"]["action"]["data"].as_str())
        .collect()
}

/// Read until the terminal has shown `text`.
async fn shows(client: &mut Client, uri: &str, text: &str) -> String {
    let start = Instant::now();
    loop {
        let shown = output(client, uri);
        if shown.contains(text) {
            return shown;
        }
        // Other output can go on without end.
        assert!(start.elapsed() < Duration::from_secs(60), "no {text:?}");
        client.next().await;
    }
}

async fn refused(client: &mut Client, seq: i64) -> String {
    let refusal = client
        .wait(|m| {
            m["params"]["origin"]["clientSeq"] == seq && m["params"]["rejectionReason"].is_string()
        })
        .await;
    refusal["params"]["rejectionReason"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The number that the terminal prints as `<name>=<number>.`.
async fn number(client: &mut Client, uri: &str, name: &str) -> i32 {
    loop {
        let shown = output(client, uri);
        let found = shown
            .match_indices(&format!("{name}="))
            .find_map(|(at, _)| {
                let (number, _) = shown[at + name.len() + 1..].split_once('.')?;
                number.parse().ok()
            });
        if let Some(number) = found {
            return number;
        }
        client.next().await;
    }
}

fn runs(pid: i32) -> bool {
    let listed = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&listed.stdout).trim().to_owned();
    !state.is_empty() && !state.starts_with('Z')
}

async fn stops(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while runs(pid) {
        assert!(Instant::now() < deadline, "process {pid} still runs");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Start a job that ignores a hangup, and return the shell and the job.
async fn stubborn_job(client: &mut Client, uri: &str, seq: i64) -> (i32, i32) {
    let start = "(trap '' HUP TERM; exec sleep 300) & echo \"job=$!.\" \"shell=$$.\"\r";
    client.dispatch(uri, seq, input(start)).await;
    let job = number(client, uri, "job").await;
    let shell = number(client, uri, "shell").await;
    assert!(runs(job) && runs(shell));
    (shell, job)
}

#[tokio::test]
async fn a_client_runs_a_shell_until_it_exits() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let listed = alice.wait(|m| action_of(m, "root/terminalsChanged")).await;
    let listed = &listed["params"]["action"]["terminals"];
    assert_eq!(listed[0]["resource"], T1);
    assert_eq!(listed[0]["claim"], by_client("c1"));

    alice
        .dispatch(T1, 1, input("echo \"in $(pwd -P)\"; stty size\r"))
        .await;
    let shown = shows(&mut alice, T1, "24 80").await;
    assert!(shown.contains("in /tmp") || shown.contains("in /private/tmp"));

    let resize = json!({"type": "terminal/resized", "cols": 132, "rows": 43});
    alice.dispatch(T1, 2, resize).await;
    alice.dispatch(T1, 3, input("stty size\r")).await;
    shows(&mut alice, T1, "43 132").await;

    alice.dispatch(T1, 4, input("echo last; exit 7\r")).await;
    let exited = alice.wait(|m| action_of(m, "terminal/exited")).await;
    assert_eq!(exited["params"]["action"]["exitCode"], 7);
    assert!(output(&alice, T1).contains("last\r\n"));
    // What it showed stays until it is closed, and it takes nothing more.
    alice.dispatch(T1, 5, input("echo more\r")).await;
    assert!(refused(&mut alice, 5).await.contains("exited"));
    let snapshot = alice.call("subscribe", json!({"channel": T1})).await;
    let state = &snapshot["result"]["snapshot"]["state"];
    assert_eq!(state["lifecycle"]["exitCode"], 7, "{state}");
    assert_eq!(state["cols"], 132);
    let kept = state["content"][0]["value"].as_str().unwrap();
    assert!(kept.contains("43 132") && kept.contains("last\r\n"));

    let closed = alice.call("disposeTerminal", json!({"channel": T1})).await;
    assert!(closed.get("error").is_none(), "{closed}");
    alice
        .wait(|m| {
            action_of(m, "root/terminalsChanged") && m["params"]["action"]["terminals"] == json!([])
        })
        .await;
    let again = alice.call("disposeTerminal", json!({"channel": T1})).await;
    assert_eq!(again["error"]["code"], -32008, "{again}");
}

#[tokio::test]
async fn nobody_else_reaches_a_terminal() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let mut bob = Client::new(&host, "bob");
    // The same client id is another client under another owner.
    let hello = bob.initialize("c1").await;
    let root = &hello["result"]["snapshots"][0]["state"];
    assert!(root.get("terminals").is_none(), "{root}");
    for method in ["subscribe", "disposeTerminal"] {
        let answer = bob.call(method, json!({"channel": T1})).await;
        assert!(answer.get("error").is_some(), "{method}: {answer}");
    }
    // An action on a channel that is not the client's own gets no answer.
    bob.dispatch(T1, 1, input("echo bob was here\r")).await;
    // Bob's reconnect cannot bring it in either.
    let back = bob
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": 0,
                "subscriptions": ["ahp-root://", T1]}),
        )
        .await;
    assert!(!back.to_string().contains("Terminal"), "{back}");

    alice.dispatch(T1, 1, input("echo do''ne\r")).await;
    let shown = shows(&mut alice, T1, "done").await;
    assert!(!shown.contains("bob"), "{shown}");
    bob.call("ping", json!({"channel": "ahp-root://"})).await;
    assert!(
        !bob.seen
            .iter()
            .any(|m| action_of(m, "root/terminalsChanged") || action_of(m, "terminal/data"))
    );
}

#[tokio::test]
async fn a_claim_names_the_owners_own() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c2").await;
    let claims = [
        by_client("c1"),
        by_chat("ahp-session:/s1", &chat),
        by_chat("ahp-session:/none", &chat),
    ];
    for claim in claims {
        let params = json!({"channel": T1, "claim": claim, "cwd": "file:///tmp"});
        let answer = bob.call("createTerminal", params).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
    }

    // One client holds it until it lets go or leaves.
    open(&mut alice, T1, by_client("c1")).await;
    let mut other = Client::new(&host, "alice");
    other.initialize("c3").await;
    other.call("subscribe", json!({"channel": T1})).await;
    let take = json!({"type": "terminal/claimed", "claim": by_client("c3")});
    other.dispatch(T1, 1, take.clone()).await;
    assert!(refused(&mut other, 1).await.contains("another client"));
    let give = json!({"type": "terminal/claimed", "claim": by_client("c2")});
    alice.dispatch(T1, 1, give).await;
    assert!(refused(&mut alice, 1).await.contains("no client"));
    drop(alice);
    // The host notices in a moment.
    for seq in 2.. {
        assert!(seq < 100, "the terminal stays held");
        other.dispatch(T1, seq, take.clone()).await;
        let answer = other
            .wait(|m| m["params"]["origin"]["clientSeq"] == seq)
            .await;
        if answer["params"]["rejectionReason"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    other
        .wait(|m| {
            action_of(m, "root/terminalsChanged")
                && m["params"]["action"]["terminals"][0]["claim"]["clientId"] == "c3"
        })
        .await;
}

#[tokio::test]
async fn bad_requests_open_nothing() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let bad = [
        json!({"channel": "ahp-chat:/x"}),
        json!({"channel": "ahp-terminal:/"}),
        json!({"cwd": "file:///no/such/folder"}),
        json!({"cwd": "file:///etc/passwd"}),
        json!({"cwd": "https://example.com/tmp"}),
        json!({"cols": 0}),
        json!({"rows": 1_000_000}),
        json!({"claim": {"kind": "robot"}}),
        json!({"name": "x".repeat(5000)}),
    ];
    for change in bad {
        let mut params = json!({"channel": T1, "claim": by_client("c1"), "cwd": "file:///tmp"});
        for (key, value) in change.as_object().unwrap() {
            params[key] = value.clone();
        }
        let answer = alice.call("createTerminal", params).await;
        assert_eq!(answer["error"]["code"], -32602, "{change}: {answer}");
    }
    open(&mut alice, T1, by_client("c1")).await;
    let params = json!({"channel": T1, "claim": by_client("c1"), "cwd": "file:///tmp"});
    let again = alice.call("createTerminal", params.clone()).await;
    assert!(
        again["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    let resize = json!({"type": "terminal/resized", "cols": 0, "rows": 5});
    alice.dispatch(T1, 1, resize).await;
    assert!(refused(&mut alice, 1).await.contains("cols and rows"));
    let forged = json!({"type": "terminal/data", "data": "fake"});
    alice.dispatch(T1, 2, forged).await;
    assert!(
        refused(&mut alice, 2)
            .await
            .contains("not client-dispatchable")
    );

    let title = json!({"type": "terminal/titleChanged", "title": "x".repeat(5000)});
    alice.dispatch(T1, 3, title).await;
    assert!(refused(&mut alice, 3).await.contains("title"));

    // The number of terminals is bounded, whatever their state.
    for n in 2..=16 {
        open(&mut alice, &format!("ahp-terminal:/n{n}"), by_client("c1")).await;
    }
    let mut params = params;
    params["channel"] = json!("ahp-terminal:/n17");
    let full = alice.call("createTerminal", params).await;
    assert!(
        full["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the limit"),
        "{full}"
    );
}

#[tokio::test]
async fn a_shell_gets_none_of_labbys_environment() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    // Cargo's variables stand for what Labby is started with.
    assert!(std::env::vars().any(|(name, _)| name.starts_with("CARGO")));
    alice
        .dispatch(T1, 1, input("env | sort; echo do''ne\r"))
        .await;
    let shown = shows(&mut alice, T1, "done").await;
    assert!(shown.contains("TERM=xterm-256color"), "{shown}");
    assert!(!shown.contains("CARGO_MANIFEST_DIR"), "{shown}");
}

#[tokio::test]
async fn closing_a_terminal_stops_all_it_started() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let (shell, job) = stubborn_job(&mut alice, T1, 1).await;
    alice.call("disposeTerminal", json!({"channel": T1})).await;
    stops(shell).await;
    stops(job).await;

    // So does the shell's own exit, and what it left does not hold it up.
    let t2 = "ahp-terminal:/t2";
    open(&mut alice, t2, by_client("c1")).await;
    let (shell, job) = stubborn_job(&mut alice, t2, 2).await;
    // Twice: some shells first warn of the job.
    alice.dispatch(t2, 3, input("exit\rexit\r")).await;
    alice.wait(|m| action_of(m, "terminal/exited")).await;
    stops(shell).await;
    stops(job).await;
}

/// A name cut in the middle of a character hides no process.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_program_with_an_odd_name_is_stopped_too() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("длинноеимя");
    std::fs::copy("/bin/sleep", &program).unwrap();
    let start = format!(
        "nohup '{}' 300 >/dev/null 2>&1 & echo \"job=$!.\"\r",
        program.display()
    );
    alice.dispatch(T1, 1, input(&start)).await;
    let job = number(&mut alice, T1, "job").await;
    while std::fs::read(format!("/proc/{job}/comm"))
        .unwrap()
        .is_ascii()
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    alice.call("disposeTerminal", json!({"channel": T1})).await;
    stops(job).await;
}

#[tokio::test]
async fn the_last_output_is_never_lost() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    for n in 1..=30 {
        let uri = format!("ahp-terminal:/n{n}");
        open(&mut alice, &uri, by_client("c1")).await;
        alice
            .dispatch(&uri, n, input("exec printf re''sult\r"))
            .await;
        alice
            .wait(|m| action_of(m, "terminal/exited") && m["params"]["channel"] == uri)
            .await;
        let shown = output(&alice, &uri);
        assert!(shown.contains("result"), "{n}: {shown:?}");
        alice.call("disposeTerminal", json!({"channel": uri})).await;
    }
}

#[tokio::test]
async fn a_chats_terminals_end_with_it() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    open(&mut alice, T1, by_chat("ahp-session:/s1", &chat)).await;
    let own = "ahp-terminal:/own";
    open(&mut alice, own, by_client("c1")).await;
    let (shell, job) = stubborn_job(&mut alice, T1, 1).await;
    let gone = alice
        .call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    assert!(gone.get("error").is_none(), "{gone}");
    stops(shell).await;
    stops(job).await;
    let gone = alice.call("subscribe", json!({"channel": T1})).await;
    assert!(gone.get("error").is_some());
    alice.dispatch(own, 2, input("echo st''ill\r")).await;
    shows(&mut alice, own, "still").await;
}

#[tokio::test]
async fn shutdown_waits_until_every_shell_has_stopped() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let (shell, job) = stubborn_job(&mut alice, T1, 1).await;
    host.dispatcher().close_terminals().await;
    assert!(!runs(shell) && !runs(job));
    let params = json!({"channel": T1, "claim": by_client("c1"), "cwd": "file:///tmp"});
    let late = alice.call("createTerminal", params).await;
    assert!(
        late["error"]["message"]
            .as_str()
            .unwrap()
            .contains("shutting down"),
        "{late}"
    );
    // A second call has nothing to wait for.
    host.dispatcher().close_terminals().await;
}

#[tokio::test]
async fn a_terminal_nobody_watches_is_closed_in_time() {
    let limits = Limits {
        // An agent's idle time says nothing of a terminal.
        idle_timeout: Duration::ZERO,
        terminal_timeout: Duration::from_secs(2),
        reap_interval: Duration::from_millis(100),
        ..Limits::default()
    };
    let (host, ..) = host(limits);
    let _reaper = host.run_reaper();
    let mut alice = with_terminal(&host, "alice").await;
    let (shell, job) = stubborn_job(&mut alice, T1, 1).await;
    // Watched, it stays.
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(runs(shell));
    // Disconnected for a moment, it stays too.
    drop(alice);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(runs(shell));
    stops(shell).await;
    stops(job).await;
}

#[tokio::test]
async fn what_is_typed_is_told_to_nobody_else() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let mut other = Client::new(&host, "alice");
    other.initialize("c2").await;
    other.call("subscribe", json!({"channel": T1})).await;
    alice
        .dispatch(T1, 1, input("stty -echo; echo re''ady\r"))
        .await;
    shows(&mut alice, T1, "ready").await;
    alice
        .dispatch(T1, 2, input("echo as''k; read secret\r"))
        .await;
    // Typed any sooner, a shell that edits its line could take it instead.
    shows(&mut alice, T1, "ask").await;
    alice.dispatch(T1, 3, input("hunter2\r")).await;
    // The sender hears that it was taken.
    alice
        .wait(|m| action_of(m, "terminal/input") && m["params"]["origin"]["clientSeq"] == 3)
        .await;
    alice
        .dispatch(T1, 4, input("echo ${#secret} do''ne\r"))
        .await;
    shows(&mut alice, T1, "7 done").await;
    shows(&mut other, T1, "7 done").await;
    assert!(!other.seen.iter().any(|m| m.to_string().contains("hunter2")));
    let snapshot = other.call("subscribe", json!({"channel": T1})).await;
    assert!(!snapshot.to_string().contains("hunter2"));
}

#[tokio::test]
async fn input_nobody_reads_is_bounded() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    alice
        .dispatch(T1, 1, input("stty raw -echo; echo re''ady; sleep 300\r"))
        .await;
    shows(&mut alice, T1, "ready").await;
    let much = "x".repeat(400 * 1024);
    for seq in 2..=4 {
        alice.dispatch(T1, seq, input(&much)).await;
    }
    assert!(refused(&mut alice, 4).await.contains("not reading"));
}

#[tokio::test]
async fn ctrl_c_stops_a_program() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    // The program says it: between two, a shell can lose what is typed next.
    alice
        .dispatch(T1, 1, input("sh -c 'echo sta\"\"rted; exec sleep 60'\r"))
        .await;
    shows(&mut alice, T1, "started\r\n").await;
    alice.dispatch(T1, 2, input("\u{3}")).await;
    alice.dispatch(T1, 3, input("echo do''ne\r")).await;
    shows(&mut alice, T1, "done\r\n").await;
}

/// `nohup`, and a script that starts Labby in the background, have it ignore
/// signals, and what it starts inherits that.
#[cfg(target_os = "linux")]
#[test]
fn ctrl_c_stops_a_program_when_labby_ignores_it() {
    let ran = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "trap '' HUP INT QUIT TSTP; exec \"$0\" --exact \"$1\"",
        ])
        .arg(std::env::current_exe().unwrap())
        .arg("host::tests::terminals::ctrl_c_stops_a_program")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
}

/// A client that stops reading holds up a terminal's output for a while, but
/// neither is it cut off nor are others' chats lost from the replay ring.
#[tokio::test]
async fn a_flood_waits_for_a_slow_client() {
    let limits = Limits {
        replay_actions: 64,
        ..Limits::default()
    };
    let (host, ..) = host(limits);
    let mut bob = Client::new(&host, "bob");
    bob.initialize("b").await;
    let chat = ready_session(&mut bob, "ahp-session:/s1").await;
    bob.call("subscribe", json!({"channel": chat})).await;
    let seen = bob.call("subscribe", json!({"channel": chat})).await;
    let seen = seen["result"]["snapshot"]["fromSeq"].as_i64().unwrap();
    bob.dispatch(&chat, 1, turn("t1")).await;
    bob.wait(|m| action_of(m, "chat/turnComplete")).await;
    drop(bob);

    let mut alice = with_terminal(&host, "alice").await;
    alice.dispatch(T1, 1, input("yes flood\r")).await;
    shows(&mut alice, T1, "flood\r\nflood").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let waiting = alice.conn.outbound.len();
    assert!(waiting <= 40, "{waiting} messages wait");
    // Still connected, and the terminal still listens.
    alice.dispatch(T1, 2, input("\u{3}")).await;
    alice.dispatch(T1, 3, input("echo do''ne\r")).await;
    shows(&mut alice, T1, "done\r\n").await;
    let snapshot = alice.call("subscribe", json!({"channel": T1})).await;
    let kept = snapshot["result"]["snapshot"]["state"]["content"][0]["value"]
        .as_str()
        .unwrap()
        .len();
    assert!(kept <= 512 * 1024, "{kept} bytes kept");

    let mut bob = Client::new(&host, "bob");
    let back = bob
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "b", "lastSeenServerSeq": seen,
                "subscriptions": [chat]}),
        )
        .await;
    assert_eq!(back["result"]["type"], "replay", "{back}");
    assert!(back.to_string().contains("chat/turnComplete"));
}

#[tokio::test]
async fn a_reconnect_brings_back_what_was_missed() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    alice
        .dispatch(T1, 1, input("sleep 1; echo la''ter\r"))
        .await;
    alice.wait(|m| action_of(m, "terminal/input")).await;
    let seen = alice
        .seen
        .iter()
        .filter_map(|m| m["params"]["serverSeq"].as_i64())
        .max()
        .unwrap();
    let mut other = Client::new(&host, "alice");
    other.initialize("c2").await;
    other.call("subscribe", json!({"channel": T1})).await;
    drop(alice);
    shows(&mut other, T1, "later").await;
    let mut alice = Client::new(&host, "alice");
    let back = alice
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": seen,
                "subscriptions": ["ahp-root://", T1]}),
        )
        .await;
    assert_eq!(back["result"]["type"], "snapshot", "{back}");
    let snapshots = back["result"]["snapshots"].as_array().unwrap();
    let of = |uri: &str| snapshots.iter().find(|s| s["resource"] == uri).unwrap();
    assert_eq!(of("ahp-root://")["state"]["terminals"][0]["resource"], T1);
    let kept = of(T1)["state"]["content"][0]["value"].as_str().unwrap();
    assert!(kept.contains("later"), "{kept}");
    // It is live again.
    alice.dispatch(T1, 2, input("echo ba''ck\r")).await;
    shows(&mut alice, T1, "back").await;
}

/// A session's other chats hold terminals like its first, also after they moved.
#[tokio::test]
async fn a_terminal_goes_where_its_chat_goes() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let (s1, s2, two) = ("ahp-session:/s1", "ahp-session:/s2", "ahp-chat:/two");
    ready_session(&mut alice, s1).await;
    ready_session(&mut alice, s2).await;
    let added = alice
        .call("createChat", json!({"channel": s1, "chat": two}))
        .await;
    assert!(added.get("error").is_none(), "{added}");
    open(&mut alice, T1, by_chat(s1, two)).await;
    let to = json!({"kind": "session", "session": s2});
    let moved = alice
        .call("moveChat", json!({"channel": two, "destination": to}))
        .await;
    assert!(moved.get("error").is_none(), "{moved}");
    let claimed = alice.wait(|m| action_of(m, "terminal/claimed")).await;
    assert_eq!(claimed["params"]["action"]["claim"], by_chat(s2, two));
    alice.call("disposeSession", json!({"channel": s1})).await;
    alice.dispatch(T1, 1, input("echo sti''ll\r")).await;
    shows(&mut alice, T1, "still").await;
    alice.call("disposeChat", json!({"channel": two})).await;
    let gone = alice.call("subscribe", json!({"channel": T1})).await;
    assert!(gone.get("error").is_some(), "{gone}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_terminal_is_stopped_before_labby_when_memory_runs_out() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let own = std::fs::read_to_string("/proc/self/oom_score_adj").unwrap();
    let more = (own.trim().parse::<i32>().unwrap() + 500).min(1000);
    let ask = input("echo score=$(cat /proc/self/oom_score_adj)\r");
    alice.dispatch(T1, 1, ask).await;
    shows(&mut alice, T1, &format!("score={more}")).await;
}

#[tokio::test]
async fn terminal_update_admission_refuses_new_shell_and_holds_existing_shell_until_cleanup() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Count(Arc<AtomicUsize>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let (host, ..) = host(Limits::default());
    let paused = Arc::new(AtomicBool::new(true));
    let active = Arc::new(AtomicUsize::new(0));
    let admit = {
        let paused = paused.clone();
        let active = active.clone();
        Arc::new(move || {
            if paused.load(Ordering::SeqCst) {
                return None;
            }
            active.fetch_add(1, Ordering::SeqCst);
            Some(crate::host::UpdateLease::new(Count(active.clone())))
        })
    };
    host.set_update_admission(admit, Arc::new(|| Some(crate::host::UpdateLease::new(()))));
    let mut client = Client::new(&host, "alice");
    client.initialize("c1").await;
    let result = client
        .call(
            "createTerminal",
            json!({"channel":T1,"claim":by_client("c1"),"cwd":"file:///tmp"}),
        )
        .await;
    assert!(result.get("error").is_some(), "{result}");
    assert_eq!(active.load(Ordering::SeqCst), 0);
    paused.store(false, Ordering::SeqCst);
    open(&mut client, T1, by_client("c1")).await;
    assert_eq!(active.load(Ordering::SeqCst), 1);
    paused.store(true, Ordering::SeqCst);
    client.call("disposeTerminal", json!({"channel": T1})).await;
    host.dispatcher().close_terminals().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while active.load(Ordering::SeqCst) != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

/// A person whose shell is `name` with these startup files, at their own Labby.
struct Person {
    host: TestHost,
    client: Client,
    home: tempfile::TempDir,
    labby: tempfile::TempDir,
    /// The state of [`T1`] when it was subscribed to.
    first: Value,
}

impl Person {
    /// `None` when this machine has no such shell, which CI must have.
    async fn new(name: &str, files: &[(&str, &str)]) -> Option<Self> {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let mut folders: Vec<_> = std::env::split_paths(&paths).collect();
        folders.extend(["/bin".into(), "/usr/bin".into()]);
        let mut programs = folders.into_iter().map(|folder| folder.join(name));
        let apples = |program: &std::path::Path| {
            cfg!(target_os = "macos") && program == std::path::Path::new("/bin/bash")
        };
        let Some(program) = programs.find(|program| program.is_file() && !apples(program)) else {
            // A test run that others rely on must not leave these out.
            let excused = std::env::var_os("CI").is_none() || cfg!(target_os = "macos");
            assert!(excused, "these tests need {name}");
            eprintln!("skipped: no {name} here");
            return None;
        };
        let home = tempfile::tempdir().unwrap();
        for (file, text) in files {
            std::fs::write(home.path().join(file), text).unwrap();
        }
        let labby = tempfile::tempdir().unwrap();
        let (host, ..) = host(Limits::default());
        host.set_private_folder(labby.path().to_owned());
        host.dispatcher().lock().login = crate::host::terminal::Login {
            program,
            home: Some(home.path().into()),
        };
        let mut client = Client::new(&host, "alice");
        client.patience = Duration::from_secs(20);
        client.initialize("c1").await;
        let params = json!({"channel": T1, "claim": by_client("c1"), "cwd": "file:///tmp"});
        client.call("createTerminal", params).await;
        let first = client.call("subscribe", json!({"channel": T1})).await;
        let first = first["result"]["snapshot"].clone();
        let mut person = Self {
            host,
            client,
            home,
            labby,
            first,
        };
        if person.first["state"]["supportsCommandDetection"] != true {
            let detects = |m: &Value| action_of(m, "terminal/commandDetectionAvailable");
            person.client.wait(detects).await;
        }
        Some(person)
    }

    /// Run a line at the prompt. Returns the actions from its start to its end.
    async fn run(&mut self, line: &str) -> Vec<Value> {
        let at = self.client.seen.len();
        self.client
            .dispatch(T1, i64::try_from(at).unwrap(), input(&format!("{line}\r")))
            .await;
        loop {
            let message = self.client.next().await;
            if action_of(&message, "terminal/commandFinished") {
                break;
            }
        }
        let sent = self.client.seen[at..].iter();
        let sent = sent.filter(|m| m["method"] == "action" && m["params"]["channel"] == T1);
        let sent = sent.map(|m| m["params"]["action"].clone());
        sent.skip_while(|action| action["type"] != "terminal/commandExecuted")
            .collect()
    }

    /// Fails unless a client that applied what it was sent holds what a new one
    /// is given.
    async fn in_step(&mut self) -> Value {
        let now = self.client.call("subscribe", json!({"channel": T1})).await;
        let now = &now["result"]["snapshot"];
        let mut state = serde_json::from_value(self.first["state"].clone()).unwrap();
        for sent in &self.client.seen {
            let sent = &sent["params"];
            if sent["channel"] == T1
                && sent["serverSeq"].as_u64() > self.first["fromSeq"].as_u64()
                && sent["rejectionReason"].is_null()
            {
                let action = serde_json::from_value(sent["action"].clone()).unwrap();
                ahp::reducers::apply_action_to_terminal(&mut state, &action);
            }
        }
        assert_eq!(serde_json::to_value(state).unwrap(), now["state"]);
        now["state"].clone()
    }
}

/// What a run of [`Person::run`] printed.
fn printed(run: &[Value]) -> String {
    let data = run
        .iter()
        .filter(|action| action["type"] == "terminal/data");
    data.filter_map(|action| action["data"].as_str()).collect()
}

const BASH_FILES: &[(&str, &str)] = &[
    (".bash_profile", "FROM=profile\n. ~/.bashrc\n"),
    (
        ".bashrc",
        "PS1='P($?)> '\nHISTCONTROL=ignoreboth\nPROMPT_COMMAND='seen=$?'\nset -u\nalias ls=nothing\n",
    ),
    (".bash_logout", "echo bye\n"),
];
const ZSH_FILES: &[(&str, &str)] = &[
    (".zshenv", "FROM=env\nsetopt ksh_arrays sh_word_split\n"),
    (".zprofile", "FROM=$FROM-profile\n"),
    (
        ".zshrc",
        "PS1='P(%?)> '\nHISTFILE=~/.history SAVEHIST=50 HISTSIZE=50\nsetopt no_unset\nprecmd() { seen=$? }\npreexec_functions=(mine more)\nmine() { asked=$1 }\nmore() { asked=$asked+$1 }\nprecmd_functions+=(last)\nlast() { after=$? }\n",
    ),
    (".zlogin", "FROM=$FROM-login\n"),
    (".zlogout", "echo bye\n"),
];

#[tokio::test]
async fn a_shell_tells_of_its_commands_and_folders() {
    for (name, files) in [
        ("bash", BASH_FILES),
        ("zsh", ZSH_FILES),
        ("zsh", &[(".zshrc", "")]),
    ] {
        let Some(mut alice) = Person::new(name, files).await else {
            continue;
        };
        let line = r"sh -c 'echo out\\; exit 3'";
        let run = alice.run(line).await;
        assert_eq!(run[0]["commandLine"], line, "{name}");
        assert_eq!(printed(&run), "out\\\r\n", "{name}");
        let end = run.last().unwrap();
        assert_eq!(end["exitCode"], 3, "{name}: {end}");
        assert_eq!(end["commandId"], run[0]["commandId"]);
        assert!(end["durationMs"].is_u64(), "{end}");

        let folders = tempfile::tempdir().unwrap();
        let odd = folders.path().canonicalize().unwrap().join("a;b \\ü");
        std::fs::create_dir(&odd).unwrap();
        let run = alice.run(&format!("cd '{}'", odd.display())).await;
        assert_eq!(run.last().unwrap()["exitCode"], 0);
        let uri = crate::host::dispatchable::file_uri(&odd);
        alice
            .client
            .wait(|m| action_of(m, "terminal/cwdChanged") && m["params"]["action"]["cwd"] == uri)
            .await;
        // An empty line is no command.
        alice.client.dispatch(T1, 900, input("\r")).await;
        let run = alice.run("cat <<X\ra\rX").await;
        assert_eq!(printed(&run), "a\r\n", "{name}");

        let state = alice.in_step().await;
        assert_eq!(state["cwd"], uri);
        assert_eq!(state["supportsCommandDetection"], true);
        let content = state["content"].as_array().unwrap();
        let commands: Vec<&Value> = content.iter().filter(|p| p["type"] == "command").collect();
        assert_eq!(commands.len(), 3, "{name}: {commands:?}");
        assert_eq!(commands[0]["output"], "out\\\r\n");
        assert!(commands.iter().all(|command| command["isComplete"] == true));
        for hidden in ["633;", "LABBY", "_labby"] {
            assert!(!state.to_string().contains(hidden), "{hidden}: {state}");
        }

        // The shell goes with its last command, and says no more of it.
        let run = alice.run("exit 7").await;
        assert!(run.last().unwrap().get("exitCode").is_none(), "{run:?}");
        let exited = alice.client.wait(|m| action_of(m, "terminal/exited")).await;
        assert_eq!(exited["params"]["action"]["exitCode"], 7);
        alice.in_step().await;
    }
}

/// The shell is the one the person has, but for what it tells.
#[tokio::test]
async fn a_shell_stays_the_persons_own() {
    for (name, files, from, status, history) in [
        ("bash", BASH_FILES, "profile", "P(1)> ", ".bash_history"),
        ("zsh", ZSH_FILES, "env-profile-login", "P(1)> ", ".history"),
    ] {
        let Some(mut alice) = Person::new(name, files).await else {
            continue;
        };
        let own = alice.home.path().to_owned();
        let run = alice.run("echo \"$FROM.\"").await;
        assert_eq!(printed(&run), format!("{from}.\r\n"));
        alice.run("false").await;
        shows(&mut alice.client, T1, status).await;
        let run = alice.run("echo \"$?.$seen.\"").await;
        assert_eq!(printed(&run), "1.1.\r\n", "{name}");
        if name == "zsh" {
            let run = alice.run("echo \"$asked.$after\"").await;
            let line = "echo \"$asked.$after\"";
            assert_eq!(printed(&run), format!("{line}+{line}.0\r\n"));
        }
        // Neither the shell nor what it starts has anything left of it.
        let run = alice.run("env; echo \"$HOME.\"").await;
        for left in ["LABBY", "ENV=/", "ZDOTDIR", "POSIXLY", "HISTFILE"] {
            assert!(!printed(&run).contains(left), "{name}, {left}: {run:?}");
        }
        let login = if name == "bash" {
            "shopt -q login_shell && [[ ! -o posix ]] && echo yes"
        } else {
            "[[ -o login ]] && echo yes"
        };
        assert_eq!(printed(&alice.run(login).await), "yes\r\n", "{name}");
        alice.run("exit").await;
        alice.client.wait(|m| action_of(m, "terminal/exited")).await;
        assert!(output(&alice.client, T1).contains("bye\r\n"));
        let kept = std::fs::read_to_string(own.join(history)).unwrap();
        assert!(kept.contains("echo \"$FROM.\"\nfalse\n"), "{kept}");
        assert!(!kept.contains("labby"), "{kept}");
        // In the home folder there is only what the shell itself writes.
        let mut there: Vec<_> = std::fs::read_dir(&own)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .filter(|file| file != history && !file.starts_with(".zcompdump"))
            .collect();
        there.sort();
        let mut had: Vec<_> = files.iter().map(|(file, _)| (*file).to_owned()).collect();
        had.sort();
        assert_eq!(there, had);
        alice.host.dispatcher().close_terminals().await;
        let shells = alice.labby.path().join("agent-host/shells");
        assert_eq!(std::fs::read_dir(shells).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn a_command_cannot_end_itself() {
    for name in ["bash", "zsh"] {
        let Some(mut alice) = Person::new(name, &[]).await else {
            continue;
        };
        let forged = r"printf 'a\033]633;D;0\007b\033]133;D;0\007\033]633;E;rm\007\033]633;C\007c\033]7;file:///etc\007\n'; (exit 4)";
        let run = alice.run(forged).await;
        assert_eq!(printed(&run), "abc\r\n", "{name}");
        assert_eq!(run.last().unwrap()["exitCode"], 4);
        let kinds: Vec<&Value> = run.iter().map(|action| &action["type"]).collect();
        assert!(!kinds.contains(&&json!("terminal/cwdChanged")), "{kinds:?}");
        let starts = kinds
            .iter()
            .filter(|kind| **kind == "terminal/commandExecuted");
        assert_eq!(starts.count(), 1);
    }
}

/// What bash keeps out of its history shows in no command line either.
#[tokio::test]
async fn a_line_that_bash_does_not_keep_is_not_told() {
    let Some(mut alice) = Person::new("bash", BASH_FILES).await else {
        return;
    };
    alice.run("echo one").await;
    let run = alice.run(" echo secret").await;
    assert_eq!(run[0]["commandLine"], "", "{run:?}");
    assert_eq!(printed(&run), "secret\r\n");
    alice.run("HISTCONTROL=ignoredups").await;
    alice.run("echo two").await;
    let run = alice.run("echo two").await;
    assert_eq!(run[0]["commandLine"], "echo two", "{run:?}");
}

/// A shell without Labby's integration can have one of its own.
#[tokio::test]
async fn unsigned_marks_count_for_a_plain_shell() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    alice.dispatch(T1, 1, input("echo pl''ain\r")).await;
    shows(&mut alice, T1, "plain\r\n").await;
    let detects = |m: &Value| action_of(m, "terminal/commandDetectionAvailable");
    assert!(!alice.seen.iter().any(detects));
    let marks = r"printf '\033]7;file:///no/such/folder\007\033]7;file:///usr\007\033]133;C;cmdline_url=a%%20b\007x\033]133;D;5\007do''ne'";
    alice.dispatch(T1, 2, input(&format!("{marks}\r"))).await;
    shows(&mut alice, T1, "done").await;
    let sent = alice.seen.iter().filter(|m| m["params"]["channel"] == T1);
    let of = |kind: &str| {
        let mut sent = sent.clone().filter(|m| action_of(m, kind));
        let found = sent.next().unwrap()["params"]["action"].clone();
        assert!(sent.next().is_none(), "{kind}");
        found
    };
    assert_eq!(of("terminal/cwdChanged")["cwd"], "file:///usr");
    assert_eq!(of("terminal/commandExecuted")["commandLine"], "a b");
    assert_eq!(of("terminal/commandFinished")["exitCode"], 5);
}

/// A look at a folder that fails says nothing of the next one.
#[tokio::test]
async fn a_folder_is_told_once_it_is_there() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let folder = tempfile::tempdir().unwrap();
    let new = folder.path().join("new");
    let mark = format!("printf '\\033]7;file://{}\\007do''ne'", new.display());
    alice.dispatch(T1, 1, input(&format!("{mark}\r"))).await;
    shows(&mut alice, T1, "done").await;
    std::fs::create_dir(&new).unwrap();
    alice.dispatch(T1, 2, input(&format!("{mark}\r"))).await;
    let told = alice.wait(|m| action_of(m, "terminal/cwdChanged")).await;
    let uri = crate::host::dispatchable::file_uri(&new);
    assert_eq!(told["params"]["action"]["cwd"], uri);
}

/// Marks without end hold neither the client nor the host's memory.
#[tokio::test]
async fn a_flood_of_marks_waits_for_a_slow_client() {
    let (host, ..) = host(Limits::default());
    let mut alice = with_terminal(&host, "alice").await;
    let flood = r"while :; do printf '\033]133;C\007\033]133;D\007%.0s' 1 2 3 4 5 6 7 8 9; done";
    alice.dispatch(T1, 1, input(&format!("{flood}\r"))).await;
    alice
        .wait(|m| action_of(m, "terminal/commandFinished"))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let waiting = alice.conn.outbound.len();
    assert!(waiting <= 40, "{waiting} messages wait");
    for _ in 0..5000 {
        alice.next().await;
    }
    let state = host.dispatcher().lock().terminal_state(T1).unwrap();
    assert!(state.to_string().len() < 2 << 20);
}
