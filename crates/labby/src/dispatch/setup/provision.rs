//! Local-only in-box provisioning for a dedicated Labby gateway host.
//!
//! This module is intentionally not routed through the setup action catalog:
//! callers reach it only through `labby setup --provision`.

use std::borrow::Cow;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::dispatch::error::ToolError;

mod host;

const COMMAND_TIMEOUT: Duration = Duration::from_mins(10);
const CAPTURE_BYTES: usize = 16 * 1024;
const STALE_LOCK_AFTER: Duration = Duration::from_hours(1);
const LOCK_PATH: &str = "/var/lock/labby-provision.lock";
const LABBY_USER: &str = "labby";
const LABBY_HOME: &str = "/home/labby";
const LABBY_PATH: &str =
    "/home/labby/.local/bin:/home/labby/.cargo/bin:/usr/local/go/bin:/usr/local/bin:/usr/bin:/bin";
const TS_AUTHKEY_ENV: &str = "TS_AUTHKEY";
const TS_HOSTNAME_ENV: &str = "LABBY_TAILSCALE_HOSTNAME";
const TS_AUTHKEY_PATH: &str = "/run/labby-ts-authkey";
const LABBY_ZPROFILE: &str = "/home/labby/.zprofile";
const LABBY_ZSH: &str = "/usr/bin/zsh";
const LABBY_HOST_YAML: &str = include_str!("../../../../../.config/provision/labby-host.yaml");
const LABBY_USER_DIRS: &[&str] = &[
    "/home/labby/.labby",
    "/home/labby/.local/bin",
    "/home/labby/.cache",
    "/home/labby/.config",
    "/home/labby/.npm",
    "/home/labby/.codex",
    "/home/labby/.claude",
    "/home/labby/.gemini",
    "/home/labby/downloads",
];
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProvisionOptions {
    pub dry_run: bool,
    pub yes: bool,
    pub skip_deps: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ProvisionOutcome {
    /// False for a preview on a machine that provisioning refuses.
    pub ok: bool,
    pub dry_run: bool,
    pub changed: bool,
    /// Why provisioning refuses this machine; empty when it does not.
    pub problems: Vec<String>,
    pub plan: String,
    pub executed: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Privilege {
    Root,
    Lab,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProvisionAction {
    privilege: Privilege,
    label: Cow<'static, str>,
    kind: ActionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionKind {
    AptFloor,
    LabUser,
    Node,
    UvPython,
    RustGo,
    AgentClis,
    Mise,
    Chezmoi,
    Crgx,
    TailscaleInstall,
    TailscaleJoin,
    CacheCleanup,
    AndroidSdk,
    HostService,
}

struct ProvisionLock {
    path: PathBuf,
    released: bool,
}

impl Drop for ProvisionLock {
    fn drop(&mut self) {
        if !self.released {
            drop(std::fs::remove_file(&self.path));
        }
    }
}

impl ProvisionLock {
    fn release(mut self) -> Result<(), ToolError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {
                self.released = true;
                Ok(())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.released = true;
                Ok(())
            }
            Err(err) => Err(io_error(err)),
        }
    }
}

#[derive(Debug)]
struct CommandCapture {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Converge only the dedicated Labby service account and its persistent paths.
/// This is the fast native-install primitive; heavyweight developer runtimes
/// remain a separate provisioning concern.
#[cfg(target_os = "linux")]
pub(crate) async fn ensure_lab_user() -> Result<bool, ToolError> {
    if lab_user_ready().await? {
        return Ok(false);
    }
    let action = ProvisionAction {
        privilege: Privilege::Root,
        label: Cow::Borrowed("dedicated labby user + home"),
        kind: ActionKind::LabUser,
    };
    action.execute().await?;
    action.verify().await?;
    Ok(true)
}

pub(crate) async fn provision(options: ProvisionOptions) -> Result<ProvisionOutcome, ToolError> {
    provision_on(&host::Host::current(), options).await
}

/// Refuse a machine that provisioning cannot finish on, before it asks for a
/// confirmation or changes anything.
pub(crate) fn ensure_supported_host(skip_deps: bool) -> Result<(), ToolError> {
    refuse_problems(&host::Host::current().problems(skip_deps))
}

fn refuse_problems(problems: &[String]) -> Result<(), ToolError> {
    if problems.is_empty() {
        return Ok(());
    }
    Err(ToolError::Sdk {
        sdk_kind: "validation_failed".into(),
        message: format!(
            "setup --provision cannot set up this machine: {}; nothing was changed",
            problems.join("; ")
        ),
    })
}

async fn provision_on(
    host: &host::Host,
    options: ProvisionOptions,
) -> Result<ProvisionOutcome, ToolError> {
    let plan = build_plan(options.skip_deps);
    let rendered = render_plan(&plan);
    let problems = host.problems(options.skip_deps);
    if options.dry_run {
        return Ok(ProvisionOutcome {
            ok: problems.is_empty(),
            dry_run: true,
            changed: false,
            problems,
            plan: rendered,
            executed: Vec::new(),
            skipped: Vec::new(),
        });
    }
    if !options.yes {
        return Err(ToolError::ConfirmationRequired {
            message: "setup --provision mutates packages, users, and systemd; pass --yes or confirm interactively".into(),
        });
    }

    refuse_problems(&problems)?;
    let lock = acquire_lock()?;
    let mut executed = Vec::new();
    let mut skipped = Vec::new();
    for action in &plan {
        if action.is_done().await? {
            skipped.push(action.label.to_string());
            continue;
        }
        action.execute().await?;
        action.verify().await?;
        executed.push(action.label.to_string());
    }

    let outcome = ProvisionOutcome {
        ok: true,
        dry_run: false,
        changed: !executed.is_empty(),
        problems,
        plan: rendered,
        executed,
        skipped,
    };
    lock.release()?;
    Ok(outcome)
}

pub(crate) fn provision_plan_text(skip_deps: bool) -> String {
    render_plan(&build_plan(skip_deps))
}

fn build_plan(skip_deps: bool) -> Vec<ProvisionAction> {
    let mut actions = Vec::new();
    if !skip_deps {
        actions.push(ProvisionAction {
            privilege: Privilege::Root,
            label: Cow::Owned(format!("apt install: {}", apt_floor().join(" "))),
            kind: ActionKind::AptFloor,
        });
    }
    actions.push(ProvisionAction {
        privilege: Privilege::Root,
        label: Cow::Borrowed("useradd labby (if absent)"),
        kind: ActionKind::LabUser,
    });
    if !skip_deps {
        actions.extend([
            ProvisionAction {
                privilege: Privilege::Lab,
                label: Cow::Borrowed("install node v24.x (official static tarball, on PATH)"),
                kind: ActionKind::Node,
            },
            ProvisionAction {
                privilege: Privilege::Lab,
                label: Cow::Borrowed("install uv + python (user-space)"),
                kind: ActionKind::UvPython,
            },
            ProvisionAction {
                privilege: Privilege::Lab,
                label: Cow::Borrowed("install rust + go toolchains"),
                kind: ActionKind::RustGo,
            },
            ProvisionAction {
                privilege: Privilege::Lab,
                label: Cow::Borrowed("install claude + codex + gemini (npm, user-space)"),
                kind: ActionKind::AgentClis,
            },
            ProvisionAction {
                privilege: Privilege::Lab,
                label: Cow::Borrowed("install mise (user-space)"),
                kind: ActionKind::Mise,
            },
            ProvisionAction {
                privilege: Privilege::Lab,
                label: Cow::Borrowed("install chezmoi (user-space)"),
                kind: ActionKind::Chezmoi,
            },
            ProvisionAction {
                privilege: Privilege::Lab,
                label: Cow::Borrowed("install crgx (user-space)"),
                kind: ActionKind::Crgx,
            },
            ProvisionAction {
                privilege: Privilege::Root,
                label: Cow::Borrowed("install tailscale client"),
                kind: ActionKind::TailscaleInstall,
            },
        ]);
        if tailscale_authkey().is_some() {
            actions.push(ProvisionAction {
                privilege: Privilege::Root,
                label: Cow::Borrowed("join tailnet using TS_AUTHKEY"),
                kind: ActionKind::TailscaleJoin,
            });
        }
        actions.push(ProvisionAction {
            privilege: Privilege::Root,
            label: Cow::Borrowed("clean apt + npm caches"),
            kind: ActionKind::CacheCleanup,
        });
        if android_sdk_enabled() {
            actions.push(ProvisionAction {
                privilege: Privilege::Root,
                label: Cow::Borrowed("install android-sdk (opt-in, claude-in-mobile)"),
                kind: ActionKind::AndroidSdk,
            });
        }
    }
    actions.push(ProvisionAction {
        privilege: Privilege::Root,
        label: Cow::Borrowed(
            "write /etc/systemd/system/labby.service and systemctl enable --now labby (installs this binary as /usr/local/bin/labby if absent)",
        ),
        kind: ActionKind::HostService,
    });
    actions
}

fn render_plan(actions: &[ProvisionAction]) -> String {
    let mut out = String::from("labby setup --provision will:\n");
    for action in actions {
        out.push_str("  ");
        out.push_str(match action.privilege {
            Privilege::Root => "[root] ",
            Privilege::Lab => "[labby] ",
        });
        out.push_str(&action.label);
        out.push('\n');
    }
    out.push_str(
        "\nIt will NOT:\n  - touch any package outside the list above\n  - transmit anything off-box except explicit package/runtime downloads\n",
    );
    if actions
        .iter()
        .any(|action| action.kind == ActionKind::TailscaleJoin)
    {
        out.push_str("  - print or persist the Tailscale auth key after join\n");
    }
    out
}

impl ProvisionAction {
    async fn is_done(&self) -> Result<bool, ToolError> {
        match self.kind {
            ActionKind::AptFloor => apt_floor_installed().await,
            ActionKind::LabUser => lab_user_ready().await,
            ActionKind::Node => {
                lab_command_success("command -v node >/dev/null && command -v npm >/dev/null && command -v npx >/dev/null && node --version | grep -Eq '^v24\\.'").await
            }
            ActionKind::UvPython => {
                lab_command_success("command -v uv >/dev/null && command -v uvx >/dev/null && command -v python >/dev/null && command -v python3 >/dev/null && uv python find >/dev/null").await
            }
            ActionKind::RustGo => {
                lab_command_success("command -v rustup >/dev/null && command -v rustc >/dev/null && command -v cargo >/dev/null && command -v go >/dev/null && command -v gofmt >/dev/null")
                    .await
            }
            ActionKind::AgentClis => {
                lab_command_success(
                    "command -v claude >/dev/null && command -v codex >/dev/null && command -v gemini >/dev/null",
                )
                .await
            }
            ActionKind::Mise => lab_command_success("command -v mise >/dev/null").await,
            ActionKind::Chezmoi => lab_command_success("command -v chezmoi >/dev/null").await,
            ActionKind::Crgx => lab_command_success("command -v crgx >/dev/null").await,
            ActionKind::TailscaleInstall => command_success("tailscale", &["version"]).await,
            ActionKind::TailscaleJoin => command_success("tailscale", &["ip", "-4"]).await,
            ActionKind::CacheCleanup => caches_cleaned().await,
            ActionKind::AndroidSdk => command_success("adb", &["version"]).await,
            ActionKind::HostService => super::host_service::installed_and_ready().await,
        }
    }

    async fn execute(&self) -> Result<(), ToolError> {
        match self.kind {
            ActionKind::AptFloor => {
                run_checked("apt-get", &["update"]).await?;
                let mut args = vec!["install", "-y"];
                args.extend(apt_floor());
                run_checked("apt-get", &args).await?;
            }
            ActionKind::LabUser => {
                run_provision_action("labby-user").await?;
            }
            ActionKind::Node => {
                run_provision_action("node").await?;
            }
            ActionKind::UvPython => {
                run_provision_action("uv-python").await?;
            }
            ActionKind::RustGo => {
                run_provision_action("rust-go").await?;
            }
            ActionKind::AgentClis => {
                run_provision_action("agent-clis").await?;
            }
            ActionKind::Mise => {
                run_provision_action("mise").await?;
            }
            ActionKind::Chezmoi => {
                run_provision_action("chezmoi").await?;
            }
            ActionKind::Crgx => {
                run_provision_action("crgx").await?;
            }
            ActionKind::TailscaleInstall => {
                run_provision_action("tailscale-install").await?;
            }
            ActionKind::TailscaleJoin => {
                install_and_join_tailscale().await?;
            }
            ActionKind::CacheCleanup => {
                run_provision_action("cache-cleanup").await?;
            }
            ActionKind::AndroidSdk => {
                run_provision_action("android-sdk").await?;
            }
            ActionKind::HostService => {
                drop(run_checked("systemctl", &["reset-failed", "labby.service"]).await);
                super::host_service::provision().await?;
            }
        }
        Ok(())
    }

    async fn verify(&self) -> Result<(), ToolError> {
        if self.is_done().await? {
            Ok(())
        } else {
            Err(ToolError::Sdk {
                sdk_kind: "internal_error".into(),
                message: format!("provision step did not verify: {}", self.label),
            })
        }
    }
}

fn acquire_lock() -> Result<ProvisionLock, ToolError> {
    let path = PathBuf::from(LOCK_PATH);
    match try_create_lock(&path) {
        Ok(lock) => Ok(lock),
        Err(err)
            if err.kind() == std::io::ErrorKind::AlreadyExists && cleanup_stale_lock(&path)? =>
        {
            try_create_lock(&path).map_err(io_error)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(ToolError::Conflict {
            message: lock_conflict_message(&path),
            existing_id: LOCK_PATH.to_string(),
        }),
        Err(err) => Err(io_error(err)),
    }
}

fn try_create_lock(path: &Path) -> std::io::Result<ProvisionLock> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            writeln!(file, "pid={}", std::process::id())?;
            Ok(ProvisionLock {
                path: path.to_path_buf(),
                released: false,
            })
        }
        Err(err) => Err(err),
    }
}

fn cleanup_stale_lock(path: &Path) -> Result<bool, ToolError> {
    let Some(pid) = lock_owner_pid(path) else {
        return Ok(false);
    };
    if Path::new(&format!("/proc/{pid}")).exists() {
        return Ok(false);
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(io_error(err)),
    }
}

fn lock_owner_pid(path: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("pid=")?.parse().ok())
}

