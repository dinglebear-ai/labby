//! The relay: one Labby (the main one) holds accounts, and the owner's other
//! Labbys join it, borrow those accounts and reach each other's agent hosts
//! through it. See `docs/design/AGENT_HOST_RELAY.md`.
//!
//! A machine that joins calls out and keeps that connection, so it needs no
//! address of its own. [`hub`] is the main Labby's side, `link` a joined
//! machine's. What both keep is in `labby_agent_host::accounts`; this module
//! has what goes over the network, and the `agent_host.relay.*` actions.
//!
//! Nothing here logs a login, a code, a key, or what passes through a tunnel.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use labby_agent_host::accounts::{
    Accounts, Asking, Catalog, Joined, Lender, Machine, MadeBy, NextAccount, Purpose, UsageWindow,
};
use labby_agent_host::host::Connection;
use labby_agent_host::usage::{Usage, UsageRow};
use labby_agent_host::{AccountId, AgentHostError, OwnerId, SecretValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::automations::AdministratorGate;
use super::mcp_tokens::AgentMcpTokens;
use super::shared_settings::SharedSettings;
use super::{AgentHostDispatchContext, SERVICE, tool_error, unknown_action};
use crate::config::AgentHostPreferences;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{optional_bool, optional_str, require_str, to_json};

mod breaker;
pub mod hub;
mod link;
mod local_tasks;

use hub::Hub;
use link::{Link, Network};
use local_tasks::LocalTasks;

/// Where the relay answers, under a Labby's own address.
pub const PATH: &str = "/agent-relay";
/// The header that says which opening a tunnel is for.
pub const TICKET_HEADER: &str = "x-labby-relay-ticket";
/// Advertised only on a connection that accepts remote device approval.
pub const CODEX_SIGN_IN_HEADER: &str = "x-labby-relay-codex-sign-in";
/// The error kind that tells a machine its relay key is worth nothing now.
/// Only this ends a link: a proxy between the two can answer 401 as well.
pub const KEY_REFUSED: &str = "relay_key_refused";
/// The one for a request without a relay key. A machine always shows its own,
/// so something on the way took it out, and the link goes on trying.
pub const KEY_MISSING: &str = "relay_key_missing";
/// The largest message of an agent host, as its own socket takes it from a
/// client; what a host sends can be larger.
pub const MAX_MESSAGE_BYTES: usize = 64 << 20;
/// Messages that wait in one direction of a tunnel before the sender does.
const TUNNEL_BUFFER: usize = 64;
/// Bound ordinary shutdown waiting without claiming a timed-out worker stopped.
const LOCAL_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

/// What the main Labby tells a machine that is connected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToMachine {
    /// Something it shares changed: ask for it again.
    Changed,
    /// Approve a borrowed Codex login on this machine over a one-use tunnel.
    Codex {
        /// One-use ticket like an agent host opening.
        ticket: String,
        /// Account shared by this main Labby.
        account: AccountId,
        /// The only operations accepted on this tunnel.
        operation: CodexOperation,
    },
    /// Somebody opens the machine's agent host: dial back with this ticket.
    Open {
        /// Good for one tunnel, within seconds.
        ticket: String,
    },
}

/// Codex device approval stays on the machine that owns the Codex home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexOperation {
    /// Check readiness.
    Check,
    /// Start device authorization.
    Start,
    /// Wait for browser approval of this sign-in.
    Finish(String),
    /// Stop this sign-in.
    Cancel(String),
}

type CodexReply = Result<Value, (String, String)>;

/// What a connected machine tells the main Labby.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromMachine {
    /// Its agent host does not open for this ticket.
    Refused {
        /// Which opening.
        ticket: String,
        /// Why, for the person who asked.
        reason: String,
    },
}

/// What a machine sends to join.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    /// The one-time code.
    pub code: String,
    /// Its own installation id.
    pub installation: String,
}

/// What it gets for a good code.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinAnswer {
    /// Its relay key.
    pub key: String,
    /// What it is called on the main Labby.
    pub machine: String,
    /// The main Labby's installation id.
    pub labby: String,
    /// The main Labby's name.
    pub labby_name: String,
    /// Whether it may only borrow accounts.
    pub accounts_only: bool,
}

