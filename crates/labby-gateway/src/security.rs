//! Shared security preflight guards used by the gateway runtime.
//!
//! Owned here (not in `labby-runtime`) because both modules are gateway-only:
//! neither `labby-auth` nor `labby-codemode` ever call into them.

pub mod guided_cli;
pub mod guided_openapi;
pub(crate) mod guided_stdio;
pub mod spawn_guard;
pub mod ssrf;
pub mod stdio_secret_env;

fn guided_directory(name: &str) -> std::io::Result<std::path::PathBuf> {
    let path = labby_runtime::lab_home().join(name);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(&path)?;
    path.canonicalize()
}