fn lock_conflict_message(path: &Path) -> String {
    let stale_note = std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .filter(|age| *age > STALE_LOCK_AFTER)
        .map(|age| {
            format!(
                "; lock is older than {} minutes, verify no provision run is active before removing it",
                age.as_secs() / 60
            )
        })
        .unwrap_or_default();
    format!("another labby setup --provision is running ({LOCK_PATH} exists{stale_note})")
}

async fn lab_user_ready() -> Result<bool, ToolError> {
    if !command_success("id", &["-u", LABBY_USER]).await? {
        return Ok(false);
    }
    let home_ok = std::fs::metadata(LABBY_HOME)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false);
    if !home_ok {
        return Ok(false);
    }
    if LABBY_USER_DIRS.iter().any(|path| {
        !std::fs::metadata(path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
    }) {
        return Ok(false);
    }
    let zprofile_ok = std::fs::read_to_string(LABBY_ZPROFILE)
        .map(|profile| profile.contains("LABBY managed PATH"))
        .unwrap_or(false);
    if !zprofile_ok {
        return Ok(false);
    }
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    if zsh_login_shell_missing(&passwd, Path::new(LABBY_ZSH)) {
        return Ok(false);
    }
    lab_command_success("test -w \"$HOME/.labby\" && test -w \"$HOME/.local/bin\"").await
}

