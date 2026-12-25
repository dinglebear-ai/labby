//! An agent whose process stops answering without exiting, while other
//! sessions keep it running.

use super::*;

/// Longest that an open may take here, and that a silent agent has to answer.
const OPEN: Duration = Duration::from_secs(2);
const ANSWER: Duration = Duration::from_millis(100);

/// The scripted adapter with `script` changes, and "other" open in it.
async fn shared(change: impl Fn(&str) -> String) -> (AcpProviderRuntime, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let script = change(
        &FAKE_ADAPTER
            .replace(
                "\\\"list\\\":{}",
                "\\\"list\\\":{},\\\"resume\\\":{},\\\"fork\\\":{}",
            )
            .replace(
                "    session/close)\n",
                "    session/fork) ok \"$id\" '{\"sessionId\":\"s-copy\"}' ;;\n    session/resume) ok \"$id\" '{}' ;;\n    session/close)\n",
            ),
    );
    let (mut runtime, mut events) = scripted_with_events(&dir, &script, OPEN);
    runtime.config.answer_timeout = ANSWER;
    runtime.config.close_timeout = Duration::from_millis(500);
    tokio::spawn(async move { while events.recv().await.is_some() {} });
    runtime.start(request("other")).await.unwrap();
    (runtime, dir)
}

/// Another owner's session, on the same account's process.
fn request(session: &str) -> StartSession {
    StartSession {
        owner: OwnerId::new(session),
        ..start_request(session, ProviderKind::Codex, launch("x", &[]))
    }
}

/// Stop or continue the agent as the system does, so it cannot tell.
async fn signal(signal: &str, pid: u64) {
    let sent = tokio::process::Command::new("kill")
        .args([signal, &pid.to_string()])
        .status();
    assert!(sent.await.unwrap().success());
}

/// The process that new sessions get.
async fn next_pid(runtime: &AcpProviderRuntime) -> u64 {
    let next = tokio::time::timeout(OPEN / 2, runtime.start(request("next")));
    next.await.expect("at once").unwrap();
    pid_of(runtime, "next")
}

#[tokio::test]
async fn an_agent_that_hangs_takes_no_more_starts() {
    for how in ["new", "load", "resume", "fork"] {
        let (runtime, _dir) = shared(|script| match how {
            "resume" => script.replace("\\\"loadSession\\\":true,", ""),
            _ => script.to_owned(),
        })
        .await;
        let hung = pid_of(&runtime, "other");
        signal("-STOP", hung).await;
        let mut first = request("h1");
        match how {
            "new" => {}
            "fork" => {
                first.fork = Some(ForkPoint {
                    provider_session_id: "s-1".into(),
                    cursor_id: None,
                });
            }
            _ => first.resume = Some("s-old".into()),
        }
        let why = runtime.start(first.clone()).await.unwrap_err().to_string();
        assert!(why.contains("did not open the session"), "{how}: {why}");
        // The same session, and one of somebody else.
        let again = tokio::time::timeout(OPEN / 2, runtime.start(first));
        again.await.expect(how).unwrap();
        let fresh = next_pid(&runtime).await;
        assert_ne!(fresh, hung, "{how}");
        assert_eq!(pid_of(&runtime, "h1"), fresh, "{how}");

        // The others keep it, and it ends with the last of them.
        signal("-CONT", hung).await;
        let other = SessionId::new("other");
        let mode = runtime.request(&other, "session/set_mode", json!({"modeId": "x"}));
        mode.await.unwrap();
        assert!(pid_alive(u32::try_from(hung).unwrap()).await);
        runtime.close(&other).await.unwrap();
        assert!(!pid_alive(u32::try_from(hung).unwrap()).await, "{how}");
        runtime.shutdown().await;
    }
}

/// Who asked first may be gone before the time to open is over.
#[tokio::test]
async fn a_start_that_was_given_up_also_shows_that_an_agent_hangs() {
    let (runtime, _dir) = shared(str::to_owned).await;
    let hung = pid_of(&runtime, "other");
    signal("-STOP", hung).await;
    let given_up = tokio::time::timeout(OPEN / 2, runtime.start(request("h1")));
    assert!(given_up.await.is_err());
    assert_ne!(next_pid(&runtime).await, hung);
    // Not even its last session's end is news to a process that hangs.
    runtime.close(&SessionId::new("other")).await.ok();
    assert!(!pid_alive(u32::try_from(hung).unwrap()).await);
    runtime.shutdown().await;
}

/// The message after a stopped turn starts the agent again.
#[tokio::test]
async fn a_session_closed_in_a_hanging_agent_starts_in_another() {
    let (runtime, _dir) = shared(str::to_owned).await;
    runtime.start(request("h1")).await.unwrap();
    let hung = pid_of(&runtime, "h1");
    signal("-STOP", hung).await;
    let closed = runtime.close(&SessionId::new("h1")).await;
    let why = closed.unwrap_err().to_string();
    assert!(why.contains("did not answer in time"), "{why}");
    assert_ne!(next_pid(&runtime).await, hung);
    signal("-CONT", hung).await;
    runtime.shutdown().await;
}

/// One session that does not open says nothing of the agent's others.
#[tokio::test]
async fn an_agent_that_only_opens_a_session_slowly_goes_on() {
    let (runtime, _dir) = shared(|script| {
        script.replace(
            "    session/load)\n",
            "    session/load) ;;\n    session/never)\n",
        )
    })
    .await;
    let pid = pid_of(&runtime, "other");
    let mut slow = request("h1");
    slow.resume = Some("s-old".into());
    let why = runtime.start(slow).await.unwrap_err().to_string();
    assert!(why.contains("did not open the session"), "{why}");
    assert_eq!(next_pid(&runtime).await, pid);
    runtime.shutdown().await;
}

/// A start that takes longer than an agent may be silent still counts, also in
/// a process that no later start gets.
#[tokio::test]
async fn a_session_that_opens_after_a_silence_runs() {
    let (runtime, _dir) = shared(|script| {
        script.replace("    session/load)\n", "    session/load)\n      sleep 1\n")
    })
    .await;
    let pid = pid_of(&runtime, "other");
    let mut slow = request("h1");
    slow.resume = Some("s-old".into());
    runtime.start(slow).await.unwrap();
    assert_eq!(pid_of(&runtime, "h1"), pid);
    assert_ne!(next_pid(&runtime).await, pid);
    let mode = json!({"modeId": "x"});
    let h1 = SessionId::new("h1");
    let set = runtime.request(&h1, "session/set_mode", mode);
    set.await.unwrap();
    runtime.shutdown().await;
}