/// What a machine heard of the limits of an account it borrowed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Heard {
    account_id: AccountId,
    version: String,
    windows: Vec<UsageWindow>,
}

/// The state of a machine's borrowing, sent on each connection, when either
/// side changes and every few minutes. It carries all of it each time, so one
/// that was lost, or a crash on either side, is made good by the next.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncRequest {
    /// The accounts it holds on loan. Loans not named here end.
    #[serde(default)]
    held: Vec<AccountId>,
    #[serde(default)]
    heard: Vec<Heard>,
}

/// The main Labby's answer to [`SyncRequest`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncAnswer {
    catalog: Catalog,
    /// The owner's other machines, and the main Labby itself, if this one may
    /// open them.
    #[serde(default)]
    machines: Vec<OtherMachine>,
    /// The main Labby's settings, for a machine that follows them. A Labby that
    /// takes them from another itself gives none, so they never go in a circle.
    /// Read apart, since loans do not wait for them.
    #[serde(default)]
    settings: Option<Value>,
}

/// The main Labby's answer to a [`labby_agent_host::accounts::LimitReport`].
/// `None` when the account's pool does not switch.
#[derive(Debug, Serialize, Deserialize)]
struct LimitAnswer(Option<NextAccount>);

/// A Labby that a joined machine can open through the main one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherMachine {
    name: String,
    connected: bool,
}

/// Opens this Labby's own agent host for an owner.
pub type OpenHost = Arc<dyn Fn(OwnerId) -> Asking<'static, Connection> + Send + Sync>;

/// Opens this Labby's record of token use.
pub type OpenUsage = Arc<dyn Fn() -> BoxFuture<'static, Result<Usage, ToolError>> + Send + Sync>;

/// What a machine sends of what its owner's turns used.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageCopy {
    rows: Vec<UsageRow>,
}

/// The main Labby's answer to [`UsageCopy`]. That it cannot save them now is
/// an answer and not an error, so that it keeps no chat from borrowing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageCopied {
    /// How many of the rows were new or newer.
    #[serde(default)]
    saved: usize,
    /// Why none were saved, when they should be sent again later.
    #[serde(default)]
    not_now: Option<String>,
}

/// What a Labby's relay needs to know of it.
pub struct Setup {
    /// The installation's accounts.
    pub accounts: Arc<Accounts>,
    /// Its installation id.
    pub installation: String,
    /// What its machines call it.
    pub name: String,
    /// Its own address, for join codes, when it has one.
    pub public_url: Option<String>,
    /// Its agent host.
    pub open_host: OpenHost,
    /// Its record of token use.
    pub open_usage: OpenUsage,
    /// Its settings, as far as Labbys share them.
    pub settings: SharedSettings,
}

