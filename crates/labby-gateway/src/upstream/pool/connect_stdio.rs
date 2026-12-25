//! Connection establishment for stdio (child-process) upstreams.
//!
//! `connect_stdio_upstream` spawns a child process and arms the process-group
//! guard. In-process peer construction is owned by `crate::mcp::in_process_peer`
//! (the `InProcessConnector` IoC seam) — this module no longer imports from
//! `crate::mcp` (A-M6 fix).

use anyhow::Context as _;
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamLifecycle};
use labby_runtime::redact::redact_secret_like_segments;
use rmcp::ClientHandler;
use rmcp::service::ClientServiceExt;
use rmcp::transport::TransportAdapterIdentity;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

use super::super::auth::{required_bearer_token, required_bearer_token_from_path};
use super::super::types::{UpstreamRuntimeMetadata, UpstreamRuntimeOwner};
use super::catalog_pagination;
use super::connect::{
    OrderedRelayNotificationTransport, RelayNotificationInterceptor, runtime_origin_label,
};
use super::helpers::STDIO_DISCOVERY_TIMEOUT;
use super::legacy_client::VersionedClientHandler;
use super::lifecycle_compat::{
    LifecycleAttempt, LifecycleTransport, compatibility_retry, explain_failed_fallback,
    handshake_method_not_found, legacy_protocol_version, log_fallback,
};
use super::stdio_stderr::{
    StdioConnectError, StdioDiagnostics, forward_upstream_stderr, upstream_stderr_log_level,
};
use super::tools::MAX_UPSTREAM_TOOLS;
use super::{UpstreamClientService, UpstreamConnection};

static LEGACY_STDIO_LIFECYCLE: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
static SANDBOX_INSTANCE: AtomicU64 = AtomicU64::new(0);

/// Parent environment names forwarded to every stdio child.
pub(crate) const STDIO_ENV_ALLOWLIST: &[&str] = &[
    "LABBY_STDIO_SANDBOX_BACKEND",
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TERM",
    "TZ",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "PATHEXT",
    "COMSPEC",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
];

fn allowed_stdio_parent_environment(
    parent: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    parent
        .into_iter()
        .filter(|(name, _)| {
            STDIO_ENV_ALLOWLIST
                .iter()
                .any(|allowed| name == std::ffi::OsStr::new(allowed))
        })
        .collect()
}

pub(super) fn stdio_lifecycle_key(name: &str, command: &str, args: &[String]) -> String {
    format!("{name}\u{0}{command}\u{0}{}", args.join("\u{0}"))
}

pub(super) fn prefers_legacy_stdio_lifecycle(key: &str) -> bool {
    LEGACY_STDIO_LIFECYCLE
        .get_or_init(|| RwLock::new(HashSet::new()))
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(key)
}

fn remember_legacy_stdio_lifecycle(key: String) {
    LEGACY_STDIO_LIFECYCLE
        .get_or_init(|| RwLock::new(HashSet::new()))
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key);
}

/// Probe with `server/discover` again next time: the server does not know
/// `initialize`, for example after an in-place upgrade.
fn forget_legacy_stdio_lifecycle(key: &str) {
    LEGACY_STDIO_LIFECYCLE
        .get_or_init(|| RwLock::new(HashSet::new()))
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(key);
}

/// Connect to a stdio upstream MCP server (child process).
///
/// ## Security invariants
///
/// - **`env_clear` + allowlist (S1):** the child process is started with a
///   scrubbed environment (`cmd.env_clear()`). Only vars in `STDIO_ENV_ALLOWLIST`
///   (runtime essentials: PATH, HOME, TZ, SSL roots, …) are forwarded; the
///   upstream's declared `env` map, the optional bearer-token var, and the
///   `secret_env` values (resolved from the credential file) are then layered
///   on top. Only variable names are logged. `LABBY_*` secrets and every other ambient labby env var are
///   excluded.
///
/// - **Spawn-guard allowlist (S6 — accepted residual):** `validate_stdio_command`
///   in `spawn_guard.rs` checks that the command basename is in
///   `ALLOWED_RUNTIME_HINTS`. The check is **basename-only** — a path like
///   `/tmp/x/node` passes because `Path::file_name()` extracts `node`. This is
///   an accepted residual: the trust boundary is admin-write access to the gateway
///   config file or authenticated `gateway.add` / `gateway.update` calls. The
///   allowlist is applied at config-write time, not here.
pub(super) async fn connect_stdio_upstream<H: ClientHandler + Clone>(
    command: &str,
    args: &[String],
    config: &UpstreamConfig,
    runtime_origin: Option<&str>,
    runtime_owner: Option<&UpstreamRuntimeOwner>,
    handler: H,
    notification_interceptor: Option<RelayNotificationInterceptor>,
) -> anyhow::Result<(UpstreamConnection<H>, Vec<rmcp::model::Tool>)> {
    connect_stdio_upstream_with_dotenv(
        command,
        args,
        config,
        None,
        runtime_origin,
        runtime_owner,
        handler,
        notification_interceptor,
    )
    .await
}

/// [`connect_stdio_upstream`] with an explicit credential file; `None` selects
/// the installation `.env`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn connect_stdio_upstream_with_dotenv<H: ClientHandler + Clone>(
    command: &str,
    args: &[String],
    config: &UpstreamConfig,
    dotenv_path: Option<&std::path::Path>,
    runtime_origin: Option<&str>,
    runtime_owner: Option<&UpstreamRuntimeOwner>,
    handler: H,
    notification_interceptor: Option<RelayNotificationInterceptor>,
) -> anyhow::Result<(UpstreamConnection<H>, Vec<rmcp::model::Tool>)> {
    let guided = crate::security::guided_stdio::GuidedStdio::from_command(command);
    // Managed launches must re-check loaded configuration before resolving
    // credentials or constructing the spawn. The selector is never executed.
    let (program, env, lifecycle) = if let Some(adapter) = guided {
        (
            adapter.prepare(config, args)?.into_os_string(),
            Vec::new(),
            UpstreamLifecycle::Initialize,
        )
    } else {
        (
            OsString::from(command),
            stdio_environment(config, dotenv_path)?,
            config.lifecycle.unwrap_or_default(),
        )
    };
    let command_spec = StdioCommandSpec {
        program,
        args: args.iter().map(OsString::from).collect(),
        cwd: None,
        env,
        inherit_env: Vec::new(),
        display: command.to_string(),
        name: config.name.clone(),
        runtime_origin: runtime_origin_label(runtime_origin, runtime_owner),
        runtime_owner: runtime_owner.cloned(),
        lifecycle,
    };
    connect_stdio_command(
        command_spec,
        handler,
        guided.is_none(),
        notification_interceptor,
    )
    .await
}

