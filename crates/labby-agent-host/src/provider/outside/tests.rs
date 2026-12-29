use super::*;

#[test]
fn claude_reads_only_top_level_transcripts_and_skips_partial_records() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("projects/work");
    fs::create_dir_all(project.join("child")).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let row = json!({"sessionId":id,"type":"user","cwd":"/work","message":{"content":"hello"}});
    let path = project.join(format!("{id}.jsonl"));
    fs::write(&path, format!("{{}}\n{row}\n{{")).unwrap();
    fs::copy(&path, project.join("child").join(format!("{id}.jsonl"))).unwrap();
    let page = claude(home.path(), 0, 10, None, &Mutex::default()).unwrap();
    assert_eq!(page.chats.len(), 1);
    assert_eq!(page.chats[0].id, id);
    assert_eq!(page.chats[0].title.as_deref(), Some("hello"));
    assert_eq!(page.chats[0].folder, Path::new("/work"));
}

#[cfg(unix)]
#[test]
fn a_writer_overrides_the_status_seen_by_a_different_server() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut row = json!({"id":id,"cwd":"/work","updatedAt":42,"status":{"type":"notLoaded"}});
    let state = |row: &Value| thread(home.path(), row).unwrap().status;
    assert_eq!(state(&row), ChatStatus::Unknown);
    let locks = home.path().join("thread-writer-locks");
    fs::create_dir(&locks).unwrap();
    let marker = File::create(locks.join(format!("{id}.lock"))).unwrap();
    assert_eq!(state(&row), ChatStatus::Unknown);
    marker.lock().unwrap();
    assert_eq!(state(&row), ChatStatus::Running);
    row["status"] = json!({"type":"active","activeFlags":["waitingOnApproval"]});
    assert_eq!(state(&row), ChatStatus::Waiting);
}

#[test]
fn a_new_or_partial_turn_cannot_inherit_an_earlier_success() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("session");
    let status = |text: &str| {
        fs::write(&file, text).unwrap();
        claude_status("a", &mut File::open(&file).unwrap())
    };
    let end = json!({"sessionId":"a","type":"assistant","message":{"stop_reason":"end_turn"}});
    let ask = json!({"sessionId":"a","type":"user"});
    let failed = json!({"sessionId":"a","type":"result","is_error":true});
    assert_eq!(status(&end.to_string()), ChatStatus::Done);
    assert_eq!(status(&format!("{end}\n{ask}")), ChatStatus::Unknown);
    assert_eq!(status(&format!("{end}\n{{")), ChatStatus::Unknown);
    assert_eq!(status(&format!("{end}\n{failed}")), ChatStatus::Failed);
}

#[tokio::test]
async fn reading_again_follows_appends_without_touching_the_transcript() {
    use std::io::Write as _;
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("projects/work");
    fs::create_dir_all(&project).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let path = project.join(format!("{id}.jsonl"));
    let user = json!({"sessionId":id,"type":"user","message":{"content":"blue jay"}});
    fs::write(&path, format!("{user}\n")).unwrap();
    let runtime = AcpProviderRuntime::new(Default::default(), tokio::sync::mpsc::channel(1).0);
    let read = || runtime.outside_history(AgentHistory::Claude(home.path().to_owned()), &id, None);
    let page = read().await.unwrap();
    assert_eq!(page["items"][0]["message"]["content"], "blue jay");
    assert!(page["read_only_reason"].is_string());
    let reply = json!({"sessionId":id,"type":"assistant","message":{"content":"hello","stop_reason":"end_turn"}});
    writeln!(
        fs::OpenOptions::new().append(true).open(&path).unwrap(),
        "{reply}"
    )
    .unwrap();
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let page = read().await.unwrap();
    assert_eq!(page["items"][1]["message"]["content"], "hello");
    assert_eq!(page["status"], "done");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{user}\n{reply}\n")
    );
    assert_eq!(before, fs::metadata(&path).unwrap().modified().unwrap());
}

#[test]
fn an_interruption_without_an_end_time_is_not_a_finished_turn() {
    let mut turn = json!({"status":"interrupted","completedAt":null});
    assert_eq!(last_turn(Some(&turn)), ChatStatus::Unknown);
    turn["completedAt"] = 42.into();
    assert_eq!(last_turn(Some(&turn)), ChatStatus::Failed);
}

