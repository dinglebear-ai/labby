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
