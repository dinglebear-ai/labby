use super::*;

#[test]
fn port_resolution_prefers_cli_then_env_then_config() {
    assert_eq!(
        resolve_port(Some(9999), Some("8888".into()), Some(7777)),
        9999
    );
    assert_eq!(resolve_port(None, Some("8888".into()), Some(7777)), 8888);
    assert_eq!(resolve_port(None, None, Some(7777)), 7777);
    assert_eq!(resolve_port(None, Some("bad".into()), Some(7777)), 7777);
    assert_eq!(resolve_port(None, None, None), 8765);
}

/// A container bind mount of a missing file leaves a directory at `.env`,
/// and every read of a directory fails without reaching the end.
#[cfg(all(unix, feature = "gateway"))]
#[test]
fn external_credential_scan_ends_when_the_env_path_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join(".env");
    std::fs::create_dir(&env_path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let external = BTreeSet::from(["EXAMPLE_TOKEN".to_string()]);
        let kept = gateway_external_credential_keys(&external, &[env_path], |_| None);
        tx.send(kept == external)
    });
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(20)),
        Ok(true),
        "the scan must end and keep the external key"
    );
}

#[test]
fn load_errors_never_repeat_file_contents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for (raw, location) in [
        (
            "[[upstream]]\nname = \"a\"\nheaders = { X-Api-Key = \"unique-secret }\n",
            "line 3",
        ),
        ("[mcp]\nport = \"unique-secret\"\n", "`mcp.port`"),
        ("mcpp = 1\nother = \"unique-secret\n", "line 2"),
    ] {
        std::fs::write(&path, raw).unwrap();
        let load = load_toml(std::slice::from_ref(&path)).unwrap_err();
        let patch = patch_config_scalars_checked(
            &path,
            &[ConfigScalarPatch::new(
                "log.filter",
                ConfigScalarValue::String("info".into()),
            )],
            &[ExpectedConfigScalar::new(
                "log.filter",
                serde_json::Value::Null,
            )],
        )
        .unwrap_err();
        let reload = parse_snapshot(raw).unwrap_err();
        for error in [load, patch, reload] {
            // Every rendering, including the debug form with its causes.
            let rendered = format!("{error:#} {error:?}");
            assert!(!rendered.contains("unique-secret"), "{rendered}");
            assert!(rendered.contains(location), "{rendered}");
            assert!(rendered.contains("config.toml"), "{rendered}");
        }
    }
}

#[test]
fn a_blank_config_beside_a_last_good_copy_is_a_failed_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let good = "upstream_request_timeout_ms = 120000\n";
    // Blank before anything was ever saved: an ordinary first run.
    std::fs::write(&path, "").unwrap();
    load_toml(std::slice::from_ref(&path)).unwrap();

    std::fs::write(&path, good).unwrap();
    remember_last_good_config(&path).unwrap();
    std::fs::write(&path, "\n").unwrap();
    assert!(load_toml(std::slice::from_ref(&path)).is_err());
    assert!(remember_last_good_config(&path).is_err());
    assert!(remember_last_good_text(&path, "").is_err());
    // No writer may build a new file from the blank one either.
    assert!(
        patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::I64(1)
            )]
        )
        .is_err()
    );
    assert!(cli::change(&path, cli::Change::Clear).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "\n");
    assert_eq!(
        std::fs::read_to_string(last_good_config_path(&path)).unwrap(),
        good
    );

    // Removing the file, or leaving only a comment, does start over.
    std::fs::write(&path, "# start over\n").unwrap();
    load_toml(std::slice::from_ref(&path)).unwrap();
    std::fs::remove_file(&path).unwrap();
    load_toml(std::slice::from_ref(&path)).unwrap();
}