/// One Labby's relay, in both roles: what it shares, and what it joined.
pub struct Relay {
    accounts: Arc<Accounts>,
    installation: String,
    name: String,
    public_url: Option<String>,
    open_host: OpenHost,
    open_usage: OpenUsage,
    settings: SharedSettings,
    network: Network,
    /// The main Labby's side.
    pub hub: Hub,
    links: Mutex<HashMap<OwnerId, Arc<Link>>>,
    /// Owns local link futures, including links replaced by a later join.
    local_tasks: Arc<LocalTasks>,
    /// Joining and leaving, one at a time: what is stored and the link that
    /// runs have to be of the same join.
    moving: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for Relay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Relay")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

static RELAY: OnceLock<Arc<Relay>> = OnceLock::new();
static RELAY_STARTUP: OnceLock<LocalTasks> = OnceLock::new();

/// The installation's relay, once [`start`] ran.
pub fn installation_relay() -> Option<Arc<Relay>> {
    RELAY.get().cloned()
}

/// Start the installation's relay in the background and connect to the Labbys
/// it joined. Labby serves without it meanwhile, and it is tried again for as
/// long as it cannot start.
pub fn start(
    preferences: AgentHostPreferences,
    tokens: Option<Arc<AgentMcpTokens>>,
    gate: AdministratorGate,
    installation: String,
    public_url: Option<String>,
) {
    let startup = RELAY_STARTUP.get_or_init(LocalTasks::default);
    startup.spawn(async move {
        let name = own_name(preferences.name.as_deref());
        for tries in 1.. {
            let of_usage = preferences.clone();
            let host = (preferences.clone(), tokens.clone(), gate.clone());
            let open_host: OpenHost = Arc::new(move |owner| {
                let (preferences, tokens, gate) = host.clone();
                Box::pin(async move {
                    let opened = super::installation_host(&preferences, tokens, gate).await;
                    let (host, _) = opened.map_err(|error| {
                        AgentHostError::Unavailable(error.user_message().to_owned())
                    })?;
                    Ok(host.connector()(owner, None))
                })
            });
            let open_usage: OpenUsage = Arc::new(move || {
                let preferences = of_usage.clone();
                Box::pin(async move { super::installation_usage(&preferences).await })
            });
            let started = async {
                let relay = match RELAY.get() {
                    Some(relay) => Arc::clone(relay),
                    None => {
                        let relay = Relay::new(Setup {
                            accounts: super::installation_accounts(&preferences).await?,
                            installation: installation.clone(),
                            name: name.clone(),
                            public_url: public_url.clone(),
                            open_host,
                            open_usage,
                            settings: super::installation_settings()?,
                        })?;
                        Arc::clone(RELAY.get_or_init(|| relay))
                    }
                };
                let joined = relay.connect_joined().await?;
                if joined == 0 && super::account_idle_census(&relay.accounts).await {
                    super::account_relay_idle();
                } else {
                    super::withdraw_relay_use();
                }
                Ok::<_, ToolError>(joined)
            };
            let error = match started.await {
                Ok(joined) => {
                    tracing::info!(
                        service = SERVICE,
                        event = "relay.start",
                        outcome = "started",
                        name = %name,
                        joined,
                        "the agent host relay started"
                    );
                    return;
                }
                Err(error) => error,
            };
            super::withdraw_host_idle();
            super::withdraw_relay_idle();
            let wait = breaker::wait_after(tries, None);
            tracing::error!(
                service = SERVICE,
                event = "relay.start",
                outcome = "failed",
                kind = error.kind(),
                reason = %error.user_message(),
                retry_in_ms = wait.as_millis(),
                "the agent host relay could not start; accounts of other Labbys cannot be used"
            );
            tokio::time::sleep(wait).await;
        }
    });
}

/// What this Labby's machines call it: the configured name, or the host's.
fn own_name(configured: Option<&str>) -> String {
    let host = || {
        #[cfg(unix)]
        let host = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        #[cfg(not(unix))]
        let host = std::env::var("COMPUTERNAME").unwrap_or_default();
        host.split('.').next().unwrap_or_default().to_owned()
    };
    let name = configured.map_or_else(host, str::to_owned);
    let name: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let name = name.trim_start_matches('.');
    if name.is_empty() {
        "labby".into()
    } else {
        name.to_owned()
    }
}

/// Give back what was borrowed and close the relay, if it was started. Serve
/// calls this on shutdown.
pub async fn shut_down() {
    // Cancel and join the startup retry before consulting RELAY. If it
    // does not settle by the deadline, report the local outcome as unknown.
    let startup_settled = RELAY_STARTUP
        .get_or_init(LocalTasks::default)
        .close_and_wait(LOCAL_JOIN_TIMEOUT)
        .await;
    if !startup_settled {
        super::withdraw_relay_idle();
        tracing::warn!(
            service = SERVICE,
            event = "relay.stop",
            "relay startup worker settlement is unconfirmed"
        );
    }
    if let Some(relay) = RELAY.get() {
        let idle = relay.shutdown_observed().await;
        if startup_settled && idle {
            super::settle_idle_relay();
        } else {
            super::withdraw_relay_idle();
        }
    } else {
        super::withdraw_relay_idle();
    }
}

impl Relay {
    /// A relay that is not connected to anything yet.
    pub fn new(setup: Setup) -> Result<Arc<Self>, ToolError> {
        let relay = Arc::new(Self {
            hub: Hub::new(
                Arc::clone(&setup.accounts),
                setup.name.clone(),
                Arc::clone(&setup.open_usage),
                setup.settings.clone(),
            ),
            accounts: setup.accounts,
            installation: setup.installation,
            name: setup.name,
            public_url: setup.public_url,
            open_host: setup.open_host,
            open_usage: setup.open_usage,
            settings: setup.settings,
            network: Network::new()?,
            links: Mutex::default(),
            local_tasks: Arc::new(LocalTasks::default()),
            moving: tokio::sync::Mutex::default(),
        });
        relay
            .accounts
            .set_lender(Arc::new(Links(Arc::downgrade(&relay))));
        let (hub, mut changes) = (Arc::downgrade(&relay), relay.accounts.changes());
        relay.local_tasks.spawn(async move {
            while changes.changed().await.is_ok() {
                // One action often makes several changes.
                tokio::time::sleep(Duration::from_millis(100)).await;
                changes.mark_unchanged();
                let Some(relay) = hub.upgrade() else { return };
                relay.hub.tell_all(&ToMachine::Changed);
            }
        });
        Ok(relay)
    }

