//! Labby's agent host against the Agent Host Protocol, version 1.1.0.
//!
//! The official client talks to a real `labby serve` over a real WebSocket,
//! and Labby to scripted agents. [`ROSTER`] names every request, client
//! action, notification and channel of the protocol with the cases each one
//! has to pass. A case that Labby cannot pass yet is a known gap: it stands in
//! `agent_host_conformance/known-gaps.json` with the words its failure has to
//! contain. The test fails when
//!
//! - a case fails that is no known gap, or for another reason than the gap's;
//! - a known gap passes, so its line has to go;
//! - a case of the roster did not run, or one ran that the roster lacks.
//!
//! Labby starts once for them, and at most ten agent sessions a minute, so
//! cases share sessions. None waits for a fixed time. Signing out has a test and
//! two Labbys of its own, and does wait: nothing may happen before the sign-out.

#![cfg(all(feature = "gateway", unix))]

#[path = "support/lib.rs"]
mod support;

#[path = "agent_host_conformance/agents.rs"]
mod agents;
#[path = "agent_host_conformance/peer.rs"]
mod peer;
#[path = "agent_host_conformance/relays.rs"]
mod relays;
#[path = "agent_host_conformance/sessions.rs"]
mod sessions;
#[path = "agent_host_conformance/surfaces.rs"]
mod surfaces;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Mutex, PoisonError};

use peer::{Check, Host};
use support::LiveLabbyBuilder;

const KNOWN_GAPS: &str = include_str!("agent_host_conformance/known-gaps.json");

