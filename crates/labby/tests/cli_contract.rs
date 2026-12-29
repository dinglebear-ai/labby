//! Public CLI grammar and process-boundary contracts. No live gateway is required.

use clap::{CommandFactory, Parser};
use labby::cli::Cli;
use std::process::{Command, Output};

const ANSI_ESCAPE: u8 = 0x1b;

#[derive(Debug, Clone)]
struct PublicCommand {
    canonical: Vec<String>,
    aliases: Vec<Vec<String>>,
    leaf: bool,
}

fn command_inventory() -> Vec<PublicCommand> {
    fn visit(command: &clap::Command, parent: &[String], inventory: &mut Vec<PublicCommand>) {
        for child in command
            .get_subcommands()
            .filter(|child| !child.is_hide_set())
        {
            let mut canonical = parent.to_vec();
            canonical.push(child.get_name().to_owned());
            let aliases = child
                .get_all_aliases()
                .map(|alias| {
                    let mut path = parent.to_vec();
                    path.push(alias.to_owned());
                    path
                })
                .collect();
            let leaf = child.get_subcommands().all(clap::Command::is_hide_set);
            inventory.push(PublicCommand {
                canonical: canonical.clone(),
                aliases,
                leaf,
            });
            visit(child, &canonical, inventory);
        }
    }

    let mut root = Cli::command();
    root.build();
    let mut inventory = Vec::new();
    visit(&root, &[], &mut inventory);
    inventory
}

fn assert_plain_output(output: &Output, description: &str) {
    assert!(
        !output.stdout.contains(&ANSI_ESCAPE) && !output.stderr.contains(&ANSI_ESCAPE),
        "ANSI escape leaked into {description}"
    );
}

fn find_command<'a>(root: &'a clap::Command, path: &[String]) -> &'a clap::Command {
    path.iter().fold(root, |command, name| {
        let child = command
            .get_subcommands()
            .find(|child| child.get_name() == name);
        assert!(
            child.is_some(),
            "missing Clap command path: {}",
            path.join(" ")
        );
        child.unwrap()
    })
}

fn representative_value(arg: &clap::Arg) -> String {
    if arg.get_id() == "headers_env" {
        return r#"{"CF-Access-Client-Secret":"CF_ACCESS_CLIENT_SECRET"}"#.to_owned();
    }
    if let Some(value) = arg
        .get_value_parser()
        .possible_values()
        .and_then(|mut values| values.next())
    {
        return value.get_name().to_owned();
    }
    let hint = arg
        .get_value_names()
        .and_then(|names| names.first())
        .map(|name| name.as_str().to_ascii_uppercase())
        .unwrap_or_else(|| arg.get_id().as_str().to_ascii_uppercase());
    if hint == "PRINCIPAL=EMAIL" {
        "contract-principal=person@example.invalid".to_owned()
    } else if hint.contains("URL") || hint.contains("ENDPOINT") || hint.contains("SERVER") {
        "https://example.invalid".to_owned()
    } else if hint.contains("DURATION")
        || ((hint.contains("TIMEOUT") || hint.contains("GRACE"))
            && !hint.contains("SECONDS")
            && !hint.contains("MINUTES"))
    {
        "1s".to_owned()
    } else if hint.contains("PORT") {
        "40100".to_owned()
    } else if hint.contains("LIMIT")
        || hint.contains("LINES")
        || hint.contains("COUNT")
        || hint.contains("MAX")
        || hint.contains("SECONDS")
        || hint.contains("TTL")
        || hint.contains("UNIX")
        || hint.contains("MINUTES")
        || hint.contains("SIZE")
        || hint.contains("DEPTH")
        || hint.contains("RETRIES")
        || hint.contains("PAGE")
        || hint.contains("OFFSET")
    {
        "1".to_owned()
    } else if hint.contains("PATH")
        || hint.contains("FILE")
        || hint.contains("DIR")
        || hint.contains("KEY")
    {
        "/private/tmp/labby-cli-contract".to_owned()
    } else if hint.contains("BOOL") {
        "true".to_owned()
    } else {
        "contract-value".to_owned()
    }
}

fn option_spellings(arg: &clap::Arg) -> Vec<String> {
    let mut spellings = Vec::new();
    if let Some(long) = arg.get_long() {
        spellings.push(format!("--{long}"));
    }
    if let Some(aliases) = arg.get_all_aliases() {
        spellings.extend(aliases.into_iter().map(|alias| format!("--{alias}")));
    }
    if let Some(short) = arg.get_short() {
        spellings.push(format!("-{short}"));
    }
    if let Some(aliases) = arg.get_all_short_aliases() {
        spellings.extend(aliases.into_iter().map(|alias| format!("-{alias}")));
    }
    spellings
}

fn parser_probe(path: &[String], spelling: &str, arg: &clap::Arg) -> Vec<String> {
    let mut argv = vec!["labby".to_owned()];
    argv.extend(path.iter().cloned());
    argv.push(spelling.to_owned());
    if arg.get_action().takes_values() {
        let count = arg.get_num_args().map_or(1, |range| range.min_values());
        argv.extend(std::iter::repeat_with(|| representative_value(arg)).take(count));
    }
    argv.push("--help".to_owned());
    argv
}

#[test]
fn retired_legacy_setup_entrypoints_are_rejected() {
    for args in [
        vec!["labby", "setup", "wizard"],
        vec!["labby", "setup", "--mode", "plugin"],
        vec!["labby", "setup", "--mode", "full"],
        vec!["labby", "setup", "--smoke"],
    ] {
        assert!(
            Cli::try_parse_from(&args).is_err(),
            "retired setup entrypoint still parses: {args:?}"
        );
    }
}

#[test]
fn retired_legacy_setup_is_absent_from_command_graph() {
    let root = Cli::command();
    let setup = root
        .find_subcommand("setup")
        .expect("CLI onboarding remains");
    assert!(setup.find_subcommand("wizard").is_none());
    for name in ["mode", "smoke"] {
        assert!(
            setup
                .get_arguments()
                .all(|arg| arg.get_long() != Some(name)),
            "retired --{name} must not survive as a hidden alias"
        );
    }
    for args in [
        vec!["labby", "setup", "--role", "server", "--dry-run"],
        vec!["labby", "setup", "--role", "client", "--no-browser"],
        vec!["labby", "setup", "--no-setup"],
        vec!["labby", "setup", "state", "--json"],
    ] {
        assert!(
            Cli::try_parse_from(&args).is_ok(),
            "supported setup path rejected: {args:?}"
        );
    }
}

