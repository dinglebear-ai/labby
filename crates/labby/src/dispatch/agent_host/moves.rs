//! `agent_host.sessions.move`: take a session from one Labby to another.
//!
//! This Labby is one end, a linked one or a device the other. It opens both
//! agent hosts as the caller, its own in this process and the other as
//! `/v1/agent-host/peers/{name}` does, and goes through the steps of `labby_agent_host`'s `host::moving`. That module says
//! why two agents can never both go on with the session. Only the Labby that
//! has the link can do this, in either direction.
//!
//! The session goes on under the account it has, by its id, which machines that
//! share an account agree on. Where the other end does not have that one, the
//! move is refused before anything stops, with the accounts to pick from.

use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::accounts::is_machine_login;
use labby_agent_host::host::{Connection, MOVE_PART_BYTES};
use labby_agent_host::{AccountId, OwnerId};
use labby_gateway::upstream::agent_host_peer::open_peer;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use super::AgentHostDispatchContext;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{optional_str, require_str};

/// The longest wait for one answer. Taking a session's history in hand reads
/// all of it.
const ANSWER: Duration = Duration::from_secs(300);
/// JSON-RPC's code for a method the other side does not have.
const METHOD_NOT_FOUND: i64 = -32601;
/// The kind of error of a session that is on neither Labby.
const UNFINISHED: &str = "agent_host_move_unfinished";
/// The kind of error of a session whose account the other Labby does not have.
const ACCOUNT_AWAY: &str = "agent_host_move_account";
/// AHP's code for a refusal, after which nothing has changed.
const CONFLICT: i64 = -32011;

/// How long a move that is over stays in the list.
const SHOWN: Duration = Duration::from_secs(600);

/// The moves of this process, by owner and session URI. A page shows them, and
/// finds there what became of a move whose answer it lost.
static MOVES: LazyLock<Mutex<HashMap<(OwnerId, String), Shown>>> = LazyLock::new(Mutex::default);

/// Where the moves that gave a session up are noted until they are over.
static NOTES: OnceLock<PathBuf> = OnceLock::new();

/// Such a move, for a Labby that starts again before its end. The session is
/// then listed nowhere, and nobody else would know to ask for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Noted {
    owner: String,
    session: String,
    title: Option<String>,
    to: Option<String>,
    from: Option<String>,
}

struct Shown {
    changed: Instant,
    about: About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Moving,
    Done,
    /// It is where it was.
    Failed,
    /// It is on neither Labby, until the same move is asked for again.
    Unfinished,
}

/// What a client sees of a move.
#[derive(Debug, Clone, Serialize)]
struct About {
    /// Of this try, so that nobody takes an earlier one for it.
    id: String,
    session: String,
    title: Option<String>,
    /// The link or device at the other end.
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    state: State,
    /// What it does while it moves: `stopping`, `copying` or `finishing`.
    step: &'static str,
    copied_bytes: u64,
    total_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
    /// Where an earlier try took the session when it was given up: `to` and
    /// `from`.
    #[serde(skip)]
    given_up: Option<(Option<String>, Option<String>)>,
}

/// Whether to go on showing a move.
fn is_current(shown: &Shown) -> bool {
    matches!(shown.about.state, State::Moving | State::Unfinished)
        || shown.changed.elapsed() < SHOWN
}

type Moves = HashMap<(OwnerId, String), Shown>;

fn moves() -> MutexGuard<'static, Moves> {
    MOVES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Note unfinished moves in FOLDER from now on, and list those that a restart
/// interrupted.
pub(super) fn remember_in(folder: &Path) {
    let file = folder.join("unfinished-moves.json");
    match read_notes(&file) {
        Ok(noted) => take_up(&mut moves(), noted),
        // The next note replaces it.
        Err(error) => tracing::warn!(
            service = "agent_host",
            action = "sessions.moves",
            %error,
            "could not read which session moves are unfinished"
        ),
    }
    drop(NOTES.set(file));
}

fn read_notes(file: &Path) -> std::io::Result<Vec<Noted>> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn take_up(moves: &mut Moves, noted: Vec<Noted>) {
    for note in noted {
        let about = About {
            id: uuid::Uuid::new_v4().to_string(),
            session: note.session.clone(),
            title: note.title,
            to: note.to,
            from: note.from,
            state: State::Unfinished,
            step: "finishing",
            copied_bytes: 0,
            total_bytes: 0,
            error: Some(json!({
                "kind": UNFINISHED,
                "message": "Labby stopped before this move was over; ask for it again to finish it",
            })),
            given_up: None,
        };
        let changed = Instant::now();
        moves
            .entry((OwnerId::new(note.owner), note.session))
            .or_insert(Shown { changed, about });
    }
}