/// Every request, action, notification and channel of AHP 1.1.0, from
/// `CommandMap`, `IS_CLIENT_DISPATCHABLE`, the notification maps and the
/// channel specifications of its `v1.1.0` tag, and the cases of each. `ok` is
/// the good case. `refused` is there wherever the protocol lets a host refuse.
#[rustfmt::skip]
const ROSTER: &[(&str, &[&str])] = &[
    // The 32 requests a client can send.
    ("request/initialize", &["ok", "refused", "refused-lists-versions", "refused-closes"]),
    ("request/ping", &["ok"]),
    ("request/reconnect", &["ok", "ok-snapshot", "refused"]),
    ("request/subscribe", &["ok", "refused"]),
    ("request/createSession", &["ok", "refused", "refused-provider"]),
    ("request/disposeSession", &["ok", "refused"]),
    ("request/createChat", &["ok", "ok-side-chat", "refused", "refused-duplicate"]),
    ("request/createTcpConnection", &["ok", "refused"]),
    ("request/moveChat", &["ok", "ok-new-session", "refused"]),
    ("request/disposeChat", &["ok", "refused"]),
    ("request/createTerminal", &["ok", "refused"]),
    ("request/disposeTerminal", &["ok", "refused"]),
    ("request/createResourceWatch", &["ok", "refused"]),
    ("request/listSessions", &["ok", "refused"]),
    ("request/resourceRead", &["ok", "refused"]),
    ("request/resourceWrite", &["ok", "refused"]),
    ("request/resourceList", &["ok", "refused"]),
    ("request/resourceCopy", &["ok", "refused"]),
    ("request/resourceDelete", &["ok", "refused"]),
    ("request/resourceMove", &["ok", "refused"]),
    ("request/resourceResolve", &["ok", "refused"]),
    ("request/resourceMkdir", &["ok", "refused"]),
    ("request/resourceRequest", &["ok", "refused"]),
    ("request/fetchTurns", &["ok", "refused"]),
    ("request/authenticate", &["ok", "refused"]),
    ("request/resolveSessionConfig", &["ok", "ok-before-a-session", "refused"]),
    ("request/sessionConfigCompletions", &["ok", "refused"]),
    ("request/completions", &["ok", "ok-mention", "refused"]),
    ("request/invokeChangesetOperation", &["ok", "refused"]),
    ("request/listAutomationTriggerDefinitions", &["ok", "refused"]),
    ("request/runAutomation", &["ok", "refused"]),
    ("request/fetchAutomationRuns", &["ok", "refused"]),
    // The 48 actions a client can dispatch.
    ("action/root/configChanged", &["ok", "refused"]),
    ("action/session/titleChanged", &["ok"]),
    ("action/session/activeClientSet", &["ok", "refused", "ok-without-tools"]),
    ("action/session/activeClientRemoved", &["ok", "refused", "ok-without-tools"]),
    ("action/session/workingDirectorySet", &["ok", "reaches-agent", "refused"]),
    ("action/session/workingDirectoryRemoved", &["ok", "refused"]),
    ("action/session/workingDirectoryReplaced", &["ok", "reaches-agent", "refused"]),
    ("action/session/customizationToggled", &["ok"]),
    ("action/session/mcpServerStartRequested", &["ok"]),
    ("action/session/mcpServerStopRequested", &["ok"]),
    ("action/session/mcpServerBackgroundRequested", &["ok"]),
    ("action/session/isReadChanged", &["ok"]),
    ("action/session/isArchivedChanged", &["ok"]),
    ("action/session/configChanged", &["ok", "refused"]),
    ("action/chat/turnStarted", &["ok", "refused", "refused-busy", "ok-model", "refused-model",
        "ok-chat-attached", "refused-chat-attached"]),
    ("action/chat/toolCallConfirmed", &["ok", "ok-denied", "refused"]),
    ("action/chat/toolCallComplete", &["ok", "refused"]),
    ("action/chat/toolCallResultConfirmed", &["ok", "refused"]),
    ("action/chat/toolCallContentChanged", &["ok", "refused"]),
    ("action/chat/turnCancelled", &["ok", "refused"]),
    ("action/chat/turnResume", &["ok", "refused"]),
    ("action/chat/workingDirectorySet", &["ok", "refused"]),
    ("action/chat/workingDirectoryRemoved", &["ok"]),
    ("action/chat/pendingMessageSet", &["ok", "ok-model", "ok-waits"]),
    ("action/chat/pendingMessageRemoved", &["ok", "refused"]),
    ("action/chat/queuedMessagesReordered", &["ok"]),
    ("action/chat/draftChanged", &["ok"]),
    ("action/chat/isReadChanged", &["ok"]),
    ("action/chat/isArchivedChanged", &["ok"]),
    ("action/chat/configChanged", &["ok", "refused"]),
    ("action/chat/inputAnswerChanged", &["ok", "refused", "refused-invalid"]),
    ("action/chat/inputCompleted", &["ok", "refused", "refused-incomplete"]),
    ("action/chat/truncated", &["ok", "ok-copy", "ok-anew", "refused"]),
    ("action/terminal/input", &["ok"]),
    ("action/terminal/resized", &["ok"]),
    ("action/terminal/claimed", &["ok", "refused"]),
    ("action/terminal/titleChanged", &["ok"]),
    ("action/terminal/cleared", &["ok"]),
    ("action/changeset/filesReviewChanged", &["ok"]),
    ("action/annotations/set", &["ok"]),
    ("action/annotations/updated", &["ok"]),
    ("action/annotations/removed", &["ok"]),
    ("action/annotations/entrySet", &["ok"]),
    ("action/annotations/entryRemoved", &["ok"]),
    ("action/automation/createRequested", &["ok", "refused"]),
    ("action/automation/updateRequested", &["ok"]),
    ("action/automation/removed", &["ok"]),
    ("action/automationRun/cancelRequested", &["ok"]),
    // The 7 notifications a client can send.
    ("client-notification/unsubscribe", &[]),
    ("client-notification/dispatchAction", &[]),
    ("client-notification/channel/frame", &[]),
    ("client-notification/channel/credit", &[]),
    ("client-notification/tcp/data", &[]),
    ("client-notification/tcp/eof", &[]),
    ("client-notification/tcp/reset", &[]),
    // The 15 notifications a host can send.
    ("notification/action", &[]),
    ("notification/root/sessionAdded", &[]),
    ("notification/root/sessionRemoved", &[]),
    ("notification/root/sessionSummaryChanged", &[]),
    ("notification/root/progress", &[]),
    ("notification/auth/required", &[]),
    ("notification/otlp/exportLogs", &[]),
    ("notification/otlp/exportTraces", &[]),
    ("notification/otlp/exportMetrics", &[]),
    ("notification/channel/frame", &[]),
    ("notification/channel/credit", &[]),
    ("notification/channel/snapshot", &[]),
    ("notification/tcp/data", &[]),
    ("notification/tcp/eof", &[]),
    ("notification/tcp/reset", &[]),
    // The 12 kinds of channel.
    ("channel/root", &[]),
    ("channel/root/counts-sessions", &[]),
    ("channel/root/lists-models", &[]),
    ("channel/session", &[]),
    ("channel/session/tells-an-early-client-its-settings", &[]),
    ("channel/chat", &[]),
    ("channel/annotations", &[]),
    ("channel/automations", &[]),
    ("channel/automation-run", &[]),
    ("channel/canvas", &[]),
    ("channel/terminal", &[]),
    ("channel/tcp", &[]),
    ("channel/changeset", &[]),
    ("channel/resource-watch", &[]),
    ("channel/otlp", &[]),
    // Rules that belong to no single message.
    ("connection/request-before-initialize", &[]),
    ("connection/unknown-method", &[]),
    ("connection/invalid-params", &[]),
    ("action/unknown-channel-is-ignored", &[]),
    ("action/server-only-is-rejected", &[]),
    ("action/wrong-channel-is-rejected", &[]),
];

