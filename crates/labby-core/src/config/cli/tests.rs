use super::*;
#[test]
fn explicit_context_overrides_environment_but_default_context_does_not() {
    let mut prefs = CliPreferences::default();
    prefs.contexts.insert(
        "one".into(),
        ConnectionContext::new("https://one.example", Some("one-team".into())).unwrap(),
    );
    prefs.current_context = Some("one".into());
    assert!(select(&prefs, None, None, true).unwrap().is_none());
    assert_eq!(
        select(&prefs, None, Some("one"), true)
            .unwrap()
            .unwrap()
            .team_id
            .as_deref(),
        Some("one-team")
    );
    let direct = select(&prefs, Some("https://two.example"), None, false)
        .unwrap()
        .unwrap();
    assert_eq!(direct.server, "https://two.example/");
    assert!(direct.team_id.is_none());
    assert!(select(&prefs, Some("https://two.example"), Some("one"), false).is_err());
}
#[test]
fn repeated_selection_does_not_rewrite_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    change(
        &path,
        Change::Add {
            name: "one".into(),
            entry: ConnectionContext::new("https://one.example", None).unwrap(),
            select: true,
        },
    )
    .unwrap();
    let before = std::fs::read(&path).unwrap();
    let (_, changed) = change(&path, Change::Use("one".into())).unwrap();
    assert!(!changed);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
#[test]
fn read_of_missing_configuration_is_nonmutating() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent/config.toml");
    assert_eq!(read(&path).unwrap(), CliPreferences::default());
    assert!(!path.parent().unwrap().exists());
}