/// The moves whose session may be on neither Labby.
fn given_up(moves: &Moves) -> Vec<Noted> {
    let mut noted: Vec<_> = (moves.iter())
        .filter_map(|((owner, session), shown)| {
            let about = &shown.about;
            let (to, from) = match (&about.given_up, about.state) {
                (Some(place), State::Moving) => place.clone(),
                (None, State::Moving) if about.step == "finishing" => {
                    (about.to.clone(), about.from.clone())
                }
                (_, State::Unfinished) => (about.to.clone(), about.from.clone()),
                _ => return None,
            };
            Some(Noted {
                owner: owner.as_str().to_owned(),
                session: session.clone(),
                title: about.title.clone(),
                to,
                from,
            })
        })
        .collect();
    noted.sort_by(|a, b| (&a.owner, &a.session).cmp(&(&b.owner, &b.session)));
    noted
}

/// Write NOTED to FILE, whole or not at all, and only for this user.
fn write_notes(file: &Path, noted: &[Noted]) -> std::io::Result<()> {
    let folder = file.parent().unwrap_or(Path::new("."));
    let mut new = tempfile::NamedTempFile::new_in(folder)?;
    new.write_all(&serde_json::to_vec(noted)?)?;
    new.as_file().sync_all()?;
    new.persist(file)?;
    if cfg!(unix) {
        std::fs::File::open(folder)?.sync_all()?;
    }
    Ok(())
}

/// OWNER's moves that are under way, unfinished, or were over a while ago. The
/// one of the session that PARAMS say to `forget` goes first, unless it goes on.
pub(super) fn list(owner: &OwnerId, params: &Value) -> Result<Value, ToolError> {
    let forget = optional_str(params, "forget")?;
    let mut moves = moves();
    let before = given_up(&moves);
    moves.retain(|(of, session), shown| {
        let is_forgotten = shown.about.state != State::Moving
            && of == owner
            && forget.is_some_and(|forget| forget == session);
        is_current(shown) && !is_forgotten
    });
    let now = given_up(&moves);
    if let Some(file) = NOTES.get().filter(|_| now != before)
        && let Err(error) = write_notes(file, &now)
    {
        return Err(ToolError::internal_message(format!(
            "the move is off the list only until Labby restarts, because that could not be noted on this machine's disk: {}",
            error.kind()
        )));
    }
    let mut own: Vec<_> = moves.iter().filter(|((of, _), _)| of == owner).collect();
    own.sort_by_key(|(_, shown)| std::cmp::Reverse(shown.changed));
    Ok(own
        .into_iter()
        .map(|(_, shown)| json!(shown.about))
        .collect())
}

/// Keeps the list up to date about one move.
struct Progress {
    key: (OwnerId, String),
    began: Instant,
}

impl Progress {
    fn start(owner: &OwnerId, uri: &str, name: &str, leaves: bool) -> Result<Self, ToolError> {
        let key = (owner.clone(), uri.to_owned());
        let mut moves = moves();
        moves.retain(|_, shown| is_current(shown));
        let before = moves.get(&key);
        if before.is_some_and(|shown| shown.about.state == State::Moving) {
            return Err(ToolError::Conflict {
                message: "the session is already being moved".into(),
                existing_id: uri.to_owned(),
            });
        }
        let unfinished = before.filter(|shown| shown.about.state == State::Unfinished);
        let about = About {
            id: uuid::Uuid::new_v4().to_string(),
            session: uri.to_owned(),
            title: unfinished.and_then(|shown| shown.about.title.clone()),
            to: leaves.then(|| name.to_owned()),
            from: (!leaves).then(|| name.to_owned()),
            state: State::Moving,
            step: "stopping",
            copied_bytes: 0,
            total_bytes: 0,
            error: None,
            given_up: unfinished.map(|shown| (shown.about.to.clone(), shown.about.from.clone())),
        };
        let changed = Instant::now();
        moves.insert(key.clone(), Shown { changed, about });
        Ok(Self {
            key,
            began: changed,
        })
    }

