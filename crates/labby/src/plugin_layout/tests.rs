use super::*;

fn file(checkout: &Path, path: &str, body: &str) {
    let path = checkout.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn plugin(dir: &str, skills: &[&str]) -> (String, Vec<String>) {
    let skills = skills.iter().map(|path| (*path).into()).collect();
    (dir.into(), skills)
}

/// The folder and skills of each plugin.
fn local_plugins(checkout: &Path) -> Vec<(String, Vec<String>)> {
    let plugins = super::local_plugins(checkout).into_iter();
    plugins.map(|plugin| (plugin.dir, plugin.skills)).collect()
}

#[test]
fn reads_local_plugins_of_every_manifest_and_skips_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(local_plugins(dir.path()), []);
    file(
        dir.path(),
        ".claude-plugin/marketplace.json",
        r#"{"metadata":{"pluginRoot":"./kits"},"plugins":[
            {"source":"bare"},
            {"source":"./kits/dotted","skills":"./more/"},
            {"source":"./","skills":["./skills/one", 7, "/etc", "../up", "C:x"]},
            {"source":"../outside"},
            {"source":"/etc"},
            {"source":{"source":"github","repo":"acme/far"}},
            {"source":{"source":"git-subdir","url":"https://example.invalid/x.git","path":"kits/bare"}},
            {"name":"no source"},
            "not an object"
        ]}"#,
    );
    file(
        dir.path(),
        ".agents/plugins/marketplace.json",
        r#"{"plugins":[{"source":{"source":"local","path":"./kits/bare"}}]}"#,
    );
    file(
        dir.path(),
        "kits/bare/.claude-plugin/plugin.json",
        r#"{"skills":"./own"}"#,
    );
    file(
        dir.path(),
        ".claude-plugin/plugin.json",
        r#"{"skills":["./.claude/skills/"]}"#,
    );
    assert_eq!(
        local_plugins(dir.path()),
        [
            plugin("kits/bare", &["kits/bare/own"]),
            plugin("kits/dotted", &["kits/dotted/more"]),
            // The top level is a plugin itself, so its own manifest counts too.
            plugin("", &["skills/one", ".claude/skills"]),
        ]
    );
}

#[test]
fn a_broken_oversized_or_linked_manifest_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = ".claude-plugin/marketplace.json";
    let valid = r#"{"plugins":[{"source":"./a"}]}"#;
    file(dir.path(), path, "{ not json");
    assert_eq!(local_plugins(dir.path()), []);
    let padding = " ".repeat(MAX_MANIFEST_BYTES as usize);
    file(dir.path(), path, &format!("{valid}{padding}"));
    assert_eq!(local_plugins(dir.path()), []);
    file(dir.path(), path, valid);
    assert_eq!(local_plugins(dir.path()), [plugin("a", &[])]);
    std::fs::rename(dir.path().join(path), dir.path().join("elsewhere.json")).unwrap();
    std::os::unix::fs::symlink("../elsewhere.json", dir.path().join(path)).unwrap();
    assert_eq!(local_plugins(dir.path()), []);
}

#[test]
fn names_and_agents_come_from_the_manifests() {
    let dir = tempfile::tempdir().unwrap();
    file(
        dir.path(),
        ".claude-plugin/marketplace.json",
        r#"{"plugins":[
            {"name":"listed","source":"./a","agents":["./extra/one.md","../up.md"]},
            {"name":"entry-only","source":"./b","agents":"./two.md"},
            {"name":"codex","source":"./c"}
        ]}"#,
    );
    file(
        dir.path(),
        "a/.claude-plugin/plugin.json",
        r#"{"name":"own","agents":["./own/three.md"]}"#,
    );
    file(dir.path(), "b/two.md", "");
    file(
        dir.path(),
        "c/.codex-plugin/plugin.json",
        r#"{"name":"for-codex"}"#,
    );
    let found = super::local_plugins(dir.path()).into_iter();
    let found: Vec<_> = found
        .map(|plugin| {
            (
                plugin.name.unwrap(),
                plugin.agents.only,
                plugin.agents.files,
            )
        })
        .collect();
    let paths = |paths: &[&str]| paths.iter().map(|path| (*path).to_string()).collect();
    assert_eq!(
        found,
        [
            (
                "own".to_string(),
                true,
                paths(&["a/own/three.md", "a/extra/one.md"])
            ),
            ("entry-only".to_string(), true, paths(&["b/two.md"])),
            ("for-codex".to_string(), false, paths(&[])),
        ]
    );
    let all = all_plugins(dir.path());
    assert_eq!(
        all.last().map(|last| (&*last.dir, &last.name)),
        Some(("", &None))
    );
}