#[test]
fn live_repository_text_does_not_teach_retired_cli_prefixes() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let tracked = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .expect("list tracked repository files");
    assert!(tracked.status.success());

    let mut stale = Vec::new();
    for raw in tracked
        .stdout
        .split(|byte| *byte == 0)
        .filter(|p| !p.is_empty())
    {
        let relative = String::from_utf8_lossy(raw);
        if relative == "CHANGELOG.md"
            || relative == "crates/labby/src/cli/migration.rs"
            || relative == "plugins/scripts/health-check"
            || relative == "docs/generated/cli-migration.md"
            || relative.starts_with("docs/archive/")
            || relative.starts_with("docs/plans/")
            || relative.starts_with("docs/sessions/")
            || relative.starts_with("docs/superpowers/")
        {
            continue;
        }
        let path = root.join(relative.as_ref());
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (retired, replacement) in labby::cli::migration::MOVED {
            let needles = [
                format!("labby {retired}"),
                format!("labby --json {retired}"),
                format!("-- --json {retired}"),
            ];
            for needle in needles {
                if contents.contains(&needle) {
                    stale.push(format!("{relative}: {needle} -> labby {replacement}"));
                }
            }
        }
    }
    assert!(
        stale.is_empty(),
        "live files contain retired CLI spellings:\n{}",
        stale.join("\n")
    );
}

fn public_commands(command: &clap::Command, prefix: &str, paths: &mut Vec<String>) {
    for child in command
        .get_subcommands()
        .filter(|child| !child.is_hide_set())
    {
        let path = format!("{prefix} {}", child.get_name());
        assert!(
            !child.get_name().contains('-'),
            "hyphenated public command: {path}"
        );
        for alias in child.get_all_aliases() {
            assert!(
                !alias.contains('-'),
                "hyphenated public alias: {path} -> {alias}"
            );
        }
        paths.push(path.clone());
        public_commands(child, &path, paths);
    }
}

fn invoke(args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    // Help must be usable even when installation configuration is malformed.
    std::fs::create_dir(home.path().join(".labby")).unwrap();
    std::fs::write(home.path().join(".labby/config.toml"), "[broken").unwrap();
    Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("NO_COLOR", "1")
        .current_dir(home.path())
        .output()
        .unwrap()
}

#[test]
fn public_commands_and_aliases_never_contain_hyphens() {
    let mut command = Cli::command();
    command.build();
    let mut paths = Vec::new();
    public_commands(&command, "labby", &mut paths);
    assert_ne!(paths, Vec::<String>::new());
}

#[test]
fn canonical_commands_use_resources_and_consistent_operands() {
    for args in [
        vec!["auth", "login", "--server", "https://example.invalid"],
        vec!["host", "service", "status"],
        vec!["config", "draft", "discard", "--dry-run"],
        vec!["state", "access", "migrate"],
        vec!["help", "--all"],
        vec!["help", "host", "--all"],
        vec!["help", "--search", "oauth"],
    ] {
        let argv = [vec!["labby"], args.clone()].concat();
        assert!(
            Cli::try_parse_from(argv).is_ok(),
            "failed to parse {args:?}"
        );
    }
}

#[test]
#[cfg(feature = "gateway")]
fn server_workflow_is_shallow_and_names_are_positional() {
    for args in [
        vec!["server", "list"],
        vec!["server", "get", "linear-notification-worker"],
        vec![
            "server",
            "add",
            "axon",
            "--url",
            "https://example.invalid/mcp",
        ],
        vec![
            "server",
            "set",
            "axon",
            "--url",
            "https://example.invalid/mcp",
        ],
        vec!["server", "test", "axon"],
        vec!["server", "restart", "axon"],
        vec!["server", "auth", "login", "axon"],
        vec!["route", "list"],
        vec![
            "loadout",
            "set",
            "personal",
            "--description",
            "Personal tools",
        ],
        vec!["code", "run", "--file", "example.js"],
        vec!["snippet", "list"],
    ] {
        assert!(
            Cli::try_parse_from([vec!["labby"], args.clone()].concat()).is_ok(),
            "failed to parse {args:?}"
        );
    }
    assert!(Cli::try_parse_from(["labby", "server", "test"]).is_err());
}

#[test]
fn root_help_describes_cli_commands_without_loading_configuration() {
    for args in [
        vec!["--help"],
        vec!["--team-id", "audit", "--help"],
        vec!["--help", "--team-id", "audit"],
    ] {
        let output = invoke(&args);
        assert!(
            output.status.success(),
            "help failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("host") && text.contains("auth"),
            "not CLI help: {text}"
        );
        assert!(
            !text.contains("(+"),
            "truncated action catalog leaked into CLI help"
        );
    }
}