    /// Connect to every Labby somebody here joined.
    /// Returns how many.
    pub async fn connect_joined(&self) -> Result<usize, ToolError> {
        let mut count = 0;
        for joined in self.accounts.joined().await.map_err(tool_error)? {
            if let Some(why) = &joined.ended {
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.ended",
                    labby = %joined.labby_name,
                    machine = %joined.machine,
                    reason = %why,
                    "this machine is not connected to the Labby it joined; join it again"
                );
            }
            self.connect(joined)?;
            count += 1;
        }
        self.settings.say_followed(&self.accounts).await;
        Ok(count)
    }

    /// Give back every loan and close every connection, before Labby stops.
    pub async fn shut_down(&self) {
        self.shutdown_observed().await;
    }

    async fn shutdown_observed(&self) -> bool {
        // Stop new local relay work and await the connection loops/tunnels
        // before the final best-effort loan return. A local join is not
        // authoritative evidence that the remote has settled those loans.
        self.local_tasks.close();
        let links: Vec<_> = self.links().drain().map(|(_, link)| link).collect();
        let idle = links.is_empty() && self.hub.idle();
        for link in &links {
            link.close();
        }
        let workers_settled = self.local_tasks.close_and_wait(LOCAL_JOIN_TIMEOUT).await;
        if !workers_settled {
            tracing::warn!(
                service = SERVICE,
                event = "relay.stop",
                "local relay worker settlement is unconfirmed"
            );
        }
        for link in links {
            link.give_back().await;
        }
        self.hub.close();
        idle && workers_settled && self.hub.idle()
    }

