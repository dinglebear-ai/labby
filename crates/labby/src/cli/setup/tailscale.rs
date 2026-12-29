//! Give this computer's gateway an https address on the operator's tailnet.
//!
//! `tailscale serve` publishes the gateway to the operator's own devices, never
//! to the internet. Setup records the one mapping it made in the gateway's
//! folder, so that it can take exactly that mapping down again and leaves every
//! other one alone.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::Args;
use dialoguer::{Confirm, theme::ColorfulTheme};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use super::onboarding::{self, SavedServer};
use super::{SetupArgs, SetupRoleArg};
use crate::cli::helpers::{cancelled_by_user, interactive_allowed};
use crate::cli::prompt;
use crate::config::cli::invalid;
use crate::config::env_merge::{self, EnvEntry};
use crate::config::host_write::{HostConfigLock, read_config_snapshot};
use crate::dispatch::error::ToolError;
use crate::output::{OutputFormat, print, write_line};
use crate::proxy::config::ProxyPortPreference;
use crate::proxy::tailscale::{
    BackgroundServe, MappingState, ServeStatus, TailscaleStatus, build_public_url,
    read_serve_status, run_checked, select_port_from_candidates,
};

const PROGRAM: &str = "tailscale";
const RECORD: &str = "tailscale-serve.json";
const PUBLIC_URL: &str = "LABBY_PUBLIC_URL";
const SERVER_URL: &str = "LABBY_SERVER_URL";
/// Tried in this order. 443 is left out: other web servers on this computer
/// may already answer there for the tailnet.
const PORTS: [u16; 5] = [8443, 9443, 10443, 18443, 28443];

#[derive(Debug, Args)]
pub struct TailscaleArgs {
    /// Take the https address down and restore the address Labby had before.
    #[arg(long)]
    pub off: bool,
    /// Port of the https address. Defaults to 8443, or the next free one.
    #[arg(long, conflicts_with = "off", value_parser = clap::value_parser!(u16).range(1..))]
    pub port: Option<u16>,
    /// Confirm the change without prompting.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Show what would change, and change nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// The address that setup offered and the operator accepted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Offer {
    dns_name: String,
    port: u16,
}

impl Offer {
    pub(super) fn url(&self) -> Result<String> {
        address(&self.dns_name, self.port)
    }

    /// Ask once. Nothing has changed yet when this returns.
    pub(super) fn accepted(&self, theme: &ColorfulTheme) -> Result<bool> {
        eprintln!(
            "\nTailscale is running on this computer.\n  Labby can have its own https address there: {}\n  Only devices on your tailnet can open it, and signing in stays required.\n  To undo it later, run `labby setup tailscale --off`.\n",
            self.url()?
        );
        Ok(prompt::menu(|| {
            Confirm::with_theme(theme)
                .with_prompt("Set this address up with Tailscale?")
                .default(false)
                .interact()
        })?)
    }
}

/// What setup made, kept beside the gateway's other files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Record {
    dns_name: String,
    port: u16,
    backend: String,
    url: String,
    /// The value `.env` had, if it had one.
    previous_public_url: Option<String>,
}

impl Record {
    fn serve(&self, executable: &Path) -> BackgroundServe {
        BackgroundServe {
            executable: executable.to_path_buf(),
            dns_name: self.dns_name.clone(),
            external_port: self.port,
            backend: self.backend.clone(),
        }
    }

