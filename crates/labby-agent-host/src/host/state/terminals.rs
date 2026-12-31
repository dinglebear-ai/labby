//! Terminals: who may open and use one, what their channels show, and when
//! they close.
//!
//! A terminal belongs to the owner who opened it, like a session. Its channel
//! differs from the others in what is kept: output goes to the clients that
//! watch and into a bounded scrollback, never into the replay ring, which one
//! busy terminal would empty for everybody. So a client that missed anything
//! of a terminal gets snapshots when it reconnects. The root channel's list of
//! terminals is each owner's own.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ahp_types::actions::StateAction;
use ahp_types::commands::CreateTerminalParams;
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use ahp_types::state::{
    RootState, TerminalClaim, TerminalContentPart, TerminalInfo, TerminalLifecycleState,
    TerminalState,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::dispatchable::{Kind, file_uri, kind_of, session_id_of, uri_path};
use super::super::server::Dispatcher;
use super::super::terminal::Shell;
use super::{ConnId, Core, RpcError, action, not_found, notification, rpc_error};
use crate::OwnerId;

/// Most terminals one owner has at a time, with those whose shell has exited.
const MAX_TERMINALS: usize = 16;
/// How much output a terminal keeps for a client that opens it later. It is
/// cut back to this once it is twice as long.
const SCROLLBACK: usize = 256 * 1024;
/// Messages waiting for a client before a terminal it watches waits for it.
const MAX_BEHIND: usize = 16;
/// How long a terminal waits for a client before the client is dropped.
const PATIENCE: Duration = Duration::from_secs(30);
/// Columns and rows of a terminal whose client names none.
const DEFAULT_SIZE: (u16, u16) = (80, 24);
/// Most columns or rows.
const MAX_SIDE: u16 = 2000;
/// Longest title, and longest claim as JSON, in bytes. Every change to a
/// terminal sends the owner's clients those of all the owner's terminals.
const MAX_LABEL: usize = 4096;

pub(super) struct TerminalEntry {
    pub(super) inc: u64,
    pub(super) owner: OwnerId,
    pub(super) state: TerminalState,
    pub(super) subs: HashSet<ConnId>,
    /// The serverSeq of its last change.
    changed: u64,
    /// When a client last watched it or took it over, as far as seen.
    watched: Instant,
    /// `None` once the shell has exited.
    shell: Option<Shell>,
}

impl TerminalEntry {
    /// The clients that watch it, to add or remove one.
    pub(super) fn subs_mut(&mut self) -> &mut HashSet<ConnId> {
        self.watched = Instant::now();
        &mut self.subs
    }
}

/// A terminal about to open.
pub(in crate::host) struct Plan {
    pub(in crate::host) uri: String,
    pub(in crate::host) size: (u16, u16),
    pub(in crate::host) folder: Option<PathBuf>,
    title: String,
    cwd: String,
    claim: TerminalClaim,
}

impl Plan {
    /// The id of the session it is opened for.
    pub(in crate::host) fn session(&self) -> Option<&str> {
        match &self.claim {
            TerminalClaim::Session(claim) => session_id_of(&claim.session),
            TerminalClaim::Client(_) => None,
        }
    }

    pub(in crate::host) fn set_folder(&mut self, folder: &Path) {
        self.cwd = file_uri(folder);
    }
}

fn is_running(state: &TerminalState) -> bool {
    matches!(state.lifecycle, TerminalLifecycleState::Running(_))
}

fn title_refusal(title: &str) -> Option<String> {
    (title.len() > MAX_LABEL).then(|| format!("the title is longer than {MAX_LABEL} bytes"))
}

fn size(columns: i64, rows: i64) -> Result<(u16, u16), String> {
    let side = |side| {
        u16::try_from(side)
            .ok()
            .filter(|side| (1..=MAX_SIDE).contains(side))
            .ok_or_else(|| format!("cols and rows must be 1 to {MAX_SIDE}"))
    };
    Ok((side(columns)?, side(rows)?))
}

impl Core {
    /// Check a `createTerminal`.
    pub(in crate::host) fn plan_terminal(
        &self,
        conn: ConnId,
        params: CreateTerminalParams,
    ) -> Result<Plan, RpcError> {
        let invalid = |message: String| rpc_error(rpc_codes::INVALID_PARAMS, message);
        if kind_of(&params.channel) != Some(Kind::Terminal) {
            return Err(invalid("channel must be an ahp-terminal URI".to_owned()));
        }
        let owner = self.room_for_terminal(conn, &params.channel, &params.claim)?;
        if let Some(reason) = params.name.as_deref().and_then(title_refusal) {
            return Err(invalid(reason));
        }
        let size = size(
            params.cols.unwrap_or(i64::from(DEFAULT_SIZE.0)),
            params.rows.unwrap_or(i64::from(DEFAULT_SIZE.1)),
        )
        .map_err(invalid)?;
        let session = match &params.claim {
            // The chat can have folders of its own.
            TerminalClaim::Session(claim) => self
                .session_of(&claim.chat)
                .and_then(|agent| self.sessions.get(&agent)),
            TerminalClaim::Client(_) => None,
        };
        debug_assert!(session.is_none_or(|session| session.owner == owner));
        let named = params.cwd.or_else(|| {
            let folders = session?.state.working_directories.as_ref()?;
            folders.first().cloned()
        });
        let folder = named
            .map(|uri| {
                uri_path(&uri).ok_or_else(|| invalid(format!("not a file URI on this host: {uri}")))
            })
            .transpose()?;
        Ok(Plan {
            uri: params.channel,
            size,
            folder,
            title: params.name.unwrap_or_else(|| "Terminal".to_owned()),
            cwd: String::new(),
            claim: params.claim,
        })
    }

    /// Whether `conn` may open terminal `uri` with this claim now. Returns its
    /// owner.
    fn room_for_terminal(
        &self,
        conn: ConnId,
        uri: &str,
        claim: &TerminalClaim,
    ) -> Result<OwnerId, RpcError> {
        let owner = self
            .owner_of(conn)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        if self.shells.is_none() {
            return Err(rpc_error(ahp_codes::CONFLICT, "Labby is shutting down"));
        }
        if self.terminals.contains_key(uri) {
            return Err(rpc_error(
                ahp_codes::ALREADY_EXISTS,
                format!("terminal already exists: {uri}"),
            ));
        }
        if let Some(reason) = self.claim_refusal(&owner, claim) {
            return Err(rpc_error(rpc_codes::INVALID_PARAMS, reason));
        }
        let open = self.terminals.values().filter(|t| t.owner == owner).count();
        if open >= MAX_TERMINALS {
            return Err(rpc_error(
                ahp_codes::CONFLICT,
                format!("{open} terminals are open, the limit; close one before opening another"),
            ));
        }
        Ok(owner)
    }

    /// Add a terminal whose shell has started, unless things have changed since
    /// [`Self::plan_terminal`]. Returns its incarnation, and what its follower
    /// holds until the shell has stopped.
    pub(in crate::host) fn add_terminal(
        &mut self,
        conn: ConnId,
        plan: &Plan,
        shell: Shell,
    ) -> Result<(u64, mpsc::Sender<()>), RpcError> {
        let owner = self.room_for_terminal(conn, &plan.uri, &plan.claim)?;
        let Some((open, _)) = &self.shells else {
            return Err(rpc_error(ahp_codes::CONFLICT, "Labby is shutting down"));
        };
        let open = open.clone();
        let inc = self.next_inc();
        self.terminals.insert(
            plan.uri.clone(),
            TerminalEntry {
                inc,
                owner: owner.clone(),
                state: TerminalState {
                    title: plan.title.clone(),
                    cwd: Some(plan.cwd.clone()),
                    cols: Some(plan.size.0.into()),
                    rows: Some(plan.size.1.into()),
                    content: Vec::new(),
                    lifecycle: TerminalLifecycleState::Running(
                        ahp_types::state::TerminalRunningLifecycleState {},
                    ),
                    claim: plan.claim.clone(),
                    supports_command_detection: None,
                    is_pty: Some(true),
                },
                subs: HashSet::new(),
                changed: self.seq,
                watched: Instant::now(),
                shell: Some(shell),
            },
        );
        self.publish_terminals(&owner);
        Ok((inc, open))
    }

    pub(in crate::host) fn dispose_terminal(
        &mut self,
        conn: ConnId,
        uri: &str,
    ) -> Result<(), RpcError> {
        if kind_of(uri) != Some(Kind::Terminal) || self.visible_inc(conn, uri).is_none() {
            return Err(not_found(uri));
        }
        self.close_terminals(|at, _| at == uri);
        Ok(())
    }

    /// Close the terminals that `picked` picks, and stop what runs in them.
    pub(super) fn close_terminals(&mut self, picked: impl Fn(&str, &TerminalEntry) -> bool) {
        let closing: Vec<String> = self
            .terminals
            .iter()
            .filter(|(uri, terminal)| picked(uri, terminal))
            .map(|(uri, _)| uri.clone())
            .collect();
        let mut owners = HashSet::new();
        for uri in closing {
            // Dropping the shell stops it.
            let Some(terminal) = self.terminals.remove(&uri) else {
                continue;
            };
            for conn in terminal.subs {
                if let Some(conn) = self.conns.get_mut(&conn) {
                    conn.forget(&uri);
                }
            }
            owners.insert(terminal.owner);
        }
        for owner in owners {
            self.publish_terminals(&owner);
        }
    }

    /// Close the terminals a chat holds, as the chat goes.
    pub(super) fn close_terminals_of(&mut self, chat: &str) {
        self.close_terminals(|_, terminal| {
            matches!(&terminal.state.claim, TerminalClaim::Session(claim) if claim.chat == chat)
        });
    }

    /// Tell who watches the terminals of a chat which session it is in now.
    pub(super) fn terminals_moved(&mut self, chat: &str, to: &str) {
        let claims: Vec<(String, TerminalClaim)> = self
            .terminals
            .iter()
            .filter_map(|(uri, terminal)| match &terminal.state.claim {
                TerminalClaim::Session(claim) if claim.chat == chat => {
                    let mut claim = claim.clone();
                    to.clone_into(&mut claim.session);
                    Some((uri.clone(), TerminalClaim::Session(claim)))
                }
                _ => None,
            })
            .collect();
        for (uri, claim) in claims {
            let claimed = json!({"type": "terminal/claimed", "claim": super::to_value(&claim)});
            self.commit_internal(&uri, action(claimed));
        }
    }

    /// Close the terminals held by a client that nobody has watched for
    /// [`Limits::terminal_timeout`](super::Limits::terminal_timeout). One that a chat
    /// holds stays as long as the chat.
    pub(in crate::host) fn close_unwatched_terminals(&mut self) {
        for terminal in self.terminals.values_mut() {
            if !terminal.subs.is_empty() {
                terminal.watched = Instant::now();
            }
        }
        let timeout = self.limits.terminal_timeout;
        self.close_terminals(|_, terminal| {
            matches!(terminal.state.claim, TerminalClaim::Client(_))
                && terminal.watched.elapsed() >= timeout
        });
    }

    /// Why `owner` may not have a terminal held by `claim`. A client names one
    /// of the owner's clients, and a session one of the owner's chats.
    fn claim_refusal(&self, owner: &OwnerId, claim: &TerminalClaim) -> Option<String> {
        if super::to_value(claim).to_string().len() > MAX_LABEL {
            return Some(format!("the claim is longer than {MAX_LABEL} bytes"));
        }
        match claim {
            TerminalClaim::Client(client) => (!self
                .clients
                .contains_key(&(owner.clone(), client.client_id.clone())))
            .then(|| format!("no client {:?} to hold the terminal", client.client_id)),
            TerminalClaim::Session(claim) => {
                let known = self
                    .chats
                    .get(&claim.chat)
                    .is_some_and(|chat| self.shown_in(&chat.session) == claim.session)
                    && self.chat_is_open(&claim.chat)
                    && self.channel_owner(&claim.session) == Some(owner);
                (!known).then(|| format!("no chat {} in session {}", claim.chat, claim.session))
            }
        }
    }

    /// Why a client's action on a terminal is refused.
    pub(super) fn terminal_refusal(
        &self,
        client_id: &str,
        uri: &str,
        action: &StateAction,
    ) -> Option<String> {
        let terminal = self.terminals.get(uri)?;
        match action {
            StateAction::TerminalInput(_) | StateAction::TerminalResized(_)
                if !is_running(&terminal.state) =>
            {
                Some("the terminal's shell has exited".to_owned())
            }
            StateAction::TerminalInput(input) => terminal
                .shell
                .as_ref()
                .is_none_or(|shell| !shell.takes(&input.data))
                .then(|| "the program in the terminal is not reading its input".to_owned()),
            StateAction::TerminalResized(resized) => size(resized.cols, resized.rows).err(),
            StateAction::TerminalTitleChanged(changed) => title_refusal(&changed.title),
            StateAction::TerminalClaimed(claimed) => {
                // Another client keeps it only while it is there.
                if let TerminalClaim::Client(holder) = &terminal.state.claim
                    && holder.client_id != client_id
                    && self
                        .clients
                        .get(&(terminal.owner.clone(), holder.client_id.clone()))
                        .and_then(|client| client.conn)
                        .is_some_and(|conn| self.is_open(conn))
                {
                    return Some("another client holds the terminal".to_owned());
                }
                self.claim_refusal(&terminal.owner, &claimed.claim)
            }
            _ => None,
        }
    }

    /// Carry out an action that a terminal's state has taken.
    pub(super) fn terminal_committed(&mut self, uri: &str, seq: u64, action: &StateAction) {
        let Some(terminal) = self.terminals.get_mut(uri) else {
            return;
        };
        if let StateAction::TerminalInput(input) = action {
            if let Some(shell) = &terminal.shell {
                shell.type_in(&input.data);
            }
            return;
        }
        terminal.changed = seq;
        if matches!(action, StateAction::TerminalClaimed(_)) {
            terminal.watched = Instant::now();
        }
        match action {
            StateAction::TerminalData(_) | StateAction::TerminalCommandExecuted(_) => {
                trim(&mut terminal.state.content);
            }
            StateAction::TerminalResized(resized) => {
                if let Some(shell) = &terminal.shell
                    && let Ok(size) = size(resized.cols, resized.rows)
                {
                    shell.resize(size);
                }
            }
            StateAction::TerminalExited(_)
            | StateAction::TerminalClaimed(_)
            | StateAction::TerminalTitleChanged(_) => {
                let owner = terminal.owner.clone();
                self.publish_terminals(&owner);
            }
            _ => {}
        }
    }

    /// The shell of a terminal exited.
    pub(in crate::host) fn terminal_exited(&mut self, uri: &str, inc: u64, code: Option<i64>) {
        let Some(terminal) = self.terminals.get_mut(uri).filter(|t| t.inc == inc) else {
            return;
        };
        terminal.shell = None;
        let mut exited = json!({"type": "terminal/exited"});
        if let Some(code) = code {
            exited["exitCode"] = json!(code);
        }
        self.commit_internal(uri, action(exited));
    }

    /// The root state as `owner` sees it, with the owner's terminals,
    /// models and number of sessions.
    pub(super) fn root_for(&self, owner: &OwnerId) -> RootState {
        let terminals = self.terminals_of(owner);
        let mut root = self.root.clone();
        root.agents = self.agents_for(owner);
        root.active_sessions = Some(self.session_count(owner));
        if !terminals.is_empty() {
            root.terminals = Some(terminals);
        }
        root
    }

    fn terminals_of(&self, owner: &OwnerId) -> Vec<TerminalInfo> {
        let mut terminals: Vec<_> = self
            .terminals
            .iter()
            .filter(|(_, terminal)| &terminal.owner == owner)
            .collect();
        terminals.sort_by_key(|(_, terminal)| terminal.inc);
        terminals
            .into_iter()
            .map(|(uri, terminal)| TerminalInfo {
                resource: uri.clone(),
                title: terminal.state.title.clone(),
                claim: terminal.state.claim.clone(),
                lifecycle: terminal.state.lifecycle.clone(),
            })
            .collect()
    }

    /// Send an owner's clients their list of terminals.
    fn publish_terminals(&mut self, owner: &OwnerId) {
        self.seq += 1;
        self.terminals_changed.insert(owner.clone(), self.seq);
        let message = notification(
            "action",
            json!({
                "channel": ahp_types::common::ROOT_RESOURCE_URI,
                "action": {
                    "type": "root/terminalsChanged",
                    "terminals": self.terminals_of(owner),
                },
                "serverSeq": self.seq,
            }),
        );
        self.send_root(owner, message);
    }

    /// Whether `uri` has changed after `floor` in a way the replay ring does
    /// not hold.
    pub(super) fn missed_terminals(&self, owner: &OwnerId, uri: &str, floor: u64) -> bool {
        let changed = match kind_of(uri) {
            Some(Kind::Terminal) => self.terminals.get(uri).map(|terminal| terminal.changed),
            Some(Kind::Root) => self.terminals_changed.get(owner).copied(),
            _ => None,
        };
        changed.is_some_and(|changed| changed > floor)
    }

    /// The clients that have yet to take much of what was sent to them.
    fn behind(&self, uri: &str, terminal: &TerminalEntry) -> Vec<ConnId> {
        let is_behind = |conn: &ConnId| {
            let Some(entry) = self.conns.get(conn) else {
                return false;
            };
            let queue_is_long = entry.tx.as_ref().is_some_and(|tx| {
                let most = MAX_BEHIND.min(tx.max_capacity() / 2);
                tx.max_capacity() - tx.capacity() > most
            });
            queue_is_long || entry.windows.waits(uri)
        };
        terminal.subs.iter().copied().filter(is_behind).collect()
    }
}

/// What a part of the content takes besides its text.
const PART: usize = 256;

fn weight(part: &TerminalContentPart) -> usize {
    PART + match part {
        TerminalContentPart::Unclassified(part) => part.value.len(),
        TerminalContentPart::Command(command) => command.command_line.len() + command.output.len(),
        TerminalContentPart::Unknown(_) => 0,
    }
}

/// Cut the oldest output once there is twice the scrollback: whole parts, and
/// then the start of the oldest that is left. The last part stays, as a
/// command that runs is in it.
fn trim(content: &mut Vec<TerminalContentPart>) {
    let mut all: usize = content.iter().map(weight).sum();
    if all <= 2 * SCROLLBACK {
        return;
    }
    let mut gone = 0;
    for part in &content[..content.len() - 1] {
        if all - weight(part) < SCROLLBACK {
            break;
        }
        all -= weight(part);
        gone += 1;
    }
    content.drain(..gone);
    match content.first_mut() {
        Some(TerminalContentPart::Unclassified(part)) => cut(&mut part.value, all),
        Some(TerminalContentPart::Command(command)) => cut(&mut command.output, all),
        _ => {}
    }
}

/// Cut the start of `text`, of a content that takes `all`, down to the
/// scrollback, at a line's end where there is one near.
fn cut(text: &mut String, all: usize) {
    let over = all.saturating_sub(SCROLLBACK).min(text.len());
    if over == 0 {
        return;
    }
    let from = text.ceil_char_boundary(over);
    let near = text[from..].bytes().take(4096);
    let line = near
        .enumerate()
        .find_map(|(at, byte)| (byte == b'\n').then_some(at + 1))
        .unwrap_or(0);
    text.drain(..from + line);
}

impl Dispatcher {
    /// Give a terminal's clients an action that its output stands for, once
    /// they have taken most of what came before. One that does not for
    /// [`PATIENCE`] is dropped, so that it cannot hold up the others.
    pub(in crate::host) async fn show_terminal(&self, uri: &str, inc: u64, news: Value) {
        let news = action(news);
        let deadline = Instant::now() + PATIENCE;
        loop {
            {
                let mut core = self.lock();
                let Some(terminal) = core.terminals.get(uri).filter(|t| t.inc == inc) else {
                    return;
                };
                let behind = core.behind(uri, terminal);
                if behind.is_empty() || Instant::now() >= deadline {
                    for conn in behind {
                        core.drop_client(conn, "does not take a terminal's output");
                    }
                    core.commit_internal(uri, news);
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Close every terminal and open no more, and wait until what ran in them
    /// has stopped.
    pub async fn close_terminals(&self) {
        let shells = {
            let mut core = self.lock();
            core.close_terminals(|_, _| true);
            core.shells.take()
        };
        if let Some((open, mut stopped)) = shells {
            drop(open);
            // Ends when the last follower has dropped its sender.
            while stopped.recv().await.is_some() {}
        }
    }
}

/// Hooks for the shared AHP reducer fixtures (`ahp_fixtures.rs`).
#[cfg(test)]
impl Core {
    pub(in crate::host) fn seed_terminal_for_test(&mut self, uri: &str, state: TerminalState) {
        let entry = TerminalEntry {
            inc: 1,
            owner: OwnerId::new("fixture"),
            state,
            subs: HashSet::new(),
            changed: 0,
            watched: Instant::now(),
            shell: None,
        };
        self.terminals.insert(uri.to_owned(), entry);
    }

    pub(in crate::host) fn terminal_state(&self, uri: &str) -> Option<Value> {
        self.terminals.get(uri).map(|t| super::to_value(&t.state))
    }
}

#[cfg(test)]
mod tests;
