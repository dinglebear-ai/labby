//! The main Labby's side of the relay: which machines are connected, what they
//! ask for, and tunnels to their agent hosts.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use labby_agent_host::accounts::{Accounts, LimitReport, Machine, NextAccount};
use labby_agent_host::host::Connection;
use labby_agent_host::{AccountId, OwnerId, SecretValue};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    FromMachine, LimitAnswer, OpenUsage, OtherMachine, SyncAnswer, SyncRequest, ToMachine,
    UsageCopied, UsageCopy,
};
use crate::dispatch::agent_host::shared_settings::{Given, SharedSettings};
use crate::dispatch::agent_host::{SERVICE, tool_error};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::to_json;

/// How long a machine has to dial back when somebody opens its agent host.
const DIAL_BACK: Duration = Duration::from_secs(10);
/// How long saving a machine's token use may take. Less than the machine waits,
/// so that it hears why.
const SAVE_USAGE: Duration = Duration::from_secs(10);
/// Things a machine was told and has not read. One this far behind is stuck.
const UNREAD: usize = 64;

/// A machine's open connection.
struct Online {
    codex_sign_in: bool,
    number: u64,
    tell: mpsc::Sender<ToMachine>,
}

/// An opening that waits for its machine to dial back.
struct Opening {
    machine: String,
    answer: oneshot::Sender<Result<Connection, String>>,
}

#[derive(Default)]
struct State {
    /// By machine id.
    online: HashMap<String, Online>,
    /// By ticket.
    openings: HashMap<String, Opening>,
    /// By machine id: ends all that runs for a machine once it is removed.
    leashes: HashMap<String, CancellationToken>,
}

/// See the module.
pub struct Hub {
    accounts: Arc<Accounts>,
    name: String,
    open_usage: OpenUsage,
    settings: SharedSettings,
    /// The settings that all machines know or were told to ask for.
    told: Mutex<Option<Given>>,
    state: Mutex<State>,
    numbers: AtomicU64,
    closed: CancellationToken,
}

/// A connected machine's end of its connection, held by its socket.
pub struct Presence {
    /// What to send it.
    pub told: mpsc::Receiver<ToMachine>,
    /// Ends when the machine is removed or this Labby stops.
    pub leash: CancellationToken,
    number: u64,
}

