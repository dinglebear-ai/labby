#[test]
fn explicit_roots_do_not_require_home() {
    assert_eq!(
        configured_root(Path::new("/srv/workspace"), None).unwrap(),
        PathBuf::from("/srv/workspace")
    );
    assert_eq!(
        configured_root(Path::new("/srv/stash"), None).unwrap(),
        PathBuf::from("/srv/stash")
    );
    assert!(configured_root(Path::new("~/workspace"), None).is_err());
    assert!(configured_root(Path::new("~"), None).is_err());
    assert_eq!(
        configured_root(Path::new("~/workspace"), Some(Path::new("/home/user"))).unwrap(),
        PathBuf::from("/home/user/workspace")
    );
}

use super::*;

#[test]
fn explicit_labby_home_replaces_user_config_candidates() {
    assert_eq!(
        toml_candidates_for(Some("/srv/labby".into()), Some("/home/operator".into())),
        vec![PathBuf::from("/srv/labby/config.toml")]
    );
}

#[test]
fn default_candidates_use_the_canonical_installation_root_only() {
    assert_eq!(
        toml_candidates_for(None, Some("/home/operator".into())),
        vec![PathBuf::from("/home/operator/.labby/config.toml")]
    );
}

#[test]
fn explicit_labby_home_excludes_current_directory_dotenv() {
    assert_eq!(
        dotenv_candidates_for(
            Some("/srv/labby".into()),
            Some("/home/operator".into()),
            "/worktree".into(),
        ),
        vec![PathBuf::from("/srv/labby/.env")]
    );
    assert_eq!(
        dotenv_candidates_for(None, Some("/home/operator".into()), "/worktree".into()),
        vec![PathBuf::from("/home/operator/.labby/.env")]
    );
}

#[test]
fn access_database_uses_explicit_labby_home_and_canonical_filename() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(
        access_db_path_for(Some(root.join("labby")), Some(root.join("operator"))).unwrap(),
        root.join("labby/access.db")
    );
}

#[test]
fn access_database_uses_the_default_labby_state_root() {
    let dir = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(
        access_db_path_for(None, Some(home.clone())).unwrap(),
        home.join(".labby/access.db")
    );
}

#[test]
fn access_database_rejects_missing_or_relative_state_roots() {
    assert!(access_db_path_for(None, None).is_err());
    assert!(
        access_db_path_for(Some("relative/labby".into()), Some("/home/operator".into())).is_err()
    );
    assert!(access_db_path_for(None, Some("relative/home".into())).is_err());
}