/// Whether the local `labby` account logs in with the zsh that provisioning
/// selects while `zsh` is not there. The `labby-user` action replaces exactly
/// this shell; it leaves any other login shell, or an account kept outside
/// `/etc/passwd`, alone.
fn zsh_login_shell_missing(passwd: &str, zsh: &Path) -> bool {
    let uses_zsh = passwd.lines().any(|line| {
        line.strip_prefix("labby:")
            .and_then(|fields| fields.rsplit(':').next())
            == Some(LABBY_ZSH)
    });
    uses_zsh && !zsh.exists()
}

async fn apt_floor_installed() -> Result<bool, ToolError> {
    for package in apt_floor() {
        let output = run_command("dpkg-query", &["-W", "-f=${db:Status-Abbrev}", package]).await?;
        if !output.status.success() || !output.stdout.starts_with("ii ") {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `is_done` check for [`ActionKind::CacheCleanup`].
///
/// The cleanup targets (`/var/cache/apt/archives`, apt's `*.bin` index caches,
/// `/var/lib/apt/lists/*`, npm's `_cacache`) all regenerate on demand, so their
/// presence is the bloat condition. Caches are "done" (cleaned) when none of
/// those paths carry weight. Uses directory listing rather than `du` so a
/// transient empty file (e.g. `lock`) does not falsely report unclean.
async fn caches_cleaned() -> Result<bool, ToolError> {
    let apt_archives = std::fs::read_dir("/var/cache/apt/archives")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "deb"))
                .count()
        })
        .unwrap_or(0);
    if apt_archives > 0 {
        return Ok(false);
    }
    let apt_bin_caches = [
        "/var/cache/apt/pkgcache.bin",
        "/var/cache/apt/srcpkgcache.bin",
    ]
    .into_iter()
    .any(|path| std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0));
    if apt_bin_caches {
        return Ok(false);
    }
    let apt_lists = std::fs::read_dir("/var/lib/apt/lists")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    // partial/ holds in-progress downloads; lock is transient.
                    !name.starts_with("partial") && name != "lock"
                })
                .count()
        })
        .unwrap_or(0);
    if apt_lists > 0 {
        return Ok(false);
    }
    let npm_cacache =
        std::fs::metadata(format!("{LABBY_HOME}/.npm/_cacache")).is_ok_and(|meta| meta.is_dir());
    if npm_cacache {
        return Ok(false);
    }
    Ok(true)
}

