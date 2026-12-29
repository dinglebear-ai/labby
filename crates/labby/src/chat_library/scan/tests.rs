use std::fs;

use super::*;

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn agent(name: &str) -> String {
    format!("---\nname: {name}\ndescription: {name} does it\n---\nDo it.\n")
}

fn codex(name: &str) -> String {
    format!(
        "name = \"{name}\"\ndescription = \"{name} for Codex\"\ndeveloper_instructions = \"Do.\"\n"
    )
}

/// `plugin:name path [codex path]` of each.
fn found(root: &Path) -> Vec<String> {
    let line = |agent: &FoundAgent| {
        let codex = agent.codex.as_ref().filter(|_| agent.markdown.is_some());
        let codex = codex.map(|file| format!(" {}", file.path));
        format!(
            "{}:{} {}{}",
            agent.plugin,
            agent.name,
            agent.path(),
            codex.unwrap_or_default()
        )
    };
    agents(root, "team", &all_plugins(root))
        .iter()
        .map(line)
        .collect()
}

#[test]
fn a_repository_of_plain_agents_goes_by_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "agents/README.md", "# How to write one\n");
    write(root, "agents/reviewer.md", &agent("reviewer"));
    write(root, "agents/web/Style Guide.md", &agent("Style Guide!"));
    write(root, ".claude/agents/reviewer.md", &agent("reviewer"));
    write(root, ".claude/agents/planner.md", &agent("planner"));
    write(root, ".codex/agents/planner.toml", &codex("planner"));
    assert_eq!(
        found(root),
        [
            "team:Style-Guide agents/web/Style Guide.md",
            "team:planner .claude/agents/planner.md .codex/agents/planner.toml",
            "team:reviewer agents/reviewer.md",
        ]
    );
}

#[test]
fn plugins_keep_their_own_and_a_built_one_finds_its_codex_version_in_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        ".claude-plugin/marketplace.json",
        r#"{"name":"m","plugins":[{"name":"kit","source":"./dist/plugins/kit"},{"name":"far","source":{"source":"github","repo":"a/b"}}]}"#,
    );
    write(
        root,
        "dist/plugins/kit/agents/sec-review.md",
        &agent("sec-review"),
    );
    write(
        root,
        "plugins/kit/.apm/agents/sec-review.agent.md",
        &agent("sec-review"),
    );
    write(
        root,
        "plugins/kit/.apm/agents/codex/sec.toml",
        &codex("sec_review"),
    );
    write(root, "plugins/kit/.apm/agents/codex/bad.toml", "name = 1");
    write(root, "plugins/other/codex-agents/only.toml", &codex("only"));
    write(root, "agents/loose.md", &agent("loose"));
    assert_eq!(
        found(root),
        [
            "kit:sec-review dist/plugins/kit/agents/sec-review.md plugins/kit/.apm/agents/codex/sec.toml",
            "other:only plugins/other/codex-agents/only.toml",
            "team:loose agents/loose.md",
        ]
    );
}

#[test]
fn a_manifest_that_names_agents_leaves_the_default_folder_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "plugins/kit/.claude-plugin/plugin.json",
        r#"{"name":"The Kit","agents":["./custom/one.md","./more"]}"#,
    );
    write(root, "plugins/kit/custom/one.md", &agent("one"));
    write(root, "plugins/kit/more/two.md", &agent("two"));
    write(root, "plugins/kit/agents/default.md", &agent("default"));
    assert_eq!(
        found(root),
        [
            "The-Kit:one plugins/kit/custom/one.md",
            "The-Kit:two plugins/kit/more/two.md",
        ]
    );
}

#[test]
fn nothing_outside_the_checkout_is_read() {
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.md", &agent("secret"));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("agents")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.md"), root.join("agents/a.md")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("agents/dir")).unwrap();
    write(
        root,
        ".claude-plugin/plugin.json",
        r#"{"name":"kit","agents":["../secret.md","/etc/x.md","./agents/a.md"]}"#,
    );
    assert_eq!(found(root), Vec::<String>::new());
}

#[test]
fn names_are_made_safe() {
    assert_eq!(plain_name("a b/../c").as_deref(), Some("a-b-c"));
    assert_eq!(plain_name("  -- "), None);
    assert_eq!(plain_name("..").as_deref(), None);
    assert_eq!(plain_name(&"x".repeat(200)).unwrap().len(), 64);
}