fn roster() -> BTreeSet<String> {
    ROSTER
        .iter()
        .flat_map(|(subject, cases)| {
            let named = cases.iter().map(move |case| format!("{subject}/{case}"));
            named.chain(cases.is_empty().then(|| (*subject).to_owned()))
        })
        .collect()
}

/// What became of each case.
#[derive(Default)]
struct Report(Mutex<BTreeMap<String, Check>>);

impl Report {
    async fn check(&self, name: &str, case: impl Future<Output = Check>) {
        self.take(name, case).await;
    }

    /// [`Self::check`] for a case whose outcome a later one needs.
    async fn take<T>(&self, name: &str, case: impl Future<Output = Check<T>>) -> Option<T> {
        let (outcome, value) = match case.await {
            Ok(value) => (Ok(()), Some(value)),
            Err(why) => (Err(why), None),
        };
        let mut done = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let earlier = done.insert(name.to_owned(), outcome);
        assert!(earlier.is_none(), "{name} ran twice");
        value
    }
}

/// Everything that has to be put right before the test can pass.
fn verdict(
    roster: &BTreeSet<String>,
    gaps: &BTreeMap<String, String>,
    done: &BTreeMap<String, Check>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    for name in roster {
        match (done.get(name), gaps.get(name)) {
            (None, _) => wrong.push(format!("{name} did not run")),
            (Some(Ok(())), None) => {}
            (Some(Ok(())), Some(_)) => {
                wrong.push(format!("{name} passes now: take it out of known-gaps.json"));
            }
            (Some(Err(why)), Some(gap)) if !gap.is_empty() && why.contains(gap.as_str()) => {}
            (Some(Err(why)), Some(gap)) => wrong.push(format!(
                "{name} is a known gap, but not for this reason: {why}\n    expected: {gap}"
            )),
            (Some(Err(why)), None) => wrong.push(format!("{name} failed: {why}")),
        }
    }
    let strangers = done.keys().chain(gaps.keys());
    for name in strangers.filter(|name| !roster.contains(*name)) {
        wrong.push(format!("{name} is not in the roster"));
    }
    wrong
}