    fn read(root: &Path) -> Result<Option<Self>> {
        let path = root.join(RECORD);
        let raw = read_config_snapshot(&path)
            .map_err(|error| anyhow::anyhow!("read {}: {error}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&raw)
            .with_context(|| format!("{} is damaged", path.display()))
            .map(Some)
    }

    fn write(&self, root: &Path) -> Result<()> {
        let path = root.join(RECORD);
        HostConfigLock::acquire(&path)
            .and_then(|lock| lock.write(&serde_json::to_string_pretty(self).unwrap_or_default()))
            .map_err(|error| anyhow::anyhow!("write {}: {error}", path.display()))
    }

    fn remove(root: &Path) -> Result<()> {
        let path = root.join(RECORD);
        match std::fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| format!("remove {}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

/// This computer on its tailnet, able to serve https.
struct Tailnet {
    dns_name: String,
    serving: ServeStatus,
}

impl Tailnet {
    async fn read(executable: &PathBuf) -> Result<Self> {
        let status = TailscaleStatus::parse(&run_checked(executable, ["status", "--json"]).await?)?;
        let identity = status.require_online()?;
        if status.https_is_off() {
            bail!(
                "HTTPS is off for your tailnet. Turn on HTTPS Certificates on the DNS page of Tailscale's admin console, then try again"
            );
        }
        Ok(Self {
            dns_name: identity.dns_name.trim_end_matches('.').to_owned(),
            serving: read_serve_status(executable).await?,
        })
    }

    /// A port that neither Tailscale nor a program on this computer uses.
    fn free_port(&self, requested: Option<u16>) -> Result<u16> {
        let in_use = |port: u16| {
            std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::AddrInUse)
        };
        if let Some(port) = requested
            && in_use(port)
        {
            bail!(
                "a program on this computer already uses port {port}; choose another with --port"
            );
        }
        select_port_from_candidates(
            requested.map_or_else(ProxyPortPreference::default, ProxyPortPreference::Fixed),
            1,
            u16::MAX,
            &self.serving,
            PORTS.into_iter().filter(|port| !in_use(*port)),
            PORTS.len(),
        )
    }
}

fn address(dns_name: &str, port: u16) -> Result<String> {
    Ok(build_public_url(dns_name, port, "")?
        .as_str()
        .trim_end_matches('/')
        .to_owned())
}

/// Tailscale serves only what listens on this computer's own 127.0.0.1.
fn backend(host: &str, port: u16) -> Result<String> {
    match host.trim_matches(['[', ']']) {
        "127.0.0.1" | "0.0.0.0" | "::" => Ok(format!("http://127.0.0.1:{port}")),
        name if name.eq_ignore_ascii_case("localhost") => Ok(format!("http://127.0.0.1:{port}")),
        other => bail!(
            "Labby listens only on {other}, and Tailscale can reach only 127.0.0.1. Set LABBY_MCP_HTTP_HOST to 127.0.0.1 first"
        ),
    }
}

/// Whether Tailscale can publish a gateway that listens on this address.
pub(super) fn reaches(host: &str) -> bool {
    backend(host, onboarding::DEFAULT_PORT).is_ok()
}

/// An address that only programs on this computer can use.
fn is_local_http(address: &str) -> bool {
    Url::parse(address)
        .is_ok_and(|url| url.scheme() == "http" && crate::oauth::cli_session::is_loopback_url(&url))
}

fn local_address_of(address: &str, port: u16) -> bool {
    is_local_http(address)
        && Url::parse(address).is_ok_and(|url| url.port_or_known_default() == Some(port))
}

/// What interactive server setup can offer, or nothing when Tailscale is not
/// ready here or this server already has an address of its own.
pub(super) async fn offer(args: &SetupArgs, interactive: bool) -> Option<Offer> {
    if !interactive
        || args.role != Some(SetupRoleArg::Server)
        || args.public_url.is_some()
        || !onboarding::installed_client_program(PROGRAM)
        || args.host.as_deref().is_some_and(|host| !reaches(host))
        || crate::config::env_key_set_outside_dotenv(PUBLIC_URL)
        || !onboarding::has_no_public_address(args.config_only)
    {
        return None;
    }
    let tailnet = Tailnet::read(&PROGRAM.into()).await.ok()?;
    let port = tailnet.free_port(None).ok()?;
    Some(Offer {
        dns_name: tailnet.dns_name,
        port,
    })
}

/// Publish the accepted offer before setup writes the address down, so that a
/// refusal by Tailscale leaves the settings as they were.
pub(super) async fn publish_offer(
    root: &Path,
    offer: &Offer,
    host: &str,
    port: u16,
) -> Result<Published> {
    let executable = PathBuf::from(PROGRAM);
    let tailnet = Tailnet::read(&executable).await?;
    if tailnet.dns_name != offer.dns_name {
        bail!("this computer's Tailscale name changed during setup; run setup again");
    }
    let backend = backend(host, port)?;
    if tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
        && !crate::live_gateway::labby_answers_at(&Url::parse(&backend)?).await
    {
        bail!(
            "another program already answers at {backend}, so Labby was not published there; choose a free --port"
        );
    }
    let saved = onboarding::read_saved_server(root)?;
    Published::make(
        &executable,
        root,
        Record {
            dns_name: tailnet.dns_name,
            port: offer.port,
            backend,
            url: offer.url()?,
            previous_public_url: saved.env.get(PUBLIC_URL).cloned(),
        },
    )
    .await
}

/// A mapping that exists and is recorded, while the settings do not name it yet.
pub(super) struct Published {
    root: PathBuf,
    serve: BackgroundServe,
}

impl Published {
    /// The record comes first: a stop between the two steps leaves a mapping
    /// that `--off` still knows about.
    async fn make(executable: &Path, root: &Path, record: Record) -> Result<Self> {
        let serve = record.serve(executable);
        record.write(root)?;
        let published = Self {
            root: root.to_path_buf(),
            serve,
        };
        match published.serve.publish().await {
            Ok(()) => Ok(published),
            Err(error) => Err(published.undo(error).await),
        }
    }

    /// Take the mapping down after a later step failed.
    pub(super) async fn undo(self, error: anyhow::Error) -> anyhow::Error {
        match self.serve.withdraw().await {
            Ok(_) => match Record::remove(&self.root) {
                Ok(()) => error,
                Err(record) => error.context(record),
            },
            Err(cleanup) => error.context(format!(
                "Tailscale may still have the new address ({cleanup}); run `labby setup tailscale --off`"
            )),
        }
    }
}

/// How the operator agreed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consent {
    Given,
    Ask,
    /// Nobody can be asked.
    Missing,
    Preview,
}

impl Consent {
    fn from(args: &TailscaleArgs, format: OutputFormat) -> Self {
        if args.dry_run {
            Self::Preview
        } else if args.yes {
            Self::Given
        } else if interactive_allowed() && !format.is_json() {
            Self::Ask
        } else {
            Self::Missing
        }
    }

    /// `false` means that this is only a preview.
    fn obtain(self, explanation: &str, question: &str) -> Result<bool> {
        match self {
            Self::Given => Ok(true),
            Self::Preview => Ok(false),
            Self::Missing => Err(ToolError::Sdk {
                sdk_kind: "confirmation_required".into(),
                message: format!(
                    "{explanation}\nNothing was changed. Add --yes to do this without a prompt."
                ),
            }
            .into()),
            Self::Ask => {
                eprintln!("{explanation}\n");
                let agreed = prompt::menu(|| {
                    Confirm::with_theme(&ColorfulTheme::default())
                        .with_prompt(question)
                        .default(false)
                        .interact()
                })?;
                if agreed {
                    Ok(true)
                } else {
                    Err(cancelled_by_user("`labby setup tailscale`").into())
                }
            }
        }
    }
}

/// Where this computer's gateway keeps its settings, and which other settings
/// file the operator's own command line reads.
struct Place {
    executable: PathBuf,
    root: PathBuf,
    operator_env: Option<PathBuf>,
}

impl Place {
    fn find() -> Result<Self> {
        if !onboarding::installed_client_program(PROGRAM) {
            bail!(
                "Tailscale's command line is not installed here. Get it from https://tailscale.com/download, sign in, and try again"
            );
        }
        let own = crate::installation::InstallationPaths::resolve()?
            .root()
            .to_path_buf();
        let service = onboarding::system_service_root(&own)?;
        Ok(Self {
            executable: PROGRAM.into(),
            operator_env: match service {
                Some(_) => onboarding::sudo_operator_env()?,
                None => None,
            },
            root: service.unwrap_or(own),
        })
    }

    /// Settings files whose `LABBY_SERVER_URL` can name this gateway.
    fn env_files(&self) -> impl Iterator<Item = PathBuf> + '_ {
        std::iter::once(self.root.join(".env")).chain(self.operator_env.clone())
    }
}

pub(super) async fn run(args: TailscaleArgs, format: OutputFormat) -> Result<ExitCode> {
    let place = Place::find()?;
    let consent = Consent::from(&args, format);
    let outcome = if args.off {
        turn_off(&place, consent).await?
    } else {
        turn_on(&place, args.port, consent).await?
    };
    if format.is_json() {
        print(&outcome.json(), format)?;
    } else {
        write_line(outcome.text())?;
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Preview(String),
    /// The address was already there and in use.
    Unchanged {
        url: String,
    },
    On {
        url: String,
        /// What to allow at the sign-in provider, when it keeps such a list.
        callback: Option<String>,
        people_sign_in: bool,
    },
    NotSetUp,
    Off {
        mapping: MappingState,
        url: String,
        /// `false` when somebody had already given Labby another address.
        restored: bool,
    },
}

impl Outcome {
    fn json(&self) -> serde_json::Value {
        match self {
            Self::Preview(changes) => json!({"status": "preview", "changes": changes}),
            Self::Unchanged { url } => json!({"status": "already_set_up", "url": url}),
            Self::On { url, callback, .. } => json!({
                "status": "set_up",
                "url": url,
                "callback_url": callback,
                "restart_required": true,
                "undo": "labby setup tailscale --off",
            }),
            Self::NotSetUp => json!({"status": "not_set_up"}),
            Self::Off {
                mapping,
                url,
                restored,
            } => json!({
                "status": "removed",
                "url": url,
                "tailscale": match mapping {
                    MappingState::Exact => "removed",
                    MappingState::Free => "already_gone",
                    MappingState::Different => "left_alone",
                },
                "address_restored": restored,
                "restart_required": restored,
            }),
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Preview(changes) => {
                format!("{changes}\nThis was a preview. Nothing was changed.")
            }
            Self::Unchanged { url } => {
                format!("Labby already has this address from setup: {url}\nNothing was changed.")
            }
            Self::On {
                url,
                callback,
                people_sign_in,
            } => {
                let mut next = Vec::new();
                if let Some(callback) = callback {
                    next.push(format!(
                        "At your sign-in provider, allow this address: {callback}"
                    ));
                }
                next.push("Restart Labby.".to_owned());
                if *people_sign_in {
                    next.push(format!("Run `labby auth login --server {url}`."));
                }
                let next = next
                    .iter()
                    .enumerate()
                    .map(|(index, step)| format!("  {}. {step}\n", index + 1))
                    .collect::<String>();
                format!(
                    "Labby's address on your tailnet is {url}\n\nNext:\n{next}\nTo go back, run `labby setup tailscale --off`."
                )
            }
            Self::NotSetUp => {
                "Setup did not give Labby a Tailscale address here. Nothing was changed.".into()
            }
            Self::Off {
                mapping,
                url,
                restored,
            } => {
                let mapping = match mapping {
                    MappingState::Exact => format!("Tailscale no longer serves {url}."),
                    MappingState::Free => format!("Tailscale had already stopped serving {url}."),
                    MappingState::Different => format!(
                        "Somebody changed what Tailscale serves at {url}, so that was left alone. `tailscale serve status` shows it."
                    ),
                };
                let settings = if *restored {
                    "Labby has its earlier address back. Restart Labby to use it."
                } else {
                    "Labby already had another address, so its settings were left alone."
                };
                format!("{mapping}\n{settings}")
            }
        }
    }
}

fn saved_public_url(saved: &SavedServer) -> Option<String> {
    let config = &saved.config;
    saved
        .env
        .get(PUBLIC_URL)
        .cloned()
        .filter(|url| !url.trim().is_empty())
        .or_else(|| config.auth.as_ref()?.public_url.clone())
        .or_else(|| config.public_urls.as_ref()?.app.clone())
        .filter(|url| !url.trim().is_empty())
}

/// Whether the saved settings leave room for an address of setup's choosing.
pub(super) fn has_room(saved: &SavedServer) -> bool {
    saved_public_url(saved).is_none_or(|url| is_local_http(&url))
}

fn setting<'a>(saved: &'a SavedServer, key: &str) -> Option<&'a str> {
    saved
        .env
        .get(key)
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
}

/// Other devices will reach this gateway, so it must ask who they are.
fn require_sign_in(saved: &SavedServer) -> Result<bool> {
    let off = match crate::config::resolve_web_ui_auth_disabled_values(
        setting(saved, crate::config::WEB_UI_AUTH_DISABLED_ENV),
        setting(saved, crate::config::WEB_UI_AUTH_DISABLED_LEGACY_ENV),
    )? {
        Some(value) => value.disabled,
        None => saved.config.web.disable_auth.unwrap_or(false),
    };
    if off {
        bail!(
            "this Labby's web UI has sign-in turned off; turn it on before other devices can reach it"
        );
    }
    let oauth = setting(saved, "LABBY_AUTH_MODE")
        .or_else(|| saved.config.auth.as_ref()?.mode.as_deref())
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("oauth"));
    if !oauth && setting(saved, "LABBY_MCP_HTTP_TOKEN").is_none() {
        bail!(
            "this Labby has neither a token nor a sign-in; run `labby setup` before other devices can reach it"
        );
    }
    Ok(oauth)
}