#[cfg(feature = "gateway")]
#[test]
fn a_config_the_gateway_refuses_never_becomes_the_last_good_copy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let good = "upstream_request_timeout_ms = 120000\n";
    std::fs::write(&path, good).unwrap();
    remember_last_good_config(&path).unwrap();

    let refused =
        "[[upstream]]\nname = \"b\"\ntransport = \"stdio\"\ncommand = \"bash\"\nenabled = false\n";
    std::fs::write(&path, refused).unwrap();
    let config = load_toml(std::slice::from_ref(&path)).unwrap();
    assert!(validate_for_serve(&config).is_err());
    assert!(remember_last_good_config(&path).is_err());
    assert_eq!(
        std::fs::read_to_string(last_good_config_path(&path)).unwrap(),
        good
    );
    // A copy saved by an older release is not trusted blindly.
    std::fs::write(last_good_config_path(&path), refused).unwrap();
    assert!(load_last_good_config(&path).is_err());
}

#[cfg(feature = "gateway")]
#[test]
fn retired_services_are_ignored_and_reported_while_unknown_ones_still_fail() {
    let registry = crate::registry::build_docs_registry();
    for retired in RETIRED_SERVICES {
        assert!(
            registry.service(retired).is_none(),
            "{retired} still exists"
        );
    }
    let route = |services: &str, enabled: bool| {
        format!(
            "[[protected_mcp_routes]]\nname = \"ops\"\nenabled = {enabled}\npublic_host = \"labby.example.invalid\"\npublic_path = \"/mcp/ops\"\nscopes = [\"lab\"]\n[protected_mcp_routes.target]\nkind = \"gateway_subset\"\nservices = {services}\n"
        )
    };
    let mut both = route("[\"fs\", \"gateway\", \"tasks\"]", true);
    both.push_str("[[loadouts]]\nname = \"old\"\nservices = [\"jobs\", \"gateway\"]\n");
    let config = parse_snapshot(&both).unwrap();
    validate_for_serve(&config).unwrap();
    let reported = retired_service_references(&config);
    assert_eq!(reported.len(), 2, "{reported:?}");
    assert!(reported[0].1.contains("`ops`") && reported[0].1.contains("`fs`, `tasks`"));
    assert!(reported[1].1.contains("`old`") && reported[1].1.contains("`jobs`"));
    assert!(!reported[0].1.contains("`gateway`"));

    // `skills` is no built-in service any more, but the MCP layer still reads
    // it from a route or Loadout. This is the Loadout docs/runtime/CONFIG.md shows.
    let mut skills = route("[\"skills\"]", true);
    skills.push_str("[[loadouts]]\nname = \"team-skills\"\nupstreams = []\nservices = [\"skills\"]\nexpose_skills = true\n");
    let skills = parse_snapshot(&skills).unwrap();
    validate_for_serve(&skills).unwrap();
    assert_eq!(retired_service_references(&skills), Vec::new());

    // Only retired names: the route starts and reaches no service.
    parse_snapshot(&route("[\"fs\"]", true)).unwrap();
    // A typo is still an error, and a disabled route is nobody's problem.
    assert!(parse_snapshot(&route("[\"gatewya\"]", true)).is_err());
    let disabled = parse_snapshot(&route("[\"fs\"]", false)).unwrap();
    assert_eq!(retired_service_references(&disabled), Vec::new());
}

#[cfg(feature = "gateway")]
#[test]
fn settings_writes_to_gateway_sections_wait_for_a_running_gateway_change() {
    use labby_gateway::gateway::manager::with_config_mutation_lease;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[code_mode]\nmax_log_entries = 10\n").unwrap();
    let set = |key: &str, value: i64| {
        let path = path.clone();
        let key = key.to_owned();
        std::thread::spawn(move || {
            patch_config_scalars(
                &path,
                &[ConfigScalarPatch::new(key, ConfigScalarValue::I64(value))],
            )
            .unwrap()
        })
    };
    let gateway_owned = with_config_mutation_lease(&path, || {
        // The gateway change read the file; a setting of another section
        // saves at once, because the change re-reads those before writing.
        set("mcp.port", 9100).join().unwrap();
        let waiting = set("code_mode.max_log_bytes", 61_000);
        std::thread::sleep(Duration::from_millis(150));
        assert!(!waiting.is_finished());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("9100") && !raw.contains("61000"), "{raw}");
        waiting
    })
    .unwrap();
    gateway_owned.join().unwrap();
    let saved = load_toml(std::slice::from_ref(&path)).unwrap();
    assert_eq!(saved.code_mode.max_log_bytes, 61_000);
    assert_eq!(saved.mcp.port, Some(9100));
}