#[test]
fn complete_json_help_matches_every_public_command() {
    let output = invoke(&["help", "--all", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let listed = document["commands"].as_array().expect("command inventory");
    let mut command = Cli::command();
    command.build();
    let mut paths = Vec::new();
    public_commands(&command, "labby", &mut paths);
    let expected = paths.into_iter().collect::<std::collections::BTreeSet<_>>();
    let actual = listed
        .iter()
        .map(|entry| {
            entry["command"]
                .as_str()
                .expect("qualified command path")
                .to_owned()
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        listed.len(),
        actual.len(),
        "duplicate commands in JSON help"
    );
    assert_eq!(
        actual, expected,
        "JSON help must have no missing or phantom commands"
    );
    for required in ["labby help", "labby auth", "labby host", "labby config"] {
        assert!(
            actual.contains(required),
            "required public group missing: {required}"
        );
    }
}

#[test]
fn parser_errors_do_not_mistake_global_values_for_commands() {
    let output = invoke(&["--team-id", "audit", "--json", "host", "nonsense"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_ne!(error["command"], "audit");
    assert_eq!(error["error"]["origin"], "validation");
    assert_eq!(error["error"]["side_effects"], "none_expected");
    assert!(
        error["error"]["recovery"]["guidance"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
}

#[test]
fn retired_hyphenated_commands_are_rejected_instead_of_hidden_aliases() {
    assert!(Cli::try_parse_from(["labby", "setup", "host-service", "status"]).is_err());
    assert!(Cli::try_parse_from(["labby", "setup", "draft", "discard"]).is_err());
}

fn runtime_command(home: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
    command
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("NO_COLOR", "1")
        .env("LABBY_HOME", home.join(".labby"))
        .stdin(std::process::Stdio::null())
        .current_dir(home);
    if let Some(profile_file) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile_file);
    }
    command
}

#[test]
fn setup_state_is_read_only_and_skip_never_suggests_the_retired_wizard() {
    let home = tempfile::tempdir().unwrap();
    let output = runtime_command(home.path(), &["setup", "state", "--json"])
        .output()
        .expect("run setup state");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshot: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(snapshot["first_run"], true);
    assert_eq!(snapshot["has_draft"], false);
    assert!(
        !home.path().join(".labby").exists(),
        "state inspection wrote configuration"
    );
    assert_plain_output(&output, "setup state JSON");

    for skip_with_env in [false, true] {
        let args: &[&str] = if skip_with_env {
            &["setup"]
        } else {
            &["setup", "--no-setup"]
        };
        let mut command = runtime_command(home.path(), args);
        if skip_with_env {
            command.env("LABBY_SKIP_SETUP", "1");
        }
        let output = command.output().expect("skip setup");
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("run `labby setup`"));
        assert!(!stderr.contains("wizard"));
        assert!(
            !home.path().join(".labby").exists(),
            "skipping setup wrote configuration"
        );
    }
}

#[test]
fn provision_plan_includes_android_sdk_when_either_source_enables_it() {
    for (config, variable, expected) in [
        (None, None, false),
        (Some(false), None, false),
        (Some(true), None, true),
        (None, Some("1"), true),
        (Some(false), Some("1"), true),
    ] {
        let home = tempfile::tempdir().unwrap();
        if let Some(enabled) = config {
            let root = home.path().join(".labby");
            std::fs::create_dir(&root).unwrap();
            std::fs::write(
                root.join("config.toml"),
                format!("[setup]\ninstall_android_sdk = {enabled}\n"),
            )
            .unwrap();
        }
        let mut command = runtime_command(
            home.path(),
            &["--json", "setup", "--provision", "--dry-run"],
        );
        if let Some(value) = variable {
            command.env("LABBY_ENABLE_ANDROID_SDK", value);
        }
        let output = command.output().expect("run provision dry run");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let outcome: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(outcome["dry_run"], true);
        assert_eq!(
            outcome["plan"]
                .as_str()
                .unwrap()
                .contains("install android-sdk"),
            expected,
            "config={config:?} variable={variable:?}"
        );
    }
}

#[test]
fn every_public_help_path_runs_offline_and_has_qualified_usage() {
    let mut root = Cli::command();
    root.build();
    let mut paths = Vec::new();
    public_commands(&root, "labby", &mut paths);
    for path in paths {
        let mut args = path.split_whitespace().skip(1).collect::<Vec<_>>();
        args.push("--help");
        let output = invoke(&args);
        assert!(
            output.status.success(),
            "{path}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .replace("labby.exe", "labby")
                .contains(&format!("Usage: {path}")),
            "unqualified usage at {path}"
        );
    }
}

#[test]
fn every_public_command_and_alias_has_plain_offline_help() {
    for entry in command_inventory() {
        for path in std::iter::once(&entry.canonical).chain(entry.aliases.iter()) {
            let mut args = path.iter().map(String::as_str).collect::<Vec<_>>();
            args.push("--help");
            let label = format!("labby {}", path.join(" "));
            let output = invoke(&args);
            assert!(
                output.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!output.stdout.is_empty(), "empty help for {label}");
            assert!(output.stderr.is_empty(), "stderr from help for {label}");
            assert_plain_output(&output, &format!("help for {label}"));
        }
    }
}

#[test]
fn every_public_command_has_structured_json_help() {
    for entry in command_inventory() {
        let mut args = vec!["help"];
        args.extend(entry.canonical.iter().map(String::as_str));
        args.push("--json");
        let qualified = format!("labby {}", entry.canonical.join(" "));
        let output = invoke(&args);
        assert!(
            output.status.success(),
            "{qualified}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "stderr from JSON help for {qualified}"
        );
        assert_plain_output(&output, &format!("JSON help for {qualified}"));
        let parsed = serde_json::from_slice(&output.stdout);
        assert!(
            parsed.is_ok(),
            "invalid JSON help for {qualified}: {parsed:?}"
        );
        let document: serde_json::Value = parsed.unwrap();
        assert_eq!(document["command"], qualified);
        assert!(
            document["usage"]
                .as_str()
                .is_some_and(|usage| !usage.is_empty()),
            "missing usage for {qualified}"
        );
    }
}

#[test]
fn every_public_option_and_short_flag_accepts_a_representative_value() {
    let mut root = Cli::command();
    root.build();
    let inventory = command_inventory();
    let paths =
        std::iter::once(Vec::new()).chain(inventory.iter().map(|entry| entry.canonical.clone()));
    let mut covered = std::collections::BTreeSet::new();

    for path in paths {
        let command = find_command(&root, &path);
        for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
            for spelling in option_spellings(arg) {
                if matches!(spelling.as_str(), "--help" | "-h" | "--version" | "-V") {
                    continue;
                }
                let argv = parser_probe(&path, &spelling, arg);
                let error = Cli::command()
                    .try_get_matches_from(argv.clone())
                    .expect_err("--help parser probe must stop before command execution");
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::DisplayHelp,
                    "option parser probe failed for {argv:?}: {error}"
                );
                covered.insert(format!("labby {} {spelling}", path.join(" ")));
            }
        }
    }
    assert!(!covered.is_empty(), "Clap graph exposed no options");
}

#[test]
fn feature_specific_command_inventory_matches_the_compiled_slice() {
    let roots = command_inventory()
        .into_iter()
        .filter(|entry| entry.canonical.len() == 1)
        .map(|entry| entry.canonical[0].clone())
        .collect::<std::collections::BTreeSet<_>>();
    for gateway_command in ["gateway", "server", "route", "loadout", "code", "snippet"] {
        assert_eq!(
            roots.contains(gateway_command),
            cfg!(feature = "gateway"),
            "{gateway_command} did not follow the gateway feature"
        );
    }
    assert_eq!(
        roots.contains("skill"),
        cfg!(any(feature = "skills", feature = "gateway")),
        "skill did not follow its documented feature contract"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeafPlan {
    Execute {
        args: &'static [&'static str],
        output: ScenarioOutput,
    },
    Exempt(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScenarioOutput {
    Json,
    Plain,
}

fn leaf_plan(path: &str) -> Option<LeafPlan> {
    Some(match path {
        "help" => LeafPlan::Execute {
            args: &["help", "--all", "--json"],
            output: ScenarioOutput::Json,
        },
        "context list" => LeafPlan::Execute {
            args: &["context", "list", "--json"],
            output: ScenarioOutput::Json,
        },
        "config show" => LeafPlan::Execute {
            args: &["config", "show", "--json"],
            output: ScenarioOutput::Json,
        },
        "config check" => LeafPlan::Execute {
            args: &["config", "check", "--json"],
            output: ScenarioOutput::Json,
        },
        "completions query" => LeafPlan::Execute {
            args: &["completions", "query", "--"],
            output: ScenarioOutput::Plain,
        },

        // Each exemption names a concrete leaf. Do not collapse these arms to a
        // command-prefix wildcard: the exact list is what makes a new Clap leaf
        // fail review instead of silently inheriting an exemption.
        "context get" | "context add" | "context set" | "context use" | "context remove"
        | "context clear" => LeafPlan::Exempt(
            "requires a named context fixture or intentionally mutates durable context selection",
        ),
        "auth login"
        | "auth status"
        | "auth logout"
        | "auth bootstrap prepare"
        | "auth identity move"
        | "auth bootstrap consume"
        | "auth bootstrap status"
        | "auth bootstrap recover"
        | "auth bootstrap cleanup"
        | "auth owner link"
        | "auth relay local"
        | "auth relay registry list"
        | "auth relay registry check"
        | "auth relay registry import"
        | "auth relay registry register"
        | "auth relay registry remove"
        | "auth relay registry disable"
        | "auth relay registry enable"
        | "auth account list"
        | "auth account add"
        | "auth account login"
        | "auth account remove"
        | "auth account default"
        | "auth account check"
        | "auth account usage"
        | "auth account tokens"
        | "auth account activity"
        | "auth account pool list"
        | "auth account pool create"
        | "auth account pool set"
        | "auth account pool remove"
        | "auth account relay status"
        | "auth account relay invite"
        | "auth account relay share"
        | "auth account relay unshare"
        | "auth account relay remove"
        | "auth account relay join"
        | "auth account relay settings"
        | "auth account relay leave"
        | "auth account relay retry"
        | "auth provider google revoke" => LeafPlan::Exempt(
            "requires an authenticated identity, bootstrap secret, provider, or relay fixture",
        ),
        "gateway reload"
        | "gateway status"
        | "gateway sessions list"
        | "gateway urls"
        | "gateway usage metrics"
        | "gateway usage calls"
        | "server list"
        | "server get"
        | "server add"
        | "server set"
        | "server remove"
        | "server test"
        | "server status"
        | "server enable"
        | "server disable"
        | "server restart"
        | "server cleanup"
        | "server auth login"
        | "server auth status"
        | "server auth logout"
        | "server discover"
        | "server import"
        | "server pending list"
        | "server pending approve"
        | "server pending reject"
        | "route list"
        | "route get"
        | "route add"
        | "route replace"
        | "route remove"
        | "route test"
        | "loadout list"
        | "loadout get"
        | "loadout add"
        | "loadout set"
        | "loadout remove"
        | "code search"
        | "code describe"
        | "code status"
        | "code catalog status"
        | "code catalog set"
        | "code enable"
        | "code disable"
        | "code ui status"
        | "code ui enable"
        | "code ui disable"
        | "code read status"
        | "code read enable"
        | "code read disable"
        | "code run"
        | "code hints preview"
        | "code hints apply" => {
            LeafPlan::Exempt("requires a live gateway/provider or a purpose-built protocol fixture")
        }
        "snippet list"
        | "snippet get"
        | "snippet run"
        | "snippet add"
        | "snippet validate"
        | "snippet remove"
        | "snippet test"
        | "snippet fixture"
        | "skill list"
        | "skill search"
        | "skill get"
        | "skill read"
        | "skill source list"
        | "skill source trust"
        | "skill source untrust"
        | "skill source exposure set"
        | "skill source exposure clear" => LeafPlan::Exempt(
            "requires repository/plugin artifact fixtures and may create usage or trust state",
        ),
        "doctor auth" | "doctor relay" | "doctor proxy" | "doctor system" | "logs journal" => {
            LeafPlan::Exempt("inspects host services, credentials, network routes, or system logs")
        }
        "setup clients bridge" => LeafPlan::Exempt(
            "starts a long-running MCP bridge using protected saved connection credentials",
        ),
        "setup clients connect"
        | "setup clients list"
        | "setup clients plan"
        | "setup clients register" => LeafPlan::Exempt(
            "inspects installed host clients or mutates their configuration using protected credentials",
        ),
        "setup state"
        | "setup check"
        | "setup repair"
        | "host install"
        | "host update auto enable"
        | "host update auto disable"
        | "host update auto status"
        | "host service unit"
        | "host service install"
        | "host service status"
        | "host service restart"
        | "host service rollback"
        | "host service uninstall" => {
            LeafPlan::Exempt("inspects or mutates the host installation or service manager")
        }
        "auth providers" | "auth credentials" | "config choices" | "config try"
        | "config folders" | "state list" | "state prepare" | "state request" | "state cancel"
        | "state check" => LeafPlan::Exempt(
            "uses installation logs and backup state; exercised in settings_commands_use_an_isolated_installation",
        ),
        "config draft discard"
        | "config proxy set"
        | "state access migrate"
        | "state export"
        | "state verify"
        | "state restore" => LeafPlan::Exempt(
            "requires a configuration/state fixture or intentionally mutates durable state",
        ),
        "cli serve" => LeafPlan::Exempt(
            "starts a long-running stdio transport; cli_mcp::direct_cli_mcp_negotiates_lists_and_calls_without_gateway owns its protocol and lifecycle checks",
        ),
        "serve mcp" | "mcp" | "proxy" => {
            LeafPlan::Exempt("starts a long-running transport and requires lifecycle orchestration")
        }
        "completions refresh" | "completions clear" => {
            LeafPlan::Exempt("intentionally mutates the persistent shell completion cache")
        }
        _ => return None,
    })
}

#[test]
fn every_leaf_has_an_executable_scenario_or_a_reviewed_environment_exemption() {
    let leaves = command_inventory()
        .into_iter()
        .filter(|entry| entry.leaf)
        .collect::<Vec<_>>();
    assert!(!leaves.is_empty());
    let inventory = leaves
        .iter()
        .map(|entry| entry.canonical.join(" "))
        .collect::<std::collections::BTreeSet<_>>();
    let leaf_count = inventory.len();
    let plans = inventory
        .iter()
        .map(|path| {
            let plan = leaf_plan(path);
            assert!(
                plan.is_some(),
                "public CLI leaf has no explicit reviewed plan: {path}"
            );
            (path.clone(), plan.unwrap())
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        plans
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        inventory,
        "the explicit leaf plan must exactly equal the Clap-derived leaf inventory"
    );

    let mut executed = 0;
    let mut exempt = 0;
    for (path, plan) in plans {
        let LeafPlan::Execute {
            args,
            output: expected_output,
        } = plan
        else {
            let LeafPlan::Exempt(reason) = plan else {
                unreachable!()
            };
            assert!(!reason.trim().is_empty(), "empty exemption for {path}");
            exempt += 1;
            continue;
        };
        let home = tempfile::tempdir().unwrap();
        let before = snapshot_tree(home.path());
        let output = runtime_command(home.path(), args).output().unwrap();
        assert!(
            output.status.success(),
            "offline scenario for {} failed: {}",
            path,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "offline scenario wrote stderr: {path}"
        );
        if expected_output == ScenarioOutput::Json {
            let parsed = serde_json::from_slice::<serde_json::Value>(&output.stdout);
            assert!(
                parsed.is_ok(),
                "invalid JSON from {path}: {:?}",
                parsed.err()
            );
        } else {
            assert!(!output.stdout.is_empty(), "empty output from {path}");
        }
        assert_plain_output(&output, &format!("offline leaf scenario for {path}"));
        assert_eq!(
            snapshot_tree(home.path()),
            before,
            "offline scenario for {path} wrote state"
        );
        executed += 1;
    }
    assert_eq!(
        executed, 5,
        "review executable plans when this count changes"
    );
    assert_eq!(
        exempt,
        leaf_count - executed,
        "every non-executed leaf needs a reviewed exemption"
    );
}

#[test]
fn settings_commands_use_an_isolated_installation() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = runtime_command(home.path(), args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    assert!(run(&["auth", "providers"])["providers"].is_array());
    assert!(run(&["auth", "credentials"])["credentials"].is_array());
    assert!(run(&["config", "choices", "mcp.host"])["choices"].is_array());
    assert_eq!(run(&["config", "try", "mcp.host", "127.0.0.1"])["ok"], true);
    assert!(run(&["config", "folders"])["folders"].is_array());
    assert_eq!(run(&["state", "prepare"])["ready"], true);
    assert!(run(&["state", "request"])["requested_at"].is_string());
    assert!(run(&["state", "list"])["requested_at"].is_string());
    assert!(run(&["state", "cancel"])["requested_at"].is_null());
    let missing = runtime_command(home.path(), &["state", "check", "missing-backup", "--json"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let error: serde_json::Value = serde_json::from_slice(&missing.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "not_found");
}

#[test]
fn retired_commands_explain_the_replacement_without_running_it() {
    let output = invoke(&["--json", "setup", "host-service", "restart"]);
    assert_eq!(output.status.code(), Some(2));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(
        error["error"]["cause"]
            .as_str()
            .unwrap()
            .contains("labby host service")
    );
    assert_eq!(error["error"]["side_effects"], "none_expected");
}

#[test]
#[cfg(feature = "gateway")]
fn runtime_json_errors_and_file_logs_preserve_context_without_raw_arguments() {
    let home = tempfile::tempdir().unwrap();
    let output = runtime_command(
        home.path(),
        &[
            "-vv",
            "--json",
            "code",
            "run",
            "--file",
            "private-source-name.js",
        ],
    )
    .output()
    .unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout, Vec::<u8>::new());
    let error: serde_json::Value = serde_json::from_slice(&output.stderr)
        .expect("exactly one JSON error, not mixed console logs");
    assert_eq!(error["command"], "code run");
    assert_eq!(error["error"]["kind"], "invalid_param");
    assert_eq!(error["error"]["side_effects"], "none_expected");
    let request_id = error["request_id"].as_str().expect("correlation id");
    let log_dir = home.path().join(".local/share/labby/logs");
    let logs = std::fs::read_dir(log_dir)
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect::<String>();
    assert!(logs.contains(request_id));
    assert!(logs.contains("elapsed_ms"));
    assert!(logs.contains("code run"));
    assert!(
        !logs.contains("private-source-name.js"),
        "raw arguments must not enter operation logs"
    );
    for line in logs.lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }
}

#[test]
#[cfg(feature = "gateway")]
fn human_errors_remain_visible_with_logging_disabled() {
    let home = tempfile::tempdir().unwrap();
    let output = runtime_command(
        home.path(),
        &["--quiet", "code", "run", "--file", "missing.js"],
    )
    .env("LABBY_LOG", "off")
    .output()
    .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("Error [invalid_param]"));
    assert!(text.contains("Command: labby code run"));
    assert!(text.contains("Effects:"));
    assert!(text.contains("Next:"));
    assert!(text.contains("missing.js"));
}

#[test]
#[cfg(feature = "gateway")]
fn unavailable_file_logging_does_not_panic_or_corrupt_json_errors() {
    let home = tempfile::tempdir().unwrap();
    let blocked = home.path().join("not-a-directory");
    std::fs::write(&blocked, "occupied").unwrap();
    let output = runtime_command(
        home.path(),
        &["--json", "code", "run", "--file", "missing.js"],
    )
    .env("LABBY_LOG_DIR", &blocked)
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(value["error"]["kind"], "invalid_param");
}

#[test]
#[cfg(feature = "gateway")]
fn dry_run_is_json_and_does_not_dispatch_or_open_a_gateway() {
    let home = tempfile::tempdir().unwrap();
    let output = runtime_command(
        home.path(),
        &["--json", "snippet", "remove", "not-present", "--dry-run"],
    )
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["executed"], false);
    assert_eq!(value["action"], "snippets.remove");
}

#[test]
#[cfg(feature = "gateway")]
fn code_catalog_commands_have_bounded_typed_inputs() {
    assert!(Cli::try_parse_from(["labby", "code", "search", "oauth", "--limit", "10"]).is_ok());
    assert!(Cli::try_parse_from(["labby", "code", "describe", "example.tool"]).is_ok());
    for limit in ["0", "101", "not-a-number"] {
        assert!(
            Cli::try_parse_from(["labby", "code", "search", "oauth", "--limit", limit]).is_err()
        );
    }
    assert!(Cli::try_parse_from(["labby", "code", "run"]).is_err());
}

#[test]
fn logs_are_bounded_structured_and_redacted_without_a_journal_dependency() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("process-logs");
    std::fs::create_dir(&dir).unwrap();
    let event = serde_json::json!({"timestamp":"2026-09-19T00:00:00Z","level":"ERROR","target":"labby::cli::audit","fields":{"message":"command failed","request_id":"query-request","token":"unique-log-secret"}});
    std::fs::write(dir.join("lab.test.log"), format!("{event}\n")).unwrap();
    let output = runtime_command(
        home.path(),
        &[
            "--json",
            "logs",
            "--query",
            "query-request",
            "--level",
            "error",
            "--lines",
            "1",
        ],
    )
    .env("LABBY_LOG_DIR", &dir)
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["entries"].as_array().unwrap().len(), 1);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("unique-log-secret"));
    assert_eq!(result["filters"]["limit"], 1);
    assert_eq!(output.stderr, Vec::<u8>::new());
}

/// Joined text of the rolling log files in `dir`; empty when it does not exist.
fn rolling_log_text(dir: &std::path::Path) -> String {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return String::new();
    };
    entries
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect()
}

