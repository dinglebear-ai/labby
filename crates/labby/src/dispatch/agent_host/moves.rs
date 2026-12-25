//! `agent_host.sessions.move`: take a session from one Labby to another.
//!
//! This Labby is one end, a linked one or a device the other. It opens both
//! agent hosts as the caller, its own in this process and the other as
//! `/v1/agent-host/peers/{name}` does, and goes through the steps of `labby_agent_host`'s `host::moving`. That module says
//! why two agents can never both go on with the session. Only the Labby that
//! has the link can do this, in either direction.

use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::OwnerId;
use labby_agent_host::host::{Connection, MOVE_PART_BYTES};
use labby_gateway::upstream::agent_host_peer::open_peer;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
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
/// AHP's code for a refusal, after which nothing has changed.
const CONFLICT: i64 = -32011;

/// How long a move that is over stays in the list.
const SHOWN: Duration = Duration::from_secs(600);

/// The moves of this process, by owner and session URI. A page shows them, and
/// finds there what became of a move whose answer it lost.
static MOVES: LazyLock<Mutex<HashMap<(OwnerId, String), Shown>>> = LazyLock::new(Mutex::default);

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

fn moves() -> MutexGuard<'static, HashMap<(OwnerId, String), Shown>> {
    MOVES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// OWNER's moves that are under way, unfinished, or were over a while ago. The