#[test]
fn a_marketplace_names_plugins_of_other_repositories() {
    let dir = tempfile::tempdir().unwrap();
    file(
        dir.path(),
        ".claude-plugin/marketplace.json",
        r#"{"plugins":[
            {"name":"here","source":"./plugins/here"},
            {"name":"short","description":"Short","category":"tools","source":{"source":"github","repo":"acme/short","ref":"v1"}},
            {"name":"sub","source":{"source":"git-subdir","url":"https://git.example/acme/many.git","path":"./plugins/sub","ref":"main","sha":"0123456789012345678901234567890123456789"}},
            {"name":"ssh","source":{"source":"url","url":"git@git.example:acme/one.git"}},
            {"name":"login","source":{"source":"url","url":"https://me:secret@git.example/x.git"}},
            {"name":"local","source":{"source":"url","url":"/etc"}},
            {"name":"file","source":{"source":"url","url":"file:///etc"}},
            {"name":"helper","source":{"source":"url","url":"ext::sh -c x"}},
            {"name":"option","source":{"source":"url","url":"--upload-pack=x"}},
            {"name":"up","source":{"source":"git-subdir","url":"acme/many","path":"../up"}},
            {"name":"package","source":{"source":"npm","package":"x"}}
        ]}"#,
    );
    file(
        dir.path(),
        ".agents/plugins/marketplace.json",
        r#"{"plugins":[{"name":"short","source":{"source":"url","url":"https://git.example/other.git"}}]}"#,
    );
    let plugin = |name: &str, url: &str, git_ref: Option<&str>, root: &str| RemotePlugin {
        name: name.to_string(),
        description: (name == "short").then(|| "Short".to_string()),
        category: (name == "short").then(|| "tools".to_string()),
        about: About {
            description: (name == "short").then(|| "Short".to_string()),
            ..About::default()
        },
        url: url.to_string(),
        git_ref: git_ref.map(str::to_string),
        root: root.to_string(),
    };
    let sha = "0123456789012345678901234567890123456789";
    assert_eq!(
        remote_plugins(dir.path()),
        [
            plugin("short", "https://github.com/acme/short.git", Some("v1"), ""),
            plugin(
                "sub",
                "https://git.example/acme/many.git",
                Some(sha),
                "plugins/sub"
            ),
            plugin("ssh", "git@git.example:acme/one.git", None, ""),
        ]
    );
}

#[test]
fn a_manifest_cannot_make_one_plugin_be_read_without_end() {
    let dir = tempfile::tempdir().unwrap();
    let list = |entry: &str, times: usize| {
        let entries = vec![entry; times].join(",");
        let manifest = format!(r#"{{"plugins":[{entries}]}}"#);
        file(dir.path(), ".claude-plugin/marketplace.json", &manifest);
    };
    list(r#"{"source":"./"}"#, 60_000);
    assert_eq!(local_plugins(dir.path()).len(), 1, "it adds nothing again");
    list(r#"{"source":"./","skills":["./a"]}"#, 30_000);
    assert_eq!(local_plugins(dir.path()).len(), MAX_PLUGINS);
    // The repository itself is read all the same.
    list(r#"{"source":"./kit","skills":["./a"]}"#, 20_000);
    let all = all_plugins(dir.path());
    assert_eq!(all.len(), MAX_PLUGINS + 1);
    assert_eq!(all.last().unwrap().dir, "");

    let paths = vec![r#""./a""#; 100_000].join(",");
    let many = |map: &str| format!(r#"{{"skills":[{paths}],"mcpServers":{{{map}}}}}"#);
    let names: Vec<_> = (0..MAX_SERVERS + 5)
        .map(|at| format!(r#""s{at}":{{}}"#))
        .collect();
    file(
        dir.path(),
        ".claude-plugin/plugin.json",
        &many(&names.join(",")),
    );
    list(r#"{"source":"./"}"#, 1);
    let plugin = super::local_plugins(dir.path()).remove(0);
    assert_eq!(plugin.skills.len(), MAX_PATHS);
    assert_eq!(servers(dir.path(), &plugin).len(), MAX_SERVERS);
    let large = "x".repeat(MAX_SERVER_BYTES);
    let map = format!(r#""large":{{"command":"{large}"}},"small":{{"command":"x"}}"#);
    file(dir.path(), ".claude-plugin/plugin.json", &many(&map));
    let left = servers(dir.path(), &plugin);
    assert_eq!(
        left.iter().map(|(name, _)| &**name).collect::<Vec<_>>(),
        ["small"]
    );
}
