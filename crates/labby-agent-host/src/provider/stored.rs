//! The chats an agent has on this machine, whoever started them, archived ones
//! included.
//!
//! Plain ACP `session/list` leaves archived chats out. Both adapters list them
//! with their `sessionIndex` extension, for a client that declares it. That
//! declaration also changes how an adapter runs chats, so a process of its own
//! does this, and runs none.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::process::{AdapterProcess, Follow, Lease};
use super::{
    AcpProviderRuntime, HISTORY_LOADED_METHOD, HISTORY_STARTED_METHOD, RouteGuard, managed,
    split_account,
};
use crate::{
    AccountLaunch, AgentHostError, OwnerId, ProviderKind, Result, SessionId, StoredSession,
};

/// How long the process waits for the next question. It keeps what it read, so
/// a page after the first takes a moment and not a new look at every chat.
const KEEP: Duration = Duration::from_secs(60);
/// How long an answer may take. The first reads every chat the agent has.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// The extension's object in a `_meta`.
const EXTENSION: &str = "/_meta/jetbrains/air";

/// Which stored chats to read.
#[derive(Debug, Clone, Copy)]
pub enum StoredChatQuery<'a> {
    /// The next ones, last used first. An agent can give fewer than `limit`.
    Page {
        /// Where the page before ended.
        cursor: Option<&'a str>,
        /// The most to give.
        limit: usize,
    },
    /// A page for the live session list, without starting an ACP adapter.
    Outside {
        /// Codex lists the archive separately.
        archived: bool,
        /// From the previous page.
        cursor: Option<&'a str>,
        /// Maximum rows.
        limit: usize,
    },
    /// Those with these ids. One that the agent does not have is left out.
    Ids(&'a [String]),
}

/// What the agent reports about a session outside this host.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatStatus {
    /// A writer has the session open.
    Running,
    /// The agent needs input or approval.
    Waiting,
    /// The last turn finished successfully.
    Done,
    /// The last turn failed or was interrupted.
    Failed,
    /// The agent supplied no conclusive status.
    #[default]
    Unknown,
}

/// A chat as its agent lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredChat {
    /// The agent's own id for it.
    pub id: String,
    /// The folder it runs in.
    pub folder: PathBuf,
    /// Its title, if the agent has one.
    pub title: Option<String>,
    /// When it was last used, if the agent says.
    pub updated_at: Option<jiff::Timestamp>,
    /// The agent has it in its archive.
    pub archived: bool,
    /// Observed state, independent of the archive flag.
    pub status: ChatStatus,
}

/// Some of the chats an agent has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredChats {
    /// The chats.
    pub chats: Vec<StoredChat>,
    /// Where the next page starts, if there is one.
    pub next_cursor: Option<String>,
}

/// Declare the extension in the client capabilities.
pub(super) fn declare(initialize: &mut Value) {
    initialize["clientCapabilities"]["_meta"]["jetbrains"]["air"] =
        json!({"version": 1, "capabilities": ["sessionIndex"]});
}

/// Whether a process that [`declare`] was sent to offers a part of the extension.
fn offers(process: &AdapterProcess, name: &str) -> bool {
    let offered = process.initialize_result().and_then(|init| {
        let offered = init.pointer(&format!("{EXTENSION}/capabilities"))?;
        Some(offered.as_array()?.iter().any(|one| one == name))
    });
    offered == Some(true)
}

impl AcpProviderRuntime {
    /// A process that [`declare`] is sent to.
    async fn lister(&self, provider: ProviderKind, account: &AccountLaunch) -> Result<Lease> {
        let (mut key, _) = split_account(provider, account);
        key.lists = true;
        self.process(key).await
    }

    /// `_session/unarchive`, for an agent without ACP's `session/unarchive`.
    pub(super) async fn unarchive_stored(&self, session: StoredSession<'_>) -> Result<bool> {
        // Claude opens a chat whether it is archived or not.
        if session.provider != ProviderKind::Codex {
            return Ok(false);
        }
        let lease = self.lister(session.provider, session.account).await?;
        let process = Arc::clone(lease.process());
        let taken = if offers(&process, "sessionArchive") {
            let params = json!({"sessionId": session.id});
            let taken = managed(&process, "_session/unarchive", params).await;
            taken.map(|_| true)
        } else {
            Ok(false)
        };
        drop(lease);
        self.stop_if_idle(&process).await;
        taken
    }

    /// `_session/read`: the whole history, without opening the session.
    pub(super) async fn replay_stored(
        &self,
        session: StoredSession<'_>,
        id: &SessionId,
        owner: &OwnerId,
    ) -> Result<bool> {
        let (key, _) = self.session_process(session.provider, session.account, session.options)?;
        let lease = self.process(key).await?;
        let process = Arc::clone(lease.process());
        let told = self.replay_from(&process, session.id, id, owner).await;
        drop(lease);
        self.stop_if_idle(&process).await;
        told
    }