/// The address to allow at a provider that keeps a list of them. Team MCP
/// logins register the new address themselves.
fn callback_to_allow(saved: &SavedServer, url: &str) -> Option<String> {
    use labby_auth::config::InboundProviderKind as Kind;
    let auth = saved.config.auth.as_ref();
    let kind = match setting(saved, "LABBY_AUTH_PROVIDER").or_else(|| auth?.provider.as_deref()) {
        Some(provider) => Kind::parse(provider)?,
        None => {
            setting(saved, "LABBY_GOOGLE_CLIENT_ID")
                .or_else(|| auth?.google_client_id.as_deref())?;
            Kind::Google
        }
    };
    (kind != Kind::McpTeam).then(|| format!("{url}{}", kind.callback_path()))
}

async fn turn_on(place: &Place, requested: Option<u16>, consent: Consent) -> Result<Outcome> {
    let root = &place.root;
    let env = root.join(".env");
    if crate::config::env_key_set_outside_dotenv(PUBLIC_URL) {
        bail!(
            "LABBY_PUBLIC_URL is set outside {}, so setup cannot change it; nothing was changed",
            env.display()
        );
    }
    let saved = onboarding::read_saved_server(root)?;
    let port = saved.port()?.unwrap_or(onboarding::DEFAULT_PORT);
    let host = saved
        .host()?
        .unwrap_or_else(|| onboarding::DEFAULT_HOST.into());
    let backend = backend(&host, port)?;
    let people_sign_in = require_sign_in(&saved)?;
    let current = saved_public_url(&saved);
    let earlier = Record::read(root)?;
    let in_use = earlier
        .as_ref()
        .is_some_and(|record| current.as_deref() == Some(record.url.as_str()));

    if let Some(current) = current.as_deref()
        && !in_use
        && !is_local_http(current)
    {
        bail!(invalid(format!(
            "this Labby already has its own address, {current}. Remove LABBY_PUBLIC_URL from its settings first if you want a Tailscale address instead. Nothing was changed"
        )));
    }
    let tailnet = Tailnet::read(&place.executable).await?;

    // A mapping from an earlier run is replaced only while it is still exactly
    // the one setup made.
    let mut stale = None;
    let mut external_port = requested;
    if let Some(record) = earlier.as_ref() {
        let serve = record.serve(&place.executable);
        let state = serve.state_in(&tailnet.serving);
        let wanted = requested.is_none_or(|port| port == record.port);
        if in_use
            && wanted
            && state == MappingState::Exact
            && record.backend == backend
            && record.dns_name == tailnet.dns_name
        {
            return Ok(Outcome::Unchanged {
                url: record.url.clone(),
            });
        }
        if state == MappingState::Exact {
            stale = Some(serve);
        }
        if state != MappingState::Different {
            external_port = external_port.or(Some(record.port));
        }
    }
    let external_port = match (&stale, external_port) {
        (Some(serve), Some(port)) if serve.external_port == port => port,
        (_, port) => tailnet.free_port(port)?,
    };

    let local = Url::parse(&backend)?;
    if !crate::live_gateway::labby_answers_at(&local).await {
        bail!("no Labby answers at {backend}. Start it there, then try again; nothing was changed");
    }

    let url = address(&tailnet.dns_name, external_port)?;
    let explanation = format!(
        "This gives Labby an https address on your tailnet: {url}\n  - Tailscale serves it to devices on your tailnet, not to the internet. Signing in stays required.\n  - LABBY_PUBLIC_URL in {} changes from {} to the new address.\n  - You then restart Labby. Apps that are signed in to it may have to sign in again.\n  - `labby setup tailscale --off` undoes it.",
        env.display(),
        current.as_deref().unwrap_or("nothing"),
    );
    if !consent.obtain(&explanation, "Set this address up?")? {
        return Ok(Outcome::Preview(explanation));
    }

    if let Some(serve) = stale {
        serve.withdraw().await?;
    }
    let record = Record {
        dns_name: tailnet.dns_name,
        port: external_port,
        backend,
        url: url.clone(),
        previous_public_url: match &earlier {
            Some(record) if in_use => record.previous_public_url.clone(),
            _ => saved.env.get(PUBLIC_URL).cloned(),
        },
    };
    let made = match Published::make(&place.executable, root, record).await {
        Ok(published) => {
            let was = earlier.as_ref().map(|record| record.url.as_str());
            match name_new_address(place, &url, port, was) {
                Ok(()) => Ok(()),
                Err(error) => Err(published.undo(error).await),
            }
        }
        Err(error) => Err(error),
    };
    if let Err(error) = made {
        // The settings still name the earlier address, so `--off` has to know
        // what was there before it.
        if let Some(record) = earlier.filter(|_| in_use) {
            record.write(root)?;
        }
        return Err(error);
    }
    Ok(Outcome::On {
        callback: if people_sign_in {
            callback_to_allow(&saved, &url)
        } else {
            None
        },
        url,
        people_sign_in,
    })
}

