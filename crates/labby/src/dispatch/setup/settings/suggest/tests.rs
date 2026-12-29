use super::super::{SettingsControl, SettingsWritePolicy, settings_fields};
use super::*;

fn known(config: LabConfig) -> Known {
    Known {
        config,
        env: |_| None,
    }
}

fn values(answer: &SettingsSuggestions) -> Vec<String> {
    answer
        .choices
        .iter()
        .map(|choice| match &choice.value {
            Value::String(value) => value.clone(),
            value => value.to_string(),
        })
        .collect()
}

/// The rule behind all of this: nobody should face an empty box.
#[test]
fn every_editable_setting_offers_something_to_choose() {
    for field in settings_fields() {
        if field.write_policy != SettingsWritePolicy::Editable {
            assert!(
                field.changed_at.is_some(),
                "{} must say where to change it",
                field.key
            );
            continue;
        }
        assert!(!field.effect.is_empty(), "{} has no effect", field.key);
        let offers = match field.control {
            SettingsControl::Bool => true,
            SettingsControl::Enum => !field.options.is_empty(),
            SettingsControl::Number => {
                assert!(field.step.is_some_and(|step| step > 0));
                if field.presets.is_empty() {
                    assert!(matches!(
                        field.key,
                        "mcp.socket_uid"
                            | "mcp.socket_gid"
                            | "mcp.peer_uid"
                            | "mcp.peer_gid"
                            | "mcp.trusted_host.generation"
                            | "proxy.port_range_start"
                            | "proxy.port_range_end"
                            | "oauth.callback_port"
                    ));
                    field.min.zip(field.max).is_some_and(|(min, max)| min < max)
                } else {
                    field.presets.len() + usize::from(field.suggests) > 1
                }
            }
            _ if field.secret => field.operator_only && !field.suggests && !field.checks,
            _ if matches!(
                field.key,
                "mcp.trusted_host.public_key" | "mcp.trusted_host.previous_public_key"
            ) =>
            {
                field.operator_only && !field.description.is_empty()
            }
            _ if matches!(
                field.key,
                "auth.google_scopes"
                    | "agent_host.machine_login_owners"
                    | "proxy.path"
                    | "auth.authelia_trusted_private_origin"
                    | "code_mode.semantic_search.tei_url"
                    | "auth.viewer_project_id"
                    | "mcp.trusted_host.key_id"
                    | "mcp.trusted_host.previous_key_id"
            ) =>
            {
                field.example.is_some_and(|v| !v.is_empty())
            }
            _ => field.suggests && field.picks.is_some(),
        };
        assert!(offers, "{} is a bare field", field.key);
    }
}

