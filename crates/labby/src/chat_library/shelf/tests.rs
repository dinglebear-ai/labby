use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use super::*;

fn write_file(root: &Path, path: &str, text: &str) {
    write(&root.join(path), text.as_bytes()).unwrap();
}

fn agent(name: &str, more: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {name} does it\n{more}---\n{body}\n")
}

fn checkout(source: &str, dir: &Path, expose: &[&str]) -> Checkout {
    Checkout {
        source: source.to_owned(),
        dir: dir.to_owned(),
        expose: expose.iter().map(|one| (*one).to_owned()).collect(),
    }
}

fn library(shelf: &Shelf, provider: ProviderKind, codex_home: &Path) -> Vec<LibraryPlugin> {
    shelf.library(LibraryUser {
        linked_agents: &[],
        provider,
        codex_home: Some(codex_home),
        directories: &[],
    })
}

/// `name status codex-name` of each subagent of a source.
fn listed(shelf: &Shelf, source: &str) -> Vec<String> {
    let line = |agent: &SourceAgent| {
        let codex = agent.codex_name.as_deref().unwrap_or("-");
        format!("{}:{} {} {codex}", agent.plugin, agent.name, agent.status)
    };
    shelf.agents_of(source).iter().map(line).collect()
}

#[test]
fn claude_gets_an_exposed_agent_as_it_is_and_codex_a_converted_one() {
    let (home, repo, codex_home) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let root = repo.path();
    let text = agent("sec", "tools: Read, Grep\nmodel: opus\n", "Look closely.");
    write_file(root, "plugins/kit/agents/sec.md", &text);
    write_file(
        root,
        "plugins/kit/agents/other.md",
        &agent("other", "", "x"),
    );
    write_file(root, "plugins/kit/hooks/hooks.json", "{}");
    let shelf = Shelf::make(home.path(), vec![checkout("team", root, &["kit:sec"])]);
    assert_eq!(
        listed(&shelf, "team"),
        ["kit:other off -", "kit:sec exposed sec"]
    );
    assert_eq!(shelf.agents_of("team")[1].codex_lost, ["model", "tools"]);

    let claude = library(&shelf, ProviderKind::Claude, codex_home.path());
    let folder = claude[0].folder.as_deref().unwrap();
    assert_eq!(
        fs::read_to_string(folder.join("agents/sec.md")).unwrap(),
        text
    );
    assert_eq!(fs::read_dir(folder.join("agents")).unwrap().count(), 1);
    assert!(!folder.join("hooks").exists(), "nothing of it runs");
    let manifest = fs::read_to_string(folder.join(".claude-plugin/plugin.json")).unwrap();
    assert!(manifest.contains(r#""name":"kit""#), "{manifest}");
    assert_eq!(claude[0].uri, "labby-source:/team/plugins/kit");
    let shown = &claude[0].agents[0];
    assert_eq!(shown.name, "kit:sec");
    assert_eq!(shown.uri, "labby-source:/team/plugins/kit/agents/sec.md");
    assert_eq!(shown.tools.as_deref().unwrap(), ["Read", "Grep"]);
    assert_eq!(claude[0].notes, Vec::<String>::new());

    let codex = library(&shelf, ProviderKind::Codex, codex_home.path());
    let shown = &codex[0].agents[0];
    assert_eq!((shown.name.as_str(), &shown.tools), ("sec", &None));
    let file = fs::read_to_string(shown.codex_file.as_ref().unwrap()).unwrap();
    let file: toml::Table = file.parse().unwrap();
    assert_eq!(
        file["developer_instructions"].as_str(),
        Some("Look closely.")
    );
    assert_eq!(
        codex[0].notes,
        ["sec: its tool limits do not apply in Codex."]
    );
    let custom = ProviderKind::from_name("mine").unwrap();
    assert_eq!(library(&shelf, custom, codex_home.path()), Vec::new());
}

#[test]
fn a_codex_version_in_the_repository_is_used_as_it_is() {
    let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let native = "name = \"sec_review\"\ndescription = \"d\"\nsandbox_mode = \"read-only\"\ndeveloper_instructions = \"\"\"\nLook.\"\"\"\n# kept\n";
    write_file(
        repo.path(),
        "agents/sec-review.md",
        &agent("sec-review", "tools: Read\n", "x"),
    );
    write_file(repo.path(), ".codex/agents/sec.toml", native);
    let shelf = Shelf::make(home.path(), vec![checkout("team", repo.path(), &["*"])]);
    let shown = &shelf.agents_of("team")[0];
    assert!(shown.codex_native && shown.codex_lost.is_empty());
    let codex = library(&shelf, ProviderKind::Codex, home.path());
    assert_eq!(codex[0].agents[0].name, "sec_review");
    let file = codex[0].agents[0].codex_file.as_ref().unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), native);
    assert_eq!(codex[0].notes, Vec::<String>::new());
}

