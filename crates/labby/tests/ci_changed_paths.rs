use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate lives under crates/labby")
        .to_path_buf()
}

#[test]
fn repository_contract_checks_cargo_manifests_outside_ignored_directories() {
    let workflow: serde_json::Value = serde_saphyr::from_str(include_str!(
        "../../../.github/workflows/repository-contract.yml"
    ))
    .expect("parse repository contract workflow");
    let steps = workflow["jobs"]["contract"]["steps"]
        .as_array()
        .expect("contract steps");
    let checkout = steps
        .iter()
        .find(|step| step["name"] == "Check out caller")
        .expect("caller checkout");
    let path = checkout["with"]["path"]
        .as_str()
        .expect("explicit caller path");
    assert!(!Path::new(path).is_absolute());
    assert!(Path::new(path).components().all(|part| {
        matches!(part, std::path::Component::Normal(name) if name != "target" && name != "vendor")
    }), "caller checkout must not bypass Cargo validation: {path}");
    let validation = steps
        .iter()
        .find(|step| step["name"] == "Validate repository contract")
        .expect("contract validation");
    let command = validation["run"].as_str().expect("contract command");
    let words = command.split_whitespace().collect::<Vec<_>>();
    assert!(
        words.windows(2).any(|pair| pair == ["--repo", path]),
        "contract must inspect the caller checkout"
    );
}

#[test]
fn distributable_labby_feature_profiles_always_include_skills() {
    let manifest_text = fs::read_to_string(repo_root().join("crates/labby/Cargo.toml"))
        .expect("read Labby manifest");
    let manifest = toml::from_str::<toml::Value>(&manifest_text).expect("parse Labby manifest");
    let features = manifest
        .get("features")
        .and_then(toml::Value::as_table)
        .expect("Labby feature table");
    let members = |feature: &str| {
        features
            .get(feature)
            .and_then(toml::Value::as_array)
            .map_or([].as_slice(), Vec::as_slice)
            .iter()
            .filter_map(toml::Value::as_str)
            .collect::<BTreeSet<_>>()
    };

    assert!(members("gateway").contains("skills"));
    assert!(members("gateway-host").contains("gateway"));
    assert!(members("integrated-gateway").contains("gateway"));
    assert!(members("default").contains("gateway-host"));
    assert!(members("all").contains("skills"));
}

#[test]
fn rust_setup_uses_writable_per_job_homes_when_runner_globals_are_read_only() {
    let action =
        fs::read_to_string(repo_root().join(".github/actions/setup-rust-kache/action.yml"))
            .expect("read setup-rust-kache action");

    let fallback = action
        .split("- name: Select writable Rust homes")
        .nth(1)
        .and_then(|section| section.split("\n    - name: Install Rust").next())
        .expect("writable Rust homes step must run before toolchain installation");
    for contract in [
        "[ ! -w \"$rustup_home\" ]",
        "rustup_home=\"$RUNNER_TEMP/rustup\"",
        "[ ! -w \"$cargo_home\" ]",
        "cargo_home=\"$RUNNER_TEMP/cargo\"",
        "echo \"RUSTUP_HOME=$rustup_home\"",
        "echo \"CARGO_HOME=$cargo_home\"",
        "echo \"$cargo_home/bin\" >> \"$GITHUB_PATH\"",
    ] {
        assert!(
            fallback.contains(contract),
            "writable Rust home fallback must retain `{contract}`"
        );
    }
}

#[test]
fn rustfmt_lane_selects_writable_rust_homes_before_toolchain_install() {
    let workflow =
        fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read CI workflow");
    let workflow: serde_json::Value =
        serde_saphyr::from_str(&workflow).expect("valid CI workflow YAML");
    let steps = workflow["jobs"]["fmt"]["steps"]
        .as_array()
        .expect("Format job steps must remain present");
    let homes_index = steps
        .iter()
        .position(|step| step["name"] == "Select writable Rust homes for rustfmt")
        .expect("rustfmt must select writable homes");
    let install_index = steps
        .iter()
        .position(|step| step["name"] == "Install Rust toolchain with rustfmt")
        .expect("rustfmt toolchain install must remain present");
    assert!(
        homes_index < install_index,
        "writable homes must precede rustup"
    );
    let homes = steps[homes_index]["run"]
        .as_str()
        .expect("writable-home script");
    for contract in [
        "rustup_home=\"$RUNNER_TEMP/rustup\"",
        "cargo_home=\"$RUNNER_TEMP/cargo\"",
        "echo \"RUSTUP_HOME=$rustup_home\"",
        "echo \"CARGO_HOME=$cargo_home\"",
        "echo \"$cargo_home/bin\" >> \"$GITHUB_PATH\"",
    ] {
        assert!(
            homes.contains(contract),
            "rustfmt writable-home guard must retain `{contract}`"
        );
    }
}

