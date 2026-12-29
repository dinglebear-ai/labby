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
    let page = claude(home.path(), 0, 10).unwrap();
    assert_eq!(page.chats.len(), 1);
    assert_eq!(page.chats[0].id, id);
    assert_eq!(page.chats[0].title.as_deref(), Some("hello"));
    assert_eq!(page.chats[0].folder, Path::new("/work"));
}

#[test]
fn a_writer_overrides_the_status_seen_by_a_different_server() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut row = json!({"id":id,"cwd":"/work","updatedAt":42,"status":{"type":"notLoaded"}});
    let state = |row: &Value| thread(home.path(), row).unwrap().status;
    assert_eq!(state(&row), ChatStatus::Unknown);
    let locks = home.path().join("thread-writer-locks");
    fs::create_dir(&locks).unwrap();
    fs::write(locks.join(format!("{id}.lock")), "").unwrap();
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
        claude_status(home.path(), "a", &mut File::open(&file).unwrap())
    };
    let end = json!({"sessionId":"a","type":"assistant","message":{"stop_reason":"end_turn"}});
    let ask = json!({"sessionId":"a","type":"user"});
    let failed = json!({"sessionId":"a","type":"result","is_error":true});
    assert_eq!(status(&end.to_string()), ChatStatus::Done);
    assert_eq!(status(&format!("{end}\n{ask}")), ChatStatus::Unknown);
    assert_eq!(status(&format!("{end}\n{{")), ChatStatus::Unknown);
    assert_eq!(status(&format!("{end}\n{failed}")), ChatStatus::Failed);
}
