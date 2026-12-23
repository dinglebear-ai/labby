//! End-to-end fixture tests use the real product CLI and QuickJS child process.
use serde_json::{Value, json};
use std::{fs, process::Command};

fn run(name: &str, source: &str, fixture: Value, input: &[&str]) -> (bool, Value) {
    run_with_config(name, source, fixture, input, None)
}

fn run_with_config(
    name: &str,
    source: &str,
    fixture: Value,
    input: &[&str],
    config: Option<&str>,
) -> (bool, Value) {
    let home = tempfile::tempdir().expect("temporary fixture home");
    if let Some(config) = config {
        fs::write(home.path().join("config.toml"), config).unwrap();
    }
    let snippets = home.path().join("snippets");
    fs::create_dir(&snippets).unwrap();
    fs::write(snippets.join(format!("{name}.md")), source).unwrap();
    fs::write(
        snippets.join(format!("{name}.test.json")),
        serde_json::to_vec(&fixture).unwrap(),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
    command
        .env_clear()
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("LABBY_HOME", home.path())
        .env("LABBY_CODE_MODE_RUNNER_EXE", env!("CARGO_BIN_EXE_labby"))
        .args(["--json", "snippet", "test", name]);
    for parameter in input {
        command.args(["--param", parameter]);
    }
    let output = command.output().expect("run fixture CLI");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let report = serde_json::from_str(if stdout.trim().is_empty() {
        &stderr
    } else {
        &stdout
    })
    .map_err(|error| {
        format!(
            "invalid CLI JSON: {error}; stdout={stdout}; stderr={}",
            stderr
        )
    })
    .expect("valid JSON report");
    (output.status.success(), report)
}

#[test]
fn triage_fast_path_and_deep_path_use_real_runner() {
    let source = include_str!("fixtures/snippets/unraid-linear-pr-triage.md");
    for (fixture, params, expected_calls) in [
        (
            include_str!("fixtures/snippets/unraid-linear-pr-triage.test.json"),
            vec![],
            10,
        ),
        (
            include_str!("fixtures/snippets/unraid-linear-pr-triage.deep.test.json"),
            vec!["deep=true"],
            36,
        ),
    ] {
        let (success, report) = run(
            "unraid-linear-pr-triage",
            source,
            serde_json::from_str(fixture).unwrap(),
            &params,
        );
        assert!(success, "fixture failed: {report}");
        assert_eq!(report["passed"], true, "{report}");
        assert_eq!(report["mode"], "mock");
        assert_eq!(report["metrics"]["tool_calls"], expected_calls);
        assert!(report["metrics"]["max_in_flight"].as_u64().unwrap() >= 8);
        assert!(report["metrics"]["output_bytes"].as_u64().unwrap() <= 16_000);
        if params.is_empty() {
            for issue in report["result"]["issues"].as_array().unwrap() {
                assert!(issue.get("historicalPRs").is_none());
                assert!(issue.get("handoff").is_none());
                assert!(issue["openPRs"].as_array().unwrap().len() <= 1);
            }
        }
    }
}

#[test]
fn unexpected_calls_fail_even_when_the_snippet_swallows_the_error() {
    let source = "async () => { try { await callTool('fixture::missing', {}); } catch (_) {} return {ok:true}; }";
    let (success, report) = run("unexpected", source, json!({}), &[]);
    assert!(!success);
    assert_eq!(report["passed"], false);
    assert!(
        report["failures"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x.as_str().unwrap().contains("unexpected"))
    );
}

#[test]
fn caught_fixture_errors_and_normalized_snapshots_can_be_asserted() {
    let source = "async () => { const result = await codemode.batch([() => callTool('fixture::read', {})]); return {ok:false, failed:result.failed.length, time:Date.now()}; }";
    let fixture = json!({"calls":[{"tool":"fixture::read","error":{"kind":"synthetic","message":"fixture rejection"}}],
        "expect":{"/ok":false,"/failed":1},"snapshot":{"ok":false,"failed":1,"time":0},"ignore_paths":["/time"]});
    let (success, report) = run("expected-error", source, fixture, &[]);
    assert!(success, "{report}");
    assert_eq!(report["passed"], true);
}

#[cfg(feature = "gateway")]
#[test]
fn near_limit_live_eligible_snippet_can_run_with_a_fixture() {
    let prefix = "async () => { /*";
    let suffix = "*/ return true; }";
    let padding = "x".repeat(labby_codemode::MAX_SOURCE_BYTES - prefix.len() - suffix.len() - 128);
    let source = format!("{prefix}{padding}{suffix}");
    let (success, report) = run("source-limit", &source, json!({}), &[]);
    assert!(success, "fixture failed: {report}");
    assert_eq!(report["passed"], true);
}

#[cfg(feature = "gateway")]
#[test]
fn fixture_rejects_snippet_that_live_invocation_cannot_fit() {
    let prefix = "async () => { /*";
    let suffix = "*/ return true; }";
    let padding = "x".repeat(labby_codemode::MAX_SOURCE_BYTES - prefix.len() - suffix.len());
    let source = format!("{prefix}{padding}{suffix}");
    let (success, report) = run("over-live-limit", &source, json!({}), &[]);
    assert!(!success, "fixture unexpectedly passed: {report}");
    assert!(
        report.to_string().contains("saved snippet invocation"),
        "{report}"
    );
}

#[test]
fn cli_fixture_honors_configured_source_limit_without_connecting_upstreams() {
    let source = format!("async () => {{ /*{}*/ return true; }}", "x".repeat(1_024));
    let (success, report) = run_with_config(
        "configured-limit",
        &source,
        json!({}),
        &[],
        Some("[code_mode]\nmax_source_bytes = 1024\n"),
    );
    assert!(!success, "fixture unexpectedly passed: {report}");
    assert!(
        report.to_string().contains("source limit 1024 bytes"),
        "{report}"
    );
}

#[test]
fn output_and_call_budgets_produce_nonzero_exit_codes() {
    let (success, report) = run(
        "large-output",
        "async () => 'é'.repeat(100)",
        json!({"budgets":{"output_bytes":20}}),
        &[],
    );
    assert!(!success);
    assert!(report["result"].is_null());
    assert!(report["metrics"]["output_bytes"].as_u64().unwrap() > 20);
    let (success, report) = run(
        "call-budget",
        "async () => { try { await callTool('fixture::read',{}); } catch (_) {} return true; }",
        json!({"budgets":{"tool_calls":0}}),
        &[],
    );
    assert!(!success);
    assert_eq!(report["metrics"]["tool_calls"], 1);
}

#[test]
fn global_tool_bridge_cannot_reach_a_live_upstream() {
    let source = "async () => { try { await globalThis.callTool('github::get_me',{}); } catch (_) {} return {ok:true}; }";
    let (success, report) = run("bridge-escape", source, json!({}), &[]);
    assert!(
        !success,
        "a real host bridge attempt must be recorded: {report}"
    );
}

#[test]
fn triage_v2_acceptance_fixtures_run_through_product_dispatch() {
    let source = include_str!("fixtures/snippets/unraid-linear-pr-triage-v2.md");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../labby-codemode/tests/fixtures/snippet-harness");
    for (case, fixture, input, expected) in [
        ("fast", "fast", vec![], true),
        ("diagnostics", "fast", vec!["diagnostics=true"], true),
        ("deep", "deep", vec!["deep=true"], true),
        ("pagination", "paginated", vec![], true),
        ("page budget", "page-budget", vec!["maxPages=1"], true),
        ("rate limit", "rate-limit", vec![], true),
        ("worker failure", "worker-failure", vec![], true),
        ("wrong assertion", "wrong-assertion", vec![], false),
        ("invalid input", "empty", vec!["chunkSize=1.5"], false),
    ] {
        let fixture =
            serde_json::from_slice(&fs::read(root.join(format!("{fixture}.json"))).unwrap())
                .unwrap();
        let (success, report) = run("unraid-linear-pr-triage-v2", source, fixture, &input);
        assert_eq!(success, expected, "{case}: {report}");
        assert_eq!(report["passed"], expected, "{case}: {report}");
        if case == "diagnostics" {
            assert!(report["result"]["diagnostics"]["calls"].is_array());
        }
    }
}

#[test]
fn null_snapshot_mismatch_fails_the_cli_exit_status() {
    let (success, report) = run(
        "null-snapshot",
        r#"async () => ({"unexpected":true})"#,
        json!({"snapshot":null}),
        &[],
    );
    assert!(!success, "{report}");
    assert_eq!(report["passed"], false);
    let (success, report) = run(
        "null-snapshot",
        "async () => null",
        json!({"snapshot":null}),
        &[],
    );
    assert!(success, "{report}");
}

/// Validate `code` with the real CLI, which checks it in a separate runner.
fn validate(code: &str, runner: Option<&std::path::Path>) -> (bool, Value) {
    let home = tempfile::tempdir().expect("temporary home");
    let file = home.path().join("probe.js");
    fs::write(&file, code).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
    command
        .env_clear()
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("LABBY_HOME", home.path())
        .args(["--json", "snippet", "validate", "probe", "--file"])
        .arg(&file);
    if let Some(runner) = runner {
        command.env("LABBY_CODE_MODE_RUNNER_EXE", runner);
    }
    let output = command.output().expect("run validate");
    // Anything but an exit code means the host process itself crashed.
    assert!(output.status.code().is_some(), "{:?}", output.status);
    let text = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    let report = serde_json::from_slice(text).expect("valid JSON report");
    (output.status.success(), report)
}

#[test]
fn validate_reports_what_the_runner_found() {
    let (valid, report) = validate("async () => 1 // a trailing comment", None);
    assert!(valid, "{report}");

    let too_large = format!("async () => {{ return 1; {} }}", "a=>a;".repeat(200_000));
    let too_deep = format!("async () => {}1{}", "(".repeat(20_000), ")".repeat(20_000));
    // At this size the engine of today does not blame its own lack of memory.
    let blamed_on_source = format!(
        "async () => {{ return 1; {}{} }}",
        "a=>a;".repeat(124_400),
        "/(a|b)*/;".repeat(3_000)
    );
    for (code, problem) in [
        (
            too_deep.as_str(),
            "snippet is too large or nested too deeply to check: Error: Maximum call stack",
        ),
        (
            "async () => { const broken = ; }",
            "snippet JavaScript is invalid: Error: ",
        ),
        (
            too_large.as_str(),
            "snippet is too large or nested too deeply to check: Error: out of memory",
        ),
        (
            blamed_on_source.as_str(),
            "snippet is too large or nested too deeply to check: Error: out of memory",
        ),
    ] {
        let (valid, report) = validate(code, None);
        assert!(!valid, "{report}");
        assert!(report.to_string().contains(problem), "{report}");
        assert!(report.to_string().contains("invalid_param"), "{report}");
    }
}

/// A snippet can crash the engine that parses it, so the engine must not be in
/// the process that serves everyone else.
#[test]
#[cfg(unix)]
fn a_crash_while_checking_a_snippet_stays_in_the_runner() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("temporary runner directory");
    let runner = dir.path().join("runner");
    fs::write(
        &runner,
        "#!/bin/sh\nread -r _\n\
         echo '{\"type\":\"protocol_version\",\"version\":2}'\n\
         read -r _\nkill -SEGV $$\n",
    )
    .unwrap();
    fs::set_permissions(&runner, fs::Permissions::from_mode(0o755)).unwrap();
    let (valid, report) = validate("async () => 1", Some(&runner));
    assert!(!valid, "{report}");
    assert!(
        report
            .to_string()
            .contains("the snippet check's runner stopped without a reply (signal: 11"),
        "{report}"
    );
}

