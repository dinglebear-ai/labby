#![allow(
    clippy::bool_assert_comparison,
    clippy::err_expect,
    clippy::field_reassign_with_default,
    clippy::float_cmp,
    clippy::len_zero,
    clippy::manual_string_new,
    clippy::needless_raw_string_hashes,
    clippy::single_char_pattern,
    clippy::unnested_or_patterns
)]
use std::fs;
use std::path::{Path, PathBuf};

fn lab_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Dispatch files allowed to reference `crate::mcp`, by `src`-relative path.
///
/// The upstream proxy pool (formerly `dispatch/upstream/**`) moved to the
/// standalone `labby-gateway` crate, so the previously-allowlisted
/// `prompts_list.rs` / `resources_read.rs` fixtures no longer live under
/// `crate::dispatch` here — the list is empty. In-process peer construction
/// lives exclusively in `crate::mcp::in_process_peer` and is injected into the
/// pool via the `InProcessConnector` IoC seam, so the boundary stays clean.
const ALLOWED_MCP_IMPORTS: &[&str] = &[];

#[test]
fn dispatch_layer_does_not_import_mcp_surface_modules() {
    let dispatch = lab_src().join("dispatch");
    let mut files = Vec::new();
    rust_files(&dispatch, &mut files);

    let offenders: Vec<_> = files
        .into_iter()
        .filter_map(|path| {
            let rel = path
                .strip_prefix(lab_src())
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if ALLOWED_MCP_IMPORTS.contains(&rel.as_str()) {
                return None;
            }
            let content = fs::read_to_string(&path).expect("read source");
            let has_import = content
                .lines()
                .map(str::trim)
                .any(|line| line.starts_with("use crate::mcp") || line.contains(" crate::mcp::"));
            has_import.then_some(rel)
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "dispatch must not import the MCP surface; offenders: {offenders:?}"
    );
}

#[test]
fn cli_layer_does_not_import_sibling_surface_modules() {
    let cli = lab_src().join("cli");
    let mut files = Vec::new();
    rust_files(&cli, &mut files);

    let offenders: Vec<_> = files
        .into_iter()
        .filter_map(|path| {
            // `serve.rs` is the process composition root: it intentionally
            // assembles the HTTP and MCP transports. Other human CLI shims
            // must remain independent of sibling adapters.
            if path.file_name().and_then(|name| name.to_str()) == Some("serve.rs") {
                return None;
            }
            let content = fs::read_to_string(&path).expect("read source");
            let has_import = content.lines().map(str::trim).any(|line| {
                line.starts_with("use crate::mcp")
                    || line.starts_with("use crate::api")
                    || line.contains("crate::mcp::")
                    || line.contains("crate::api::")
            });
            has_import.then_some(path.strip_prefix(lab_src()).unwrap().display().to_string())
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "CLI must not import sibling API/MCP surfaces; offenders: {offenders:?}"
    );
}

fn lab_gateway_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("labby-gateway")
        .join("src")
}

fn manifest_declares_dependency(manifest: &str, name: &str) -> bool {
    manifest.lines().map(str::trim_start).any(|line| {
        line.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('='))
    })
}

/// The standalone gateway runtime crate must stay free of product-surface
/// adapter dependencies (axum/clap/utoipa) and must not depend on Labby itself.
/// A manifest gate is cheaper and more robust than scanning sources for use
/// statements.
#[test]
fn lab_gateway_manifest_does_not_depend_on_product_surfaces() {
    let manifest = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("labby-gateway")
            .join("Cargo.toml"),
    )
    .expect("read labby-gateway manifest");
    for banned in ["axum", "clap", "utoipa", "rquickjs", "wasmtime", "labby"] {
        assert!(
            !manifest_declares_dependency(&manifest, banned),
            "labby-gateway runtime crate must not depend on {banned}"
        );
    }
}