/// Run a command that always records one failure, then return its request id.
#[cfg(feature = "gateway")]
fn record_one_failure(home: &std::path::Path, process_log_dir: Option<&std::path::Path>) -> String {
    let mut command = runtime_command(home, &["--json", "code", "run", "--file", "missing.js"]);
    if let Some(dir) = process_log_dir {
        command.env("LABBY_LOG_DIR", dir);
    }
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    error["request_id"].as_str().unwrap().to_owned()
}

/// `labby logs` must find `request_id` with the same environment the writer had.
#[cfg(feature = "gateway")]
fn assert_logs_find(
    home: &std::path::Path,
    process_log_dir: Option<&std::path::Path>,
    request_id: &str,
) {
    let mut command = runtime_command(home, &["--json", "logs", "--query", request_id]);
    if let Some(dir) = process_log_dir {
        command.env("LABBY_LOG_DIR", dir);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        !result["entries"].as_array().unwrap().is_empty(),
        "labby logs did not find {request_id}: {result}"
    );
}

#[test]
#[cfg(feature = "gateway")]
fn log_writer_and_logs_command_share_the_env_file_directory() {
    // A byte-order mark, an expansion and a repeated key are
    // read as dotenv loading reads them.
    for body in [
        "LABBY_LOG_DIR=@DIR@\n",
        "\u{feff}LABBY_LOG_DIR='@DIR@'\r\n",
        "LOG_ROOT=@DIR@\nLABBY_LOG_DIR=${LOG_ROOT}\nLABBY_LOG_DIR=/dev/null/unused\n",
        "export LABBY_LOG_DIR = \"@DIR@\" # comment\n",
        "LABBY_LOG_DIR=$HOME/from-env-file\n",
    ] {
        let home = tempfile::tempdir().unwrap();
        let labby_home = home.path().join(".labby");
        let dir = home.path().join("from-env-file");
        std::fs::create_dir(&labby_home).unwrap();
        // The other log controls stay process-only, so this one is ignored.
        let body = format!("{body}LABBY_LOG=off\n").replace("@DIR@", dir.to_str().unwrap());
        std::fs::write(labby_home.join(".env"), &body).unwrap();
        // .env wins over config.toml, as for every other setting.
        std::fs::write(
            labby_home.join("config.toml"),
            format!("[log]\ndir = {:?}\n", home.path().join("from-toml")),
        )
        .unwrap();

        let request_id = record_one_failure(home.path(), None);
        assert!(
            rolling_log_text(&dir).contains(&request_id),
            "the log was not written to the .env directory for {body:?}"
        );
        assert!(!home.path().join("from-toml").exists());
        assert_logs_find(home.path(), None, &request_id);
    }
}