fn apt_floor() -> Vec<&'static str> {
    static PACKAGES: OnceLock<Vec<String>> = OnceLock::new();
    let packages = PACKAGES.get_or_init(|| {
        parse_install_packages(LABBY_HOST_YAML)
            .expect(".config/provision/labby-host.yaml must be constrained YAML")
    });
    assert!(
        !packages.is_empty(),
        ".config/provision/labby-host.yaml must declare packages.sets action=install packages"
    );
    packages.iter().map(String::as_str).collect()
}

#[derive(Deserialize)]
struct HostDocument {
    #[serde(default)]
    packages: HostPackages,
    #[serde(default)]
    actions: Vec<HostAction>,
}

#[derive(Default, Deserialize)]
struct HostPackages {
    #[serde(default)]
    sets: Vec<HostPackageSet>,
}

#[derive(Deserialize)]
struct HostPackageSet {
    action: String,
    #[serde(default)]
    packages: Vec<String>,
}

#[derive(Deserialize)]
struct HostAction {
    action: String,
}

fn parse_install_packages(yaml: &str) -> Result<Vec<String>, String> {
    let document: HostDocument = super::constrained_yaml::parse(yaml)?;
    Ok(document
        .packages
        .sets
        .into_iter()
        .filter(|set| set.action == "install")
        .flat_map(|set| set.packages)
        .collect())
}

async fn run_provision_action(name: &str) -> Result<(), ToolError> {
    let script = provision_action_script(name).ok_or_else(|| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!(
            "missing LABBY_PROVISION_ACTION `{name}` in .config/provision/labby-host.yaml"
        ),
    })?;
    run_checked("bash", &["-lc", &script]).await?;
    Ok(())
}