fn classify(event: &str, files: &[&str]) -> HashMap<String, String> {
    let temp_dir = tempfile::tempdir().expect("create isolated classifier fixture");
    let changed = temp_dir.path().join("changed.txt");
    let output = temp_dir.path().join("github_output.txt");
    fs::write(&changed, files.join("\n")).expect("write changed file list");

    let status = Command::new("python3")
        .arg(repo_root().join("scripts/ci/changed_paths.py"))
        .arg("--event")
        .arg(event)
        .arg("--changed-files")
        .arg(&changed)
        .arg("--output")
        .arg(&output)
        .stdout(Stdio::null())
        .status()
        .expect("run changed_paths.py");
    assert!(status.success(), "changed_paths.py exited with {status}");

    let raw = fs::read_to_string(&output).expect("read github output");
    raw.lines()
        .map(|line| {
            let (key, value) = line.split_once('=').expect("key=value output");
            (key.to_string(), value.to_string())
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write fake executable");
    let mut permissions = fs::metadata(path)
        .expect("read fake executable metadata")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("make fake executable runnable");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_build_preflight_installs_nothing_when_prerequisites_are_present() {
    // The preflight must be a no-op on an already-provisioned runner. It runs
    // on every Rust job, so a probe that can never be satisfied would drag an
    // `apt-get update` onto all of them.
    //
    // This replaces a test that pinned `libxdo-dev` being probed through
    // `dpkg-query` rather than pkg-config (libxdo ships no `xdo.pc`, so
    // `pkg-config --exists xdo` always fails and forced a reinstall every
    // time). That probe is gone because the package is gone. The property
    // worth keeping is the general one — present prerequisites mean no apt.
    let action =
        fs::read_to_string(repo_root().join(".github/actions/setup-rust-kache/action.yml"))
            .expect("read setup-rust-kache action");
    let action: serde_json::Value =
        serde_saphyr::from_str(&action).expect("parse composite action");
    let preflight = action["runs"]["steps"]
        .as_array()
        .and_then(|steps| steps.first())
        .and_then(|step| step["run"].as_str())
        .expect("first action step has a shell preflight");

    let temp = tempfile::tempdir().expect("create fake command directory");
    let fake_bin = temp.path().join("bin");
    fs::create_dir(&fake_bin).expect("create fake bin");
    for command in ["cc", "ld.lld"] {
        write_executable(&fake_bin.join(command), "#!/bin/sh\nexit 0\n");
    }
    // Every `pkg-config --exists` the preflight asks about is satisfied.
    write_executable(
        &fake_bin.join("pkg-config"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$PROBE_MARKER\"\nexit 0\n",
    );
    write_executable(&fake_bin.join("id"), "#!/bin/sh\nprintf '0\\n'\n");
    write_executable(
        &fake_bin.join("apt-get"),
        "#!/bin/sh\n: > \"$APT_MARKER\"\nexit 0\n",
    );

    let apt_marker = temp.path().join("apt-ran");
    let probe_marker = temp.path().join("pkg-config-ran");
    // A hostile startup file makes inherited shell startup observable. The
    // command sanitizer must remove it, along with SSH-triggered rc loading.
    let startup_marker = temp.path().join("startup-ran");
    let startup = temp.path().join("startup.sh");
    fs::write(&startup, ": > \"$STARTUP_MARKER\"\nPATH=/usr/bin:/bin\n")
        .expect("write hostile startup fixture");
    let mut command = Command::new("bash");
    command
        .env("BASH_ENV", &startup)
        .env("ENV", &startup)
        .env("SSH_CLIENT", "fixture")
        .env("SSH_CONNECTION", "fixture")
        .env("SHLVL", "0");
    let status = command
        .env_clear()
        .args(["--noprofile", "--norc", "-c"])
        .arg(preflight)
        .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
        .env("APT_MARKER", &apt_marker)
        .env("PROBE_MARKER", &probe_marker)
        .env("STARTUP_MARKER", &startup_marker)
        .status()
        .expect("run Linux prerequisite preflight");
    assert!(
        !startup_marker.exists(),
        "shell startup must not escape fixture isolation"
    );
    assert_eq!(
        fs::read_to_string(&probe_marker).expect("fake pkg-config probes"),
        "--exists openssl\n--exists dbus-1\n--exists libcap-ng\n",
        "the preflight must run each real probe through the fixture executable"
    );

    assert!(status.success(), "prerequisite preflight must succeed");
    assert!(
        !apt_marker.exists(),
        "a fully provisioned runner must not trigger apt-get"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn shared_rust_setup_does_not_require_desktop_packages() {
    // `setup-rust-kache` runs on every Rust job, so anything it installs has to
    // exist on every runner image those jobs use. `libwebkit2gtk-4.1-dev` is
    // absent on Ubuntu focal: apt exited 100 there and the job died in setup
    // before compiling anything. No job builds a GUI, so none of these belong
    // here.
    let action =
        fs::read_to_string(repo_root().join(".github/actions/setup-rust-kache/action.yml"))
            .expect("read setup-rust-kache action");
    let action: serde_json::Value =
        serde_saphyr::from_str(&action).expect("parse composite action");
    let preflight = action["runs"]["steps"]
        .as_array()
        .and_then(|steps| steps.first())
        .and_then(|step| step["run"].as_str())
        .expect("first action step has a shell preflight");

    let packages = preflight
        .lines()
        .find(|line| line.trim_start().starts_with("packages="))
        .expect("preflight declares a packages list");

    for desktop in [
        "libwebkit2gtk",
        "libgtk-3-dev",
        "libayatana-appindicator3-dev",
        "librsvg2-dev",
        "libxdo-dev",
    ] {
        assert!(
            !packages.contains(desktop),
            "shared Rust setup must stay portable across runner images, but its \
             package list contains the desktop dependency `{desktop}`"
        );
    }
}

#[test]
fn verification_workspace_changes_route_to_the_required_jobs() {
    // Runner/backend code remains isolated from the product workspace.
    let out = classify(
        "pull_request",
        &["tools/verification/crates/verify-runner/src/lib.rs"],
    );
    assert_eq!(out["verification"], "true");
    assert_eq!(out["rust_compile"], "false");
    assert_eq!(out["rust_test"], "false");
    assert_eq!(out["web"], "false");
    assert_eq!(out["release"], "false");

    // The product's M3 model imports verify-core and verify-scenario, so edits
    // to those shared crates must also exercise the product Rust matrix.
    let out = classify(
        "pull_request",
        &[
            "tools/verification/crates/verify-core/src/lib.rs",
            "tools/verification/crates/verify-scenario/src/lib.rs",
        ],
    );
    assert_eq!(out["verification"], "true");
    assert_eq!(out["rust_compile"], "true");
    assert_eq!(out["rust_test"], "true");
}

#[test]
fn verification_runs_when_its_inherited_build_inputs_change() {
    for path in [
        "rust-toolchain.toml",
        "clippy.toml",
        "Justfile",
        ".cargo/config.toml",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["verification"], "true", "{path}");
    }
}

#[test]
fn product_changes_do_not_enable_the_verification_workspace_job() {
    // The inverse direction: the two workspaces are independent, so a product
    // source edit has no reason to rebuild the toolkit.
    let out = classify("pull_request", &["crates/labby/src/lib.rs"]);
    assert_eq!(out["rust_compile"], "true");
    assert_eq!(out["verification"], "false");
}

#[test]
fn docs_only_changes_skip_expensive_runtime_categories() {
    let out = classify("pull_request", &["docs/runtime/CICD.md", "docs/README.md"]);
    assert_eq!(out["docs"], "true");
    assert_eq!(out["rust_compile"], "false");
    assert_eq!(out["rust_test"], "false");
    assert_eq!(out["web"], "false");
    assert_eq!(out["npm"], "false");
    assert_eq!(out["security"], "false");
    assert_eq!(out["release"], "false");
    // Canonical prose participates in docs-check because the recipe also
    // validates repository-local Markdown links.
    assert_eq!(out["docs_check"], "true");
}

/// Build scripts choose their inputs at build time, so no macro names them.
/// A new one needs its inputs routed in `scripts/ci/changed_paths.py` first.
const BUILD_SCRIPTS: [&str; 2] = [
    // Embeds `docs/snippets/*.{md,js,json}`, which route to `rust_compile`.
    "crates/labby-codemode/build.rs",
    // Embeds the generated, untracked `apps/web/out`.
    "crates/labby-web/build.rs",
];

/// The arguments of every `include!`, `include_str!`, `include_bytes!` and
/// `include_dir!` in Rust source, with line comments left out.
fn include_arguments(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (start, _) in source.match_indices("include") {
        let line = source[..start].rsplit('\n').next().unwrap_or_default();
        if line.trim_start().starts_with("//")
            || line.ends_with(|c: char| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let rest = &source[start + "include".len()..];
        let name = rest.find(|c: char| !(c.is_alphanumeric() || c == '_'));
        let Some((suffix, rest)) = name.map(|end| rest.split_at(end)) else {
            continue;
        };
        if !matches!(suffix, "" | "_str" | "_bytes" | "_dir") {
            continue;
        }
        let Some(body) = rest
            .trim_start()
            .strip_prefix('!')
            .map(str::trim_start)
            .and_then(|rest| rest.strip_prefix(['(', '[', '{']))
        else {
            continue;
        };
        let (mut depth, mut quoted) = (1, false);
        let end = body
            .find(|c: char| {
                match c {
                    '"' => quoted = !quoted,
                    '(' | '[' | '{' if !quoted => depth += 1,
                    ')' | ']' | '}' if !quoted => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .expect("include macro closes");
        found.push(body[..end].trim().trim_end_matches(',').trim().to_owned());
    }
    found
}

/// The repository path an include argument names, or `None` for a file that a
/// build script writes to `OUT_DIR`. A form it cannot read is an error, so an
/// input can never drop out of the routing check unseen.
fn included_path(file: &str, argument: &str) -> Result<Option<String>, String> {
    let literals: Vec<&str> = argument.split('"').skip(1).step_by(2).collect();
    let crate_dir = file.splitn(3, '/').take(2).collect::<Vec<_>>().join("/");
    let glue: String = argument.split('"').step_by(2).collect();
    let glue: String = glue.split_whitespace().collect();
    let joined = match (glue.as_str(), literals.as_slice()) {
        ("", [path]) => format!(
            "{}/{path}",
            file.rsplit_once('/').expect("file in a crate").0
        ),
        ("concat!(env!(),)", ["CARGO_MANIFEST_DIR", path]) => format!("{crate_dir}{path}"),
        ("concat!(env!(),)", ["OUT_DIR", _]) => return Ok(None),
        _ => {
            return Err(format!(
                "{file}: cannot tell which file `{argument}` includes"
            ));
        }
    };
    let mut parts = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop().expect("include stays inside the repository");
            }
            part => parts.push(part),
        }
    }
    Ok(Some(parts.join("/")))
}

#[test]
fn include_reader_understands_every_supported_form() {
    let source = r#"
        // include_str!("../comment.md")
        const A: &str = include_str!("../../../a.md");
        const B: &[u8] = include_bytes!(
            "../b(1).png",
        );
        const C: &str = include_str! [concat!(env!("CARGO_MANIFEST_DIR"), "/../../c.md")];
        include!(concat!(env!("OUT_DIR"), "/generated.rs"));
        fn include_strings() { reinclude!("no.md"); }
    "#;
    let paths: Vec<_> = include_arguments(source)
        .iter()
        .map(|argument| included_path("crates/demo/src/lib.rs", argument).expect("known form"))
        .collect();
    let path = |value: &str| Some(value.to_owned());
    assert_eq!(
        paths,
        [
            path("a.md"),
            path("crates/demo/b(1).png"),
            path("c.md"),
            None
        ]
    );
    included_path("crates/demo/src/lib.rs", "PATH").expect_err("unreadable form");
}

#[test]
fn files_included_by_product_crates_run_the_rust_tests() {
    let root = repo_root();
    let mut pending = vec![root.join("crates")];
    let mut build_scripts = Vec::new();
    // Included file outside `crates/` -> the sources that include it.
    let mut included: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).expect("read crate directory") {
            let path = entry.expect("directory entry").path();
            let file_name = path.file_name().and_then(|name| name.to_str());
            if path.is_dir() {
                if !matches!(file_name, Some("target" | "node_modules")) {
                    pending.push(path);
                }
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let file = path
                .strip_prefix(&root)
                .expect("path under the repository")
                .to_str()
                .expect("UTF-8 source path")
                .replace('\\', "/");
            if file_name == Some("build.rs") {
                build_scripts.push(file);
                continue;
            }
            let source = fs::read_to_string(&path).expect("read Rust source");
            for argument in include_arguments(&source) {
                let Some(target) = included_path(&file, &argument).expect("known form") else {
                    continue;
                };
                if !target.starts_with("crates/") && root.join(&target).is_file() {
                    included.entry(target).or_default().insert(file.clone());
                }
            }
        }
    }
    build_scripts.sort();
    assert_eq!(
        build_scripts, BUILD_SCRIPTS,
        "route a new build script's inputs"
    );
    assert!(
        included.contains_key("README.md") && included.len() > 30,
        "the scan must find the included files, found {included:?}"
    );

    let mut unrouted = Vec::new();
    for (path, sources) in &included {
        let out = classify("pull_request", &[path]);
        // Generated docs change only with the Rust sources they come from, and
        // docs-check rejects any other edit. It also runs this test file.
        let docs_check_covers = path.starts_with("docs/generated/")
            || sources
                .iter()
                .all(|source| source == "crates/labby/tests/ci_changed_paths.rs");
        let covered =
            out["rust_test"] == "true" || docs_check_covers && out["docs_check"] == "true";
        if !covered {
            unrouted.push(format!("{path} (included by {sources:?})"));
        }
    }
    assert!(
        unrouted.is_empty(),
        "add these files to RUST_TEST_INPUTS in scripts/ci/changed_paths.py:\n{}",
        unrouted.join("\n")
    );
}

#[test]
fn files_read_by_rust_tests_at_run_time_route_to_them() {
    // The router test requires a navigation route for each page directory here.
    for path in [
        "apps/web/app/(admin)/gateways/page.tsx",
        "apps/web/app/(admin)/new-page/page.tsx",
    ] {
        assert_eq!(
            classify("pull_request", &[path])["rust_test"],
            "true",
            "{path}"
        );
    }
    // This file reads these; docs-check runs it.
    for path in [
        ".github/workflows/release.yml",
        ".github/workflows/mcp-registry.yml",
        "release-please-config.json",
        "scripts/ci/promote-release.sh",
        "scripts/ci/run-test-shard.sh",
    ] {
        assert_eq!(
            classify("pull_request", &[path])["docs_check"],
            "true",
            "{path}"
        );
    }
    // Neighbours that no Rust source reads keep their light routing.
    for path in [
        "apps/web/app/(admin)/page.tsx",
        "apps/web/app/(admin)/gateways/page.test.tsx",
        "apps/web/lib/api/gateway-client.test.ts",
        "docs/README.md",
        "docs/services/README.md",
        "docs/access-control/README.md",
        "CHANGELOG.md",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["rust_test"], "false", "{path}");
        assert_eq!(out["rust_compile"], "false", "{path}");
    }
}

#[test]
fn worktree_identity_readers_collect_their_hermetic_suite() {
    for path in [
        "crates/labby/tests/fixtures/snippets/worktree-identity.py",
        "crates/labby/tests/fixtures/snippets/worktree-identity-reader.py",
        "crates/labby/tests/fixtures/snippets/worktree-identity.test.py",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["docs_check"], "true", "{path}");
    }
    let workflow = include_str!("../../../.github/workflows/ci.yml");
    assert!(
        workflow.contains(
            "run: python3 crates/labby/tests/fixtures/snippets/worktree-identity.test.py"
        )
    );
}

#[test]
fn acp_client_dispositions_check_runs_when_its_inputs_change() {
    for event in ["pull_request", "push"] {
        for path in [
            "crates/labby-agent-host/src/provider/conformance_tests.rs",
            "scripts/ci/test_acp_client_conformance.py",
            "tools/verification/conformance/acp/client-requirements.json",
        ] {
            let out = classify(event, &[path]);
            assert_eq!(out["docs_check"], "true", "{event} {path}");
        }
    }
    let workflow = include_str!("../../../.github/workflows/ci.yml");
    assert!(
        workflow.contains("run: python3 -m unittest scripts/ci/test_acp_client_conformance.py")
    );
}

#[test]
fn historical_doc_work_products_skip_docs_check() {
    for path in [
        "docs/archive/retired-labby/README.md",
        "docs/sessions/2026-08-18-example.md",
        "docs/superpowers/plans/example.md",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["docs"], "true", "{path}");
        assert_eq!(out["docs_check"], "false", "{path}");
        assert_eq!(out["rust_compile"], "false", "{path}");
        assert_eq!(out["rust_test"], "false", "{path}");
    }
}

#[test]
fn shipped_plugin_markdown_routes_to_documentation_checks() {
    for path in [
        "plugins/labby/README.md",
        "plugins/labby/.apm/skills/using-labby/SKILL.md",
        "plugins/labby/.apm/skills/using-labby/references/config-reference.md",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["docs"], "true", "{path}");
        assert_eq!(out["docs_check"], "true", "{path}");
        let embedded = path.starts_with("plugins/labby/.apm/skills/");
        assert_eq!(out["rust_compile"], embedded.to_string(), "{path}");
        assert_eq!(out["rust_test"], embedded.to_string(), "{path}");
    }
}

#[test]
fn compiled_snippets_and_their_fixtures_route_to_rust_builds() {
    for path in [
        "docs/snippets/homelab-readonly-pulse.md",
        "docs/snippets/homelab-readonly-pulse.test.json",
        "docs/snippets/example.js",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["rust_compile"], "true", "{path}");
        assert_eq!(out["rust_test"], "true", "{path}");
    }
}

#[test]
fn generated_client_plugin_inputs_route_to_drift_check() {
    for path in [
        "plugins/labby/.apm/skills/using-labby/SKILL.md",
        "plugins/labby/codex/plugin.json",
        "plugins/labby/copilot/mcp.json",
        "plugins/labby/.claude-plugin/plugin.json",
        "plugins/install-labby/skills/install-labby/SKILL.md",
        "plugins/labby/apm.yml",
        "scripts/generate-native-plugins.py",
        "LICENSE",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["native_plugins"], "true", "{path}");
    }
    let unrelated = classify("pull_request", &["docs/runtime/CONFIG.md"]);
    assert_eq!(unrelated["native_plugins"], "false");
}

