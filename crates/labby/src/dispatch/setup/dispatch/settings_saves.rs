use super::*;

#[test]
fn migrate_file_owned_address_and_keep_external_overrides() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(dir.path().into());
    let config = dir.path().join("config.toml");
    crate::config::set_test_config_toml_path(Some(config.clone()));
    let env = dir.path().join(".env");
    std::fs::write(&config, "[auth]\npublic_url='https://old.example.com'\n").unwrap();
    let name = "LABBY_PUBLIC_URL";
    let previous = "https://file.example.com";
    let original = format!("{name}={previous}\n# stay\n");
    std::fs::write(&env, &original).unwrap();
    let params = json!({"section":"surfaces", "entries":[{
        "key":"public_urls.app", "previous":previous, "value":"https://new.example.com"
    }]});
    for value in ["https://external.example.com", previous] {
        crate::dispatch::helpers::with_env_keys_set_outside_dotenv(
            [name.to_owned()].into(),
            || {
                crate::dispatch::helpers::with_env_override(
                    [(name.to_owned(), value.to_owned())].into(),
                    || {
                        let saved = settings_config_update_action(&params);
                        if value != previous {
                            assert_eq!(saved.unwrap_err().kind(), "invalid_param");
                            assert_eq!(std::fs::read_to_string(&env).unwrap(), original);
                            assert!(
                                std::fs::read_to_string(&config)
                                    .unwrap()
                                    .contains("public_url")
                            );
                        } else {
                            assert!(saved.is_ok());
                            assert_eq!(std::fs::read_to_string(&env).unwrap(), "# stay\n");
                            let text = std::fs::read_to_string(&config).unwrap();
                            assert!(!text.contains("public_url="));
                            assert!(text.contains("https://new.example.com"));
                        }
                    },
                );
            },
        );
    }
    crate::config::set_test_config_toml_path(None);
}

#[tokio::test]
async fn delegated_callers_cannot_edit_operator_settings() {
    for row in crate::config::names::SETTINGS {
        if row.edit == crate::config::names::Edit::Operator {
            let err = dispatch(
                "settings.config.update",
                json!({"confirm":true,
                    "entries":[{"key":row.key,"value":null,"previous":null,"unset":true}]
                }),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, ToolError::Forbidden { .. }), "{}", row.key);
        }
    }
}
