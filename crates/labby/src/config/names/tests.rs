use serde_json::json;

use super::*;

fn from(vars: &'static [(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    move |name| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

#[test]
fn a_value_only_in_the_file_reaches_the_code_that_reads_the_variable() {
    let file = json!({"code_mode": {"runner": {"pool_size": 4}, "journal": false}});
    let settled = work_out(&file, from(&[]));
    assert_eq!(
        settled.variables,
        vec![
            ("LABBY_CODE_MODE_POOL_SIZE", "4".to_owned()),
            ("LABBY_CODE_MODE_JOURNAL_DISABLED", "1".to_owned()),
        ]
    );
}

#[test]
fn a_variable_wins_over_the_file_and_no_value_is_named() {
    let settled = work_out(
        &json!({"mcp": {"port": 9000}}),
        from(&[("LABBY_MCP_HTTP_PORT", "8765")]),
    );
    assert_eq!(settled.variables, Vec::new());
    let text: String = settled.notes.iter().map(ToString::to_string).collect();
    assert!(text.contains("Labby uses LABBY_MCP_HTTP_PORT"));
    assert!(!text.contains("8765") && !text.contains("9000"));
}

#[test]
fn an_unreadable_number_falls_to_the_file() {
    let settled = work_out(
        &json!({"mcp": {"port": 9000}}),
        from(&[("LABBY_MCP_HTTP_PORT", "87x")]),
    );
    assert_eq!(
        settled.variables,
        vec![("LABBY_MCP_HTTP_PORT", "9000".to_owned())]
    );
}

#[tokio::test]
async fn legacy_google_dotenv_keeps_the_issuer_callback_and_access_list() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    let random = crate::dispatch::setup::generate_mcp_token;
    std::fs::write(&env, format!(
        "LABBY_PUBLIC_URL=https://app.example.test\nLABBY_AUTH_MODE=oauth\nLABBY_GOOGLE_CLIENT_ID=client\nLABBY_GOOGLE_CLIENT_SECRET={}\nLABBY_TOKEN_ENCRYPTION_KEY={}\nLABBY_AUTH_ADMIN_EMAIL=owner@example.test\nLABBY_AUTH_ALLOWED_EMAIL_DOMAINS=example.test\n",
        random(), random()
    )).unwrap();
    let mut vars = dotenvy::from_path_iter(env)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    vars.push(("LABBY_HOME".into(), dir.path().display().to_string()));
    let cfg = LabConfig::default();
    let settled = work_out(&json!({}), |name| {
        vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    });
    vars.extend(
        settled
            .variables
            .into_iter()
            .map(|(k, v)| (k.to_string(), v)),
    );
    let auth = crate::config::resolve_auth_for_config_with_env(&cfg, vars).unwrap();
    assert!(auth.is_admin_email("owner@example.test"));
    assert!(!auth.is_admin_email("other@example.test"));
    assert_eq!(auth.allowed_email_domains, ["example.test"]);
    let state = labby_auth::state::AuthState::new(auth).await.unwrap();
    assert_eq!(
        state.config.public_url.as_ref().unwrap().as_str(),
        "https://app.example.test/"
    );
    assert!(matches!(state.inbound_provider.as_ref(),
        labby_auth::oauth_provider::InboundProviderRuntime::Google(google)
            if google.redirect_uri.as_str() == "https://app.example.test/auth/google/callback"
    ));
}

#[test]
fn defaults_and_both_ends_of_every_numeric_range_fit_lab_config() {
    let defaults = serde_json::to_value(LabConfig::default()).unwrap();
    let mut failures = Vec::new();
    for row in SETTINGS {
        let default: Value = serde_json::from_str(row.default).unwrap();
        if let Some(actual) = value_at(&defaults, row.key)
            && actual != &default
        {
            failures.push(format!("{} default differs", row.key));
        }
        let mut cases = vec![("default", default)];
        if let Kind::Number { min, max, .. } = row.kind {
            cases.extend([("min", json!(min)), ("max", json!(max))]);
        }
        for (case, value) in cases {
            let mut file = json!({});
            if row.key == "auth.provider" {
                assert_eq!(value, "token");
                assert_eq!(
                    crate::config::resolve_auth_with_env(
                        None,
                        [("HOME".into(), std::env::temp_dir().display().to_string())]
                    )
                    .unwrap()
                    .mode,
                    labby_auth::config::AuthMode::Bearer
                );
            } else if !value.is_null() {
                let mut leaf = &mut file;
                for part in row.key.split('.') {
                    leaf = &mut leaf[part];
                }
                *leaf = value;
            }
            let valid = |file| {
                serde_json::from_value::<LabConfig>(file).is_ok_and(|cfg| cfg.validate().is_ok())
            };
            // A single file must fit a user's quota, which must fit the whole
            // instance. Check the invalid combination too before pairing bounds.
            let related = match (row.key, case) {
                ("file_stash.principal_quota_bytes", "min") => json!({"max_file_bytes":1}),
                ("file_stash.principal_quota_bytes", "max") => {
                    json!({"instance_quota_bytes":107_374_182_400_u64})
                }
                ("file_stash.instance_quota_bytes", "min") => {
                    json!({"max_file_bytes":1, "principal_quota_bytes":1})
                }
                ("file_stash.max_live_files_per_instance", "min") => {
                    json!({"max_live_files_per_principal":1})
                }
                ("proxy.port_range_end", "min") => json!({"port_range_start":1024}),
                _ => Value::Null,
            };
            if let Some(related) = related.as_object() {
                assert!(!valid(file.clone()), "unpaired bound for {}", row.key);
                let section = row.key.split('.').next().unwrap();
                file[section]
                    .as_object_mut()
                    .unwrap()
                    .extend(related.clone());
            }
            if !valid(file) {
                failures.push(format!("{} {case} rejected", row.key));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