/// These sizes abort the real engine: it uses a scope it got no memory for.
/// Another engine may survive them, but the host has to answer either way.
#[test]
fn a_snippet_built_to_run_out_of_memory_mid_parse_cannot_crash_the_host() {
    for filler in [121_500, 122_800, 124_300, 124_800] {
        let code = format!(
            "async () => {{ return 1; {}{} }}",
            "a=>a;".repeat(filler),
            "{using u=null}".repeat(20_000)
        );
        let (valid, report) = validate(&code, None);
        assert!(!valid, "{filler}: {report}");
    }
}

/// Search keeps the catalog it built until the snippets change. One built while
/// a check failed must not hide a good snippet for that long.
#[tokio::test]
#[cfg(unix)]
async fn a_snippet_whose_check_failed_is_searchable_once_checks_work_again() {
    use rmcp::{ServiceExt, model::CallToolRequestParams, transport::TokioChildProcess};
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("temporary home");
    let snippets = home.path().join("snippets");
    fs::create_dir(&snippets).unwrap();
    fs::write(
        snippets.join("comeback.md"),
        "---\nname: comeback\ndescription: Zebra crossing counter\n---\n\n```js\nasync () => 1\n```\n",
    )
    .unwrap();
    // The real runner, except that checks fail while `broken` exists.
    let broken = home.path().join("broken");
    fs::write(&broken, "").unwrap();
    let runner = home.path().join("runner");
    fs::write(
        &runner,
        format!(
            "#!/bin/sh\n\
             while IFS= read -r line; do\n\
             case \"$line\" in *'\"type\":\"check\"'*) [ -e '{}' ] && exit ;; esac\n\
             printf '%s\\n' \"$line\"\n\
             done | '{}' \"$@\"\n",
            broken.display(),
            env!("CARGO_BIN_EXE_labby")
        ),
    )
    .unwrap();
    fs::set_permissions(&runner, fs::Permissions::from_mode(0o755)).unwrap();

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_labby"));
    command
        .args(["mcp"])
        .env_clear()
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("LABBY_HOME", home.path())
        .env("LABBY_CODE_MODE_RUNNER_EXE", &runner)
        .kill_on_drop(true);
    let client =
        ().serve(TokioChildProcess::new(command).expect("start labby"))
            .await
            .expect("initialize");
    let search = async || {
        let code = "async () => (await codemode.search({ query: 'zebra crossing', \
                    kinds: ['snippet'] })).results.map((it) => it.name)";
        let arguments = json!({ "code": code }).as_object().cloned().unwrap();
        let result = client
            .call_tool(CallToolRequestParams::new("codemode").with_arguments(arguments))
            .await
            .expect("codemode");
        serde_json::to_value(&result).unwrap()
    };
    let hidden = search().await;
    let found = &hidden["structuredContent"]["result"];
    assert_eq!(found, &json!([]), "{hidden}");
    fs::remove_file(&broken).unwrap();
    let shown = search().await;
    let found = &shown["structuredContent"]["result"];
    assert_eq!(found, &json!(["comeback"]), "{shown}");
    client.cancel().await.expect("close");
}

/// A snippet that cannot be loaded is a failed test, not an absent one.
#[test]
fn testing_every_snippet_counts_the_ones_that_do_not_load() {
    let home = tempfile::tempdir().expect("temporary home");
    fs::create_dir(home.path().join("snippets")).unwrap();
    fs::write(
        home.path().join("snippets/broken.js"),
        "async () => { const broken = ; }",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_labby"))
        .env_clear()
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("LABBY_HOME", home.path())
        .args(["--json", "snippet", "test", "--all"])
        .output()
        .expect("run snippet test");
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).expect("a JSON report");
    assert_eq!(report["passed"], json!(false), "{report}");
    let results = report["results"].as_array().expect("results");
    let failed: Vec<_> = results
        .iter()
        .filter(|it| it["passed"] != json!(true))
        .collect();
    assert_eq!(failed.len(), 1, "{report}");
    assert_eq!(failed[0]["name"], json!("broken"), "{report}");
}