#[tokio::test(flavor = "multi_thread")]
async fn labby_is_a_conforming_agent_host() {
    let files = tempfile::tempdir().expect("a folder for the test");
    let root = files.path().canonicalize().expect("a real folder");
    let folder = |name: &str| {
        let folder = root.join(name);
        std::fs::create_dir(&folder).expect("a folder for the test");
        folder
    };
    let (work, transcripts, scripts) = (folder("work"), folder("transcripts"), folder("agents"));
    surfaces::prepare(&work).expect("the files the cases use");
    let config = agents::config(&scripts, &transcripts).expect("Labby's config");

    let token = format!("conformance-{}", uuid::Uuid::new_v4());
    let labby = LiveLabbyBuilder::new()
        .config(config)
        .env("LABBY_MCP_HTTP_TOKEN", &token)
        // One that tells of its commands, where it is there.
        .env(
            "SHELL",
            if cfg!(target_os = "macos") {
                "/bin/zsh"
            } else {
                "/bin/bash"
            },
        )
        .start()
        .await
        .expect("start Labby");
    let base = labby.connection().base_url.replacen("http", "ws", 1);
    let host = &Host {
        url: format!("{base}/v1/agent-host"),
        token,
        work,
        transcripts,
    };
    let report = &Report::default();
    let ((), lifecycle, asking, holding, recovering, contributing, terminals, optional) = tokio::join!(
        sessions::connections(host, report),
        sessions::lifecycle(host, report),
        sessions::asking(host, report),
        sessions::holding(host, report),
        sessions::recovering(host, report),
        sessions::contributing(host, report),
        surfaces::terminals(host, report),
        surfaces::optional(host, report),
    );
    // Talking toggles the host-wide ACP v2 setting. Recovery needs it enabled
    // when it starts a fresh agent for session/fork.
    let talking = sessions::talking(host, report).await;
    let cleanup = labby.finish().await;

    let gaps: BTreeMap<String, String> =
        serde_json::from_str(KNOWN_GAPS).expect("known-gaps.json maps a case to its reason");
    let done = report.0.lock().unwrap_or_else(PoisonError::into_inner);
    let mut wrong = verdict(&roster(), &gaps, &done);
    // A connection that broke the protocol, or a group that could not go on.
    for (group, ended) in [
        ("lifecycle", lifecycle),
        ("talking", talking),
        ("asking", asking),
        ("holding", holding),
        ("recovering", recovering),
        ("contributing", contributing),
        ("terminals", terminals),
        ("optional", optional),
    ] {
        if let Err(why) = ended {
            wrong.push(format!("the {group} cases: {why}"));
        }
    }
    let passed = done.values().filter(|outcome| outcome.is_ok()).count();
    println!("{passed} of {} cases pass. Known gaps:", done.len());
    for (name, why) in &gaps {
        println!("  GAP {name}: {why}");
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    assert!(cleanup.is_clean(), "cleanup failed: {:?}", cleanup.failures);
}

use futures::StreamExt as _;
use tokio_tungstenite::tungstenite::Message;

/// What a socket says next, pings aside, which come all the time.
async fn said<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
) -> Option<tokio_tungstenite::tungstenite::Result<Message>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        match socket.next().await {
            Some(Ok(Message::Ping(_))) => {}
            said => return said,
        }
    }
}