#[test]
fn licensed_manifests_route_to_the_docs_check_that_validates_them() {
    for path in [
        "plugins/install-labby/.claude-plugin/plugin.json",
        "plugins/labby/.claude-plugin/plugin.json",
        "plugins/labby/codex/plugin.json",
        "plugins/labby/apm.yml",
        "apm.yml",
        "apps/web/package.json",
        "packages/labby-mcp/package.json",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["docs_check"], "true", "{path}");
        assert_eq!(out["rust_compile"], "false", "{path}");
    }
    for path in ["plugins/labby/codex/mcp.json", "apps/chrome/package.json"] {
        let unlicensed = classify("pull_request", &[path]);
        assert_eq!(unlicensed["docs_check"], "false", "{path}");
    }
}

#[test]
fn docs_check_test_modules_route_to_the_docs_check_that_runs_them() {
    let justfile = fs::read_to_string(repo_root().join("Justfile")).unwrap();
    let recipe = justfile
        .split_once("\ndocs-check:\n")
        .and_then(|(_, rest)| rest.split_once("\n\n"))
        .expect("docs-check recipe")
        .0;
    let mut modules: Vec<_> = recipe
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .filter(|word| word.starts_with("test_") && word.ends_with(".py"))
        .collect();
    assert!(modules.len() >= 5, "{modules:?}");
    // Reached through scripts/tests/bin_link_claude_mds_test.sh.
    modules.push("test_agent_instructions.py");
    for module in modules {
        let path = format!("scripts/ci/{module}");
        assert!(repo_root().join(&path).is_file(), "{path}");
        let out = classify("pull_request", &[path.as_str()]);
        assert_eq!(out["docs_check"], "true", "{path}");
    }
}

#[test]
fn native_plugin_ci_regenerates_checkout_and_catches_new_files() {
    let workflow: serde_json::Value =
        serde_saphyr::from_str(include_str!("../../../.github/workflows/ci.yml"))
            .expect("parse CI workflow");
    let steps = workflow["jobs"]["native-plugins"]["steps"]
        .as_array()
        .expect("native plugin steps");
    assert!(
        steps.iter().any(|step| {
            step["run"].as_str() == Some("python scripts/generate-native-plugins.py")
        })
    );
    assert!(steps.iter().any(|step| {
        step["run"].as_str().is_some_and(|run| {
            run.contains("git status --porcelain --untracked-files=all -- plugins/labby")
                && run.contains("exit 1")
        })
    }));
}

#[test]
fn npm_launcher_changes_enable_npm_checks_only() {
    let out = classify("pull_request", &["packages/labby-mcp/lib/platform.js"]);
    assert_eq!(out["npm"], "true");
    assert_eq!(out["rust_compile"], "false");
    assert_eq!(out["rust_test"], "false");
    assert_eq!(out["web"], "false");
    assert_eq!(out["security"], "false");
}

#[test]
fn server_json_changes_enable_npm_registry_checks() {
    let out = classify("pull_request", &["server.json"]);
    assert_eq!(out["npm"], "true");
    assert_eq!(out["rust_compile"], "false");
    assert_eq!(out["rust_test"], "false");
}

#[test]
fn rust_changes_enable_compile_test_security_and_release() {
    let out = classify("pull_request", &["crates/labby/src/dispatch/gateway.rs"]);
    assert_eq!(out["rust_compile"], "true");
    assert_eq!(out["rust_test"], "true");
    assert_eq!(out["security"], "true");
    assert_eq!(out["javascript_advisories"], "false");
    assert_eq!(out["release"], "true");
    assert_eq!(out["web"], "false");
}

#[test]
fn rust_manifests_lockfiles_and_toolchains_run_full_tests() {
    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "build.rs",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["rust_compile"], "true", "{path}");
        assert_eq!(out["rust_test"], "true", "{path}");
        assert_eq!(out["release"], "true", "{path}");
    }
}

#[test]
fn nextest_policy_changes_run_the_full_rust_test_path() {
    let out = classify("pull_request", &[".config/nextest.toml"]);
    assert_eq!(out["rust_compile"], "true");
    assert_eq!(out["rust_test"], "true");
    assert_eq!(out["release"], "true");
}

#[test]
fn configuration_examples_run_docs_checks() {
    for path in [".config/.env.example", ".config/config.example.toml"] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["docs_check"], "true", "{path}");
    }
}

#[test]
fn frontend_changes_enable_web_and_release_without_rust_tests() {
    let out = classify("pull_request", &["apps/web/app/page.tsx"]);
    assert_eq!(out["web"], "true");
    assert_eq!(out["release"], "true");
    assert_eq!(out["rust_compile"], "false");
    assert_eq!(out["rust_test"], "false");
    assert_eq!(out["security"], "false");
}

#[test]
fn live_e2e_orchestrator_binds_release_binary_and_verifiable_evidence() {
    let script = fs::read_to_string(repo_root().join("scripts/ci/labby-live-e2e.sh"))
        .expect("read live E2E orchestrator");
    assert!(script.contains("export LABBY_E2E_BINARY="));
    assert!(script.contains("LABBY_RELEASE_BINARY"));
    assert!(script.contains("live-identity-protected-restart"));
    assert!(script.contains("live-http-observability"));
    assert!(script.contains("live-http-ipv6"));
    assert!(script.contains("mcp-app-host) PLAYWRIGHT_BROWSERS_PATH="));
    assert!(script.contains(
        "--test mcp_apps_host_qualification --locked -- q4_real_resources_render_in_distinct_openai_and_anthropic_emulators --exact --ignored --test-threads=1"
    ));
    assert!(script.contains("residual-audit.json"));
    assert!(!script.contains("\"signature\""));
    assert!(script.contains("child_root=\"$run_root/repeats/seed-$repeat_seed\""));
    assert!(script.contains("LABBY_E2E_RUN_ROOT=\"$child_root\""));
    assert!(script.contains("repeat10.json"));
    assert!(script.contains("group_has_listener"));
    assert!(script.contains("trap 'cancel 143' TERM"));
    assert!(script.contains(
        "LABBY_LIVE_BROWSER_NIGHTLY=\"$([ \"$tier\" = nightly ] && echo true || echo false)\""
    ));
    let coverage = script
        .rfind("coverage.json.sha256")
        .expect("final coverage checksum");
    let retained_scan = script
        .rfind("grep -R -a -F -f")
        .expect("final retained scan");
    assert!(
        retained_scan < coverage,
        "retained scan must pass before coverage and checksum claim success"
    );
}

#[test]
fn live_e2e_ci_routes_scheduled_and_manual_events_to_extended_tiers() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/live-e2e.yml"))
        .expect("read Live E2E workflow");
    assert!(workflow.contains("github.event_name == 'schedule' && 'nightly'"));
    assert!(workflow.contains("github.event_name == 'workflow_dispatch' && 'manual'"));
    assert!(workflow.contains("labby-live-e2e.sh \"$LABBY_E2E_TIER\""));
}

#[test]
fn explicit_policy_files_route_to_the_right_checks() {
    let labeler = classify("pull_request", &[".github/labeler.yml"]);
    assert_eq!(labeler["workflow"], "true");

    // Cargo Deny's policy changes no compile or test input: it runs Cargo Deny only.
    let deny = classify("pull_request", &["deny.toml"]);
    assert_eq!(deny["security"], "true");
    assert_eq!(deny["rust_compile"], "false");
    assert_eq!(deny["rust_test"], "false");

    let generated_doc = classify("pull_request", &["docs/generated/cli-help.md"]);
    assert_eq!(generated_doc["docs_check"], "true");
    assert_eq!(generated_doc["rust_compile"], "false");
    assert_eq!(generated_doc["rust_test"], "false");
}

#[test]
fn browser_extension_and_shared_protocol_changes_route_to_dedicated_checks() {
    for path in [
        "apps/chrome/manifest.json",
        "apps/chrome/src/service_worker.js",
        "apps/chrome/test/identity.test.js",
        "apps/chrome/package.json",
        "apps/chrome/package-lock.json",
        "crates/labby-browser/src/protocol.rs",
        "crates/labby/src/dispatch/browser/runtime.rs",
        "crates/labby/src/api/browser_session.rs",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["browser_extension"], "true", "{path}");
    }

    let unrelated = classify("pull_request", &["apps/web/src/app.tsx"]);
    assert_eq!(unrelated["browser_extension"], "false");
}

#[test]
fn every_javascript_dependency_graph_change_routes_to_advisory_checks() {
    for path in [
        "apps/chrome/package.json",
        "apps/chrome/package-lock.json",
        "apps/web/package.json",
        "apps/web/pnpm-lock.yaml",
        ".config/agent-clis/package.json",
        ".config/agent-clis/package-lock.json",
        "packages/labby-mcp/package.json",
        "packages/labby-mcp/pnpm-lock.yaml",
        "scripts/ci/js-advisory-policy.json",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["javascript_advisories"], "true", "{path}");
        assert_eq!(out["security"], "false", "{path}");
    }
}

#[test]
fn ci_workflow_and_action_changes_enable_everything() {
    for path in [
        ".github/workflows/ci.yml",
        ".github/actions/setup-rust-kache/action.yml",
        "scripts/ci/changed_paths.py",
    ] {
        let out = classify("pull_request", &[path]);
        for (key, value) in out {
            assert_eq!(value, "true", "{path} must enable {key}");
        }
    }
}

#[test]
fn secondary_workflow_changes_enable_only_their_own_categories() {
    // Non-ci.yml workflow files enable the workflow gate (actionlint,
    // mcp-conformance) without re-running the full Rust/web suites.
    for path in [
        "tools/verification/conformance/expected-failures-dated.yaml",
        "tools/verification/conformance/expected-failures-extensions.yaml",
        ".github/labeler.yml",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["workflow"], "true", "{path} must enable workflow");
        assert_eq!(out["all"], "false", "{path} must not force everything");
        assert_eq!(out["rust_compile"], "false", "{path}");
        assert_eq!(out["rust_test"], "false", "{path}");
        assert_eq!(out["web"], "false", "{path}");
        assert_eq!(out["release"], "false", "{path}");
    }
}

#[test]
fn new_lifecycle_entrypoints_fail_closed_into_workflow_checks() {
    for path in ["scripts/new-lifecycle.sh", "scripts/new-lifecycle.ps1"] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["workflow"], "true", "{path} must enable workflow");
    }
}

#[test]
fn lifecycle_test_inventory_runner_handles_every_declared_extension() {
    let runner = fs::read_to_string(repo_root().join("scripts/ci/check-lifecycle-scripts.sh"))
        .expect("read lifecycle runner");
    for contract in [
        "*.sh)",
        "*.py)",
        "*.ps1)",
        "unsupported lifecycle test type",
    ] {
        assert!(
            runner.contains(contract),
            "lifecycle runner must retain `{contract}`"
        );
    }
}

#[test]
fn auth_matrix_changes_route_to_conformance() {
    for path in [
        "tools/verification/conformance/auth-requirements.json",
        "tools/verification/conformance/mcp-auth-coverage-manifest.json",
        "scripts/ci/test_auth_spec_matrix.py",
        "tools/verification/conformance/mcp-auth-normative.json",
        "tools/verification/conformance/openai-auth-normative.json",
        "scripts/ci/refresh_mcp_auth_denominator.py",
        "scripts/ci/refresh_openai_auth_denominator.py",
        "scripts/ci/publish_mcp_auth_disposition.py",
        "scripts/ci/openai-auth-conformance.sh",
        "scripts/ci/auth_backup_restore_drill.py",
        "tools/verification/conformance/mcp-spec-dispositions.json",
        "tools/verification/conformance/mcp-spec-requirements.json",
        "tools/verification/conformance/mcp-spec-sources.json",
        "tools/verification/conformance/mcp-spec-schema.json",
        "tools/verification/conformance/mcp-spec-oracles.json",
        "scripts/ci/mcp_spec_compliance.py",
        "scripts/ci/extract_mcp_spec_requirements.py",
        "scripts/ci/extract_mcp_schema_requirements.py",
        "scripts/ci/mcp_oracle_runner.py",
        "scripts/ci/test_mcp_spec_compliance.py",
        "scripts/ci/test_extract_mcp_spec_requirements.py",
        "scripts/ci/test_extract_mcp_schema_requirements.py",
        "scripts/ci/test_mcp_oracle_runner.py",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["workflow"], "true", "{path}");
        assert_eq!(out["rust_test"], "true", "{path}");
    }
}