/// Point the settings at the new address, or put back what was changed.
fn name_new_address(place: &Place, url: &str, port: u16, was: Option<&str>) -> Result<()> {
    let mut changed: Vec<(PathBuf, &str, Option<String>)> = Vec::new();
    let written = (|| {
        for file in place.env_files() {
            let server = onboarding::read_env(&file, SERVER_URL);
            let mut entries = Vec::new();
            if file == place.root.join(".env") {
                entries.push((PUBLIC_URL, onboarding::read_env(&file, PUBLIC_URL)));
            }
            if server
                .as_deref()
                .is_some_and(|server| local_address_of(server, port) || Some(server) == was)
            {
                entries.push((SERVER_URL, server));
            }
            for (key, before) in entries {
                onboarding::merge_env(&file, vec![EnvEntry::new(key, url).force()])?;
                changed.push((file.clone(), key, before));
            }
        }
        Ok(())
    })();
    written.map_err(|error: anyhow::Error| {
        for (file, key, before) in changed.into_iter().rev() {
            if let Err(restore) = env_merge::restore_key(&file, key, before.as_deref()) {
                return error.context(format!(
                    "{key} in {} was not restored: {restore}",
                    file.display()
                ));
            }
        }
        error
    })
}

async fn turn_off(place: &Place, consent: Consent) -> Result<Outcome> {
    let root = &place.root;
    let Some(record) = Record::read(root)? else {
        return Ok(Outcome::NotSetUp);
    };
    let saved = onboarding::read_saved_server(root)?;
    let named = setting(&saved, PUBLIC_URL) == Some(record.url.as_str());
    let before = record.previous_public_url.as_deref();
    let explanation = format!(
        "This takes down {}, which setup made with Tailscale. {} Other Tailscale addresses stay as they are.",
        record.url,
        if named {
            format!(
                "Labby goes back to {}.",
                before.unwrap_or("having no public address")
            )
        } else {
            "Labby already has another address and keeps it.".to_owned()
        },
    );
    if !consent.obtain(&explanation, "Take this address down?")? {
        return Ok(Outcome::Preview(explanation));
    }
    let mapping = record.serve(&place.executable).withdraw().await?;
    if named {
        env_merge::restore_key(&root.join(".env"), PUBLIC_URL, before)
            .map_err(|error| anyhow::anyhow!("restore {PUBLIC_URL}: {error}"))?;
    }
    let (_, port) = saved.listener();
    for file in place.env_files() {
        if onboarding::read_env(&file, SERVER_URL).as_deref() == Some(record.url.as_str()) {
            let local = format!("http://127.0.0.1:{port}");
            onboarding::merge_env(&file, vec![EnvEntry::new(SERVER_URL, local).force()])?;
        }
    }
    Record::remove(root)?;
    Ok(Outcome::Off {
        mapping,
        url: record.url,
        restored: named,
    })
}

#[cfg(all(test, unix))]
#[path = "tailscale_tests.rs"]
mod tests;
