use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::json;

use super::*;
use crate::config::LabConfig;
use crate::dispatch::helpers::{with_env_keys_set_outside_dotenv, with_env_override};

fn update(key: &str, value: Value, previous: Value) -> SettingsUpdateEntry {
    SettingsUpdateEntry {
        key: key.into(),
        unset: value.is_null(),
        value,
        previous,
        previous_present: true,
    }
}

fn field(key: &str) -> SettingsFieldSpec {
    settings_fields_by_key().remove(key).unwrap()
}

#[test]
fn a_value_in_dotenv_is_changed_in_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(
        &env,
        "# mine\nLABBY_MCP_HTTP_PORT=8765\nLABBY_MCP_ALLOWED_HOSTS=a.example,b.example\n",
    )
    .unwrap();
    let cfg = LabConfig::default();
    let (config, changes) = split(
        SetupCaller::Delegated,
        &cfg,
        &env,
        vec![
            update("mcp.port", json!(9000), json!(8765)),
            update(
                "mcp.allowed_hosts",
                json!(["a.example"]),
                json!(["a.example", "b.example"]),
            ),
            update("mcp.host", json!("127.0.0.1"), json!(null)),
        ],
    )
    .unwrap();
    assert_eq!(config.len(), 1, "the host is not in .env");
    write(&env, &changes, None).unwrap();
    let text = std::fs::read_to_string(&env).unwrap();
    assert!(text.contains("# mine"), "{text}");
    assert!(text.contains("LABBY_MCP_HTTP_PORT=9000"), "{text}");
    assert!(
        text.contains("LABBY_MCP_ALLOWED_HOSTS=a.example\n"),
        "{text}"
    );
}

#[test]
fn back_to_the_default_empties_both_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(&env, "LABBY_MCP_HTTP_PORT=8765\nLABBY_LOG=info\n").unwrap();
    let cfg: LabConfig = toml::from_str("[mcp]\nport = 1234\n").unwrap();
    let (config, changes) = split(
        SetupCaller::Delegated,
        &cfg,
        &env,
        vec![update("mcp.port", json!(null), json!(8765))],
    )
    .unwrap();
    assert_eq!(config[0].previous, json!(1234));
    assert!(config[0].unset);
    write(&env, &changes, None).unwrap();
    assert_eq!(std::fs::read_to_string(&env).unwrap(), "LABBY_LOG=info\n");
}

/// The server takes the names of both files together.
#[test]
fn the_names_labby_answers_to_are_shown_and_replaced_in_both_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(&env, "LABBY_MCP_ALLOWED_HOSTS=a.example,b.example\n").unwrap();
    let cfg: LabConfig =
        toml::from_str("[mcp]\nallowed_hosts = [\"c.example\", \"a.example\"]\n").unwrap();
    let all = json!(["c.example", "a.example", "b.example"]);
    let raw = "a.example,b.example";
    assert_eq!(effective(&cfg, &field("mcp.allowed_hosts"), raw), all);
    let (config, changes) = split(
        SetupCaller::Delegated,
        &cfg,
        &env,
        vec![update("mcp.allowed_hosts", json!(["b.example"]), all)],
    )
    .unwrap();
    assert!(config[0].unset, "the names in config.toml go");
    assert_eq!(config[0].previous, json!(["c.example", "a.example"]));
    assert_eq!(changes[0].value.as_deref(), Some("b.example"));
}

/// The SDK is installed if either file says so.
#[test]
fn the_android_sdk_is_turned_off_in_both_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(&env, "LABBY_ENABLE_ANDROID_SDK=1\n").unwrap();
    let cfg: LabConfig = toml::from_str("[setup]\ninstall_android_sdk = true\n").unwrap();
    let sdk = field("setup.install_android_sdk");
    for raw in ["1", "true", "false"] {
        assert_eq!(effective(&cfg, &sdk, raw), json!(true), "{raw}");
    }
    assert_eq!(effective(&LabConfig::default(), &sdk, "yes"), json!(true));
    assert_eq!(effective(&LabConfig::default(), &sdk, "0"), json!(false));
    let (config, changes) = split(
        SetupCaller::Delegated,
        &cfg,
        &env,
        vec![update(sdk.key, json!(false), json!(true))],
    )
    .unwrap();
    assert!(config[0].unset);
    assert_eq!(changes[0].value.as_deref(), Some("false"));
}

