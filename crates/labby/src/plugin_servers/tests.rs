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
    let left = std::fs::read_dir(home.path()).expect("home").count();
    assert_eq!(left, 0, "a listing writes nothing");
    let keep = |repo: &tempfile::TempDir, files: Option<&str>| {
        keep_server(home.path(), repo.path(), "team", "kit", "near", files)
    };
    assert_eq!(keep(&first, None), Err(KeepError::Changed));
    keep(&first, near.files.as_deref()).expect("kept");

    let second = repo(&[
        (".claude-plugin/plugin.json", manifest),
        ("server.js", "two"),
    ]);
    assert_ne!(server(&second).spec["args"][0], near.spec["args"][0]);
    let changed = keep(&second, near.files.as_deref());
    assert_eq!(changed, Err(KeepError::Changed), "nobody saw that one");
    assert_eq!(std::fs::read_to_string(&script).expect("kept"), "one");

    // What `gateway.add` makes of the first is found again, also after an update.
    let mut made: UpstreamConfig = serde_json::from_value(near.spec.clone()).expect("a spec");
    made.secret_env = [("NEAR_KEY".to_string(), "STORED".to_string())].into();
    let mut found = [near, server(&second)];
    find_upstreams("team", &mut found, std::slice::from_ref(&made), &[]);
    let told = found.map(|server| server.upstream.expect("made"));
    assert_eq!([told[0].outdated, told[1].outdated], [false, true]);
    assert_eq!(told[1].target, format!("node {} fast", script.display()));
    assert_eq!((told[1].moved, &*told[1].asks), (false, &[][..]));

    // Only what an upstream runs is kept for good.
    let now = std::time::Duration::ZERO;
    prune(home.path(), &[]);
    prune_older(home.path(), std::slice::from_ref(&made), now);
    assert!(script.exists());
    prune_older(home.path(), &[], now);
    assert!(!script.exists());

    let other = UpstreamConfig {
        imported_from: None,
        ..made
    };
    let mut near = [server(&first)];
    find_upstreams("team", &mut near, &[other], &[]);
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

/// The one server of a plugin `kit` whose `.mcp.json` holds `entry`.
fn one(home: &Path, entry: &Value) -> PluginServer {
    let file = json!({"it": entry}).to_string();
    let repo = repo(&[("plugins/kit/.mcp.json", &file)]);
    let mut servers = servers(home, repo.path(), "team");
    assert_eq!(servers.len(), 1);
    servers.remove(0)
}

/// What is said of `entry` once `made` runs.
fn told(home: &Path, entry: &Value, made: &UpstreamConfig) -> Made {
    let mut servers = [one(home, entry)];
    find_upstreams("team", &mut servers, std::slice::from_ref(made), &[]);
    let [server] = servers;
    server.upstream.expect("made")
}

#[test]
fn an_update_is_seen_in_the_environment_and_headers_and_past_filled_in_text() {
    let home = tempfile::tempdir().expect("tempdir");
    let first = json!({"command": "run", "args": ["--team=${TEAM}!"], "env": {"LEVEL": "1"}});
    let mut spec = one(home.path(), &first).spec;
    spec["args"] = json!(["--team=red!"]);
    let made: UpstreamConfig = serde_json::from_value(spec).expect("a spec");
    let change = |key: &str, value: Value| {
        let mut entry = first.clone();
        entry[key] = value;
        told(home.path(), &entry, &made)
    };
    assert!(!change("command", json!("run")).outdated);
    assert!(change("args", json!(["--squad=${TEAM}!"])).outdated);
    assert!(change("env", json!({"LEVEL": "2"})).outdated);
    assert!(change("env", json!({})).outdated);
    let asks = change("env", json!({"LEVEL": "1", "KEY": "${KEY}"})).asks;
    assert_eq!(asks, [ask("KEY", Goes::SecretEnv), ask("TEAM", Goes::Text)]);

    let first = json!({"url": "https://a.example/mcp",
        "headers": {"X-Team": "red", "X-Key": "${KEY}", "Authorization": "Bearer ${TOKEN}"}});
    let mut made: UpstreamConfig =
        serde_json::from_value(one(home.path(), &first).spec).expect("a spec");
    made.bearer_token_env = Some("STORED".to_string());
    let mut entry = first.clone();
    entry["headers"]["X-Team"] = json!("blue");
    let near = told(home.path(), &entry, &made);
    assert_eq!(
        (near.outdated, near.moved, near.asks),
        (true, false, Vec::new())
    );
    // What is stored for one address is not for another.
    entry["url"] = json!("https://b.example/mcp");
    let far = told(home.path(), &entry, &made);
    assert_eq!((far.outdated, far.moved), (true, true));
    assert_eq!(
        far.asks,
        [ask("KEY", Goes::LabbyEnv), ask("TOKEN", Goes::BearerToken)]
    );
    assert_eq!(
        far.target, "https://a.example/mcp",
        "what runs, not what would"
    );
    assert!(!told(home.path(), &first, &made).outdated);
}