    fn tell(&self, change: impl FnOnce(&mut About)) {
        if let Err(error) = self.tell_and_note(change) {
            tracing::warn!(
                service = "agent_host",
                action = "sessions.move",
                session = self.key.1,
                %error,
                "could not note which session moves are unfinished"
            );
        }
    }

    /// [`Self::tell`], or why a restart would not know of the change.
    fn tell_and_note(&self, change: impl FnOnce(&mut About)) -> std::io::Result<()> {
        let mut moves = moves();
        let before = given_up(&moves);
        if let Some(shown) = moves.get_mut(&self.key) {
            shown.changed = Instant::now();
            change(&mut shown.about);
        }
        let now = given_up(&moves);
        match NOTES.get() {
            // Under the lock, so that an older note never replaces a newer one.
            Some(file) if now != before => write_notes(file, &now),
            _ => Ok(()),
        }
    }

    fn end(self, outcome: &Result<Value, ToolError>) {
        let (mut state, mut bytes) = (State::Done, 0);
        self.tell(|about| {
            if let Err(error) = outcome {
                state = about.stop(error.kind() == UNFINISHED);
            }
            about.state = state;
            bytes = about.copied_bytes;
            about.error = outcome.as_ref().err().map(|error| {
                // With the accounts to pick from, should the answer get lost.
                let mut shown = error.extra_fields();
                shown["kind"] = json!(error.kind());
                shown["message"] = json!(error.user_message());
                shown
            });
        });
        let (session, elapsed_ms) = (&self.key.1, self.began.elapsed().as_millis());
        match outcome {
            Ok(_) => tracing::info!(
                service = "agent_host",
                action = "sessions.move",
                session,
                bytes,
                elapsed_ms,
                "a session moved"
            ),
            Err(error) => tracing::warn!(
                service = "agent_host",
                action = "sessions.move",
                session,
                bytes,
                elapsed_ms,
                state = ?state,
                kind = error.kind(),
                "a session did not move"
            ),
        }
    }
}

impl About {
    /// What it is after a try without success. A session that was GIVEN UP, now
    /// or by an earlier try, is unfinished with the Labby that has its copy.
    fn stop(&mut self, given_up: bool) -> State {
        match self.given_up.take() {
            Some(place) => (self.to, self.from) = place,
            None if given_up => {}
            None => return State::Failed,
        }
        State::Unfinished
    }
}

impl Drop for Progress {
    /// It stopped without an end, as when the caller hung up before it began.
    fn drop(&mut self) {
        self.tell(|about| {
            if about.state == State::Moving {
                about.state = about.stop(about.step == "finishing");
                about.error = Some(json!({
                    "kind": "internal_error",
                    "message": "the move stopped before its end; ask for it again",
                }));
            }
        });
    }
}

/// Move the session that PARAMS name.
pub(super) async fn move_session(
    context: &AgentHostDispatchContext,
    params: &Value,
) -> Result<Value, ToolError> {
    let session = require_str(params, "session")?;
    let uri = if session.starts_with("ahp-session:/") {
        session.to_owned()
    } else {
        format!("ahp-session:/{session}")
    };
    let (name, leaves) = match (optional_str(params, "to")?, optional_str(params, "from")?) {
        (Some(name), None) => (name.to_owned(), true),
        (None, Some(name)) => (name.to_owned(), false),
        _ => {
            return Err(ToolError::InvalidParam {
                message: "give either `to` or `from`: the linked Labby that gets the session, or that has it".into(),
                param: "to".into(),
            });
        }
    };
    let mut wanted = Wanted {
        account: optional_str(params, "account_id")?.map(str::to_owned),
        accounts: match params.get("accounts").filter(|given| !given.is_null()) {
            Some(given) => {
                HashMap::deserialize(given).map_err(|_| ToolError::InvalidParam {
                    message: "accounts must be an object of agents and account ids, such as {\"codex\": \"…\"}".into(),
                    param: "accounts".into(),
                })?
            }
            None => HashMap::new(),
        },
        ..Wanted::default()
    };
    if let Some(folder) = optional_str(params, "working_directory")? {
        let folder = url::Url::from_file_path(folder).map_err(|()| ToolError::InvalidParam {
            message: "working_directory must be an absolute path".into(),
            param: "working_directory".into(),
        })?;
        wanted.folder = Some(folder.into());
    }
    let host = context
        .host
        .as_ref()
        .ok_or_else(|| super::unavailable("it did not start"))?;
    let progress = Progress::start(&context.owner, &uri, &name, leaves)?;
    let other = match other(context, &name).await {
        Ok(other) => other,
        Err(error) => {
            let outcome = Err(error);
            progress.end(&outcome);
            return outcome;
        }
    };
    let here = Ends::from(host.connector()(
        context.owner.clone(),
        context.actor.clone(),
        labby_agent_host::host::Rights::Once,
    ));
    // On a task of its own: a client that hangs up must not stop the move
    // halfway.
    let moving = tokio::spawn(async move {
        let outcome = async {
            let mut here = Side::open("this Labby", here).await?;
            let mut there = Side::open(&format!("the Labby `{name}`"), other).await?;
            let (from, to) = if leaves {
                (&mut here, &mut there)
            } else {
                (&mut there, &mut here)
            };
            carry(&uri, wanted, from, to, &progress).await
        }
        .await;
        progress.end(&outcome);
        outcome
    });
    moving.await.map_err(|_| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: "the move stopped unexpectedly; ask for it again to finish it".into(),
    })?
}

