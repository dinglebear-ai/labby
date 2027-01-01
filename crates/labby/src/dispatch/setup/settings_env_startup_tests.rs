//! A value saved in Settings must not make the next start fail: nobody could
//! open Settings again to take it back.

use super::*;

const OAUTH: &str = "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=google\n\
    LABBY_GOOGLE_CLIENT_ID=id\nLABBY_GOOGLE_CLIENT_SECRET=secret\n\
    LABBY_AUTH_ADMIN_EMAIL=owner@example.com\n\
    LABBY_TOKEN_ENCRYPTION_KEY=000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
const BEARER: &str = "LABBY_AUTH_MODE=bearer\n";
const PUBLIC_URL: &str = "https://lab.example.com";

/// Save `value` as the public address of an installation with these settings.
async fn save(settings: &str, value: &str) -> (Result<Value, ToolError>, String) {
    let temp = tempfile::tempdir().unwrap();
    let env = temp.path().join(".env");
    std::fs::write(&env, format!("{settings}LABBY_PUBLIC_URL={PUBLIC_URL}\n")).unwrap();
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(temp.path().to_path_buf());
    let result = dispatch_for_caller(
        SetupCaller::Operator,
        "settings.env.update",
        json!({
            "section": "surfaces",
            "confirm": true,
            "entries": [{"key": "LABBY_PUBLIC_URL", "value": value, "previous": PUBLIC_URL}]
        }),
    )
    .await;
    (result, std::fs::read_to_string(&env).unwrap())
}

#[tokio::test]
async fn a_public_url_that_oauth_cannot_start_with_is_refused() {
    for value in ["", "http://lab.example.com"] {
        let (result, saved) = save(OAUTH, value).await;
        let error = result.expect_err("the next start would refuse this address");
        assert_eq!(error.kind(), "invalid_param");
        assert!(error.to_string().contains("LABBY_PUBLIC_URL"), "{error}");
        assert!(saved.contains(PUBLIC_URL), "{saved}");
    }
}

#[tokio::test]
async fn a_public_url_that_the_next_start_accepts_is_saved() {
    for (settings, value) in [
        (OAUTH, "https://new.example.com"),
        (OAUTH, "http://127.0.0.1:8765"),
        (BEARER, "http://lab.example.com"),
        (BEARER, ""),
        // Not startable for another reason, which must not block a repair.
        ("LABBY_AUTH_MODE=oauth\n", "https://new.example.com"),
    ] {
        let (result, saved) = save(settings, value).await;
        assert!(result.is_ok(), "{value}: {result:?}");
        assert!(!saved.contains(PUBLIC_URL), "{saved}");
        assert!(saved.contains(value), "{saved}");
    }
}

/// The same address, where `config.toml` holds it.
#[tokio::test]
async fn a_public_url_in_the_configuration_file_is_checked_too() {
    for (value, starts) in [
        ("http://lab.example.com", false),
        ("https://new.example.com", true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(".env"), OAUTH).unwrap();
        let config = temp.path().join("config.toml");
        std::fs::write(&config, format!("[public_urls]\napp = \"{PUBLIC_URL}\"\n")).unwrap();
        let _home = crate::dispatch::helpers::TestLabHomeGuard::set(temp.path().to_path_buf());
        let result = dispatch_for_caller(
            SetupCaller::Operator,
            "settings.config.update",
            json!({
                "section": "surfaces",
                "confirm": true,
                "entries": [{"key": "public_urls.app", "value": value, "previous": PUBLIC_URL}]
            }),
        )
        .await;
        let saved = std::fs::read_to_string(&config).unwrap();
        assert_eq!(result.is_ok(), starts, "{value}: {result:?}");
        assert_eq!(saved.contains(PUBLIC_URL), !starts, "{saved}");
    }
}

