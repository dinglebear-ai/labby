//! Typed first-run onboarding shared by the one-line installer and direct CLI use.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context as _, Result, bail};
use dialoguer::{Input, MultiSelect, Password, Select, theme::ColorfulTheme};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{SetupArgs, SetupAuthArg, SetupDeploymentArg, SetupOauthArg, SetupRoleArg};
use crate::cli::prompt;
use crate::config::cli::invalid;
use crate::config::env_merge::{self, EnvEntry, MergeRequest};
use crate::dispatch::error::ToolError;
use crate::dispatch::setup::saved_token::{SavedToken, ServerAddress};
use crate::output::{OutputFormat, print};

#[cfg(target_os = "linux")]
const SERVER_ENV: &str = "/home/labby/.labby/.env";
const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 8765;
#[cfg(target_os = "macos")]
const MACOS_SERVICE_INSTALLER: &str =
    include_str!("../../../../../scripts/install-macos-service.sh");

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ClientAuth {
    OAuth,
    Bearer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
enum OAuthConfig {
    Google {
        client_id: String,
        client_secret: String,
        admin_email: String,
    },
    Authelia {
        issuer_url: String,
        client_id: String,
        client_secret: String,
        admin_email: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SetupPlan {
    #[serde(default)]
    preserve: PreserveDefaults,
    role: SetupRoleArg,
    deployment: Option<SetupDeploymentArg>,
    host: String,
    port: u16,
    server_url: Option<String>,
    public_url: Option<String>,
    server_auth: Option<SetupAuthArg>,
    oauth: Option<OAuthConfig>,
    client_auth: Option<ClientAuth>,
    client_bearer_token: Option<String>,
    #[serde(default)]
    selected_clients: Vec<crate::dispatch::setup::client_registration::ExternalClient>,
    no_browser: bool,
    invoking_home: PathBuf,
    invoking_user: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PreserveDefaults {
    host: bool,
    port: bool,
    auth: bool,
    public_url: bool,
}

pub(super) async fn run(mut args: SetupArgs, format: OutputFormat) -> Result<ExitCode> {
    let interactive = crate::cli::helpers::interactive_allowed() && !args.yes && !format.is_json();
    if interactive && args.role.is_none() && !args.chatgpt {
        match prompt::menu(|| {
            Select::with_theme(&ColorfulTheme::default())
                .with_prompt("How would you like to use Labby?")
                .items([
                    "Connect ChatGPT to local sandboxes",
                    "Connect to an existing Labby gateway",
                    "Install a managed Labby gateway",
                ])
                .default(0)
                .interact()
        })? {
            0 => args.chatgpt = true,
            1 => args.role = Some(SetupRoleArg::Client),
            _ => {
                args.role = Some(SetupRoleArg::Server);
                args.deployment = Some(SetupDeploymentArg::Native);
            }
        }
    }
    if args.chatgpt {
        #[cfg(feature = "gateway")]
        return super::chatgpt::run(args, interactive, format).await;
        #[cfg(not(feature = "gateway"))]
        bail!("ChatGPT sandbox setup requires a gateway-enabled Labby build");
    }
    if args.skip_deps {
        bail!(invalid(
            "--skip-deps is only valid with --provision or --chatgpt"
        ));
    }
    run_standard(args, interactive, format).await
}

pub(super) async fn run_standard(
    mut args: SetupArgs,
    interactive: bool,
    format: OutputFormat,
) -> Result<ExitCode> {
    // Explicit server configuration is service-free unless a deployment is selected.
    if args.role == Some(SetupRoleArg::Server) && args.deployment.is_none() {
        args.config_only = true;
    }
    if interactive {
        print_banner();
    }
    if args.config_only {
        let outcome = configure_only(&args, interactive).await?;
        print(&outcome, format)?;
        return Ok(ExitCode::SUCCESS);
    }
    let plan = collect_plan(&args, interactive)?;
    if args.dry_run {
        print(&redacted_plan(&plan), format)?;
        return Ok(ExitCode::SUCCESS);
    }

    reject_unsupported_privileged_root(&plan)?;

    if requires_root(&plan) && !is_unix_root() {
        elevate_and_apply(&plan)?;
        let handoff = native_browser_handoff(&plan).await;
        let clients = register_selected_clients(&plan).await;
        print(
            &json!({"browser_handoff":handoff,"selected_clients":clients}),
            format,
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    apply(plan, format).await
}

/// Service-free OAuth/bearer configuration, rendered by the calling adapter. A bearer-only
/// server gets its owner here, as with a native install; OAuth owners sign in to become one.
pub(super) async fn configure_only(
    args: &SetupArgs,
    interactive: bool,
) -> Result<serde_json::Value> {
    if args.role != Some(SetupRoleArg::Server) {
        bail!(invalid("--config-only requires --role server"));
    }
    if !args.clients.is_empty() {
        bail!(invalid(
            "configuration-only setup does not register external clients; leave out --clients, or use --role client or an explicit server --deployment"
        ));
    }
    let mut plan = collect_plan(args, interactive)?;
    let paths = crate::installation::InstallationPaths::resolve()?;
    resolve_existing_native_defaults(&mut plan, paths.root())?;
    let token_only = matches!(resolved_server_auth(&plan), SetupAuthArg::Bearer);
    if token_only {
        refuse_oauth_from_environment()?;
        refuse_another_accounts_root(paths.root())?;
    }
    ensure_no_other_connection(&paths.root().join(".env"), &plan)?;
    let mut outcome = redacted_plan(&plan);
    outcome["config_only"] = json!(true);
    outcome["env_path"] = json!(paths.root().join(".env"));
    outcome["service_installed"] = json!(false);
    outcome["dry_run"] = json!(args.dry_run);
    if !args.dry_run {
        configure_server_env(&paths.root().join(".env"), &plan)?;
        if token_only {
            bootstrap_static_owner_at(paths.root())
                .await
                .context("the server settings were saved, but owner setup did not finish")?;
        }
    }
    Ok(outcome)
}

/// `.env` cannot turn off OAuth that a service manager or container sets, so a token-only
/// setup would make the token the owner of a server whose people sign in.
fn refuse_oauth_from_environment() -> Result<()> {
    use labby_auth::config::AuthMode;
    const KEY: &str = "LABBY_AUTH_MODE";
    if crate::config::env_key_set_outside_dotenv(KEY)
        && let Ok(mode) = std::env::var(KEY)
        && AuthMode::parse(Some(&mode), KEY)? == AuthMode::OAuth
    {
        return Err(refused_before_writing(
            "LABBY_AUTH_MODE=oauth is set in the environment, so this Labby signs people in and its owner is set up in the Labby web UI; nothing was changed. For a token-only server, remove that variable and run setup again".into(),
        ));
    }
    Ok(())
}

/// Files written for another account would be ones its Labby cannot read.
fn refuse_another_accounts_root(root: &Path) -> Result<()> {
    #[cfg(unix)]
    if let Ok(metadata) = std::fs::metadata(root) {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != nix::unistd::geteuid().as_raw() {
            return Err(refused_before_writing(format!(
                "{} belongs to another account (user id {}); nothing was changed. Run setup as that account, with the same LABBY_HOME",
                root.display(),
                metadata.uid()
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = root;
    Ok(())
}

/// Typed, so the command line does not call the side effects unknown.
fn refused_before_writing(message: String) -> anyhow::Error {
    ToolError::Sdk {
        sdk_kind: "validation_failed".into(),
        message,
    }
    .into()
}

pub(super) async fn apply_plan_file(path: &Path, format: OutputFormat) -> Result<ExitCode> {
    let bytes =
        std::fs::read(path).with_context(|| format!("read setup plan {}", path.display()))?;
    let plan: SetupPlan = serde_json::from_slice(&bytes).context("parse setup plan")?;
    // The plan may contain provider/client secrets. Remove it as soon as the
    // privileged process has a private in-memory copy.
    drop(std::fs::remove_file(path));
    // The plan file is user-writable; the identity this process will chown
    // for comes from sudo's own record, and a plan that disagrees is refused.
    #[cfg(unix)]
    let plan = rederive_invoking_identity(
        plan,
        std::env::var("SUDO_UID").ok().as_deref(),
        std::env::var("SUDO_USER").ok().as_deref(),
        dirs::home_dir(),
    )?;
    reject_unsupported_privileged_root(&plan)?;
    if requires_root(&plan) && !is_unix_root() {
        bail!("native Linux server setup requires root privileges");
    }
    apply(plan, format).await
}

/// Replace the plan's invoking identity with the one sudo reports and refuse
/// a plan that disagrees with it.
///
/// The privileged child restores ownership of `<invoking_home>/.labby` to
/// `invoking_user`, so those values must not come from the user-writable plan
/// file. `SUDO_UID` names the invoking account authoritatively and `SUDO_USER`
/// must agree with it; without sudo's record nothing was delegated.
#[cfg(unix)]
fn rederive_invoking_identity(
    plan: SetupPlan,
    sudo_uid: Option<&str>,
    sudo_user: Option<&str>,
    ambient_home: Option<PathBuf>,
) -> Result<SetupPlan> {
    let (invoking_user, invoking_home) = sudo_invoking_identity(sudo_uid, sudo_user, ambient_home)?;
    if plan.invoking_user != invoking_user || plan.invoking_home != invoking_home {
        bail!(
            "setup plan records invoking user {:?} with home {}, but sudo reports {:?} with home {}; refusing a plan that disagrees with the invoking identity",
            plan.invoking_user,
            plan.invoking_home.display(),
            invoking_user,
            invoking_home.display()
        );
    }
    Ok(SetupPlan {
        invoking_home,
        invoking_user,
        ..plan
    })
}

/// The invoking account as sudo recorded it: `None` plus the process's own
/// home when nothing was delegated (no sudo, or root invoking sudo).
#[cfg(unix)]
fn sudo_invoking_identity(
    sudo_uid: Option<&str>,
    sudo_user: Option<&str>,
    ambient_home: Option<PathBuf>,
) -> Result<(Option<String>, PathBuf)> {
    let own_home = |ambient_home: Option<PathBuf>| {
        ambient_home.context("could not determine the invoking user's home directory")
    };
    let Some(uid) = sudo_uid else {
        if sudo_user.is_some() {
            bail!("SUDO_USER is set without SUDO_UID; cannot corroborate the invoking identity");
        }
        return Ok((None, own_home(ambient_home)?));
    };
    let uid: u32 = uid
        .trim()
        .parse()
        .context("SUDO_UID is not a numeric user id")?;
    let account = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
        .context("resolve the sudo invoking account")?
        .context("the sudo invoking account does not exist")?;
    if let Some(name) = sudo_user
        && name != account.name
    {
        bail!(
            "SUDO_USER {name:?} does not name the account for SUDO_UID {uid} ({})",
            account.name
        );
    }
    if account.uid.is_root() {
        return Ok((None, own_home(ambient_home)?));
    }
    Ok((Some(account.name), account.dir))
}

fn collect_plan(args: &SetupArgs, interactive: bool) -> Result<SetupPlan> {
    let theme = ColorfulTheme::default();
    let role = match args.role {
        Some(role) => role,
        None if interactive => match prompt::menu(|| {
            Select::with_theme(&theme)
                .with_prompt("How would you like to use Labby?")
                .items(["Use Labby on this computer", "Connect to an existing Labby"])
                .default(0)
                .interact()
        })? {
            0 => SetupRoleArg::Server,
            _ => SetupRoleArg::Client,
        },
        None => bail!(invalid(
            "non-interactive setup requires --role server|client"
        )),
    };

    let invoking_user = std::env::var("SUDO_USER")
        .ok()
        .or_else(|| std::env::var("USER").ok())
        .filter(|value| !value.trim().is_empty() && value != "root");
    let invoking_home =
        invoking_home_for(is_unix_root(), invoking_user.as_deref(), dirs::home_dir())?;

    match role {
        SetupRoleArg::Server => {
            collect_server_plan(args, interactive, &theme, invoking_home, invoking_user)
        }
        SetupRoleArg::Client => {
            collect_client_plan(args, interactive, &theme, invoking_home, invoking_user)
        }
    }
}

#[cfg(unix)]
fn is_unix_root() -> bool {
    nix::unistd::Uid::effective().is_root()
}

#[cfg(not(unix))]
const fn is_unix_root() -> bool {
    false
}

fn invoking_home_for(
    is_root: bool,
    user: Option<&str>,
    ambient_home: Option<PathBuf>,
) -> Result<PathBuf> {
    #[cfg(unix)]
    if is_root && let Some(user) = user {
        return nix::unistd::User::from_name(user)
            .context("resolve invoking user account")?
            .map(|account| account.dir)
            .context("invoking user account does not exist");
    }
    #[cfg(not(unix))]
    let _ = (is_root, user);
    ambient_home.context("could not determine the invoking user's home directory")
}

pub(super) fn installed_client_program(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| {
            let candidate = directory.join(program);
            let Ok(metadata) = candidate.metadata() else {
                return false;
            };
            if !metadata.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                true
            }
        })
    })
}

fn collect_selected_clients(
    args: &SetupArgs,
    interactive: bool,
    theme: &ColorfulTheme,
) -> Result<Vec<crate::dispatch::setup::client_registration::ExternalClient>> {
    use crate::dispatch::setup::client_registration::ExternalClient;
    if !args.clients.is_empty() {
        return Ok(args.clients.iter().copied().map(Into::into).collect());
    }
    if !interactive {
        return Ok(Vec::new());
    }
    let detected = [
        ("Codex", "codex", ExternalClient::Codex),
        ("Claude Code", "claude", ExternalClient::ClaudeCode),
    ]
    .into_iter()
    .filter(|(_, program, _)| installed_client_program(program))
    .collect::<Vec<_>>();
    if detected.is_empty() {
        return Ok(Vec::new());
    }
    let selected = prompt::menu(|| {
        MultiSelect::with_theme(theme)
        .with_prompt("Where would you like to use Labby? Select installed clients, or leave empty to use Labby only")
        .items(detected.iter().map(|(label, _, _)| *label).collect::<Vec<_>>())
        .interact()
    })?;
    Ok(selected
        .into_iter()
        .map(|index| detected[index].2)
        .collect())
}

fn fresh_local_port(preferred: u16, root: &Path) -> Result<u16> {
    // Existing installations retain their configured setup target. An occupied
    // port on a fresh loopback installation can be replaced with an OS-selected
    // port; the service still performs the final bind and reports any race.
    if root.join(".env").exists() || root.join("config.toml").exists() {
        return Ok(preferred);
    }
    match std::net::TcpListener::bind((DEFAULT_HOST, preferred)) {
        Ok(listener) => Ok(listener.local_addr()?.port()),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            let listener = std::net::TcpListener::bind((DEFAULT_HOST, 0))
                .context("select an available loopback port for Labby")?;
            Ok(listener.local_addr()?.port())
        }
        Err(error) => Err(error).context("check the local Labby listener"),
    }
}

/// What the listen address and port questions offer: the saved values of the
/// server that is being set up, or the defaults of a new one.
fn listener_defaults(config_only: bool, invoking_home: &Path) -> Result<(String, u16)> {
    let saved = if config_only {
        read_saved_server(crate::installation::InstallationPaths::resolve()?.root()).map(Some)?
    } else {
        // An ordinary user cannot read the state of the native Linux service.
        #[cfg(target_os = "linux")]
        let root = {
            let _ = invoking_home;
            PathBuf::from("/home/labby/.labby")
        };
        #[cfg(not(target_os = "linux"))]
        let root = installation_root(invoking_home, std::env::var_os("LABBY_HOME"))?;
        read_saved_server(&root).ok()
    };
    Ok(
        saved.map_or((DEFAULT_HOST.to_string(), DEFAULT_PORT), |saved| {
            saved.listener()
        }),
    )
}

fn collect_server_plan(
    args: &SetupArgs,
    interactive: bool,
    theme: &ColorfulTheme,
    invoking_home: PathBuf,
    invoking_user: Option<String>,
) -> Result<SetupPlan> {
    let advanced = interactive && args.advanced;
    let deployment = args.deployment.unwrap_or(SetupDeploymentArg::Native);

    let (default_host, default_port) = if advanced {
        listener_defaults(args.config_only, &invoking_home)?
    } else {
        (DEFAULT_HOST.to_string(), DEFAULT_PORT)
    };
    let host = match args.host.as_deref() {
        Some(value) => validate_host(value).map_err(refused_host)?,
        None if advanced => validate_host(
            &Input::<String>::with_theme(theme)
                .with_prompt("Listen address")
                .default(default_host)
                .validate_with(|value: &String| validate_host(value).map(drop))
                .interact_text()?,
        )
        .map_err(refused_host)?,
        None => default_host,
    };
    let port = match args.port {
        Some(port) if port > 0 => port,
        Some(_) => bail!(invalid("--port must be between 1 and 65535")),
        None if advanced => Input::<u16>::with_theme(theme)
            .with_prompt("Port")
            .default(default_port)
            .validate_with(|value: &u16| {
                if *value == 0 {
                    Err("port must be non-zero")
                } else {
                    Ok(())
                }
            })
            .interact_text()?,
        None if !args.config_only
            && matches!(deployment, SetupDeploymentArg::Native)
            && host == DEFAULT_HOST =>
        {
            let root = std::env::var_os("LABBY_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| invoking_home.join(".labby"));
            let root = crate::installation::InstallationPaths::from_root(root)?
                .root()
                .to_path_buf();
            fresh_local_port(DEFAULT_PORT, &root)?
        }
        None => default_port,
    };

    let server_auth = match args.auth {
        Some(value) => value,
        // Backwards compatibility: before --auth existed, selecting an OAuth
        // provider also retained Labby's static bearer break-glass credential.
        None if matches!(
            args.oauth,
            Some(SetupOauthArg::Google | SetupOauthArg::Authelia)
        ) =>
        {
            SetupAuthArg::Both
        }
        None if advanced => match prompt::menu(|| {
            Select::with_theme(theme)
                .with_prompt("Authentication")
                .items(["Bearer token", "OAuth only", "OAuth + bearer break-glass"])
                .default(0)
                .interact()
        })? {
            1 => SetupAuthArg::OAuth,
            2 => SetupAuthArg::Both,
            _ => SetupAuthArg::Bearer,
        },
        None => SetupAuthArg::Bearer,
    };

    let provider = match server_auth {
        SetupAuthArg::Bearer => {
            if matches!(
                args.oauth,
                Some(SetupOauthArg::Google | SetupOauthArg::Authelia)
            ) {
                bail!(invalid(
                    "--auth bearer cannot be combined with --oauth google|authelia"
                ));
            }
            SetupOauthArg::None
        }
        SetupAuthArg::OAuth | SetupAuthArg::Both => match args.oauth {
            Some(SetupOauthArg::Google) => SetupOauthArg::Google,
            Some(SetupOauthArg::Authelia) => SetupOauthArg::Authelia,
            Some(SetupOauthArg::None) => {
                bail!(invalid(
                    "--auth oauth|both requires --oauth google|authelia"
                ))
            }
            None if interactive => match prompt::menu(|| {
                Select::with_theme(theme)
                    .with_prompt("OAuth provider")
                    .items(["Google", "Authelia"])
                    .default(0)
                    .interact()
            })? {
                1 => SetupOauthArg::Authelia,
                _ => SetupOauthArg::Google,
            },
            None => bail!(invalid(
                "OAuth authentication requires --oauth google|authelia"
            )),
        },
    };

    let (public_url, oauth) = match provider {
        SetupOauthArg::None => {
            let public_url = args
                .public_url
                .as_deref()
                .map(|raw| normalize_public_url(raw, false))
                .transpose()?;
            (public_url, None)
        }
        SetupOauthArg::Google => {
            let public_url = required_public_url(
                args.public_url.as_deref(),
                interactive,
                theme,
                host.as_str(),
                port,
            )?;
            if interactive {
                print_google_oauth_setup_guidance(&public_url);
                if !args.no_browser && !args.dry_run {
                    super::browser_handoff::open_url(
                        "https://console.cloud.google.com/auth/clients",
                    );
                }
            }
            let client_id = prompt_required(
                "Google client ID",
                "LABBY_GOOGLE_CLIENT_ID",
                interactive,
                theme,
            )?;
            let client_secret = prompt_secret(
                "Google client secret",
                "LABBY_GOOGLE_CLIENT_SECRET",
                interactive,
                theme,
            )?;
            let admin_email = prompt_required(
                "Bootstrap admin email",
                "LABBY_AUTH_ADMIN_EMAIL",
                interactive,
                theme,
            )?;
            (
                Some(public_url),
                Some(OAuthConfig::Google {
                    client_id,
                    client_secret,
                    admin_email,
                }),
            )
        }
        SetupOauthArg::Authelia => {
            let public_url = required_public_url(
                args.public_url.as_deref(),
                interactive,
                theme,
                host.as_str(),
                port,
            )?;
            let issuer_url = prompt_required(
                "Authelia issuer URL",
                "LABBY_AUTHELIA_ISSUER_URL",
                interactive,
                theme,
            )?;
            validate_https_url(
                &issuer_url,
                "Authelia issuer URL (LABBY_AUTHELIA_ISSUER_URL)",
            )?;
            let client_id = prompt_required(
                "Authelia client ID",
                "LABBY_AUTHELIA_CLIENT_ID",
                interactive,
                theme,
            )?;
            let client_secret = prompt_secret(
                "Authelia client secret",
                "LABBY_AUTHELIA_CLIENT_SECRET",
                interactive,
                theme,
            )?;
            let admin_email = prompt_required(
                "Bootstrap admin email",
                "LABBY_AUTH_ADMIN_EMAIL",
                interactive,
                theme,
            )?;
            (
                Some(public_url),
                Some(OAuthConfig::Authelia {
                    issuer_url,
                    client_id,
                    client_secret,
                    admin_email,
                }),
            )
        }
    };

    Ok(SetupPlan {
        preserve: PreserveDefaults {
            host: !advanced && args.host.is_none(),
            port: !advanced && args.port.is_none(),
            auth: !advanced && args.auth.is_none() && args.oauth.is_none(),
            public_url: args.public_url.is_none(),
        },
        role: SetupRoleArg::Server,
        deployment: Some(deployment),
        host,
        port,
        server_url: None,
        public_url,
        server_auth: Some(server_auth),
        oauth,
        client_auth: None,
        client_bearer_token: None,
        selected_clients: if args.config_only {
            Vec::new()
        } else {
            collect_selected_clients(args, interactive, theme)?
        },
        no_browser: args.no_browser,
        invoking_home,
        invoking_user,
    })
}

fn collect_client_plan(
    args: &SetupArgs,
    interactive: bool,
    theme: &ColorfulTheme,
    invoking_home: PathBuf,
    invoking_user: Option<String>,
) -> Result<SetupPlan> {
    if args.auth.is_some() {
        bail!(invalid(
            "--auth configures server authentication topology; client mode selects browser OAuth or bearer with --oauth"
        ))
    }
    let raw_url = match args.server_url.as_deref() {
        Some(value) => value.to_string(),
        None if interactive => Input::<String>::with_theme(theme)
            .with_prompt("Labby server URL")
            .interact_text()?,
        None => bail!(invalid(
            "client setup requires --server-url in non-interactive mode"
        )),
    };
    let server = crate::oauth::cli_session::setup_server_url(&raw_url)?;
    let server_url = server.as_str().trim_end_matches('/').to_string();
    let saved_env = installation_root(&invoking_home, std::env::var_os("LABBY_HOME"))?.join(".env");
    let saved = SavedToken::read(&saved_env)?;
    // Startup loads the saved `.env` into this process, so a token is the
    // caller's own only when the variable was set before that. A saved token
    // is used again only for the server it belongs to.
    let known_token = caller_environment("LABBY_MCP_HTTP_TOKEN")
        .or_else(|| saved.token_for(&server_url).map(ToOwned::to_owned));

    let client_auth = match client_auth_for(&server, args.oauth)? {
        Some(auth) => auth,
        None if interactive => match prompt::menu(|| {
            Select::with_theme(theme)
                .with_prompt("Client authentication")
                .items(["Browser sign-in (OAuth)", "Bearer token"])
                .default(0)
                .interact()
        })? {
            1 => ClientAuth::Bearer,
            _ => ClientAuth::OAuth,
        },
        None if known_token.is_some() => ClientAuth::Bearer,
        None => ClientAuth::OAuth,
    };
    validate_client_browser_mode(client_auth, args.no_browser)?;
    let client_bearer_token = if matches!(client_auth, ClientAuth::Bearer) {
        Some(match known_token {
            Some(value) => value,
            None if interactive => Password::with_theme(theme)
                .with_prompt("Bearer token")
                .allow_empty_password(false)
                .interact()?,
            None if saved.token().is_some() => bail!(invalid(format!(
                "bearer client setup requires LABBY_MCP_HTTP_TOKEN in the environment in non-interactive mode; the token saved in {} belongs to another server and is not sent to this one",
                saved_env.display()
            ))),
            None => {
                bail!(invalid(
                    "bearer client setup requires LABBY_MCP_HTTP_TOKEN in non-interactive mode"
                ))
            }
        })
    } else {
        None
    };
    // Before any sign-in, and again when the connection is saved.
    saved.ensure_client_token_replaceable(client_bearer_token.as_deref().unwrap_or(""))?;

    Ok(SetupPlan {
        preserve: PreserveDefaults::default(),
        role: SetupRoleArg::Client,
        deployment: None,
        host: DEFAULT_HOST.to_string(),
        port: DEFAULT_PORT,
        server_url: Some(server_url),
        public_url: None,
        server_auth: None,
        oauth: None,
        client_auth: Some(client_auth),
        client_bearer_token,
        selected_clients: collect_selected_clients(args, interactive, theme)?,
        no_browser: args.no_browser,
        invoking_home,
        invoking_user,
    })
}

/// A nonblank variable that the caller's environment supplied, not `.env`.
fn caller_environment(key: &str) -> Option<String> {
    crate::config::env_key_set_outside_dotenv(key)
        .then(|| std::env::var(key).ok())
        .flatten()
        .filter(|value| !value.trim().is_empty())
}

/// The authentication that `--oauth` or the server's address settles. Browser
/// sign-in needs https, so plain HTTP to this computer leaves the bearer token.
fn client_auth_for(
    server: &url::Url,
    requested: Option<SetupOauthArg>,
) -> Result<Option<ClientAuth>> {
    let https = server.scheme() == "https";
    match requested {
        Some(SetupOauthArg::None) => Ok(Some(ClientAuth::Bearer)),
        Some(_) if !https => bail!(
            "browser sign-in needs an https server address; for a Labby on this computer use --oauth none with LABBY_MCP_HTTP_TOKEN"
        ),
        Some(_) => Ok(Some(ClientAuth::OAuth)),
        None => Ok((!https).then_some(ClientAuth::Bearer)),
    }
}

fn validate_client_browser_mode(auth: ClientAuth, no_browser: bool) -> Result<()> {
    if no_browser && matches!(auth, ClientAuth::OAuth) {
        bail!(invalid(
            "OAuth client setup requires browser authorization; omit --no-browser or use --oauth none with LABBY_MCP_HTTP_TOKEN for bearer authentication"
        ));
    }
    Ok(())
}

fn required_public_url(
    configured: Option<&str>,
    interactive: bool,
    theme: &ColorfulTheme,
    host: &str,
    port: u16,
) -> Result<String> {
    let default = if host == "127.0.0.1" || host == "localhost" {
        format!("http://127.0.0.1:{port}")
    } else {
        String::new()
    };
    let value = match configured {
        Some(value) => value.to_string(),
        None if interactive => Input::<String>::with_theme(theme)
            .with_prompt("Public browser / OAuth URL")
            .with_initial_text(default)
            .interact_text()?,
        None => bail!(invalid(
            "OAuth setup requires --public-url in non-interactive mode"
        )),
    };
    normalize_public_url(&value, true)
}

fn normalize_public_url(raw: &str, oauth: bool) -> Result<String> {
    let url = raw.trim();
    validate_public_url(url, oauth).map_err(|error| {
        invalid(format!(
            "--public-url is not usable: {}",
            error.user_message()
        ))
    })?;
    Ok(url.trim_end_matches('/').to_string())
}

fn google_callback_url(public_url: &str) -> String {
    format!("{}/auth/google/callback", public_url.trim_end_matches('/'))
}

fn print_google_oauth_setup_guidance(public_url: &str) {
    let callback_url = google_callback_url(public_url);
    eprintln!(
        "\nGoogle OAuth setup\n  Google Cloud: https://console.cloud.google.com/auth/clients\n  1. In Google Auth Platform, create an OAuth client of type Web application.\n  2. Add this exact Authorized redirect URI:\n     {callback_url}\n  3. Copy the Client ID and Client secret back into this setup flow.\n\nChatGPT web: Labby must use OAuth and a publicly reachable HTTPS public URL. Bearer-only mode cannot be used for the Labby ChatGPT web connection.\n"
    );
}

/// Check the server's public URL. `oauth` adds the browser sign-in rule that
/// only a loopback origin may use plain HTTP.
fn validate_public_url(raw: &str, oauth: bool) -> Result<(), ToolError> {
    let invalid = |message: String| ToolError::InvalidParam {
        message,
        param: "public_url".into(),
    };
    let url = url::Url::parse(raw).map_err(|error| {
        invalid(format!(
            "public URL is not a valid URL ({error}); use a full URL such as https://labby.example.com"
        ))
    })?;
    let loopback = matches!(url.host(), Some(url::Host::Ipv4(v)) if v.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(v)) if v.is_loopback())
        || matches!(url.host(), Some(url::Host::Domain(v)) if v.eq_ignore_ascii_case("localhost"));
    if url.host().is_none() || !matches!(url.scheme(), "https" | "http") {
        return Err(invalid("public URL must use https:// or http://".into()));
    }
    if oauth && url.scheme() != "https" && !loopback {
        return Err(invalid(
            "public OAuth URL must use HTTPS except for loopback development origins".into(),
        ));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.contains(|c: char| c.is_whitespace() || c.is_control())
    {
        return Err(invalid(
            "public URL must not contain credentials, whitespace, a query, or a fragment".into(),
        ));
    }
    Ok(())
}

fn validate_https_url(raw: &str, label: &str) -> Result<()> {
    let url = url::Url::parse(raw)
        .map_err(|error| invalid(format!("{label} is not a valid URL: {error}")))?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!(invalid(format!(
            "{label} must be an HTTPS URL without credentials, query, or fragment"
        )));
    }
    Ok(())
}

fn refused_host(reason: &str) -> ToolError {
    invalid(format!("--host is not usable: {reason}"))
}

/// Why `raw` cannot be the listen address. The caller names where the value came from.
fn validate_host(raw: &str) -> std::result::Result<String, &'static str> {
    let host = raw.trim();
    if !crate::dispatch::setup::is_bind_host(host) {
        return Err(
            "listen address is not an IP address or a host name; leave out a port or URL scheme",
        );
    }
    Ok(host.to_string())
}

fn prompt_required(
    label: &str,
    env_key: &str,
    interactive: bool,
    theme: &ColorfulTheme,
) -> Result<String> {
    if let Some(value) = std::env::var(env_key).ok().filter(|v| !v.trim().is_empty()) {
        return Ok(value);
    }
    if !interactive {
        bail!(invalid(format!("{label} is required; set {env_key}")));
    }
    Ok(Input::<String>::with_theme(theme)
        .with_prompt(label)
        .validate_with(|value: &String| {
            if value.trim().is_empty() {
                Err("value is required")
            } else {
                Ok(())
            }
        })
        .interact_text()?
        .trim()
        .to_string())
}

fn prompt_secret(
    label: &str,
    env_key: &str,
    interactive: bool,
    theme: &ColorfulTheme,
) -> Result<String> {
    if let Some(value) = std::env::var(env_key).ok().filter(|v| !v.trim().is_empty()) {
        return Ok(value);
    }
    if !interactive {
        bail!(invalid(format!("{label} is required; set {env_key}")));
    }
    Ok(Password::with_theme(theme)
        .with_prompt(label)
        .allow_empty_password(false)
        .interact()?)
}

fn requires_root(plan: &SetupPlan) -> bool {
    cfg!(target_os = "linux")
        && matches!(plan.role, SetupRoleArg::Server)
        && matches!(plan.deployment, Some(SetupDeploymentArg::Native))
}

fn reject_unsupported_privileged_root(plan: &SetupPlan) -> Result<()> {
    if requires_root(plan) && std::env::var_os("LABBY_HOME").is_some_and(|value| !value.is_empty())
    {
        bail!(invalid(
            "native Linux service setup uses /home/labby/.labby for server state and cannot safely write an invoking-user custom LABBY_HOME while elevated; use the default invoking-user state root or configure the client separately as that user"
        ));
    }
    Ok(())
}

fn elevate_and_apply(plan: &SetupPlan) -> Result<ExitCode> {
    let plan_dir = plan.invoking_home.join(".labby");
    std::fs::create_dir_all(&plan_dir)?;
    let mut plan_file = labby_runtime::private_temp::new_in(&plan_dir)?;
    serde_json::to_writer(&mut plan_file, plan)?;
    plan_file.write_all(
        b"
",
    )?;
    plan_file.as_file().sync_all()?;
    let executable = std::env::current_exe().context("resolve current Labby executable")?;
    eprintln!(
        "
Labby needs administrator access to install the native system service."
    );
    let status = Command::new("sudo")
        .arg(executable)
        .arg("setup")
        .arg("--apply-plan")
        .arg(plan_file.path())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("launch sudo for native server installation")?;
    if !status.success() {
        bail!("privileged Labby setup exited with {status}");
    }
    Ok(ExitCode::SUCCESS)
}

async fn apply(mut plan: SetupPlan, format: OutputFormat) -> Result<ExitCode> {
    if matches!(plan.role, SetupRoleArg::Server)
        && matches!(plan.deployment, Some(SetupDeploymentArg::Native))
    {
        #[cfg(target_os = "linux")]
        let root = Path::new(SERVER_ENV)
            .parent()
            .context("server environment has no parent")?
            .to_path_buf();
        #[cfg(not(target_os = "linux"))]
        let root = invoking_installation_root(&plan)?;
        resolve_existing_native_defaults(&mut plan, &root)?;
    }
    let mut result = match plan.role {
        SetupRoleArg::Server => apply_server(&plan).await?,
        SetupRoleArg::Client => apply_client(&plan).await?,
    };
    let handoff = native_browser_handoff(&plan).await;
    let clients = register_selected_clients(&plan).await;
    if let Some(object) = result.as_object_mut() {
        object.insert("browser_handoff".into(), json!(handoff));
        object.insert("selected_clients".into(), clients);
    }
    print(&result, format)?;
    Ok(ExitCode::SUCCESS)
}

async fn register_selected_clients(plan: &SetupPlan) -> serde_json::Value {
    if plan.selected_clients.is_empty() {
        return json!({"status":"not_selected","connected":false});
    }
    if is_unix_root() {
        return json!({"status":"deferred_to_invoking_user","connected":false});
    }
    let root = match invoking_installation_root(plan) {
        Ok(root) => root,
        Err(error) => {
            return json!({"status":"needs_attention","connected":false,"message":error.to_string()});
        }
    };
    let (gateway, _) = match crate::dispatch::setup::client_bridge::saved_connection_identity(&root)
    {
        Ok(identity) => identity,
        Err(error) => {
            return json!({"status":"needs_attention","connected":false,"message":error.to_string()});
        }
    };
    if let Some(requested) = plan.server_url.as_ref() {
        if crate::config::cli::normalize_server(requested)
            .ok()
            .as_deref()
            != Some(gateway.as_str())
        {
            return json!({"status":"needs_attention","connected":false,"message":"Saved client connection does not match the selected gateway"});
        }
    }
    let binary = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            return json!({"status":"needs_attention","connected":false,"message":error.to_string()});
        }
    };
    let results = crate::dispatch::setup::client_registration::register_saved_clients(
        plan.invoking_home.clone(),
        root,
        gateway,
        plan.selected_clients.clone(),
        binary,
    )
    .await;
    json!({"status":"client_use_not_verified","connected":false,"clients":results})
}

async fn native_browser_handoff(plan: &SetupPlan) -> &'static str {
    if !matches!(plan.role, SetupRoleArg::Server)
        || !matches!(plan.deployment, Some(SetupDeploymentArg::Native))
        || plan.no_browser
    {
        return "not_requested";
    }
    if is_unix_root() {
        return "deferred_to_invoking_user";
    }
    let Ok(root) = invoking_installation_root(plan) else {
        return "needs_attention";
    };
    let Some(token) = read_env(&root.join(".env"), "LABBY_MCP_HTTP_TOKEN") else {
        return "needs_attention";
    };
    if token.trim().is_empty() {
        return "not_applicable_to_saved_auth";
    }
    let Some(server) = read_env(&root.join(".env"), "LABBY_SERVER_URL") else {
        return "needs_attention";
    };
    match super::browser_handoff::open(&server, &token).await {
        Ok(()) => "opened",
        Err(_) => {
            eprintln!(
                "Labby is installed. The local browser handoff needs attention; rerun setup to obtain a fresh link."
            );
            "needs_attention"
        }
    }
}

async fn apply_server(plan: &SetupPlan) -> Result<serde_json::Value> {
    let deployment = plan
        .deployment
        .context("server setup requires a deployment backend")?;
    match deployment {
        SetupDeploymentArg::Native => apply_native_server(plan).await,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn apply_native_server(plan: &SetupPlan) -> Result<serde_json::Value> {
    #[cfg(target_os = "linux")]
    {
        if !is_unix_root() {
            bail!("native Linux server setup requires root privileges");
        }
        crate::dispatch::setup::provision::ensure_lab_user()
            .await
            .map_err(|e| anyhow::anyhow!("create Labby service account: {}", e.user_message()))?;
        let env_path = Path::new(SERVER_ENV);
        let token = configure_server_env(env_path, plan)?;
        chown_tree(Path::new("/home/labby/.labby"), "labby")?;
        let executable = std::env::current_exe().context("resolve current Labby executable")?;
        let outcome = crate::dispatch::setup::host_service::install_self_transaction(&executable)
            .await
            .map_err(|e| anyhow::anyhow!("install Labby system service: {}", e.user_message()))?;
        if matches!(resolved_server_auth(plan), SetupAuthArg::Bearer) {
            // Access stores enforce same-user ownership, including during health
            // inspection. Bootstrap with the installed executable as the service
            // account, then refresh the daemon's cached admission state.
            run_status(
                "runuser",
                &[
                    "-u",
                    "labby",
                    "--",
                    "env",
                    "LABBY_HOME=/home/labby/.labby",
                    "/usr/local/bin/labby",
                    "setup",
                    "--bootstrap-static-owner",
                ],
                "bootstrap native static bearer owner",
            )?;
            crate::dispatch::setup::host_service::restart()
                .await
                .map_err(|e| {
                    anyhow::anyhow!("refresh native owner admission: {}", e.user_message())
                })?;
        }
        configure_local_client(plan, token.as_deref())?;
        return Ok(json!({
            "ok": true,
            "role": "server",
            "deployment": "native",
            "service": outcome.message,
            "web": advertised_url(plan),
            "mcp": format!("{}/mcp", advertised_url(plan).trim_end_matches('/')),
            "client_configured": true,
            "local_cli_configured": true,
            "features": "full",
            "installation_complete": true,
            "first_use_status": "not_verified",
            "first_use_checks_required": ["agent_provider", "starter_agent_run", "selected_clients", "discover", "mcp_tool_call"],
        }));
    }
    #[cfg(target_os = "macos")]
    {
        let home_env = invoking_installation_root(plan)?.join(".env");
        let token = configure_server_env(&home_env, plan)?;
        if matches!(resolved_server_auth(plan), SetupAuthArg::Bearer) {
            bootstrap_static_owner_at(
                home_env
                    .parent()
                    .context("server environment has no parent")?,
            )
            .await?;
        }
        install_macos_service(plan)?;
        configure_local_client(plan, token.as_deref())?;
        return Ok(json!({
            "ok": true,
            "role": "server",
            "deployment": "native",
            "persistence": "launch_agent_at_login",
            "web": advertised_url(plan),
            "mcp": format!("{}/mcp", advertised_url(plan).trim_end_matches('/')),
            "features": "full",
            "local_cli_configured": true,
            "installation_complete": true,
            "first_use_status": "not_verified",
            "first_use_checks_required": ["agent_provider", "starter_agent_run", "selected_clients", "discover", "mcp_tool_call"],
        }));
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn apply_native_server(_plan: &SetupPlan) -> Result<serde_json::Value> {
    bail!(
        "native persistent server installation is not yet supported on this operating system; use client mode"
    )
}

#[cfg(target_os = "linux")]
fn run_status(program: &str, args: &[&str], action: &str) -> Result<()> {
    let status = Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("{action}: launch {program}"))?;
    if !status.success() {
        bail!("{action} failed with {status}");
    }
    Ok(())
}

async fn apply_client(plan: &SetupPlan) -> Result<serde_json::Value> {
    let server_url = plan
        .server_url
        .as_deref()
        .context("client setup requires a server URL")?;
    let env_path = invoking_installation_root(plan)?.join(".env");
    // Save the connection only after its sign-in succeeds, so a failed attempt
    // leaves the previous connection usable.
    if matches!(plan.client_auth, Some(ClientAuth::OAuth)) {
        let server = crate::oauth::cli_session::server_url(server_url)?;
        crate::oauth::cli_session::login(&server, None).await?;
    }
    configure_client_env(&env_path, server_url, plan.client_bearer_token.as_deref())?;
    Ok(json!({
        "ok": true,
        "role": "client",
        "server": server_url,
        "auth": match plan.client_auth { Some(ClientAuth::Bearer) => "bearer", _ => "oauth" },
    }))
}

fn configure_client_env(path: &Path, server_url: &str, bearer: Option<&str>) -> Result<()> {
    // Credentials are bound to the selected server and auth mode. An old token
    // must never override OAuth or be forwarded to a newly selected origin, and
    // a connection must never replace the credential of a server in this file.
    let bearer = bearer.unwrap_or("");
    let checked_mtime = env_merge::snapshot_mtime(path);
    SavedToken::read(path)?.ensure_client_token_replaceable(bearer)?;
    merge_env_since(
        path,
        checked_mtime,
        vec![
            EnvEntry::new("LABBY_SERVER_URL", server_url).force(),
            EnvEntry::new("LABBY_MCP_HTTP_TOKEN", bearer).force(),
        ],
    )
}

pub(super) async fn bootstrap_static_owner_at(root: &Path) -> Result<()> {
    use crate::access::{
        AccessRuntime, AccessRuntimeStatus, AccessSetupReason, AccessStore, AccessStoreError,
        BootstrapOwnerInput,
    };

    let paths = crate::installation::InstallationPaths::from_root(root)?;
    let env = paths.dotenv();
    if read_env(&env, "LABBY_AUTH_MODE").as_deref() != Some("bearer")
        || read_env(&env, "LABBY_MCP_HTTP_TOKEN").is_none_or(|token| token.trim().is_empty())
    {
        bail!(
            "static owner setup requires a configured bearer token and bearer authentication mode"
        );
    }
    let runtime = AccessRuntime::initialize(paths.access_db()).await;
    match runtime.status().await {
        AccessRuntimeStatus::Ready => Ok(()),
        AccessRuntimeStatus::Blocked(reason) => bail!(
            "owner setup is blocked ({reason:?}); repair the existing access store before retrying setup"
        ),
        AccessRuntimeStatus::SetupRequired(AccessSetupReason::ProofPending) => bail!(
            "an owner access bootstrap was prepared here but not completed; finish it with `{} --prepare-id <id>` or, with Labby stopped, remove it with `{} --prepare-id <id>`, then run setup again",
            labby_runtime::agent_error::ACCESS_BOOTSTRAP_CONSUME_COMMAND,
            labby_runtime::agent_error::ACCESS_BOOTSTRAP_CLEANUP_COMMAND
        ),
        AccessRuntimeStatus::SetupRequired(_) => {
            let identity = labby_auth::VerifiedIdentity::local_credential(
                labby_auth::Authenticator::StaticBearer,
                "static-bearer:primary",
            )
            .context("construct static bearer owner identity")?;
            let input = BootstrapOwnerInput::new(identity, "Local", "Default")
                .context("construct local owner bootstrap")?;
            let Err(error) = runtime.bootstrap_owner(input).await else {
                return Ok(());
            };
            // The runtime reports an older store as one that was never set up.
            if let Err(AccessStoreError::MigrationApprovalRequired { .. }) =
                AccessStore::open(paths.access_db()).await
            {
                bail!(
                    "the access store was made by an older Labby and must be upgraded first; with Labby stopped, run `labby state access migrate`, then run setup again"
                );
            }
            Err(error).context("bootstrap durable static bearer owner")
        }
    }
}

fn resolved_server_auth(plan: &SetupPlan) -> SetupAuthArg {
    plan.server_auth.unwrap_or_else(|| {
        if plan.oauth.is_some() {
            SetupAuthArg::Both
        } else {
            SetupAuthArg::Bearer
        }
    })
}

/// The settings that a server root holds, before the process environment.
struct SavedServer {
    env: std::collections::BTreeMap<String, String>,
    config: crate::config::LabConfig,
}

fn read_saved_server(root: &Path) -> Result<SavedServer> {
    let raw = crate::config::host_write::read_config_snapshot(&root.join(".env"))
        .map_err(|_| anyhow::anyhow!("cannot safely read existing server environment"))?;
    let mut env = std::collections::BTreeMap::new();
    for entry in dotenvy::from_read_iter(raw.as_bytes()) {
        let (key, value) = entry.map_err(|_| {
            anyhow::anyhow!("existing server environment is invalid; repair it before setup")
        })?;
        env.insert(key, value);
    }
    let config =
        crate::config::load_toml_from_fixed_root(&[root.join("config.toml")]).map_err(|_| {
            anyhow::anyhow!(
                "existing server configuration is invalid or unreadable; repair it before setup"
            )
        })?;
    Ok(SavedServer { env, config })
}

impl SavedServer {
    /// The saved listener. The default replaces a missing value, and one that
    /// setup would refuse.
    fn listener(&self) -> (String, u16) {
        let host = self.host().ok().flatten();
        let port = self.port().ok().flatten();
        (
            host.unwrap_or_else(|| DEFAULT_HOST.to_string()),
            port.unwrap_or(DEFAULT_PORT),
        )
    }

    fn host(&self) -> Result<Option<String>> {
        let saved = self.env.get("LABBY_MCP_HTTP_HOST");
        saved
            .or(self.config.mcp.host.as_ref())
            .map(|host| {
                validate_host(host)
                    .map_err(anyhow::Error::msg)
                    .context("the saved server address cannot be used")
            })
            .transpose()
    }

    fn port(&self) -> Result<Option<u16>> {
        let saved = self.env.get("LABBY_MCP_HTTP_PORT").cloned();
        saved
            .or(self.config.mcp.port.map(|port| port.to_string()))
            .map(|port| {
                port.parse::<u16>()
                    .ok()
                    .filter(|port| *port > 0)
                    .context("existing server port must be between 1 and 65535")
            })
            .transpose()
    }
}

/// Resolve omitted choices from the service's actual state before installing,
/// connecting the local client, or offering a browser handoff.
fn resolve_existing_native_defaults(plan: &mut SetupPlan, root: &Path) -> Result<()> {
    let saved = read_saved_server(root)?;
    let (saved_host, saved_port) = (saved.host(), saved.port());
    let SavedServer { env, config } = saved;
    let value = |key: &str, fallback: Option<String>| env.get(key).cloned().or(fallback);
    if (plan.preserve.host || plan.preserve.port)
        && value("LABBY_MCP_TRANSPORT", config.mcp.transport.clone())
            .is_some_and(|transport| transport != "http")
    {
        bail!(
            "existing server uses another transport; choose explicit HTTP listener settings with --advanced"
        );
    }

    if plan.preserve.host
        && let Some(host) = saved_host?
    {
        plan.host = host;
    }
    if plan.preserve.port
        && let Some(port) = saved_port?
    {
        plan.port = port;
    }
    let auth = config.auth.unwrap_or_default();
    let saved_public_url = value("LABBY_PUBLIC_URL", auth.public_url.clone())
        .filter(|url| plan.preserve.public_url && !url.trim().is_empty());
    if saved_public_url.is_some() {
        plan.public_url.clone_from(&saved_public_url);
    }
    if plan.preserve.auth {
        match value("LABBY_AUTH_MODE", auth.mode.clone()).as_deref() {
            None | Some("bearer") => {}
            Some("oauth") => {
                let required = |key: &str, fallback: Option<String>| {
                    value(key, fallback)
                    .filter(|value| !value.trim().is_empty())
                    .with_context(|| format!("existing OAuth configuration is missing {key}; repair it before setup"))
                };
                let admin_email = required("LABBY_AUTH_ADMIN_EMAIL", auth.admin_email.clone())?;
                plan.oauth = Some(
                    match required("LABBY_AUTH_PROVIDER", auth.provider.clone())?.as_str() {
                        "google" => OAuthConfig::Google {
                            client_id: required(
                                "LABBY_GOOGLE_CLIENT_ID",
                                auth.google_client_id.clone(),
                            )?,
                            client_secret: required(
                                "LABBY_GOOGLE_CLIENT_SECRET",
                                auth.google_client_secret.clone(),
                            )?,
                            admin_email,
                        },
                        "authelia" => OAuthConfig::Authelia {
                            issuer_url: required(
                                "LABBY_AUTHELIA_ISSUER_URL",
                                auth.authelia_issuer_url.clone(),
                            )?,
                            client_id: required(
                                "LABBY_AUTHELIA_CLIENT_ID",
                                auth.authelia_client_id.clone(),
                            )?,
                            client_secret: required(
                                "LABBY_AUTHELIA_CLIENT_SECRET",
                                auth.authelia_client_secret.clone(),
                            )?,
                            admin_email,
                        },
                        _ => {
                            bail!(
                                "setup does not manage this OAuth provider; change its settings by hand"
                            )
                        }
                    },
                );
                plan.server_auth = Some(
                    if env
                        .get("LABBY_MCP_HTTP_TOKEN")
                        .is_some_and(|token| !token.trim().is_empty())
                    {
                        SetupAuthArg::Both
                    } else {
                        SetupAuthArg::OAuth
                    },
                );
                if plan.public_url.is_none() {
                    bail!("existing OAuth configuration needs a public URL");
                }
            }
            Some(_) => bail!("existing authentication mode is unsupported; repair it before setup"),
        }
    }
    // The rule depends on the authentication mode resolved above.
    if let Some(url) = plan.public_url.as_deref() {
        let checked = validate_public_url(url, plan.oauth.is_some());
        if saved_public_url.is_some() {
            checked.with_context(|| {
                if env.contains_key("LABBY_PUBLIC_URL") {
                    format!(
                        "LABBY_PUBLIC_URL in {} is invalid; correct it there or pass --public-url",
                        root.join(".env").display()
                    )
                } else {
                    format!(
                        "auth.public_url in {} is invalid; correct it there or pass --public-url",
                        root.join("config.toml").display()
                    )
                }
            })?;
        } else {
            checked?;
        }
    }
    Ok(())
}

fn server_address(plan: &SetupPlan) -> ServerAddress {
    ServerAddress {
        host: Some(plan.host.clone()),
        port: Some(plan.port),
        public_url: plan.public_url.clone(),
    }
}

fn accepts_static_token(plan: &SetupPlan) -> bool {
    matches!(
        resolved_server_auth(plan),
        SetupAuthArg::Bearer | SetupAuthArg::Both
    )
}

/// Configuration-only setup leaves `LABBY_SERVER_URL` alone, so it must not
/// give this server's token to a file that connects to another server.
fn ensure_no_other_connection(path: &Path, plan: &SetupPlan) -> Result<()> {
    let saved = SavedToken::read(path)?;
    if let Some(url) = saved.other_server(&server_address(plan), accepts_static_token(plan)) {
        return Err(ToolError::Sdk {
            sdk_kind: "conflict".into(),
            message: saved.other_server_message(url),
        }
        .into());
    }
    Ok(())
}

/// Blank entries for every setting of the sign-in providers that `oauth` does
/// not select. A blank value also overrides one in `config.toml`. A variable
/// that `config.toml` names is kept: another feature reads it, such as an
/// upstream whose `client_secret_env` is the Google client secret.
fn unused_provider_entries(root: &Path, oauth: Option<&OAuthConfig>) -> Result<Vec<EnvEntry>> {
    use labby_auth::config::InboundProviderKind;

    let selected = oauth.map(|oauth| match oauth {
        OAuthConfig::Google { .. } => InboundProviderKind::Google,
        OAuthConfig::Authelia { .. } => InboundProviderKind::Authelia,
    });
    let config = crate::config::host_write::read_config_snapshot(&root.join("config.toml"))
        .map_err(|_| anyhow::anyhow!("cannot safely read existing server configuration"))?
        .parse::<toml::Table>()
        .map_err(|_| {
            anyhow::anyhow!("existing server configuration is invalid; repair it before setup")
        })?;
    Ok(InboundProviderKind::ALL
        .into_iter()
        .filter(|provider| Some(*provider) != selected)
        .flat_map(crate::config::provider_settings)
        .filter(|key| !config.values().any(|value| names_variable(value, key)))
        .map(|key| EnvEntry::new(*key, "").force())
        .collect())
}

/// Whether a configuration value is, or holds, the name of the variable `key`.
fn names_variable(value: &toml::Value, key: &str) -> bool {
    match value {
        toml::Value::String(name) => name == key,
        toml::Value::Array(values) => values.iter().any(|value| names_variable(value, key)),
        toml::Value::Table(table) => table.values().any(|value| names_variable(value, key)),
        _ => false,
    }
}

fn configure_server_env(path: &Path, plan: &SetupPlan) -> Result<Option<String>> {
    // The access store requires an owner-only state directory. Environment
    // merges protect individual files but create new parents with the umask.
    let root = path.parent().context("server environment has no parent")?;
    let paths = crate::installation::InstallationPaths::from_root(root)?;
    std::fs::create_dir_all(paths.root())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(paths.root(), std::fs::Permissions::from_mode(0o700))?;
    }
    // Do not run the generic bearer bootstrap here. This function already
    // owns the complete server environment plan, and OAuth-only setup must
    // never mint a throwaway static credential just to clear it immediately.
    // env_merge creates a missing .env with the same owner-only guarantees.
    let auth = resolved_server_auth(plan);
    match (auth, plan.oauth.as_ref()) {
        (SetupAuthArg::Bearer, None) | (SetupAuthArg::OAuth | SetupAuthArg::Both, Some(_)) => {}
        (SetupAuthArg::Bearer, Some(_)) => {
            bail!("bearer-only server plan cannot contain an OAuth provider")
        }
        (SetupAuthArg::OAuth | SetupAuthArg::Both, None) => {
            bail!("OAuth server plan requires exactly one OAuth provider")
        }
    }

    let saved = SavedToken::read(path)?;
    // A managed installation takes over a file that connects to another
    // server: it gets a token of its own, and the address moves with it.
    let takes_over = saved
        .other_server(&server_address(plan), accepts_static_token(plan))
        .is_some();
    let token = accepts_static_token(plan).then(|| {
        saved.token().filter(|_| !takes_over).map_or_else(
            crate::dispatch::setup::generate_mcp_token,
            ToOwned::to_owned,
        )
    });
    let mut entries = vec![
        EnvEntry::new("LABBY_MCP_HTTP_TOKEN", token.as_deref().unwrap_or("")).force(),
        EnvEntry::new("LABBY_MCP_TRANSPORT", "http").force(),
        EnvEntry::new("LABBY_MCP_HTTP_HOST", plan.host.clone()).force(),
        EnvEntry::new("LABBY_MCP_HTTP_PORT", plan.port.to_string()).force(),
    ];
    if takes_over {
        entries.push(EnvEntry::new("LABBY_SERVER_URL", advertised_url(plan)).force());
    }
    if let Some(public_url) = plan.public_url.as_deref() {
        entries.push(EnvEntry::new("LABBY_PUBLIC_URL", public_url).force());
    }
    match plan.oauth.as_ref() {
        None => entries.extend([
            EnvEntry::new("LABBY_AUTH_MODE", "bearer").force(),
            EnvEntry::new("LABBY_AUTH_PROVIDER", "").force(),
            EnvEntry::new("LABBY_AUTH_ADMIN_EMAIL", "").force(),
        ]),
        Some(OAuthConfig::Google {
            client_id,
            client_secret,
            admin_email,
        }) => {
            entries.extend([
                EnvEntry::new("LABBY_AUTH_MODE", "oauth").force(),
                EnvEntry::new("LABBY_AUTH_PROVIDER", "google").force(),
                EnvEntry::new("LABBY_AUTH_ADMIN_EMAIL", admin_email).force(),
                EnvEntry::new("LABBY_GOOGLE_CLIENT_ID", client_id).force(),
                EnvEntry::new("LABBY_GOOGLE_CLIENT_SECRET", client_secret).force(),
            ]);
        }
        Some(OAuthConfig::Authelia {
            issuer_url,
            client_id,
            client_secret,
            admin_email,
        }) => {
            entries.extend([
                EnvEntry::new("LABBY_AUTH_MODE", "oauth").force(),
                EnvEntry::new("LABBY_AUTH_PROVIDER", "authelia").force(),
                EnvEntry::new("LABBY_AUTH_ADMIN_EMAIL", admin_email).force(),
                EnvEntry::new("LABBY_AUTHELIA_ISSUER_URL", issuer_url).force(),
                EnvEntry::new("LABBY_AUTHELIA_CLIENT_ID", client_id).force(),
                EnvEntry::new("LABBY_AUTHELIA_CLIENT_SECRET", client_secret).force(),
            ]);
        }
    }
    entries.extend(unused_provider_entries(paths.root(), plan.oauth.as_ref())?);
    merge_env(path, entries)?;
    crate::dispatch::setup::ensure_oauth_encryption_key_at(path)
        .map_err(|e| anyhow::anyhow!("provision OAuth encryption key: {}", e.user_message()))?;
    Ok(token)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn configure_local_client(plan: &SetupPlan, token: Option<&str>) -> Result<()> {
    let root = invoking_installation_root(plan)?;
    if is_unix_root()
        && plan.invoking_user.is_some()
        && std::env::var_os("LABBY_HOME").is_some_and(|value| !value.is_empty())
    {
        bail!(
            "configure a custom LABBY_HOME client as the invoking user, not through elevated setup"
        );
    }
    let env = root.join(".env");
    let server = advertised_url(plan);
    merge_env(
        &env,
        vec![
            EnvEntry::new("LABBY_SERVER_URL", server).force(),
            EnvEntry::new("LABBY_MCP_HTTP_TOKEN", token.unwrap_or("")).force(),
        ],
    )?;
    if is_unix_root()
        && let Some(user) = plan.invoking_user.as_deref()
    {
        chown_tree(&root, user)?;
    }
    Ok(())
}

/// Resolve the invoking account's state separately from the Linux service
/// account. An explicit LABBY_HOME must govern every invoking-user write.
fn invoking_installation_root(plan: &SetupPlan) -> Result<PathBuf> {
    installation_root(&plan.invoking_home, std::env::var_os("LABBY_HOME"))
}

fn installation_root(
    invoking_home: &Path,
    selected_root: Option<std::ffi::OsString>,
) -> Result<PathBuf> {
    let root = selected_root
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| invoking_home.join(".labby"));
    Ok(crate::installation::InstallationPaths::from_root(root)
        .context("resolve invoking user's Labby installation root")?
        .root()
        .to_path_buf())
}

fn merge_env(path: &Path, entries: Vec<EnvEntry>) -> Result<()> {
    merge_env_since(path, env_merge::snapshot_mtime(path), entries)
}

/// Merge only while `path` is unchanged since `expected_mtime` was taken.
fn merge_env_since(
    path: &Path,
    expected_mtime: Option<std::time::SystemTime>,
    entries: Vec<EnvEntry>,
) -> Result<()> {
    env_merge::merge(
        path,
        MergeRequest {
            entries,
            force: false,
            expected_mtime,
        },
    )
    .map_err(|e| anyhow::anyhow!("update {}: {e}", path.display()))?;
    Ok(())
}

fn read_env(path: &Path, key: &str) -> Option<String> {
    let raw = crate::config::host_write::read_config_snapshot(path).ok()?;
    let entries = dotenvy::from_read_iter(raw.as_bytes())
        .collect::<std::result::Result<std::collections::BTreeMap<_, _>, _>>()
        .ok()?;
    entries.get(key).cloned()
}

#[cfg(target_os = "macos")]
fn install_macos_service(plan: &SetupPlan) -> Result<()> {
    let mut script = tempfile::NamedTempFile::new()?;
    script.write_all(MACOS_SERVICE_INSTALLER.as_bytes())?;
    script.as_file().sync_all()?;
    let executable = std::env::current_exe()?;
    let status = Command::new("bash")
        .arg(script.path())
        .arg("install")
        .env("LABBY_SERVICE_BIN", &executable)
        .env("LABBY_SERVICE_HOST", &plan.host)
        .env("LABBY_SERVICE_PORT", plan.port.to_string())
        .env("LABBY_HOME", invoking_installation_root(plan)?)
        .status()?;
    if !status.success() {
        bail!("macOS service installer exited with {status}");
    }
    Ok(())
}

fn advertised_url(plan: &SetupPlan) -> String {
    if let Some(url) = plan.public_url.as_deref() {
        return url.trim_end_matches('/').to_string();
    }
    let host = if plan.host == "0.0.0.0" || plan.host == "::" {
        "127.0.0.1"
    } else {
        plan.host.as_str()
    };
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("http://[{host}]:{}", plan.port)
    } else {
        format!("http://{host}:{}", plan.port)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn chown_tree(path: &Path, user: &str) -> Result<()> {
    let status = Command::new("chown")
        .arg("-R")
        .arg(user)
        .arg(path)
        .status()?;
    if !status.success() {
        bail!(
            "failed to restore ownership of {} to {user}",
            path.display()
        );
    }
    Ok(())
}

fn redacted_plan(plan: &SetupPlan) -> serde_json::Value {
    json!({
        "role": plan.role,
        "deployment": plan.deployment,
        "host": plan.host,
        "port": plan.port,
        "server_url": plan.server_url,
        "public_url": plan.public_url,
        "server_auth": plan.server_auth,
        "oauth": plan.oauth.as_ref().map(|provider| match provider { OAuthConfig::Google { .. } => "google", OAuthConfig::Authelia { .. } => "authelia" }),
        "client_auth": plan.client_auth,
        "selected_clients": plan.selected_clients,
        "no_browser": plan.no_browser,
    })
}

fn print_banner() {
    eprintln!(
        r"
  _          _     _
 | |    __ _| |__ | |__  _   _
 | |   / _` | '_ \| '_ \| | | |
 | |__| (_| | |_) | |_) | |_| |
 |_____\__,_|_.__/|_.__/ \__, |
                         |___/

  One setup. Every interface.
"
    );
}

#[cfg(test)]
#[path = "onboarding_address_tests.rs"]
mod address_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn server_plan(home: PathBuf) -> SetupPlan {
        SetupPlan {
            preserve: PreserveDefaults::default(),
            role: SetupRoleArg::Server,
            deployment: Some(SetupDeploymentArg::Native),
            host: DEFAULT_HOST.into(),
            port: DEFAULT_PORT,
            server_url: None,
            public_url: None,
            server_auth: Some(SetupAuthArg::Bearer),
            oauth: None,
            client_auth: None,
            client_bearer_token: None,
            selected_clients: Vec::new(),
            no_browser: true,
            invoking_home: home,
            invoking_user: Some("operator".into()),
        }
    }

    #[test]
    fn omitted_native_choices_preserve_existing_oauth_and_listener() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join(".env"), "LABBY_MCP_HTTP_HOST=192.0.2.20\nLABBY_MCP_HTTP_PORT=9321\nLABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=google\nLABBY_PUBLIC_URL=https://labby.example.com\nLABBY_GOOGLE_CLIENT_ID=existing-id\nLABBY_GOOGLE_CLIENT_SECRET=existing-secret\nLABBY_AUTH_ADMIN_EMAIL=admin@example.com\n").unwrap();
        let mut plan = server_plan(root.to_path_buf());
        plan.preserve = PreserveDefaults {
            host: true,
            port: true,
            auth: true,
            public_url: true,
        };
        resolve_existing_native_defaults(&mut plan, root).unwrap();
        assert_eq!(plan.host, "192.0.2.20");
        assert_eq!(plan.port, 9321);
        assert!(matches!(plan.server_auth, Some(SetupAuthArg::OAuth)));
        assert_eq!(
            plan.public_url.as_deref(),
            Some("https://labby.example.com")
        );
        assert!(
            configure_server_env(&root.join(".env"), &plan)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            read_env(&root.join(".env"), "LABBY_GOOGLE_CLIENT_SECRET").as_deref(),
            Some("existing-secret")
        );
    }

    #[test]
    fn a_login_that_setup_does_not_manage_is_not_called_broken() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(
            root.join(".env"),
            "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=oidc\nLABBY_PUBLIC_URL=https://labby.example.com\nLABBY_AUTH_ADMIN_EMAIL=admin@example.com\n",
        )
        .unwrap();
        let mut plan = server_plan(root.to_path_buf());
        plan.preserve.auth = true;
        let error = resolve_existing_native_defaults(&mut plan, root).unwrap_err();
        assert!(error.to_string().contains("by hand"), "{error}");
    }

    #[test]
    fn saved_toml_listener_and_environment_precedence_are_preserved() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("config.toml"),
            "[mcp]\nhost = '192.0.2.30'\nport = 9345\n",
        )
        .unwrap();
        std::fs::write(temp.path().join(".env"), "LABBY_MCP_HTTP_PORT=9456\n").unwrap();
        let mut plan = server_plan(temp.path().to_path_buf());
        plan.preserve = PreserveDefaults {
            host: true,
            port: true,
            auth: true,
            public_url: true,
        };
        resolve_existing_native_defaults(&mut plan, temp.path()).unwrap();
        assert_eq!(plan.host, "192.0.2.30");
        assert_eq!(plan.port, 9456);
    }

    #[test]
    fn explicit_native_choices_override_existing_configuration() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join(".env"),
            "LABBY_MCP_HTTP_HOST=192.0.2.20\nLABBY_MCP_HTTP_PORT=9321\nLABBY_AUTH_MODE=oauth\n",
        )
        .unwrap();
        let mut plan = server_plan(temp.path().to_path_buf());
        resolve_existing_native_defaults(&mut plan, temp.path()).unwrap();
        assert_eq!(plan.host, DEFAULT_HOST);
        assert_eq!(plan.port, DEFAULT_PORT);
        assert!(matches!(plan.server_auth, Some(SetupAuthArg::Bearer)));
    }

    #[test]
    fn invalid_existing_environment_fails_before_reconfiguration() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".env");
        std::fs::write(&path, "LABBY_AUTH_MODE='unterminated").unwrap();
        let mut plan = server_plan(temp.path().to_path_buf());
        assert!(resolve_existing_native_defaults(&mut plan, temp.path()).is_err());
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "LABBY_AUTH_MODE='unterminated"
        );
    }

    #[test]
    fn fresh_local_setup_avoids_occupied_ports_and_retains_existing_target() {
        let directory = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind((DEFAULT_HOST, 0)).unwrap();
        let preferred = listener.local_addr().unwrap().port();
        let selected = fresh_local_port(preferred, directory.path()).unwrap();
        assert_ne!(selected, preferred);
        assert_ne!(selected, 0);
        std::fs::write(directory.path().join("config.toml"), "").unwrap();
        assert_eq!(
            fresh_local_port(preferred, directory.path()).unwrap(),
            preferred
        );
    }

    #[tokio::test]
    async fn client_setup_writes_the_server_url() {
        let home = tempfile::tempdir().unwrap();
        let plan = SetupPlan {
            preserve: PreserveDefaults::default(),
            role: SetupRoleArg::Client,
            deployment: None,
            host: DEFAULT_HOST.into(),
            port: DEFAULT_PORT,
            server_url: Some("http://127.0.0.1:8765".into()),
            public_url: None,
            server_auth: None,
            oauth: None,
            client_auth: Some(ClientAuth::Bearer),
            client_bearer_token: Some("client-token".into()),
            selected_clients: Vec::new(),
            no_browser: true,
            invoking_home: home.path().to_path_buf(),
            invoking_user: None,
        };
        let result = apply_client(&plan).await.unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["role"], "client");
        assert_eq!(
            read_env(&home.path().join(".labby/.env"), "LABBY_SERVER_URL").as_deref(),
            Some("http://127.0.0.1:8765")
        );
    }

    /// The privileged `--apply-plan` child runs `chown -R` over the invoking
    /// user's `.labby`. Those values come from a plan file the unprivileged
    /// parent wrote, so the child must take the identity from sudo's own
    /// record instead and refuse a plan that disagrees with it.
    #[cfg(unix)]
    #[test]
    fn apply_plan_rederives_invoking_identity_from_sudo_user() {
        let account = nix::unistd::User::from_uid(nix::unistd::Uid::current())
            .unwrap()
            .unwrap();
        if account.uid.is_root() {
            // A root test process cannot model a delegated invoking account.
            return;
        }
        let uid = account.uid.as_raw().to_string();
        let mut plan = server_plan(account.dir.clone());
        plan.invoking_user = Some(account.name.clone());

        // The plan agrees with sudo: the applied identity is sudo's.
        let verified = rederive_invoking_identity(
            plan.clone(),
            Some(&uid),
            Some(&account.name),
            Some(PathBuf::from("/root")),
        )
        .unwrap();
        assert_eq!(
            verified.invoking_user.as_deref(),
            Some(account.name.as_str())
        );
        assert_eq!(verified.invoking_home, account.dir);

        // A plan that points the privileged chown elsewhere is refused.
        let mut elsewhere = plan.clone();
        elsewhere.invoking_home = PathBuf::from("/srv/elsewhere");
        let error = rederive_invoking_identity(elsewhere, Some(&uid), Some(&account.name), None)
            .unwrap_err();
        assert!(error.to_string().contains("disagrees"), "{error:#}");
        let mut other_user = plan.clone();
        other_user.invoking_user = Some("someone-else".into());
        assert!(
            rederive_invoking_identity(other_user, Some(&uid), Some(&account.name), None).is_err()
        );

        // SUDO_USER must name the SUDO_UID account.
        assert!(
            rederive_invoking_identity(plan.clone(), Some(&uid), Some("someone-else"), None)
                .is_err()
        );

        // Without sudo's record there is no delegated identity to apply.
        assert!(
            rederive_invoking_identity(plan, None, None, Some(PathBuf::from("/root"))).is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn externally_elevated_setup_uses_account_home_instead_of_root_home() {
        let account = nix::unistd::User::from_uid(nix::unistd::Uid::current())
            .unwrap()
            .unwrap();
        assert_eq!(
            invoking_home_for(true, Some(&account.name), Some(PathBuf::from("/root"))).unwrap(),
            account.dir
        );
        assert_eq!(
            invoking_home_for(
                false,
                Some(&account.name),
                Some(PathBuf::from("/custom-home"))
            )
            .unwrap(),
            PathBuf::from("/custom-home")
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_client_setup_uses_the_current_user_home() {
        let home = PathBuf::from(r"C:\Users\operator");
        assert!(!is_unix_root());
        assert_eq!(
            invoking_home_for(false, None, Some(home.clone())).unwrap(),
            home
        );
        assert!(invoking_home_for(false, None, None).is_err());
    }

    #[test]
    fn no_browser_refuses_oauth_before_client_configuration() {
        assert!(validate_client_browser_mode(ClientAuth::OAuth, true).is_err());
        assert!(validate_client_browser_mode(ClientAuth::OAuth, false).is_ok());
        assert!(validate_client_browser_mode(ClientAuth::Bearer, true).is_ok());
    }

    #[test]
    fn switching_to_oauth_clears_bearer_from_previous_origin() {
        let directory = tempfile::tempdir().unwrap();
        let env = directory.path().join(".env");
        configure_client_env(&env, "https://a.example", Some("server-a-secret")).unwrap();
        configure_client_env(&env, "https://b.example", None).unwrap();
        assert_eq!(
            read_env(&env, "LABBY_SERVER_URL").as_deref(),
            Some("https://b.example")
        );
        assert_eq!(read_env(&env, "LABBY_MCP_HTTP_TOKEN").as_deref(), Some(""));
        configure_client_env(&env, "https://c.example", Some("server-c-secret")).unwrap();
        assert_eq!(
            read_env(&env, "LABBY_MCP_HTTP_TOKEN").as_deref(),
            Some("server-c-secret")
        );
    }

    #[test]
    fn managed_server_taking_over_a_client_env_gets_its_own_token_and_address() {
        for connection in [
            "LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=token-a\n",
            "LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=\n",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            let env = root.join(".env");
            std::fs::write(&env, connection).unwrap();
            let token = configure_server_env(&env, &server_plan(root)).unwrap();
            let token = token.expect("bearer token");
            assert_eq!(token.len(), 64);
            assert_eq!(
                read_env(&env, "LABBY_MCP_HTTP_TOKEN").as_deref(),
                Some(token.as_str())
            );
            assert_eq!(
                read_env(&env, "LABBY_SERVER_URL").as_deref(),
                Some("http://127.0.0.1:8765")
            );
            // The next run keeps both.
            let again = configure_server_env(&env, &server_plan(env.parent().unwrap().into()));
            assert_eq!(again.unwrap().as_deref(), Some(token.as_str()));
        }
    }

    #[test]
    fn a_preserved_oauth_mode_keeps_the_https_rule_for_a_new_public_url() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join(".env"), "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=google\nLABBY_GOOGLE_CLIENT_ID=id\nLABBY_GOOGLE_CLIENT_SECRET=secret\nLABBY_AUTH_ADMIN_EMAIL=admin@example.com\n").unwrap();
        let mut plan = server_plan(root.to_path_buf());
        plan.preserve.auth = true;
        plan.public_url = Some("http://labby.internal:8765".into());
        assert!(resolve_existing_native_defaults(&mut plan, root).is_err());
        plan.oauth = None;
        plan.public_url = Some("https://labby.example.com".into());
        assert!(resolve_existing_native_defaults(&mut plan, root).is_ok());
    }

    #[test]
    fn oauth_only_server_env_clears_static_bearer() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let mut plan = server_plan(root.clone());
        plan.server_auth = Some(SetupAuthArg::OAuth);
        plan.public_url = Some("https://labby.example.com".into());
        plan.oauth = Some(OAuthConfig::Google {
            client_id: "client-id".into(),
            client_secret: "client-secret".into(),
            admin_email: "admin@example.com".into(),
        });

        let token = configure_server_env(&root.join(".env"), &plan).unwrap();
        assert!(token.is_none());
        assert_eq!(
            read_env(&root.join(".env"), "LABBY_AUTH_MODE").as_deref(),
            Some("oauth")
        );
        assert_eq!(
            read_env(&root.join(".env"), "LABBY_AUTH_PROVIDER").as_deref(),
            Some("google")
        );
        assert_eq!(
            read_env(&root.join(".env"), "LABBY_MCP_HTTP_TOKEN").as_deref(),
            Some("")
        );
        for entry in std::fs::read_dir(&root).unwrap().filter_map(Result::ok) {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(".env.bak.") {
                assert_eq!(
                    read_env(&entry.path(), "LABBY_MCP_HTTP_TOKEN").as_deref(),
                    Some(""),
                    "fresh OAuth-only setup must never retain a generated bearer in its backup"
                );
            }
        }
    }

    #[test]
    fn client_plan_refuses_server_auth_topology() {
        let args = SetupArgs {
            role: Some(SetupRoleArg::Client),
            auth: Some(SetupAuthArg::OAuth),
            server_url: Some("https://labby.example.com".into()),
            yes: true,
            ..SetupArgs::default()
        };
        let error = collect_client_plan(
            &args,
            false,
            &ColorfulTheme::default(),
            PathBuf::from("/tmp/operator"),
            Some("operator".into()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("server authentication topology"));
    }

    #[test]
    fn oauth_plus_bearer_server_env_generates_break_glass_token() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let mut plan = server_plan(root.clone());
        plan.server_auth = Some(SetupAuthArg::Both);
        plan.public_url = Some("https://labby.example.com".into());
        plan.oauth = Some(OAuthConfig::Google {
            client_id: "client-id".into(),
            client_secret: "client-secret".into(),
            admin_email: "admin@example.com".into(),
        });

        let token = configure_server_env(&root.join(".env"), &plan)
            .unwrap()
            .expect("break-glass token");
        assert_eq!(token.len(), 64);
        assert_eq!(
            read_env(&root.join(".env"), "LABBY_MCP_HTTP_TOKEN").as_deref(),
            Some(token.as_str())
        );
        assert_eq!(
            read_env(&root.join(".env"), "LABBY_AUTH_MODE").as_deref(),
            Some("oauth")
        );
    }

    #[test]
    fn a_malformed_oauth_encryption_key_is_reported_in_plain_words() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let env = root.join(".env");
        std::fs::write(&env, "LABBY_TOKEN_ENCRYPTION_KEY=short\n").unwrap();
        let mut plan = server_plan(root);
        plan.server_auth = Some(SetupAuthArg::OAuth);
        plan.public_url = Some("https://labby.example.com".into());
        plan.oauth = Some(OAuthConfig::Google {
            client_id: "google-client-id".into(),
            client_secret: "google-client-secret".into(),
            admin_email: "google-admin@example.com".into(),
        });
        assert_eq!(
            configure_server_env(&env, &plan).unwrap_err().to_string(),
            "provision OAuth encryption key: LABBY_TOKEN_ENCRYPTION_KEY is invalid; \
             refusing to restart OAuth service"
        );
    }

    #[test]
    fn switching_server_from_oauth_to_bearer_clears_provider_credentials() {
        for (provider, oauth) in [
            (
                "google",
                OAuthConfig::Google {
                    client_id: "google-client-id".into(),
                    client_secret: "google-client-secret".into(),
                    admin_email: "google-admin@example.com".into(),
                },
            ),
            (
                "authelia",
                OAuthConfig::Authelia {
                    issuer_url: "https://auth.example.com".into(),
                    client_id: "authelia-client-id".into(),
                    client_secret: "authelia-client-secret".into(),
                    admin_email: "authelia-admin@example.com".into(),
                },
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            let env = root.join(".env");
            let mut oauth_plan = server_plan(root.clone());
            oauth_plan.server_auth = Some(SetupAuthArg::OAuth);
            oauth_plan.public_url = Some("https://labby.example.com".into());
            oauth_plan.oauth = Some(oauth);
            configure_server_env(&env, &oauth_plan).unwrap();
            assert_eq!(
                read_env(&env, "LABBY_AUTH_PROVIDER").as_deref(),
                Some(provider)
            );

            let token = configure_server_env(&env, &server_plan(root.clone()))
                .unwrap()
                .expect("bearer token");
            assert_eq!(token.len(), 64);
            assert_eq!(read_env(&env, "LABBY_AUTH_MODE").as_deref(), Some("bearer"));
            for key in [
                "LABBY_AUTH_PROVIDER",
                "LABBY_AUTH_ADMIN_EMAIL",
                "LABBY_GOOGLE_CLIENT_ID",
                "LABBY_GOOGLE_CLIENT_SECRET",
                "LABBY_AUTHELIA_ISSUER_URL",
                "LABBY_AUTHELIA_CLIENT_ID",
                "LABBY_AUTHELIA_CLIENT_SECRET",
            ] {
                assert_eq!(
                    read_env(&env, key).as_deref(),
                    Some(""),
                    "{key} must be cleared when OAuth is disabled"
                );
            }
        }
    }

    /// Every setting of each sign-in provider, as an operator can have it in `.env`.
    const PROVIDER_ENV: [(&str, &[(&str, &str)]); 4] = [
        (
            "google",
            &[
                ("LABBY_GOOGLE_CLIENT_ID", "google-client-id"),
                ("LABBY_GOOGLE_CLIENT_SECRET", "google-client-secret"),
                (
                    "LABBY_GOOGLE_CALLBACK_URL",
                    "https://app.example.com/auth/google/callback",
                ),
                ("LABBY_GOOGLE_CALLBACK_PATH", "/auth/google/callback"),
                ("LABBY_GOOGLE_SCOPES", "openid,email"),
            ],
        ),
        (
            "authelia",
            &[
                ("LABBY_AUTHELIA_ISSUER_URL", "https://auth.example.com"),
                ("LABBY_AUTHELIA_CLIENT_ID", "authelia-client-id"),
                ("LABBY_AUTHELIA_CLIENT_SECRET", "authelia-client-secret"),
                (
                    "LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN",
                    "https://auth.example.com",
                ),
                ("LABBY_AUTHELIA_CA_CERT_PATH", "/etc/labby/authelia-ca.pem"),
            ],
        ),
        (
            "linear",
            &[
                ("LABBY_LINEAR_CLIENT_ID", "linear-client-id"),
                (
                    "LABBY_LINEAR_WORKSPACE_ID",
                    "2a5332a8-b7a7-465e-aaae-fc59f8e65566",
                ),
                ("LABBY_LINEAR_MCP_UPSTREAM", "linear"),
            ],
        ),
        (
            "oidc",
            &[
                ("LABBY_OIDC_ISSUER_URL", "https://login.example.com"),
                ("LABBY_OIDC_CLIENT_ID", "oidc-client-id"),
            ],
        ),
    ];

    #[test]
    fn switching_sign_in_clears_every_other_provider_and_nothing_else() {
        const OTHER_ENV: &str = "LABBY_LINEAR_WEBHOOK_SECRET=webhook-secret\nLINEAR_API_KEY=linear-api-key\nGOOGLE_API_KEY=google-api-key\n";
        let admin_email = || "admin@example.com".to_string();
        for (target, oauth) in [
            (None, None),
            (
                Some("google"),
                Some(OAuthConfig::Google {
                    client_id: "google-client-id".into(),
                    client_secret: "google-client-secret".into(),
                    admin_email: admin_email(),
                }),
            ),
            (
                Some("authelia"),
                Some(OAuthConfig::Authelia {
                    issuer_url: "https://auth.example.com".into(),
                    client_id: "authelia-client-id".into(),
                    client_secret: "authelia-client-secret".into(),
                    admin_email: admin_email(),
                }),
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            let env = root.join(".env");
            let mut before = format!(
                "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=oidc\nLABBY_AUTH_ADMIN_EMAIL=admin@example.com\nLABBY_PUBLIC_URL=https://labby.example.com\n{OTHER_ENV}"
            );
            for (key, value) in PROVIDER_ENV.iter().flat_map(|(_, settings)| *settings) {
                before.push_str(&format!("{key}={value}\n"));
            }
            std::fs::write(&env, &before).unwrap();

            let mut plan = server_plan(root.clone());
            if oauth.is_some() {
                plan.server_auth = Some(SetupAuthArg::OAuth);
                plan.public_url = Some("https://labby.example.com".into());
            }
            plan.oauth = oauth;
            configure_server_env(&env, &plan).unwrap();

            for (provider, settings) in PROVIDER_ENV {
                for (key, value) in settings {
                    let expected = if Some(provider) == target { *value } else { "" };
                    assert_eq!(
                        read_env(&env, key).as_deref(),
                        Some(expected),
                        "{key} after switching to {target:?}"
                    );
                }
            }
            for (key, value) in [
                ("LABBY_PUBLIC_URL", "https://labby.example.com"),
                ("LABBY_LINEAR_WEBHOOK_SECRET", "webhook-secret"),
                ("LINEAR_API_KEY", "linear-api-key"),
                ("GOOGLE_API_KEY", "google-api-key"),
            ] {
                assert_eq!(
                    read_env(&env, key).as_deref(),
                    Some(value),
                    "{key} belongs to no sign-in provider"
                );
            }
            assert!(
                std::fs::read_dir(&root)
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(".env.bak."))
                    .any(|entry| std::fs::read_to_string(entry.path()).unwrap() == before),
                "the file as it was before the switch stays in a backup"
            );

            // The saved file is a complete configuration of the chosen sign-in alone.
            let saved = std::fs::read_to_string(&env).unwrap();
            let mut variables = dotenvy::from_read_iter(saved.as_bytes())
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
            variables.push(("LABBY_HOME".into(), root.to_str().unwrap().into()));
            let resolved = crate::config::resolve_auth_with_env(None, variables).unwrap();
            assert_eq!(
                resolved.inbound_provider.map(|provider| provider.as_str()),
                target
            );
            assert_eq!(
                (
                    resolved.google.client_id.is_empty(),
                    resolved.authelia.is_none(),
                    resolved.linear.is_none(),
                    resolved.oidc.is_none(),
                ),
                (
                    target != Some("google"),
                    target != Some("authelia"),
                    true,
                    true
                )
            );
        }
    }

    #[test]
    fn switching_sign_in_keeps_a_provider_variable_that_config_toml_names() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let env = root.join(".env");
        std::fs::write(
            &env,
            "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=google\nLABBY_GOOGLE_CLIENT_ID=google-client-id\nLABBY_GOOGLE_CLIENT_SECRET=google-client-secret\n",
        )
        .unwrap();
        std::fs::write(
            root.join("config.toml"),
            r#"
# LABBY_GOOGLE_CLIENT_ID in a comment names nothing.
[[upstream]]
name = "google-calendar"
url = "https://calendarmcp.googleapis.com/mcp/v1"
[upstream.oauth]
mode = "authorization_code_pkce"
scopes = ["https://www.googleapis.com/auth/calendar.events.readonly"]
[upstream.oauth.credential]
source = "google_provider"
[upstream.oauth.registration]
strategy = "preregistered"
client_id = "google-client-id"
client_secret_env = "LABBY_GOOGLE_CLIENT_SECRET"
"#,
        )
        .unwrap();

        configure_server_env(&env, &server_plan(root.clone())).unwrap();
        assert_eq!(
            read_env(&env, "LABBY_GOOGLE_CLIENT_SECRET").as_deref(),
            Some("google-client-secret"),
            "the upstream still reads this variable"
        );
        assert_eq!(
            read_env(&env, "LABBY_GOOGLE_CLIENT_ID").as_deref(),
            Some("")
        );
    }

    #[test]
    fn legacy_oauth_plan_resolves_to_both_for_compatibility() {
        let directory = tempfile::tempdir().unwrap();
        let mut plan = server_plan(directory.path().to_path_buf());
        plan.server_auth = None;
        plan.oauth = Some(OAuthConfig::Google {
            client_id: "id".into(),
            client_secret: "secret".into(),
            admin_email: "admin@example.com".into(),
        });
        assert_eq!(resolved_server_auth(&plan), SetupAuthArg::Both);
    }

    #[tokio::test]
    async fn fresh_nested_server_root_supports_durable_owner_bootstrap() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory
            .path()
            .canonicalize()
            .unwrap()
            .join("new-user/.labby");
        assert!(!root.exists());
        configure_server_env(&root.join(".env"), &server_plan(root.clone())).unwrap();
        bootstrap_static_owner_at(&root).await.unwrap();
        let runtime = crate::access::AccessRuntime::initialize(root.join("access.db")).await;
        assert_eq!(
            runtime.status().await,
            crate::access::AccessRuntimeStatus::Ready
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[tokio::test]
    async fn static_owner_setup_is_durable_and_preserves_existing_owner() {
        use crate::access::{AccessRuntime, AccessRuntimeStatus, BootstrapOwnerInput};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap().join(".labby");
        assert!(!root.exists());
        configure_server_env(&root.join(".env"), &server_plan(root.clone())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        bootstrap_static_owner_at(&root).await.unwrap();
        let reopened = AccessRuntime::initialize(root.join("access.db")).await;
        assert_eq!(reopened.status().await, AccessRuntimeStatus::Ready);
        drop(reopened);
        bootstrap_static_owner_at(&root).await.unwrap();
        let connection = rusqlite::Connection::open(root.join("access.db")).unwrap();
        let credential: String = connection
            .query_row(
                "SELECT credential_id FROM principal_links WHERE link_id='bootstrap-owner-link'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(credential, "static-bearer:primary");
        drop(connection);

        let other_directory = tempfile::tempdir().unwrap();
        let other = other_directory.path().canonicalize().unwrap();
        configure_server_env(&other.join(".env"), &server_plan(other.clone())).unwrap();
        let runtime = AccessRuntime::initialize(other.join("access.db")).await;
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "existing-owner",
        )
        .unwrap();
        runtime
            .bootstrap_owner(BootstrapOwnerInput::new(identity, "Existing", "Project").unwrap())
            .await
            .unwrap();
        drop(runtime);
        bootstrap_static_owner_at(&other).await.unwrap();
        let connection = rusqlite::Connection::open(other.join("access.db")).unwrap();
        let credential: String = connection
            .query_row(
                "SELECT credential_id FROM principal_links WHERE link_id='bootstrap-owner-link'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(credential, "existing-owner");
    }

    #[tokio::test]
    async fn static_owner_setup_refuses_corrupt_store_and_oauth_mode() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        configure_server_env(&root.join(".env"), &server_plan(root.clone())).unwrap();
        std::fs::write(root.join("access.db"), b"not a database").unwrap();
        assert!(bootstrap_static_owner_at(&root).await.is_err());
        assert_eq!(
            std::fs::read(root.join("access.db")).unwrap(),
            b"not a database"
        );
        merge_env(
            &root.join(".env"),
            vec![EnvEntry::new("LABBY_AUTH_MODE", "oauth").force()],
        )
        .unwrap();
        assert!(bootstrap_static_owner_at(&root).await.is_err());
    }

    #[tokio::test]
    async fn static_owner_setup_names_a_pending_bootstrap_and_leaves_it_alone() {
        use crate::access::{AccessRuntime, AccessRuntimeStatus, AccessSetupReason, AccessStore};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        configure_server_env(&root.join(".env"), &server_plan(root.clone())).unwrap();
        let store = AccessStore::open(root.join("access.db")).await.unwrap();
        store
            .activate_bootstrap_proof(crate::access::ActivateProofInput {
                proof_id: "proof".into(),
                prepare_id: "prepare".into(),
                installation_id: "installation".into(),
                installation_generation: 1,
                proof_digest: [1; 32],
                manifest_digest: [2; 32],
                request_digest: [3; 32],
                idempotency_digest: [4; 32],
                credential_id: "credential".into(),
                credential_digest: [5; 32],
                proof_generation: 1,
                created_at: 10,
                expires_at: 100,
            })
            .await
            .unwrap();
        drop(store);

        let refused = bootstrap_static_owner_at(&root)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("labby auth bootstrap consume"),
            "{refused}"
        );
        assert!(
            refused.contains("labby auth bootstrap cleanup"),
            "{refused}"
        );
        assert_eq!(
            AccessRuntime::initialize(root.join("access.db"))
                .await
                .status()
                .await,
            AccessRuntimeStatus::SetupRequired(AccessSetupReason::ProofPending)
        );
    }

    #[tokio::test]
    async fn static_owner_setup_sends_an_older_store_to_its_upgrade() {
        use crate::access::migration_fixture as old;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        configure_server_env(&root.join(".env"), &server_plan(root.clone())).unwrap();
        let path = root.join("access.db");
        let store = rusqlite::Connection::open(&path).unwrap();
        store.execute_batch(old::V1_METADATA_SCHEMA).unwrap();
        store.execute_batch(old::DOMAIN_SCHEMA).unwrap();
        store
            .execute(
                "INSERT INTO access_metadata VALUES (1, ?1, ?2, 7, unixepoch())",
                rusqlite::params![old::V1_SCHEMA_VERSION, old::V1_SCHEMA_FINGERPRINT],
            )
            .unwrap();
        store
            .pragma_update(None, "application_id", old::APPLICATION_ID)
            .unwrap();
        store
            .pragma_update(None, "user_version", old::V1_SCHEMA_VERSION)
            .unwrap();
        drop(store);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let refused = bootstrap_static_owner_at(&root)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("labby state access migrate"), "{refused}");
    }

    #[cfg(unix)]
    #[test]
    fn token_only_setup_refuses_another_accounts_home() {
        let directory = tempfile::tempdir().unwrap();
        refuse_another_accounts_root(directory.path()).unwrap();
        refuse_another_accounts_root(&directory.path().join("missing")).unwrap();
        let other = if is_unix_root() {
            nix::unistd::chown(
                directory.path(),
                Some(nix::unistd::Uid::from_raw(65534)),
                None,
            )
            .unwrap();
            directory.path()
        } else {
            Path::new("/")
        };
        let refused = refuse_another_accounts_root(other).unwrap_err().to_string();
        assert!(refused.contains("belongs to another account"), "{refused}");
    }

    #[test]
    fn advertised_url_never_uses_unspecified_address() {
        let plan = SetupPlan {
            preserve: PreserveDefaults::default(),
            role: SetupRoleArg::Server,
            deployment: Some(SetupDeploymentArg::Native),
            host: "0.0.0.0".into(),
            port: 9123,
            server_url: None,
            public_url: None,
            server_auth: Some(SetupAuthArg::Bearer),
            oauth: None,
            client_auth: None,
            client_bearer_token: None,
            selected_clients: Vec::new(),
            no_browser: false,
            invoking_home: PathBuf::from("/tmp/user"),
            invoking_user: Some("user".into()),
        };
        assert_eq!(advertised_url(&plan), "http://127.0.0.1:9123");
        let root = crate::access::test_support::secure_tempdir();
        let expected_root = root.path().canonicalize().unwrap();
        let selected = installation_root(
            &plan.invoking_home,
            Some(expected_root.as_os_str().to_owned()),
        )
        .unwrap();
        assert_eq!(selected, expected_root);
        assert!(
            installation_root(
                &plan.invoking_home,
                Some(std::ffi::OsString::from("relative-root")),
            )
            .is_err()
        );

        for host in ["::1", "[::1]", "localhost", "127.0.0.1"] {
            let specific = SetupPlan {
                host: host.into(),
                ..plan.clone()
            };
            let emitted = advertised_url(&specific);
            let url = url::Url::parse(&emitted).expect("advertised listener URL must parse");
            assert_eq!(url.port(), Some(9123));
            assert_eq!(
                url.host_str(),
                Some(if host == "::1" { "[::1]" } else { host })
            );
        }

        let bound_to_other_interface = SetupPlan {
            host: "192.0.2.10".into(),
            ..plan
        };
        assert_eq!(
            advertised_url(&bound_to_other_interface),
            "http://192.0.2.10:9123"
        );
    }

    #[test]
    fn google_callback_uses_public_origin_without_duplicate_slash() {
        assert_eq!(
            google_callback_url("https://labby.example.com/"),
            "https://labby.example.com/auth/google/callback"
        );
    }

    #[test]
    fn public_oauth_url_allows_loopback_http_but_not_remote_http() {
        assert!(validate_public_url("http://127.0.0.1:8765", true).is_ok());
        assert!(validate_public_url("https://labby.example.com", true).is_ok());
        assert!(validate_public_url("http://192.168.1.50:8765", true).is_err());
        assert!(validate_public_url("http://192.168.1.50:8765", false).is_ok());
    }
}
