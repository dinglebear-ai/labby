use super::*;
use crate::dispatch::helpers::with_env_override;
use std::collections::HashMap;

fn fixture_env<T>(secret: &str, f: impl FnOnce() -> T) -> T {
    with_env_override(
        HashMap::from([(ACTOR_KEY_SECRET_ENV.to_string(), secret.to_owned())]),
        f,
    )
}

#[test]
fn existing_file_key_matches_ordinary_derivation_without_writes() {
    fixture_env("", || {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let bytes = format!("OTHER=unchanged\n{ACTOR_KEY_SECRET_ENV}=fixture-file-key\n");
        std::fs::write(&path, &bytes).unwrap();
        let expected = ActorKeyDeriver::from_secret("fixture-file-key")
            .unwrap()
            .derive_subject("fixture-subject");
        let observed = ActorKeyDeriver::load_existing_from_path(&path)
            .unwrap()
            .derive_subject("fixture-subject");
        assert_eq!(observed, expected);
        assert_eq!(std::fs::read(&path).unwrap(), bytes.as_bytes());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    });
}

#[test]
fn environment_precedence_does_not_touch_the_file() {
    fixture_env("fixture-environment-key", || {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let bytes = format!("{ACTOR_KEY_SECRET_ENV}=fixture-file-key\n");
        std::fs::write(&path, &bytes).unwrap();
        let observed = ActorKeyDeriver::load_existing_from_path(&path)
            .unwrap()
            .derive_subject("fixture");
        let expected = ActorKeyDeriver::from_secret("fixture-environment-key")
            .unwrap()
            .derive_subject("fixture");
        assert_eq!(observed, expected);
        assert_eq!(std::fs::read(&path).unwrap(), bytes.as_bytes());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    });
}

#[test]
fn absent_or_empty_key_refuses_without_creating_or_touching_storage() {
    fixture_env("", || {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        assert!(ActorKeyDeriver::load_existing_from_path(&path).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let bytes = format!("OTHER=unchanged\n{ACTOR_KEY_SECRET_ENV}=\n");
        std::fs::write(&path, &bytes).unwrap();
        assert!(ActorKeyDeriver::load_existing_from_path(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes.as_bytes());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    });
}