/// A gateway reload checks the file against the gateway's own slice, so a
/// section only the full config reads must never count as retired there.
#[test]
fn sections_labby_reads_are_never_reported_as_removed() {
    #[derive(serde::Deserialize)]
    struct ReadsNothing {}

    let rendered = toml::to_string(&LabConfig::default()).expect("render defaults");
    let written = rendered.parse::<toml::Table>().expect("defaults parse");
    let names = written
        .keys()
        .map(String::as_str)
        .chain(OWNED_TOP_LEVEL_KEYS.iter().copied());
    for name in names {
        assert_eq!(
            labby_runtime::gateway_config::ignored_config_keys::<ReadsNothing>(
                &format!("[{name}]\nanything = 1\n"),
                &[],
            ),
            Vec::<String>::new(),
            "{name}"
        );
    }
    for name in LEGACY_VIRTUAL_SERVER_KEYS {
        assert_eq!(
            labby_runtime::gateway_config::ignored_config_keys::<LabConfig>(
                &format!("[[{name}]]\nid = \"plex\"\n"),
                OWNED_TOP_LEVEL_KEYS,
            ),
            [*name]
        );
    }
}

#[test]
fn an_unsupported_version_is_named_before_settings_this_build_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let expected = "config_version 2 was written by a newer Labby; this version reads 1";
    let entry = ConfigScalarPatch::new("log.filter", ConfigScalarValue::String("info".into()));
    let current = ExpectedConfigScalar::new("log.filter", serde_json::Value::Null);
    for unknown in [
        "new_setting = 1\n",
        "[proxy]\nnew_setting = 1\n",
        "[mcp]\nport = \"a new form\"\n",
    ] {
        let raw = format!("config_version = 2\n{unknown}");
        assert_eq!(parse_snapshot(&raw).unwrap_err().to_string(), expected);

        std::fs::write(&path, &raw).unwrap();
        let load = load_toml_from_paths(std::slice::from_ref(&path)).unwrap_err();
        let patch = patch_config_scalars(&path, std::slice::from_ref(&entry)).unwrap_err();
        let checked = patch_config_scalars_checked(
            &path,
            std::slice::from_ref(&entry),
            std::slice::from_ref(&current),
        )
        .unwrap_err();
        for (context, error) in [
            ("invalid config", load),
            ("invalid patched config", patch),
            ("invalid config", checked),
        ] {
            assert_eq!(
                format!("{error:#}"),
                format!("{context} {}: {expected}", path.display())
            );
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }
}

#[test]
fn a_version_that_is_not_a_number_labby_can_hold_keeps_the_parser_error() {
    for raw in [
        "config_version = \"2\"\n",
        "config_version = -1\n",
        "config_version = 4294967296\n",
    ] {
        let error = parse_snapshot(raw).unwrap_err().to_string();
        assert!(
            error.starts_with("Invalid config.toml: key `config_version` (line 1, column 18)"),
            "{raw}: {error}"
        );
    }
    // Only the top-level key is the schema version.
    parse_snapshot("[vendor]\nconfig_version = 2\n").unwrap();
    parse_snapshot("config_version = 1\n[mcp]\nport = 9876\n").unwrap();
}

#[test]
fn section_errors_name_the_section_they_came_from() {
    for (raw, expected) in [
        (
            "[[skills.sources]]\nname = \"team\"\nurl = \"\"\n",
            "invalid [skills] configuration: source \"team\" has an invalid url",
        ),
        (
            "[file_stash]\npage_size = 0\n",
            "invalid [file_stash] configuration: limits must be positive and within their documented safety bounds",
        ),
        (
            "[proxy]\nshutdown_grace_ms = 0\n",
            "invalid proxy configuration: proxy shutdown_grace_ms=0 is invalid; expected 1..=60000",
        ),
    ] {
        let config: LabConfig = toml::from_str(raw).unwrap();
        assert_eq!(config.validate().unwrap_err().to_string(), expected);
    }
}