    async fn replay_from(
        &self,
        process: &AdapterProcess,
        provider_session_id: &str,
        id: &SessionId,
        owner: &OwnerId,
    ) -> Result<bool> {
        let reads = process.initialize_result();
        let reads = reads.and_then(|init| init.pointer("/_meta/sessionRead/supported").cloned());
        if reads != Some(json!(true)) {
            return Ok(false);
        }
        // It goes on there, so what it says now would soon be old.
        if process.is_held_elsewhere(provider_session_id).await {
            return Err(AgentHostError::HeldElsewhere);
        }
        if !process.register(provider_session_id, id.clone(), owner.clone()) {
            return Err(AgentHostError::Conflict(format!(
                "adapter session {provider_session_id} is already open"
            )));
        }
        let _route = RouteGuard {
            process,
            provider_session_id,
            session_id: id,
            armed: true,
        };
        self.history_marker(id, HISTORY_STARTED_METHOD, json!({"unopened": true}))
            .await;
        let params = Map::from_iter([("sessionId".to_owned(), json!(provider_session_id))]);
        let reading = self.load(process, "_session/read", id, provider_session_id, params);
        let limit = self.config.open_timeout;
        if let Ok(read) = tokio::time::timeout(limit, reading).await {
            return read.map(|_| true);
        }
        self.history_marker(id, HISTORY_LOADED_METHOD, json!({"failed": true}))
            .await;
        Err(AgentHostError::Provider(format!(
            "the {} agent did not tell the history within {} s; open the chat again",
            process.provider().as_str(),
            limit.as_secs()
        )))
    }

    pub(super) async fn read_stored_chats(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        query: StoredChatQuery<'_>,
    ) -> Result<StoredChats> {
        let (method, params) = match query {
            StoredChatQuery::Outside {
                cursor,
                limit,
                archived,
            } => {
                return self
                    .outside(provider, account, cursor, limit, archived, None)
                    .await;
            }
            StoredChatQuery::Page { cursor, limit } => {
                let list = json!({"limit": limit, "archived": "all"});
                let mut params = json!({"_meta": {"jetbrains": {"air": {"list": list}}}});
                if let Some(cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                ("session/list", params)
            }
            StoredChatQuery::Ids(ids) => ("_session/batch_get", json!({"sessionIds": ids})),
        };
        let lease = self.lister(provider, account).await?;
        let process = lease.process();
        if !(offers(process, "sessionIndex") && offers(process, "sessionBatchGet")) {
            return Err(AgentHostError::Unavailable(format!(
                "the {} adapter on this machine cannot list its archived chats; update it and try again",
                provider.as_str()
            )));
        }
        let asked = process.request(method, params, Follow::Nothing);
        let answer = tokio::time::timeout(ANSWER_TIMEOUT, asked)
            .await
            .unwrap_or_else(|_| {
                Err(AgentHostError::Unavailable(format!(
                    "the {} adapter did not answer within {} seconds about its chats; try again",
                    provider.as_str(),
                    ANSWER_TIMEOUT.as_secs()
                )))
            });
        // The last lease to go stops the process.
        drop(tokio::spawn(async move {
            tokio::time::sleep(KEEP).await;
            drop(lease);
        }));
        read(provider, &answer?)
    }
}

fn read(provider: ProviderKind, answer: &Value) -> Result<StoredChats> {
    let Some(rows) = answer["sessions"].as_array() else {
        return Err(AgentHostError::Provider(format!(
            "the {} adapter answered without a list of chats",
            provider.as_str()
        )));
    };
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let chat = |row: &Value| {
        Some(StoredChat {
            id: text(&row["sessionId"]).filter(|id| !id.is_empty())?,
            // An import says so of one without.
            folder: text(&row["cwd"]).unwrap_or_default().into(),
            title: text(&row["title"]).filter(|title| !title.is_empty()),
            // The index keeps nanoseconds, which end in the year 2262.
            updated_at: row["updatedAt"]
                .as_str()
                .and_then(|at| at.parse::<jiff::Timestamp>().ok())
                .filter(|at| i64::try_from(at.as_nanosecond()).is_ok()),
            status: ChatStatus::Unknown,
            archived: row.pointer(&format!("{EXTENSION}/archived")) == Some(&json!(true)),
        })
    };
    let chats: Vec<StoredChat> = rows.iter().filter_map(chat).collect();
    if chats.len() < rows.len() {
        tracing::warn!(
            surface = "agent_host",
            action = "stored_chats",
            provider = provider.as_str(),
            left_out = rows.len() - chats.len(),
            "the agent listed chats without an id; leaving them out"
        );
    }
    Ok(StoredChats {
        chats,
        next_cursor: text(&answer["nextCursor"]),
    })
}