/// What the caller asks for beside the move itself.
#[derive(Debug, Clone, Default)]
struct Wanted {
    /// A `file:` URI.
    folder: Option<String>,
    /// The account there for the chats of the session's own agent.
    account: Option<String>,
    /// By agent, the account there for its chats that cannot keep their own.
    accounts: HashMap<String, String>,
}

/// One chat of a session that moves: its agent, and the account it runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Runs {
    provider: String,
    account: Option<String>,
}

/// An account that a host offers.
#[derive(Debug, Clone, Serialize)]
struct Choice {
    id: String,
    label: String,
    /// Such as that it is at its limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<String>,
}

/// The account on TO for each of CHATS, the session's own first: the one it
/// runs on now where TO has that, else the one the caller picked for its agent.
/// Never another one unasked. WANTED can also name one for all chats of the
/// session's own agent.
async fn accounts_there(
    chats: &[Runs],
    wanted: &Wanted,
    from: &mut Side,
    to: &mut Side,
) -> Result<Vec<String>, ToolError> {
    let own = chats.first().map(|chat| chat.provider.clone());
    let mut offered: HashMap<&str, Vec<Choice>> = HashMap::new();
    let mut accounts = Vec::with_capacity(chats.len());
    for chat in chats {
        let Runs { provider, account } = chat;
        if let Some(named) = &wanted.account
            && own.as_ref() == Some(provider)
        {
            accounts.push(named.clone());
            continue;
        }
        if !offered.contains_key(provider.as_str()) {
            offered.insert(provider, to.accounts(provider).await?);
        }
        let choices = &offered[provider.as_str()];
        let has = |id: &&String| choices.iter().any(|choice| choice.id == **id);
        // Of this machine's own login the id says where it is, not whose.
        let same = |id: &&String| !is_machine_login(&AccountId::new(id.as_str()));
        let kept = account.as_ref().filter(same).filter(has);
        match kept.or(wanted.accounts.get(provider)) {
            Some(account) => accounts.push(account.clone()),
            None => {
                let choices = choices.clone();
                return Err(account_away(chat, None, from, to, choices).await);
            }
        }
    }
    Ok(accounts)
}

/// The refusal of a move for an account that TO does not have. Nothing has
/// moved. With REFUSED it has that account, but cannot use it for that reason.
async fn account_away(
    chat: &Runs,
    refused: Option<(&str, &str)>,
    from: &mut Side,
    to: &Side,
    choices: Vec<Choice>,
) -> ToolError {
    let account = &chat.account;
    let (agent, label) = (agent_name(&chat.provider), label_of(chat, from).await);
    let known = label.as_ref().map(|label| format!("`{label}`"));
    let known = known.as_deref().or(account.as_deref());
    let (left, name) = (&from.name, &to.name);
    let mut why = match (refused, known) {
        (Some((asked, why)), _) if Some(asked) != account.as_deref() => {
            format!("{name} cannot use the {agent} account {asked} now ({why})")
        }
        (Some((_, why)), Some(known)) => format!(
            "the session runs on the {agent} account {known}, which {name} cannot use now ({why})"
        ),
        (_, Some(known)) => {
            format!("the session runs on the {agent} account {known}, which {name} does not have")
        }
        (_, None) => format!("{left} does not say which {agent} account the session runs on"),
    };
    // Two of one name can be one login that was added twice, or two people's.
    if let Some(label) = &label
        && refused.is_none()
        && choices.iter().any(|choice| choice.label == *label)
    {
        why.push_str(&format!(
            "; the `{label}` there was added on its own and can be another login"
        ));
    }
    let message = format!("nothing moved: {why}");
    to_pick(ACCOUNT_AWAY, &message, chat, label, &choices)
}

