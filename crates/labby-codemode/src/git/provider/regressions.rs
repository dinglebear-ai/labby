use super::*;

#[tokio::test]
async fn commit_with_nothing_to_commit_reports_the_reason() {
    let temp = tempfile::tempdir().unwrap();
    let workspace =
        StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default()).unwrap();
    let commit = |cwd: &str| {
        dispatch_git_method(
            &workspace,
            "commit",
            json!({
                "message": "demo",
                "authorName": "Lab",
                "authorEmail": "lab@example.invalid",
                "cwd": cwd
            }),
        )
    };
    std::fs::create_dir(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/app.rs"), "fn main() {}\n").unwrap();
    for (method, params) in [("init", json!({})), ("add", json!({"path": "src/app.rs"}))] {
        dispatch_git_method(&workspace, method, params)
            .await
            .unwrap();
    }
    commit("src").await.unwrap();

    let error = commit("src").await.unwrap_err();
    assert_eq!(error.kind(), "git_failed");
    assert!(
        error
            .user_message()
            .contains("nothing to commit, working tree clean"),
        "{error}"
    );

    // Untracked files make git list paths before the reason. The listing
    // follows the same output rules as every other git result.
    std::fs::create_dir(temp.path().join(".labby-state")).unwrap();
    std::fs::write(temp.path().join(".labby-state/plan.json"), "{}").unwrap();
    std::fs::write(temp.path().join("ghp_abcdefghijklmnop"), "").unwrap();
    std::fs::write(temp.path().join("visible.txt"), "").unwrap();
    let error = commit("src").await.unwrap_err();
    assert_eq!(error.kind(), "git_failed");
    let message = error.user_message();
    assert!(message.contains("nothing added to commit"), "{message}");
    assert!(message.contains("../visible.txt"), "{message}");
    assert!(message.contains("[REDACTED]"), "{message}");
    assert!(!message.contains("ghp_abcdefghijklmnop"), "{message}");
    assert!(!message.contains(".labby-state"), "{message}");

    // A warning on stderr does not explain the failure, so it must not
    // take the place of the reason on stdout. The edit keeps the size, so
    // git has to read the file, and with it the attributes it warns about.
    std::fs::write(temp.path().join(".gitattributes"), "!src text\n").unwrap();
    std::fs::write(temp.path().join("src/app.rs"), "fn main() []\n").unwrap();
    let error = commit("src").await.unwrap_err();
    let message = error.user_message();
    assert!(message.contains("warning: "), "{message}");
    assert!(message.contains("no changes added to commit"), "{message}");
}

#[test]
fn git_failure_reason_prefers_a_stderr_error_and_is_never_empty() {
    let status = "exit status: 1";
    assert_eq!(
        git_failure_reason(status, "listing", "fatal: no\n"),
        "fatal: no\n"
    );
    assert_eq!(
        git_failure_reason(status, "nothing to commit\n", " \n"),
        "nothing to commit"
    );
    assert_eq!(
        git_failure_reason(status, "nothing to commit\n", "warning: odd\n"),
        "warning: odd\nnothing to commit"
    );
    assert_eq!(
        git_failure_reason(status, "\n", ""),
        "exit status: 1, with no explanation"
    );
    assert_eq!(
        git_failure_reason(status, "\t.labby-state/\n", ""),
        "exit status: 1, with no explanation"
    );
    assert_eq!(
        git_failure_reason(status, "\t\".labby-state/\\303\\251.json\"\n", ""),
        "exit status: 1, with no explanation"
    );
    assert_eq!(
        git_failure_reason(status, "listing\n", "warning: odd\nerror: no\n"),
        "warning: odd\nerror: no\n"
    );
}

#[test]
fn long_git_failure_reason_keeps_the_final_lines_within_the_stderr_limit() {
    let listing = "\té-file\n".repeat(MAX_GIT_STDERR_BYTES / 4);
    let reason = git_failure_reason(
        "exit status: 1",
        &format!("On branch main\n{listing}\nnothing added to commit\n"),
        "",
    );
    assert!(reason.len() <= MAX_GIT_STDERR_BYTES, "{}", reason.len());
    assert!(reason.starts_with("[earlier output omitted]\n\té-file\n"));
    assert!(reason.ends_with("\nnothing added to commit"));

    let one_line = git_failure_reason("", &"é".repeat(MAX_GIT_STDERR_BYTES), "");
    assert!(one_line.len() <= MAX_GIT_STDERR_BYTES);
    assert!(one_line.ends_with('é'));

    let warnings = "warning: odd\n".repeat(MAX_GIT_STDERR_BYTES / 13);
    let reason = git_failure_reason("", "nothing to commit\n", &warnings);
    assert!(reason.len() <= MAX_GIT_STDERR_BYTES);
    assert!(reason.ends_with("warning: odd\nnothing to commit"));
}
