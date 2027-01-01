//! Signing an account in from wherever the owner is: Labby runs the agent
//! program's own login on its host, hands out the link (and Codex's one-time
//! code), and stores what the login yields.
//!
//! - **Claude**: `claude setup-token` shows a link, takes the code the owner
//!   gets there, and prints a long-lived token that it saves nowhere.
//! - **Codex**: `codex login --device-auth` shows a link and a code, and writes
//!   `auth.json` in its `CODEX_HOME` once the owner approves.
//!
//! - **Codex with ChatGPT** ([`super::chatgpt`]): Labby is the program. The
//!   owner approves on ChatGPT's page and brings back the address it ends on.
//!
//! - **Claude with Claude Code's own login** ([`super::claude`]):
//!   `claude auth login` shows a link and takes the code too, and then keeps the
//!   login itself, in the account's folder. Labby passes on what the owner
//!   types and holds nothing of the login.
//!
//! These programs run in a terminal of their own ([`terminal`]), because `claude` prints
//! nothing without one. Each also has a folder of its own, so a sign-in that
//! fails leaves the account it was for as it is. An owner has one sign-in at a
//! time; a new one stops the last. The token never leaves here.

mod terminal;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::{
    Account, Accounts, chatgpt, claude, codex, login, refuse_machine_login, store, valid_label,
};
use crate::{AccountId, AgentHostError, OwnerId, ProviderKind, Result, SecretValue};
use terminal::Terminal;

/// How long the owner has to finish, the same as Codex's own one-time code.
const SIGN_IN_LIMIT: Duration = Duration::from_mins(15);
/// How long a program may take to show its link.
const LINK_LIMIT: Duration = Duration::from_secs(45);
/// How long [`Accounts::finish_sign_in`] waits before it answers "waiting".
const FINISH_WAIT: Duration = Duration::from_secs(20);
/// How long Claude may take to trade a code for a token.
const CODE_LIMIT: Duration = Duration::from_secs(60);
/// Claude takes Return only once it has drawn the pasted code.
const PASTE_PAUSE: Duration = Duration::from_millis(500);
/// How long an answer about the last code can stay on Claude's screen.
const REDRAW: Duration = Duration::from_millis(1500);
/// Claude still answers the owner's browser after it shows the token.
const TOKEN_GRACE: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_millis(200);
/// Sign-ins on this Labby at one time, over all owners.
const MAX_SIGN_INS: usize = 16;
const MAX_CODE_BYTES: usize = 4 * 1024;
const TOKEN_PREFIX: &str = "sk-ant-oat";
/// What Claude says about a pasted code it will not send on.
const NOT_A_CODE: &[&str] = &[
    "look like the full code",
    "a web address, not the code",
    "looks like a verification code",
    "address only works in a browser",
];

/// What the owner does next to sign in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignIn {
    /// Names this sign-in in the calls that finish or cancel it.
    pub sign_in_id: String,
    /// Which agent it signs in to.
    pub provider: ProviderKind,
    /// The page to open and approve on.
    pub url: String,
    /// The one-time code to type on that page (Codex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    /// Whether that page ends with something to bring back here: Claude's
    /// code, or for Codex the address that ChatGPT sent the browser to.
    pub needs_code: bool,
    /// When it stops waiting.
    pub expires_at: jiff::Timestamp,
}

/// Where a sign-in stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SignInStatus {
    /// The owner has not approved it yet.
    Waiting,
    /// The account is ready to use.
    Done {
        /// The account that was added or signed in again.
        account: Account,
    },
}

/// Which account a sign-in is for.
#[derive(Debug, Clone)]
pub enum SignInFor {
    /// A new account of `provider` called `label`.
    New {
        /// The agent it signs in to.
        provider: ProviderKind,
        /// The owner's name for it.
        label: String,
        /// Codex only: sign in with ChatGPT once for all machines, instead of
        /// with Codex's own login on each.
        chatgpt: bool,
    },
    /// An account that exists, whose login is replaced by one of its kind.
    Existing(AccountId),
    /// A new Claude account called this, signed in with Claude Code's own login.
    NewClaudeCode(String),
    /// A Claude account that exists, which Claude Code signs in from now on.
    ToClaudeCode(AccountId),
}

#[derive(Debug, Clone)]
enum Phase {
    Starting,
    Waiting {
        url: String,
        user_code: Option<String>,
    },
    Done(Account),
    Failed(String),
}

#[derive(Debug, Clone)]
struct Progress {
    phase: Phase,
    /// How many codes Claude turned down.
    refused: u32,
    /// What it said about the last of them.
    why: String,
}