    fn links(&self) -> MutexGuard<'_, HashMap<OwnerId, Arc<Link>>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn link(&self, owner: &OwnerId) -> Option<Arc<Link>> {
        self.links().get(owner).cloned()
    }

    fn connect(&self, joined: Joined) -> Result<Arc<Link>, ToolError> {
        // Hold admission until the link's workers and its owning map entry
        // are both registered. Shutdown closes admission before draining.
        let admission = self.local_tasks.admit().ok_or_else(|| {
            tool_error(AgentHostError::Unavailable("the relay is closing".into()))
        })?;
        super::withdraw_relay_use();
        let owner = joined.owner.clone();
        let link = Link::start(
            joined,
            Arc::clone(&self.accounts),
            self.network.clone(),
            Arc::clone(&self.open_host),
            Arc::clone(&self.open_usage),
            self.settings.clone(),
            (Arc::clone(&self.local_tasks), &admission),
        );
        if let Some(before) = self.links().insert(owner, Arc::clone(&link)) {
            before.close();
        }
        Ok(link)
    }

    /// The agent host of `machine`, one of the owner's: one that joined this
    /// Labby, or one that this Labby reaches through the Labby it joined.
    /// `None` when the owner has no such machine.
    pub async fn open(
        &self,
        owner: &OwnerId,
        machine: &str,
    ) -> Result<Option<Connection>, ToolError> {
        if let Some(found) = self.hub.open(owner, machine).await? {
            return Ok(Some(found));
        }
        match self.link(owner) {
            Some(link) if link.knows(machine) => link.open(machine).await.map(Some),
            _ => Ok(None),
        }
    }

    /// The agent host `machine` asks for by name: this Labby's own, or that of
    /// another machine of the same owner that joined it. Never one this Labby
    /// reaches through a Labby it joined itself.
    pub async fn open_for(&self, machine: &Machine, name: &str) -> Result<Connection, ToolError> {
        if machine.accounts_only {
            return Err(ToolError::Forbidden {
                message: format!(
                    "`{}` joined {} to borrow accounts only, so it opens no chats there. To allow it, join again with a code from `labby auth account relay invite --open-chats`",
                    machine.name, self.name
                ),
                required_scopes: Vec::new(),
            });
        }
        if name == self.name {
            tracing::info!(
                service = SERVICE,
                event = "relay.open",
                outcome = "opened",
                machine = %machine.name,
                "a joined machine opened this Labby's agent host"
            );
            return (self.open_host)(machine.owner.clone())
                .await
                .map_err(tool_error);
        }
        self.hub.open(&machine.owner, name).await?.ok_or_else(|| {
            tool_error(AgentHostError::NotFound(format!(
                "a machine named `{name}` on {}",
                self.name
            )))
        })
    }

    /// Take a machine in for the code it sent.
    /// `from` is the address it came from, for the log.
    pub async fn accept(
        &self,
        request: JoinRequest,
        from: Option<IpAddr>,
    ) -> Result<JoinAnswer, ToolError> {
        if request.installation == self.installation {
            return Err(invalid(
                "code",
                "this code is for another machine: it was made on this same Labby. Use it on the machine that should join",
            ));
        }
        let accepted = match self
            .accounts
            .accept(&request.code, &request.installation)
            .await
        {
            Ok(taken) => taken,
            Err(error) => {
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.join",
                    outcome = "refused",
                    kind = error.kind(),
                    from = from.map(tracing::field::display),
                    "a machine could not join this Labby"
                );
                return Err(tool_error(error));
            }
        };
        // The durable acceptance is authoritative. The enclosing admitted
        // request still owns its ingress lease until the response completes.
        super::withdraw_relay_use();
        // Its old key may be why it joins again, so what that opened ends now.
        if let Some(before) = &accepted.replaced {
            self.hub.send_away(before);
        }
        let (machine, key) = (accepted.machine, accepted.key);
        tracing::info!(
            service = SERVICE,
            event = "relay.join",
            outcome = "joined",
            machine = %machine.name,
            replaced = accepted.replaced.is_some(),
            accounts_only = machine.accounts_only,
            from = from.map(tracing::field::display),
            "a machine joined this Labby"
        );
        Ok(JoinAnswer {
            key: key.expose().to_owned(),
            machine: machine.name,
            labby: self.installation.clone(),
            labby_name: self.name.clone(),
            accounts_only: machine.accounts_only,
        })
    }

    async fn join(&self, owner: &OwnerId, params: &Value) -> Result<Value, ToolError> {
        let (address, code) =
            link::address_and_code(optional_str(params, "url")?, require_str(params, "code")?)?;
        let accounts_only = accounts_only(params)?;
        let follow = optional_bool(params, "follow_settings")?;
        let _one = self.moving.lock().await;
        let current = self.accounts.joined().await.map_err(tool_error)?;
        let current = current
            .into_iter()
            .find(|joined| joined.owner == *owner && joined.ended.is_none());
        let elsewhere = |joined: &Joined| ToolError::Conflict {
            message: format!(
                "this machine joined {} already, at {}. Leave it first with agent_host.relay.leave",
                joined.labby_name, joined.url
            ),
            existing_id: joined.labby_name.clone(),
        };
        // Asked before the code is used up.
        if let Some(joined) = current.as_ref().filter(|joined| joined.url != address) {
            return Err(elsewhere(joined));
        }
        if follow.is_some()
            && let Some((other, labby)) = self.accounts.settings_from().await.map_err(tool_error)?
            && other != *owner
        {
            return Err(tool_error(labby_agent_host::accounts::settings_taken(
                &labby,
            )));
        }
        let request = JoinRequest {
            code: code.expose().to_owned(),
            installation: self.installation.clone(),
        };
        // A failed response cannot prove the remote did not accept the join.
        // Withdraw relay proof before sending the actual request.
        super::withdraw_relay_use();
        let answer = self.network.join(&address, &request).await?;
        if let Some(joined) = current
            .as_ref()
            .filter(|joined| joined.labby != answer.labby)
        {
            return Err(elsewhere(joined));
        }
        labby_agent_host::accounts::valid_home(&answer.labby, &answer.labby_name, &answer.machine)
            .map_err(tool_error)?;
        let joined = Joined {
            owner: owner.clone(),
            url: address,
            labby: answer.labby,
            labby_name: answer.labby_name,
            machine: answer.machine,
            key: SecretValue::new(answer.key),
            accounts_only,
            ended: None,
        };
        self.accounts
            .save_joined(&joined)
            .await
            .map_err(tool_error)?;
        tracing::info!(
            service = SERVICE,
            event = "relay.join",
            outcome = "joined",
            labby = %joined.labby_name,
            machine = %joined.machine,
            accounts_only,
            "this machine joined another Labby"
        );
        // Before the first exchange, so that one brings them. What a machine
        // that joins again had chosen stays unless it says otherwise.
        let chosen = match follow {
            Some(follow) => self.choose_settings(owner, follow).await,
            None => Ok(()),
        };
        // The remote join may already have succeeded. A locally closing
        // relay must not publish a link whose workers cannot be admitted.
        let link = self.connect(joined)?;
        link.settled(Duration::from_secs(8)).await;
        chosen?;
        self.status(owner).await
    }

    async fn choose_settings(&self, owner: &OwnerId, follow: bool) -> Result<(), ToolError> {
        let _held = self.settings.hold().await;
        let labby = self
            .accounts
            .follow_settings(owner, follow)
            .await
            .map_err(tool_error)?;
        tracing::info!(
            service = SERVICE,
            event = "relay.settings",
            labby = %labby,
            follow,
            "where this Labby takes its settings from was chosen"
        );
        self.settings.say_followed(&self.accounts).await;
        Ok(())
    }

    /// Tell the machines when this Labby's settings are others than they were
    /// last told. For when `config.toml` was changed.
    pub(crate) async fn settings_changed(&self) {
        if self.hub.has_new_settings().await {
            self.hub.tell_all(&ToMachine::Changed);
        }
    }

    async fn leave(&self, owner: &OwnerId) -> Result<Value, ToolError> {
        let _one = self.moving.lock().await;
        let joined = self.accounts.joined().await.map_err(tool_error)?;
        let Some(joined) = joined.into_iter().find(|joined| joined.owner == *owner) else {
            return Err(tool_error(AgentHostError::NotFound(
                "a Labby that this machine joined".into(),
            )));
        };
        // Said first, while the key still works. Without an answer this
        // machine leaves all the same.
        let link = self.links().remove(owner);
        let told = match &link {
            Some(link) => {
                link.close();
                link.say_goodbye().await
            }
            None => false,
        };
        let _held = self.settings.hold().await;
        self.accounts
            .forget_joined(owner)
            .await
            .map_err(tool_error)?;
        self.settings.say_followed(&self.accounts).await;
        tracing::info!(
            service = SERVICE,
            event = "relay.leave",
            labby = %joined.labby_name,
            machine = %joined.machine,
            told,
            "this machine left the Labby it joined"
        );
        let message = if told || joined.ended.is_some() {
            format!(
                "Left {}. Its accounts cannot start chats here any more.",
                joined.labby_name
            )
        } else {
            format!(
                "Left {0}, which could not be told. Remove `{1}` there too, with agent_host.relay.remove.",
                joined.labby_name, joined.machine
            )
        };
        Ok(json!({ "left": joined.labby_name, "told": told, "message": message }))
    }

    /// OWNER's machines that joined this Labby.
    pub(super) async fn machines(&self, owner: &OwnerId) -> Result<Vec<Machine>, ToolError> {
        self.accounts.machines(owner).await.map_err(tool_error)
    }

    /// OWNER's machine NAME, if it joined this Labby.
    pub(super) async fn machine(
        &self,
        owner: &OwnerId,
        name: &str,
    ) -> Result<Option<Machine>, ToolError> {
        let machines = self.machines(owner).await?;
        Ok(machines.into_iter().find(|machine| machine.name == name))
    }

    /// What OWNER's device NAME needs to join this Labby at URL, or at its own
    /// public address, and only borrow.
    pub(super) async fn code_for(
        &self,
        owner: &OwnerId,
        name: &str,
        made_by: Option<MadeBy>,
        url: Option<&str>,
    ) -> Result<Value, ToolError> {
        let url = url.or(self.public_url.as_deref()).ok_or_else(|| {
            invalid(
                "url",
                "this Labby has no public address, so the device cannot find it: set LABBY_PUBLIC_URL, or give the https:// address the device reaches it at",
            )
        })?;
        if name == self.name {
            return Err(invalid(
                "name",
                "this Labby has that name itself: add the device under another one",
            ));
        }
        // Checked here, where the person can put it right.
        link::address_and_code(Some(url), "x")?;
        let invite = self
            .accounts
            .invite(owner, name, true, made_by)
            .await
            .map_err(tool_error)?;
        Ok(json!({ "url": url, "code": invite.code.expose(), "accounts_only": true }))
    }

    /// Void a code for NAME that was not used.
    pub(super) async fn withdraw_code(&self, owner: &OwnerId, name: &str) -> Result<(), ToolError> {
        self.accounts
            .withdraw_code(owner, name)
            .await
            .map_err(tool_error)
    }

    async fn status(&self, owner: &OwnerId) -> Result<Value, ToolError> {
        let machines = self.accounts.machines(owner).await.map_err(tool_error)?;
        let machines = machines
            .into_iter()
            .map(|machine| {
                let approval = self.hub.codex_sign_in(&machine.id);
                let mut view = to_json(machine)?;
                view["connected"] = approval.is_some().into();
                view["codex_sign_in"] = approval.unwrap_or(false).into();
                Ok(view)
            })
            .collect::<Result<Vec<_>, ToolError>>()?;
        let mut joined = self.link(owner).map(|link| link.view());
        if let Some(joined) = &mut joined {
            let from = self.accounts.settings_from().await.map_err(tool_error)?;
            joined["settings"]["following"] =
                from.is_some_and(|(follower, _)| follower == *owner).into();
        }
        // A first OAuth upstream is loaded only after restart. Check this
        // daemon's prerequisites before a client persists one on joining.
        let can_add_oauth_upstream = self.public_url.is_some()
            && std::env::var("LABBY_OAUTH_ENCRYPTION_KEY")
                .is_ok_and(|key| labby_auth::upstream::encryption::load_key(&key).is_ok());
        Ok(
            json!({ "name": self.name, "machines": machines, "joined": joined,
            "can_add_oauth_upstream": can_add_oauth_upstream }),
        )
    }
}

