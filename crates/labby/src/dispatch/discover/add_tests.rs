use serde_json::json;

use super::*;

fn source(more: Value) -> GitSkillSourceConfig {
    let mut all = json!({"name": "team", "url": "https://github.com/acme/kits.git"});
    all.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    serde_json::from_value(all).unwrap()
}

fn repo(checkout: &std::path::Path) -> Repo {
    Repo {
        source: "claude".into(),
        name: "repo.x".into(),
        config: source(json!({})),
        checkout: checkout.into(),
    }
}

fn names(all: &[&str]) -> BTreeSet<String> {
    all.iter().map(ToString::to_string).collect()
}

#[test]
fn a_source_that_never_looks_there_is_not_reused() {
    let dir = tempfile::tempdir().unwrap();
    let have = Have {
        sources: vec![source(json!({"path": "legacy", "only_skills": []}))],
        in_path: [("team".to_string(), names(&["old"]))].into(),
        ..Have::default()
    };
    let used = |skill: &str| source_for(&repo(dir.path()), "", None, None, &names(&[skill]), &have);
    assert_eq!(used("old").name, "team");
    let new = used("review");
    assert_eq!((&*new.name, new.path), ("kits", None));
}

#[tokio::test]
async fn a_subagent_is_named_with_its_plugin_where_there_are_others() {
    let dir = tempfile::tempdir().unwrap();
    for plugin in ["one", "two"] {
        let agents = dir.path().join("plugins").join(plugin).join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        let text = "---\nname: helper\ndescription: Helps\n---\nHelp.\n";
        std::fs::write(agents.join("helper.md"), text).unwrap();
        let about = agents.parent().unwrap().join(".claude-plugin");
        std::fs::create_dir_all(&about).unwrap();
        let manifest = json!({"name": plugin}).to_string();
        std::fs::write(about.join("plugin.json"), manifest).unwrap();
    }
    let repo = repo(dir.path());
    let listing = repo.listing().await;
    let plugin = listing.plugins.iter().find(|it| it.name == "one").unwrap();
    let wanted = || names(&["helper"]);
    for (root, exposed) in [
        (json!({}), "one:helper"),
        (json!({"root": "plugins"}), "one:helper"),
        (json!({"root": "plugins/one"}), "helper"),
    ] {
        let found = as_exposed(&repo, plugin, &source(root.clone()), wanted()).await;
        assert_eq!(found, names(&[exposed]), "{root}");
    }
}

#[tokio::test]
async fn a_subagent_of_a_plugin_without_a_name_goes_by_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let text = "---\nname: helper\ndescription: Helps\n---\nHelp.\n";
    std::fs::write(agents.join("helper.md"), text).unwrap();
    let repo = repo(dir.path());
    let listing = repo.listing().await;
    let plugin = &listing.plugins[0];
    let mut kept = source(json!({}));
    let exposed = as_exposed(&repo, plugin, &kept, names(&["helper"])).await;
    assert_eq!(exposed, names(&["team:helper"]));
    // And Discover sees that it is on.
    kept.expose_agents = Some(exposed.into_iter().collect());
    let have = Have {
        sources: vec![kept],
        ..Have::default()
    };
    let parts = repo.parts(plugin, &have);
    assert!(parts[0].added.as_ref().is_some_and(|added| added.on));
}

#[tokio::test]
async fn another_folder_of_a_source_is_read_anew() {
    let dir = tempfile::tempdir().unwrap();
    for (folder, skill) in [("old", "one"), ("new", "two")] {
        let place = dir.path().join(folder).join(skill);
        std::fs::create_dir_all(&place).unwrap();
        let text = format!("---\nname: {skill}\ndescription: Helps\n---\nHelp.\n");
        std::fs::write(place.join("SKILL.md"), text).unwrap();
    }
    let mut repo = repo(dir.path());
    for (folder, skill) in [("old", "one"), ("new", "two")] {
        repo.config.path = Some(folder.into());
        let listing = repo.listing().await;
        let found = listing.plugins.iter().flat_map(|plugin| &plugin.skills);
        let found: Vec<_> = found.map(|skill| &*skill.name).collect();
        assert_eq!(found, [skill], "{folder}");
    }
}