fn stdio_environment(
    config: &UpstreamConfig,
    dotenv_path: Option<&std::path::Path>,
) -> Result<Vec<(OsString, OsString)>, labby_runtime::error::ToolError> {
    let mut env = config
        .env
        .iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect::<Vec<_>>();
    if let Some(ref env_name) = config.bearer_token_env {
        let token = dotenv_path.map_or_else(
            || required_bearer_token(env_name),
            |path| required_bearer_token_from_path(env_name, Some(path)),
        )?;
        env.push((OsString::from(env_name), OsString::from(token)));
    }
    // Secret values come last; config validation keeps their names disjoint
    // from `env` and `bearer_token_env`.
    env.extend(super::stdio_secret_env::secret_environment(
        config,
        dotenv_path,
    )?);
    Ok(env)
}

pub(crate) async fn connect_direct_stdio<H: ClientHandler + Clone>(
    command: crate::upstream::direct_stdio::DirectStdioCommand,
    handler: H,
) -> anyhow::Result<(UpstreamConnection<H>, Vec<rmcp::model::Tool>)> {
    let spec = StdioCommandSpec {
        program: command.program,
        args: command.args,
        cwd: Some(command.cwd),
        env: command.env,
        inherit_env: command.inherit_env,
        name: "direct-stdio".to_string(),
        display: command.display,
        runtime_origin: Some("proxy:local-cli".to_string()),
        runtime_owner: None,
        lifecycle: UpstreamLifecycle::Auto,
    };
    connect_stdio_command(spec, handler, false, None).await
}

#[derive(Clone)]
struct StdioCommandSpec {
    program: OsString,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
    inherit_env: Vec<OsString>,
    display: String,
    name: String,
    runtime_origin: Option<String>,
    runtime_owner: Option<UpstreamRuntimeOwner>,
    lifecycle: UpstreamLifecycle,
}

async fn connect_stdio_command<H: ClientHandler + Clone>(
    command: StdioCommandSpec,
    handler: H,
    allow_cache_repair: bool,
    notification_interceptor: Option<RelayNotificationInterceptor>,
) -> anyhow::Result<(UpstreamConnection<H>, Vec<rmcp::model::Tool>)> {
    let command = if std::env::var_os("LABBY_STDIO_SANDBOX_REQUIRED").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        sandboxed_stdio_command(command, std::env::current_exe()?)?
    } else {
        command
    };
    // Cross-process spawn lock: stdio servers launched via `npx -y`/`uvx` install
    // into a shared package cache on first cold spawn; two processes installing
    // the same package at once corrupt it. Hold an advisory file lock (keyed on
    // the command + args) for the whole connect — spawn, handshake, list_tools,
    // and a possible targeted cache repair/retry.
    let lock_command = command.program.to_string_lossy();
    let lock_args = command
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut spawn_lock = super::spawn_lock::open(&lock_command, &lock_args);
    let _spawn_guard = super::spawn_lock::acquire(spawn_lock.as_mut()).await;

    let lifecycle_key = stdio_lifecycle_key(&command.name, lock_command.as_ref(), &lock_args);
    let initial_attempt = if command.lifecycle == UpstreamLifecycle::Initialize
        || prefers_legacy_stdio_lifecycle(&lifecycle_key)
    {
        LifecycleAttempt::LegacyInitialize
    } else {
        LifecycleAttempt::Modern
    };

    match connect_stdio_upstream_once(
        &command,
        handler.clone(),
        initial_attempt,
        notification_interceptor.clone(),
    )
    .await
    {
        Ok(ok) => Ok(ok),
        Err(first_error) => {
            // Classify the MCP failure alone. The child's stderr is its own log
            // output, so it must not reach `compatibility_retry`; a server that
            // merely logs "Method not found" is not rejecting `server/discover`.
            // A child that exited before answering proved nothing about its
            // lifecycle; only a live peer's rejection justifies a respawn.
            if initial_attempt == LifecycleAttempt::Modern
                && !first_error.child_exited()
                && let Some(attempt) =
                    compatibility_retry(first_error.protocol_error(), LifecycleTransport::Stdio)
            {
                remember_legacy_stdio_lifecycle(lifecycle_key.clone());
                log_fallback(
                    &command.name,
                    "stdio",
                    attempt,
                    &anyhow::anyhow!(first_error.diagnostics_with_error()),
                );
                return connect_stdio_upstream_once(
                    &command,
                    handler,
                    attempt,
                    notification_interceptor.clone(),
                )
                .await
                .map_err(|error| {
                    if handshake_method_not_found(error.protocol_error()) {
                        forget_legacy_stdio_lifecycle(&lifecycle_key);
                    }
                    error.map_error(explain_failed_fallback).into_anyhow()
                });
            }
            if initial_attempt == LifecycleAttempt::LegacyInitialize
                && handshake_method_not_found(first_error.protocol_error())
            {
                forget_legacy_stdio_lifecycle(&lifecycle_key);
            }
            let diagnostics = first_error.diagnostics_with_error();
            if !allow_cache_repair {
                return Err(first_error.into_anyhow());
            }
            let repair = super::cache_repair::maybe_repair(&lock_command, &diagnostics).await;
            match &repair {
                super::cache_repair::CacheRepairOutcome::Repaired { summary } => {
                    tracing::warn!(
                        surface = "dispatch",
                        service = "upstream.pool",
                        upstream = %command.name,
                        command = %command.display,
                        action = "upstream.cache_repair",
                        repair = %summary,
                        "stdio package-runner cache repaired after startup failure; retrying once"
                    );
                }
                super::cache_repair::CacheRepairOutcome::Failed { summary } => {
                    tracing::warn!(
                        surface = "dispatch",
                        service = "upstream.pool",
                        upstream = %command.name,
                        command = %command.display,
                        action = "upstream.cache_repair",
                        repair = %summary,
                        "stdio package-runner cache repair failed; returning original startup error"
                    );
                    return Err(first_error.into_anyhow());
                }
                _ => return Err(first_error.into_anyhow()),
            }

            match connect_stdio_upstream_once(
                &command,
                handler,
                initial_attempt,
                notification_interceptor,
            )
            .await
            {
                Ok(ok) => Ok(ok),
                Err(retry_error) => Err(anyhow::anyhow!(
                    "stdio upstream failed after package-runner cache repair retry: {}",
                    retry_error.diagnostics_with_error()
                )),
            }
        }
    }
}

