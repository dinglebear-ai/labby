//! How a command ended, which ACP v1 agents tell in the `_meta` of its call.

use super::*;

const T: &str = "one";

/// The call of a turn that sent these updates, the first of them the call.
async fn shown(updates: Vec<Value>) -> Value {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    for (at, mut update) in updates.into_iter().enumerate() {
        update["toolCallId"] = json!(T);
        update["sessionUpdate"] = json!(if at == 0 {
            "tool_call"
        } else {
            "tool_call_update"
        });
        if at == 0 {
            update["title"] = json!("cargo test");
            update["kind"] = json!("execute");
        }
        f.update(update).await;
    }
    calls_of(&f).pop().unwrap()
}

fn printed(data: &str) -> Value {
    json!({"status": "in_progress",
        "_meta": {"terminal_output": {"terminal_id": T, "data": data}}})
}

fn exit(code: Value, signal: Value) -> Value {
    json!({"_meta": {"terminal_exit": {"terminal_id": T, "exit_code": code, "signal": signal}}})
}

fn ended(status: &str, mut update: Value) -> Value {
    update["status"] = json!(status);
    update
}

fn texts(call: &Value) -> Vec<&str> {
    let blocks = call["content"].as_array().map(Vec::as_slice);
    let texts = blocks.unwrap_or_default().iter();
    texts.filter_map(|block| block["text"].as_str()).collect()
}

#[tokio::test]
async fn a_failed_command_ends_its_output_with_the_code() {
    let two = || exit(json!(2), Value::Null);
    // Codex: all of the output, then the exit with the end of the call.
    let call = shown(vec![printed("no such file\n"), ended("failed", two())]).await;
    assert_eq!(texts(&call), ["no such file\n[exit code 2]"], "{call}");
    // The output is in the content, so the error is short.
    assert_eq!(call["error"]["message"], "Exit code 2");
    // Ahead of the last output.
    let call = shown(vec![
        printed("a\n"),
        two(),
        printed("b\n"),
        ended("failed", json!({})),
    ])
    .await;
    assert_eq!(texts(&call), ["a\nb\n[exit code 2]"], "{call}");
    // Claude: with the output and the end, all in one.
    let mut all = printed("a");
    all["_meta"]["terminal_exit"] = two()["_meta"]["terminal_exit"].clone();
    let call = shown(vec![json!({"status": "pending"}), ended("failed", all)]).await;
    assert_eq!(texts(&call), ["a\n[exit code 2]"], "{call}");
    // Without a word.
    let call = shown(vec![
        ended("in_progress", json!({})),
        ended("failed", two()),
    ])
    .await;
    assert_eq!(texts(&call), ["[exit code 2]"], "{call}");
}

#[tokio::test]
async fn the_exit_shows_while_the_call_goes_on() {
    let call = shown(vec![printed("a\n"), exit(json!(2), Value::Null)]).await;
    assert_eq!(call["status"], "running", "{call}");
    assert_eq!(texts(&call), ["a\n[exit code 2]"], "{call}");
}

#[tokio::test]
async fn a_signal_is_named_and_a_good_end_is_not() {
    let killed = exit(Value::Null, json!("SIGKILL"));
    let call = shown(vec![printed("a\n"), ended("failed", killed)]).await;
    assert_eq!(texts(&call), ["a\n[stopped by SIGKILL]"], "{call}");
    assert_eq!(call["error"]["message"], "Stopped by SIGKILL");
    let fine = exit(json!(0), Value::Null);
    let call = shown(vec![printed("a\n"), ended("completed", fine)]).await;
    assert_eq!(texts(&call), ["a\n"], "{call}");
    // One that says neither, and one of another terminal.
    let mut other = exit(json!(2), Value::Null);
    other["_meta"]["terminal_exit"]["terminal_id"] = json!("else");
    for odd in [exit(Value::Null, Value::Null), other] {
        let call = shown(vec![printed("a\n"), ended("completed", odd)]).await;
        assert_eq!(texts(&call), ["a\n"], "{call}");
    }
}