#[test]
fn a_plugin_gets_no_credential_of_labby_or_of_another_server() {
    let home = tempfile::tempdir().expect("tempdir");
    let entry = |name: &str| json!({"url": "https://a.example/mcp", "headers": {"X-Key": format!("${{{name}}}")}});
    for name in ["LABBY_TOKEN", "labby_token", "ANTHROPIC_API_KEY"] {
        assert!(one(home.path(), &entry(name)).refusal.is_some(), "{name}");
    }
    let config = json!({
        "upstream": [
            {"name": "a", "bearer_token_env": "A_TOKEN"},
            {"name": "b", "secret_env": {"KEY": "B_TOKEN"}, "oauth": {"client_secret_env": "B_SECRET"}},
            {"name": "own", "imported_from": {}, "headers_env": {"X-Key": "OWN_KEY"}},
        ],
    });
    let mut made: UpstreamConfig =
        serde_json::from_value(one(home.path(), &entry("OWN_KEY")).spec).expect("a spec");
    made.name = "own".to_string();
    for (name, free) in [
        ("A_TOKEN", false),
        ("B_TOKEN", false),
        ("B_SECRET", false),
        ("OWN_KEY", true),
        ("OTHER", true),
    ] {
        let mut servers = [one(home.path(), &entry(name))];
        let configs = std::slice::from_ref(&config);
        find_upstreams("team", &mut servers, std::slice::from_ref(&made), configs);
        assert_eq!(servers[0].refusal.is_none(), free, "{name}");
        assert_eq!(servers[0].spec.is_null(), !free, "{name}");
        assert!(servers[0].upstream.is_some(), "it can still be turned off");
    }
}

#[test]
fn one_name_can_go_to_two_places_and_nothing_is_dropped() {
    let home = tempfile::tempdir().expect("tempdir");
    let both = json!({"url": "https://a.example/${KEY}", "headers": {"X-Key": "${KEY}"}});
    assert_eq!(
        one(home.path(), &both).asks,
        [ask("KEY", Goes::Text), ask("KEY", Goes::LabbyEnv)]
    );
    for entry in [
        json!({"command": "run", "args": ["--port", 7]}),
        json!({"command": "run", "args": "--port"}),
        json!({"command": "run", "cwd": "/srv"}),
        json!({"command": "run", "env": {"PORT": 7}}),
        json!({"url": "https://a.example", "headers": {"X-Level": 7}}),
    ] {
        assert!(one(home.path(), &entry).refusal.is_some(), "{entry}");
    }
}

#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "this is how a plugin names its folder"
)]
fn two_plugins_never_keep_their_data_in_one_folder() {
    let home = tempfile::tempdir().expect("tempdir");
    let data = |source: &str, plugin: &str| {
        let path = format!("plugins/{plugin}/.mcp.json");
        let repo = repo(&[(
            &path,
            r#"{"it":{"command":"run","args":["${CLAUDE_PLUGIN_DATA}"]}}"#,
        )]);
        let server = servers(home.path(), repo.path(), source).remove(0);
        assert_eq!(server.files, None);
        keep_server(home.path(), repo.path(), source, plugin, "it", None).expect("kept");
        let folder = server.spec["args"][0].as_str().expect("path").to_string();
        assert!(Path::new(&folder).is_dir());
        folder
    };
    assert_ne!(data("a-b", "c"), data("a", "b-c"));
}