// Only SSH local file options need grants; never stat its remote command.
// OpenSSH also accepts local options after the destination and bundled flags.
fn sandbox_argument_paths(program: &std::ffi::OsStr, args: &[OsString]) -> Vec<PathBuf> {
    if std::path::Path::new(program).file_name() != Some(std::ffi::OsStr::new("ssh")) {
        return args
            .iter()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect();
    }
    let mut paths = Vec::new();
    let mut index = 0;
    let mut destination_seen = false;
    while let Some(argument) = args.get(index) {
        let Some(option) = argument.to_str() else {
            break;
        };
        if option == "--" {
            break;
        }
        if !option.starts_with('-') || option == "-" {
            if destination_seen {
                break;
            }
            destination_seen = true;
            index += 1;
            continue;
        }
        for (offset, flag) in option.bytes().enumerate().skip(1) {
            if !b"BbcDEeFIiJLlmOopPQRSWw".contains(&flag) {
                continue;
            }
            let value = if offset + 1 == option.len() {
                index += 1;
                let Some(value) = args.get(index) else { break };
                value.clone()
            } else {
                let Some(value) = option.get(offset + 1..) else {
                    break;
                };
                OsString::from(value)
            };
            if flag == b'o' {
                let value = value.to_string_lossy();
                if let Some((key, value)) = value
                    .split_once('=')
                    .or_else(|| value.split_once(char::is_whitespace))
                    && [
                        "UserKnownHostsFile",
                        "GlobalKnownHostsFile",
                        "IdentityFile",
                        "CertificateFile",
                        "RevokedHostKeys",
                    ]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                {
                    paths.extend(value.split_whitespace().map(PathBuf::from));
                }
            } else if b"FEIi".contains(&flag) {
                paths.push(PathBuf::from(value));
            }
            break;
        }
        index += 1;
    }
    paths
        .into_iter()
        .filter(|path| path.is_absolute())
        .collect()
}

fn sandboxed_stdio_command(
    command: StdioCommandSpec,
    sandbox_binary: PathBuf,
) -> anyhow::Result<StdioCommandSpec> {
    let protected = protected_sandbox_roots();
    sandboxed_stdio_command_against(command, sandbox_binary, &protected)
}

fn sandboxed_stdio_command_against<P>(
    command: StdioCommandSpec,
    sandbox_binary: PathBuf,
    protected_roots: impl IntoIterator<Item = P> + Clone,
) -> anyhow::Result<StdioCommandSpec>
where
    P: AsRef<std::path::Path>,
{
    let mut args = vec![OsString::from("__stdio-sandbox")];
    for path in ["/bin", "/usr", "/lib", "/lib64", "/etc"] {
        if std::path::Path::new(path).exists() {
            args.extend([OsString::from("--read-only"), OsString::from(path)]);
        }
    }
    let path = "/dev/null";
    if std::path::Path::new(path).exists() {
        args.extend([OsString::from("--read-write"), OsString::from(path)]);
    }
    let program_path = std::path::Path::new(&command.program);
    if program_path.is_absolute() {
        ensure_not_protected_sandbox_path_against(program_path, protected_roots.clone())?;
    }
    let resolved_program = resolve_stdio_program(&command.program)?;
    ensure_not_protected_sandbox_path_against(&resolved_program, protected_roots.clone())?;
    args.extend([
        OsString::from("--read-only"),
        resolved_program.as_os_str().to_owned(),
    ]);
    for path in sandbox_argument_paths(&command.program, &command.args) {
        if path.is_absolute() {
            ensure_not_protected_sandbox_path_against(&path, protected_roots.clone())?;
            anyhow::ensure!(
                path.exists(),
                "sandbox argument path {} does not exist",
                path.display()
            );
            let canonical = std::fs::canonicalize(&path)?;
            ensure_not_protected_sandbox_path_against(&canonical, protected_roots.clone())?;
            args.extend([OsString::from("--read-only"), canonical.into_os_string()]);
        }
    }
    let private_tmp = std::env::temp_dir()
        .join("labby-upstreams")
        .join(std::process::id().to_string())
        .join(format!(
            "{}-{:016x}",
            command
                .name
                .chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
                .take(40)
                .collect::<String>(),
            xxhash_rust::xxh3::xxh3_64(command.name.as_bytes())
                ^ SANDBOX_INSTANCE.fetch_add(1, Ordering::Relaxed)
        ));
    std::fs::create_dir_all(&private_tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&private_tmp, std::fs::Permissions::from_mode(0o700))?;
    }
    args.extend([
        OsString::from("--read-write"),
        private_tmp.as_os_str().to_owned(),
    ]);
    if let Some(cwd) = &command.cwd {
        anyhow::ensure!(
            cwd.is_absolute(),
            "sandbox cwd {} must be absolute",
            cwd.display()
        );
        ensure_not_protected_sandbox_path_against(cwd, protected_roots.clone())?;
        anyhow::ensure!(cwd.exists(), "sandbox cwd {} does not exist", cwd.display());
        let cwd = std::fs::canonicalize(cwd)?;
        ensure_not_protected_sandbox_path_against(&cwd, protected_roots.clone())?;
        args.extend([OsString::from("--read-only"), cwd.into_os_string()]);
    }
    for (name, value) in &command.env {
        if name == "UPSTREAM_STATE_DIR" {
            let path = std::path::Path::new(value);
            anyhow::ensure!(
                path.is_absolute(),
                "sandbox state path {} must be absolute",
                std::path::Path::new(name).display()
            );
            anyhow::ensure!(
                path.exists(),
                "sandbox state path {} does not exist",
                path.display()
            );
            ensure_not_protected_sandbox_path_against(path, protected_roots.clone())?;
            anyhow::ensure!(
                path.is_dir(),
                "sandbox state path {} is not a directory",
                path.display()
            );
            let canonical = std::fs::canonicalize(path)?;
            ensure_not_protected_sandbox_path_against(&canonical, protected_roots.clone())?;
            args.extend([OsString::from("--read-write"), canonical.into_os_string()]);
        } else if name == "UPSTREAM_READ_ONLY_PATHS" {
            for path in std::env::split_paths(value) {
                anyhow::ensure!(
                    path.is_absolute(),
                    "sandbox read path {} must be absolute",
                    path.display()
                );
                let path = std::fs::canonicalize(&path)?;
                ensure_not_protected_sandbox_path_against(&path, protected_roots.clone())?;
                args.extend([OsString::from("--read-only"), path.into_os_string()]);
            }
        }
    }
    let mut env = command.env;
    env.retain(|(name, _)| name != "TMPDIR" && name != "TMP" && name != "TEMP");
    env.push((OsString::from("TMPDIR"), private_tmp.as_os_str().to_owned()));
    args.push(OsString::from("--"));
    args.push(command.program.clone());
    args.extend(command.args.iter().cloned());
    Ok(StdioCommandSpec {
        program: sandbox_binary.into_os_string(),
        args,
        cwd: command.cwd,
        env,
        inherit_env: command.inherit_env,
        display: command.display,
        name: command.name,
        runtime_origin: command.runtime_origin,
        runtime_owner: command.runtime_owner,
        lifecycle: command.lifecycle,
    })
}