#[test]
fn verification_workspace_uses_its_own_advisory_lane() {
    for path in [
        "tools/verification/Cargo.lock",
        "tools/verification/crates/verify-runner/src/registry.rs",
        "tools/verification/schemas/invariants.schema.json",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["rust_compile"], "false", "{path}");
        assert_eq!(out["rust_test"], "false", "{path}");
    }
    for path in [
        "tools/verification/Cargo.toml",
        "tools/verification/crates/verify-core/src/catalog.rs",
        "tools/verification/crates/verify-scenario/src/envelope.rs",
        "crates/labby-model/src/lib.rs",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["rust_compile"], "true", "{path}");
        assert_eq!(out["rust_test"], "true", "{path}");
    }
    let out = classify(
        "pull_request",
        &["scripts/ci/test_verification_workflow.py"],
    );
    assert_eq!(out["workflow"], "true");
    let workflow = ci_workflow_yaml(include_str!("../../../.github/workflows/verification.yml"));
    let paths = workflow["on"]["pull_request"]["paths"]
        .as_array()
        .expect("path triggers");
    assert!(paths.iter().any(|path| path == "tools/verification/**"));
    assert_eq!(workflow["jobs"]["core"]["timeout-minutes"], 15);
    assert_eq!(
        workflow["jobs"]["core"]["name"],
        "Verification core (advisory)"
    );
}

#[test]
fn skills_contract_docs_route_to_rust_conformance_tests() {
    for path in [
        "docs/contracts/skills-extension.md",
        "docs/seps/2640-skills-extension.mdx",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["docs_check"], "true", "{path}");
        assert_eq!(out["rust_test"], "true", "{path}");
    }
}

#[test]
fn release_workflow_changes_enable_the_release_contract() {
    for path in [
        ".github/workflows/release-please.yml",
        ".release-please-dev.json",
        "scripts/ci/dev_release_pr.py",
        "scripts/ci/test_dev_release_pr.py",
        "scripts/ci/test_dev_release_workflow.py",
        ".github/workflows/release.yml",
        "scripts/ci/resolve-n-minus-one-baseline.py",
        "scripts/ci/qualify-first-use.py",
        "scripts/ci/first-use-native-driver.py",
        "scripts/ci/test_first_use_qualification.py",
        "scripts/ci/test_first_use_native_driver.py",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["workflow"], "true", "{path}");
        assert_eq!(out["release"], "true", "{path}");
        assert_eq!(out["rust_compile"], "false", "{path}");
    }
}

#[test]
fn unraid_plugin_changes_route_to_the_unraid_check() {
    for path in [
        "unraid/labby.plg",
        "unraid/source/usr/local/emhttp/plugins/labby/Labby.page",
        "scripts/ci/unraid-plugin-checksums.sh",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["unraid"], "true", "{path} must enable unraid");
        assert_eq!(out["rust_compile"], "false", "{path}");
        assert_eq!(out["rust_test"], "false", "{path}");
    }

    let out = classify("pull_request", &["docs/runtime/UNRAID.md"]);
    assert_eq!(
        out["unraid"], "false",
        "prose docs must not run the plugin check"
    );
}

#[test]
fn scheduled_and_manual_runs_enable_everything() {
    for event in ["schedule", "workflow_dispatch"] {
        let out = classify(event, &["docs/runtime/CICD.md"]);
        for (key, value) in out {
            assert_eq!(value, "true", "{key} should be true for {event}");
        }
    }
}

#[test]
fn main_pushes_run_the_extended_suites_but_pull_requests_do_not() {
    let push = classify("push", &["crates/labby/src/lib.rs"]);
    assert_eq!(push["extended"], "true");
    for files in [
        &["crates/labby/src/lib.rs"][..],
        &["crates/labby/tests/cli_contract.rs"][..],
        &["docs/README.md"][..],
    ] {
        let out = classify("pull_request", files);
        assert_eq!(out["extended"], "false", "{files:?}");
    }
}