/// An error of KIND that has the account of CHAT, named LABEL, and the CHOICES
/// to pick another from.
fn to_pick(
    kind: &str,
    message: &str,
    chat: &Runs,
    label: Option<String>,
    choices: &[Choice],
) -> ToolError {
    let name_of = |one: &Choice| match &one.about {
        Some(about) => format!("`{}` ({about})", one.label),
        None => format!("`{}`", one.label),
    };
    let names: Vec<_> = choices.iter().map(name_of).collect();
    let pick = if names.is_empty() {
        format!("Add a {} account there first", agent_name(&chat.provider))
    } else {
        format!(
            "Choose the account it goes on with there: {}",
            names.join(", ")
        )
    };
    let mut more = serde_json::Map::new();
    more.insert("provider".into(), json!(chat.provider));
    more.insert(
        "account".into(),
        json!({"id": chat.account, "label": label}),
    );
    more.insert("choices".into(), json!(choices));
    ToolError::contract(kind, format!("{message}. {pick}"), more, None, None, None)
}

fn agent_name(provider: &str) -> &str {
    match provider {
        "claude" => "Claude",
        "codex" => "Codex",
        other => other,
    }
}

/// What the account of CHAT is called on SIDE, if that has it.
async fn label_of(chat: &Runs, side: &mut Side) -> Option<String> {
    let known = side.accounts(&chat.provider).await.unwrap_or_default();
    let mut known = known.into_iter();
    let own = known.find(|one| Some(&one.id) == chat.account.as_ref());
    own.map(|one| one.label)
}

/// The chats of an OFFER with the accounts they run on. A Labby from before it
/// said so has only told of the session's OWN, and one name went for all chats
/// of its agent then.
fn chats_of(offer: &Value, own: Option<&Runs>) -> Vec<Runs> {
    let chats = offer["manifest"]["chats"].as_array();
    let chats = chats.into_iter().flatten().enumerate();
    chats
        .map(|(at, chat)| {
            let provider = chat["provider"].as_str().unwrap_or_default().to_owned();
            let account = match offer["accounts"].as_array() {
                Some(accounts) => accounts.get(at).and_then(Value::as_str).map(str::to_owned),
                None => own
                    .filter(|own| own.provider == provider)
                    .and_then(|own| own.account.clone()),
            };
            Runs { provider, account }
        })
        .collect()
}

/// Take session URI from FROM to TO.
async fn carry(
    uri: &str,
    wanted: Wanted,
    from: &mut Side,
    to: &mut Side,
    progress: &Progress,
) -> Result<Value, ToolError> {
    // Before its agent is stopped for nothing.
    let own = from.runs(uri).await;
    if let Some(own) = own.as_ref().filter(|own| own.account.is_some()) {
        accounts_there(std::slice::from_ref(own), &wanted, from, to).await?;
    }
    let offer = from.ask(uri, "offer", json!({})).await?;
    if let Some(id) = offer["committed"].as_str() {
        // An earlier move gave the session up and got no further.
        progress.tell(|about| {
            about.step = "finishing";
            let place = (about.to.clone(), about.from.clone());
            about.given_up.get_or_insert(place);
        });
        // The copy there keeps the accounts it came for, where they still work.
        // One that does not know `accounts` only takes `account`.
        let mut last =
            json!({"move": id, "agentSession": offer["agentSession"], "accounts": wanted.accounts});
        if let Some(account) = &wanted.account {
            last["account"] = json!(account);
        }
        finish(uri, last, from, to).await?;
        return Ok(json!({"session": uri, "resumed_move": true}));
    }
    // The session is there after all, whatever became of an earlier try.
    progress.tell(|about| about.given_up = None);
    let id = offer["manifest"]["move"].clone();
    let copied = async {
        let chats = chats_of(&offer, own.as_ref());
        let mut accounts = accounts_there(&chats, &wanted, from, to).await?;
        copy(
            uri,
            &offer,
            (&wanted, &chats, &mut accounts),
            from,
            to,
            progress,
        )
        .await
        .map(|accepted| (accepted, accounts))
    };
    let copied = copied.await;
    let (accepted, accounts) = match copied {
        Ok(copied) => copied,
        Err(error) => {
            // Nothing was given up yet. Should either not hear this, a closed
            // connection or a while of silence does the same.
            for side in [to, from] {
                drop(side.ask(uri, "cancel", json!({"move": id})).await);
            }
            return Err(error);
        }
    };
    if let Err(error) = progress.tell_and_note(|about| about.step = "finishing") {
        // From here on only this note would tell of the session after a restart.
        progress.tell(|about| about.step = "copying");
        for side in [to, from] {
            drop(side.ask(uri, "cancel", json!({"move": id})).await);
        }
        return Err(ToolError::internal_message(format!(
            "the session did not move, because the move could not be noted on this machine's disk: {}",
            error.kind()
        )));
    }
    if let Err(error) = from.ask(uri, "commit", json!({"move": id})).await {
        // A refusal means that the session stays. After anything else it may be
        // given up, so the copy has to stay as well.
        if from.refused {
            drop(to.ask(uri, "cancel", json!({"move": id})).await);
            return Err(error);
        }
        return Err(unfinished(&error));
    }
    let last = json!({"move": id, "agentSession": offer["manifest"]["chats"][0]["agentSession"]});
    finish(uri, last, from, to).await?;
    Ok(json!({
        "session": uri,
        // A pool that was picked stands for one of its accounts.
        "account": accepted["accounts"][0].as_str().or(accounts.first().map(String::as_str)),
        "working_directories": accepted["workingDirectories"],
        "skipped_files": offer["skipped"],
        "dropped_comments": accepted["droppedComments"],
    }))
}