fn resolve_stdio_program(program: &std::ffi::OsStr) -> anyhow::Result<PathBuf> {
    let path = std::path::Path::new(program);
    if path.components().count() > 1 {
        return std::fs::canonicalize(path)
            .with_context(|| format!("resolve sandboxed stdio executable {}", path.display()));
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    for directory in std::env::split_paths(&search) {
        let candidate = directory.join(path);
        if candidate.is_file() {
            return std::fs::canonicalize(&candidate).with_context(|| {
                format!("resolve sandboxed stdio executable {}", candidate.display())
            });
        }
    }
    anyhow::bail!(
        "sandboxed stdio executable {} was not found on PATH",
        std::path::Path::new(program).display()
    )
}

fn ensure_not_protected_sandbox_path(path: &std::path::Path) -> anyhow::Result<()> {
    ensure_not_protected_sandbox_path_against(path, protected_sandbox_roots())
}

fn protected_sandbox_roots() -> Vec<PathBuf> {
    [std::env::var_os("LABBY_HOME"), std::env::var_os("HOME")]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        // Windows commonly has USERPROFILE but no HOME. Protect its native
        // user directory as well as any explicitly configured Unix-style HOME.
        .chain(dirs::home_dir())
        .collect()
}

fn ensure_not_protected_sandbox_path_against<P>(
    path: &std::path::Path,
    protected_roots: impl IntoIterator<Item = P>,
) -> anyhow::Result<()>
where
    P: AsRef<std::path::Path>,
{
    for protected in protected_roots {
        let protected = protected.as_ref();
        reject_protected_overlap(path, protected)?;
        if let Ok(canonical_protected) = std::fs::canonicalize(protected)
            && canonical_protected != protected
        {
            reject_protected_overlap(path, &canonical_protected)?;
        }
    }
    Ok(())
}

fn reject_protected_overlap(
    path: &std::path::Path,
    protected: &std::path::Path,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        path != protected && !protected.starts_with(path) && !path.starts_with(protected),
        "sandbox read path {} would expose protected Labby/user home {}",
        path.display(),
        protected.display()
    );
    for sensitive in [
        ".ssh",
        ".aws",
        ".gnupg",
        ".config",
        ".labby",
        ".codex",
        ".claude",
        ".gemini",
        ".bashrc",
        ".zshrc",
        ".profile",
        ".npmrc",
        ".gitconfig",
    ] {
        let sensitive = protected.join(sensitive);
        anyhow::ensure!(
            !path.starts_with(&sensitive) && !sensitive.starts_with(path),
            "sandbox read path {} overlaps credential path {}",
            path.display(),
            sensitive.display()
        );
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum StdioLifecycleError {
    // Keep the original SDK error visible to source-chain downcasts while
    // avoiding a large inline error in the caller's negotiation future.
    #[error("stdio MCP lifecycle negotiation failed: {0}")]
    Protocol(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("stdio MCP lifecycle negotiation task failed")]
    Task(#[source] tokio::task::JoinError),
}

/// Poll SDK negotiation independently of the API/dispatch serving call stack.
/// Dropping the caller aborts this owned task; the caller retains the process
/// tree guard until a fully negotiated connection takes ownership of it.
async fn run_stdio_negotiation<T: Send + 'static>(
    negotiation: impl Future<Output = Result<T, rmcp::service::ClientInitializeError>> + Send + 'static,
) -> Result<T, StdioLifecycleError> {
    use tracing::Instrument as _;
    use tracing::instrument::WithSubscriber as _;

    let task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
        Box::pin(negotiation)
            .in_current_span()
            .with_current_subscriber(),
    ));
    task.await
        .map_err(StdioLifecycleError::Task)?
        .map_err(|error| StdioLifecycleError::Protocol(Box::new(error)))
}