fn provision_action_script(name: &str) -> Option<String> {
    let marker = format!("# LABBY_PROVISION_ACTION: {name}");
    parse_action_scripts(LABBY_HOST_YAML)
        .expect(".config/provision/labby-host.yaml must be constrained YAML")
        .into_iter()
        .find(|script| script.lines().any(|line| line.trim() == marker))
}

fn parse_action_scripts(yaml: &str) -> Result<Vec<String>, String> {
    let document: HostDocument = super::constrained_yaml::parse(yaml)?;
    Ok(document
        .actions
        .into_iter()
        .map(|action| action.action)
        .collect())
}

async fn install_and_join_tailscale() -> Result<(), ToolError> {
    let authkey = tailscale_authkey().ok_or_else(|| ToolError::MissingParam {
        param: TS_AUTHKEY_ENV.into(),
        message: "TS_AUTHKEY is required to join Tailscale during provisioning".into(),
    })?;
    let result = async {
        if !command_success("tailscale", &["version"]).await? {
            run_provision_action("tailscale-install").await?;
        }
        write_tailscale_authkey(&authkey)?;
        let auth_arg = format!("--auth-key=file:{TS_AUTHKEY_PATH}");
        if let Some(hostname) = tailscale_hostname() {
            run_checked(
                "tailscale",
                &["up", &auth_arg, &format!("--hostname={hostname}")],
            )
            .await?;
        } else {
            run_checked("tailscale", &["up", &auth_arg]).await?;
        }
        Ok(())
    }
    .await;
    drop(std::fs::remove_file(TS_AUTHKEY_PATH));
    result
}

fn tailscale_authkey() -> Option<String> {
    std::env::var(TS_AUTHKEY_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Opt-in gate for the android-sdk provision step. Folds the
/// `LABBY_ENABLE_ANDROID_SDK=1` env override over `[setup].install_android_sdk`
/// in config.toml via the process-wide resolved-preference cache (installed at
/// startup by `install_resolved_preferences`). Either source enables it.
fn android_sdk_enabled() -> bool {
    crate::config::resolved_install_android_sdk()
}

fn tailscale_hostname() -> Option<String> {
    std::env::var(TS_HOSTNAME_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn write_tailscale_authkey(authkey: &str) -> Result<(), ToolError> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(TS_AUTHKEY_PATH).map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(io_error)?;
    }
    file.write_all(authkey.as_bytes()).map_err(io_error)?;
    file.sync_all().map_err(io_error)?;
    Ok(())
}

async fn lab_command_success(script: &str) -> Result<bool, ToolError> {
    let script = lab_shell_script(script);
    command_success(
        "runuser",
        &["-u", LABBY_USER, "--", "sh", "-lc", script.as_str()],
    )
    .await
}

async fn command_success(program: &str, args: &[&str]) -> Result<bool, ToolError> {
    match run_command(program, args).await {
        Ok(output) => Ok(output.status.success()),
        Err(err) if command_not_found(&err) => Ok(false),
        Err(err) => Err(err),
    }
}

fn lab_shell_script(script: &str) -> String {
    format!(
        "export HOME={LABBY_HOME}; export PATH={LABBY_PATH}; export XDG_CONFIG_HOME={LABBY_HOME}/.config; export XDG_CACHE_HOME={LABBY_HOME}/.cache; cd {LABBY_HOME}; {script}"
    )
}

async fn run_checked(program: &str, args: &[&str]) -> Result<CommandCapture, ToolError> {
    let output = run_command(program, args).await?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!(
                "command failed: {}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
                command_display(program, args),
                output.status,
                redact_command_output(&output.stdout),
                redact_command_output(&output.stderr)
            ),
        })
    }
}

async fn run_command(program: &str, args: &[&str]) -> Result<CommandCapture, ToolError> {
    let display = command_display(program, args);
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|err| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("failed to run `{display}`: {err}"),
    })?;
    let child_id = child.id();
    let stdout = tokio::spawn(read_capped(child.stdout.take()));
    let stderr = tokio::spawn(read_capped(child.stderr.take()));
    let status = match tokio::time::timeout(COMMAND_TIMEOUT, child.wait()).await {
        Ok(status) => status.map_err(io_error)?,
        Err(_) => {
            kill_process_tree(child_id).await;
            return Err(ToolError::Sdk {
                sdk_kind: "timeout".into(),
                message: format!("command timed out after {COMMAND_TIMEOUT:?}: {display}"),
            });
        }
    };
    let stdout = stdout
        .await
        .unwrap_or_else(|err| format!("failed to join command output reader: {err}"));
    let stderr = stderr
        .await
        .unwrap_or_else(|err| format!("failed to join command output reader: {err}"));
    Ok(CommandCapture {
        status,
        stdout,
        stderr,
    })
}