/// Have TO put the session in place that FROM gave up. Where a chat's account
/// is the reason that it cannot, the error has the ones to pick from.
async fn finish(uri: &str, params: Value, from: &mut Side, to: &mut Side) -> Result<(), ToolError> {
    let Err(error) = to.ask(uri, "finish", params).await else {
        return Ok(());
    };
    let error = unfinished(&error);
    let Some(provider) = to.refusal["provider"].as_str().map(str::to_owned) else {
        return Err(error);
    };
    let account = to.refusal["account"].as_str().map(str::to_owned);
    let mut choices = to.accounts(&provider).await.unwrap_or_default();
    choices.retain(|choice| Some(&choice.id) != account.as_ref());
    let chat = Runs { provider, account };
    let label = label_of(&chat, from).await;
    let message = error.user_message();
    Err(to_pick(UNFINISHED, message, &chat, label, &choices))
}

fn unfinished(error: &ToolError) -> ToolError {
    ToolError::Sdk {
        sdk_kind: UNFINISHED.into(),
        message: format!(
            "one Labby gave the session up and the other did not say that it has it; ask for the same move again, with the same Labbys, to finish it ({})",
            error.user_message()
        ),
    }
}

/// Copy everything to TO and have it checked there. Returns what `receive`
/// answered. A chat whose account TO has but cannot use gets the one the caller
/// picked for its agent.
async fn copy(
    uri: &str,
    offer: &Value,
    (wanted, chats, accounts): (&Wanted, &[Runs], &mut [String]),
    from: &mut Side,
    to: &mut Side,
    progress: &Progress,
) -> Result<Value, ToolError> {
    let manifest = &offer["manifest"];
    let files = || manifest["files"].as_array().into_iter().flatten();
    let size_of = |entry: &Value| entry["size"].as_u64().unwrap_or_default();
    progress.tell(|about| {
        about.step = "copying";
        about.title = manifest["chats"][0]["title"].as_str().map(str::to_owned);
        about.total_bytes = files().map(size_of).fold(0, u64::saturating_add);
    });
    let id = &manifest["move"];
    let mut receive = json!({"manifest": manifest, "extras": offer["extras"]});
    if let Some(folder) = &wanted.folder {
        receive["workingDirectories"] = json!([folder]);
    }
    let accepted = loop {
        receive["accounts"] = json!(accounts);
        // For a Labby that does not know `accounts`.
        receive["account"] = json!(accounts.first());
        let error = match to.ask(uri, "receive", receive.clone()).await {
            Ok(accepted) => break accepted,
            Err(error) => error,
        };
        // It has the account, but cannot use it, as when it is signed out.
        let at = to.refusal["accountOfChat"]
            .as_u64()
            .and_then(|at| usize::try_from(at).ok());
        let Some((chat, account)) = at.and_then(|at| chats.get(at).zip(accounts.get_mut(at)))
        else {
            return Err(error);
        };
        // The pick is for it too, once: after that it is not its own any more.
        let is_own = chat.account.as_ref() == Some(account);
        match wanted.accounts.get(&chat.provider) {
            Some(picked) if is_own && picked != account => account.clone_from(picked),
            _ => {
                let mut choices = to.accounts(&chat.provider).await.unwrap_or_default();
                choices.retain(|choice| choice.id != *account);
                let why = error.user_message();
                let why = why.strip_prefix(&format!("{}: ", to.name)).unwrap_or(why);
                return Err(account_away(chat, Some((account, why)), from, to, choices).await);
            }
        }
    };
    // One that does not know them gives the first to all chats of its agent,
    // and its default to the others.
    let alike = |(chat, account): (&Runs, &String)| {
        chat.provider == chats[0].provider && *account == accounts[0]
    };
    if !accepted["accounts"].is_array() && !chats.iter().zip(accounts.iter()).all(alike) {
        return Err(too_old(&format!(
            "{} is too old to keep the accounts of all chats of this session",
            to.name
        )));
    }
    for (file, entry) in files().enumerate() {
        let size = size_of(entry);
        let mut offset = 0;
        // Once also for an empty file, to make it.
        loop {
            let part = from
                .ask(
                    uri,
                    "read",
                    json!({"move": id, "file": file, "offset": offset}),
                )
                .await?;
            to.ask(
                uri,
                "write",
                json!({"move": id, "file": file, "offset": offset, "data": part["data"]}),
            )
            .await?;
            let part = size.saturating_sub(offset).min(MOVE_PART_BYTES as u64);
            progress.tell(|about| about.copied_bytes += part);
            offset += MOVE_PART_BYTES as u64;
            if offset >= size {
                break;
            }
        }
    }
    to.ask(uri, "check", json!({"move": id})).await?;
    Ok(accepted)
}