async fn connect_stdio_upstream_once<H: ClientHandler>(
    command: &StdioCommandSpec,
    handler: H,
    lifecycle: LifecycleAttempt,
    notification_interceptor: Option<RelayNotificationInterceptor>,
) -> Result<(UpstreamConnection<H>, Vec<rmcp::model::Tool>), StdioConnectError> {
    use process_wrap::tokio::CommandWrap;
    #[cfg(unix)]
    use process_wrap::tokio::ProcessGroup;
    use tokio::process::Command;

    use super::stdio_transport::DiagnosticChildTransport;

    // SECURITY (S1): never inherit labby's full environment — it holds
    // LABBY_OAUTH_ENCRYPTION_KEY and every upstream credential. Start from a
    // scrubbed allowlist of runtime essentials (so npx/uvx/docker/etc. can still
    // find binaries, caches, and TLS roots), then layer the upstream's declared
    // env (and bearer token, below) on top.
    let mut cmd = Command::new(&command.program);
    cmd.args(&command.args);
    if let Some(cwd) = &command.cwd {
        cmd.current_dir(cwd);
    }
    cmd.env_clear();
    cmd.envs(allowed_stdio_parent_environment(std::env::vars_os()));
    for key in &command.inherit_env {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.envs(command.env.iter().cloned());

    let program = command.program.to_string_lossy().into_owned();
    let cwd = command.cwd.as_ref().map(|path| path.display().to_string());
    let env_keys = command
        .env
        .iter()
        .map(|(key, _)| key.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let inherit_env = command
        .inherit_env
        .iter()
        .map(|key| key.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    tracing::info!(
        surface = "dispatch",
        service = "upstream.pool",
        action = "upstream.spawn.requested",
        upstream = %command.name,
        transport = "stdio",
        program = %program,
        arg_count = command.args.len(),
        cwd = ?cwd,
        env_keys = ?env_keys,
        inherit_env = ?inherit_env,
        runtime_origin = ?command.runtime_origin,
        lifecycle = ?command.lifecycle,
        "stdio upstream spawn requested"
    );

    // A stdio MCP server logs to stderr (stdout is the JSON-RPC channel), so the
    // child's stderr is the ONLY place its server-side diagnostics go. Capture
    // it by default and forward into the gateway log at the level resolved from
    // `LABBY_GW_UPSTREAM_STDERR` (default DEBUG; `off` discards).
    let stderr_level = upstream_stderr_log_level();
    let stderr_capture = StdioDiagnostics::default();
    let wrapped = CommandWrap::from(cmd);
    #[cfg(unix)]
    let mut wrapped = wrapped;
    #[cfg(unix)]
    wrapped.wrap(ProcessGroup::leader());
    let (process, child_stderr) =
        DiagnosticChildTransport::spawn(wrapped, command.name.clone(), stderr_capture.clone())
            .map_err(StdioConnectError::without_diagnostics)?;

    // INVARIANT: a piped child stderr MUST be drained continuously. A chatty
    // upstream (e.g. axon at INFO) fills the ~64 KB pipe buffer and then blocks
    // on its next stderr write, hanging the upstream. The drain task reads to
    // EOF so failures are recoverable from the gateway log instead of lost.
    forward_upstream_stderr(
        child_stderr,
        command.name.clone(),
        stderr_level,
        stderr_capture.clone(),
    );

    let pid = process.id();
    let generation = process.generation();
    let child_exit = process.exit_observer();
    tracing::info!(
        surface = "dispatch",
        service = "upstream.pool",
        upstream = %command.name,
        transport = "stdio",
        action = "upstream.spawn.started",
        program = %program,
        arg_count = command.args.len(),
        pid = ?pid,
        generation,
        "stdio upstream child started"
    );
    tracing::info!(
        surface = "dispatch",
        service = "upstream.pool",
        upstream = %command.name,
        transport = "stdio",
        action = "upstream.connect.start",
        program = %program,
        arg_count = command.args.len(),
        pid = ?pid,
        generation,
        "upstream connect start",
    );

    // INVARIANT: arm the process-tree guard immediately after spawn. If any
    // subsequent `?` propagates (serve fails, bounded tools/list fails, the outer
    // future is dropped on timeout), `Drop` on this guard reaps grandchildren
    // (npx → node, sh -c → python) that rmcp's per-PID TokioChildProcess Drop
    // would otherwise miss.
    //
    // Unix: `ProcessGroup::leader()` made the child its own group leader
    //   (pgid == pid). The guard SIGTERMs+SIGKILLs the group via `killpg`.
    //
    // Windows: `JobObjectGuard::arm` creates a Job Object, assigns the child
    //   (and therefore all its future descendants) to it, and sets
    //   JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE. Closing the handle (on Drop or in
    //   shutdown) lets the OS terminate the whole tree.
    #[cfg(unix)]
    let pg_guard = pid.map(super::super::process_guard::ProcessGroupGuard::arm);
    #[cfg(windows)]
    let job_guard = pid.map(super::super::process_guard::JobObjectGuard::arm);

    let process = OrderedRelayNotificationTransport::new(process, notification_interceptor);
    // Construct the SDK future inside each owned async task below; constructing
    // it before the task boundary would retain its serving-stack temporaries.
    let service = match lifecycle {
        LifecycleAttempt::Modern => {
            let service = match run_stdio_negotiation(async move {
                handler
                    .serve_with_lifecycle::<_, _, TransportAdapterIdentity>(
                        process,
                        lifecycle.mode(),
                    )
                    .await
            })
            .await
            {
                Ok(service) => service,
                Err(error) => {
                    let log_error = redact_secret_like_segments(&error.to_string());
                    tracing::warn!(
                        surface = "dispatch",
                        service = "upstream.pool",
                        upstream = %command.name,
                        transport = "stdio",
                        action = "upstream.protocol.discovery_failed",
                        pid = ?pid,
                        generation,
                        error = %log_error,
                        "stdio upstream MCP lifecycle negotiation failed"
                    );
                    return Err(StdioConnectError::with_diagnostics(
                        error,
                        &stderr_capture,
                        child_exit.child_exited(),
                    )
                    .await);
                }
            };
            UpstreamClientService::Direct(service)
        }
        LifecycleAttempt::LegacyInitialize => {
            let service = match run_stdio_negotiation(async move {
                VersionedClientHandler::new(handler, legacy_protocol_version())
                    .serve_with_lifecycle::<_, _, TransportAdapterIdentity>(
                        process,
                        lifecycle.mode(),
                    )
                    .await
            })
            .await
            {
                Ok(service) => service,
                Err(error) => {
                    let log_error = redact_secret_like_segments(&error.to_string());
                    tracing::warn!(
                        surface = "dispatch",
                        service = "upstream.pool",
                        upstream = %command.name,
                        transport = "stdio",
                        action = "upstream.protocol.discovery_failed",
                        pid = ?pid,
                        generation,
                        error = %log_error,
                        "stdio upstream MCP lifecycle negotiation failed"
                    );
                    return Err(StdioConnectError::with_diagnostics(
                        error,
                        &stderr_capture,
                        child_exit.child_exited(),
                    )
                    .await);
                }
            };
            UpstreamClientService::Versioned(service)
        }
    };
    let peer = service.peer().clone();

    if let Some(info) = peer.peer_info() {
        let server_name = info.server_info.as_ref().map(|server| server.name.as_str());
        let server_version = info
            .server_info
            .as_ref()
            .map(|server| server.version.as_str());
        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            upstream = %command.name,
            transport = "stdio",
            action = "upstream.protocol.discovered",
            pid = ?pid,
            generation,
            protocol_version = %info.protocol_version,
            server_name = ?server_name,
            server_version = ?server_version,
            "stdio upstream MCP protocol negotiated"
        );
    }

    tracing::info!(
        surface = "dispatch",
        service = "upstream.pool",
        upstream = %command.name,
        transport = "stdio",
        action = "upstream.catalog.refresh.started",
        capability = "tools",
        pid = ?pid,
        generation,
        "stdio upstream tool catalog discovery started"
    );

    // Discover tools
    let tools =
        match catalog_pagination::list_tools(&peer, STDIO_DISCOVERY_TIMEOUT, MAX_UPSTREAM_TOOLS)
            .await
        {
            Ok(tools) => tools,
            Err(error) => {
                let log_error = redact_secret_like_segments(&error.to_string());
                tracing::warn!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    upstream = %command.name,
                    transport = "stdio",
                    action = "upstream.catalog.refresh.failed",
                    capability = "tools",
                    pid = ?pid,
                    generation,
                    error = %log_error,
                    "stdio upstream tool catalog discovery failed"
                );
                return Err(StdioConnectError::with_diagnostics(
                    error.into_service_error(&command.name),
                    &stderr_capture,
                    child_exit.child_exited(),
                )
                .await);
            }
        };
    tracing::info!(
        surface = "dispatch",
        service = "upstream.pool",
        upstream = %command.name,
        transport = "stdio",
        action = "upstream.catalog.refresh.completed",
        capability = "tools",
        pid = ?pid,
        generation,
        tool_count = tools.len(),
        "stdio upstream tool catalog discovery completed"
    );
    tracing::info!(
        surface = "dispatch", service = "upstream.pool",
        upstream = %command.name, transport = "stdio",
        action = "upstream.connect.finish", pid = ?pid, generation,
        tool_count = tools.len(),
        "upstream connect finish",
    );

    // INVARIANT: disarm the guard right before successful construction. The
    // reaping resource (pgid on Unix, job handle on Windows) is transferred
    // to UpstreamConnection.runtime; its own Drop now owns cleanup.
    // `shutdown()` clears the field before any `.await` so Drop no-ops on
    // the graceful path.
    #[cfg(unix)]
    let pgid_for_runtime =
        pg_guard.and_then(super::super::process_guard::ProcessGroupGuard::disarm);
    // On Windows pgid has no meaning — leave it None. The job field
    // (set below) is the Windows-only reaping resource.
    #[cfg(windows)]
    let pgid_for_runtime: Option<u32> = None;
    // Non-Unix, non-Windows (hypothetical future target): no process-group
    // reaping mechanism; pgid stays None.
    #[cfg(all(not(unix), not(windows)))]
    let pgid_for_runtime: Option<u32> = None;

    // Transfer exclusive job ownership into the connection runtime.
    #[cfg(windows)]
    let job_for_runtime = job_guard.and_then(super::super::process_guard::JobObjectGuard::disarm);

    let conn = UpstreamConnection::new_with_client_service(
        service,
        None,
        peer,
        UpstreamRuntimeMetadata {
            pid,
            generation: Some(generation),
            pgid: pgid_for_runtime,
            #[cfg(windows)]
            job: job_for_runtime,
            started_at: Some(std::time::SystemTime::now()),
            origin: command.runtime_origin.clone(),
            owner: command.runtime_owner.clone(),
            server_name: None,
            server_version: None,
            protocol_version: None,
        },
    );

    Ok((conn, tools))
}

#[cfg(test)]
mod conformance_tests {
    use super::*;

    #[test]
    fn stdio_named_environment_credential_reaches_child_environment_without_oauth() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dotenv = dir.path().join(".env");
        std::fs::write(&dotenv, "UPSTREAM_TOKEN=stdio-sentinel-secret\n").expect("write dotenv");
        let mut config = super::super::testsupport::test_upstream_config();
        config.url = None;
        config.command = Some("server".to_string());
        config.bearer_token_env = Some("UPSTREAM_TOKEN".to_string());

        let child_env =
            stdio_environment(&config, Some(&dotenv)).expect("configured stdio credential");

        assert!(config.oauth.is_none());
        assert!(
            child_env.iter().any(|(name, value)| {
                name == "UPSTREAM_TOKEN" && value == "stdio-sentinel-secret"
            })
        );
    }

    #[test]
    fn stdio_parent_environment_is_fail_closed_to_explicit_runtime_allowlist() {
        let inherited = allowed_stdio_parent_environment([
            (OsString::from("PATH"), OsString::from("/usr/bin")),
            (OsString::from("LANG"), OsString::from("en_US.UTF-8")),
            (
                OsString::from("LABBY_STDIO_SANDBOX_BACKEND"),
                OsString::from("bubblewrap"),
            ),
            (
                OsString::from("LABBY_OAUTH_ENCRYPTION_KEY"),
                OsString::from("must-not-leak"),
            ),
            (
                OsString::from("AWS_SECRET_ACCESS_KEY"),
                OsString::from("must-not-leak"),
            ),
        ]);

        assert_eq!(
            inherited,
            vec![
                (OsString::from("PATH"), OsString::from("/usr/bin")),
                (OsString::from("LANG"), OsString::from("en_US.UTF-8")),
                (
                    OsString::from("LABBY_STDIO_SANDBOX_BACKEND"),
                    OsString::from("bubblewrap"),
                ),
            ]
        );
        assert!(
            inherited
                .iter()
                .all(|(name, value)| !name.to_string_lossy().contains("SECRET")
                    && value != "must-not-leak")
        );
    }

    #[test]
    fn required_system_service_sandbox_wraps_stdio_with_explicit_state_only() {
        let state = tempfile::tempdir().unwrap();
        let package = tempfile::tempdir().unwrap();
        let executable = package.path().join("upstream-server");
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        let command = StdioCommandSpec {
            program: executable.as_os_str().to_owned(),
            args: vec![OsString::from("server.js")],
            cwd: None,
            env: vec![(
                OsString::from("UPSTREAM_STATE_DIR"),
                state.path().as_os_str().to_owned(),
            )],
            inherit_env: Vec::new(),
            display: "node".to_string(),
            name: "hostile".to_string(),
            runtime_origin: None,
            runtime_owner: None,
            lifecycle: UpstreamLifecycle::Auto,
        };

        // The fixture tests explicit path projection independently of the real
        // host home; Windows temporary directories normally live under it.
        let wrapped = sandboxed_stdio_command_against(
            command,
            "/opt/labby/bin/labby".into(),
            std::iter::empty::<&PathBuf>(),
        )
        .unwrap();
        assert_eq!(wrapped.program, OsString::from("/opt/labby/bin/labby"));
        assert_eq!(
            wrapped.args.first(),
            Some(&OsString::from("__stdio-sandbox")),
            "the child must enter the sandbox dispatcher before parsing its flags"
        );
        let canonical_state = std::fs::canonicalize(state.path()).unwrap();
        assert!(wrapped.args.windows(2).any(|pair| {
            pair == [
                OsString::from("--read-write"),
                canonical_state.as_os_str().to_owned(),
            ]
        }));
        assert!(wrapped.args.ends_with(&[
            OsString::from("--"),
            executable.as_os_str().to_owned(),
            OsString::from("server.js"),
        ]));
        let canonical_executable = std::fs::canonicalize(&executable).unwrap();
        assert!(wrapped.args.windows(2).any(|pair| {
            pair == [
                OsString::from("--read-only"),
                canonical_executable.as_os_str().to_owned(),
            ]
        }));
        for forbidden in ["/proc", "/tmp", "/var/tmp", "/dev"] {
            assert!(
                !wrapped.args.iter().any(|arg| arg == forbidden),
                "shared namespace remained exposed: {forbidden}"
            );
        }
        assert_eq!(
            wrapped.args.windows(2).any(|pair| {
                pair == [OsString::from("--read-write"), OsString::from("/dev/null")]
            }),
            std::path::Path::new("/dev/null").exists(),
            "only an existing null device belongs in the sandbox projection"
        );
        let private_tmp = wrapped
            .env
            .iter()
            .find(|(name, _)| name == "TMPDIR")
            .map(|(_, value)| value)
            .expect("private upstream TMPDIR");
        assert!(std::path::Path::new(private_tmp).is_dir());
    }

    #[test]
    fn required_sandbox_rejects_absolute_arguments_in_protected_home_state() {
        let protected = dirs::home_dir().expect("native user home");
        assert!(protected.is_dir(), "test requires the process home");
        #[cfg(unix)]
        let program = OsString::from("/bin/sh");
        #[cfg(windows)]
        let program = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
            .join("System32/cmd.exe")
            .into_os_string();
        let command = StdioCommandSpec {
            program,
            args: vec![protected.into_os_string()],
            cwd: None,
            env: Vec::new(),
            inherit_env: Vec::new(),
            display: "sh".to_string(),
            name: "protected-argument".to_string(),
            runtime_origin: None,
            runtime_owner: None,
            lifecycle: UpstreamLifecycle::Auto,
        };

        let result = sandboxed_stdio_command(command, "/opt/labby/bin/labby".into());
        assert!(
            result.is_err(),
            "protected absolute arguments must be rejected"
        );
        if let Err(error) = result {
            assert!(error.to_string().contains("protected Labby/user home"));
        }
    }

    #[test]
    fn ssh_file_grants_follow_local_option_boundaries() {
        let args = [
            "-vt",
            "host",
            "-vi/key",
            "-oUserKnownHostsFile=/hosts",
            "/remote",
            "-i/remote-key",
        ]
        .map(OsString::from);
        assert_eq!(
            sandbox_argument_paths(std::ffi::OsStr::new("ssh"), &args),
            vec![PathBuf::from("/key"), PathBuf::from("/hosts")]
        );
        let args = ["--", "host", "-i/remote-key"].map(OsString::from);
        assert_eq!(
            sandbox_argument_paths(std::ffi::OsStr::new("ssh"), &args),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn required_sandbox_grants_ssh_local_files_without_treating_remote_commands_as_paths() {
        let root = tempfile::tempdir().unwrap();
        let identity = root.path().join("identity");
        let hosts = root.path().join("known-hosts");
        std::fs::write(&identity, "synthetic identity").unwrap();
        std::fs::write(&hosts, "synthetic hosts").unwrap();
        let command = StdioCommandSpec {
            program: OsString::from("/usr/bin/ssh"),
            args: vec![
                OsString::from("-i"),
                identity.clone().into_os_string(),
                OsString::from("-o"),
                OsString::from(format!("UserKnownHostsFile={}", hosts.display())),
                OsString::from("root@example.invalid"),
                OsString::from("/remote/provider mcp"),
            ],
            cwd: None,
            env: Vec::new(),
            inherit_env: Vec::new(),
            display: "ssh".into(),
            name: "ssh-path-grants".into(),
            runtime_origin: None,
            runtime_owner: None,
            lifecycle: UpstreamLifecycle::Auto,
        };
        let wrapped = sandboxed_stdio_command_against(
            command.clone(),
            std::env::current_exe().unwrap(),
            std::iter::empty::<&PathBuf>(),
        )
        .unwrap();
        for path in [identity, hosts] {
            let canonical = std::fs::canonicalize(path).unwrap();
            assert!(wrapped.args.windows(2).any(|pair| pair
                == [
                    OsString::from("--read-only"),
                    canonical.clone().into_os_string()
                ]));
        }
        assert!(!wrapped.args.windows(2).any(|pair| pair
            == [
                OsString::from("--read-only"),
                OsString::from("/remote/provider mcp")
            ]));
        for option in [
            format!(
                "UserKnownHostsFile={}",
                root.path().join("known-hosts").display()
            ),
            format!("IdentityFile={}", root.path().join("identity").display()),
        ] {
            let mut protected = command.clone();
            protected.args = vec![
                OsString::from(format!("-o{option}")),
                OsString::from("root@example.invalid"),
            ];
            let error = sandboxed_stdio_command_against(
                protected,
                std::env::current_exe().unwrap(),
                [root.path()],
            )
            .err()
            .expect("SSH option grants must retain protected-path checks");
            assert!(error.to_string().contains("protected Labby/user home"));
        }
    }

    #[test]
    fn required_sandbox_rejects_missing_absolute_arguments_and_cwd() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let make = |args: Vec<OsString>, cwd: Option<PathBuf>| StdioCommandSpec {
            program: std::env::current_exe().unwrap().into_os_string(),
            args,
            cwd,
            env: Vec::new(),
            inherit_env: Vec::new(),
            display: "sh".to_string(),
            name: "missing-path".to_string(),
            runtime_origin: None,
            runtime_owner: None,
            lifecycle: UpstreamLifecycle::Auto,
        };
        for (command, expected) in [
            (
                make(vec![missing.clone().into_os_string()], None),
                "sandbox argument path",
            ),
            (make(Vec::new(), Some(missing)), "sandbox cwd"),
        ] {
            let error = sandboxed_stdio_command_against(
                command,
                std::env::current_exe().unwrap(),
                std::iter::empty::<&PathBuf>(),
            )
            .err()
            .expect("missing sandbox path must fail")
            .to_string();
            assert!(error.contains(expected), "wrong failure boundary: {error}");
            assert!(error.contains("does not exist"), "wrong failure: {error}");
        }
    }

    #[test]
    fn protected_predicate_rejects_every_home_descendant_and_symlink_target() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let private = home.join("private.txt");
        std::fs::write(&private, "secret").unwrap();
        assert!(
            ensure_not_protected_sandbox_path_against(&private, [&home]).is_err(),
            "ordinary HOME descendants must be protected"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let alias = outside.join("alias");
            symlink(&private, &alias).unwrap();
            assert!(
                ensure_not_protected_sandbox_path_against(
                    &std::fs::canonicalize(alias).unwrap(),
                    [&home]
                )
                .is_err()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn required_sandbox_rejects_state_symlink_targeting_protected_home() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let alias = outside.join("state");
        symlink(&home, &alias).unwrap();
        let command = StdioCommandSpec {
            program: OsString::from("/bin/sh"),
            args: Vec::new(),
            cwd: None,
            env: vec![(OsString::from("UPSTREAM_STATE_DIR"), alias.into_os_string())],
            inherit_env: Vec::new(),
            display: "sh".into(),
            name: "state-symlink".into(),
            runtime_origin: None,
            runtime_owner: None,
            lifecycle: UpstreamLifecycle::Auto,
        };
        assert!(
            sandboxed_stdio_command_against(command, "/opt/labby/bin/labby".into(), [&home])
                .is_err()
        );
    }

    #[test]
    fn required_sandbox_rejects_executable_under_protected_home() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let executable = home.join("npx");
        std::fs::write(&executable, "fixture").unwrap();
        let command = StdioCommandSpec {
            program: executable.into_os_string(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            inherit_env: Vec::new(),
            display: "npx".into(),
            name: "protected-executable".into(),
            runtime_origin: None,
            runtime_owner: None,
            lifecycle: UpstreamLifecycle::Auto,
        };
        assert!(
            sandboxed_stdio_command_against(command, "/opt/labby/bin/labby".into(), [&home])
                .is_err()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::testsupport::named_test_upstream_config;
    use super::*;

    #[tokio::test]
    async fn stdio_negotiation_preserves_typed_lifecycle_errors() {
        let error = run_stdio_negotiation(async {
            Err::<(), _>(
                rmcp::service::ClientInitializeError::NoCompatibleProtocolVersion {
                    client_supported: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
                    server_supported: vec![rmcp::model::ProtocolVersion::LATEST_WITH_INITIALIZE],
                },
            )
        })
        .await
        .unwrap_err();
        assert!(anyhow::Error::new(error).chain().any(|cause| matches!(
            cause.downcast_ref::<rmcp::service::ClientInitializeError>(),
            Some(rmcp::service::ClientInitializeError::NoCompatibleProtocolVersion { .. })
        )));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_stdio_negotiation_reaps_its_started_child() {
        let directory = tempfile::tempdir().unwrap();
        let receipt = directory.path().join("child.pid");
        let mut config = named_test_upstream_config("cancelled-stdio-negotiation");
        config.command = Some("sh".into());
        config.args = vec![
            "-c".into(),
            "printf '%s' \"$$\" > \"$1\"; exec sleep 60".into(),
            "stdio-cancellation-fixture".into(),
            receipt.to_string_lossy().into_owned(),
        ];
        let caller = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            connect_stdio_upstream("sh", &config.args, &config, None, None, (), None).await
        }));
        let pid = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(contents) = tokio::fs::read_to_string(&receipt).await
                    && let Ok(pid) = contents.parse::<u32>()
                {
                    break pid;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stdio child must start and record its pid");
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while crate::process::unix::pid_is_alive(pid) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("cancelled negotiation must reap its child");
    }

    #[tokio::test]
    async fn dropped_caller_aborts_its_owned_stdio_negotiation() {
        let cancelled = tokio_util::sync::CancellationToken::new();
        let dropped = cancelled.clone().drop_guard();
        let (started, entered) = tokio::sync::oneshot::channel();
        let caller = tokio::spawn(run_stdio_negotiation(async move {
            let _dropped = dropped;
            let _ = started.send(());
            std::future::pending::<Result<(), rmcp::service::ClientInitializeError>>().await
        }));
        entered.await.expect("negotiation task entered");
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        tokio::time::timeout(std::time::Duration::from_secs(1), cancelled.cancelled())
            .await
            .expect("owned negotiation must be dropped with its caller");
    }

    #[test]
    fn remembers_legacy_lifecycle_for_exact_stdio_command() {
        let config = named_test_upstream_config("legacy-stdio-cache-test");
        let args = vec![
            "nested-host".to_string(),
            "mcp".to_string(),
            "serve".to_string(),
        ];
        let key = stdio_lifecycle_key(&config.name, "ssh", &args);

        assert!(!prefers_legacy_stdio_lifecycle(&key));
        remember_legacy_stdio_lifecycle(key.clone());
        assert!(prefers_legacy_stdio_lifecycle(&key));

        let other_args = vec![
            "other-host".to_string(),
            "mcp".to_string(),
            "serve".to_string(),
        ];
        let other_key = stdio_lifecycle_key(&config.name, "ssh", &other_args);
        assert!(!prefers_legacy_stdio_lifecycle(&other_key));
    }
}