impl Hub {
    pub(super) fn new(
        accounts: Arc<Accounts>,
        name: String,
        open_usage: OpenUsage,
        settings: SharedSettings,
    ) -> Self {
        Self {
            accounts,
            name,
            open_usage,
            settings,
            told: Mutex::default(),
            state: Mutex::default(),
            numbers: AtomicU64::new(0),
            closed: CancellationToken::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The machine a relay key belongs to.
    pub async fn machine(&self, key: &SecretValue) -> Result<Option<Machine>, ToolError> {
        self.accounts
            .machine_with_key(key.expose())
            .await
            .map_err(tool_error)
    }

    /// Ends when `machine` is removed or this Labby stops. `None` when it was
    /// removed already. To be taken before anything opens for the machine:
    /// whoever removes it later finds this and ends it.
    pub async fn leash(&self, machine: &Machine) -> Result<Option<CancellationToken>, ToolError> {
        let leash = {
            let mut state = self.state();
            let leash = state.leashes.entry(machine.id.clone());
            leash.or_insert_with(|| self.closed.child_token()).clone()
        };
        let here = self.accounts.is_joined(&machine.id).await;
        if here.map_err(tool_error)? {
            return Ok(Some(leash));
        }
        // Made after it was removed, so nobody else ends it.
        if let Some(leash) = self.state().leashes.remove(&machine.id) {
            leash.cancel();
        }
        Ok(None)
    }

    /// `machine` connected. It has one connection: an older one, which it lost
    /// without this Labby noticing, ends. `leash` is its [`Self::leash`].
    pub fn arrived(
        &self,
        machine: &Machine,
        leash: CancellationToken,
        codex_sign_in: bool,
    ) -> Presence {
        let (tell, told) = mpsc::channel(UNREAD);
        let number = self.numbers.fetch_add(1, Ordering::Relaxed);
        let before = self.state().online.insert(
            machine.id.clone(),
            Online {
                codex_sign_in,
                number,
                tell,
            },
        );
        tracing::info!(
            service = SERVICE,
            event = "relay.connected",
            machine = %machine.name,
            replaced = before.is_some(),
            "a joined machine connected"
        );
        // The others see which machines they can open.
        self.tell_all(&ToMachine::Changed);
        Presence {
            told,
            leash,
            number,
        }
    }

    /// `machine`'s connection ended because of `reason`.
    pub fn left(&self, machine: &Machine, presence: &Presence, reason: &str) {
        let mut state = self.state();
        let current = state
            .online
            .get(&machine.id)
            .is_some_and(|online| online.number == presence.number);
        if current {
            state.online.remove(&machine.id);
        }
        drop(state);
        tracing::info!(
            service = SERVICE,
            event = "relay.lost",
            machine = %machine.name,
            reason,
            replaced = !current,
            "a joined machine's connection ended"
        );
        if current {
            self.tell_all(&ToMachine::Changed);
        }
    }

    pub fn is_connected(&self, machine: &str) -> bool {
        self.state().online.contains_key(machine)
    }

    /// None when offline. The invitation controls access in the other direction.
    pub(super) fn codex_sign_in(&self, machine: &str) -> Option<bool> {
        self.state()
            .online
            .get(machine)
            .map(|online| online.codex_sign_in)
    }

    /// Tell every connected machine. One that does not read what it is told
    /// loses its connection, and hears all of it when it connects again.
    pub(super) fn tell_all(&self, what: &ToMachine) {
        self.state()
            .online
            .retain(|_, online| online.tell.try_send(what.clone()).is_ok());
    }

    /// Take a machine's key back and end all that runs for it.
    pub async fn remove(
        &self,
        owner: &OwnerId,
        name: &str,
        reason: &str,
    ) -> Result<Machine, ToolError> {
        let gone = self.accounts.remove_machine(owner, name).await;
        let gone = gone.map_err(tool_error)?;
        self.removed(&gone, reason);
        Ok(gone)
    }

    /// [`Self::remove`] for this very machine and not for one that has its
    /// name since. Returns whether it was still there.
    pub async fn remove_joined(&self, machine: &Machine, reason: &str) -> Result<bool, ToolError> {
        let gone = self.accounts.remove_joined(&machine.id).await;
        let gone = gone.map_err(tool_error)?;
        if let Some(gone) = &gone {
            self.removed(gone, reason);
        }
        Ok(gone.is_some())
    }

    fn removed(&self, gone: &Machine, reason: &str) {
        self.send_away(&gone.id);
        tracing::info!(
            service = SERVICE,
            event = "relay.remove",
            machine = %gone.name,
            loans = gone.loans.len(),
            reason,
            "a machine was removed; its relay key does not work any more"
        );
    }

    /// End all that runs for a machine that was removed.
    pub(super) fn send_away(&self, machine: &str) {
        let mut state = self.state();
        state.online.remove(machine);
        if let Some(leash) = state.leashes.remove(machine) {
            leash.cancel();
        }
        drop(state);
        self.tell_all(&ToMachine::Changed);
    }

    pub(super) fn close(&self) {
        self.closed.cancel();
    }

    /// What a machine said on its connection.
    pub fn heard(&self, machine: &Machine, said: FromMachine) {
        let FromMachine::Refused { ticket, reason } = said;
        if let Some(opening) = self.opening(machine, &ticket) {
            let reason: String = reason
                .chars()
                .filter(|c| !c.is_control())
                .take(300)
                .collect();
            opening.send(Err(reason)).ok();
        }
    }

    /// The opening `machine` was asked for with `ticket`, once.
    fn opening(
        &self,
        machine: &Machine,
        ticket: &str,
    ) -> Option<oneshot::Sender<Result<Connection, String>>> {
        let mut state = self.state();
        state
            .openings
            .get(ticket)
            .filter(|opening| opening.machine == machine.id)?;
        state.openings.remove(ticket).map(|opening| opening.answer)
    }

    /// `machine` dialled back with `ticket`. Its socket has to carry what
    /// comes back from here. `None` when nobody waits for it any more.
    pub fn dialled_back(&self, machine: &Machine, ticket: &str) -> Option<Connection> {
        let opening = self.opening(machine, ticket)?;
        let (ours, theirs) = super::pipe();
        opening.send(Ok(ours)).ok()?;
        Some(theirs)
    }

    /// Forward just device approval for a shared Codex account. No credentials
    /// or arbitrary action parameters are sent down the control connection.
    pub async fn codex(
        &self,
        owner: &OwnerId,
        name: &str,
        action: &str,
        params: &Value,
    ) -> Result<Value, ToolError> {
        use super::CodexOperation;
        let id = super::super::account_id(params)?;
        let sign_in = || super::require_str(params, "sign_in_id").map(str::to_owned);
        let operation = match action {
            "agent_host.accounts.check" => CodexOperation::Check,
            "agent_host.accounts.sign_in" => CodexOperation::Start,
            "agent_host.accounts.sign_in_finish" => CodexOperation::Finish(sign_in()?),
            "agent_host.accounts.sign_in_cancel" => CodexOperation::Cancel(sign_in()?),
            _ => {
                return Err(super::invalid(
                    "action",
                    "only Codex sign-in and readiness checks can use the relay",
                ));
            }
        };
        let accounts = self
            .accounts
            .list(owner, Some(labby_agent_host::ProviderKind::Codex))
            .await
            .map_err(tool_error)?;
        if !accounts.iter().any(|a| a.id == id && a.shared) {
            return Err(super::invalid(
                "account_id",
                "choose a shared Codex account",
            ));
        }
        let mut tunnel = self
            .connect(owner, name, |ticket| ToMachine::Codex {
                ticket,
                account: id,
                operation,
            })
            .await?
            .ok_or_else(|| super::invalid("machine", "no such joined machine"))?;
        let answer = tokio::time::timeout(Duration::from_secs(60), tunnel.outbound.recv()).await;
        let reply = answer
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str::<super::CodexReply>(&text).ok())
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "agent_host_peer_unreachable".into(),
                message: "the joined machine did not answer the Codex request".into(),
            })?;
        reply.map_err(|(sdk_kind, message)| ToolError::Sdk { sdk_kind, message })
    }

    /// Open the agent host of the owner's joined machine `name`. `None` when
    /// there is no such machine.
    pub async fn open(&self, owner: &OwnerId, name: &str) -> Result<Option<Connection>, ToolError> {
        self.connect(owner, name, |ticket| ToMachine::Open { ticket })
            .await
    }

    async fn connect(
        &self,
        owner: &OwnerId,
        name: &str,
        request: impl FnOnce(String) -> ToMachine,
    ) -> Result<Option<Connection>, ToolError> {
        let machines = self.accounts.machines(owner).await.map_err(tool_error)?;
        let Some(machine) = machines.into_iter().find(|machine| machine.name == name) else {
            return Ok(None);
        };
        let refused = |kind: &str, message: String| {
            tracing::warn!(
                service = SERVICE,
                event = "relay.open",
                outcome = "failed",
                machine = %name,
                kind,
                reason = %message,
                "a joined machine's agent host was not opened"
            );
            Err(ToolError::Sdk {
                sdk_kind: kind.into(),
                message,
            })
        };
        let ticket = uuid::Uuid::new_v4().simple().to_string();
        let (answer, answered) = oneshot::channel();
        let told = {
            let mut state = self.state();
            match state.online.get(&machine.id) {
                Some(online) => {
                    let open = request(ticket.clone());
                    let told = online.tell.try_send(open).is_ok();
                    if told {
                        let opening = Opening {
                            machine: machine.id.clone(),
                            answer,
                        };
                        state.openings.insert(ticket.clone(), opening);
                    }
                    told
                }
                None => false,
            }
        };
        if !told {
            return refused(
                "service_unavailable",
                format!(
                    "`{name}` is not connected to this Labby; it last called at {}. It connects by itself once its Labby runs and is online",
                    machine.seen_at
                ),
            );
        }
        // Also when whoever asked goes away meanwhile.
        let _forget = Forget { hub: self, ticket };
        match tokio::time::timeout(DIAL_BACK, answered).await {
            Ok(Ok(Ok(connection))) => {
                tracing::info!(
                    service = SERVICE,
                    event = "relay.open",
                    outcome = "opened",
                    machine = %name,
                    "a joined machine's agent host was opened"
                );
                Ok(Some(connection))
            }
            Ok(Ok(Err(reason))) => refused(
                "agent_host_peer_refused",
                format!("`{name}` did not open its agent host: {reason}"),
            ),
            Ok(Err(_)) | Err(_) => refused(
                "agent_host_peer_unreachable",
                format!(
                    "`{name}` is connected and did not open its agent host within {} seconds; it may be busy or asleep, so try again",
                    DIAL_BACK.as_secs()
                ),
            ),
        }
    }

    /// Answer what a machine asks for with its relay key.
    pub async fn answer(
        &self,
        machine: &Machine,
        action: &str,
        params: Value,
    ) -> Result<Value, ToolError> {
        match action {
            "sync" => to_json(self.sync(machine, parse(params)?).await?),
            "borrow" => {
                self.borrow(machine, &parse::<OfAccount>(params)?.account_id)
                    .await
            }
            "limit" => self.limit(machine, parse(params)?).await,
            "usage.copy" => to_json(self.usage(machine, parse(params)?).await?),
            "leave" => {
                self.remove_joined(machine, "it left this Labby").await?;
                Ok(json!({}))
            }
            unknown => Err(ToolError::UnknownAction {
                message: format!(
                    "this Labby's relay does not know `{unknown}`; update the older of the two Labbys"
                ),
                valid: ["sync", "borrow", "limit", "usage.copy", "leave"]
                    .map(str::to_owned)
                    .to_vec(),
                hint: None,
            }),
        }
    }

    async fn sync(&self, machine: &Machine, request: SyncRequest) -> Result<SyncAnswer, ToolError> {
        for heard in request.heard {
            let taken = self
                .accounts
                .heard(machine, &heard.account_id, &heard.version, heard.windows)
                .await;
            // It may have been unshared since; the catalog says so.
            if let Err(error) = taken {
                tracing::debug!(
                    service = SERVICE,
                    kind = error.kind(),
                    "limits of an account that is not shared were left out"
                );
            }
        }
        let renewed = self
            .accounts
            .renew_loans(machine, request.held)
            .await
            .map_err(tool_error)?;
        for account in &renewed.ended {
            tracing::info!(
                service = SERVICE,
                event = "relay.return",
                machine = %machine.name,
                account = %account,
                reason = "the machine does not hold it any more",
                "a loan ended"
            );
        }
        for account in &renewed.refused {
            let label = self.accounts.label_of(&machine.owner, account).await;
            tracing::info!(
                service = SERVICE,
                event = "relay.refresh",
                machine = %machine.name,
                outcome = "refused",
                account = %label,
                reason = "not shared any more",
                "a loan was not renewed"
            );
        }
        let catalog = self
            .accounts
            .catalog(&machine.owner)
            .await
            .map_err(tool_error)?;
        // A Labby that takes them from another passes none on.
        let approvals = match self.accounts.settings_from().await {
            Ok(None) => self.settings.rules(&machine.owner).await,
            Ok(Some(_)) => Some(Vec::new()),
            Err(_) => None,
        };
        Ok(SyncAnswer {
            catalog,
            machines: self.others(machine).await?,
            settings: (self.settings().await).and_then(|given| serde_json::to_value(given).ok()),
            approvals: approvals.and_then(|rules| serde_json::to_value(rules).ok()),
        })
    }

    /// This Labby's settings for its machines, unless it takes them from
    /// another Labby itself. Borrowing does not wait for a file that is broken.
    async fn settings(&self) -> Option<Given> {
        let given = match self.accounts.settings_from().await {
            Ok(None) => self.settings.given().await,
            Ok(Some(_)) => return None,
            Err(error) => Err(error.to_string()),
        };
        match given {
            Ok(given) => {
                // One machine that asks early does not make it old news to the
                // others.
                let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
                told.get_or_insert_with(|| given.clone());
                Some(given)
            }
            Err(reason) => {
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.settings",
                    outcome = "failed",
                    %reason,
                    "this Labby's settings could not be read for the machines that joined it"
                );
                None
            }
        }
    }

    /// Whether the settings are others than the ones machines were told of,
    /// who are to be told now. Nobody has old ones before the first sync.
    pub(super) async fn has_new_settings(&self) -> bool {
        let Some(now) = self.settings().await else {
            return false;
        };
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        told.replace(now.clone())
            .is_some_and(|before| before != now)
    }

    /// The Labbys `machine` can open through this one.
    async fn others(&self, machine: &Machine) -> Result<Vec<OtherMachine>, ToolError> {
        if machine.accounts_only {
            return Ok(Vec::new());
        }
        let machines = self
            .accounts
            .machines(&machine.owner)
            .await
            .map_err(tool_error)?;
        let mut others = vec![OtherMachine {
            name: self.name.clone(),
            connected: true,
        }];
        others.extend(
            machines
                .into_iter()
                .filter(|other| other.id != machine.id)
                .map(|other| OtherMachine {
                    connected: self.is_connected(&other.id),
                    name: other.name,
                }),
        );
        Ok(others)
    }

    async fn borrow(&self, machine: &Machine, account: &AccountId) -> Result<Value, ToolError> {
        match self.accounts.lend(machine, account).await {
            Ok(lent) => {
                tracing::info!(
                    service = SERVICE,
                    event = "relay.borrow",
                    outcome = "lent",
                    machine = %machine.name,
                    account = %lent.label,
                    expires_at = %lent.expires_at,
                    "an account was lent"
                );
                Ok(json!({
                    "token": lent.token.expose(),
                    "version": lent.version,
                    "expires_at": lent.expires_at,
                }))
            }
            Err(error) => {
                tracing::warn!(
                    service = SERVICE,
                    event = "relay.borrow",
                    outcome = "refused",
                    machine = %machine.name,
                    kind = error.kind(),
                    reason = %error,
                    "an account was not lent"
                );
                Err(tool_error(error))
            }
        }
    }

    async fn limit(&self, machine: &Machine, report: LimitReport) -> Result<Value, ToolError> {
        let next = self
            .accounts
            .limit_reported(machine, &report)
            .await
            .map_err(tool_error)?;
        let label = self
            .accounts
            .label_of(&machine.owner, &report.account_id)
            .await;
        let next_label = match next.as_ref().and_then(|next| next.next.as_ref()) {
            Some(next) => Some(self.accounts.label_of(&machine.owner, next).await),
            None => None,
        };
        tracing::info!(
            service = SERVICE,
            event = "relay.switch",
            machine = %machine.name,
            account = %label,
            ago_seconds = report.ago_seconds,
            next = next_label,
            outcome = match &next {
                None => "stays",
                Some(NextAccount { next: None, .. }) => "none_left",
                Some(NextAccount { next: Some(next), .. }) if *next == report.account_id => {
                    "tries_again"
                }
                Some(_) => "moved",
            },
            reason = "an account reached its limit on a joined machine",
            "a shared pool was asked for its next account"
        );
        to_json(LimitAnswer(next))
    }

    /// Keep what the owner's turns used on `machine`.
    async fn usage(&self, machine: &Machine, copy: UsageCopy) -> Result<UsageCopied, ToolError> {
        let saving = async {
            let usage = (self.open_usage)().await?;
            let own: HashSet<AccountId> = self
                .accounts
                .list(&machine.owner, None)
                .await
                .map_err(tool_error)?
                .into_iter()
                .map(|account| account.id)
                .collect();
            let mut rows = copy.rows;
            for row in &mut rows {
                // Who it is here is for this Labby to say.
                machine.owner.as_str().clone_into(&mut row.owner);
                let account = row.account.as_deref().map(AccountId::new);
                if row.account_home.as_deref() == Some(usage.machine())
                    && !account.is_some_and(|account| own.contains(&account))
                {
                    // Removed since. The tokens still count.
                    row.account = None;
                    row.account_home = None;
                }
            }
            usage
                .save_copies(&machine.installation, &machine.owner, &own, rows)
                .await
                .map_err(tool_error)
        };
        let saved = tokio::time::timeout(SAVE_USAGE, saving).await;
        let not_now = match saved {
            Ok(Ok(saved)) => {
                return Ok(UsageCopied {
                    saved,
                    not_now: None,
                });
            }
            // Sending the same again does not help.
            Ok(Err(refused)) if refused.kind() == "invalid_param" => return Err(refused),
            Ok(Err(error)) => error.user_message().to_owned(),
            Err(_) => format!("it took longer than {} seconds", SAVE_USAGE.as_secs()),
        };
        tracing::warn!(
            service = SERVICE,
            event = "relay.usage",
            outcome = "failed",
            machine = %machine.name,
            reason = %not_now,
            "a machine's token use could not be saved; it sends it again later"
        );
        Ok(UsageCopied {
            saved: 0,
            not_now: Some(not_now),
        })
    }

    /// The machine's key as it came, if a header had one. Something that does
    /// not look like one was put there on the way.
    #[must_use]
    pub fn key_of(header: Option<&str>) -> Option<SecretValue> {
        let key = header?.strip_prefix("Bearer ")?.trim();
        labby_agent_host::accounts::is_relay_key(key).then(|| SecretValue::new(key))
    }
}

/// Takes an opening back that nobody answered.
struct Forget<'a> {
    hub: &'a Hub,
    ticket: String,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.hub.state().openings.remove(&self.ticket);
    }
}

#[derive(Deserialize)]
struct OfAccount {
    account_id: AccountId,
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, ToolError> {
    serde_json::from_value(params).map_err(|error| ToolError::InvalidParam {
        message: format!(
            "this Labby's relay could not read what the machine sent: {error}; update the older of the two Labbys"
        ),
        param: "params".into(),
    })
}
