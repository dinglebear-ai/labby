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