async fn read_capped<R>(reader: Option<R>) -> String
where
    R: AsyncRead + Unpin,
{
    let Some(mut reader) = reader else {
        return String::new();
    };
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut chunk = [0; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                captured.extend_from_slice(&chunk[..n]);
                if captured.len() > CAPTURE_BYTES {
                    let excess = captured.len() - CAPTURE_BYTES;
                    captured.drain(..excess);
                    truncated = true;
                }
            }
            Err(err) => return format!("failed to read command output: {err}"),
        }
    }
    let mut text = String::from_utf8_lossy(&captured).to_string();
    if truncated {
        text.insert_str(0, "…[truncated]\n");
    }
    text
}

#[cfg(unix)]
async fn kill_process_tree(child_id: Option<u32>) {
    kill_process_tree_with(child_id, "kill", Duration::from_millis(500)).await;
}

#[cfg(unix)]
async fn kill_process_tree_with(child_id: Option<u32>, kill_bin: &str, grace: Duration) {
    let Some(pid) = child_id else {
        return;
    };
    let group = format!("-{pid}");
    drop(
        Command::new(kill_bin)
            .args(["-TERM", &group])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await,
    );
    tokio::time::sleep(grace).await;
    drop(
        Command::new(kill_bin)
            .args(["-KILL", &group])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await,
    );
}

#[cfg(not(unix))]
async fn kill_process_tree(_child_id: Option<u32>) {}

