use std::cell::Cell;
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::cli::helpers::{
    print_dry_run, print_dry_run_on, run_action_command, run_confirmable_action_command,
    run_confirmable_action_command_on,
};
use crate::config::LabConfig;
use crate::output::OutputFormat;

#[derive(Debug, Args)]
pub struct SnippetsArgs {
    #[command(subcommand)]
    pub command: SnippetsCommand,
}

#[derive(Debug, Subcommand)]
pub enum SnippetsCommand {
    /// List built-in and user snippets.
    List,
    /// Show one snippet body and metadata.
    Get(SnippetNameArgs),
    /// Execute a snippet through gateway Code Mode.
    #[command(name = "run")]
    Exec(SnippetExecArgs),
    /// Add a user snippet. Existing snippets require explicit --force replacement.
    #[command(name = "add")]
    Create(SnippetCreateArgs),
    /// Validate a snippet without saving or executing it.
    Validate(SnippetValidateArgs),
    /// Let agents find and run a snippet again.
    Enable(SnippetNameArgs),
    /// Hide a snippet from agents without removing it.
    Disable(SnippetNameArgs),
    /// Remove a user snippet.
    Remove(SnippetRemoveArgs),
    /// Test with deterministic fixtures; use --live to contact upstreams.
    Test(SnippetTestArgs),
    /// Generate an editable fixture from tool schemas without executing tools.
    Fixture(SnippetFixtureArgs),
}