#[tokio::test]
async fn an_exit_that_is_told_already_is_not_told_twice() {
    let two = exit(json!(2), Value::Null);
    let call = shown(vec![
        printed("a\n[exit code 2]\n"),
        ended("failed", two.clone()),
    ])
    .await;
    assert_eq!(texts(&call), ["a\n[exit code 2]"], "{call}");
    // Claude's adapter knows only that it failed, and Claude the code.
    let mut claude = printed("Exit code 7\nboom\n");
    claude["_meta"]["claudeCode"] = json!({"toolName": "Bash"});
    let one = exit(json!(1), Value::Null);
    let call = shown(vec![claude, ended("failed", one)]).await;
    assert_eq!(texts(&call), ["Exit code 7\nboom\n[exit code 7]"], "{call}");
    assert_eq!(call["error"]["message"], "Exit code 7");
    // What the call shows of itself is its output, wherever it came from.
    let mut own = ended("failed", two.clone());
    own["content"] = json!([{"type": "content", "content": {"type": "text", "text": "own"}}]);
    let call = shown(vec![printed("a\n"), own]).await;
    assert_eq!(texts(&call), ["own\n[exit code 2]"], "{call}");
    let mut raw = ended("failed", two);
    raw["rawOutput"] = json!("only here");
    let call = shown(vec![ended("in_progress", json!({})), raw]).await;
    assert_eq!(texts(&call), ["only here\n[exit code 2]"], "{call}");
}

#[tokio::test]
async fn a_long_output_is_cut_and_keeps_its_exit() {
    let two = exit(json!(2), Value::Null);
    let call = shown(vec![printed(&"x".repeat(30_000)), ended("failed", two)]).await;
    let shown = texts(&call)[0];
    assert!(shown.ends_with("x\n[truncated]\n[exit code 2]"), "{call}");
    assert!(shown.len() < 21_000);
}

/// As `provider/v2.rs` passes on the terminal of a v2 agent.
#[tokio::test]
async fn an_exit_in_the_content_is_the_error_too() {
    let block = |text: &str| json!({"type": "content", "content": {"type": "text", "text": text}});
    for (shown, error) in [
        ("boom\n[exit code -1]", "Exit code -1"),
        ("boom\n[stopped by SIGTERM]", "Stopped by SIGTERM"),
        (
            "[exit code 3] is what it said",
            "[exit code 3] is what it said",
        ),
        ("[exit code x]", "[exit code x]"),
    ] {
        let mut update = ended("failed", json!({}));
        update["content"] = json!([block(shown)]);
        let call = self::shown(vec![ended("in_progress", json!({})), update]).await;
        assert_eq!(texts(&call), [shown], "{call}");
        assert_eq!(call["error"]["message"], error);
    }
}

/// Another agent's code is the code, whatever its command printed.
#[tokio::test]
async fn only_claudes_first_line_can_tell_the_code() {
    let one = exit(json!(1), Value::Null);
    let call = shown(vec![printed("Exit code 7\nboom\n"), ended("failed", one)]).await;
    assert_eq!(texts(&call), ["Exit code 7\nboom\n[exit code 1]"], "{call}");
    assert_eq!(call["error"]["message"], "Exit code 1");
}

/// A file that a failed tool shows can end like a command's output.
#[tokio::test]
async fn only_a_command_ends_with_a_code() {
    let mut update = ended("failed", json!({"kind": "read"}));
    let shown = "a log\n[exit code 2]";
    update["content"] = json!([{"type": "content", "content": {"type": "text", "text": shown}}]);
    let call = self::shown(vec![ended("in_progress", json!({})), update.clone()]).await;
    assert_eq!(call["error"]["message"], shown, "{call}");
    // Unless its agent says that there was one.
    update["_meta"] = exit(json!(2), Value::Null)["_meta"].clone();
    let call = self::shown(vec![ended("in_progress", json!({})), update]).await;
    assert_eq!(call["error"]["message"], "Exit code 2", "{call}");
}