/// Requires Codex on PATH. The only model is a loopback test fixture.
#[tokio::test]
#[ignore = "requires codex exec and app-server"]
async fn exec_is_visible_while_writing_then_finishes_with_history() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
    let model = MockServer::start().await;
    let response = [
        json!({"type":"response.created","response":{"id":"r1"}}),
        json!({"type":"response.output_item.done","item":{"id":"m1","type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"hello blue jay"}]}}),
        json!({"type":"response.completed","response":{"id":"r1","status":"completed","output":[]}}),
    ].map(|event|format!("event: {}\ndata: {event}\n\n",event["type"].as_str().unwrap())).concat();
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(response, "text/event-stream")
                .set_delay(Duration::from_secs(5)),
        )
        .mount(&model)
        .await;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".codex");
    fs::create_dir(&home).unwrap();
    let account = AccountLaunch {
        account_id: crate::AccountId::new("machine-test"),
        env: [(
            "CODEX_HOME".into(),
            crate::SecretValue::new(home.to_string_lossy()),
        )]
        .into(),
    };
    let runtime = AcpProviderRuntime::new(Default::default(), tokio::sync::mpsc::channel(1).0);
    let start = Instant::now();
    let mut exec = tokio::process::Command::new("codex");
    let fixture = format!(
        r#"model_providers.fixture={{name="fixture",base_url="{}/v1",wire_api="responses",stream_max_retries=0,request_max_retries=0}}"#,
        model.uri()
    );
    exec.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", temp.path())
        .env("CODEX_HOME", &home)
        .current_dir(temp.path())
        .args(["exec", "--skip-git-repo-check", "-s", "read-only"])
        .args(["-c", "model_provider=\"fixture\"", "-c", &fixture])
        .args(["-m", "gpt-5.4", "Say hello to the blue jay"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = exec.spawn().unwrap();
    let chat = loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let page = runtime
            .outside(ProviderKind::Codex, &account, None, 10, false, None)
            .await
            .unwrap();
        if let Some(chat) = page.chats.into_iter().next() {
            break chat;
        }
        assert!(start.elapsed() < Duration::from_secs(30) && child.try_wait().unwrap().is_none());
    };
    eprintln!("exec found after {:?}", start.elapsed());
    assert_eq!(chat.status, ChatStatus::Running);
    let read = || runtime.outside_history(AgentHistory::Codex(home.clone()), &chat.id, None);
    let live = read().await.unwrap();
    assert!(live["read_only_reason"].is_string());
    assert!(live["items"].to_string().contains("Say hello"));
    assert!(
        tokio::time::timeout(Duration::from_secs(30), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let done = read().await.unwrap();
    assert_eq!(done["status"], "done");
    assert!(done["items"].to_string().contains("hello blue jay"));
    let selected = runtime
        .outside(
            ProviderKind::Codex,
            &account,
            None,
            1,
            false,
            Some(&chat.id),
        )
        .await
        .unwrap();
    let listed = runtime
        .outside(ProviderKind::Codex, &account, None, 10, false, None)
        .await
        .unwrap();
    assert_eq!(listed.chats[0].status, ChatStatus::Done);
    assert_eq!(selected.chats[0].id, chat.id);
    assert_eq!(selected.chats[0].folder, chat.folder);
}

#[test]
fn older_pages_do_not_shift_when_claude_appends() {
    use std::io::Write as _;
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("projects/work");
    fs::create_dir_all(&project).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let path = project.join(format!("{id}.jsonl"));
    let mut file = File::create(path).unwrap();
    let content = "a".repeat(300_000);
    for n in 0..5 {
        writeln!(
            file,
            "{}",
            json!({"type":"user","sessionId":id,"uuid":n,"message":{"content":content}})
        )
        .unwrap();
    }
    let (latest, next, _) = claude_page(home.path(), &id, None).unwrap();
    assert_eq!(latest[0]["id"], 2);
    assert_eq!(latest[2]["id"], 4);
    writeln!(file, "{}", json!({"type":"user","sessionId":id,"uuid":5})).unwrap();
    let end = next.as_str().unwrap().parse().unwrap();
    let (older, first, _) = claude_page(home.path(), &id, Some(end)).unwrap();
    assert!(first.is_null());
    assert_eq!(older.as_array().unwrap().len(), 2);
    assert_eq!(older[0]["id"], 0);
    assert_eq!(older[1]["id"], 1);
    assert!(claude_page(home.path(), &id, Some(u64::MAX)).is_err());
}