/// [`Lender`] over whichever Labby each owner joined.
struct Links(std::sync::Weak<Relay>);

impl Links {
    fn of(&self, owner: &OwnerId) -> labby_agent_host::Result<Arc<Link>> {
        self.0
            .upgrade()
            .and_then(|relay| relay.link(owner))
            .ok_or_else(|| {
                AgentHostError::Unavailable(
                    "this machine is not connected to the Labby that shares this account; see agent_host.relay.status".into(),
                )
            })
    }
}

impl Lender for Links {
    fn borrow<'a>(
        &'a self,
        owner: &'a OwnerId,
        account: &'a labby_agent_host::accounts::Account,
        purpose: Purpose,
    ) -> Asking<'a, SecretValue> {
        Box::pin(async move { self.of(owner)?.borrow(account, purpose).await })
    }

    fn look_over(&self, owner: &OwnerId, account: &AccountId) {
        if let Ok(link) = self.of(owner) {
            link.look_over(account);
        }
    }

    fn answers(&self, owner: &OwnerId) -> bool {
        self.of(owner).is_ok_and(|link| link.answers())
    }

    fn using(&self, owner: &OwnerId, account: &labby_agent_host::accounts::Account) {
        if let Ok(link) = self.of(owner) {
            link.using(account);
        }
    }

    fn at_limit<'a>(
        &'a self,
        owner: &'a OwnerId,
        account: &'a AccountId,
        usable: Vec<AccountId>,
    ) -> Asking<'a, Option<NextAccount>> {
        Box::pin(async move { self.of(owner)?.at_limit(account, usable).await })
    }
}