#[test]
fn an_agent_that_refers_to_its_plugins_files_gets_a_copy_of_them() {
    let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let kit = repo.path().join("plugins/kit");
    let text = agent("run", "", "Run ${CLAUDE_PLUGIN_ROOT}/scripts/a.sh now.");
    write_file(&kit, "agents/run.md", &text);
    write_file(&kit, "scripts/a.sh", "#!/bin/sh\n");
    fs::set_permissions(kit.join("scripts/a.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", kit.join("scripts/link")).unwrap();
    let make = || Shelf::make(home.path(), vec![checkout("team", repo.path(), &["*"])]);
    let shelf = make();
    let claude = library(&shelf, ProviderKind::Claude, home.path());
    let folder = claude[0].folder.clone().unwrap();
    let run = fs::read_to_string(folder.join("agents/run.md")).unwrap();
    let script = run
        .split("Run ")
        .nth(1)
        .unwrap()
        .split(" now")
        .next()
        .unwrap();
    let mode = fs::metadata(script).unwrap().permissions().mode();
    assert_ne!(mode & 0o100, 0, "{script}");
    assert!(!Path::new(script).with_file_name("link").exists());
    let codex = library(&shelf, ProviderKind::Codex, home.path());
    let file = fs::read_to_string(codex[0].agents[0].codex_file.as_ref().unwrap()).unwrap();
    assert!(file.contains(script), "{file}");

    // The same files give the same folder, and a change gives another.
    assert_eq!(library(&make(), ProviderKind::Claude, home.path()), claude);
    write_file(&kit, "scripts/a.sh", "#!/bin/sh\necho\n");
    let changed = library(&make(), ProviderKind::Claude, home.path());
    assert_ne!(changed[0].folder.as_ref(), Some(&folder));
    assert!(
        folder.join("agents/run.md").exists(),
        "a chat may still use it"
    );
}

#[test]
fn a_plugin_too_large_to_copy_says_so() {
    let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_file(
        repo.path(),
        "agents/run.md",
        &agent("run", "", "See ${CLAUDE_PLUGIN_ROOT}/x."),
    );
    for at in 0..=MAX_FILES {
        write_file(repo.path(), &format!("many/{at}"), "");
    }
    let shelf = Shelf::make(home.path(), vec![checkout("team", repo.path(), &["*"])]);
    let claude = library(&shelf, ProviderKind::Claude, home.path());
    assert_eq!(claude[0].agents.len(), 1);
    assert_eq!(claude[0].notes.len(), 1);
    assert_eq!(shelf.agents_of("team")[0].notes.len(), 1);
}

#[test]
fn names_that_clash_are_kept_apart() {
    let home = tempfile::tempdir().unwrap();
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_file(
        first.path(),
        "plugins/kit/agents/sec.md",
        &agent("sec", "", "x"),
    );
    write_file(
        first.path(),
        "plugins/web/agents/sec.md",
        &agent("sec", "", "x"),
    );
    write_file(
        first.path(),
        "plugins/web/agents/worker.md",
        &agent("worker", "", "x"),
    );
    write_file(
        second.path(),
        "plugins/kit/agents/sec.md",
        &agent("sec", "", "x"),
    );
    write_file(
        second.path(),
        "plugins/kit/agents/new.md",
        &agent("new", "", "x"),
    );
    write_file(
        second.path(),
        "plugins/kit/agents/empty.md",
        &agent("empty", "", ""),
    );
    let shelf = Shelf::make(
        home.path(),
        vec![
            checkout("one", first.path(), &["*"]),
            checkout("two", second.path(), &["*"]),
        ],
    );
    assert_eq!(
        listed(&shelf, "one"),
        [
            "kit:sec exposed sec",
            "web:sec exposed web-sec",
            "web:worker exposed web-worker",
        ]
    );
    assert_eq!(
        listed(&shelf, "two"),
        [
            "kit:empty exposed -",
            "kit:new exposed new",
            "kit:sec shadowed -",
        ]
    );
    let claude = library(&shelf, ProviderKind::Claude, home.path());
    let names: Vec<_> = claude.iter().map(|plugin| plugin.name.as_str()).collect();
    assert_eq!(names, ["kit", "web", "kit-two"]);
}

#[test]
fn a_persons_own_codex_agents_stay() {
    let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for name in ["one", "two", "three", "four"] {
        write_file(
            repo.path(),
            &format!("agents/{name}.md"),
            &agent(name, "", "x"),
        );
    }
    let shelf = Shelf::make(home.path(), vec![checkout("team", repo.path(), &["*"])]);
    let role = |name: &str| {
        format!("name = \"{name}\"\ndescription = \"d\"\ndeveloper_instructions = \"i\"\n")
    };
    let codex_home = tempfile::tempdir().unwrap();
    write_file(codex_home.path(), "agents/deep/a.toml", &role("one"));
    write_file(
        codex_home.path(),
        "config.toml",
        "[agents]\nmax_threads = 3\n[agents.two]\ndescription = \"d\"\n",
    );
    let project = tempfile::tempdir().unwrap();
    fs::create_dir(project.path().join(".git")).unwrap();
    write_file(project.path(), ".codex/agents/b.toml", &role("three"));
    let inside = project.path().join("src/deep");
    fs::create_dir_all(&inside).unwrap();
    let plugins = shelf.library(LibraryUser {
        linked_agents: &[],
        provider: ProviderKind::Codex,
        codex_home: Some(codex_home.path()),
        directories: &[inside],
    });
    let names: Vec<_> = plugins[0].agents.iter().map(|agent| &agent.name).collect();
    assert_eq!(names, ["four"]);
    assert_eq!(plugins[0].notes.len(), 3, "{:?}", plugins[0].notes);
}

#[test]
fn startup_removes_only_what_nothing_uses() {
    let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_file(repo.path(), "agents/one.md", &agent("one", "", "x"));
    let old = home.path().join(LIBRARY_DIR).join("old");
    fs::create_dir_all(&old).unwrap();
    refresh(home.path(), vec![checkout("team", repo.path(), &["*"])]);
    prune(home.path());
    assert!(!old.exists());
    let given = library(&current(), ProviderKind::Claude, home.path());
    assert!(given[0].folder.as_ref().unwrap().exists());
    refresh(home.path(), Vec::new());
    assert_eq!(current().agents_of("team"), Vec::new());
}

#[cfg(feature = "gateway")]
#[test]
fn linked_chats_receive_only_picked_instructions_and_keep_local_agents() {
    let main = tempfile::tempdir().unwrap();
    let peer = tempfile::tempdir().unwrap();
    let root = main.path();
    write_file(
        root,
        "plugins/kit/agents/editor.md",
        &agent("editor", "tools: Read\n", "Edit."),
    );
    write_file(
        root,
        "plugins/kit/agents/private.md",
        &agent("private", "", "Never send."),
    );
    write_file(
        root,
        "plugins/kit/codex-agents/editor.toml",
        "name = 'editor'\ndescription = 'Review'\ndeveloper_instructions = 'Check.'\n",
    );
    write_file(root, "plugins/kit/hooks/hooks.json", "Never send.");
    let main = Shelf::make(root, vec![checkout("team", root, &["kit:editor"])]);
    let frame =
        r#"{"id":1,"method":"createSession","params":{"_meta":{"acp":{"sessionId":"same"}}}}"#;
    let sent = main.for_peer(frame).unwrap();
    assert!(!sent.contains("Never send."));
    assert!(main.for_peer(r#"{"method":"subscribe"}"#).is_none());
    let sent: serde_json::Value = serde_json::from_str(&sent).unwrap();
    let acp = &sent["params"]["_meta"]["acp"];
    assert_eq!(acp["sessionId"], "same");
    let agents: Vec<LinkedAgent> = serde_json::from_value(acp["linkedAgents"].clone()).unwrap();
    let home = peer.path();
    write_file(home, "agents/local.md", &agent("local", "", "Stay."));
    let local = Shelf::make(home, vec![checkout("own", home, &["*"])]);
    let shared = local.with_linked(home, &agents).unwrap();
    let claude = library(&shared, ProviderKind::Claude, home);
    assert_eq!(claude[0].agents[0].name, "own:local");
    assert_eq!(claude[1].agents[0].name, "kit:editor");
    assert_eq!(claude[1].agents[0].tools.as_deref().unwrap(), ["Read"]);
    let file = claude[1].folder.as_ref().unwrap().join("agents/editor.md");
    assert!(fs::read_to_string(file).unwrap().contains("Edit."));
    let codex = library(&shared, ProviderKind::Codex, home);
    let file = codex[1].agents[0].codex_file.as_ref().unwrap();
    assert!(fs::read_to_string(file).unwrap().contains("Check."));
    assert_eq!(library(&local, ProviderKind::Claude, home).len(), 1);
}