#[derive(Debug, Args)]
pub struct SnippetFixtureArgs {
    pub name: String,
    /// Exact tool IDs for legacy snippets without declarations.
    #[arg(long = "tool")]
    pub tools: Vec<String>,
    /// Compare current contracts with a saved fixture; never execute tools.
    #[arg(long, conflicts_with_all = ["output", "results"])]
    pub check: Option<PathBuf>,
    /// Saved schema map keyed by upstream::tool, used instead of the gateway's live schemas.
    #[arg(long)]
    pub schemas: Option<PathBuf>,
    /// Synthetic result overrides keyed by upstream::tool.
    #[arg(long)]
    pub results: Option<PathBuf>,
    /// Populate optional fields and one array item, or generate minimal values.
    #[arg(long, default_value = "populated", value_parser = ["populated", "minimal"])]
    pub variant: String,
    /// Save the generated fixture to a new file; existing files are never overwritten.
    #[arg(long)]
    pub output: Option<PathBuf>,
    #[arg(long = "param", value_name = "KEY=VALUE")]
    pub params: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SnippetNameArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct SnippetExecArgs {
    pub name: String,
    /// Input values passed to the snippet as key=value pairs.
    #[arg(long = "param", value_name = "KEY=VALUE")]
    pub params: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SnippetTestArgs {
    pub name: Option<String>,
    /// Test every listed snippet using its sibling .test.json fixture.
    #[arg(long, conflicts_with = "name", default_value_t = false)]
    pub all: bool,
    /// Contact real upstreams instead of using fixtures.
    #[arg(long, conflicts_with = "fixture", default_value_t = false)]
    pub live: bool,
    /// Read a deterministic JSON fixture instead of the sibling .test.json file.
    #[arg(long, conflicts_with_all = ["live", "all"])]
    pub fixture: Option<PathBuf>,
    /// Input values passed to the snippet as key=value pairs.
    #[arg(long = "param", value_name = "KEY=VALUE")]
    pub params: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SnippetCreateArgs {
    pub name: String,
    /// Read snippet body from a file.
    #[arg(long, conflicts_with = "code")]
    pub file: Option<PathBuf>,
    /// Inline snippet body.
    #[arg(long, conflicts_with = "file")]
    pub code: Option<String>,
    /// Human-readable snippet description for generated frontmatter.
    #[arg(long)]
    pub description: Option<String>,
    /// Overwrite an existing user snippet.
    #[arg(long, short = 'f', default_value_t = false)]
    pub force: bool,
    /// Allow a user snippet whose name matches a built-in snippet, so it
    /// resolves in place of the built-in.
    #[arg(long, default_value_t = false)]
    pub shadow_builtin: bool,
}

#[derive(Debug, Args)]
pub struct SnippetValidateArgs {
    /// Existing snippet name or filename stem for --file/--code validation.
    pub name: String,
    /// Validate snippet body from a file instead of an existing snippet.
    #[arg(long, conflicts_with = "code")]
    pub file: Option<PathBuf>,
    /// Validate inline snippet body instead of an existing snippet.
    #[arg(long, conflicts_with = "file")]
    pub code: Option<String>,
}

#[derive(Debug, Args)]
pub struct SnippetRemoveArgs {
    pub name: String,
    /// Confirm removal without prompting.
    #[arg(short = 'y', long, default_value_t = false)]
    pub yes: bool,
    /// Alias for --yes.
    #[arg(long = "no-confirm", default_value_t = false)]
    pub no_confirm: bool,
    /// Show what would be removed without deleting it.
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,
}

pub async fn run(
    args: SnippetsArgs,
    format: OutputFormat,
    config: &LabConfig,
    team_id: Option<&str>,
) -> Result<ExitCode> {
    if let SnippetsCommand::Fixture(args) = args.command {
        return generate_fixture(args, format, config, team_id).await;
    }
    // A configured remote (--server, --context, a selected context, or
    // LABBY_SERVER_URL) owns the snippet store: every list, read, write,
    // removal, run and test goes to it, never to this machine's ~/.labby.
    if remote_target_configured(config)
        && let Some(live) = crate::live_gateway::detect(config, "cli").await?
        && !live.allows_local_fallback()
    {
        // The server's snippet API does not scope work to a Team yet, so a
        // Team selection is refused rather than silently run with root authority.
        validate_remote_team_selection(team_id)?;
        return run_on_remote_store(args.command, live, format).await;
    }
    let needs_upstreams = matches!(&args.command, SnippetsCommand::Exec(_))
        || matches!(&args.command, SnippetsCommand::Test(test) if test.live);
    if needs_upstreams {
        if let Some(live) = crate::live_gateway::detect(config, "cli").await? {
            validate_remote_team_selection(team_id)?;
            return run_on_selected_daemon(args.command, live, format).await;
        }
        crate::cli::gateway::build_manager(config, true).await?;
    }

    let (action, params, yes, dry_run) = snippet_action(args.command)?;

    if dry_run {
        print_dry_run("snippets", &action, &params, format)?;
        return Ok(ExitCode::SUCCESS);
    }

    if action == "snippets.remove" {
        return run_confirmable_action_command(
            "snippets",
            crate::dispatch::snippets::ACTIONS,
            action,
            params,
            yes,
            format,
            |action, params| async move { dispatch_direct_store(&action, params, None).await },
        )
        .await;
    }

    let test_failed = Cell::new(false);
    let failed_flag = &test_failed;
    let source_limit = config.code_mode.max_source_bytes;
    let exit = run_action_command(
        "snippets",
        action,
        params,
        format,
        |action, params| async move {
            let report = dispatch_direct_store(
                &action,
                params,
                (action == "snippets.test").then_some(source_limit),
            )
            .await?;
            if action == "snippets.test" {
                failed_flag.set(report["passed"] != true);
            }
            Ok(report)
        },
    )
    .await?;
    Ok(if test_failed.get() {
        ExitCode::FAILURE
    } else {
        exit
    })
}

/// Direct local store dispatch is a distinct process owner from a local
/// gateway manager. Register only after remote selection, dry run and any
/// destructive confirmation; leave execution/fixture/cancellation unresolved.
async fn dispatch_direct_store(
    action: &str,
    params: Value,
    source_limit: Option<usize>,
) -> Result<Value, crate::dispatch::error::ToolError> {
    #[cfg(target_os = "linux")]
    let local_owner = if crate::dispatch::gateway::current_gateway_manager().is_none() {
        let paths = crate::installation::InstallationPaths::resolve().map_err(|_| {
            crate::dispatch::error::ToolError::internal_message(
                "local snippet installation unavailable; operation not started",
            )
        })?;
        crate::update_drain::external_local::ensure_owner(&paths).map_err(|error| {
            tracing::warn!(%error, "local snippet operation deferred");
            crate::dispatch::error::ToolError::Sdk {
                sdk_kind: "service_unavailable".into(),
                message: "local snippet ownership unavailable; operation not started".into(),
            }
        })?;
        Some(paths)
    } else {
        // The direct local manager builder already registered its lifetime.
        None
    };
    let result = if let Some(source_limit) = source_limit {
        crate::dispatch::snippets::dispatch::dispatch_with_source_limit(
            action,
            params,
            source_limit,
        )
        .await
    } else {
        crate::dispatch::snippets::dispatch(action, params).await
    };
    #[cfg(target_os = "linux")]
    if let Some(paths) = local_owner
        && let Ok(report) = &result
    {
        if !direct_metadata_completed(action, report)
            || crate::dispatch::gateway::current_gateway_manager().is_some()
        {
            tracing::warn!(
                reason = "local_snippet_terminal_evidence_unavailable",
                "local snippet receipt remains unsettled; result unchanged"
            );
            return result;
        }
        // The actual scoped filesystem worker returned. Some metadata
        // operations also compile (never execute) a snippet in a retained
        // parser child. Reap and join that exact local owner before retiring
        // this ledger receipt. A cancelled waiter leaves it unresolved.
        let closed = tokio::task::spawn_blocking(labby_codemode::finish_local_snippet_checks)
            .await
            .is_ok_and(|closed| closed);
        if !closed {
            tracing::warn!(
                reason = "local_snippet_checker_shutdown_unverified",
                "local snippet receipt remains unsettled; result unchanged"
            );
        } else if crate::update_drain::external_local::settle_local_owner(&paths).is_err() {
            tracing::warn!(
                reason = "local_snippet_terminal_receipt_unavailable",
                "local snippet receipt remains unsettled; result unchanged"
            );
        }
    }
    result
}

#[cfg(target_os = "linux")]
fn direct_metadata_completed(action: &str, report: &Value) -> bool {
    match action {
        "snippets.get" | "snippets.create" => report["name"].is_string(),
        "snippets.remove" => report["removed"] == true,
        "snippets.validate" => report["valid"] == true,
        "snippets.list" => {
            // The public list omits its private incomplete reason. Any
            // skipped file/diagnostic may hide a checker timeout or I/O
            // failure, so do not use such a result as terminal proof.
            report["snippets"].is_array()
                && report["diagnostics"].as_array().is_some_and(Vec::is_empty)
                && report["diagnostics_omitted"] == 0
        }
        _ => false,
    }
}

/// Maps a snippet subcommand to its action, params, confirmation and dry-run
/// flags. Shared by the local store and a configured remote.
fn snippet_action(command: SnippetsCommand) -> Result<(String, Value, bool, bool)> {
    Ok(match command {
        SnippetsCommand::Fixture(_) => {
            anyhow::bail!("fixture generation is handled before store dispatch")
        }
        SnippetsCommand::List => ("snippets.list".to_string(), json!({}), true, false),
        SnippetsCommand::Get(args) => (
            "snippets.get".to_string(),
            json!({ "name": args.name }),
            true,
            false,
        ),
        SnippetsCommand::Enable(args) => (
            "snippets.set_agent_access".to_string(),
            json!({ "name": args.name, "allowed": true }),
            true,
            false,
        ),
        SnippetsCommand::Disable(args) => (
            "snippets.set_agent_access".to_string(),
            json!({ "name": args.name, "allowed": false }),
            true,
            false,
        ),
        SnippetsCommand::Exec(args) => (
            "snippets.exec".to_string(),
            json!({
                "name": args.name,
                "params": crate::cli::params::parse_kv_params(args.params)?,
            }),
            true,
            false,
        ),
        SnippetsCommand::Create(args) => (
            "snippets.create".to_string(),
            json!({
                "name": args.name,
                "body": read_snippet_body(args.code, args.file)?,
                "description": args.description,
                "force": args.force,
                "shadow_builtin": args.shadow_builtin,
            }),
            true,
            false,
        ),
        SnippetsCommand::Validate(args) => {
            let body = match (args.code, args.file) {
                (Some(code), None) => Some(code),
                (None, Some(path)) => Some(std::fs::read_to_string(path)?),
                (None, None) => None,
                (Some(_), Some(_)) => unreachable!("clap enforces conflicts_with"),
            };
            (
                "snippets.validate".to_string(),
                json!({
                    "name": args.name,
                    "body": body,
                }),
                true,
                false,
            )
        }
        SnippetsCommand::Remove(args) => (
            "snippets.remove".to_string(),
            json!({ "name": args.name }),
            args.yes || args.no_confirm,
            args.dry_run,
        ),
        SnippetsCommand::Test(args) => (
            "snippets.test".to_string(),
            json!({
                "name": args.name,
                "all": args.all,
                "live": args.live,
                "fixture": read_fixture(args.fixture)?,
                "params": crate::cli::params::parse_kv_params(args.params)?,
            }),
            true,
            false,
        ),
    })
}

/// Whether the caller configured a remote Labby for this invocation, as
/// opposed to the opportunistic local-daemon probe.
fn remote_target_configured(config: &LabConfig) -> bool {
    config.cli_target.is_some()
        || ["CLAUDE_PLUGIN_OPTION_SERVER_URL", "LABBY_SERVER_URL"]
            .iter()
            .any(|name| std::env::var(name).is_ok_and(|value| !value.trim().is_empty()))
}

/// Name the server in what it answered, so output from its store cannot be
/// taken for this machine's.
fn answered_by(server: &str, mut report: Value) -> Value {
    if let Some(object) = report.as_object_mut() {
        object.insert("server".into(), server.into());
    }
    report
}

/// Runs and tests can take as long as Code Mode allows; store reads and
/// writes keep the client's ordinary bound.
const REMOTE_EXECUTION_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(10);

async fn run_on_remote_store(
    command: SnippetsCommand,
    live: crate::live_gateway::LiveGateway,
    format: OutputFormat,
) -> Result<ExitCode> {
    let command = match command {
        SnippetsCommand::Test(args) if args.all => {
            return test_all_on_remote_store(args, live, format).await;
        }
        other => other,
    };
    let (action, params, yes, dry_run) = snippet_action(command)?;
    let server = labby_runtime::redact::redact_url(live.server_url());
    let server = server.as_str();
    if dry_run {
        print_dry_run_on(Some(server), "snippets", &action, &params, format)?;
        return Ok(ExitCode::SUCCESS);
    }
    let live = if matches!(action.as_str(), "snippets.exec" | "snippets.test") {
        live.with_dispatch_timeout(REMOTE_EXECUTION_TIMEOUT)
    } else {
        live
    };
    if action == "snippets.remove" {
        return run_confirmable_action_command_on(
            Some(server),
            "snippets",
            crate::dispatch::snippets::ACTIONS,
            action,
            params,
            yes,
            format,
            |action, params| async move {
                live.dispatch_snippets_action(&action, params)
                    .await
                    .map(|report| answered_by(server, report))
            },
        )
        .await;
    }
    let test_failed = Cell::new(false);
    let failed_flag = &test_failed;
    let live = &live;
    let exit = run_action_command(
        "snippets",
        action,
        params,
        format,
        |action, params| async move {
            let report = live.dispatch_snippets_action(&action, params).await?;
            if action == "snippets.test" {
                failed_flag.set(report["passed"] != true);
            }
            Ok(answered_by(server, report))
        },
    )
    .await?;
    Ok(if test_failed.get() {
        ExitCode::FAILURE
    } else {
        exit
    })
}

/// "test --all" against a remote store: one request per snippet, each with
/// its own execution budget, so the whole run is not squeezed into a single
/// clamped request.
async fn test_all_on_remote_store(
    args: SnippetTestArgs,
    live: crate::live_gateway::LiveGateway,
    format: OutputFormat,
) -> Result<ExitCode> {
    anyhow::ensure!(
        args.name.is_none() && args.fixture.is_none(),
        "test --all cannot be combined with a snippet name or --fixture"
    );
    let params = crate::cli::params::parse_kv_params(args.params)?;
    let names = remote_store_snippet_names(
        &live
            .dispatch_snippets_action("snippets.list", json!({}))
            .await?,
    )?;
    let server = labby_runtime::redact::redact_url(live.server_url());
    let live = live.with_dispatch_timeout(REMOTE_EXECUTION_TIMEOUT);
    let mut results = Vec::with_capacity(names.len());
    for name in names {
        let request = json!({"name": name, "live": args.live, "params": params});
        let mut report = match live
            .dispatch_snippets_action("snippets.test", request)
            .await
        {
            Ok(report) => report,
            Err(error) => json!({"name": name, "passed": false, "error": error.to_string()}),
        };
        compact_bulk_report(&mut report);
        results.push(report);
    }
    let passed = !results.is_empty() && results.iter().all(|value| value["passed"] == true);
    let report = answered_by(&server, json!({"passed": passed, "results": results}));
    crate::output::print(&report, format)?;
    Ok(remote_test_exit_code(passed))
}

fn remote_store_snippet_names(list: &Value) -> Result<std::collections::BTreeSet<String>> {
    let names: std::collections::BTreeSet<String> = list["snippets"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("the configured server returned no snippet list"))?
        .iter()
        .filter_map(|snippet| snippet["name"].as_str().map(str::to_owned))
        .collect();
    anyhow::ensure!(
        names.len() <= 100,
        "test --all is bounded to 100 snippets; test named subsets instead"
    );
    Ok(names)
}

async fn generate_fixture(
    args: SnippetFixtureArgs,
    format: OutputFormat,
    config: &LabConfig,
    team_id: Option<&str>,
) -> Result<ExitCode> {
    let saved = args.schemas.is_some();
    let schemas = read_fixture(args.schemas)?;
    let results = read_fixture(args.results)?.unwrap_or_else(|| json!({}));
    let params = json!({"name":args.name,"params":crate::cli::params::parse_kv_params(args.params)?,
        "schemas":schemas,"results":results,"variant":args.variant,
        "tools":if args.tools.is_empty() {None} else {Some(args.tools)}, "check":read_fixture(args.check)?});
    // A configured remote owns the snippet store, so it resolves the snippet
    // and builds the fixture; only the output file is written here.
    let report = if remote_target_configured(config)
        && let Some(live) = crate::live_gateway::detect(config, "cli").await?
        && !live.allows_local_fallback()
    {
        validate_remote_team_selection(team_id)?;
        answered_by(
            &labby_runtime::redact::redact_url(live.server_url()),
            live.dispatch_snippets_action("snippets.fixture", params)
                .await?,
        )
    } else if !saved {
        if let Some(live) = crate::live_gateway::detect(config, "cli").await? {
            validate_remote_team_selection(team_id)?;
            crate::dispatch::snippets::generate_remote_fixture(&live, params).await?
        } else {
            crate::cli::gateway::build_manager(config, true).await?;
            crate::dispatch::snippets::dispatch("snippets.fixture", params).await?
        }
    } else {
        dispatch_direct_store("snippets.fixture", params, None).await?
    };
    if report["ready"] == true
        && let Some(path) = args.output
    {
        crate::dispatch::snippets::write_fixture_output(&path, &report["fixture"])?;
    }
    crate::output::print(&report, format)?;
    Ok(remote_test_exit_code(report["ready"] == true))
}

fn read_fixture(path: Option<PathBuf>) -> Result<Option<Value>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let cap = labby_codemode::snippet::harness::MAX_FIXTURE_BYTES;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((cap + 1) as u64)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= cap, "fixture exceeds 512 KiB");
    Ok(Some(serde_json::from_slice(&bytes)?))
}

async fn run_on_selected_daemon(
    command: SnippetsCommand,
    live: crate::live_gateway::LiveGateway,
    format: OutputFormat,
) -> Result<ExitCode> {
    match command {
        SnippetsCommand::Exec(args) => {
            let params = crate::cli::params::parse_kv_params(args.params)?;
            let response = execute_remote_snippet(&live, &args.name, params).await?;
            crate::output::print(&response, format)?;
            Ok(ExitCode::SUCCESS)
        }
        SnippetsCommand::Test(args) => {
            let params = crate::cli::params::parse_kv_params(args.params)?;
            if args.all {
                let names = remote_bulk_snippet_names(
                    &crate::dispatch::helpers::lab_home(),
                    &crate::dispatch::snippets::store::builtin_snippet_dir(),
                )?;
                let mut results = Vec::with_capacity(names.len());
                for name in names {
                    let result = test_remote_snippet(&live, &name, params.clone()).await;
                    let mut report = match result {
                        Ok(value) => value,
                        Err(error) => {
                            json!({"name": name, "passed": false, "error": error.to_string()})
                        }
                    };
                    compact_bulk_report(&mut report);
                    results.push(report);
                }
                let passed =
                    !results.is_empty() && results.iter().all(|value| value["passed"] == true);
                crate::output::print(&json!({"passed": passed, "results": results}), format)?;
                Ok(remote_test_exit_code(passed))
            } else {
                let name = args
                    .name
                    .ok_or_else(|| anyhow::anyhow!("provide a snippet name or --all"))?;
                let result = test_remote_snippet(&live, &name, params).await?;
                crate::output::print(&result, format)?;
                Ok(remote_test_exit_code(result["passed"] == true))
            }
        }
        _ => unreachable!("only executable snippet commands select a daemon"),
    }
}

fn remote_bulk_snippet_names(
    lab_home: &std::path::Path,
    builtin_dir: &std::path::Path,
) -> Result<std::collections::BTreeSet<String>> {
    let names =
        crate::dispatch::snippets::store::list_snippets_with_diagnostics(lab_home, builtin_dir)?
            .names();
    anyhow::ensure!(
        names.len() <= 100,
        "test --all is bounded to 100 snippets; test named subsets instead"
    );
    Ok(names)
}

async fn test_remote_snippet(
    live: &crate::live_gateway::LiveGateway,
    name: &str,
    params: Value,
) -> Result<Value> {
    let response = execute_remote_snippet(live, name, params).await?;
    let passed = remote_snippet_passed(&response);
    Ok(json!({"name": name, "passed": passed, "response": response}))
}

fn remote_snippet_passed(response: &Value) -> bool {
    let calls_passed = response["calls"]
        .as_array()
        .is_some_and(|calls| calls.iter().all(|call| call["ok"] == true));
    let result_passed = response["result"]
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let shaped_or_truncated = response["result_shaping"]["changed"] == true
        || response["result_shaping"]["truncated"] == true
        || response["result"].get("truncated") == Some(&Value::Bool(true));
    calls_passed && result_passed && response.get("result").is_some() && !shaped_or_truncated
}

fn remote_test_exit_code(passed: bool) -> ExitCode {
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn compact_bulk_report(report: &mut Value) {
    let diagnostics = if report["passed"] == false {
        report.get("response").map(|response| {
            json!({
                "failed_calls": response["calls"].as_array().map_or(0, |calls| calls.iter().filter(|call| call["ok"] != true).count()),
                "missing_result": response.get("result").is_none(),
                "result_failed": response["result"]["ok"] == false,
                "result_shaped": response["result_shaping"]["changed"] == true
                    || response["result_shaping"]["truncated"] == true
                    || response["result"]["truncated"] == true,
            })
        })
    } else {
        None
    };
    if let Some(object) = report.as_object_mut() {
        object.remove("result");
        object.remove("response");
        object.remove("calls");
        if let Some(diagnostics) = diagnostics {
            object.insert("diagnostics".into(), diagnostics);
        }
    }
}

fn validate_remote_team_selection(team_id: Option<&str>) -> Result<()> {
    anyhow::ensure!(
        team_id.is_none(),
        "remote snippet commands cannot apply --team-id: the configured server does not scope snippets to a Team yet; run them without a Team selection or use a Team-bound gateway endpoint"
    );
    Ok(())
}

#[cfg(test)]
mod remote_snippet_tests {
    use super::*;

    #[test]
    fn remote_store_names_come_from_the_server_list_and_stay_bounded() {
        let list = json!({"snippets": [{"name": "b"}, {"name": "a"}, {"name": "a"}]});
        let names: Vec<_> = remote_store_snippet_names(&list)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(names, ["a", "b"]);
        let many: Vec<_> = (0..101).map(|i| json!({"name": format!("s{i}")})).collect();
        assert!(remote_store_snippet_names(&json!({"snippets": many})).is_err());
        assert!(remote_store_snippet_names(&json!({})).is_err());
    }

    #[test]
    fn bulk_tests_deduplicate_shadowed_names_and_bound_unique_names() {
        let dir = tempfile::tempdir().unwrap();
        let builtin = dir.path().join("builtin");
        let home = dir.path().join("home");
        let user = labby_codemode::snippet::store::user_snippet_dir(&home);
        std::fs::create_dir_all(&builtin).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        for index in 0..100 {
            let filename = format!("snippet-{index:03}.js");
            std::fs::write(builtin.join(&filename), "async () => 'builtin'").unwrap();
            std::fs::write(user.join(filename), "async () => 'override'").unwrap();
        }
        let names = remote_bulk_snippet_names(&home, &builtin).unwrap();
        assert_eq!(names.len(), 100);
        assert_eq!(
            names.iter().filter(|name| *name == "snippet-000").count(),
            1
        );
        let resolved =
            labby_codemode::snippet::store::resolve_snippet(&home, &builtin, "snippet-000")
                .unwrap();
        assert_eq!(resolved.path, user.join("snippet-000.js"));
        std::fs::write(user.join("extra.js"), "async () => true").unwrap();
        assert!(remote_bulk_snippet_names(&home, &builtin).is_err());
    }

    #[test]
    fn live_verdict_requires_a_result_successful_calls_and_complete_output() {
        assert!(remote_snippet_passed(&json!({"result": null, "calls": []})));
        for response in [
            json!({"calls": []}),
            json!({"result": {"ok": false}, "calls": []}),
            json!({"result": true, "calls": [{"ok": false}]}),
            json!({"result": true, "calls": [], "result_shaping": {"truncated": true}}),
            json!({"result": true, "calls": [], "result_shaping": {"changed": true}}),
            json!({"result": {"truncated": true}, "calls": []}),
        ] {
            assert!(!remote_snippet_passed(&response), "{response}");
        }
    }

    #[test]
    fn failed_live_verdict_sets_failure_exit_status() {
        assert_eq!(remote_test_exit_code(false), ExitCode::FAILURE);
        assert_eq!(remote_test_exit_code(true), ExitCode::SUCCESS);
    }

    #[test]
    fn selected_team_is_rejected_before_remote_execution() {
        assert!(validate_remote_team_selection(Some("team-alpha")).is_err());
        assert!(validate_remote_team_selection(None).is_ok());
    }

    #[test]
    fn bulk_reports_keep_verdicts_without_large_payloads() {
        let mut report = json!({
            "name": "demo", "passed": false,
            "response": {"result": [1, 2, 3], "calls": [{"ok": false}]},
            "error": "failed"
        });
        compact_bulk_report(&mut report);
        assert_eq!(
            report,
            json!({
                "name": "demo", "passed": false, "error": "failed",
                "diagnostics": {"failed_calls": 1, "missing_result": false,
                    "result_failed": false, "result_shaped": false}
            })
        );
    }
}

async fn execute_remote_snippet(
    live: &crate::live_gateway::LiveGateway,
    name: &str,
    params: Value,
) -> Result<Value> {
    use crate::dispatch::snippets::store::{builtin_snippet_dir, resolve_snippet};
    let snippet = resolve_snippet(
        &crate::dispatch::helpers::lab_home(),
        &builtin_snippet_dir(),
        name,
    )?;
    let format = if snippet.path.extension().is_some_and(|ext| ext == "js")
        && crate::dispatch::snippets::store::frontmatter(&snippet.body)?.is_none()
    {
        crate::dispatch::snippets::store::SnippetSourceFormat::JavaScript
    } else {
        crate::dispatch::snippets::store::SnippetSourceFormat::Markdown
    };
    Ok(live
        .call_snippet_source(name, &snippet.body, format, params)
        .await?)
}

fn read_snippet_body(code: Option<String>, file: Option<PathBuf>) -> Result<String> {
    match (code, file) {
        (Some(code), None) => Ok(code),
        (None, Some(path)) => Ok(std::fs::read_to_string(path)?),
        _ => anyhow::bail!("provide exactly one of --code or --file"),
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "snippets_local_receipt_tests.rs"]
mod local_receipt_tests;