/// The relay, or what to do when there is none.
pub(super) fn started(context: &AgentHostDispatchContext) -> Result<&Arc<Relay>, ToolError> {
    context.relay.as_ref().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: "this Labby's relay did not start; its log says why (relay.start)".into(),
    })
}

/// An agent host is a shell on its machine, so joining opens none by itself.
fn accounts_only(params: &Value) -> Result<bool, ToolError> {
    Ok(optional_bool(params, "accounts_only")?.unwrap_or(true))
}

/// `agent_host.relay.*`, for a bound owner.
pub(super) async fn dispatch(
    context: &AgentHostDispatchContext,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let (accounts, owner) = (&context.accounts, &context.owner);
    let relay = started(context)?;
    match action {
        "agent_host.relay.status" => relay.status(owner).await,
        "agent_host.relay.invite" => {
            let name = require_str(params, "machine")?;
            if name.trim() == relay.name {
                return Err(invalid(
                    "machine",
                    "this Labby has that name itself; give the machine another one",
                ));
            }
            let accounts_only = accounts_only(params)?;
            let invite = accounts
                .invite(owner, name, accounts_only, context.made_by.clone())
                .await
                .map_err(tool_error)?;
            tracing::info!(
                service = SERVICE,
                event = "relay.invite",
                machine = %invite.machine,
                accounts_only,
                "a join code was made"
            );
            let code = link::code_with_address(relay.public_url.as_deref(), &invite.code);
            Ok(json!({
                "code": code,
                "machine": invite.machine,
                "expires_at": invite.expires_at,
                "accounts_only": accounts_only,
                "needs_url": relay.public_url.is_none(),
            }))
        }
        "agent_host.relay.remove" => {
            let name = require_str(params, "machine")?;
            to_json(
                relay
                    .hub
                    .remove(owner, name, "its owner removed it")
                    .await?,
            )
        }
        "agent_host.relay.share" => {
            let id = AccountId::new(require_str(params, "id")?);
            let shared = optional_bool(params, "shared")?.unwrap_or(true);
            let label = accounts
                .share(owner, &id, shared)
                .await
                .map_err(tool_error)?;
            tracing::info!(
                service = SERVICE,
                event = "relay.share",
                account = %label,
                shared,
                "what this Labby shares changed"
            );
            Ok(json!({ "id": id, "label": label, "shared": shared }))
        }
        "agent_host.relay.join" => relay.join(owner, params).await,
        "agent_host.relay.follow_settings" => {
            let follow = optional_bool(params, "follow")?.unwrap_or(true);
            relay.choose_settings(owner, follow).await?;
            if follow && let Some(link) = relay.link(owner) {
                link.retry_now().await;
            }
            relay.status(owner).await
        }
        "agent_host.relay.leave" => relay.leave(owner).await,
        "agent_host.relay.retry" => {
            let link = relay.link(owner).ok_or_else(|| {
                tool_error(AgentHostError::NotFound(
                    "a Labby that this machine joined".into(),
                ))
            })?;
            link.retry_now().await;
            relay.status(owner).await
        }
        unknown => Err(unknown_action(unknown)),
    }
}

/// Two ends of one tunnel inside this process: what goes into one comes out
/// of the other, and dropping either ends both. Why it ended is said to both.
pub fn pipe() -> (Connection, Connection) {
    let (up, from_up) = mpsc::channel(TUNNEL_BUFFER);
    let (down, from_down) = mpsc::channel(TUNNEL_BUFFER);
    let dropped = Arc::<OnceLock<String>>::default();
    (
        Connection {
            inbound: up,
            outbound: from_down.into(),
            dropped: Arc::clone(&dropped),
        },
        Connection {
            inbound: down,
            outbound: from_up.into(),
            dropped,
        },
    )
}

fn invalid(param: &str, message: &str) -> ToolError {
    ToolError::InvalidParam {
        message: message.into(),
        param: param.into(),
    }
}