/// Signing out in the browser also ends the connections it has open: to this
/// Labby's agent host, to a linked Labby's, to a device's and to that of the
/// Labby this one joined.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_that_signs_out_loses_its_connections() {
    use futures::{SinkExt as _, future::join_all};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

    let files = tempfile::tempdir().expect("a folder for the test");
    let other_token = format!("other-{}", uuid::Uuid::new_v4());
    let other = LiveLabbyBuilder::new()
        .config(relays::MAIN)
        .env("LABBY_MCP_HTTP_TOKEN", &other_token)
        .start()
        .await
        .expect("start the other Labby");
    let programs = relays::ssh_to(files.path(), &other.connection().base_url, &other_token)
        .expect("a stand-in for ssh");
    let token = format!("sign-out-{}", uuid::Uuid::new_v4());
    let labby = LiveLabbyBuilder::new()
        .config(relays::link_to(&other.connection().base_url))
        .env("LABBY_MCP_HTTP_TOKEN", &token)
        .env(relays::LINK_TOKEN, &other_token)
        .env("PATH", programs)
        .start()
        .await
        .expect("start Labby");
    let base = labby.connection().base_url.clone();
    let http = reqwest::Client::new();
    relays::add_device(&base, &token)
        .await
        .expect("add the device");
    relays::join(&base, &token, &other.connection().base_url, &other_token)
        .await
        .expect("join the other Labby");
    let signed_in = http
        .post(format!("{base}/auth/bearer-session"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("sign in");
    let cookie = signed_in.headers()["set-cookie"]
        .to_str()
        .expect("a cookie");
    let cookie = cookie.split(';').next().expect("its value").to_owned();
    let session: serde_json::Value = http
        .get(format!("{base}/auth/session"))
        .header("cookie", &cookie)
        .send()
        .await
        .expect("read the session")
        .json()
        .await
        .expect("a session");

    let mut sockets = Vec::new();
    let paths = [
        "",
        relays::LINK_PATH,
        relays::DEVICE_PATH,
        relays::JOINED_PATH,
    ];
    for path in paths {
        let address = format!("{}/v1/agent-host{path}", base.replacen("http", "ws", 1));
        let mut request = address.into_client_request().expect("an address");
        let headers = request.headers_mut();
        headers.insert("cookie", cookie.parse().expect("a header"));
        let opened = tokio_tungstenite::connect_async(request).await;
        let log = || labby.diagnostic_log_tail();
        assert!(opened.is_ok(), "agent-host{path}: {opened:?}\n{}", log());
        let (socket, _) = opened.expect("checked above");
        sockets.push((path, socket));
    }
    // Longer than it takes to notice a sign-out.
    let quiet = std::time::Duration::from_secs(25);
    let early = sockets
        .iter_mut()
        .map(async |(path, socket)| (*path, tokio::time::timeout(quiet, said(socket)).await));
    for (path, early) in join_all(early).await {
        assert!(early.is_err(), "agent-host{path} was cut off: {early:?}");
    }
    // Each still reaches an agent host, which answers what it cannot read.
    for (path, socket) in &mut sockets {
        let sent = r#"{"jsonrpc":"2.0","id":1,"method":"listSessions","params":{}}"#;
        socket.send(Message::Text(sent.into())).await.expect("send");
        let answer = tokio::time::timeout(quiet, said(socket)).await;
        assert!(
            matches!(&answer, Ok(Some(Ok(Message::Text(_))))),
            "agent-host{path} gave no answer: {answer:?}"
        );
    }

    let signed_out = http
        .post(format!("{base}/auth/logout"))
        .header("cookie", &cookie)
        .header(
            "x-csrf-token",
            session["csrf_token"].as_str().expect("a token"),
        )
        .send()
        .await
        .expect("sign out");
    assert!(signed_out.status().is_success(), "{}", signed_out.status());
    let limit = std::time::Duration::from_secs(30);
    let ended = sockets
        .iter_mut()
        .map(async |(path, socket)| (*path, tokio::time::timeout(limit, said(socket)).await));
    let mut wrong = Vec::new();
    for (path, ended) in join_all(ended).await {
        let told = matches!(&ended, Ok(Some(Ok(Message::Close(Some(said)))))
            if u16::from(said.code) == 1008 && said.reason.contains("signed out"));
        if !told {
            wrong.push(format!("agent-host{path}: {ended:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "open, or closed for another reason: {wrong:?}"
    );
    for labby in [labby, other] {
        let cleanup = labby.finish().await;
        assert!(cleanup.is_clean(), "cleanup failed: {:?}", cleanup.failures);
    }
}

/// What a hosted agent saves with Labby's Code Mode shows beside its own chat.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_an_agent_saves_shows_beside_its_chat() {
    const PUBLIC: &str = "http://127.0.0.1:7777";
    const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    let files = tempfile::tempdir().expect("a folder for the test");
    let root = files.path().canonicalize().expect("a real folder");
    let config = agents::config(&root, &root).expect("Labby's config");
    let labby = LiveLabbyBuilder::new()
        .config(config)
        .env("LABBY_AUTH_MODE", "oauth")
        .env("LABBY_PUBLIC_URL", PUBLIC)
        .env("LABBY_AUTH_ADMIN_EMAIL", "owner@corp.example")
        .env("LABBY_GOOGLE_CLIENT_ID", "client")
        .env("LABBY_GOOGLE_CLIENT_SECRET", "made-up")
        .env("LABBY_TOKEN_ENCRYPTION_KEY", KEY)
        .env("LABBY_AUTH_SQLITE_PATH", root.join("auth.db"))
        .env("LABBY_AUTH_KEY_PATH", root.join("auth-key.pem"))
        .start()
        .await
        .expect("start Labby");
    let base = labby.connection().base_url.clone();
    // As if the owner had signed in: a token signed with Labby's own key.
    let keys = labby_auth::jwt::SigningKeys::load_or_create(&root.join("auth-key.pem"))
        .expect("Labby's key");
    let now = usize::try_from(jiff::Timestamp::now().as_second()).expect("a time");
    let claims = labby_auth::jwt::AccessClaims {
        iss: PUBLIC.into(),
        sub: "owner-subject".into(),
        aud: format!("{PUBLIC}/mcp"),
        exp: now + 600,
        iat: now,
        jti: "made-up".into(),
        scope: "lab:admin".into(),
        azp: "app".into(),
        identity_issuer: Some("https://accounts.google.com".into()),
        ..Default::default()
    };
    let token = keys.issue_access_token(&claims).expect("a token");
    let host = Host {
        url: format!("{}/v1/agent-host", base.replacen("http", "ws", 1)),
        token,
        work: root.clone(),
        transcripts: root,
    };
    let shows = async {
        let peer = peer::Peer::start(&host, "app").await?;
        let one = peer.session(&host, "talker", serde_json::json!({})).await?;
        let two = peer.session(&host, "talker", serde_json::json!({})).await?;
        // The token each agent got, as its own MCP client would send it.
        let mut agents = Vec::new();
        for start in host.sent("talker", "session/new") {
            let servers = start["mcpServers"].as_array().into_iter().flatten();
            let labby = servers.clone().find(|server| {
                let name = server["name"].as_str().unwrap_or_default();
                name.starts_with("labby")
            });
            let bearer = labby.and_then(|server| server["headers"][0]["value"].as_str());
            agents.push(bearer.ok_or("the agent got no Labby tools")?.to_owned());
        }
        let run = async |bearer: &str, code: &str| {
            let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "codemode", "arguments": {"code": code}}});
            let answer = reqwest::Client::new()
                .post(format!("{base}/mcp"))
                .header("authorization", bearer)
                .header("accept", "application/json, text/event-stream")
                .json(&call)
                .send()
                .await
                .map_err(peer::text)?;
            answer.text().await.map_err(peer::text)
        };
        let titles = async |chat: &str| {
            let state = peer.state(chat).await?;
            let mut titles = Vec::new();
            for canvas in state["canvases"].as_array().into_iter().flatten() {
                let canvas = canvas["resource"].as_str().unwrap_or_default();
                let canvas = peer.state(canvas).await?;
                let read = serde_json::json!({"channel": peer::ROOT, "uri": canvas["uri"]});
                let read: serde_json::Value = peer.call("resourceRead", read).await?;
                titles.push((canvas["title"].clone(), read["data"].clone()));
            }
            Check::Ok(titles)
        };
        // A run that fails later still saved its page, and a person's own run is
        // no agent's.
        let first = "async () => { await writeArtifact('a.html', '<p>one</p>'); throw new Error('later'); }";
        let owner = format!("Bearer {}", host.token);
        let said = run(&owner, "async () => await writeArtifact('mine.html', 'x')").await?;
        peer::ensure(said.contains("mine.html"), said)?;
        run(&agents[0], first).await?;
        let page = "async () => { await writeArtifact('b.md', '# two'); await writeArtifact('b.json', '{}'); for (const end = Date.now() + 1000; Date.now() < end;); return 1; }";
        let both = tokio::join!(run(&agents[0], page), run(&agents[1], page));
        both.0?;
        both.1?;
        let is = |title: &str, data: &str| (title.into(), data.into());
        let shown = titles(&one.chat).await?;
        let want = vec![is("a.html", "<p>one</p>"), is("b.md", "# two")];
        peer::ensure(shown == want, format!("the first chat shows {shown:?}"))?;
        let shown = titles(&two.chat).await?;
        let want = vec![is("b.md", "# two")];
        peer::ensure(shown == want, format!("the second chat shows {shown:?}"))
    };
    let shows: Check = shows.await;
    let log = labby.diagnostic_log_tail();
    let cleanup = labby.finish().await;
    assert_eq!(shows, Ok(()), "{log}");
    assert!(cleanup.is_clean(), "cleanup failed: {:?}", cleanup.failures);
}

