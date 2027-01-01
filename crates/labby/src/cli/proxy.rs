//! Stdio MCP proxy command.

use std::ffi::OsString;
#[cfg(feature = "gateway")]
use std::future::Future;
use std::path::PathBuf;
#[cfg(feature = "gateway")]
use std::pin::Pin;

use anyhow::{Context, Result};
use clap::Args;

use crate::config::LabConfig;
use crate::output::OutputFormat;
#[cfg(feature = "gateway")]
use crate::output::{render::render, stdout::deliver};

/// Exit code for the proxy command.
pub type ExitCode = std::process::ExitCode;

/// Proxy a stdio MCP server to Streamable HTTP.
#[derive(Debug, Args)]
pub struct ProxyArgs {
    /// Override the external port for this invocation.
    #[arg(long)]
    pub port: Option<u16>,

    /// Override the configured auth policy.
    #[arg(long, value_enum)]
    pub auth: Option<crate::proxy::config::ProxyAuthMode>,

    /// One-run static bearer token; implies bearer auth.
    #[arg(long, env = "LABBY_PROXY_BEARER_TOKEN", hide_env_values = true)]
    pub bearer_token: Option<String>,

    /// Read a one-run static bearer token from stdin; implies bearer auth.
    #[arg(long, conflicts_with = "bearer_token")]
    pub bearer_token_stdin: bool,

    /// Override exposure to a local loopback URL.
    #[arg(long, conflicts_with = "funnel")]
    pub local: bool,

    /// Select OAuth and publish with Tailscale Funnel; preview callback if unconfigured.
    #[arg(long, conflicts_with = "local")]
    pub funnel: bool,

    /// Print the Funnel MCP URL and Google callback without starting a proxy.
    #[arg(long, requires = "funnel", conflicts_with = "command")]
    pub print_google_callback: bool,

    /// Load local or remote servers from a .mcp.json mcpServers object.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["command", "print_google_callback"])]
    pub mcp_json: Option<PathBuf>,

    /// Child working directory.
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Explicit child environment entry; repeatable.
    #[arg(long = "env", value_name = "NAME=VALUE")]
    pub env: Vec<String>,

    /// Inherit one ambient environment variable; repeatable.
    #[arg(long = "inherit-env", value_name = "NAME")]
    pub inherit_env: Vec<String>,

    /// Child program and arguments; otherwise discover .mcp.json in Labby home or beside the binary.
    #[arg(trailing_var_arg = true)]
    pub command: Vec<OsString>,
}

impl ProxyArgs {
    /// Resolve proxy preferences from CLI overrides and persisted configuration.
    pub fn resolve_preferences(
        &self,
        config: &LabConfig,
    ) -> crate::proxy::config::ProxyPreferences {
        let mut prefs = config.proxy.clone();

        if self.local {
            // A port saved for publication is Tailscale's external HTTPS port,
            // not a loopback one.
            if prefs.exposure != crate::proxy::config::ProxyExposure::Local {
                prefs.port = crate::proxy::config::ProxyPortPreference::default();
            }
            prefs.exposure = crate::proxy::config::ProxyExposure::Local;
        }
        if self.funnel {
            prefs.exposure = crate::proxy::config::ProxyExposure::Funnel;
            if self.auth.is_none() {
                prefs.auth = crate::proxy::config::ProxyAuthMode::Oauth;
            }
        }
        if let Some(auth) = self.auth {
            prefs.auth = auth;
        }
        if self.bearer_token_stdin || self.bearer_token.is_some() {
            prefs.auth = crate::proxy::config::ProxyAuthMode::Bearer;
        }
        if let Some(port) = self.port {
            prefs.port = crate::proxy::config::ProxyPortPreference::Fixed(port);
        }

        prefs
    }

    /// Read a bearer token from the CLI/env value or stdin.
    pub async fn read_bearer_token(&self) -> Result<Option<String>> {
        if self.bearer_token_stdin {
            let mut token = String::new();
            let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
            tokio::io::AsyncBufReadExt::read_line(&mut stdin, &mut token).await?;
            Ok(Some(token.trim().to_string()))
        } else {
            Ok(self.bearer_token.clone())
        }
    }
}

#[cfg(feature = "gateway")]
#[derive(serde::Serialize)]
struct ProxyReadyOutput {
    url: String,
    exposure: &'static str,
    auth: &'static str,
    external_port: u16,
    local_addr: String,
    command: Vec<String>,
    child_pid: Option<u32>,
    protocol_version: String,
}

#[cfg(feature = "gateway")]
fn parse_explicit_env(values: &[String]) -> Result<Vec<(OsString, OsString)>> {
    values
        .iter()
        .map(|entry| {
            let (name, value) = entry
                .split_once('=')
                .filter(|(name, _)| !name.is_empty())
                .ok_or_else(|| anyhow::anyhow!("--env requires NAME=VALUE, got `{entry}`"))?;
            Ok((OsString::from(name), OsString::from(value)))
        })
        .collect()
}

