use super::*;

const BODY: &str = "---\nname: demo\ndescription: Demo\ntags: []\n---\n```js\nasync () => 1\n```\n";

struct Store {
    _temp: tempfile::TempDir,
    home: PathBuf,
    builtins: PathBuf,
}

fn store() -> Store {
    let temp = tempfile::tempdir().unwrap();
    let (home, builtins) = (temp.path().join("home"), temp.path().join("builtins"));
    fs::create_dir_all(&builtins).unwrap();
    Store {
        _temp: temp,
        home,
        builtins,
    }
}

impl Store {
    fn add(&self) {
        create_user_snippet(&self.home, "demo", BODY, None, true).unwrap();
    }
    fn switch(&self, allowed: bool) {
        let done = set_snippet_access(&self.home, &self.builtins, "demo", allowed).unwrap();
        assert_eq!(done.agent_access, allowed);
    }
    fn agent_kind(&self) -> Option<String> {
        resolve_snippet_for_agent(&self.home, &self.builtins, "demo")
            .err()
            .map(|error| error.kind().to_string())
    }
    fn listed(&self) -> Vec<bool> {
        let list = list_snippets_with_diagnostics(&self.home, &self.builtins).unwrap();
        list.snippets.iter().map(|item| item.agent_access).collect()
    }
}

#[test]
fn an_off_snippet_is_missing_for_agents_and_stays_for_its_owner() {
    let store = store();
    store.add();
    assert_eq!(store.listed(), [true]);
    store.switch(false);
    assert_eq!(store.agent_kind().as_deref(), Some("not_found"));
    assert_eq!(store.listed(), [false]);
    resolve_snippet(&store.home, &store.builtins, "demo").unwrap();

    // An edit does not turn it back on.
    let edited = create_user_snippet(&store.home, "demo", BODY, None, true).unwrap();
    assert!(!edited.agent_access);
    assert!(store.agent_kind().is_some());

    store.switch(true);
    assert_eq!(store.agent_kind(), None);
    assert_eq!(store.listed(), [true]);
}

#[test]
fn a_switch_covers_a_builtin_and_its_override() {
    let store = store();
    fs::write(store.builtins.join("demo.md"), BODY).unwrap();
    store.switch(false);
    store.add();
    assert_eq!(store.listed(), [false, false]);
    // Removing the override must not bring the built-in back on.
    remove_user_snippet(&store.home, &store.builtins, "demo").unwrap();
    assert_eq!(store.listed(), [false]);
    assert!(store.agent_kind().is_some());
}

#[test]
fn a_removed_snippet_takes_its_switch_with_it() {
    let store = store();
    store.add();
    store.switch(false);
    remove_user_snippet(&store.home, &store.builtins, "demo").unwrap();
    store.add();
    assert_eq!(store.listed(), [true]);
}

#[test]
fn unknown_names_are_refused_and_damage_turns_everything_off() {
    let store = store();
    let refused = set_snippet_access(&store.home, &store.builtins, "demo", false).unwrap_err();
    assert_eq!(refused.kind(), "not_found");

    store.add();
    let file = user_snippet_dir(&store.home).join(".switched-off.json");
    fs::write(&file, "{").unwrap();
    assert_eq!(store.listed(), [false]);
    assert_eq!(store.agent_kind().as_deref(), Some("internal_error"));
    assert!(set_snippet_access(&store.home, &store.builtins, "demo", true).is_err());
    fs::remove_file(&file).unwrap();
    assert_eq!(store.listed(), [true]);
}

#[test]
fn a_file_with_the_other_extension_keeps_the_switch_of_its_name() {
    let store = store();
    store.add();
    let other = user_snippet_dir(&store.home).join("demo.js");
    fs::write(other, "async () => 2").unwrap();
    store.switch(false);
    remove_user_snippet(&store.home, &store.builtins, "demo").unwrap();
    assert_eq!(store.listed(), [false]);
    assert_eq!(store.agent_kind().as_deref(), Some("not_found"));
    remove_user_snippet(&store.home, &store.builtins, "demo").unwrap();
    store.add();
    assert_eq!(store.listed(), [true]);
}

#[test]
fn an_off_snippet_that_cannot_be_loaded_is_hidden_from_agents_too() {
    let store = store();
    store.add();
    for name in ["demo", "broken"] {
        fs::write(
            user_snippet_dir(&store.home).join(format!("{name}.md")),
            "no code",
        )
        .unwrap();
    }
    store.switch(false);
    let mut list = list_snippets_with_diagnostics(&store.home, &store.builtins).unwrap();
    assert_eq!(list.diagnostics.len(), 2, "the owner still sees both");
    list.retain_for_agents();
    assert_eq!(list.names(), ["broken".to_string()].into());
}