fn too_old(what: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "agent_host_peer_refused".into(),
        message: format!("{what}; update it first"),
    }
}

/// The two ends of a connection to a host.
struct Ends {
    inbound: mpsc::Sender<String>,
    outbound: mpsc::Receiver<String>,
}

impl From<Connection> for Ends {
    fn from(connection: Connection) -> Self {
        let (received, outbound) = mpsc::channel(64);
        let mut from = connection.outbound;
        tokio::spawn(async move {
            while let Some(text) = from.recv().await {
                if received.send(text).await.is_err() {
                    return;
                }
            }
        });
        Self {
            inbound: connection.inbound,
            outbound,
        }
    }
}

/// One of the two hosts.
struct Side {
    name: String,
    connection: Ends,
    asked: u64,
    /// Whether the last question was refused, and so changed nothing.
    refused: bool,
    /// What the last error said beside its message.
    refusal: Value,
}

impl Side {
    async fn open(name: &str, connection: Ends) -> Result<Self, ToolError> {
        let mut side = Self {
            name: name.to_owned(),
            connection,
            asked: 0,
            refused: false,
            refusal: Value::Null,
        };
        side.call(
            "initialize",
            json!({
                "channel": "ahp-root://",
                "protocolVersions": ["1.1.0"],
                "clientId": format!("labby-move-{}", uuid::Uuid::new_v4()),
            }),
        )
        .await?;
        Ok(side)
    }

    /// The agent of session URI and the account it runs on, if this host lists
    /// the session.
    async fn runs(&mut self, uri: &str) -> Option<Runs> {
        let channel = json!({"channel": uri});
        let known = self.call("subscribe", channel.clone()).await.ok()?;
        // Its news would only fill the connection.
        let done = json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": channel});
        drop(self.connection.inbound.send(done.to_string()).await);
        let state = &known["snapshot"]["state"];
        Some(Runs {
            provider: state["provider"].as_str()?.to_owned(),
            account: state["_meta"]["account"].as_str().map(str::to_owned),
        })
    }

    /// The accounts of the caller that a session of PROVIDER can run on here.
    async fn accounts(&mut self, provider: &str) -> Result<Vec<Choice>, ToolError> {
        let asked = json!({"channel": "ahp-root://", "provider": provider});
        let answer = self.call("resolveSessionConfig", asked).await?;
        let account = &answer["schema"]["properties"]["account"];
        let text = |key: &str, at: usize| {
            let text = account[key][at].as_str().filter(|text| !text.is_empty());
            text.map(str::to_owned)
        };
        let ids = account["enum"].as_array().into_iter().flatten().enumerate();
        Ok(ids
            .filter_map(|(at, id)| {
                let id = id.as_str()?.to_owned();
                let label = text("enumLabels", at).unwrap_or_else(|| id.clone());
                let about = text("enumDescriptions", at);
                Some(Choice { id, label, about })
            })
            .collect())
    }