#[test]
fn defaults_and_presets_can_be_saved() {
    for field in settings_fields() {
        if field.control == SettingsControl::Number {
            let default = field.default.as_i64();
            if field.default.is_null() {
                assert!(matches!(
                    field.key,
                    "mcp.socket_uid"
                        | "mcp.socket_gid"
                        | "mcp.peer_uid"
                        | "mcp.peer_gid"
                        | "mcp.trusted_host.generation"
                        | "gateway.upstream_max_response_bytes"
                ));
                assert!(!field.required);
            } else {
                assert!(default.is_some(), "{} has no default", field.key);
            }
            for value in field
                .presets
                .iter()
                .map(|preset| preset.value)
                .chain(default)
            {
                super::super::validate_number_field(&field, value)
                    .unwrap_or_else(|_| panic!("{}: {value}", field.key));
            }
        } else if field.write_policy == SettingsWritePolicy::Editable {
            assert!(field.presets.is_empty());
            for option in &field.options {
                super::super::validate_string_field(&field, option.value).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn the_networks_of_this_machine_are_offered() {
    let answer = suggest(&known(LabConfig::default()), "mcp.host", None)
        .await
        .unwrap();
    assert_eq!(values(&answer)[..2], ["127.0.0.1", "0.0.0.0"]);
}

#[tokio::test]
async fn typing_narrows_the_choices() {
    let answer = suggest(&known(LabConfig::default()), "log.filter", Some("sign"))
        .await
        .unwrap();
    assert_eq!(values(&answer), ["labby_auth"]);
}

#[tokio::test]
async fn an_unknown_key_is_refused_and_a_plain_one_has_no_live_choices() {
    let known = known(LabConfig::default());
    assert!(suggest(&known, "no.such", None).await.is_err());
    let answer = suggest(&known, "output.format", None).await.unwrap();
    assert!(answer.choices.is_empty());
}

#[tokio::test]
async fn the_address_for_clients_can_be_the_apps() {
    let config: LabConfig =
        toml::from_str("[public_urls]\napp = \"https://labby.example.com\"\n").unwrap();
    let answer = suggest(&known(config), "public_urls.mcp_gateway", None)
        .await
        .unwrap();
    assert_eq!(answer.choices[0].value, "https://labby.example.com");
    assert!(answer.choices[0].recommended);
}

#[test]
fn refused_names_are_counted_and_addresses_left_out() {
    let log = r#"
2026-12-29T10:00:00Z  WARN labby: surface="api" kind="host_validation_failed" host=labby.example.com:443 path=/ rejecting
2026-12-29T10:00:01Z  WARN labby: surface="api" kind="host_validation_failed" host=labby.example.com path=/ rejecting
{"level":"WARN","fields":{"kind":"host_validation_failed","host":"other.example.com","path":"/"}}
2026-12-29T10:00:02Z  WARN labby: kind="host_validation_failed" host=203.0.113.9:8765 path=/
2026-12-29T10:00:02Z  WARN labby: kind="host_validation_failed" host=<script>.x path=/
2026-12-29T10:00:02Z  INFO labby: host=unrelated.example.com
"#;
    let hosts = refused::hosts_in(log);
    let found: Vec<_> = hosts
        .iter()
        .map(|host| (host.name.as_str(), host.times))
        .collect();
    assert_eq!(found, [("labby.example.com", 2), ("other.example.com", 1)]);
}

#[test]
fn folders_are_listed_without_files_and_by_the_start_of_a_name() {
    let temp = tempfile::tempdir().unwrap();
    for name in ["Music", "Movies", "papers", ".hidden"] {
        std::fs::create_dir(temp.path().join(name)).unwrap();
    }
    std::fs::write(temp.path().join("notes.txt"), b"x").unwrap();
    let names = |path: &str| -> Vec<String> {
        folders(path)
            .folders
            .into_iter()
            .map(|folder| folder.name)
            .collect()
    };
    let root = temp.path().display().to_string();
    assert_eq!(names(&root), ["Movies", "Music", "papers"]);
    assert_eq!(names(&format!("{root}/mo")), ["Movies"]);
    assert_eq!(names(&format!("{root}/.h")), [".hidden"]);
    let missing = folders(&format!("{root}/no/such"));
    assert!(missing.problem.unwrap().contains("no folder"));
}

#[tokio::test]
async fn a_value_is_tried_without_saving_it() {
    let known = known(LabConfig::default());
    for field in settings_fields().into_iter().filter(|field| field.secret) {
        assert!(check(&known, field.key, &Value::Null).await.is_err());
    }
    let listening = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let taken = listening.local_addr().unwrap().port();
    let verdict = check(&known, "mcp.port", &json!(taken)).await.unwrap();
    assert!(!verdict.ok, "{}", verdict.says);
    let verdict = check(&known, "mcp.host", &json!("127.0.0.1"))
        .await
        .unwrap();
    assert!(verdict.ok);
    let verdict = check(&known, "mcp.host", &json!("192.0.2.1"))
        .await
        .unwrap();
    assert!(!verdict.ok);
    let verdict = check(&known, "log.filter", &json!("labby=loud"))
        .await
        .unwrap();
    assert!(!verdict.ok);
    assert!(verdict.says.starts_with("The value"), "{}", verdict.says);
    let verdict = check(&known, "mcp.port", &Value::Null).await.unwrap();
    assert!(verdict.ok);
    assert!(
        check(&known, "web.disable_auth", &json!(true))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_address_is_only_right_when_this_labby_answers() {
    let known = known(LabConfig::default());
    for (pid, right) in [(std::process::id(), true), (1, false)] {
        let server = axum::Router::new().route(
            "/health",
            axum::routing::get(move || async move { axum::Json(json!({ "pid": pid })) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move { axum::serve(listener, server).await });
        let verdict = check(&known, "public_urls.app", &json!(address))
            .await
            .unwrap();
        assert_eq!(verdict.ok, right, "{}", verdict.says);
        serving.abort();
    }
}

#[tokio::test]
async fn an_administrator_list_cannot_be_emptied() {
    let known = known(LabConfig::default());
    let verdict = check(&known, "LABBY_AUTH_ADMIN_EMAIL", &json!([]))
        .await
        .unwrap();
    assert!(!verdict.ok);
    let verdict = check(
        &known,
        "LABBY_AUTH_ADMIN_EMAIL",
        &json!(["Owner@Example.com"]),
    )
    .await
    .unwrap();
    assert!(verdict.ok);
    assert!(verdict.says.contains("owner@example.com"));
}

/// The settings that get a control next are covered already.
#[test]
fn settings_still_to_come_know_what_to_pick() {
    for (key, expected) in [
        ("auth.admin_email", "people"),
        ("auth.allowed_email_domains", "email_domains"),
        ("mcp.socket_uid", "user"),
        ("mcp.socket_gid", "group"),
        ("log.dir", "folder"),
        ("auth.authelia_ca_certificate_path", "file"),
        ("gateway.extra_stdio_commands", "program"),
    ] {
        assert_eq!(picks(key), Some(expected), "{key}");
    }
    assert_eq!(picks("output.format"), None);
}

#[test]
fn only_files_of_the_right_kind_are_offered() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("certificates")).unwrap();
    for name in ["ca.pem", "notes.txt"] {
        std::fs::write(temp.path().join(name), b"x").unwrap();
    }
    let answer = path_choices(
        "auth.authelia_ca_certificate_path",
        Some(&temp.path().display().to_string()),
        &["pem"],
    );
    let labels: Vec<_> = answer.choices.iter().map(|choice| &choice.label).collect();
    assert_eq!(labels, ["certificates", "ca.pem"]);
}

#[tokio::test]
async fn a_domain_anyone_can_have_is_not_let_in_unnoticed() {
    let (ok, says) = check::email_domains(&json!(["example.com", "Gmail.com"]));
    assert!(!ok);
    assert!(says.contains("gmail.com"), "{says}");
    assert!(check::email_domains(&json!(["example.com"])).0);
}

#[cfg(unix)]
#[test]
fn accounts_of_this_machine_are_offered_by_name() {
    let accounts =
        machine::accounts("root:x:0:0:root:/root:/bin/sh\nlabby:x:998:997::/home/labby:/bin/sh\n");
    assert_eq!(
        accounts,
        [("labby".to_owned(), 998), ("root".to_owned(), 0)]
    );
}

#[test]
fn only_refused_web_origins_are_suggested_for_cors() {
    let found = refused::origins_in(
        r#"
 WARN kind="cors_origin_refused" web_origin="https://app.example"
{"fields":{"kind":"cors_origin_refused","web_origin":"https://app.example"}}
 WARN kind="cors_origin_refused" web_origin="https://app.example/path"
 WARN kind="cors_origin_refused" web_origin="file:///local"
 INFO web_origin="https://other.example"
"#,
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "https://app.example");
    assert_eq!(found[0].times, 2);
}

#[test]
fn everyday_settings_leave_page_switches_and_secret_replacement_in_advanced() {
    let fields = settings_fields();
    assert_eq!(fields.iter().filter(|field| !field.advanced).count(), 16);
    assert_eq!(
        fields
            .iter()
            .filter(|field| field.group == "Pages chats can open" && field.advanced)
            .count(),
        7
    );
    assert!(fields.iter().all(|field| !field.secret || field.advanced));
}