#[test]
#[cfg(feature = "gateway")]
fn odd_env_file_log_directories_stay_shared_by_writer_and_logs_command() {
    // (.env body, expected directory below the working directory)
    for (body, expected) in [
        ("LABBY_LOG_DIR=relative/logs\n", "relative/logs"),
        ("LABBY_LOG_DIR=~/logs\n", "~/logs"),
        ("LABBY_LOG_DIR='$HOME logs'\n", "$HOME logs"),
        // The first entry counts, also when it is blank.
        ("LABBY_LOG_DIR=\nLABBY_LOG_DIR=second\n", "from-toml"),
        ("LABBY_LOG_DIR='  '\n", "from-toml"),
        ("# LABBY_LOG_DIR=commented\n", "from-toml"),
        ("LABBY_LOG_DIR_OLD=other\n", "from-toml"),
        // Loading expands the first LD, the early read the second; both keep the latter.
        ("LD=one\nLD=two\nLABBY_LOG_DIR=$LD\n", "two"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let labby_home = home.path().join(".labby");
        std::fs::create_dir(&labby_home).unwrap();
        std::fs::write(labby_home.join(".env"), body).unwrap();
        std::fs::write(
            labby_home.join("config.toml"),
            format!("[log]\ndir = {:?}\n", home.path().join("from-toml")),
        )
        .unwrap();
        let request_id = record_one_failure(home.path(), None);
        assert!(
            rolling_log_text(&home.path().join(expected)).contains(&request_id),
            "{body:?} did not log to {expected}"
        );
        assert_logs_find(home.path(), None, &request_id);
    }
}

#[test]
#[cfg(feature = "gateway")]
fn env_file_log_directory_comes_from_the_selected_installation() {
    let home = tempfile::tempdir().unwrap();
    let selected = home.path().join("elsewhere");
    for (root, dir) in [
        (home.path().join(".labby"), "by-home"),
        (selected.clone(), "by-labby-home"),
    ] {
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join(".env"),
            format!("LABBY_LOG_DIR={}\n", home.path().join(dir).display()),
        )
        .unwrap();
    }
    for (labby_home, used, unused) in [
        (Some(&selected), "by-labby-home", "by-home"),
        (None, "by-home", "by-labby-home"),
    ] {
        let mut command = runtime_command(
            home.path(),
            &["--json", "code", "run", "--file", "missing.js"],
        );
        command.env_remove("LABBY_HOME");
        if let Some(root) = labby_home {
            command.env("LABBY_HOME", root);
        }
        assert_eq!(command.output().unwrap().status.code(), Some(1));
        assert_ne!(rolling_log_text(&home.path().join(used)), "");
        assert!(!home.path().join(unused).exists());
        std::fs::remove_dir_all(home.path().join(used)).unwrap();
    }
}