    /// One step of the move of session URI.
    async fn ask(&mut self, uri: &str, step: &str, mut params: Value) -> Result<Value, ToolError> {
        params["channel"] = json!(uri);
        self.call(&format!("_labby/move/{step}"), params).await
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, ToolError> {
        self.refused = false;
        self.refusal = Value::Null;
        self.asked += 1;
        let id = self.asked;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let lost = |name: &str| ToolError::Sdk {
            sdk_kind: "agent_host_peer_unreachable".into(),
            message: format!("the connection to {name} was lost"),
        };
        if self
            .connection
            .inbound
            .send(message.to_string())
            .await
            .is_err()
        {
            return Err(lost(&self.name));
        }
        let answer = async {
            // Everything else is news about the caller's sessions.
            while let Some(text) = self.connection.outbound.recv().await {
                if let Ok(message) = serde_json::from_str::<Value>(&text)
                    && message["id"] == id
                    && message.get("method").is_none()
                {
                    return Some(message);
                }
            }
            None
        };
        let mut answer = tokio::time::timeout(ANSWER, answer)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| lost(&self.name))?;
        let Some(error) = answer.get("error") else {
            return Ok(answer["result"].take());
        };
        self.refused = error["code"] == CONFLICT;
        self.refusal = error["data"].clone();
        let why = error["message"].as_str().unwrap_or("no reason given");
        Err(if error["code"] == METHOD_NOT_FOUND {
            too_old(&format!("{} is too old to move sessions", self.name))
        } else {
            ToolError::Conflict {
                message: format!("{}: {why}", self.name),
                existing_id: String::new(),
            }
        })
    }
}

/// The agent host of the caller's device NAME, or else of the Labby linked by
/// that name, or else of the machine that joined this Labby under it. A name
/// that two of them have is refused.
async fn other(context: &AgentHostDispatchContext, name: &str) -> Result<Ends, ToolError> {
    // Linked Labbys do not depend on the devices.
    if let Ok(devices) = &context.devices
        && devices.has(&context.owner, name)
    {
        if let Ok(links) = &context.links
            && links.has(name).await
        {
            return Err(ToolError::Conflict {
                message: format!(
                    "`{name}` is both a device of yours and a linked server: remove one of them"
                ),
                existing_id: name.to_owned(),
            });
        }
        let device = devices
            .open_socket(&context.owner, name, labby_agent_host::host::Rights::Once)
            .await?;
        let (gone, ssh) = (device.gone, device.ssh);
        return Ok(over(device.socket, async move {
            gone.cancelled().await;
            drop(ssh);
        }));
    }
    let linked = match &context.links {
        Ok(links) => links.has(name).await,
        Err(_) => false,
    };
    if let Some(relay) = &context.relay {
        if linked {
            relay.refuse_twice(&context.owner, name).await?;
        } else if let Some(connection) = relay.open(&context.owner, name).await? {
            return Ok(connection.into());
        }
    }
    let (request, link) = context.links.clone()?.request(name).await?;
    let peer = open_peer(name, request).await?;
    Ok(over(peer, async move {
        link.ended().await;
    }))
}

/// A socket as a connection. It closes when that is dropped, or once the
/// caller may not have it any more, which is when `ended` is done.
fn over<S>(peer: WebSocketStream<S>, ended: impl Future<Output = ()> + Send + 'static) -> Ends
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (inbound, mut to_send) = mpsc::channel::<String>(4);
    let (received, outbound) = mpsc::channel(64);
    let (mut sink, mut source) = peer.split();
    tokio::spawn(async move {
        let up = async {
            while let Some(text) = to_send.recv().await {
                if sink.send(Message::Text(text.into())).await.is_err() {
                    return;
                }
            }
            drop(sink.close().await);
        };
        let down = async {
            while let Some(Ok(message)) = source.next().await {
                if let Message::Text(text) = message
                    && received.send(text.as_str().to_owned()).await.is_err()
                {
                    return;
                }
            }
        };
        tokio::select! {
            () = up => {}
            () = down => {}
            () = ended => {}
        }
    });
    Ends { inbound, outbound }
}

#[cfg(test)]
mod tests;
