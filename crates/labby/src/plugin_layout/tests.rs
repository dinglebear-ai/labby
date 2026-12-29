use super::*;

fn file(checkout: &Path, path: &str, body: &str) {
    let path = checkout.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn plugin(dir: &str, skills: &[&str]) -> LocalPlugin {
    LocalPlugin {
        dir: dir.into(),
        skills: skills.iter().map(|path| (*path).into()).collect(),
    }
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
            plugin("kits/bare", &["kits/bare/own"]),
            plugin("", &[".claude/skills"]),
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
