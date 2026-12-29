use serde_json::json;

use super::*;

fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("tempdir");
    for (path, text) in files {
        write(&repo.path().join(path), text.as_bytes()).expect("write");
    }
    repo
}

fn ask(name: &str, goes_to: Goes) -> Ask {
    Ask {
        name: name.to_string(),
        goes_to,
    }
}

#[test]
fn a_remote_server_asks_for_its_address_and_token() {
    let repo = repo(&[(
        "plugins/kit/.mcp.json",
        r#"{"mcpServers":{"far one":{"type":"http","url":"${FAR_URL}/mcp",
            "headers":{"Authorization":"Bearer ${FAR_TOKEN}","X-Team":"red","X-Key":"${FAR_KEY}"}}}}"#,
    )]);
    let home = tempfile::tempdir().expect("tempdir");
    let mut servers = servers(home.path(), repo.path(), "team");
    assert_eq!(servers.len(), 1);
    let at = servers[0].spec["imported_from"]["imported_at"].take();
    assert!(at.is_string());
    assert_eq!(
        servers[0].spec,
        json!({
            "name": "far-one",
            "url": "${FAR_URL}/mcp",
            "headers": {"X-Team": "red"},
            "headers_env": {"X-Key": "FAR_KEY"},
            "imported_from": {"client": "plugin", "path": "team/kit", "server_name": "far one", "imported_at": null},
        })
    );
    assert_eq!(
        servers[0].asks,
        [
            ask("FAR_KEY", Goes::LabbyEnv),
            ask("FAR_TOKEN", Goes::BearerToken),
            ask("FAR_URL", Goes::Text),
        ]
    );
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "this is how a plugin writes a default"
)]
fn a_local_server_runs_a_copy_that_an_update_does_not_change() {
    let manifest = r#"{"name":"kit","mcpServers":{"near":{"command":"node",
        "args":["${CLAUDE_PLUGIN_ROOT}/server.js","${MODE:-fast}"],
        "env":{"LEVEL":"3","NEAR_KEY":"${KEY}"}}}}"#;
    let first = repo(&[
        (".claude-plugin/plugin.json", manifest),
        ("server.js", "one"),
    ]);
    let home = tempfile::tempdir().expect("tempdir");
    let server = |repo: &tempfile::TempDir| {
        let mut servers = servers(home.path(), repo.path(), "team");
        assert_eq!(servers.len(), 1);
        servers.remove(0)
    };
    let near = server(&first);
    assert_eq!(near.refusal, None);
    assert_eq!(near.asks, [ask("NEAR_KEY", Goes::SecretEnv)]);
    assert_eq!(near.spec["env"], json!({"LEVEL": "3"}));
    assert_eq!(near.spec["args"][1], "fast");
    let script = PathBuf::from(near.spec["args"][0].as_str().expect("path"));
    assert!(script.starts_with(home.path().join(FILES_DIR)));

    let second = repo(&[
        (".claude-plugin/plugin.json", manifest),
        ("server.js", "two"),
    ]);
    assert_ne!(server(&second).spec["args"][0], near.spec["args"][0]);
    assert_eq!(std::fs::read_to_string(&script).expect("kept"), "one");

    // What `gateway.add` makes of the first is found again, also after an update.
    let made: UpstreamConfig = serde_json::from_value(near.spec.clone()).expect("a spec");
    let mut found = [near, server(&second)];
    find_upstreams(&mut found, std::slice::from_ref(&made));
    let outdated = found.map(|server| server.upstream.expect("made").outdated);
    assert_eq!(outdated, [false, true]);

    let other = UpstreamConfig {
        imported_from: None,
        ..made
    };
    let mut near = [server(&first)];
    find_upstreams(&mut near, &[other]);
    assert_eq!(near[0].upstream, None);
    assert_eq!(near[0].spec["name"], "kit-near");
}

#[test]
fn what_labby_cannot_run_is_listed_with_the_reason() {
    let repo = repo(&[(
        "plugins/kit/.mcp.json",
        r#"{"a":{"type":"sse","url":"https://a.example"},
            "b":{"url":"https://b.example","headers":{"Authorization":"Bearer secret"}},
            "c":{}}"#,
    )]);
    let home = tempfile::tempdir().expect("tempdir");
    let servers = servers(home.path(), repo.path(), "team");
    assert_eq!(servers.len(), 3);
    for server in &servers {
        assert!(server.refusal.is_some(), "{}", server.name);
        assert_eq!(server.spec, Value::Null);
    }
    let text = serde_json::to_string(&servers).expect("json");
    assert!(!text.contains("secret"));
}

#[test]
fn a_text_answer_does_not_hide_an_updated_script() {
    let plugin = repo(&[(
        ".mcp.json",
        r#"{"notes":{"command":"node","args":["notes.js","${PROJECT}"]}}"#,
    )]);
    let home = tempfile::tempdir().unwrap();
    let mut listed = servers(home.path(), plugin.path(), "team");
    let mut made: UpstreamConfig = serde_json::from_value(listed[0].spec.clone()).unwrap();
    made.args[1] = "studio".into();
    find_upstreams(&mut listed, std::slice::from_ref(&made));
    assert!(!listed[0].upstream.as_ref().unwrap().outdated);
    made.args[0] = "previous/notes.js".into();
    find_upstreams(&mut listed, &[made]);
    assert!(listed[0].upstream.as_ref().unwrap().outdated);
}