#[cfg(feature = "gateway")]
fn tailscale_options(
    local_addr: std::net::SocketAddr,
    prefs: &crate::proxy::config::ProxyPreferences,
) -> crate::proxy::tailscale::TailscaleServeOptions {
    let mut options = crate::proxy::tailscale::TailscaleServeOptions::for_proxy(
        local_addr,
        prefs.path.clone(),
        prefs.port,
        prefs.port_range_start,
        prefs.port_range_end,
    );
    options.exposure = prefs.exposure;
    options.auth = prefs.auth;
    if let Some(executable) = std::env::var_os("LABBY_TAILSCALE_BIN") {
        options.executable = executable.into();
    }
    options
}

#[cfg(feature = "gateway")]
async fn poll_signal_once<F: Future>(mut signal: Pin<&mut F>) -> Option<F::Output> {
    std::future::poll_fn(|context| {
        std::task::Poll::Ready(match signal.as_mut().poll(context) {
            std::task::Poll::Ready(result) => Some(result),
            std::task::Poll::Pending => None,
        })
    })
    .await
}

/// Wait for what ends the proxy in the ordinary way: Ctrl+C, SIGTERM (`kill`, a
/// service manager, a container) or SIGHUP (the terminal closed). The first
/// poll installs the handlers.
#[cfg(feature = "gateway")]
async fn stop_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = if hangup_is_ignored() {
            None
        } else {
            Some(signal(SignalKind::hangup())?)
        };
        let hung_up = async {
            match hangup.as_mut() {
                Some(hangup) => hangup.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
            _ = hung_up => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

/// Whether Labby was started to outlive its terminal, as `nohup` does by having
/// it ignore SIGHUP. Programs inherit that, and a shell cannot trap a signal
/// that it was started to ignore, so ask one.
#[cfg(all(unix, feature = "gateway"))]
fn hangup_is_ignored() -> bool {
    std::process::Command::new("sh")
        .args(["-c", "trap 'exit 1' HUP; kill -HUP $$; exit 0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(feature = "gateway")]
fn should_publish_ready<T>(early_signal: &Option<T>) -> bool {
    early_signal.is_none()
}

#[cfg(feature = "gateway")]
fn local_runtime_preferences(
    preferences: &crate::proxy::config::ProxyPreferences,
) -> Result<crate::proxy::config::ProxyPreferences> {
    use crate::proxy::config::{
        ProxyAuthMode, ProxyExposure, ProxyPortPreference, ProxyPreferences,
    };

    let auth = match (preferences.exposure, preferences.auth) {
        (ProxyExposure::Tailscale, ProxyAuthMode::Tailnet) => ProxyAuthMode::None,
        (_, auth @ (ProxyAuthMode::None | ProxyAuthMode::Bearer | ProxyAuthMode::Oauth)) => auth,
        (ProxyExposure::Local | ProxyExposure::Funnel, ProxyAuthMode::Tailnet) => {
            anyhow::bail!("tailnet auth requires Tailscale exposure")
        }
    };
    Ok(ProxyPreferences {
        exposure: ProxyExposure::Local,
        auth,
        // With Tailscale in front the chosen port is the external one, and the
        // loopback listener behind it stays ephemeral.
        port: match preferences.exposure {
            ProxyExposure::Local => preferences.port,
            ProxyExposure::Tailscale | ProxyExposure::Funnel => ProxyPortPreference::default(),
        },
        ..preferences.clone()
    })
}

#[cfg(feature = "gateway")]
async fn start_proxy(
    local_options: crate::proxy::runtime::LocalProxyOptions,
    prefs: &crate::proxy::config::ProxyPreferences,
    config: &LabConfig,
    bearer_token: &Option<String>,
) -> Result<(
    crate::proxy::runtime::LocalProxy,
    Option<crate::proxy::oauth::OAuthLeaseGuard>,
    Option<crate::proxy::tailscale::TailscaleServe>,
)> {
    Ok(
        if prefs.auth == crate::proxy::config::ProxyAuthMode::Oauth {
            let mut prepared = Box::pin(crate::proxy::runtime::LocalProxy::prepare(local_options))
                .await
                .map_err(|error| anyhow::anyhow!("proxy preparation failed: {error:#}"))?;
            if prefs.exposure == crate::proxy::config::ProxyExposure::Funnel {
                let options = tailscale_options(prepared.local_addr(), prefs);
                let plan = crate::proxy::tailscale::TailscaleServePlan::prepare(options).await?;
                let resource = plan.public_url().clone();
                let (auth_state, issuer) = Box::pin(crate::proxy::oauth::prepare_self_hosted(
                    config,
                    &resource,
                    &prefs.oauth_scopes,
                ))
                .await?;
                let proxy = prepared.start(crate::proxy::runtime::LocalProxyAuthPolicy::Oauth {
                    auth_state,
                    resource: resource.clone(),
                    issuer,
                    required_scopes: prefs.oauth_scopes.clone(),
                    host_issuer: true,
                })?;
                if let Err(error) =
                    crate::proxy::oauth::verify_protected_resource_metadata(proxy.url(), &resource)
                        .await
                {
                    let cleanup = proxy.shutdown().await;
                    return Err(combine_cleanup_errors(
                        error,
                        [("LocalProxy", cleanup.err())],
                    ));
                }
                match plan.claim_typed().await {
                    Ok(funnel) => (proxy, None, Some(funnel)),
                    Err(error) => {
                        let cleanup = proxy.shutdown().await;
                        return Err(combine_cleanup_errors(
                            anyhow::Error::new(error),
                            [("LocalProxy", cleanup.err())],
                        ));
                    }
                }
            } else {
                let oauth = crate::proxy::oauth::ProxyOauthContext::prepare(config).await?;
                if prefs.exposure == crate::proxy::config::ProxyExposure::Local {
                    anyhow::bail!(
                        "local OAuth exposure is not enabled because the daemon lease API accepts HTTPS resources only; use Tailscale exposure"
                    );
                }
                let owner = crate::proxy::oauth::owner_fingerprint();
                let mut abandoned_ports = std::collections::BTreeSet::new();
                let max_attempts = 32_usize;
                let mut attempt = 0_usize;
                loop {
                    attempt += 1;
                    let mut options = tailscale_options(prepared.local_addr(), prefs);
                    options.max_attempts = max_attempts;
                    let plan =
                        crate::proxy::tailscale::TailscaleServePlan::prepare(options).await?;
                    if abandoned_ports.contains(&plan.external_port()) && attempt < max_attempts {
                        continue;
                    }
                    let resource = plan.public_url().clone();
                    let mut lease = crate::proxy::oauth::OAuthLeaseGuard::create(
                        oauth.gateway.clone(),
                        resource.as_str(),
                        prefs.oauth_scopes.clone(),
                        &owner,
                        crate::proxy::oauth::OAuthLeaseTiming::proxy_default(),
                    )
                    .await?;
                    let started =
                        prepared.start(crate::proxy::runtime::LocalProxyAuthPolicy::Oauth {
                            auth_state: std::sync::Arc::clone(&oauth.auth_state),
                            resource: resource.clone(),
                            issuer: oauth.issuer.clone(),
                            required_scopes: prefs.oauth_scopes.clone(),
                            host_issuer: false,
                        });
                    let mut proxy = match started {
                        Ok(proxy) => proxy,
                        Err(error) => {
                            let release = lease.release().await;
                            return Err(combine_cleanup_errors(
                                error.context("proxy OAuth router startup failed"),
                                [("OAuth lease", release.err())],
                            ));
                        }
                    };
                    match plan.claim_typed().await {
                        Ok(serve) => {
                            if let Err(error) =
                                crate::proxy::oauth::verify_protected_resource_metadata(
                                    proxy.url(),
                                    &resource,
                                )
                                .await
                            {
                                let http_cleanup = proxy.stop_http().await;
                                let serve_cleanup = serve.shutdown().await;
                                proxy.stop_child().await;
                                let lease_cleanup = lease.release().await;
                                return Err(combine_cleanup_errors(
                                    error,
                                    [
                                        ("LocalProxy HTTP", http_cleanup.err()),
                                        ("Tailscale publication", serve_cleanup.err()),
                                        ("OAuth lease", lease_cleanup.err()),
                                    ],
                                ));
                            }
                            break (proxy, Some(lease), Some(serve));
                        }
                        Err(crate::proxy::tailscale::TailscaleClaimError::Collision(error))
                            if prefs.port.fixed().is_none() && attempt < max_attempts =>
                        {
                            let port = resource.port().unwrap_or_default();
                            abandoned_ports.insert(port);
                            let rollback = proxy.rollback_to_prepared().await;
                            let release = lease.release().await;
                            match rollback {
                                Ok(next) if release.is_ok() => prepared = next,
                                Ok(_) => {
                                    return Err(combine_cleanup_errors(
                                        error.context("Tailscale collision rollback failed"),
                                        [("OAuth lease", release.err())],
                                    ));
                                }
                                Err(rollback) => {
                                    return Err(combine_cleanup_errors(
                                        error.context("Tailscale collision rollback failed"),
                                        [
                                            ("LocalProxy rollback", Some(rollback)),
                                            ("OAuth lease", release.err()),
                                        ],
                                    ));
                                }
                            }
                        }
                        Err(error) => {
                            let proxy_cleanup = proxy.shutdown().await;
                            let lease_cleanup = lease.release().await;
                            return Err(combine_cleanup_errors(
                                anyhow::Error::new(error),
                                [
                                    ("LocalProxy", proxy_cleanup.err()),
                                    ("OAuth lease", lease_cleanup.err()),
                                ],
                            ));
                        }
                    }
                }
            }
        } else if prefs.exposure != crate::proxy::config::ProxyExposure::Local {
            let mut prepared = Box::pin(crate::proxy::runtime::LocalProxy::prepare(local_options))
                .await
                .map_err(|error| anyhow::anyhow!("proxy preparation failed: {error:#}"))?;
            let mut abandoned_ports = std::collections::BTreeSet::new();
            let max_attempts = 32_usize;
            let mut attempt = 0_usize;
            loop {
                attempt += 1;
                let mut options = tailscale_options(prepared.local_addr(), prefs);
                options.max_attempts = max_attempts;
                let plan = crate::proxy::tailscale::TailscaleServePlan::prepare(options).await?;
                if abandoned_ports.contains(&plan.external_port()) && attempt < max_attempts {
                    continue;
                }
                let resource = plan.public_url().clone();
                let auth = match prefs.auth {
                    crate::proxy::config::ProxyAuthMode::Bearer => {
                        crate::proxy::runtime::LocalProxyAuthPolicy::Bearer {
                            token: std::sync::Arc::from(
                                bearer_token
                                    .as_ref()
                                    .context("bearer token disappeared before proxy startup")?
                                    .clone(),
                            ),
                            resource: resource.clone(),
                        }
                    }
                    crate::proxy::config::ProxyAuthMode::Tailnet
                    | crate::proxy::config::ProxyAuthMode::None => {
                        crate::proxy::runtime::LocalProxyAuthPolicy::None
                    }
                    crate::proxy::config::ProxyAuthMode::Oauth => {
                        unreachable!("OAuth startup is handled in the preceding branch")
                    }
                };
                let proxy = prepared
                    .start_with_public_resource(auth, Some(resource.clone()))
                    .context("proxy router startup failed")?;
                match plan.claim_typed().await {
                    Ok(serve) => break (proxy, None, Some(serve)),
                    Err(crate::proxy::tailscale::TailscaleClaimError::Collision(_error))
                        if prefs.port.fixed().is_none() && attempt < max_attempts =>
                    {
                        abandoned_ports.insert(resource.port().unwrap_or_default());
                        prepared = proxy
                            .rollback_to_prepared()
                            .await
                            .context("Tailscale collision rollback failed")?;
                    }
                    Err(error) => {
                        let cleanup = proxy.shutdown().await;
                        return Err(combine_cleanup_errors(
                            anyhow::Error::new(error),
                            [("LocalProxy", cleanup.err())],
                        ));
                    }
                }
            }
        } else {
            (
                Box::pin(crate::proxy::runtime::LocalProxy::start(local_options))
                    .await
                    .map_err(|error| anyhow::anyhow!("proxy startup failed: {error:#}"))?,
                None,
                None,
            )
        },
    )
}

/// Run the stdio MCP proxy command in the foreground.
#[cfg(feature = "gateway")]
pub async fn run(args: ProxyArgs, config: &LabConfig, format: OutputFormat) -> Result<ExitCode> {
    let prefs = args.resolve_preferences(config);
    if args.print_google_callback
        || (prefs.exposure == crate::proxy::config::ProxyExposure::Funnel
            && oauth_credentials_absent(config))
    {
        prefs.validate()?;
        let options = tailscale_options(std::net::SocketAddr::from(([127, 0, 0, 1], 1)), &prefs);
        let plan = crate::proxy::tailscale::TailscaleServePlan::prepare(options).await?;
        let mut callback = plan.public_url().clone();
        callback.set_path("/auth/google/callback");
        callback.set_query(None);
        callback.set_fragment(None);
        crate::output::print(
            &serde_json::json!({
                "google_callback_url": callback,
                "mcp_url": plan.public_url(),
                "funnel_port": plan.external_port(),
            }),
            format,
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let mcp_json_path = if args.command.is_empty() {
        match &args.mcp_json {
            Some(path) => Some(path.clone()),
            None => crate::proxy::mcp_json::discover(
                crate::installation::InstallationPaths::resolve()?.root(),
                &std::env::current_exe().context("locate Labby executable")?,
            )?,
        }
    } else {
        None
    };
    if args.command.is_empty() && mcp_json_path.is_none() {
        anyhow::bail!(
            "no .mcp.json found in Labby home or beside the binary; provide a child command or --mcp-json PATH"
        );
    }
    let mut explicit_env = parse_explicit_env(&args.env)?;
    let mut inherit_env = prefs
        .inherit_env
        .iter()
        .map(OsString::from)
        .collect::<Vec<_>>();
    inherit_env.extend(args.inherit_env.iter().map(OsString::from));
    // Install the handlers before the first temporary file exists. From here on
    // a signal ends the start, and dropping what has started cleans up after it.
    let mut stop = Box::pin(stop_signal());
    if let Some(signal) = poll_signal_once(stop.as_mut()).await {
        signal?;
        return Ok(ExitCode::SUCCESS);
    }
    let mcp_json = mcp_json_path
        .as_ref()
        .map(|path| {
            crate::proxy::mcp_json::prepare_with_overrides(
                path,
                args.cwd.as_deref(),
                &explicit_env,
                &inherit_env,
            )
        })
        .transpose()?;
    let command = if let Some(prepared) = &mcp_json {
        prepared.command.clone()
    } else {
        let cwd = args.cwd.clone().unwrap_or(std::env::current_dir()?);
        crate::proxy::command::resolve_proxy_command(
            &args.command,
            &cwd,
            std::env::var_os("PATH").as_deref(),
        )
        .map_err(|error| anyhow::anyhow!("proxy command resolution failed: {error}"))?
    };

    prefs
        .validate()
        .map_err(|error| anyhow::anyhow!("proxy preferences validation failed: {error}"))?;

    let local_preferences = local_runtime_preferences(&prefs)?;
    let bearer_token = if matches!(prefs.auth, crate::proxy::config::ProxyAuthMode::Bearer) {
        let token = tokio::select! {
            signal = &mut stop => {
                signal?;
                return Ok(ExitCode::SUCCESS);
            }
            token = args.read_bearer_token() => token?,
        };
        Some(
            token
                .or_else(|| std::env::var(&prefs.bearer_token_env).ok())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "bearer auth requires {}, --bearer-token, or --bearer-token-stdin",
                        prefs.bearer_token_env
                    )
                })?,
        )
    } else {
        None
    };

    let command_json = std::iter::once(command.program.to_string_lossy().into_owned())
        .chain(
            command
                .args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        )
        .collect::<Vec<_>>();

    tracing::info!(
        surface = "cli",
        service = "proxy",
        action = "proxy.start",
        command = %command.display,
        exposure = ?prefs.exposure,
        auth = ?prefs.auth,
        path = %prefs.path,
        "starting stdio MCP proxy"
    );

    if let Some(prepared) = &mcp_json {
        explicit_env.extend(prepared.child_env.iter().cloned());
    }
    let local_options = crate::proxy::runtime::LocalProxyOptions {
        command,
        preferences: local_preferences,
        bearer_token: bearer_token.clone(),
        explicit_env,
        inherit_env,
    };
    let (mut proxy, mut oauth_lease, oauth_tailscale) = tokio::select! {
        signal = &mut stop => {
            signal?;
            return Ok(ExitCode::SUCCESS);
        }
        started = Box::pin(start_proxy(local_options, &prefs, config, &bearer_token)) => started?,
    };
    let early_signal = poll_signal_once(stop.as_mut()).await;
    let info = proxy.info().clone();
    let mut tailscale = oauth_tailscale;
    let public_url = tailscale
        .as_ref()
        .map_or_else(|| info.url.clone(), |serve| serve.public_url().clone());
    let external_port = tailscale.as_ref().map_or(
        info.local_addr.port(),
        crate::proxy::tailscale::TailscaleServe::external_port,
    );
    let exposure = match prefs.exposure {
        crate::proxy::config::ProxyExposure::Tailscale => "tailscale",
        crate::proxy::config::ProxyExposure::Funnel => "funnel",
        crate::proxy::config::ProxyExposure::Local => "local",
    };
    let auth = match prefs.auth {
        crate::proxy::config::ProxyAuthMode::Tailnet => "tailnet",
        crate::proxy::config::ProxyAuthMode::Bearer => "bearer",
        crate::proxy::config::ProxyAuthMode::Oauth => "oauth",
        crate::proxy::config::ProxyAuthMode::None => "none",
    };

    let ready_text = if !should_publish_ready(&early_signal) {
        Ok(None)
    } else if format.is_json() {
        render(
            &ProxyReadyOutput {
                url: public_url.to_string(),
                exposure,
                auth,
                external_port,
                local_addr: info.local_addr.to_string(),
                command: command_json,
                child_pid: info.child_pid,
                protocol_version: info.protocol_version.to_string(),
            },
            format,
        )
        .map(|ready| Some(format!("{ready}\n")))
    } else {
        let exposure_label = if tailscale.is_none() {
            "Local"
        } else if exposure == "funnel" {
            "Tailscale Funnel"
        } else {
            "Tailscale Serve"
        };
        let auth_label = match prefs.auth {
            crate::proxy::config::ProxyAuthMode::Tailnet => "Tailnet",
            crate::proxy::config::ProxyAuthMode::Bearer => "Bearer token",
            crate::proxy::config::ProxyAuthMode::Oauth => "OAuth",
            crate::proxy::config::ProxyAuthMode::None => "None",
        };
        Ok(Some(format!(
            "MCP proxy ready\n\n  Server   configured upstream command\n  URL      {public_url}\n  Exposure {exposure_label}\n  Auth     {auth_label}\n\nPress Ctrl+C to stop.\n"
        )))
    };
    let ready_output = ready_text.and_then(|text| match text {
        Some(text) => Ok(deliver(&text)?),
        None => Ok(true),
    });
    // Whoever started the proxy is gone when nobody reads the ready output, so
    // it shuts down below as it does for Ctrl+C.
    let reader_left = matches!(ready_output, Ok(false));
    if let Err(output_error) = ready_output {
        let http_shutdown = proxy.stop_http().await;
        let tailscale_shutdown = match tailscale.take() {
            Some(serve) => serve.shutdown().await,
            None => Ok(()),
        };
        proxy.stop_child().await;
        let lease_shutdown = match oauth_lease.as_mut() {
            Some(lease) => lease.release().await,
            None => Ok(()),
        };
        return Err(combine_cleanup_errors(
            output_error,
            [
                ("LocalProxy HTTP", http_shutdown.err()),
                ("Tailscale publication", tailscale_shutdown.err()),
                ("OAuth lease", lease_shutdown.err()),
            ],
        ));
    }

    let failure = if reader_left {
        None
    } else if let Some(signal) = early_signal {
        Some(signal.map_err(anyhow::Error::from))
    } else if let (Some(serve), Some(lease)) = (tailscale.as_mut(), oauth_lease.as_mut()) {
        tokio::select! {
            signal = &mut stop => Some(signal.map_err(anyhow::Error::from)),
            result = proxy.wait_for_failure() => Some(result),
            result = serve.wait_for_failure() => Some(result),
            result = lease.wait_for_failure() => Some(result),
        }
    } else if let Some(lease) = oauth_lease.as_mut() {
        tokio::select! {
            signal = &mut stop => Some(signal.map_err(anyhow::Error::from)),
            result = proxy.wait_for_failure() => Some(result),
            result = lease.wait_for_failure() => Some(result),
        }
    } else if let Some(serve) = tailscale.as_mut() {
        tokio::select! {
            signal = &mut stop => Some(signal.map_err(anyhow::Error::from)),
            result = proxy.wait_for_failure() => Some(result),
            result = serve.wait_for_failure() => Some(result),
        }
    } else {
        tokio::select! {
            signal = &mut stop => Some(signal.map_err(anyhow::Error::from)),
            result = proxy.wait_for_failure() => Some(result),
        }
    };
    let http_shutdown = proxy.stop_http().await;
    let tailscale_shutdown = match tailscale {
        Some(serve) => serve.shutdown().await,
        None => Ok(()),
    };
    proxy.stop_child().await;
    let lease_shutdown = match oauth_lease.as_mut() {
        Some(lease) => lease.release().await,
        None => Ok(()),
    };
    let primary = failure.and_then(Result::err);
    if let Some(primary) = primary {
        return Err(combine_cleanup_errors(
            primary,
            [
                ("Tailscale publication", tailscale_shutdown.err()),
                ("LocalProxy HTTP", http_shutdown.err()),
                ("OAuth lease", lease_shutdown.err()),
            ],
        ));
    }
    if tailscale_shutdown.is_err() || http_shutdown.is_err() || lease_shutdown.is_err() {
        return Err(combine_cleanup_errors(
            anyhow::anyhow!("proxy shutdown failed"),
            [
                ("Tailscale publication", tailscale_shutdown.err()),
                ("LocalProxy HTTP", http_shutdown.err()),
                ("OAuth lease", lease_shutdown.err()),
            ],
        ));
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "gateway")]
fn oauth_credentials_absent(config: &LabConfig) -> bool {
    oauth_credentials_absent_with(config, |name| std::env::var(name).ok())
}

#[cfg(feature = "gateway")]
fn oauth_credentials_absent_with(config: &LabConfig, env: impl Fn(&str) -> Option<String>) -> bool {
    let configured = |name: &str, file_value: Option<&str>| {
        env(name).is_some_and(|value| !value.trim().is_empty())
            || file_value.is_some_and(|value| !value.trim().is_empty())
    };
    let auth = config.auth.as_ref();
    let provider =
        env("LABBY_AUTH_PROVIDER").or_else(|| auth.and_then(|auth| auth.provider.clone()));
    let selected = provider
        .as_deref()
        .and_then(labby_auth::config::InboundProviderKind::parse);
    if selected.is_some_and(|kind| kind != labby_auth::config::InboundProviderKind::Google) {
        return false;
    }
    !configured(
        "LABBY_GOOGLE_CLIENT_ID",
        auth.and_then(|auth| auth.google_client_id.as_deref()),
    ) && !configured(
        "LABBY_GOOGLE_CLIENT_SECRET",
        auth.and_then(|auth| auth.google_client_secret.as_deref()),
    ) && !configured(
        "LABBY_AUTHELIA_CLIENT_ID",
        auth.and_then(|auth| auth.authelia_client_id.as_deref()),
    ) && !configured(
        "LABBY_AUTHELIA_CLIENT_SECRET",
        auth.and_then(|auth| auth.authelia_client_secret.as_deref()),
    ) && !configured(
        "LABBY_AUTHELIA_ISSUER_URL",
        auth.and_then(|auth| auth.authelia_issuer_url.as_deref()),
    ) && !configured(
        "LABBY_LINEAR_CLIENT_ID",
        auth.and_then(|auth| auth.linear_client_id.as_deref()),
    ) && !configured(
        "LABBY_LINEAR_WORKSPACE_ID",
        auth.and_then(|auth| auth.linear_workspace_id.as_deref()),
    ) && !configured(
        "LABBY_MCP_TEAM_UPSTREAM",
        auth.and_then(|auth| auth.mcp_team_upstream.as_deref()),
    ) && !configured(
        "LABBY_MCP_TEAM_ISSUER_URL",
        auth.and_then(|auth| auth.mcp_team_issuer_url.as_deref()),
    ) && !configured(
        "LABBY_OIDC_ISSUER_URL",
        auth.and_then(|auth| auth.oidc_issuer_url.as_deref()),
    ) && !configured(
        "LABBY_OIDC_CLIENT_ID",
        auth.and_then(|auth| auth.oidc_client_id.as_deref()),
    )
}

#[cfg(feature = "gateway")]
fn combine_cleanup_errors<const N: usize>(
    primary: anyhow::Error,
    cleanups: [(&str, Option<anyhow::Error>); N],
) -> anyhow::Error {
    let failures = cleanups
        .into_iter()
        .filter_map(|(name, error)| error.map(|error| format!("{name}: {error:#}")))
        .collect::<Vec<_>>();
    if failures.is_empty() {
        primary
    } else {
        primary.context(format!("cleanup failures: {}", failures.join("; ")))
    }
}

#[cfg(not(feature = "gateway"))]
pub async fn run(_args: ProxyArgs, _config: &LabConfig, _format: OutputFormat) -> Result<ExitCode> {
    anyhow::bail!("stdio MCP proxy runtime requires the `gateway` feature")
}

#[cfg(test)]
#[path = "proxy"]
mod tests {
    mod regressions;

    use std::cell::Cell;

    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct TestCli {
        #[command(flatten)]
        proxy: ProxyArgs,
    }

    fn parse<const N: usize>(args: [&str; N]) -> ProxyArgs {
        TestCli::parse_from(args).proxy
    }

    #[test]
    fn proxy_parses_js_file_with_child_args() {
        let args = parse([
            "proxy",
            "/path/to/dist.js",
            "--workspace",
            "/srv/data",
            "--read-only",
        ]);
        assert_eq!(args.command.len(), 4);
        assert_eq!(args.command[0], "/path/to/dist.js");
        assert_eq!(args.command[1], "--workspace");
        assert_eq!(args.command[2], "/srv/data");
        assert_eq!(args.command[3], "--read-only");
    }

    #[test]
    fn proxy_accepts_no_command_for_config_discovery() {
        let args = parse(["proxy"]);
        assert_eq!(args.command, Vec::<OsString>::new());
        assert!(args.mcp_json.is_none());
    }

    #[test]
    fn proxy_accepts_explicit_separator() {
        let args = parse([
            "proxy",
            "--",
            "npx",
            "-y",
            "@modelcontextprotocol/server-filesystem",
            "/srv/data",
        ]);
        assert_eq!(args.command[0], "npx");
    }

    #[test]
    fn configured_auth_is_preserved_without_override() {
        let args = parse(["proxy", "/path/to/dist.js"]);
        let mut config = LabConfig::default();
        config.proxy.auth = crate::proxy::config::ProxyAuthMode::Oauth;
        assert_eq!(
            args.resolve_preferences(&config).auth,
            crate::proxy::config::ProxyAuthMode::Oauth
        );
    }

    #[test]
    fn proxy_bearer_token_implies_bearer_auth() {
        let args = parse(["proxy", "--bearer-token", "secret", "/path/to/dist.js"]);
        assert_eq!(
            args.resolve_preferences(&LabConfig::default()).auth,
            crate::proxy::config::ProxyAuthMode::Bearer
        );
        assert_eq!(args.bearer_token, Some("secret".to_string()));
    }

    #[test]
    fn proxy_auth_override_wins() {
        let args = parse(["proxy", "--auth", "oauth", "/path/to/dist.js"]);
        assert_eq!(
            args.resolve_preferences(&LabConfig::default()).auth,
            crate::proxy::config::ProxyAuthMode::Oauth
        );
    }

    #[test]
    fn proxy_local_implies_local_exposure() {
        let args = parse(["proxy", "--local", "/path/to/dist.js"]);
        assert_eq!(
            args.resolve_preferences(&LabConfig::default()).exposure,
            crate::proxy::config::ProxyExposure::Local
        );
    }

    #[test]
    fn proxy_funnel_override_requires_oauth() {
        let args = parse([
            "proxy", "--funnel", "--auth", "oauth", "--port", "8443", "server",
        ]);
        let preferences = args.resolve_preferences(&LabConfig::default());
        assert_eq!(
            preferences.exposure,
            crate::proxy::config::ProxyExposure::Funnel
        );
        assert!(preferences.validate().is_ok());
        let first_run = parse(["proxy", "--funnel"]);
        assert_eq!(first_run.command, Vec::<OsString>::new());
        assert_eq!(
            first_run.resolve_preferences(&LabConfig::default()).auth,
            crate::proxy::config::ProxyAuthMode::Oauth
        );
        assert!(
            first_run
                .resolve_preferences(&LabConfig::default())
                .validate()
                .is_ok()
        );
        assert!(TestCli::try_parse_from(["proxy", "--funnel", "--local", "server"]).is_err());

        for auth in ["tailnet", "bearer", "none"] {
            let args = parse(["proxy", "--funnel", "--auth", auth, "server"]);
            assert_eq!(
                args.resolve_preferences(&LabConfig::default()).validate(),
                Err(crate::proxy::config::ProxyConfigError::FunnelRequiresOauth)
            );
        }
        let args = parse(["proxy", "--funnel", "--bearer-token", "secret", "server"]);
        assert_eq!(
            args.resolve_preferences(&LabConfig::default()).validate(),
            Err(crate::proxy::config::ProxyConfigError::FunnelRequiresOauth)
        );
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn funnel_callback_preview_requires_absent_provider_credentials() {
        let mut config = LabConfig::default();
        assert!(oauth_credentials_absent_with(&config, |_| None));
        assert!(!oauth_credentials_absent_with(&config, |name| {
            (name == "LABBY_GOOGLE_CLIENT_ID").then(|| "partial-client".to_string())
        }));
        let auth = crate::config::AuthFileConfig {
            google_client_secret: Some("partial-secret".to_string()),
            ..Default::default()
        };
        config.auth = Some(auth);
        assert!(!oauth_credentials_absent_with(&config, |_| None));
        config.auth.as_mut().unwrap().google_client_secret = None;
        for provider in ["authelia", "linear", "oidc", "mcp_team"] {
            config.auth.as_mut().unwrap().provider = Some(provider.to_string());
            assert!(!oauth_credentials_absent_with(&config, |_| None));
        }
        config.auth.as_mut().unwrap().provider = None;
        assert!(!oauth_credentials_absent_with(&config, |name| {
            (name == "LABBY_OIDC_ISSUER_URL").then(|| "https://login.example.test".to_string())
        }));
    }

    #[test]
    fn proxy_env_flags_are_repeatable() {
        let args = parse([
            "proxy",
            "--env",
            "FOO=bar",
            "--env",
            "BAZ=qux",
            "/path/to/dist.js",
        ]);
        assert_eq!(args.env, vec!["FOO=bar", "BAZ=qux"]);
    }

    #[test]
    fn proxy_inherit_env_is_repeatable() {
        let args = parse([
            "proxy",
            "--inherit-env",
            "PATH",
            "--inherit-env",
            "HOME",
            "/path/to/dist.js",
        ]);
        assert_eq!(args.inherit_env, vec!["PATH", "HOME"]);
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn tailscale_tailnet_uses_ephemeral_loopback_without_application_auth() {
        let prefs = crate::proxy::config::ProxyPreferences {
            port: crate::proxy::config::ProxyPortPreference::Fixed(52_177),
            ..Default::default()
        };
        let local = local_runtime_preferences(&prefs).unwrap();
        assert_eq!(local.exposure, crate::proxy::config::ProxyExposure::Local);
        assert_eq!(local.auth, crate::proxy::config::ProxyAuthMode::None);
        assert_eq!(local.port.fixed(), None);
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn tailscale_bearer_stays_bearer_on_loopback() {
        let prefs = crate::proxy::config::ProxyPreferences {
            auth: crate::proxy::config::ProxyAuthMode::Bearer,
            ..Default::default()
        };
        assert_eq!(
            local_runtime_preferences(&prefs).unwrap().auth,
            crate::proxy::config::ProxyAuthMode::Bearer
        );
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn oauth_is_preserved_for_the_finalized_local_router_policy() {
        let prefs = crate::proxy::config::ProxyPreferences {
            auth: crate::proxy::config::ProxyAuthMode::Oauth,
            ..Default::default()
        };
        assert_eq!(
            local_runtime_preferences(&prefs).unwrap().auth,
            crate::proxy::config::ProxyAuthMode::Oauth
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn signal_is_polled_before_readiness_can_be_published() {
        let polls = Cell::new(0_u8);
        let signal = std::future::poll_fn(|context| {
            let count = polls.get() + 1;
            polls.set(count);
            if count == 1 {
                context.waker().wake_by_ref();
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(())
            }
        });
        tokio::pin!(signal);

        assert_eq!(poll_signal_once(signal.as_mut()).await, None);
        assert_eq!(polls.get(), 1, "signal handler must be armed once");
        signal.await;
        assert_eq!(polls.get(), 2, "the armed signal future remains reusable");
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn observed_signal_suppresses_readiness() {
        assert!(!should_publish_ready(&Some(Ok::<(), std::io::Error>(()))));
        assert!(!should_publish_ready(&Some(Err::<(), _>(
            std::io::Error::other("signal registration failed"),
        ))));
        assert!(should_publish_ready(&None::<std::io::Result<()>>));
    }
}