fn command_display(program: &str, args: &[&str]) -> String {
    std::iter::once(program)
        .map(str::to_string)
        .chain(args.iter().map(|arg| redact_command_output(arg)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn redact_command_output(output: &str) -> String {
    const MAX_LINES: usize = 40;
    const MAX_BYTES: usize = 4096;
    let joined = output
        .lines()
        .rev()
        .take(MAX_LINES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let capped = if joined.len() > MAX_BYTES {
        let mut cut = MAX_BYTES;
        while cut > 0 && !joined.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}…[truncated]", &joined[..cut])
    } else {
        joined
    };
    labby_runtime::redact::redact_stdio_value(&capped)
        .lines()
        .map(|line| {
            if let Some((prefix, _)) = line.split_once("Authorization: Bearer ") {
                format!("{prefix}Authorization: Bearer [redacted]")
            } else if line.contains("TS_AUTHKEY=") {
                "TS_AUTHKEY=[redacted]".to_string()
            } else {
                // Canonical helper; the retired local copy's `tskey-` prefix
                // was folded into it, so Tailscale keys stay covered (the
                // shared marker is `[REDACTED]` rather than `[redacted]`).
                labby_runtime::redact::redact_secret_like_segments(line)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn command_not_found(err: &ToolError) -> bool {
    let message = err.to_string();
    message.contains("failed to run `")
        && (message.contains("No such file or directory") || message.contains("os error 2"))
}

fn io_error(err: std::io::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn process_signal_runner_is_injectable_and_sends_term_then_kill() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("signals.log");
        let script = dir.path().join("fake-kill");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s %s\\n' \"$1\" \"$2\" >> '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();

        kill_process_tree_with(
            Some(4242),
            script.to_str().unwrap(),
            Duration::from_millis(1),
        )
        .await;
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            ["-TERM -4242", "-KILL -4242"]
        );
    }

    #[test]
    fn dry_run_plan_renders_privilege_and_non_actions() {
        let text = provision_plan_text(false);

        assert!(text.contains("[root] apt install: git openssh-client gh"));
        assert!(text.contains("ffmpeg"));
        // android-sdk is opt-in (LABBY_ENABLE_ANDROID_SDK); not in the default plan.
        assert!(!text.contains("install android-sdk"));
        assert!(!text.contains("apt install: git openssh-client gh ca-certificates curl jq ripgrep lsof rsync xz-utils python3 zsh ffmpeg adb"));
        assert!(text.contains("[labby] install node v24.x"));
        assert!(text.contains("[labby] install rust + go toolchains"));
        assert!(text.contains("[labby] install claude + codex + gemini"));
        assert!(text.contains("[labby] install mise (user-space)"));
        assert!(text.contains("[labby] install chezmoi (user-space)"));
        assert!(text.contains("[labby] install crgx (user-space)"));
        assert!(text.contains("[root] clean apt + npm caches"));
        assert!(text.contains("[root] install tailscale client"));
        assert!(text.contains("[root] write /etc/systemd/system/labby.service"));
        assert!(text.contains("It will NOT:"));
    }

    #[test]
    fn apt_floor_is_derived_from_host_yaml() {
        // android-sdk is intentionally NOT in the apt floor; it installs via
        // the LABBY_PROVISION_ACTION: android-sdk block when
        // LABBY_ENABLE_ANDROID_SDK=1, to keep the JVM + java deps out of the
        // default install.
        assert_eq!(
            apt_floor(),
            vec![
                "git",
                "openssh-client",
                "gh",
                "ca-certificates",
                "curl",
                "jq",
                "ripgrep",
                "lsof",
                "rsync",
                "xz-utils",
                "python3",
                "zsh",
                "ffmpeg",
                "libcap-ng0",
            ]
        );
    }

    #[test]
    fn install_package_parser_ignores_non_install_sets() {
        let packages = parse_install_packages(
            r#"
packages:
  manager: apt
  sets:
    - action: install
      packages:
        - curl
        - adb
    - action: remove
      packages:
        - do-not-install

files:
  - generator: dump
"#,
        );

        assert_eq!(packages.unwrap(), vec!["curl", "adb"]);
    }

    #[test]
    fn constrained_yaml_rejects_duplicate_keys() {
        assert!(parse_install_packages("packages:\n  sets: []\npackages:\n  sets: []\n").is_err());
    }

    #[test]
    fn constrained_yaml_rejects_tags_aliases_and_excessive_depth() {
        assert!(parse_install_packages("packages: !unsafe\n  sets: []\n").is_err());
        assert!(parse_install_packages("packages: &shared\n  sets: []\ncopy: *shared\n").is_err());
        let deep = format!("{} value\n", "- ".repeat(40));
        assert!(parse_install_packages(&deep).is_err());
    }

    /// Runs the `labby-user` action against a temporary root with stub account
    /// commands. Returns the account commands it called, one per line.
    #[cfg(unix)]
    fn run_labby_user_action(shells: &[&str], passwd: Option<&str>) -> String {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write_program = |path: PathBuf, body: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        for shell in shells {
            write_program(root.join(&shell[1..]), "#!/bin/sh\n");
        }
        for name in ["useradd", "usermod", "chown"] {
            write_program(
                root.join("stubs").join(name),
                "#!/bin/sh\nprintf '%s %s\\n' \"${0##*/}\" \"$*\" >> \"$CALLS\"\n",
            );
        }
        let id = if passwd.is_some() { "exit 0" } else { "exit 1" };
        write_program(root.join("stubs/id"), &format!("#!/bin/sh\n{id}\n"));
        std::fs::create_dir_all(root.join("etc")).unwrap();
        std::fs::write(root.join("etc/passwd"), passwd.unwrap_or_default()).unwrap();

        // The passwd entry keeps the real shell path, so only the checks for
        // existing files move into the temporary root.
        let at_root = |path: &str| format!("{}{path}", root.display());
        let script = provision_action_script("labby-user")
            .unwrap()
            .replace("[ -x \"$candidate\" ]", "[ -x \"$ROOT$candidate\" ]")
            .replace("[ ! -x /usr/bin/zsh ]", "[ ! -x \"$ROOT/usr/bin/zsh\" ]")
            .replace("/etc/passwd", &at_root("/etc/passwd"))
            .replace("/home/labby", &at_root("/home/labby"));
        let calls = root.join("calls");
        let output = std::process::Command::new("bash")
            .args(["--noprofile", "--norc", "-c", &script])
            .env("PATH", format!("{}:/usr/bin:/bin", at_root("/stubs")))
            .env("ROOT", root)
            .env("CALLS", &calls)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(root.join("home/labby/.zprofile").is_file());
        std::fs::read_to_string(calls)
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with("chown "))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(unix)]
    #[test]
    fn labby_user_is_created_with_a_login_shell_that_exists() {
        for (shells, expected) in [
            (
                &["/usr/bin/zsh", "/bin/bash", "/bin/sh"][..],
                "/usr/bin/zsh",
            ),
            (&["/bin/bash", "/bin/sh"][..], "/bin/bash"),
            (&["/bin/sh"][..], "/bin/sh"),
        ] {
            assert_eq!(
                run_labby_user_action(shells, None),
                format!("useradd --create-home --shell {expected} labby"),
                "{shells:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn labby_user_keeps_its_login_shell_unless_that_is_a_missing_zsh() {
        let entry = |shell: &str| {
            format!(
                "root:x:0:0::/root:/bin/bash\nlabby:x:1001:1001::/home/labby:{shell}\nlabby2:x:1002:1002::/home/labby2:/usr/bin/zsh\n"
            )
        };
        let without_zsh = &["/bin/bash", "/bin/sh"][..];
        let with_zsh = &["/usr/bin/zsh", "/bin/bash", "/bin/sh"][..];
        for (shells, shell, expected) in [
            (
                without_zsh,
                "/usr/bin/zsh",
                "usermod --shell /bin/bash labby",
            ),
            (with_zsh, "/usr/bin/zsh", ""),
            (with_zsh, "/bin/bash", ""),
            (without_zsh, "/usr/sbin/nologin", ""),
            (without_zsh, "/opt/custom/shell", ""),
            (without_zsh, "", ""),
        ] {
            assert_eq!(
                run_labby_user_action(shells, Some(&entry(shell))),
                expected,
                "{shells:?} {shell}"
            );
        }
        // An account from another user database has no local entry to change.
        assert_eq!(run_labby_user_action(without_zsh, Some("")), "");
    }

    #[test]
    fn labby_user_is_not_ready_while_its_zsh_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("zsh");
        std::fs::write(&present, "").unwrap();
        let missing = dir.path().join("missing");
        let entry = |shell: &str| format!("labby:x:1001:1001::/home/labby:{shell}\n");

        assert!(zsh_login_shell_missing(&entry("/usr/bin/zsh"), &missing));
        assert!(!zsh_login_shell_missing(&entry("/usr/bin/zsh"), &present));
        assert!(!zsh_login_shell_missing(&entry("/bin/bash"), &missing));
        assert!(!zsh_login_shell_missing(
            &entry("/usr/sbin/nologin"),
            &missing
        ));
        assert!(!zsh_login_shell_missing(
            "labby2:x:1002:1002::/home/labby2:/usr/bin/zsh\n",
            &missing
        ));
        assert!(!zsh_login_shell_missing("", &missing));
    }

    #[test]
    fn provision_actions_are_derived_from_host_yaml() {
        for name in [
            "labby-user",
            "node",
            "uv-python",
            "rust-go",
            "agent-clis",
            "mise",
            "chezmoi",
            "crgx",
            "tailscale-install",
            "cache-cleanup",
            "android-sdk",
        ] {
            let script = provision_action_script(name).expect("named action should exist");
            assert!(script.contains(&format!("LABBY_PROVISION_ACTION: {name}")));
        }
    }

    /// The plan alone decides whether the Android step runs, so its script must
    /// install without `LABBY_ENABLE_ANDROID_SDK` in the environment.
    #[cfg(unix)]
    #[test]
    fn android_sdk_action_installs_without_the_environment_variable() {
        let script = provision_action_script("android-sdk").unwrap();
        // A function shadows apt-get, and an empty PATH leaves no other command.
        let empty_path = tempfile::tempdir().unwrap();
        let output = std::process::Command::new("/bin/bash")
            .args(["--noprofile", "--norc", "-c"])
            .arg(format!(
                "apt-get() {{ printf 'apt-get %s\\n' \"$*\"; }}\n{script}"
            ))
            .env_clear()
            .env("PATH", empty_path.path())
            .output()
            .unwrap();

        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let calls = stdout.lines().collect::<Vec<_>>();
        assert_eq!(calls.len(), 2, "{stdout}");
        assert_eq!(calls[0], "apt-get update");
        assert!(calls[1].starts_with("apt-get install -y adb android-sdk "));
    }

    #[test]
    fn skip_deps_plan_is_service_only() {
        let text = provision_plan_text(true);

        assert!(!text.contains("apt install"));
        assert!(!text.contains("install node"));
        assert!(text.contains("useradd labby"));
        assert!(text.contains("systemctl enable --now labby"));
        assert!(text.contains("installs this binary as /usr/local/bin/labby if absent"));
    }

    #[tokio::test]
    async fn dry_run_does_not_require_confirmation_or_lock() {
        let options = ProvisionOptions {
            dry_run: true,
            yes: false,
            skip_deps: false,
        };
        let outcome = provision_on(&host::tests::supported(), options)
            .await
            .unwrap();

        assert!(outcome.ok);
        assert!(outcome.dry_run);
        assert!(!outcome.changed);
        assert_eq!(outcome.executed, Vec::<String>::new());
    }

    #[tokio::test]
    async fn mutation_without_yes_is_refused() {
        let err = provision(ProvisionOptions {
            dry_run: false,
            yes: false,
            skip_deps: true,
        })
        .await
        .unwrap_err();

        assert_eq!(err.kind(), "confirmation_required");
    }

    #[test]
    fn redacts_sensitive_command_output() {
        let bearer = ["sk", "abcdefghijklmnopqrstuvwxyz"].join("-");
        let ts_key = ["tskey", "secret"].join("-");
        let redacted = redact_command_output(&format!(
            "Authorization: Bearer {bearer}\nTS_AUTHKEY={ts_key}\n"
        ));

        assert!(!redacted.contains(&bearer));
        assert!(!redacted.contains(&ts_key));
    }

    #[tokio::test]
    async fn failed_command_redacts_stdout_and_stderr() {
        let stdout_token = ["sk", "stdout-secret"].join("-");
        let stderr_token = ["tskey", "stderr-secret"].join("-");
        #[cfg(unix)]
        let (program, args) = {
            let script = format!(
                "printf 'Authorization: Bearer {stdout_token}'; printf 'TS_AUTHKEY={stderr_token}' >&2; exit 9"
            );
            ("sh", vec!["-c".to_string(), script])
        };
        #[cfg(windows)]
        let (program, args) = {
            let script = format!(
                "[Console]::Out.Write('Authorization: Bearer {stdout_token}'); [Console]::Error.Write('TS_AUTHKEY={stderr_token}'); exit 9"
            );
            (
                "pwsh",
                vec!["-NoProfile".to_string(), "-Command".to_string(), script],
            )
        };
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let err = run_checked(program, &args).await.unwrap_err().to_string();

        assert!(!err.contains(&stdout_token));
        assert!(!err.contains(&stderr_token));
        assert!(err.contains("Authorization: Bearer [redacted]"));
        assert!(err.contains("TS_AUTHKEY=[redacted]"));
    }

    #[test]
    fn provision_is_not_in_setup_action_catalog() {
        assert!(
            !super::super::catalog::ACTIONS
                .iter()
                .any(|action| action.name.contains("provision"))
        );
    }
}