#[test]
#[cfg(all(unix, feature = "gateway"))]
fn unusable_env_file_fails_with_an_error_instead_of_waiting() {
    use std::os::unix::fs::PermissionsExt as _;

    for case in ["directory", "unreadable", "malformed", "not utf-8"] {
        let home = tempfile::tempdir().unwrap();
        let env_path = home.path().join(".labby/.env");
        std::fs::create_dir(home.path().join(".labby")).unwrap();
        match case {
            "directory" => std::fs::create_dir(&env_path).unwrap(),
            "malformed" => std::fs::write(&env_path, "SECRET_ONE=a b\nLABBY_LOG_DIR=x\n").unwrap(),
            "not utf-8" => std::fs::write(&env_path, b"A=\xff\nLABBY_LOG_DIR=x\n").unwrap(),
            _ => {
                std::fs::write(&env_path, "LABBY_LOG_DIR=x\n").unwrap();
                std::fs::set_permissions(&env_path, std::fs::Permissions::from_mode(0o000))
                    .unwrap();
                if std::fs::read(&env_path).is_ok() {
                    continue; // running with powers that ignore file modes
                }
            }
        }
        let mut child = runtime_command(
            home.path(),
            &["--json", "code", "run", "--file", "missing.js"],
        )
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            let overdue = std::time::Instant::now() > deadline;
            if overdue {
                child.kill().unwrap();
                child.wait().unwrap();
                assert!(!overdue, "labby did not finish with this .env: {case}");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{case}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("failed to load"), "{case}: {stderr}");
        assert!(!home.path().join("x").exists(), "{case}");
    }
}