/// The names above are those of this version. A new one adds some.
#[test]
fn the_roster_is_of_the_version_in_use() {
    assert_eq!(ahp_types::PROTOCOL_VERSION, "1.1.0");
    let count = |prefix: &str| {
        let named = ROSTER
            .iter()
            .filter(|(subject, _)| subject.starts_with(prefix));
        named.count()
    };
    assert_eq!(count("request/"), 32);
    assert_eq!(count("action/"), 48 + 3);
    assert_eq!(count("client-notification/"), 7);
    assert_eq!(count("notification/"), 15);
    assert_eq!(count("channel/"), 12 + 3);
}

#[test]
fn only_an_expected_failure_is_a_known_gap() {
    let named = |names: &[&str]| names.iter().map(ToString::to_string).collect();
    let judge = |gap: Option<&str>, done: Option<Check>| {
        let gaps = gap.map(|gap| ("a".to_owned(), gap.to_owned()));
        let done = done.map(|done| ("a".to_owned(), done));
        verdict(
            &named(&["a"]),
            &gaps.into_iter().collect(),
            &done.into_iter().collect(),
        )
    };
    let failed = || Some(Err("no such thing".to_owned()));
    let nothing: [&str; 0] = [];
    assert_eq!(judge(None, Some(Ok(()))), nothing);
    assert_eq!(judge(Some("no such"), failed()), nothing);
    for (gap, done, says) in [
        (None, failed(), "a failed: no such thing"),
        (Some("no such"), Some(Ok(())), "passes now"),
        (Some("other"), failed(), "not for this reason"),
        (Some(""), failed(), "not for this reason"),
        (None, None, "did not run"),
        (Some("no such"), None, "did not run"),
    ] {
        let wrong = judge(gap, done);
        assert!(wrong.len() == 1 && wrong[0].contains(says), "{wrong:?}");
    }
    let stranger = BTreeMap::from([("b".to_owned(), "gone".to_owned())]);
    let done = BTreeMap::from([("a".to_owned(), Ok(()))]);
    let wrong = verdict(&named(&["a"]), &stranger, &done);
    assert_eq!(wrong, ["b is not in the roster"]);
}
