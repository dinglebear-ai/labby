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
fn unknown_hook_revision_leaves_the_source_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    upsert(&path, &source("team")).unwrap();
    let before = std::fs::read(&path).unwrap();
    let choice = HookChoice {
        plugin: "review-kit".into(),
        revision: "0123456789abcdef0123456789abcdef".into(),
        enabled: true,
    };
    assert!(matches!(
        expose(&path, "team", Some(Some(vec![])), None, Some(choice)),
        Err(EditError::Invalid(_))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn hooks_cannot_be_approved_by_pattern() {
    for pattern in ["*", "editor:*", "*:0123456789abcdef0123456789abcdef"] {
        let mut team = source("team");
        team.expose_hooks = vec![pattern.into()];
        assert!(
            SkillsPreferences {
                sources: vec![team]
            }
            .validate()
            .unwrap_err()
            .contains("expose_hooks")
        );
    }
}