#[test]
#[cfg(feature = "gateway")]
fn process_log_directory_wins_over_the_env_file() {
    let home = tempfile::tempdir().unwrap();
    let labby_home = home.path().join(".labby");
    std::fs::create_dir(&labby_home).unwrap();
    let from_file = home.path().join("from-env-file");
    let from_toml = home.path().join("from-toml");
    std::fs::write(
        labby_home.join(".env"),
        format!("LABBY_LOG_DIR={}\n", from_file.display()),
    )
    .unwrap();
    std::fs::write(
        labby_home.join("config.toml"),
        format!("[log]\ndir = {from_toml:?}\n"),
    )
    .unwrap();

    let from_process = home.path().join("from-process");
    let request_id = record_one_failure(home.path(), Some(&from_process));
    assert!(rolling_log_text(&from_process).contains(&request_id));
    assert_logs_find(home.path(), Some(&from_process), &request_id);

    // A blank process value hides the .env entry and means "not set".
    let blank = std::path::Path::new(" ");
    let request_id = record_one_failure(home.path(), Some(blank));
    assert!(rolling_log_text(&from_toml).contains(&request_id));
    assert_logs_find(home.path(), Some(blank), &request_id);
    assert!(!from_file.exists());
}

#[test]
fn serve_writes_its_log_to_the_env_file_directory() {
    let home = tempfile::tempdir().unwrap();
    let labby_home = home.path().join(".labby");
    let dir = home.path().join("from-env-file");
    std::fs::create_dir(&labby_home).unwrap();
    std::fs::write(
        labby_home.join(".env"),
        format!(
            "LABBY_LOG_DIR={}\nLABBY_MCP_HTTP_TOKEN=log-dir-test-token\n",
            dir.display()
        ),
    )
    .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let mut daemon = runtime_command(
        home.path(),
        &["serve", "--host", "127.0.0.1", "--port", &port],
    )
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .spawn()
    .unwrap();
    let default_dir = home.path().join(".labby/logs");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline
        && rolling_log_text(&dir).is_empty()
        && rolling_log_text(&default_dir).is_empty()
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    daemon.kill().unwrap();
    daemon.wait().unwrap();

    assert!(
        !rolling_log_text(&dir).is_empty(),
        "serve did not log to the .env directory"
    );
    assert!(!default_dir.exists());
    let output = runtime_command(home.path(), &["--json", "logs"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn leaf_json_help_includes_the_selected_commands_usage_and_options() {
    let output = invoke(&["help", "host", "service", "restart", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr, Vec::<u8>::new());
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["command"], "labby host service restart");
    assert!(
        document["usage"]
            .as_str()
            .is_some_and(|s| s.contains("labby host service restart")),
        "leaf help lost its usage: {document}"
    );
    assert!(
        document["description"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        document["help"]
            .as_str()
            .is_some_and(|s| s.contains("--json"))
    );
    assert_eq!(
        document["commands"].as_array().unwrap(),
        &Vec::<serde_json::Value>::new()
    );
}

#[test]
fn downstream_json_argument_does_not_change_parser_error_format() {
    let output = invoke(&["host", "unknown", "--", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert!(serde_json::from_slice::<serde_json::Value>(&output.stderr).is_err());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand"));

    let output = invoke(&["--json", "host", "unknown", "--", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(value["error"]["kind"], "invalid_param");
}

#[test]
fn downstream_color_argument_does_not_override_offline_help_style() {
    let output = invoke(&["--color", "plain", "--help", "--", "--color", "color"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.stdout.contains(&0x1b),
        "forwarded argument enabled ANSI styling"
    );
    assert_eq!(output.stderr, Vec::<u8>::new());
}

#[test]
fn public_name_contract_detects_injected_bad_commands_and_aliases() {
    for mut command in [
        clap::Command::new("labby").subcommand(clap::Command::new("bad-command")),
        clap::Command::new("labby").subcommand(clap::Command::new("valid").alias("bad-alias")),
    ] {
        command.build();
        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            public_commands(&command, "labby", &mut Vec::new());
        }))
        .expect_err("negative control: invalid command tree escaped validation");
        let message = failure
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| failure.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("hyphenated public"),
            "unrelated panic is not a passing negative control: {message}"
        );
    }
    let mut valid = clap::Command::new("labby")
        .disable_help_subcommand(true)
        .subcommand(clap::Command::new("list").alias("ls"));
    valid.build();
    let mut paths = Vec::new();
    public_commands(&valid, "labby", &mut paths);
    assert_eq!(paths, ["labby list"]);
}

#[test]
fn setup_validation_recipe_uses_the_executable_cli_grammar() {
    let justfile = include_str!("../../../Justfile").replace("\r\n", "\n");
    for text in [justfile.clone(), justfile.replace('\n', "\r\n")] {
        let mut lines = text.lines();
        assert!(
            lines.any(|line| line == "validate-plugin:"),
            "plugin validation recipe"
        );
        let command = lines
            .take_while(|line| !line.is_empty())
            .find(|line| line.contains("cargo run"))
            .expect("CLI invocation");
        let arguments = command
            .split_once(" -- ")
            .expect("cargo argument boundary")
            .1;
        let argv = std::iter::once("labby").chain(arguments.split_whitespace());
        Cli::try_parse_from(argv).expect("setup-validation recipe must use valid Labby arguments");
    }
}

fn snapshot_tree(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn visit(
        root: &std::path::Path,
        path: &std::path::Path,
        entries: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            assert!(
                !kind.is_symlink(),
                "test fixture must not escape its sandbox"
            );
            entries.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                if kind.is_dir() {
                    None
                } else {
                    Some(std::fs::read(&path).unwrap())
                },
            );
            if kind.is_dir() {
                visit(root, &path, entries);
            }
        }
    }
    let mut entries = std::collections::BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}

#[test]
fn offline_help_and_completion_do_not_write_installation_state() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".labby")).unwrap();
    std::fs::write(home.path().join(".labby/config.toml"), "[broken").unwrap();
    let before = snapshot_tree(home.path());
    assert!(!before.is_empty(), "nonempty fixture required");
    for args in [vec!["help", "--all", "--json"], vec!["completions", "bash"]] {
        let output = runtime_command(home.path(), &args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_ne!(output.stdout, Vec::<u8>::new());
        assert_eq!(
            snapshot_tree(home.path()),
            before,
            "offline discovery wrote state: {args:?}"
        );
    }
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn snippet_preview_and_confirmation_preserve_state_until_explicit_removal() {
    // No Labby server is configured, so these snippet commands use the local store.
    let home = tempfile::tempdir().unwrap();
    async fn run(home: &std::path::Path, args: &[&str]) -> Output {
        let mut command = tokio::process::Command::from(runtime_command(home, args));
        // Every command logs; only saved state is compared.
        command.env("LABBY_LOG_DIR", home.join("logs"));
        command.kill_on_drop(true);
        tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
            .await
            .expect("CLI hung or unexpectedly prompted")
            .unwrap()
    }
    let create = run(
        home.path(),
        &[
            "--json",
            "snippet",
            "add",
            "preserved",
            "--code",
            "async () => ({ preserved: true })",
            "--description",
            "Lifecycle regression fixture",
        ],
    )
    .await;
    assert!(
        create.status.success(),
        "{}",
        String::from_utf8_lossy(&create.stderr)
    );
    serde_json::from_slice::<serde_json::Value>(&create.stdout).unwrap();
    let state = home.path().join(".labby");
    let before = snapshot_tree(&state);
    assert!(
        before.values().any(Option::is_some),
        "creation must produce actual saved content"
    );

    let preview = run(
        home.path(),
        &["--json", "snippet", "remove", "preserved", "--dry-run"],
    )
    .await;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(value["executed"], false);
    assert_eq!(snapshot_tree(&state), before, "dry-run changed saved state");

    let blocked = run(home.path(), &["--json", "snippet", "remove", "preserved"]).await;
    assert_eq!(blocked.status.code(), Some(1));
    assert_eq!(blocked.stdout, Vec::<u8>::new());
    let error: serde_json::Value = serde_json::from_slice(&blocked.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "confirmation_required");
    assert_eq!(error["error"]["side_effects"], "none_expected");
    assert_eq!(
        snapshot_tree(&state),
        before,
        "refused removal changed saved state"
    );

    // Positive control: the same resource really can be removed when confirmed.
    let removed = run(
        home.path(),
        &["--json", "snippet", "remove", "preserved", "--yes"],
    )
    .await;
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert_ne!(
        snapshot_tree(&state),
        before,
        "confirmed removal did not change state"
    );
    let missing = run(home.path(), &["--json", "snippet", "get", "preserved"]).await;
    assert!(!missing.status.success(), "removed snippet still exists");
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn snippet_commands_with_a_configured_server_never_fall_back_to_the_local_store() {
    let home = tempfile::tempdir().unwrap();
    // A configured server that answers nothing Labby recognises (every path is a 404).
    let gateway = wiremock::MockServer::start().await;
    let mut command = tokio::process::Command::from(runtime_command(
        home.path(),
        &[
            "--json",
            "snippet",
            "add",
            "remote-only",
            "--code",
            "async () => ({ remote: true })",
            "--description",
            "Remote store regression fixture",
        ],
    ));
    command
        .env("LABBY_SERVER_URL", gateway.uri())
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
        .await
        .expect("CLI hung or unexpectedly prompted")
        .unwrap();
    assert!(
        !output.status.success(),
        "snippet add succeeded without the configured server: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !gateway.received_requests().await.unwrap().is_empty(),
        "snippet add never contacted the configured server"
    );
    // The local store may not even exist; if it does, it must not hold the snippet.
    let state = home.path().join(".labby");
    assert!(
        !state.exists()
            || snapshot_tree(&state).values().flatten().all(|bytes| !bytes
                .windows(b"remote: true".len())
                .any(|window| window == b"remote: true")),
        "snippet add wrote the snippet to the local store"
    );
}

#[test]
fn raw_journal_mode_rejects_json_before_starting_any_external_process() {
    let home = tempfile::tempdir().unwrap();
    let output = runtime_command(home.path(), &["--json", "logs", "journal", "--follow"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "invalid_param");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("No journal process was started")
    );
}

#[test]
fn agent_messages_opt_in_is_available_on_serve_and_mcp() {
    for command in ["serve", "mcp"] {
        assert!(Cli::try_parse_from(["labby", command, "--agent-messages"]).is_ok());
        let output = invoke(&[command, "--help"]);
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("--agent-messages"));
    }
}

#[test]
fn host_install_reports_the_installed_path_in_the_selected_format() {
    let home = tempfile::tempdir().unwrap();
    let installed = home
        .path()
        .join(".local")
        .join("bin")
        .join(format!("labby{}", std::env::consts::EXE_SUFFIX));
    let install = |program: &std::path::Path, json: bool| {
        let mut command = Command::new(program);
        command
            .args(["host", "install"])
            .env("HOME", home.path())
            .env("LABBY_HOME", home.path().join(".labby"))
            .env("LABBY_SKIP_SETUP", "1");
        if json {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let source = std::path::Path::new(env!("CARGO_BIN_EXE_labby"));

    assert_eq!(
        install(source, false),
        format!("installed -> {}\n", installed.display())
    );
    assert!(installed.is_file());

    // A fresh copy, and the installed binary finding itself already in place.
    for program in [source, installed.as_path()] {
        let stdout = install(program, true);
        let report: serde_json::Value = serde_json::from_str(&stdout)
            .map_err(|error| format!("stdout is not one JSON document: {error}: {stdout}"))
            .unwrap();
        assert_eq!(
            report,
            serde_json::json!({ "path": installed.to_str().unwrap() })
        );
    }
}