/// An empty variable would let the list in config.toml count again.
#[test]
fn an_emptied_list_is_empty_in_both_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(&env, "LABBY_CORS_ORIGINS=https://b.example\n").unwrap();
    let cfg: LabConfig = toml::from_str("[api]\ncors_origins = [\"https://a.example\"]\n").unwrap();
    let (config, changes) = split(
        SetupCaller::Delegated,
        &cfg,
        &env,
        vec![update(
            "api.cors_origins",
            json!([]),
            json!(["https://b.example"]),
        )],
    )
    .unwrap();
    assert!(config[0].unset);
    assert_eq!(config[0].previous, json!(["https://a.example"]));
    assert_eq!(changes[0].value, None);
}

/// Somebody else's change between the look at the old value and the write.
#[test]
fn a_file_that_changed_after_the_check_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    for value in [Some("9000".to_owned()), None] {
        std::fs::write(&env, "LABBY_MCP_HTTP_PORT=8765\n").unwrap();
        let seen = SystemTime::UNIX_EPOCH;
        let change = Change {
            name: "LABBY_MCP_HTTP_PORT".into(),
            value,
        };
        let error = write(&env, &[change], Some(seen)).unwrap_err();
        assert_eq!(error.error.kind(), "merge_write_conflict");
        assert!(!error.wrote);
        let text = std::fs::read_to_string(&env).unwrap();
        assert_eq!(text, "LABBY_MCP_HTTP_PORT=8765\n");
    }
}

/// Labby reads its environment only when it starts.
#[test]
fn a_setting_held_by_a_variable_needs_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    let mode = || {
        let mut fields = [field("log.filter")];
        with_env_override(HashMap::new(), || mark_restarts(&env, &mut fields)).unwrap();
        fields[0].apply_mode
    };
    assert_eq!(mode(), SettingsApplyMode::Immediate);
    std::fs::write(&env, "LABBY_LOG=info\n").unwrap();
    assert_eq!(mode(), SettingsApplyMode::Restart);
}

#[test]
fn stale_and_unauthorized_changes_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(
        &env,
        "LABBY_MCP_HTTP_PORT=8765\nLABBY_PUBLIC_URL=https://a.example\n",
    )
    .unwrap();
    let cfg = LabConfig::default();
    let split = |caller, entry| {
        split(caller, &cfg, &env, vec![entry])
            .map(|(config, changes)| (config.len(), changes.len()))
            .map_err(|error| error.kind().to_owned())
    };
    assert_eq!(
        split(
            SetupCaller::Operator,
            update("mcp.port", json!(9000), json!(8000))
        ),
        Err("invalid_param".into())
    );
    // The address decides who can sign in, wherever it is written down.
    let address = || {
        update(
            "public_urls.app",
            json!("https://b.example"),
            json!("https://a.example"),
        )
    };
    assert_eq!(
        split(SetupCaller::Delegated, address()),
        Err("forbidden".into())
    );
    assert_eq!(split(SetupCaller::Operator, address()), Ok((0, 1)));
}

#[test]
fn only_a_value_from_outside_is_locked() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(&env, "LABBY_MCP_HTTP_PORT=8765\n").unwrap();
    let process = HashMap::from([("LABBY_MCP_HTTP_PORT".to_owned(), "7000".to_owned())]);
    let port = field("mcp.port");
    with_env_override(process, || {
        assert_eq!(
            holder(&env, &port).unwrap(),
            Some(Holder::Dotenv("LABBY_MCP_HTTP_PORT", "8765".into())),
            "saved, and not yet restarted"
        );
        let outside = BTreeSet::from(["LABBY_MCP_HTTP_PORT".to_owned()]);
        with_env_keys_set_outside_dotenv(outside, || {
            assert_eq!(
                holder(&env, &port).unwrap(),
                Some(Holder::Outside("LABBY_MCP_HTTP_PORT", "7000".into()))
            );
        });
    });
}

#[test]
fn the_state_says_what_can_be_changed_by_whom() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(
        &env,
        "LABBY_MCP_HTTP_PORT=8765\nLABBY_PUBLIC_URL=https://a.example\n",
    )
    .unwrap();
    let state = super::super::state_response(
        &LabConfig::default(),
        dir.path().join("config.toml").display().to_string(),
        env.display().to_string(),
        "surfaces",
    )
    .unwrap();
    let sources: BTreeMap<_, _> = state.sources;
    assert_eq!(state.values["mcp.port"], json!(8765));
    assert_eq!(sources["mcp.port"].overridden_by_env, None);
    assert!(!sources["mcp.port"].operator_only);
    assert!(sources["public_urls.app"].operator_only);
    assert!(sources["LABBY_PUBLIC_URL"].operator_only);
}