struct Running {
    id: String,
    provider: ProviderKind,
    /// Whether it takes the address a page ended on, and no code.
    chatgpt: bool,
    trace: Trace,
    /// The account it signs in again.
    account: Option<AccountId>,
    expires_at: jiff::Timestamp,
    progress: watch::Receiver<Progress>,
    codes: mpsc::Sender<SecretValue>,
    task: tokio::task::AbortHandle,
}

impl Drop for Running {
    /// Stops the program with its task; a finished task is left as it is.
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The sign-ins of one [`Accounts`], one per owner.
#[derive(Clone, Default)]
pub(super) struct SignIns(Arc<Mutex<HashMap<OwnerId, Running>>>, Turns);

/// One at a time may use the folder of an account that Claude Code signs in.
type Turns = Arc<Mutex<HashMap<AccountId, Arc<tokio::sync::Mutex<()>>>>>;

/// How long to wait for a sign-in that was told to stop before looking for
/// another that started meanwhile.
const TURN_WAIT: Duration = Duration::from_millis(200);

impl SignIns {
    pub(super) fn turn(&self, account: &AccountId) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        turns.entry(account.clone()).or_default().clone()
    }

    fn with<T>(&self, work: impl FnOnce(&mut HashMap<OwnerId, Running>) -> T) -> T {
        work(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// What a finished login writes to the account store.
enum Target {
    New { id: AccountId, label: String },
    Existing(Account),
}

impl Target {
    fn label(&self) -> &str {
        match self {
            Self::New { label, .. } => label,
            Self::Existing(account) => &account.label,
        }
    }
}

/// Names one sign-in in the log: who it is for, never its link or codes.
#[derive(Clone)]
struct Trace {
    id: String,
    provider: ProviderKind,
    label: String,
}

impl Trace {
    fn step(&self, step: &str) {
        tracing::info!(
            surface = "agent_host",
            sign_in = self.id,
            provider = self.provider.as_str(),
            label = self.label,
            "agent sign-in: {step}"
        );
    }

    /// `why` is Labby's own words: the program's can hold a code.
    fn failed(&self, why: &str) {
        tracing::warn!(
            surface = "agent_host",
            sign_in = self.id,
            provider = self.provider.as_str(),
            label = self.label,
            why,
            "agent sign-in failed"
        );
    }
}

/// Why a sign-in failed: for the log, and for its owner.
struct Failure {
    why: &'static str,
    told: String,
}

impl Failure {
    fn new(why: &'static str, told: impl Into<String>) -> Self {
        Self {
            why,
            told: told.into(),
        }
    }
}

/// Everything a sign-in's task owns.
struct Flow {
    accounts: Accounts,
    owner: OwnerId,
    provider: ProviderKind,
    target: Target,
    way: Way,
}

enum Way {
    Program(Box<Program>),
    ChatGpt(chatgpt::Attempt),
}

/// An agent program's own login. Fields drop in this order, so the program is
/// stopped before its folder goes.
struct Program {
    terminal: Terminal,
    /// The program's settings folder for this run, so it neither reads nor
    /// changes the host user's own or those of the account it signs in again.
    folder: Folder,
}

enum Folder {
    Passing(tempfile::TempDir),
    /// The account's own: Claude Code keeps the login there.
    Kept(claude::SignInHome),
}

impl Folder {
    fn path(&self) -> &Path {
        match self {
            Self::Passing(folder) => folder.path(),
            Self::Kept(home) => &home.path,
        }
    }
}

/// Which login a sign-in runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Program,
    ChatGpt,
    ClaudeCode,
}

impl Accounts {
    /// Start a sign-in and return the link to open. A sign-in the owner
    /// already had is stopped.
    pub async fn sign_in(&self, owner: &OwnerId, wanted: SignInFor) -> Result<SignIn> {
        let (provider, target, method) = self.sign_in_target(owner, wanted).await?;
        let chatgpt = method == Method::ChatGpt;
        self.cancel_running(owner, None);
        if self.sign_ins.with(|running| {
            running.retain(|_, one| {
                !one.task.is_finished() || one.expires_at > jiff::Timestamp::now()
            });
            let waiting = running.values().filter(|one| !one.task.is_finished());
            waiting.count() >= MAX_SIGN_INS
        }) {
            return Err(AgentHostError::Conflict(
                "too many sign-ins are waiting on this Labby; try again in a few minutes".into(),
            ));
        }
        let account = match &target {
            Target::New { .. } => None,
            Target::Existing(account) => Some(account.id.clone()),
        };
        let id = uuid::Uuid::new_v4().to_string();
        let trace = Trace {
            id: id.clone(),
            provider,
            label: target.label().to_owned(),
        };
        trace.step(if account.is_some() {
            "started again for an account"
        } else {
            "started for a new account"
        });
        let flow = self
            .start_flow(owner, provider, target, method)
            .await
            .inspect_err(|error| {
                trace.failed(match error {
                    AgentHostError::Provider(_) => "the program did not start",
                    _ => "its folder could not be made",
                });
            })?;
        let (tell, mut progress) = watch::channel(Progress {
            phase: Phase::Starting,
            refused: 0,
            why: String::new(),
        });
        let (codes, typed) = mpsc::channel(1);
        let expires_at = jiff::Timestamp::now()
            .checked_add(jiff::SignedDuration::try_from(SIGN_IN_LIMIT).unwrap_or_default())
            .unwrap_or(jiff::Timestamp::MAX);
        let task = tokio::spawn(run(flow, trace.clone(), tell, typed)).abort_handle();
        let replaced = self.sign_ins.with(|running| {
            running.insert(
                owner.clone(),
                Running {
                    id: id.clone(),
                    provider,
                    chatgpt,
                    trace: trace.clone(),
                    account,
                    expires_at,
                    progress: progress.clone(),
                    codes,
                    task,
                },
            )
        });
        drop(replaced);
        let shown = tokio::time::timeout(
            LINK_LIMIT,
            progress.wait_for(|now| !matches!(now.phase, Phase::Starting)),
        )
        .await
        .map(|now| now.map(|now| now.phase.clone()));
        let failed = match shown {
            Ok(Ok(Phase::Waiting { url, user_code })) => {
                trace.step("showed its link");
                return Ok(SignIn {
                    sign_in_id: id,
                    provider,
                    url,
                    user_code,
                    needs_code: chatgpt || provider == ProviderKind::Claude,
                    expires_at,
                });
            }
            Ok(Ok(Phase::Failed(why))) => why,
            Ok(Ok(Phase::Starting | Phase::Done(_)) | Err(_)) => {
                "the sign-in was stopped before it showed a link, as when another one is started; start it again".into()
            }
            Err(_) => {
                trace.failed("no link in time");
                format!(
                    "{} showed no sign-in link within {} seconds; check that Labby's host can reach the internet, then start the sign-in again",
                    login::name(provider),
                    LINK_LIMIT.as_secs()
                )
            }
        };
        self.cancel_running(owner, Some(&id));
        Err(AgentHostError::Provider(failed))
    }

    /// A relay can only finish or cancel a sign-in for the specified borrowed account.
    #[must_use]
    pub fn signing_in_to(&self, owner: &OwnerId, id: &AccountId, sign_in: &str) -> bool {
        self.sign_ins.with(|running| {
            running
                .get(owner)
                .is_some_and(|one| one.id == sign_in && one.account.as_ref() == Some(id))
        })
    }

    /// Hand over what the page ended with, or ask whether the owner has
    /// approved yet. One that is turned down can be sent again. An end is
    /// answered the same way until the time runs out, so a lost answer can be
    /// asked for again.
    pub async fn finish_sign_in(
        &self,
        owner: &OwnerId,
        sign_in: &str,
        code: Option<SecretValue>,
    ) -> Result<SignInStatus> {
        let (provider, chatgpt, trace, mut progress, codes) = self.sign_ins.with(|running| {
            running
                .get(owner)
                .filter(|one| one.id == sign_in)
                .map(|one| {
                    (
                        one.provider,
                        one.chatgpt,
                        one.trace.clone(),
                        one.progress.clone(),
                        one.codes.clone(),
                    )
                })
                .ok_or_else(|| {
                    AgentHostError::NotFound("this sign-in is over; start a new one".into())
                })
        })?;
        let refused = progress.borrow().refused;
        let limit = match code {
            Some(code) => {
                if provider != ProviderKind::Claude && !chatgpt {
                    return Err(AgentHostError::InvalidRequest(
                        "type the code on the page you opened; Codex takes none back".into(),
                    ));
                }
                let code = code.expose().trim();
                if code.is_empty()
                    || code.len() > MAX_CODE_BYTES
                    || code.contains(|c: char| c.is_whitespace() || c.is_control())
                {
                    return Err(AgentHostError::InvalidRequest(if chatgpt {
                        "paste the whole address the page ended on, on one line".into()
                    } else {
                        "paste the whole code from the page, on one line".into()
                    }));
                }
                if !chatgpt && (code.starts_with("https://") || code.starts_with("http://")) {
                    return Err(AgentHostError::InvalidRequest(
                        "That is a page's address. Paste the code the page shows.".into(),
                    ));
                }
                // A closed channel is a sign-in that ended; the wait says how.
                if let Err(TrySendError::Full(_)) = codes.try_send(SecretValue::new(code)) {
                    return Err(AgentHostError::Conflict(
                        "a code is being checked already; wait for its answer".into(),
                    ));
                }
                trace.step("was given a code");
                CODE_LIMIT
            }
            None => FINISH_WAIT,
        };
        let now = tokio::time::timeout(
            limit,
            progress.wait_for(|now| {
                now.refused != refused || matches!(now.phase, Phase::Done(_) | Phase::Failed(_))
            }),
        )
        .await;
        let now = match now {
            Err(_) => return Ok(SignInStatus::Waiting),
            Ok(Ok(now)) => now.clone(),
            Ok(Err(_)) => {
                return Err(AgentHostError::NotFound(
                    "this sign-in was stopped; start a new one".into(),
                ));
            }
        };
        match now.phase {
            Phase::Done(account) => Ok(SignInStatus::Done { account }),
            Phase::Failed(why) => Err(AgentHostError::Provider(why)),
            Phase::Starting | Phase::Waiting { .. } => {
                trace.step("was given something that is not the code");
                Err(AgentHostError::InvalidRequest(now.why))
            }
        }
    }

    /// Stop a sign-in. One that is over already is not an error.
    pub fn cancel_sign_in(&self, owner: &OwnerId, sign_in: &str) {
        self.cancel_running(owner, Some(sign_in));
    }

    /// Stop the owner's sign-in if it is for `account`.
    pub(super) fn cancel_sign_in_to(&self, owner: &OwnerId, account: &AccountId) {
        let sign_in = self.sign_ins.with(|running| {
            let one = running.get(owner)?;
            (one.account.as_ref() == Some(account)).then(|| one.id.clone())
        });
        if let Some(id) = sign_in {
            self.cancel_running(owner, Some(&id));
        }
    }

    fn cancel_running(&self, owner: &OwnerId, sign_in: Option<&str>) {
        let stopped = self.sign_ins.with(|running| {
            let found = running
                .get(owner)
                .is_some_and(|one| sign_in.is_none_or(|id| one.id == id));
            found.then(|| running.remove(owner)).flatten()
        });
        if let Some(one) = stopped.as_ref().filter(|one| !one.task.is_finished()) {
            one.trace.step("told to stop");
        }
        drop(stopped);
    }

    async fn sign_in_target(
        &self,
        owner: &OwnerId,
        wanted: SignInFor,
    ) -> Result<(ProviderKind, Target, Method)> {
        let to_claude_code = matches!(wanted, SignInFor::ToClaudeCode(_));
        let (wanted, claude_code) = match wanted {
            SignInFor::NewClaudeCode(label) => (
                SignInFor::New {
                    provider: ProviderKind::Claude,
                    label,
                    chatgpt: false,
                },
                true,
            ),
            wanted => (wanted, to_claude_code),
        };
        let (provider, target, method) = match wanted {
            SignInFor::New {
                provider,
                label,
                chatgpt,
            } => {
                let label = valid_label(&label)?;
                if chatgpt && provider != ProviderKind::Codex {
                    return Err(AgentHostError::InvalidRequest(
                        "only a Codex account can sign in with ChatGPT".into(),
                    ));
                }
                // Said now rather than after the owner went through the page.
                if self
                    .list(owner, Some(provider))
                    .await?
                    .iter()
                    .any(|account| account.label == label)
                {
                    return Err(AgentHostError::Conflict(format!(
                        "you already have a {} account called `{label}`; pick another name, or sign in to that one again",
                        provider.as_str()
                    )));
                }
                let id = AccountId::new(uuid::Uuid::new_v4().to_string());
                let method = match (chatgpt, claude_code) {
                    (true, _) => Method::ChatGpt,
                    (_, true) => Method::ClaudeCode,
                    _ => Method::Program,
                };
                (provider, Target::New { id, label }, method)
            }
            SignInFor::Existing(id) | SignInFor::ToClaudeCode(id) => {
                let account = self.owned(owner, &id).await?.account;
                if let Some(from) = &account.borrowed {
                    if from.withdrawn {
                        let why = super::borrowed::withdrawn(&account.label, &from.name);
                        return Err(AgentHostError::InvalidRequest(why));
                    }
                    if account.provider == ProviderKind::Claude || account.chatgpt {
                        return Err(AgentHostError::InvalidRequest(format!(
                            "`{}` belongs to {}, which sends its login here: sign in to it there",
                            account.label, from.name
                        )));
                    }
                }
                refuse_machine_login(&account)?;
                if claude_code && account.provider != ProviderKind::Claude {
                    return Err(AgentHostError::InvalidRequest(format!(
                        "`{}` is a Codex account, which Claude Code cannot sign in to",
                        account.label
                    )));
                }
                let method = if account.chatgpt {
                    Method::ChatGpt
                } else if claude_code || account.claude_code {
                    Method::ClaudeCode
                } else {
                    Method::Program
                };
                (account.provider, Target::Existing(account), method)
            }
            SignInFor::NewClaudeCode(_) => unreachable!("made a new account above"),
        };
        if !provider.has_accounts() {
            return Err(AgentHostError::InvalidRequest(
                "custom agents bring their own login".into(),
            ));
        }
        Ok((provider, target, method))
    }

    async fn start_flow(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        target: Target,
        method: Method,
    ) -> Result<Flow> {
        if method == Method::ChatGpt {
            let account = match &target {
                Target::New { .. } => None,
                Target::Existing(account) => Some(account),
            };
            let attempt = self.chatgpt_attempt(account).await?;
            return Ok(Flow {
                accounts: self.clone(),
                owner: owner.clone(),
                provider,
                target,
                way: Way::ChatGpt(attempt),
            });
        }
        let (target, turn) = if method == Method::ClaudeCode {
            let (target, turn) = self.take_turn(owner, target).await?;
            (target, Some(turn))
        } else {
            (target, None)
        };
        let accounts = self.clone();
        let owner = owner.clone();
        tokio::task::spawn_blocking(move || {
            let (program, args, folder, variable): (_, &[&str], _, _) = match (provider, turn) {
                (_, Some(turn)) => (
                    &accounts.claude_program,
                    &["auth", "login", "--claudeai"],
                    Folder::Kept(accounts.claude_code_home(&target, turn)?),
                    super::CLAUDE_CONFIG_ENV,
                ),
                (ProviderKind::Codex, _) => (
                    &accounts.codex_program,
                    &["login", "--device-auth"],
                    Folder::Passing(codex::sign_in_home(&accounts.codex_root)?),
                    super::CODEX_HOME_ENV,
                ),
                _ => (
                    &accounts.claude_program,
                    &["setup-token"],
                    Folder::Passing(codex::sign_in_folder(&accounts.codex_root)?),
                    super::CLAUDE_CONFIG_ENV,
                ),
            };
            let terminal = Terminal::start(program, args, folder.path(), variable)
                .map_err(|error| not_started(program, provider, &error))?;
            Ok(Flow {
                accounts,
                owner,
                provider,
                target,
                way: Way::Program(Box::new(Program { terminal, folder })),
            })
        })
        .await
        .map_err(super::join_error)?
    }
}

impl Accounts {
    /// The folder of `account`, once no sign-in uses it. `stop` is called while
    /// one still does; one that is being stored ends by itself.
    pub(super) async fn turn_of(
        &self,
        account: &AccountId,
        stop: impl Fn(),
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = self.sign_ins.turn(account);
        loop {
            if let Ok(held) = tokio::time::timeout(TURN_WAIT, turn.clone().lock_owned()).await {
                return held;
            }
            stop();
        }
    }

    /// Wait until no other sign-in uses the folder of `target`, and read the
    /// account again, which one that just finished can have changed.
    async fn take_turn(
        &self,
        owner: &OwnerId,
        target: Target,
    ) -> Result<(Target, tokio::sync::OwnedMutexGuard<()>)> {
        let id = match &target {
            Target::New { id, .. } => id.clone(),
            Target::Existing(account) => account.id.clone(),
        };
        // Two can start at once: the one that came first has to go too.
        let held = self.turn_of(&id, || self.cancel_running(owner, None)).await;
        let target = match target {
            Target::Existing(_) => Target::Existing(self.owned(owner, &id).await?.account),
            new @ Target::New { .. } => new,
        };
        Ok((target, held))
    }

    /// The folder Claude Code signs `target` in to. One that it signed in to
    /// before keeps that login until the new one is there.
    fn claude_code_home(
        &self,
        target: &Target,
        turn: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<claude::SignInHome> {
        let (id, discard) = match target {
            Target::New { id, .. } => (id, true),
            Target::Existing(account) => (&account.id, !account.claude_code),
        };
        let home = claude::SignInHome {
            path: claude::home(&self.codex_root, id)?,
            discard,
            _turn: turn,
        };
        claude::prepare(&home.path, &self.shared_claude_folder()?)?;
        Ok(home)
    }
}

fn not_started(program: &Path, provider: ProviderKind, error: &std::io::Error) -> AgentHostError {
    let program = program.to_string_lossy();
    AgentHostError::Provider(match error.kind() {
        std::io::ErrorKind::NotFound => format!(
            "`{program}` is not installed for the user that runs Labby, so it cannot sign in to {}; install it on Labby's host for that user, then try again",
            login::name(provider)
        ),
        _ => format!("could not start `{program}` on Labby's host: {error}"),
    })
}

/// Follow one sign-in to its end and say how it went.
async fn run(
    mut flow: Flow,
    trace: Trace,
    tell: watch::Sender<Progress>,
    mut codes: mpsc::Receiver<SecretValue>,
) {
    let followed = async {
        match &mut flow.way {
            Way::Program(program) => follow(program, flow.provider, &tell, &mut codes).await,
            Way::ChatGpt(attempt) => {
                follow_page(attempt, &flow.accounts.chatgpt, &tell, &mut codes).await
            }
        }
    };
    let followed = tokio::time::timeout(SIGN_IN_LIMIT, followed);
    let ended = match followed.await {
        // A task of its own, so that a cancel cannot stop it half way.
        Ok(Ok(token)) => match tokio::spawn(keep_and_log(flow, token, trace.clone())).await {
            Ok(Ok(account)) => Ok(account),
            Ok(Err(error @ (AgentHostError::Io(_) | AgentHostError::Store(_)))) => {
                tracing::warn!(
                    surface = "agent_host",
                    sign_in = trace.id,
                    kind = error.kind(),
                    %error,
                    "a finished agent sign-in was not stored"
                );
                Err(Failure::new(
                    "the login could not be stored",
                    format!(
                        "you signed in, but the login could not be stored: {}",
                        error.with_advice()
                    ),
                ))
            }
            Ok(Err(AgentHostError::Conflict(told))) => {
                Err(Failure::new("the account conflicts with another", told))
            }
            Ok(Err(AgentHostError::NotFound(_))) => Err(Failure::new(
                "the account was removed meanwhile",
                "this account was removed while you signed in; add it as a new one",
            )),
            Ok(Err(error)) => Err(Failure::new(
                "the login could not be used",
                error.with_advice(),
            )),
            Err(error) => {
                tracing::error!(
                    surface = "agent_host",
                    sign_in = trace.id,
                    panicked = error.is_panic(),
                    "storing a finished agent sign-in ended in a bug"
                );
                Err(Failure::new(
                    "the login could not be stored",
                    "you signed in, but the login could not be stored because of a bug in Labby; Labby's log says where",
                ))
            }
        },
        Ok(Err(failure)) => Err(failure),
        Err(_) => Err(Failure::new(
            "nobody finished it in time",
            "nobody finished this sign-in within 15 minutes; start a new one",
        )),
    };
    let ended = match ended {
        Ok(account) => Phase::Done(account),
        Err(Failure { why, told }) => {
            trace.failed(why);
            Phase::Failed(told)
        }
    };
    tell.send_modify(|now| now.phase = ended);
}

/// Take addresses until one of them yields a login, which is the result.
async fn follow_page(
    attempt: &chatgpt::Attempt,
    chatgpt: &chatgpt::ChatGpt,
    tell: &watch::Sender<Progress>,
    addresses: &mut mpsc::Receiver<SecretValue>,
) -> std::result::Result<Option<SecretValue>, Failure> {
    tell.send_modify(|now| {
        now.phase = Phase::Waiting {
            url: attempt.url.clone(),
            user_code: None,
        };
    });
    while let Some(address) = addresses.recv().await {
        match chatgpt.finish(attempt, address.expose()).await {
            Ok(login) => return Ok(Some(login)),
            Err(chatgpt::Refused::Now(why)) => tell.send_modify(|now| {
                now.refused += 1;
                now.why = why;
            }),
            Err(chatgpt::Refused::ForGood(why)) => {
                return Err(Failure::new("ChatGPT gave no login", why));
            }
        }
    }
    Err(Failure::new(
        "it was stopped",
        "this sign-in was stopped; start a new one",
    ))
}

/// Watch the program until it is signed in; Claude's token is the result.
async fn follow(
    program: &mut Program,
    provider: ProviderKind,
    tell: &watch::Sender<Progress>,
    codes: &mut mpsc::Receiver<SecretValue>,
) -> std::result::Result<Option<SecretValue>, Failure> {
    // It takes no more keys once it has stopped.
    let stopped = |error: String| {
        Failure::new(
            "the program took no input",
            format!("{error}; start it again"),
        )
    };
    let mut open = true;
    let mut judge_after: Option<Instant> = None;
    let mut token: Option<(SecretValue, Instant)> = None;
    loop {
        tokio::select! {
            more = program.terminal.read(), if open => open = more,
            Some(code) = codes.recv() => {
                if tell.borrow().refused > 0 {
                    // Clear what the refused code left, as a key of its own.
                    program.terminal.write(b"\x15").await.map_err(stopped)?;
                    tokio::time::sleep(PASTE_PAUSE).await;
                }
                program.terminal
                    .write(code.expose().as_bytes())
                    .await
                    .map_err(stopped)?;
                tokio::time::sleep(PASTE_PAUSE).await;
                program.terminal.write(b"\r").await.map_err(stopped)?;
                judge_after = Some(Instant::now() + REDRAW);
            }
            () = tokio::time::sleep(TICK) => {}
        }
        let now = Instant::now();
        if let Some((_, since)) = &token {
            if !open || now.duration_since(*since) >= TOKEN_GRACE {
                return Ok(token.map(|(token, _)| token));
            }
            continue;
        }
        let lines = program.terminal.lines();
        if provider == ProviderKind::Codex {
            if !open {
                let signed_in = program.terminal.succeeded().await
                    && program.folder.path().join(codex::LOGIN_FILE).is_file();
                return if signed_in {
                    Ok(None)
                } else {
                    Err(Failure::new(
                        "the program stopped",
                        last_words(&lines, "Codex"),
                    ))
                };
            }
        } else {
            if matches!(program.folder, Folder::Kept(_)) {
                // Claude Code says by its exit whether it is signed in.
                if !open && program.terminal.succeeded().await {
                    return Ok(None);
                }
            } else if let Some(found) = claude_token(&lines) {
                token = Some((found, now));
                continue;
            }
            if let Some(line) = lines.iter().find(|line| line.contains("OAuth error")) {
                return Err(Failure::new(
                    "Claude refused the code",
                    format!(
                        "Claude refused the sign-in: {}; start it again and paste the new code",
                        masked(line).trim_end_matches('.')
                    ),
                ));
            }
            if !open {
                return Err(Failure::new(
                    "the program stopped",
                    last_words(&lines, "Claude"),
                ));
            }
            if judge_after.is_some_and(|after| now >= after) {
                judge_after = None;
                let refusal = |line: &&String| NOT_A_CODE.iter().any(|said| line.contains(said));
                if let Some(line) = lines.iter().find(refusal) {
                    tell.send_modify(|now| {
                        now.refused += 1;
                        now.why = masked(line);
                    });
                }
            }
        }
        if matches!(tell.borrow().phase, Phase::Starting) {
            if let Some((url, user_code)) = link(&lines, provider) {
                tell.send_modify(|now| now.phase = Phase::Waiting { url, user_code });
            }
        }
    }
}

/// [`keep`], logged where a cancel cannot stop it either.
async fn keep_and_log(flow: Flow, token: Option<SecretValue>, trace: Trace) -> Result<Account> {
    let kept = keep(flow, token).await;
    if kept.is_ok() {
        trace.step("finished; the account is signed in");
    }
    kept
}

/// Store what the login yielded.
async fn keep(mut flow: Flow, token: Option<SecretValue>) -> Result<Account> {
    let (accounts, owner) = (flow.accounts.clone(), flow.owner.clone());
    let (id, label) = match &flow.target {
        Target::New { id, label } => (id.clone(), Some(label.clone())),
        // Read again: it can have been removed while its owner signed in.
        Target::Existing(account) => (accounts.owned(&owner, &account.id).await?.account.id, None),
    };
    let sealed = match (&flow.way, token) {
        (_, None) => None,
        (Way::Program(_), Some(token)) => Some(accounts.sealed(&id, &token)?),
        (Way::ChatGpt(_), Some(login)) => {
            let login = login.expose().as_bytes();
            Some(accounts.sealer.seal(&super::aad(&id), login)?)
        }
    };
    let home = codex::home(&accounts.codex_root, &id)?;
    if let (Way::Program(program), ProviderKind::Codex) = (&flow.way, flow.provider) {
        let (from, home) = (program.folder.path().to_path_buf(), home.clone());
        tokio::task::spawn_blocking(move || codex::take_login(&from, &home))
            .await
            .map_err(super::join_error)??;
    }
    let signed_in = match &flow.way {
        Way::Program(program) => match &program.folder {
            Folder::Kept(home) => Some(home.path.clone()),
            Folder::Passing(_) => None,
        },
        Way::ChatGpt(_) => None,
    };
    let claude_code = signed_in.is_some();
    if let Some(home) = signed_in {
        claude::signed_in(&home)?;
    }
    let Some(label) = label else {
        let id_kept = id.clone();
        let kept = accounts
            .blocking(move |connection| match sealed {
                Some(sealed) => store::reseal(connection, &owner, &id, &sealed),
                None if claude_code => store::unseal(connection, &owner, &id),
                None => store::get(connection, &id)?
                    .map(|record| record.account)
                    .ok_or_else(|| store::no_account(&id)),
            })
            .await;
        if kept.is_ok() {
            keep_home(&mut flow);
        }
        if matches!(kept, Err(AgentHostError::NotFound(_))) {
            // Removed just now, so the login must not stay either.
            accounts.clear_removed(&id_kept).await;
        }
        // It can be another person's plan now.
        accounts.claude_reports.forget(&id_kept);
        accounts
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id_kept);
        accounts.changed.send_replace(());
        return kept;
    };
    let row = store::NewAccount {
        id,
        owner,
        provider: flow.provider,
        label,
        sealed,
    };
    let added = accounts
        .blocking(move |connection| store::insert(connection, &row))
        .await;
    if added.is_ok() {
        keep_home(&mut flow);
    }
    if added.is_err() && flow.provider == ProviderKind::Codex {
        // Best effort: the row was never written, so nothing points here.
        tokio::fs::remove_dir_all(&home).await.ok();
    }
    added
}

/// The account has its folder now, so it does not go with the sign-in.
fn keep_home(flow: &mut Flow) {
    if let Way::Program(program) = &mut flow.way
        && let Folder::Kept(home) = &mut program.folder
    {
        home.discard = false;
    }
}

/// The link on the screen and, for Codex, the code that goes with it.
fn link(lines: &[String], provider: ProviderKind) -> Option<(String, Option<String>)> {
    let at = lines.iter().position(|line| {
        line.starts_with("https://")
            && !line.contains(char::is_whitespace)
            && (provider == ProviderKind::Codex || line.contains("/oauth/authorize?"))
    })?;
    if provider != ProviderKind::Codex {
        return Some((lines[at].clone(), None));
    }
    let code = lines[at + 1..].iter().find(|line| {
        line.contains('-')
            && (7..=20).contains(&line.len())
            && line
                .chars()
                .all(|c| c == '-' || c.is_ascii_uppercase() || c.is_ascii_digit())
    })?;
    Some((lines[at].clone(), Some(code.clone())))
}

fn claude_token(lines: &[String]) -> Option<SecretValue> {
    // Drawn only once the whole token is on the screen.
    lines
        .iter()
        .find(|line| line.contains("Store this token"))?;
    lines
        .iter()
        .find(|line| {
            line.starts_with(TOKEN_PREFIX)
                && line.len() >= 80
                && line
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        })
        .map(SecretValue::new)
}

/// `line` without anything that looks like a secret, and not endlessly long.
fn masked(line: &str) -> String {
    let words: Vec<&str> = line
        .split_whitespace()
        .map(|word| {
            if word.contains("sk-ant-") {
                "[hidden]"
            } else {
                word
            }
        })
        .collect();
    let said = words.join(" ");
    // Claude puts a cross in front.
    let said = said.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '[');
    said.chars().take(300).collect()
}

/// The end of what a program said before it stopped, as the error.
fn last_words(lines: &[String], name: &str) -> String {
    let mut said: Vec<String> = lines
        .iter()
        .filter(|line| line.chars().any(char::is_alphabetic) && !line.starts_with("https://"))
        .rev()
        .take(2)
        .map(|line| masked(line))
        .collect();
    said.reverse();
    if said.is_empty() {
        format!("{name}'s sign-in stopped without saying why; start it again")
    } else {
        let said = said.join(" ");
        // The setting is the owner's, and not on by itself.
        let next = if name == "Codex" && said.to_lowercase().contains("device code") {
            "; check that device code sign-in is allowed in ChatGPT's security settings, then start it again"
        } else {
            "; start it again"
        };
        format!(
            "{name}'s sign-in stopped: {}{next}",
            said.trim_end_matches('.')
        )
    }
}

#[cfg(all(test, unix))]
#[path = "sign_in/tests.rs"]
mod tests;