#[test]
fn optional_pull_request_lanes_route_on_their_own_inputs() {
    let cases: &[(&str, &[&str], &[&str])] = &[
        // An ordinary source edit compiles and tests, but skips every lane
        // that has its own narrower inputs.
        (
            "crates/labby/src/dispatch/gateway.rs",
            &["rust_api"],
            &[
                "rust_features",
                "codemode",
                "mcp_conformance",
                "lifecycle_conformance",
                "installer",
            ],
        ),
        // Integration tests document nothing and generate no catalog entries.
        (
            "crates/labby/tests/cli_contract.rs",
            &[],
            &["rust_api", "docs_check", "rust_features"],
        ),
        (
            "crates/labby/Cargo.toml",
            &["rust_features", "rust_api"],
            &[
                "installer",
                "codemode",
                "mcp_conformance",
                "lifecycle_conformance",
            ],
        ),
        (
            "crates/labby-codemode/src/lib.rs",
            &["codemode"],
            &["mcp_conformance"],
        ),
        (
            "crates/labby-js-heap/src/lib.rs",
            &["codemode"],
            &["mcp_conformance"],
        ),
        // Product surfaces run the conformance lanes and the Code Mode smoke
        // through `extended` on main pushes and nightly, not on pull requests.
        (
            "crates/labby/src/mcp/handlers_tools.rs",
            &["rust_test"],
            &["codemode", "mcp_conformance", "lifecycle_conformance"],
        ),
        (
            "crates/labby-auth/src/lib.rs",
            &["rust_test"],
            &["mcp_conformance", "lifecycle_conformance"],
        ),
        // The extension scenarios grade these modules directly, so their
        // pull requests run the conformance lanes before merge.
        (
            "crates/labby/src/dispatch/agent_events/subscriptions.rs",
            &["rust_test", "mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "crates/labby/src/mcp/files_extension.rs",
            &["rust_test", "mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "crates/labby/src/mcp/files_relay.rs",
            &["rust_test", "mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "crates/labby-gateway/src/files_transfer.rs",
            &["rust_test", "mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "crates/labby/src/api/server_card.rs",
            &["rust_test", "mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "crates/labby-gateway/src/upstream/pool/events.rs",
            &["rust_test", "mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "tools/verification/conformance/expected-failures-dated.yaml",
            &["mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "scripts/ci/refresh_openai_auth_denominator.py",
            &["mcp_conformance"],
            &["lifecycle_conformance"],
        ),
        (
            "crates/labby/tests/lifecycle_conformance.rs",
            &["lifecycle_conformance"],
            &["mcp_conformance"],
        ),
        (
            "crates/labby-gateway/src/lib.rs",
            &["rust_test"],
            &["installer", "lifecycle_conformance", "mcp_conformance"],
        ),
        (
            "crates/labby/src/self_update.rs",
            &["installer"],
            &["lifecycle_conformance"],
        ),
        // The binary embeds the installer, so its Rust tests run with it.
        (
            "scripts/install.sh",
            &["installer", "rust_test"],
            &["rust_compile"],
        ),
    ];
    for (path, enabled, disabled) in cases {
        let out = classify("pull_request", &[path]);
        for key in *enabled {
            assert_eq!(out[*key], "true", "{path} must enable {key}");
        }
        for key in *disabled {
            assert_eq!(out[*key], "false", "{path} must not enable {key}");
        }
    }
}

#[test]
fn protected_docs_workflow_is_trusted_and_label_gated() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/protected-docs.yml"))
        .expect("read protected docs workflow")
        .replace("\r\n", "\n");

    assert!(workflow.contains("pull_request_target:"));
    assert!(workflow.contains("name: Protected docs guard"));
    assert!(workflow.contains("ref: ${{ github.event.pull_request.base.sha }}"));
    assert!(workflow.contains("persist-credentials: false"));
    assert!(workflow.contains("protected-docs-approved"));
    assert!(workflow.contains("scripts/ci/protected_doc_guard.py"));
    assert!(!workflow.contains("github.event.pull_request.head.sha"));
}

#[test]
fn ci_workflow_uses_changed_path_classifier_and_stable_gate() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/ci.yml"))
        .expect("read ci.yml")
        .replace("\r\n", "\n");

    assert!(
        workflow.contains("  changes:"),
        "CI must define a changes job"
    );
    assert!(
        workflow.contains("scripts/ci/changed_paths.py"),
        "CI must run the changed-path classifier"
    );
    assert!(
        workflow.contains("needs.changes.outputs.rust_compile"),
        "CI jobs must use changed-path outputs"
    );
    assert!(
        workflow.contains("needs.changes.outputs.rust_test"),
        "full test jobs must be separately gated from compile jobs"
    );
    assert!(
        workflow.contains("needs.changes.outputs.docs_check"),
        "generated docs freshness must have an explicit routing category"
    );
    assert!(
        workflow.contains("  ci-gate:"),
        "CI must expose a stable aggregate ci-gate job"
    );
    assert!(
        workflow.contains("check_workflow_policy.py") && workflow.contains("runs-on: ubuntu-24.04"),
        "CI must enforce the hosted-runner policy on a GitHub-hosted runner"
    );
    assert!(
        workflow.contains("success|skipped"),
        "ci-gate must accept intentionally skipped jobs"
    );
    for required in [
        "gateway-admin-browser",
        "codemode-runner-smoke",
        "mcp-regressions",
    ] {
        assert!(
            workflow.contains(&format!("- {required}"))
                && workflow.contains(&format!("needs.{required}.result")),
            "ci-gate must aggregate {required}"
        );
    }
    let gate = workflow
        .split("  ci-gate:")
        .nth(1)
        .expect("ci-gate job body");
    for advisory in ADVISORY_JOBS {
        assert!(
            workflow.contains(&format!("  {advisory}:")),
            "CI must retain the advisory {advisory} job"
        );
        assert!(
            !gate.contains(&format!("- {advisory}"))
                && !gate.contains(&format!("needs.{advisory}.result")),
            "ci-gate must not aggregate advisory job {advisory}"
        );
    }

    // Executable event/result-matrix regressions in test_ci_platform_policy.py
    // require classifier success even on forks and reject missing routed suites.
    let unconditional = "fleet-policy";
    assert!(
        gate.contains(&format!("require_success {unconditional} ")),
        "ci-gate must reject a skipped `{unconditional}` job"
    );
    assert!(
        gate.contains("require_success changes "),
        "ci-gate must require changes on every event"
    );
    assert!(
        gate.contains("needs.changes.outputs.gate_key_drift"),
        "ci-gate must surface routing keys the trusted classifier could not emit"
    );
    let browser_job = workflow
        .split("  gateway-admin-browser:")
        .nth(1)
        .and_then(|section| section.split("\n  fmt:").next())
        .expect("Gateway Admin browser job");
    assert!(browser_job.contains("pnpm test:browser"));
    assert!(browser_job.contains("Install Playwright runtime libraries"));
    assert!(
        browser_job.contains("PLAYWRIGHT_BROWSERS_PATH: /home/runner/.cache/ms-playwright"),
        "Playwright must use a stable browser path on the hosted runner"
    );
    for library in ["libasound2t64", "libgbm1", "libnss3", "libxkbcommon0"] {
        assert!(
            browser_job.contains(library),
            "Hosted Ubuntu runners must install the Chromium runtime library {library}"
        );
    }
    assert!(
        !browser_job.contains("playwright install-deps"),
        "Hosted Ubuntu runners must install explicit runtime libraries"
    );
    assert!(browser_job.contains("Install Playwright browser"));
    assert!(browser_job.contains("pnpm exec playwright install chromium"));
    assert!(browser_job.contains("Verify Playwright browser launch"));
    assert!(browser_job.contains("chromium.executablePath()"));
    assert!(browser_job.contains("fs.existsSync(executable)"));
    assert!(browser_job.contains("chromium.launch({ headless: true })"));
    assert!(
        browser_job.contains("pnpm exec playwright install chromium"),
        "Hosted Ubuntu runners must install the Playwright browser"
    );
    assert!(browser_job.contains("needs.changes.outputs.web == 'true'"));

    let codemode_smoke = workflow
        .split("  test-build:")
        .nth(1)
        .and_then(|section| section.split("\n  test:").next())
        .expect("test archive build job");
    assert!(
        codemode_smoke.contains("name: ${{ matrix.suite }}-test-cli")
            && codemode_smoke.contains("target/debug/labby --json code run"),
        "Code Mode smoke must execute the public CLI from the integration build"
    );

    let feature_slices = workflow
        .split("  feature-slices:\n")
        .nth(1)
        .and_then(|section| section.split("\n  gateway-slice-tests:").next())
        .expect("feature-slices job");
    assert!(
        feature_slices
            .contains("slice: [gateway, gateway-host, integrated-gateway, skills, openapi-mcp]"),
        "CI must compile every distributable gateway profile and the standalone Skills and OpenAPI MCP slices"
    );
    assert!(
        feature_slices.contains("if: matrix.slice == 'skills'")
            && feature_slices.contains("--no-default-features --features skills"),
        "the standalone Skills slice must retain its focused runtime regression"
    );
    assert!(
        feature_slices.contains(
            "cargo test -p labby --no-default-features --features skills --locked --test doctor_proxy_preflight"
        ),
        "the skills slice must run the proxy preflight integration binary without gateway"
    );
    assert!(
        feature_slices.contains("--features ${{ matrix.slice }} --lib --bins --locked"),
        "feature slices must warm the product/native dependency graph at normal concurrency"
    );
    assert!(
        feature_slices.contains("--features ${{ matrix.slice }} --all-targets --locked"),
        "feature slices must retain the all-target completion pass after warm-up"
    );
    assert!(
        !feature_slices.contains("-j 1"),
        "feature slices must not change Cargo job count because that changes native build-script NUM_JOBS"
    );

    let clippy_job = workflow
        .split("  clippy:\n")
        .nth(1)
        .and_then(|section| section.split("\n  mcp-regressions:").next())
        .expect("clippy job");
    assert!(
        clippy_job.contains("cargo clippy --workspace --exclude labby --all-features"),
        "Clippy must lint extracted workspace targets separately from the monolithic product crate"
    );
    let clippy_warm = clippy_job
        .find("cargo clippy -p labby --all-features --lib --bins --locked")
        .expect("Clippy warm-up command");
    let extracted_lint = clippy_job
        .find("cargo clippy --workspace --exclude labby --all-features")
        .expect("extracted workspace Clippy command");
    let clippy_test_graph_warm = clippy_job
        .find("--test architecture_boundaries --locked -- -D warnings")
        .expect("Clippy test dependency graph warm-up command");
    let clippy_all_targets = clippy_job
        .find("cargo clippy -p labby --all-features --all-targets --locked")
        .expect("all-target Labby Clippy command");
    assert!(
        clippy_warm < extracted_lint,
        "Clippy must warm Labby and Labby Gateway normal targets before any extracted all-target lint fan-out"
    );
    assert!(
        extracted_lint < clippy_test_graph_warm && clippy_test_graph_warm < clippy_all_targets,
        "Clippy must warm the dev-dependency feature graph in isolation before its all-target pass"
    );
    assert!(
        !clippy_job.contains("-j 1"),
        "Clippy must not change Cargo job count because that changes native build-script NUM_JOBS"
    );

    let msrv_job = workflow
        .split("  msrv:\n")
        .nth(1)
        .and_then(|section| section.split("\n  codemode-runner-smoke:").next())
        .expect("msrv job");
    let gateway_msrv_warm = msrv_job
        .find("cargo +1.99.1 check -p labby-gateway --all-features")
        .expect("gateway MSRV test-target warm-up command");
    let workspace_msrv = msrv_job
        .find("cargo +1.99.1 check --workspace --all-features --all-targets --locked")
        .expect("required workspace MSRV command");
    assert!(
        msrv_job.contains("--all-targets --locked") && gateway_msrv_warm < workspace_msrv,
        "MSRV must warm the gateway test target before preserving the exact required workspace command"
    );

    let mcp_regressions = workflow
        .split("  mcp-regressions:\n")
        .nth(1)
        .and_then(|section| section.split("\n  mcp-conformance:").next())
        .expect("mcp-regressions job");
    assert!(
        !mcp_regressions.contains("cargo build ")
            && mcp_regressions.contains("--test skills_mcp_e2e skills_"),
        "MCP regressions must build only the selected harnesses, including the Skills E2E target"
    );

    for filter in [
        "mcp::handlers_resources::",
        "destructive_builtin_uses_single_use_bound_mrtr_elicitation",
        "cli::serve::tests::http_mcp_",
        "stateless_subscription_receives_catalog_notifications",
        "mcp::skills",
    ] {
        assert!(
            mcp_regressions.contains(&format!(
                "cargo test -p labby --all-features --locked --lib {filter}"
            )),
            "MCP filter {filter} must select the library harness"
        );
    }

    let release = fs::read_to_string(repo_root().join(".github/workflows/release.yml"))
        .expect("read release workflow");
    assert!(
        release.contains("skill --help") && release.contains("Read locally visible skills"),
        "Linux and macOS release artifacts must prove the compiled Skills surface"
    );
    let test_build_job = workflow
        .split("  test-build:\n")
        .nth(1)
        .and_then(|section| section.split("\n  test:\n").next())
        .expect("test-build job");
    // Building the Labby library harness beside the gateway harness or
    // the normal Labby binary exceeded the hosted runner's memory.
    let parsed = ci_workflow_yaml(&workflow);
    let builds = &parsed["jobs"]["test-build"]["strategy"]["matrix"];
    assert_eq!(builds["suite"], serde_json::json!(["labby"]));
    assert_eq!(builds["archive"], serde_json::json!(["integration"]));
    let gateway = &parsed["jobs"]["gateway-test-build"]["strategy"]["matrix"];
    assert_eq!(gateway["suite"], serde_json::json!(["gateway"]));
    assert_eq!(gateway["archive"], builds["archive"]);
    assert_eq!(gateway["include"], builds["include"]);
    assert_eq!(
        builds["include"],
        serde_json::json!([{"archive": "integration", "targets": "--bins --test '*'"}])
    );
    let libraries = &parsed["jobs"]["libraries-test-build"]["strategy"]["matrix"];
    assert_eq!(libraries["archive"], serde_json::json!(["labby"]));
    assert_eq!(
        libraries["include"],
        serde_json::json!([
            {"archive": "labby", "targets": "--lib"},
            {"suite": "labby", "archive": "libraries", "targets": "--exclude labby --lib"}
        ])
    );
    for required in [
        "cargo nextest archive --locked --timings --zstd-long",
        "target/cargo-timings/cargo-timing.html",
        "(matrix.suite == 'gateway' || matrix.archive == 'labby') && '-p labby' || '--workspace'",
        "matrix.suite == 'gateway' && '--no-default-features --features gateway,proxy-testkit' || '--all-features'",
        "${{ matrix.targets }}",
        "name: nextest-archive-${{ matrix.suite }}-${{ matrix.archive }}",
    ] {
        assert!(
            test_build_job.contains(required),
            "test-build must keep `{required}`"
        );
    }
    assert!(
        !workflow.contains("\n  test-fork:\n"),
        "fork pull requests must run the sharded test job, not a single unsharded job"
    );

    for job in [
        "feature-slices",
        "mcp-regressions",
        "test-build",
        "test",
        "libraries-test-build",
        "libraries-test",
        "gateway-test-build",
        "gateway-slice-tests",
    ] {
        let env = &parsed["jobs"][job]["env"];
        // These jobs must NOT pin CARGO_BUILD_JOBS. Cargo forwards it to every
        // build script as NUM_JOBS, and aws-lc-sys compiles 414 C and 902
        // assembly sources through the cc crate — Kache cannot cache them,
        // because it wraps rustc, not cc. Pinning it to 1 serialized ~1300
        // uncached sources, turning ~8-minute builds into 30+ and letting the
        // autoscaling runners reclaim them mid-link. Keep that job-wide knob
        // unset even when Rust target concurrency needs shaping. Recent product
        // growth can put the normal library and lib-test harness over the
        // runner memory ceiling when rustc launches them cold together. The
        // safe pattern is to phase-separate a normal-concurrency warm-up and
        // the all-target pass without ever changing Cargo's job count.
        assert!(
            env["CARGO_BUILD_JOBS"].is_null(),
            "{job} must not throttle Cargo build jobs; that also serializes the aws-lc-sys C build, which no cache can absorb"
        );
        assert_eq!(
            env["RUSTFLAGS"].as_str(),
            Some("-C linker=clang -C link-arg=-fuse-ld=lld"),
            "{job} must use the lower-memory lld linker"
        );
    }
    assert!(
        parsed["jobs"]["clippy"]["env"]["CARGO_BUILD_JOBS"].is_null(),
        "Clippy must phase-separate product targets, never set job-wide CARGO_BUILD_JOBS"
    );
}

/// Routing keys that `ci.yml` gates on but the classifier never emits, because
/// the `changes` job synthesizes them at runtime.
const RUNTIME_ONLY_CHANGE_OUTPUTS: &[&str] = &["gate_key_drift"];

/// Advisory jobs excluded from `ci-gate`.
const ADVISORY_JOBS: &[&str] = &["verification-t1"];

fn gated_changed_path_keys(workflow: &str) -> BTreeSet<String> {
    workflow
        .split("needs.changes.outputs.")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>()
        })
        .filter(|key| !key.is_empty())
        .collect()
}

fn ci_workflow_text() -> String {
    fs::read_to_string(repo_root().join(".github/workflows/ci.yml"))
        .expect("read ci.yml")
        .replace("\r\n", "\n")
}

fn ci_workflow_yaml(text: &str) -> serde_json::Value {
    serde_saphyr::from_str(text).expect("parse ci.yml")
}

#[test]
fn fork_pull_requests_use_hosted_ci() {
    let workflow = ci_workflow_yaml(include_str!("../../../.github/workflows/ci.yml"));
    let changes = &workflow["jobs"]["changes"];
    assert_eq!(changes["runs-on"].as_str(), Some("ubuntu-24.04"));
    assert!(
        changes["if"].is_null(),
        "changed-path classification must also run for fork pull requests"
    );
}

/// Adding a routing key to `changed_paths.py` and gating a job on it are only
/// safe together when the key is also declared as a `changes` job output, is
/// forwarded from the identically-named classifier output, and is emitted by
/// the classifier. Break any link and the gate reads as the empty string, so
/// the job skips and `ci-gate` accepts the skip.
#[test]
fn gated_changed_path_keys_are_declared_and_classifier_backed() {
    let workflow_text = ci_workflow_text();
    let workflow = ci_workflow_yaml(&workflow_text);
    let outputs = workflow["jobs"]["changes"]["outputs"]
        .as_object()
        .expect("changes job declares outputs");
    let declared: BTreeSet<String> = outputs.keys().cloned().collect();
    let emitted: BTreeSet<String> = classify("pull_request", &["README.md"])
        .into_keys()
        .collect();

    // The reconciler in the classify step and this test both discover gates by
    // scanning for `needs.changes.outputs.<key>`. GitHub also accepts
    // `needs.changes.outputs['key']`, which neither would see — keep the one
    // form so a gate can never hide from both.
    assert!(
        !workflow_text.contains("needs.changes.outputs["),
        "use `needs.changes.outputs.<key>`; the bracket form is invisible to the classify step's reconciler"
    );

    for key in gated_changed_path_keys(&workflow_text) {
        assert!(
            declared.contains(&key),
            "ci.yml gates on `needs.changes.outputs.{key}` but the changes job does not declare that output; the gate would read as an empty string and skip the job"
        );
        if RUNTIME_ONLY_CHANGE_OUTPUTS.contains(&key.as_str()) {
            continue;
        }
        assert!(
            emitted.contains(&key),
            "ci.yml gates on `{key}` but scripts/ci/changed_paths.py never emits it"
        );
    }

    for (name, expression) in outputs {
        let name = name.as_str();
        let expression = expression.as_str().expect("output expression").trim();
        assert_eq!(
            expression,
            format!("${{{{ steps.classify.outputs.{name} }}}}"),
            "the `{name}` job output must forward the identically-named classify output; a mismatch resolves to the empty string and silently skips every job gated on it"
        );
        if RUNTIME_ONLY_CHANGE_OUTPUTS.contains(&name) {
            continue;
        }
        assert!(
            emitted.contains(name),
            "the changes job exports `{name}` but scripts/ci/changed_paths.py never emits it"
        );
    }
}

/// `ci-gate` runs with `if: always()`, so a job missing from its `needs:` list —
/// or present there but missing its `require_*` assertion — cannot fail the
/// build. That is the same vacuously-green shape as a silently skipped gate.
#[test]
fn ci_gate_aggregates_every_non_advisory_job() {
    let workflow_text = ci_workflow_text();
    let workflow = ci_workflow_yaml(&workflow_text);
    let jobs: BTreeSet<String> = workflow["jobs"]
        .as_object()
        .expect("ci.yml declares jobs")
        .keys()
        .cloned()
        .collect();
    let gate = &workflow["jobs"]["ci-gate"];
    let aggregated: BTreeSet<String> = gate["needs"]
        .as_array()
        .expect("ci-gate declares needs")
        .iter()
        .map(|need| need.as_str().expect("job name").to_string())
        .collect();
    let checks = gate["steps"]
        .as_array()
        .expect("ci-gate steps")
        .iter()
        .filter_map(|step| step["run"].as_str())
        .collect::<Vec<_>>()
        .join("\n");

    for name in &jobs {
        if name == "ci-gate" || ADVISORY_JOBS.contains(&name.as_str()) {
            continue;
        }
        assert!(
            aggregated.contains(name),
            "ci-gate does not aggregate `{name}`; a failure there would not block the build"
        );
        assert!(
            checks.contains(&format!("needs.{name}.result")),
            "ci-gate lists `{name}` in needs but never asserts its result"
        );
    }

    for name in &aggregated {
        assert!(
            jobs.contains(name),
            "ci-gate needs `{name}`, which is not a job in this workflow"
        );
        assert!(
            !ADVISORY_JOBS.contains(&name.as_str()),
            "advisory job `{name}` must not block ci-gate"
        );
    }
}

/// Process-owning integration fixtures are compiled into many test binaries.
/// The CI profile must serialize both duplicated harness-unit cases and every
/// integration binary that launches real process state.
#[test]
fn nextest_ci_isolates_process_harnesses_and_timing_oracles() {
    let root = repo_root();
    let nextest =
        fs::read_to_string(root.join(".config/nextest.toml")).expect("read .config/nextest.toml");
    let lifecycle_filter = "filter = 'package(labby) & test(live_labby::)'";
    assert!(
        nextest.contains(lifecycle_filter),
        "CI must serialize every embedded live_labby harness copy"
    );
    let lifecycle = nextest
        .split(lifecycle_filter)
        .nth(1)
        .and_then(|section| section.split("[[").next())
        .expect("live_labby override");
    assert!(
        lifecycle.contains("threads-required = 'num-test-threads'"),
        "live_labby override must reserve every nextest slot"
    );
    assert!(
        !lifecycle.contains("platform ="),
        "process-harness isolation must apply on Linux, macOS, and Windows"
    );

    let process_override = nextest
        .split("filter = '''package(labby) & (")
        .nth(1)
        .and_then(|section| section.split("[[").next())
        .expect("process-owning integration override");
    assert!(
        process_override.contains("threads-required = 'num-test-threads'"),
        "process-owning integration tests must reserve every nextest slot"
    );
    let test_dir = root.join("crates/labby/tests");
    let mut process_binaries = Vec::new();
    for entry in fs::read_dir(&test_dir).expect("read integration test directory") {
        let path = entry.expect("test entry").path();
        if path.extension().and_then(|value| value.to_str()) != Some("rs") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read integration test source");
        let path_marker = ["support", "/live_labby.rs"].concat();
        let type_marker = ["support::", "LiveLabby"].concat();
        let module_marker = ["support::", "live_labby"].concat();
        if source.contains(&path_marker)
            || source.contains(&type_marker)
            || source.contains(&module_marker)
        {
            process_binaries.push(
                path.file_stem()
                    .and_then(|value| value.to_str())
                    .expect("UTF-8 test name")
                    .to_owned(),
            );
        }
    }
    assert_ne!(process_binaries, Vec::<String>::new());
    for binary in process_binaries {
        assert!(
            process_override.contains(&format!("binary(={binary})")),
            "process-owning integration binary {binary} must be isolated in nextest CI"
        );
    }
}

/// Keep long suites parallel, build the workspace tests once, and keep the
/// duplicated gateway-only runtime suite on the merge path (main pushes and
/// the nightly run) while pull requests compile that slice.
#[test]
fn merge_gate_shards_heavy_suites_to_stay_under_ten_minutes() {
    let text = ci_workflow_text();
    let workflow = ci_workflow_yaml(&text);

    let test_shards: Vec<&str> = workflow["jobs"]["test"]["strategy"]["matrix"]["shard"]
        .as_array()
        .expect("test job declares a shard matrix")
        .iter()
        .map(|shard| shard.as_str().expect("shard name"))
        .collect();
    assert_eq!(
        test_shards,
        [
            "unit-1",
            "unit-2",
            "unit-3",
            "unit-4",
            "labby-int-1",
            "labby-int-2",
            "labby-int-3",
            "labby-int-4",
            "labby-int-5",
            "labby-int-6",
            "labby-int-7",
            "labby-int-8",
            "labby-int-9",
            "crates"
        ],
        "the workspace suite must stay split into target-selecting shards"
    );
    assert_eq!(
        workflow["jobs"]["libraries-test"]["strategy"]["matrix"]["shard"],
        serde_json::json!([
            "crates-unit-1",
            "crates-unit-2",
            "crates-unit-3",
            "crates-unit-4"
        ])
    );
    assert_eq!(
        workflow["jobs"]["libraries-test"]["steps"],
        workflow["jobs"]["test"]["steps"]
    );
    let test_job = text
        .split("  test:\n")
        .nth(1)
        .and_then(|section| section.split("\n  doctests:").next())
        .expect("test job");
    assert!(
        test_job.contains("scripts/ci/run-test-shard.sh \"$SHARD\" archive"),
        "test shards must execute the shared archive through the shard runner"
    );
    assert!(
        !test_job.contains("cargo build") && !test_job.contains("--no-run"),
        "test shards must not compile; test-build owns compilation"
    );
    let test_needs: Vec<&str> = workflow["jobs"]["test"]["needs"]
        .as_array()
        .expect("test needs")
        .iter()
        .map(|need| need.as_str().expect("need"))
        .collect();
    assert!(
        test_needs.contains(&"test-build"),
        "test shards consume test-build's archive"
    );
    assert!(
        test_job.contains("name: nextest-junit-${{ matrix.shard }}"),
        "every shard must upload its own nextest report"
    );
    let shard_runner = fs::read_to_string(repo_root().join("scripts/ci/run-test-shard.sh"))
        .expect("read scripts/ci/run-test-shard.sh");
    for required in [
        "--partition \"hash:${index}/${unit_shards}\"",
        "for file in crates/labby/tests/*.rs",
        "cargo nextest run -p labby",
        "not test(live_labby::) | binary(=live_process_harness)",
        "--exclude labby",
        "cargo test --doc --workspace --all-features --locked",
        "--extract-to . --extract-overwrite",
        "unit-*|crates-unit-*)",
        "package(labby) & kind(lib) & test(mcp::handlers_tools::tests)",
        "package(labby) & (kind(bin) | kind(test)) &",
        "not package(labby) & (kind(bin) | kind(test))",
        "slices=$((labby_integration_shards - 4))",
        "waits=\"not ($waits)\"",
        "--partition \"slice:${index}/${slices}\"",
    ] {
        assert!(
            shard_runner.contains(required),
            "scripts/ci/run-test-shard.sh must keep `{required}`"
        );
    }

    let rustdoc_job = text
        .split("  rustdoc:\n")
        .nth(1)
        .and_then(|section| section.split("\n  clippy:").next())
        .expect("rustdoc job");
    assert!(
        rustdoc_job.contains("run: just rustdoc\n") && !rustdoc_job.contains("rustdoc-check"),
        "the blocking Rustdoc job builds docs only; doctests run in the `doctests` job"
    );
    assert!(
        text.split("  doctests:\n")
            .nth(1)
            .is_some_and(|job| job.contains("scripts/ci/run-test-shard.sh doctests")),
        "workspace doctests must run in their own required job"
    );

    let coverage = fs::read_to_string(repo_root().join(".github/workflows/rust-coverage.yml"))
        .expect("read rust-coverage.yml");
    assert!(
        coverage.contains("schedule:")
            && !coverage.contains("pull_request:")
            && !coverage.contains("push:"),
        "coverage must run on its nightly schedule, outside pull-request and push CI"
    );
    let gateway_slices = text
        .split("  gateway-slice-tests:\n")
        .nth(1)
        .and_then(|section| section.split("\n  gateway-slice-check:").next())
        .expect("gateway-slice-tests job");
    let gateway_shards = workflow["jobs"]["gateway-slice-tests"]["strategy"]["matrix"]["shard"]
        .as_array()
        .expect("gateway-only suite declares a shard matrix");
    assert_eq!(
        gateway_shards
            .iter()
            .map(|shard| shard.as_str().expect("gateway shard name"))
            .collect::<Vec<_>>(),
        test_shards
            .iter()
            .copied()
            .filter(|shard| !shard.starts_with("crates"))
            .collect::<Vec<_>>(),
        "both suites must cover the same Labby archive partitions"
    );
    assert!(
        gateway_slices.contains("scripts/ci/run-test-shard.sh \"$SHARD\" archive")
            && gateway_slices.contains("needs.changes.outputs.extended == 'true'")
            && gateway_slices.contains("needs.changes.outputs.rust_compile == 'true'"),
        "the full gateway-only suite must run in required shards on extended runs"
    );
    let gateway_check = text
        .split("  gateway-slice-check:\n")
        .nth(1)
        .and_then(|section| section.split("\n  extracted-crate-slices:").next())
        .expect("gateway-slice-check job");
    assert!(
        gateway_check.contains("needs.changes.outputs.rust_compile == 'true'")
            && gateway_check.contains("--features gateway,proxy-testkit --all-targets --locked"),
        "every Rust pull request must still compile every gateway-only target"
    );
    for required in [
        "--no-default-features --features \"gateway,proxy-testkit\" --locked --profile ci",
        "unit_packages=(-p labby)",
    ] {
        assert!(
            shard_runner.contains(required),
            "gateway-only shard runner must keep `{required}`"
        );
    }

    let conformance_lanes = workflow["jobs"]["mcp-conformance"]["strategy"]["matrix"]["lane"]
        .as_array()
        .expect("mcp-conformance declares lanes");
    assert_eq!(
        conformance_lanes.len(),
        3,
        "auth, openai-auth and protocol must run in parallel"
    );
    let conformance_job = text
        .split("  mcp-conformance:\n")
        .nth(1)
        .and_then(|section| section.split("\n  test-build:").next())
        .expect("mcp-conformance job");
    for lane in conformance_lanes {
        let lane = lane.as_str().expect("lane name");
        assert!(
            conformance_job.contains(&format!("matrix.lane == '{lane}'")),
            "conformance lane `{lane}` must own at least one suite step"
        );
    }
    let regression_shards = workflow["jobs"]["mcp-regressions"]["strategy"]["matrix"]["shard"]
        .as_array()
        .expect("mcp-regressions declares shards");
    assert_eq!(
        regression_shards.len(),
        6,
        "MCP regressions must stay fanned out"
    );
    assert_eq!(
        workflow["jobs"]["test"]["runs-on"].as_str(),
        Some("ubuntu-24.04"),
        "test shards run on GitHub-hosted runners; the two-runner farm serialises them"
    );

    let macos_job = text
        .split("  macos-installer:\n")
        .nth(1)
        .and_then(|section| section.split("\n  frontend-assets:").next())
        .expect("macos-installer job");
    assert!(
        macos_job.contains("Swatinem/rust-cache@"),
        "the macOS lane must restore Cargo dependencies before Kache"
    );
    assert_eq!(
        workflow["jobs"]["macos-installer"]["strategy"]["matrix"]["archive"],
        serde_json::json!(["macos"]),
        "the macOS test builds must use their own Kache manifests"
    );
}

/// This contract must run in a job that can block a merge.
#[test]
fn ci_contract_runs_inside_a_gating_job() {
    let text = ci_workflow_text();
    let workflow = ci_workflow_yaml(&text);
    let gate_needs: BTreeSet<String> = workflow["jobs"]["ci-gate"]["needs"]
        .as_array()
        .expect("ci-gate declares needs")
        .iter()
        .map(|need| need.as_str().expect("job name").to_string())
        .collect();
    let command = "cargo test -p labby --all-features --locked --test ci_changed_paths";
    let host = workflow["jobs"]
        .as_object()
        .expect("jobs")
        .iter()
        .find(|(_, job)| {
            job["steps"]
                .as_array()
                .map(|steps| {
                    steps.iter().any(|step| {
                        step["run"]
                            .as_str()
                            .is_some_and(|run| run.contains(command))
                    })
                })
                .unwrap_or(false)
        })
        .map(|(name, _)| name.clone())
        .expect("a job runs the ci_changed_paths contract");
    assert!(
        gate_needs.contains(&host),
        "the CI contract runs only in `{host}`, which cannot block a merge"
    );
}

/// A stand-in for a base commit whose classifier predates the `unraid` key.
#[cfg(unix)]
const STALE_CLASSIFIER: &str = r#"import argparse
from pathlib import Path

keys = "all docs docs_check workflow rust_compile rust_test web npm security release".split()
parser = argparse.ArgumentParser()
parser.add_argument("--event", required=True)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--write-changed-files", type=Path)
args, _ = parser.parse_known_args()
if args.write_changed_files:
    args.write_changed_files.write_text("unraid/labby.plg\n")
args.output.write_text("".join(f"{key}=false\n" for key in keys))
"#;

#[cfg(unix)]
struct ClassifyRun {
    succeeded: bool,
    outputs: String,
    log: String,
}

#[cfg(unix)]
fn classify_step_script() -> String {
    let workflow = ci_workflow_yaml(&ci_workflow_text());
    workflow["jobs"]["changes"]["steps"]
        .as_array()
        .expect("changes job steps")
        .iter()
        .find(|step| step["id"].as_str() == Some("classify"))
        .and_then(|step| step["run"].as_str())
        .expect("classify step runs a shell script")
        .to_string()
}

/// A working directory shaped like the runner's: a checkout whose `ci.yml` the
/// classify step reads back to discover which routing keys jobs gate on.
#[cfg(unix)]
fn classify_sandbox() -> tempfile::TempDir {
    let temp = tempfile::tempdir().expect("create classify sandbox");
    fs::create_dir_all(temp.path().join(".github/workflows")).expect("create workflow directory");
    fs::copy(
        repo_root().join(".github/workflows/ci.yml"),
        temp.path().join(".github/workflows/ci.yml"),
    )
    .expect("copy ci.yml into the sandbox");
    temp
}

#[cfg(unix)]
fn run_classify_step(root: &Path, script: &str, classifier: &Path) -> ClassifyRun {
    let github_output = root.join("github_output.txt");
    let step_summary = root.join("step_summary.md");
    let result = Command::new("bash")
        .arg("-c")
        .arg(script)
        .current_dir(root)
        .env("LABBY_CHANGED_PATHS", classifier)
        .env("EVENT_NAME", "pull_request")
        .env("GITHUB_OUTPUT", &github_output)
        .env("GITHUB_STEP_SUMMARY", &step_summary)
        .output()
        .expect("run the classify step");
    ClassifyRun {
        succeeded: result.status.success(),
        outputs: fs::read_to_string(&github_output).unwrap_or_default(),
        log: format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        ),
    }
}

/// The `changes` job deliberately runs the base commit's classifier so a pull
/// request cannot reroute its own CI. `ci.yml` itself comes from the merge ref,
/// so a pull request that adds a routing key gates on a key the trusted
/// classifier cannot emit. That must fail open to running the gated job — the
/// old behavior skipped it silently and still satisfied `ci-gate`.
#[cfg(unix)]
#[test]
fn classify_step_fails_open_when_the_trusted_classifier_omits_a_gated_key() {
    let sandbox = classify_sandbox();
    let root = sandbox.path();
    let classifier = root.join("stale_classifier.py");
    fs::write(&classifier, STALE_CLASSIFIER).expect("write stale classifier");

    let run = run_classify_step(root, &classify_step_script(), &classifier);
    assert!(run.succeeded, "classify step failed:\n{}", run.log);

    let outputs = &run.outputs;
    assert!(
        outputs.lines().any(|line| line == "unraid=true"),
        "a gated key the trusted classifier omits must default to true so the job runs, got:\n{outputs}"
    );
    assert!(
        outputs
            .lines()
            .any(|line| line.starts_with("gate_key_drift=") && line.contains("unraid")),
        "the reconciled keys must be reported to ci-gate, got:\n{outputs}"
    );
    assert!(
        outputs.lines().any(|line| line == "rust_test=false"),
        "reconciliation must never rewrite a key the trusted classifier did emit, got:\n{outputs}"
    );
    // The annotation is the only operator-facing signal on the fail-open path.
    assert!(
        run.log.contains("Changed-path routing drift") && run.log.contains("'unraid'"),
        "fail-open must annotate the run with the reconciled key, got:\n{}",
        run.log
    );
}

/// A malformed value fails `== 'true'` exactly like a missing one, so presence
/// alone is not enough to conclude the gate will work.
#[cfg(unix)]
#[test]
fn classify_step_reconciles_a_malformed_value_like_a_missing_key() {
    let sandbox = classify_sandbox();
    let root = sandbox.path();
    let classifier = root.join("malformed_classifier.py");
    fs::write(
        &classifier,
        STALE_CLASSIFIER.replace(
            r#"args.output.write_text("".join(f"{key}=false\n" for key in keys))"#,
            r#"args.output.write_text("".join(f"{key}=false\n" for key in keys) + "unraid=True")"#,
        ),
    )
    .expect("write malformed classifier");

    let run = run_classify_step(root, &classify_step_script(), &classifier);
    assert!(run.succeeded, "classify step failed:\n{}", run.log);
    assert!(
        run.outputs.lines().any(|line| line == "unraid=true"),
        "`unraid=True` does not satisfy `== 'true'`, so it must be reconciled, got:\n{}",
        run.outputs
    );
    assert!(
        !run.outputs.lines().any(|line| line == "unraid=True"),
        "the malformed value must be replaced, not shadowed, got:\n{}",
        run.outputs
    );
}

/// Writes a stand-in for the branch's own classifier at the path the classify
/// step re-runs for the base/branch union.
#[cfg(unix)]
fn write_branch_classifier(root: &Path, values: &str) {
    fs::create_dir_all(root.join("scripts/ci")).expect("create scripts/ci");
    fs::write(
        root.join("scripts/ci/changed_paths.py"),
        format!(
            r#"import argparse
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--event", required=True)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--changed-files", type=Path)
parser.add_argument("--write-changed-files", type=Path)
args, _ = parser.parse_known_args()
args.output.write_text({values:?})
"#
        ),
    )
    .expect("write branch classifier");
}

/// Pinning the classifier to the base commit also pins its path -> category
/// mappings, so a branch that routes a new directory into an existing category
/// gets a well-formed `false` and the gated job skips for real. The branch's
/// own classifier is unioned in to fix that — but only in the broadening
/// direction, or a branch could switch its own checks off.
#[cfg(unix)]
#[test]
fn classify_step_unions_the_branch_classifier_but_never_lets_it_narrow() {
    let sandbox = classify_sandbox();
    let root = sandbox.path();
    let trusted = root.join("trusted_classifier.py");
    fs::write(
        &trusted,
        STALE_CLASSIFIER
            .replace(
                r#"args.output.write_text("".join(f"{key}=false\n" for key in keys))"#,
                r#"args.output.write_text("".join(f"{key}=false\n" for key in keys) + "unraid=false\nrust_test=true\n")"#,
            )
            .replace("unraid/labby.plg", "packages/labby-mcp/index.js"),
    )
    .expect("write trusted classifier");
    // The branch knows a mapping the base commit does not, and also tries to
    // switch the workspace test suite off.
    write_branch_classifier(root, "npm=true\nrust_test=false\nweb=false\n");

    let run = run_classify_step(root, &classify_step_script(), &trusted);
    assert!(run.succeeded, "classify step failed:\n{}", run.log);

    let outputs = &run.outputs;
    assert!(
        outputs.lines().any(|line| line == "npm=true"),
        "a category the branch classifier routes to must run even when the base commit's mapping predates it, got:\n{outputs}"
    );
    assert!(
        outputs.lines().any(|line| line == "rust_test=true"),
        "the branch classifier must never lower a trusted `true`, got:\n{outputs}"
    );
    assert!(
        outputs.lines().any(|line| line == "web=false"),
        "keys both classifiers call false must stay false, got:\n{outputs}"
    );
    assert!(
        run.log.contains("routing broadened") && run.log.contains("npm"),
        "broadening must be annotated on the run, got:\n{}",
        run.log
    );
}

/// The union is an enhancement, not a dependency: a branch classifier that
/// cannot run must degrade to trusted-only routing, not fail the build.
#[cfg(unix)]
#[test]
fn classify_step_survives_a_broken_branch_classifier() {
    let sandbox = classify_sandbox();
    let root = sandbox.path();
    let trusted = root.join("trusted_classifier.py");
    fs::write(&trusted, STALE_CLASSIFIER).expect("write trusted classifier");
    fs::create_dir_all(root.join("scripts/ci")).expect("create scripts/ci");
    fs::write(
        root.join("scripts/ci/changed_paths.py"),
        "import sys\nsys.exit(3)\n",
    )
    .expect("write broken branch classifier");

    let run = run_classify_step(root, &classify_step_script(), &trusted);
    assert!(
        run.succeeded,
        "a broken branch classifier must not fail routing:\n{}",
        run.log
    );
    assert!(
        run.outputs.lines().any(|line| line == "rust_test=false"),
        "trusted routing must survive intact, got:\n{}",
        run.outputs
    );
    assert!(
        run.outputs.lines().any(|line| line == "unraid=true"),
        "reconciliation must still fail open for keys the trusted classifier omits, got:\n{}",
        run.outputs
    );
    assert!(
        run.log.contains("branch's own classifier failed to run"),
        "the degraded path must be annotated, got:\n{}",
        run.log
    );
}

/// The healthy case: with an in-tree classifier every gated key is emitted, so
/// nothing is reconciled and no drift is reported.
#[cfg(unix)]
#[test]
fn classify_step_reports_no_drift_when_the_classifier_emits_every_gated_key() {
    let sandbox = classify_sandbox();
    let root = sandbox.path();
    fs::write(root.join("pinned-changed-files.txt"), "unraid/labby.plg\n")
        .expect("seed changed files");

    let classifier = root.join("changed_paths.py");
    fs::copy(repo_root().join("scripts/ci/changed_paths.py"), &classifier)
        .expect("copy the in-tree classifier");

    // The classifier resolves its own diff from git when no explicit file list
    // is given; pin the list so the sandbox needs no git history. Use a file
    // the step does not also rewrite through `--write-changed-files`.
    let script = classify_step_script();
    let pinned = script.replace(
        "--event \"$EVENT_NAME\" \\",
        "--event \"$EVENT_NAME\" --changed-files pinned-changed-files.txt \\",
    );
    assert_ne!(
        pinned, script,
        "the classify step no longer invokes the classifier in the shape this test patches; \
         without the patch the classifier sees an empty path list and returns every key true, \
         which would make this test pass while checking nothing"
    );

    let run = run_classify_step(root, &pinned, &classifier);
    assert!(run.succeeded, "classify step failed:\n{}", run.log);

    let outputs = &run.outputs;
    assert!(
        outputs.lines().any(|line| line == "gate_key_drift="),
        "an in-tree classifier must produce no routing drift, got:\n{outputs}"
    );
    assert!(
        outputs.lines().any(|line| line == "unraid=true"),
        "unraid plugin changes must still enable the plugin check, got:\n{outputs}"
    );
    // The negative control: proves a real classification happened rather than
    // the classifier's empty-path-list fallback, which returns every key true.
    assert!(
        outputs.lines().any(|line| line == "web=false"),
        "an unrelated key must stay false, otherwise this test is passing on the all-true fallback, got:\n{outputs}"
    );
}

/// A gate whose key the `changes` job never forwards as a job output always
/// reads as the empty string, whatever the classifier emits. Reconciliation
/// cannot repair that, so it must fail the build rather than warn.
#[cfg(unix)]
#[test]
fn classify_step_fails_when_a_gate_has_no_matching_job_output() {
    let sandbox = classify_sandbox();
    let root = sandbox.path();
    let workflow = root.join(".github/workflows/ci.yml");
    // Add a gate on a key nothing forwards, leaving the existing gates intact.
    let patched = fs::read_to_string(&workflow)
        .expect("read sandbox ci.yml")
        .replace(
            "if: ${{ needs.changes.outputs.unraid == 'true' }}",
            "if: ${{ needs.changes.outputs.unraid == 'true' && needs.changes.outputs.undeclared_key == 'true' }}",
        );
    assert!(
        patched.contains("needs.changes.outputs.undeclared_key"),
        "the unraid gate no longer has the shape this test patches"
    );
    fs::write(&workflow, patched).expect("write patched ci.yml");

    let classifier = root.join("classifier.py");
    fs::copy(repo_root().join("scripts/ci/changed_paths.py"), &classifier)
        .expect("copy the in-tree classifier");

    let run = run_classify_step(root, &classify_step_script(), &classifier);
    assert!(
        !run.succeeded,
        "a gate with no matching job output must fail the build, got:\n{}",
        run.log
    );
    assert!(
        run.log.contains("undeclared_key"),
        "the failure must name the unforwarded key, got:\n{}",
        run.log
    );
}

/// The reconciler discovers gates by reading `ci.yml` back. If that discovery
/// silently found nothing it would reinstate the exact bug it exists to close,
/// so it must fail loudly instead.
#[cfg(unix)]
#[test]
fn classify_step_fails_when_it_cannot_enumerate_gates() {
    let sandbox = classify_sandbox();
    let root = sandbox.path();
    fs::remove_file(root.join(".github/workflows/ci.yml")).expect("remove sandbox ci.yml");
    let classifier = root.join("stale_classifier.py");
    fs::write(&classifier, STALE_CLASSIFIER).expect("write stale classifier");

    let run = run_classify_step(root, &classify_step_script(), &classifier);
    assert!(
        !run.succeeded,
        "losing track of ci.yml must fail the build rather than report no drift, got:\n{}",
        run.log
    );
    assert!(
        !run.outputs.contains("gate_key_drift="),
        "a failed enumeration must not claim there was no drift, got:\n{}",
        run.outputs
    );
}

#[test]
fn cargo_run_defaults_to_public_labby_binary() {
    let manifest = fs::read_to_string(repo_root().join("crates/labby/Cargo.toml"))
        .expect("read labby Cargo.toml");
    let manifest: toml::Value = toml::from_str(&manifest).expect("parse labby Cargo.toml");

    assert_eq!(
        manifest["package"]["default-run"].as_str(),
        Some("labby"),
        "unqualified `cargo run -p labby` must keep selecting the public CLI binary"
    );
}

#[test]
fn github_actions_are_immutable_sha_pinned() {
    let github = repo_root().join(".github");
    let mut pending = vec![github.join("workflows"), github.join("actions")];
    let mut violations = Vec::new();
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path).expect("read GitHub automation directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if !matches!(
                path.extension().and_then(|value| value.to_str()),
                Some("yml" | "yaml")
            ) {
                continue;
            }
            for (line_number, line) in fs::read_to_string(&path)
                .expect("read workflow")
                .lines()
                .enumerate()
            {
                let Some((_, target)) = line.split_once("uses:") else {
                    continue;
                };
                let target = target
                    .split('#')
                    .next()
                    .expect("uses target")
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                if target.starts_with("./") {
                    continue;
                }
                let pinned = target.rsplit_once('@').is_some_and(|(_, revision)| {
                    revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit())
                });
                if !pinned {
                    violations.push(format!("{}:{}: {target}", path.display(), line_number + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "mutable action references:\n{}",
        violations.join("\n")
    );
}

#[test]
fn draft_releases_are_surfaced_without_being_auto_published() {
    let reminder =
        fs::read_to_string(repo_root().join(".github/workflows/release-publish-reminder.yml"))
            .expect("read release publish reminder workflow");

    // The reminder/reconciler observes publication state but must never perform
    // promotion itself. Only the qualified tag workflow owns draft promotion.
    assert!(!reminder.contains("--draft=false"));
    assert!(!reminder.contains("updateRelease"));
    assert!(!reminder.contains("draft: false"));

    assert!(!reminder.contains("createRelease"));
    assert!(!reminder.contains("uploadReleaseAsset"));
    assert!(!reminder.contains("deleteRelease"));

    assert!(reminder.contains("issues: write"));
    assert!(reminder.contains("listReleases"));
    assert!(reminder.contains("schedule:"));

    // `contents: write` is load-bearing: GitHub returns draft releases only to
    // callers with push access, so a read-only token lists zero drafts and this
    // workflow degrades to a silent no-op. It shipped that way in #350 and did
    // nothing. The scope buys visibility; the assertions above are what keep it
    // from being used to publish.
    assert!(
        reminder.contains("contents: write"),
        "read-only token cannot see drafts; the reminder would silently do nothing"
    );
}

#[test]
fn release_tool_downloads_are_version_and_digest_pinned() {
    let release = fs::read_to_string(repo_root().join(".github/workflows/release.yml"))
        .expect("read release workflow");
    for target in [
        "target: x86_64-unknown-linux-gnu",
        "target: aarch64-apple-darwin",
    ] {
        assert!(release.contains(target), "release matrix missing {target}");
    }
    assert!(!release.contains("target: x86_64-pc-windows-msvc"));
    assert!(release.contains("runner: '\"macos-15\"'"));
    assert!(!release.contains("x86_64-apple-darwin"));
    assert!(!release.contains("/latest/download/"));
    assert!(!release.contains("mcp-publisher"));
    assert!(!release.contains("registry.modelcontextprotocol.io"));
    let registry = fs::read_to_string(repo_root().join(".github/workflows/mcp-registry.yml"))
        .expect("read MCP Registry workflow");
    assert!(registry.contains("mcp-registry-publish.yml@b2813662ca27ca8868752fb353d9dd568f2f97f9"));
    assert!(!registry.contains("auth-method:"));
    assert!(registry.contains("manifest-path: server.json"));
    assert!(registry.contains("MCP_PRIVATE_KEY"));
    let config = fs::read_to_string(repo_root().join("release-please-config.json"))
        .expect("read release-please config");
    assert!(!config.contains("\"skip-github-release\": true"));
    assert!(config.contains("\"draft\": true"));
    assert!(config.contains("\"force-tag-creation\": true"));

    let release_config: serde_json::Value =
        serde_saphyr::from_str(&release).expect("valid release workflow YAML");
    let expected_tags: serde_json::Value =
        serde_saphyr::from_str("['v*']").expect("tag filter YAML");
    assert_eq!(
        release_config["on"]["push"]["tags"], expected_tags,
        "release publication must be triggered by version tags"
    );
    assert!(!release.contains("types: [published]"));
    assert!(release.contains("--json isDraft --jq .isDraft"));
    assert!(release.contains("scripts/ci/upload-immutable-release-assets.sh -- \"${files[@]}\""));
    assert!(release.contains("scripts/ci/promote-release.sh"));
    let promotion = fs::read_to_string(repo_root().join("scripts/ci/promote-release.sh"))
        .expect("read release promotion helper");
    assert!(promotion.contains("tag=${RELEASE_TAG:?RELEASE_TAG is required}"));
    assert!(promotion.contains("gh release edit \"$tag\" --draft=false"));
    assert!(!release.contains("release-image-rollback.sh"));
    assert!(!release.contains("ghcr.io"));
    assert!(release.contains("LABBY_RELEASE_ASSET_DIR: ${{ github.workspace }}"));
    // npm authenticates through GitHub OIDC (trusted publishing), so no npm
    // secret may remain: a lingering token would silently re-enable token auth
    // and mask a broken trusted-publisher configuration.
    assert!(!release.contains("NODE_AUTH_TOKEN"));
    assert!(!release.contains("secrets.NPM_TOKEN"));
    let npm_identity = release
        .find("name: Validate npm publication identity")
        .expect("release must authenticate to npm before publication");
    let artifact_upload = release
        .find("name: Upload qualified assets to draft release")
        .expect("release must upload qualified assets to the draft release");
    // `npm whoami` cannot survive trusted publishing: with no token there is no
    // identity to query, so it would fail on a working configuration.
    assert!(!release.contains("npm whoami >/dev/null"));
    assert!(release.contains("run: scripts/ci/check-oidc-publisher.sh"));
    // `npm dist-tag` only speaks OIDC from npm 11.21.0, and Node 24 bundles
    // 11.19.1, so the pin is what keeps promotion off token auth.
    assert!(release.contains("npm install -g npm@"));
    assert!(npm_identity < artifact_upload);
}

#[test]
fn microsandbox_workflow_executable_inputs_route_to_docs_check() {
    for path in [
        "plugins/labby/.apm/skills/implement-in-microsandbox/scripts/verify_handoff.py",
        "plugins/labby/.apm/skills/implement-in-microsandbox/tests/test_verify_handoff.py",
        "plugins/labby/.apm/skills/implement-in-microsandbox/references/ubuntu-arm64.packages.lock",
        "plugins/labby/.apm/skills/implement-in-microsandbox/agents/openai.yaml",
    ] {
        let out = classify("pull_request", &[path]);
        assert_eq!(out["docs_check"], "true", "{path}");
    }
}