#[test]
fn extracted_crates_do_not_depend_on_product_surfaces() {
    let crate_manifests: &[(&str, &[&str])] = &[
        // It may hold no surface and not the gateway either: whoever builds
        // on accounts should not rebuild when the gateway changes.
        (
            "labby-access",
            &[
                "axum",
                "clap",
                "rmcp",
                "utoipa",
                "labby",
                "labby-gateway",
                "labby-codemode",
            ],
        ),
        // Everything that serves or calls Labby builds on it.
        (
            "labby-core",
            &[
                "axum",
                "rmcp",
                "utoipa",
                "labby",
                "labby-codemode",
                "labby-web",
            ],
        ),
        // Signing in must work for whoever calls a Labby, without the gateway.
        (
            "labby-sign-in",
            &[
                "clap",
                "utoipa",
                "labby",
                "labby-gateway",
                "labby-codemode",
                "labby-web",
            ],
        ),
        (
            "labby-output",
            &[
                "axum",
                "rmcp",
                "utoipa",
                "labby",
                "labby-access",
                "labby-auth",
                "labby-gateway",
                "labby-runtime",
            ],
        ),
        ("labby-codemode", &["axum", "clap", "rmcp", "utoipa"]),
        (
            "labby-runtime",
            &["axum", "clap", "rmcp", "utoipa", "rquickjs", "wasmtime"],
        ),
        (
            "labby-web",
            &["axum", "clap", "rmcp", "utoipa", "rquickjs", "wasmtime"],
        ),
    ];

    for (crate_name, banned_deps) in crate_manifests {
        let manifest = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join(*crate_name)
                .join("Cargo.toml"),
        )
        .expect("read extracted crate manifest");

        for banned in *banned_deps {
            assert!(
                !manifest_declares_dependency(&manifest, banned),
                "{crate_name} must not depend on product-surface crate {banned}"
            );
        }
    }
}

/// Whether a manifest section turns on `name`'s `testkit`: as `name/testkit` in
/// a feature list, or in the `features` of a dependency on `name`.
fn enables_testkit(section: &toml::Value, name: &str) -> bool {
    match section {
        toml::Value::String(feature) => {
            *feature == format!("{name}/testkit") || *feature == format!("{name}?/testkit")
        }
        toml::Value::Array(items) => items.iter().any(|item| enables_testkit(item, name)),
        toml::Value::Table(table) => table.iter().any(|(key, value)| {
            let lists_testkit = value
                .get("features")
                .and_then(toml::Value::as_array)
                .is_some_and(|features| features.iter().any(|f| f.as_str() == Some("testkit")));
            (key == name && lists_testkit) || enables_testkit(value, name)
        }),
        _ => false,
    }
}

/// `labby-access/testkit` can run SQL in the store and skip the evidence that a
/// migration needs, `labby-core/testkit` can replace the home folder, and
/// `labby-sign-in/testkit` can plant a session, so only test builds may turn
/// them on.
#[test]
fn only_dev_dependencies_enable_testkits() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for name in ["labby-access", "labby-core", "labby-sign-in"] {
        let mut dev_uses = 0;
        for entry in fs::read_dir(&crates).expect("read crates") {
            let path = entry.expect("dir entry").path().join("Cargo.toml");
            let Ok(manifest) = fs::read_to_string(&path) else {
                continue;
            };
            let manifest: toml::Table = toml::from_str(&manifest).expect("parse manifest");
            for (section, value) in &manifest {
                let enables = enables_testkit(value, name);
                if !enables {
                    continue;
                }
                assert_eq!(
                    section,
                    "dev-dependencies",
                    "{} enables {name}/testkit outside tests",
                    path.display()
                );
                dev_uses += 1;
            }
        }
        assert!(
            dev_uses > 0,
            "the scan no longer finds a use of {name}/testkit"
        );
    }
}

/// `labby-gateway` receives its registry/service composition by injection through
/// the `InProcessServiceRegistry` trait; it must never reach for Labby's default
/// registry builder.
#[test]
fn lab_gateway_does_not_call_labby_default_registry() {
    let mut files = Vec::new();
    rust_files(&lab_gateway_src(), &mut files);
    let offenders: Vec<_> = files
        .into_iter()
        .filter(|path| {
            fs::read_to_string(path)
                .expect("read labby-gateway source")
                .contains("build_default_registry")
        })
        .map(|path| path.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "labby-gateway must not call build_default_registry: {offenders:?}"
    );
}