#[test]
fn a_rejected_route_address_is_shown_without_its_credentials() {
    let mut config: LabConfig = toml::from_str(
        "[[protected_mcp_routes]]\nname = \"r\"\npublic_host = \"mcp.example.com\"\n\
             public_path = \"/r\"\n\
             backend_url = \"https://user:unique-pass@h.example/mcp?token=unique-token\"\n",
    )
    .unwrap();
    let error = config
        .normalize_protected_mcp_routes()
        .unwrap_err()
        .to_string();
    assert!(error.contains("'r' has invalid backend_url"), "{error}");
    assert!(error.contains("h.example/mcp"), "{error}");
    assert!(!error.contains("unique-"), "{error}");
}

/// Setup clears a provider that is no longer used by this list, so a
/// documented setting that is missing here would be left behind.
#[test]
fn provider_settings_hold_every_documented_variable_of_each_provider() {
    let reference = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/generated/env-reference.md"),
    )
    .expect("generated environment reference");
    for provider in auth_config::InboundProviderKind::ALL {
        let prefix = format!("LABBY_{}_", provider.as_str().to_ascii_uppercase());
        let documented: BTreeSet<&str> = reference
            .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .filter(|word| word.starts_with(&prefix))
            .collect();
        assert!(!documented.is_empty(), "{prefix}* is documented");
        for key in documented {
            assert!(
                provider_settings(provider).contains(&key),
                "{key} is a setting of {}",
                provider.as_str()
            );
        }
    }
}

#[test]
fn mcp_team_login_takes_endpoint_only_from_named_oauth_upstream() {
    let config: LabConfig = toml::from_str(
        r#"
[auth]
mode = "oauth"
public_url = "https://labby.example.invalid"
provider = "mcp_team"
admin_email = "owner@example.invalid"
mcp_team_upstream = "team-worker"
mcp_team_issuer_url = "https://worker.example.invalid"
linear_mcp_upstream = "stale-legacy"

[[upstream]]
name = "team-worker"
url = "https://worker.example.invalid/mcp/team"
oauth = { mode = "authorization_code_pkce", registration = { strategy = "dynamic" } }
"#,
    )
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let env = [
        ("LABBY_HOME", root.path().to_str().unwrap()),
        (
            "LABBY_TOKEN_ENCRYPTION_KEY",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "LABBY_MCP_TEAM_URL",
            "https://not-the-configured-upstream.invalid/mcp",
        ),
    ];
    let env = || {
        env.into_iter()
            .map(|(key, value)| (key.into(), value.into()))
    };
    let resolved = resolve_auth_for_config_with_env(&config, env()).unwrap();
    let staff = resolved.mcp_team.unwrap();
    assert_eq!(staff.mcp.upstream, "team-worker");
    assert_eq!(
        staff.mcp.url.as_str(),
        "https://worker.example.invalid/mcp/team"
    );
    assert_eq!(staff.issuer_url.as_str(), "https://worker.example.invalid/");
    assert!(resolved.linear.is_none());

    let mut missing = config.clone();
    missing.upstream[0].oauth = None;
    assert!(resolve_auth_for_config_with_env(&missing, env()).is_err());

    let mut unattended = config.clone();
    unattended.upstream[0].oauth.as_mut().unwrap().mode =
        UpstreamOauthMode::WorkloadIdentityFederation {
            assertion_env: "FIXTURE_ASSERTION".into(),
        };
    assert!(resolve_auth_for_config_with_env(&unattended, env()).is_err());
    let mut shared = config.clone();
    shared.upstream[0].oauth.as_mut().unwrap().credential =
        UpstreamOauthCredentialSource::GoogleProvider { account: None };
    assert!(resolve_auth_for_config_with_env(&shared, env()).is_err());
    let mut preregistered = config.clone();
    preregistered.upstream[0]
        .oauth
        .as_mut()
        .unwrap()
        .registration = UpstreamOauthRegistration::Preregistered {
        client_id: "other-client".into(),
        client_secret_env: None,
    };
    assert!(resolve_auth_for_config_with_env(&preregistered, env()).is_err());

    let mut missing = config;
    missing.auth.as_mut().unwrap().mcp_team_upstream = None;
    assert!(resolve_auth_for_config_with_env(&missing, env()).is_err());
}