/// The same address, where `.env` holds it and the change names the setting of
/// `config.toml`.
#[tokio::test]
async fn a_public_url_that_goes_to_the_environment_file_is_checked_too() {
    let temp = tempfile::tempdir().unwrap();
    let env = temp.path().join(".env");
    std::fs::write(&env, format!("{OAUTH}LABBY_PUBLIC_URL={PUBLIC_URL}\n")).unwrap();
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(temp.path().to_path_buf());
    let save = |value: &'static str| {
        dispatch_for_caller(
            SetupCaller::Operator,
            "settings.config.update",
            json!({
                "section": "surfaces",
                "confirm": true,
                "entries": [{"key": "public_urls.app", "value": value, "previous": PUBLIC_URL}]
            }),
        )
    };
    let error = save("http://lab.example.com").await.expect_err("refused");
    assert!(error.to_string().contains("LABBY_PUBLIC_URL"), "{error}");
    assert!(std::fs::read_to_string(&env).unwrap().contains(PUBLIC_URL));
    assert!(!temp.path().join("settings-restart.json").exists());
    save("https://new.example.com").await.unwrap();
    assert!(temp.path().join("settings-restart.json").exists());
}

/// A save that touches both files and can write only one leaves both alone.
#[tokio::test]
async fn a_save_that_cannot_write_the_environment_file_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let (env, config) = (temp.path().join(".env"), temp.path().join("config.toml"));
    let (in_env, in_config) = (
        "LABBY_MCP_ALLOWED_HOSTS=b.example\n",
        "# mine\n[mcp]\nallowed_hosts = [\"a.example\"]\n",
    );
    std::fs::write(&env, in_env).unwrap();
    std::fs::write(&config, in_config).unwrap();
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(temp.path().to_path_buf());
    let save = || {
        dispatch_for_caller(
            SetupCaller::Operator,
            "settings.config.update",
            json!({
                "section": "core",
                "confirm": true,
                "entries": [{
                    "key": "mcp.allowed_hosts",
                    "value": ["b.example"],
                    "previous": ["a.example", "b.example"]
                }]
            }),
        )
    };
    let busy = crate::config::host_write::HostConfigLock::acquire(&env).unwrap();
    save().await.expect_err("somebody else holds .env");
    assert_eq!(std::fs::read_to_string(&env).unwrap(), in_env);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), in_config);
    assert!(!temp.path().join("settings-restart.json").exists());
    drop(busy);
    save().await.unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(!text.contains("a.example"), "{text}");
}

/// The same address, as a draft that is committed.
#[tokio::test]
async fn a_public_url_in_a_draft_is_checked_too() {
    let temp = tempfile::tempdir().unwrap();
    let env = temp.path().join(".env");
    std::fs::write(&env, format!("{OAUTH}LABBY_PUBLIC_URL={PUBLIC_URL}\n")).unwrap();
    std::fs::write(
        temp.path().join(".env.draft"),
        "LABBY_PUBLIC_URL=http://lab.example.com\n",
    )
    .unwrap();
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(temp.path().to_path_buf());
    let error = draft_commit_with_audit(SetupCaller::Operator, &json!({"force": true}), async {
        panic!("refused before the audit")
    })
    .await
    .expect_err("the next start would refuse this address");
    assert!(error.to_string().contains("LABBY_PUBLIC_URL"), "{error}");
    let saved = std::fs::read_to_string(&env).unwrap();
    assert!(saved.contains(PUBLIC_URL), "{saved}");
}

/// A variable set outside `.env` wins at the next start, so the value in the
/// file cannot stop it.
#[test]
fn a_public_url_that_the_next_start_ignores_is_not_checked() {
    let temp = tempfile::tempdir().unwrap();
    let env = temp.path().join(".env");
    std::fs::write(&env, format!("{OAUTH}LABBY_PUBLIC_URL={PUBLIC_URL}\n")).unwrap();
    let config: crate::config::LabConfig =
        toml::from_str(&format!("[public_urls]\napp = \"{PUBLIC_URL}\"\n")).unwrap();
    let changes = [DraftEntry {
        key: "LABBY_PUBLIC_URL".to_owned(),
        value: "http://lab.example.com".to_owned(),
    }];
    let check =
        || super::super::settings::ensure_sign_in_still_starts((&config, &config), &env, &changes);
    assert!(check().is_err());
    let outside = std::collections::BTreeSet::from(["LABBY_PUBLIC_URL".to_owned()]);
    crate::dispatch::helpers::with_env_keys_set_outside_dotenv(outside, check).unwrap();
}
