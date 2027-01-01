use super::*;

#[test]
fn removing_the_only_entry_is_not_taken_for_a_failed_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[[skills.sources]]\nname = \"team\"\nurl = \"https://github.com/acme/skills.git\"\n",
    )
    .unwrap();
    crate::config::remember_last_good_config(&path).unwrap();
    remove(&path, "team").unwrap();
    let config = crate::config::load_toml(std::slice::from_ref(&path)).unwrap();
    assert_eq!(config.skills.sources, Vec::<GitSkillSourceConfig>::new());
    crate::config::remember_last_good_config(&path).unwrap();
}

#[test]
fn a_skill_switch_edits_one_source_and_survives_an_update_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let before = "[[skills.sources]]\nname = \"team\"  # ours\nurl = \"https://github.com/acme/skills.git\"\n\n[[skills.sources]]\nname = \"other\"\nurl = \"https://github.com/acme/other.git\"\n";
    std::fs::write(&path, before).unwrap();
    let off = |prefs: &SkillsPreferences| {
        let names =
            |source: &GitSkillSourceConfig| source.disabled_skills.iter().cloned().collect();
        prefs.sources.iter().map(names).collect::<Vec<Vec<_>>>()
    };
    let none = Vec::<String>::new();

    switch_skill(&path, "team", "notes", false).unwrap();
    // Turning it off twice lists it once.
    let prefs = switch_skill(&path, "team", "notes", false).unwrap();
    assert_eq!(off(&prefs), [vec!["notes".to_string()], none.clone()]);
    // Turning it back on leaves the file as it was, comments included.
    switch_skill(&path, "team", "notes", true).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let prefs = switch_skill(&path, "team", "notes", false).unwrap();

    let mut update = prefs.sources[0].clone();
    update.disabled_skills.clear();
    update.git_ref = Some("next".into());
    let prefs = upsert(&path, &update, false).unwrap();
    assert_eq!(off(&prefs), [vec!["notes".to_string()], none.clone()]);

    let prefs = switch_skill(&path, "team", "notes", true).unwrap();
    assert_eq!(off(&prefs), [none.clone(), none]);

    assert!(matches!(
        switch_skill(&path, "nope", "notes", false),
        Err(EditError::NotFound)
    ));
    assert!(matches!(
        switch_skill(&path, "team", "../notes", false),
        Err(EditError::Invalid(_))
    ));
}

#[test]
fn picks_are_added_to_what_a_source_already_uses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "# keep me\n").unwrap();
    let names = |names: &[&str]| -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    };
    let mut browsed = source("team");
    browsed.only_skills = Some(BTreeSet::new());
    let one = Picked {
        skills: names(&["review"]),
        agents: names(&["kit:critic"]),
        on: false,
    };
    let (prefs, _) = pick(&path, &browsed, &one).unwrap();
    assert_eq!(prefs.sources[0].only_skills, Some(names(&["review"])));
    assert_eq!(prefs.sources[0].disabled_skills, names(&["review"]));
    assert_eq!(prefs.sources[0].expose_agents, Some(Vec::new()));

    // The entry that is there wins over what the caller brings along.
    let mut other = browsed.clone();
    other.interval_secs = Some(5);
    let on = Picked { on: true, ..one };
    let two = Picked {
        skills: names(&["plan"]),
        ..Picked::default()
    };
    pick(&path, &other, &on).unwrap();
    let (prefs, _) = pick(&path, &other, &two).unwrap();
    let found = &prefs.sources[0];
    assert_eq!(found.interval_secs, Some(600));
    assert_eq!(found.only_skills, Some(names(&["plan", "review"])));
    assert_eq!(found.disabled_skills, names(&["plan"]));
    assert_eq!(found.expose_agents, Some(vec!["kit:critic".to_string()]));

    // A pattern would go on giving out what is turned off, so that is refused.
    for (pattern, agent) in [
        ("*", "kit:critic"),
        ("kit:*", "kit:critic"),
        ("x:cri*", "critic"),
    ] {
        expose(&path, "team", None, Some(Some(vec![pattern.to_string()]))).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let off = Picked {
            agents: names(&[agent]),
            ..Picked::default()
        };
        assert!(
            matches!(pick(&path, &other, &off), Err(EditError::ByPattern { .. })),
            "{pattern}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    // A source that is used whole needs no list, only the switch.
    upsert(&path, &source("whole"), false).unwrap();
    let (prefs, _) = pick(&path, &source("whole"), &two).unwrap();
    assert_eq!(prefs.sources[1].only_skills, None);
    assert_eq!(prefs.sources[1].disabled_skills, names(&["plan"]));
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("# keep me")
    );
}

#[test]
fn a_name_that_went_to_another_repository_meanwhile_is_not_used() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "").unwrap();
    let from = |owner: &str| GitSkillSourceConfig {
        url: format!("https://github.com/{owner}/skills.git"),
        only_skills: Some(BTreeSet::new()),
        ..source("skills")
    };
    let one = Picked {
        skills: BTreeSet::from(["review".to_string()]),
        on: true,
        ..Picked::default()
    };
    let (_, name) = pick(&path, &from("alice"), &one).unwrap();
    assert_eq!(name, "skills");
    let (prefs, name) = pick(&path, &from("bob"), &one).unwrap();
    assert_eq!(name, "skills-2");
    assert_eq!(prefs.sources[1].url, "https://github.com/bob/skills.git");
    // The same place, written another way, is the same source.
    let mut again = from("Alice");
    again.url = "git@github.com:Alice/skills".into();
    let (prefs, name) = pick(&path, &again, &one).unwrap();
    assert_eq!((name.as_str(), prefs.sources.len()), ("skills", 2));
}
