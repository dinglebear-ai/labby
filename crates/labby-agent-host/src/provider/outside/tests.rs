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