/// one of the session that PARAMS say to `forget` goes first, unless it goes on.
pub(super) fn list(owner: &OwnerId, params: &Value) -> Result<Value, ToolError> {
    let forget = optional_str(params, "forget")?;
    let mut moves = moves();
    moves.retain(|(of, session), shown| {
        let is_forgotten = shown.about.state != State::Moving
            && of == owner
            && forget.is_some_and(|forget| forget == session);
        is_current(shown) && !is_forgotten
    });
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
        if let Some(shown) = moves().get_mut(&self.key) {
            shown.changed = Instant::now();
            change(&mut shown.about);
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
            about.error = outcome
                .as_ref()
                .err()
                .map(|error| json!({"kind": error.kind(), "message": error.user_message()}));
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
    let mut wanted = json!({});
    if let Some(folder) = optional_str(params, "working_directory")? {
        let folder = url::Url::from_file_path(folder).map_err(|()| ToolError::InvalidParam {
            message: "working_directory must be an absolute path".into(),
            param: "working_directory".into(),
        })?;
        wanted["workingDirectories"] = json!([folder.as_str()]);
    }
    if let Some(account) = optional_str(params, "account_id")? {
        wanted["account"] = json!(account);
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

/// Take session URI from FROM to TO.
async fn carry(
    uri: &str,
    wanted: Value,
    from: &mut Side,
    to: &mut Side,
    progress: &Progress,
) -> Result<Value, ToolError> {
    let offer = from.ask(uri, "offer", json!({})).await?;
    if let Some(id) = offer["committed"].as_str() {
        // An earlier move gave the session up and got no further.
        progress.tell(|about| {
            about.step = "finishing";
            let place = (about.to.clone(), about.from.clone());
            about.given_up.get_or_insert(place);
        });
        let mut finish = json!({"move": id, "agentSession": offer["agentSession"]});
        if let Some(account) = wanted.get("account") {
            finish["account"] = account.clone();
        }
        to.ask(uri, "finish", finish)
            .await
            .map_err(|error| unfinished(&error))?;
        return Ok(json!({"session": uri, "resumed_move": true}));
    }
    // The session is there after all, whatever became of an earlier try.
    progress.tell(|about| about.given_up = None);
    let id = offer["manifest"]["move"].clone();
    let copied = copy(uri, &offer, wanted, from, to, progress).await;
    let accepted = match copied {
        Ok(accepted) => accepted,
        Err(error) => {
            // Nothing was given up yet. Should either not hear this, a closed
            // connection or a while of silence does the same.
            for side in [to, from] {
                drop(side.ask(uri, "cancel", json!({"move": id})).await);
            }
            return Err(error);
        }
    };
    progress.tell(|about| about.step = "finishing");
    if let Err(error) = from.ask(uri, "commit", json!({"move": id})).await {
        // A refusal means that the session stays. After anything else it may be
        // given up, so the copy has to stay as well.
        if from.refused {
            drop(to.ask(uri, "cancel", json!({"move": id})).await);
            return Err(error);
        }
        return Err(unfinished(&error));
    }
    let finish = json!({"move": id, "agentSession": offer["manifest"]["chats"][0]["agentSession"]});
    to.ask(uri, "finish", finish)
        .await
        .map_err(|error| unfinished(&error))?;
    Ok(json!({
        "session": uri,
        "working_directories": accepted["workingDirectories"],
        "skipped_files": offer["skipped"],
        "dropped_comments": accepted["droppedComments"],
    }))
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
/// answered.
async fn copy(
    uri: &str,
    offer: &Value,
    mut wanted: Value,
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
    wanted["manifest"] = manifest.clone();
    wanted["extras"] = offer["extras"].clone();
    let accepted = to.ask(uri, "receive", wanted).await?;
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
}

impl Side {
    async fn open(name: &str, connection: Ends) -> Result<Self, ToolError> {
        let mut side = Self {
            name: name.to_owned(),
            connection,
            asked: 0,
            refused: false,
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

    /// One step of the move of session URI.
    async fn ask(&mut self, uri: &str, step: &str, mut params: Value) -> Result<Value, ToolError> {
        params["channel"] = json!(uri);
        self.call(&format!("_labby/move/{step}"), params).await
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, ToolError> {
        self.refused = false;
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
        let why = error["message"].as_str().unwrap_or("no reason given");
        Err(if error["code"] == METHOD_NOT_FOUND {
            ToolError::Sdk {
                sdk_kind: "agent_host_peer_refused".into(),
                message: format!("{} is too old to move sessions; update it first", self.name),
            }
        } else {
            ToolError::Conflict {
                message: format!("{}: {why}", self.name),
                existing_id: String::new(),
            }
        })
    }
}

/// The agent host of the caller's device NAME, or else of the Labby linked by
/// that name.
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
        let device = devices.open_socket(&context.owner, name).await?;
        let (gone, ssh) = (device.gone, device.ssh);
        return Ok(over(device.socket, async move {
            gone.cancelled().await;
            drop(ssh);
        }));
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
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<String>>>;

    /// A host that notes each step and answers with what `answer` gives: a
    /// result, an error, or nothing and the end of the connection.
    async fn side(
        name: &'static str,
        log: &Log,
        answer: impl Fn(&str) -> Option<Result<Value, i64>> + Send + 'static,
    ) -> Side {
        let (inbound, mut asked) = mpsc::channel::<String>(4);
        let (tell, outbound) = mpsc::channel(4);
        let log = Arc::clone(log);
        tokio::spawn(async move {
            while let Some(text) = asked.recv().await {
                let message: Value = serde_json::from_str(&text).unwrap();
                let method = message["method"].as_str().unwrap();
                let step = method.rsplit('/').next().unwrap();
                if step != "initialize" {
                    log.lock().unwrap().push(format!("{name} {step}"));
                }
                let mut reply = json!({"jsonrpc": "2.0", "id": message["id"]});
                match answer(step) {
                    None => return,
                    Some(Ok(result)) => reply["result"] = result,
                    Some(Err(code)) => reply["error"] = json!({"code": code, "message": "no"}),
                }
                tell.send(reply.to_string()).await.unwrap();
            }
        });
        Side::open(name, Ends { inbound, outbound }).await.unwrap()
    }

    /// Of a move that no other test has.
    fn progress() -> Progress {
        let owner = OwnerId::new(uuid::Uuid::new_v4().to_string());
        Progress::start(&owner, "ahp-session:/s", "mac", true).unwrap()
    }

    fn plain(step: &str) -> Option<Result<Value, i64>> {
        Some(Ok(match step {
            "offer" => json!({
                "manifest": {"move": "m", "chats": [{"agentSession": "a"}], "files": [{"size": 0}]},
                "extras": [{}], "skipped": 0,
            }),
            "read" => json!({"data": ""}),
            "receive" => json!({"workingDirectories": ["file:///x"]}),
            _ => Value::Null,
        }))
    }

    /// Move with one step answered otherwise. Returns the steps after the copy
    /// and the outcome.
    async fn run(
        odd: &'static str,
        answer: fn() -> Option<Result<Value, i64>>,
    ) -> (Vec<String>, Result<Value, ToolError>) {
        let log = Log::default();
        let respond = move |step: &str| if step == odd { answer() } else { plain(step) };
        let mut from = side("from", &log, respond).await;
        let mut to = side("to", &log, respond).await;
        let progress = progress();
        let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
        let log = log.lock().unwrap();
        let after = log.iter().position(|step| step == "to check");
        (log[after.map_or(0, |at| at + 1)..].to_vec(), moved)
    }

    #[tokio::test]
    async fn the_session_is_given_up_before_it_is_taken() {
        let (steps, moved) = run("", || None).await;
        assert_eq!(steps, ["from commit", "to finish"]);
        assert_eq!(moved.unwrap()["working_directories"], json!(["file:///x"]));
    }

    #[tokio::test]
    async fn the_copy_goes_only_when_the_session_surely_stayed() {
        let (steps, moved) = run("commit", || Some(Err(CONFLICT))).await;
        assert_eq!(steps, ["from commit", "to cancel"]);
        assert_eq!(moved.unwrap_err().kind(), "conflict");
        // Failed, or never answered: it may be gone there.
        for answer in [|| Some(Err(-32603)), || None] {
            let (steps, moved) = run("commit", answer).await;
            assert_eq!(steps, ["from commit"]);
            assert_eq!(moved.unwrap_err().kind(), "agent_host_move_unfinished");
        }
    }

    #[tokio::test]
    async fn a_copy_that_fails_ends_the_move_on_both_sides() {
        let (steps, moved) = run("check", || Some(Err(CONFLICT))).await;
        assert_eq!(steps, ["to cancel", "from cancel"]);
        assert_eq!(moved.unwrap_err().kind(), "conflict");
    }

    #[tokio::test]
    async fn a_move_that_was_given_up_is_only_finished() {
        let committed = || Some(Ok(json!({"committed": "m", "agentSession": "a"})));
        let (steps, moved) = run("offer", committed).await;
        assert_eq!(steps, ["from offer", "to finish"]);
        assert_eq!(moved.unwrap()["resumed_move"], true);
        let log = Log::default();
        let mut from = side("from", &log, move |_| committed()).await;
        let mut to = side("to", &log, |step| match step {
            "finish" => Some(Err(CONFLICT)),
            _ => plain(step),
        })
        .await;
        let progress = progress();
        let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
        assert_eq!(moved.unwrap_err().kind(), "agent_host_move_unfinished");
    }

    #[test]
    fn a_move_is_listed_for_its_owner_until_it_is_finished() {
        let (alice, eve) = (OwnerId::new("list-alice"), OwnerId::new("list-eve"));
        let start = || Progress::start(&alice, "ahp-session:/s", "mac", true);
        let list = |owner| list(owner, &json!({})).unwrap();
        let state = || list(&alice)[0]["state"].clone();
        let failed = |kind: &str| -> Result<Value, ToolError> {
            Err(ToolError::Sdk {
                sdk_kind: kind.into(),
                message: "no".into(),
            })
        };
        let first = start().unwrap();
        assert_eq!(
            (state(), list(&alice)[0]["to"].clone()),
            (json!("moving"), json!("mac"))
        );
        assert_eq!(list(&eve), json!([]));
        assert_eq!(start().err().unwrap().kind(), "conflict");
        assert_eq!(state(), "moving", "the first one goes on");
        first.end(&failed("conflict"));
        assert_eq!(state(), "failed");
        assert_eq!(list(&alice)[0]["error"]["message"], "no");
        start().unwrap().end(&failed(UNFINISHED));
        assert_eq!(state(), "unfinished");
        // Another try that does not even reach the other side changes nothing.
        start().unwrap().end(&failed("agent_host_peer_unreachable"));
        assert_eq!(state(), "unfinished");
        // Nor does one that asks the wrong Labby.
        let elsewhere = Progress::start(&alice, "ahp-session:/s", "tower", false);
        elsewhere.unwrap().end(&failed(UNFINISHED));
        assert_eq!(state(), "unfinished");
        let shown = list(&alice)[0].clone();
        assert_eq!((&shown["to"], shown.get("from")), (&json!("mac"), None));
        drop(start().unwrap());
        assert_eq!(state(), "unfinished");
        start().unwrap().end(&Ok(Value::Null));
        assert_eq!(state(), "done");
        assert!(list(&alice)[0].get("error").is_none());
        // Two tries can be told apart.
        assert_ne!(list(&alice)[0]["id"], shown["id"]);
        // One that stops on its own does not look busy for ever.
        drop(start().unwrap());
        assert_eq!(state(), "failed");
    }

    #[test]
    fn a_move_is_forgotten_when_its_owner_says_so() {
        let (alice, eve) = (OwnerId::new("forget-alice"), OwnerId::new("forget-eve"));
        let forget = json!({"forget": "ahp-session:/s"});
        let count = |owner: &OwnerId, params: &Value| {
            let listed = list(owner, params).unwrap();
            listed.as_array().unwrap().len()
        };
        let going = Progress::start(&alice, "ahp-session:/s", "mac", true).unwrap();
        assert_eq!(count(&alice, &forget), 1, "it goes on");
        going.end(&Err(unfinished(&ToolError::Sdk {
            sdk_kind: "x".into(),
            message: "no".into(),
        })));
        assert_eq!(count(&eve, &forget), 0);
        assert_eq!(count(&alice, &json!({})), 1);
        assert_eq!(count(&alice, &forget), 0);
        assert_eq!(count(&alice, &json!({})), 0);
    }

    #[tokio::test]
    async fn a_session_that_is_offered_again_is_not_unfinished() {
        let log = Log::default();
        let respond = |step: &str| match step {
            "receive" => Some(Err(CONFLICT)),
            step => plain(step),
        };
        let mut from = side("from", &log, respond).await;
        let mut to = side("to", &log, respond).await;
        let owner = OwnerId::new("offered again");
        let start = || Progress::start(&owner, "ahp-session:/s", "mac", true).unwrap();
        start().end(&Err(unfinished(&ToolError::Sdk {
            sdk_kind: "x".into(),
            message: "no".into(),
        })));
        let progress = start();
        let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
        progress.end(&moved);
        assert_eq!(list(&owner, &json!({})).unwrap()[0]["state"], "failed");
    }

    #[tokio::test]
    async fn what_is_copied_is_counted() {
        let log = Log::default();
        let respond = |step: &str| match step {
            "offer" => Some(Ok(json!({
                "manifest": {
                    "move": "m", "chats": [{"agentSession": "a", "title": "Mine"}],
                    "files": [{"size": 0}, {"size": MOVE_PART_BYTES + 5}],
                },
            }))),
            step => plain(step),
        };
        let mut from = side("from", &log, respond).await;
        let mut to = side("to", &log, respond).await;
        let owner = OwnerId::new("counted");
        let progress = Progress::start(&owner, "ahp-session:/s", "mac", false).unwrap();
        let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
        progress.end(&moved);
        let shown = &list(&owner, &json!({})).unwrap()[0];
        assert_eq!(shown["total_bytes"], MOVE_PART_BYTES + 5);
        assert_eq!(shown["copied_bytes"], shown["total_bytes"]);
        assert_eq!(
            (&shown["title"], &shown["from"]),
            (&json!("Mine"), &json!("mac"))
        );
    }
}
