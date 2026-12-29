//! Chats that an agent has on this machine from outside Labby: list them, and
//! add chosen ones as sessions.
//!
//! Adding a chat writes its row in the index. Its agent is not started, and the
//! agent's own files are neither read here nor changed. The first message
//! resumes it, as with any session after a restart.

use std::collections::hash_map::Entry;
use std::sync::Arc;

use serde::Serialize;

use super::{Host, Inner, Unnamed, run_session};
use crate::host::{Mapper, dispatchable};
use crate::provider::{AcpProviderRuntime, ChatStatus, StoredChat, StoredChatQuery, StoredChats};
use crate::{
    AccountId, AccountLaunch, AccountResolver, AgentHostError, OwnerId, ProviderKind,
    ProviderRuntime, Result, SessionExtras, SessionId, SessionRecord, SessionStore,
};

/// The most chats in one page or one import.
pub const MAX_CHATS: usize = 200;

/// A chat of an agent, and the session it is in Labby, if it is in one.
#[derive(Debug, Clone, Serialize)]
pub struct ListedChat {
    /// The agent's own id for it.
    pub id: String,
    /// The agent.
    pub agent: ProviderKind,
    /// The folder it runs in.
    pub folder: std::path::PathBuf,
    /// Whether that folder is still there. Without it the agent cannot start.
    pub folder_exists: bool,
    /// Its title, if the agent has one.
    pub title: Option<String>,
    /// When it was last used, if the agent says.
    pub updated_at: Option<jiff::Timestamp>,
    /// The agent has it in its archive.
    pub archived: bool,
    /// Current state when discovered outside the host.
    pub status: ChatStatus,
    /// The AHP URI of the session it is in.
    pub session: Option<String>,
}

/// Some of the chats of an agent, last used first.
#[derive(Debug, Clone, Serialize)]
pub struct ChatPage {
    /// The chats. It can be fewer than asked for, also none, with more to come.
    pub chats: Vec<ListedChat>,
    /// Where the next page starts, if there is one.
    pub next_cursor: Option<String>,
}

/// Why a chat was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Skipped {
    /// The agent does not have it.
    NotFound,
    /// It is a session of the caller's already.
    AlreadyHere,
    /// The agent does not know which folder it ran in.
    NoFolder,
    /// Its session is being removed from Labby.
    Leaving,
    /// The agent makes a session for someone else, or failed to when this chat
    /// was last used, and this could be it.
    Busy,
}

/// What became of one chat of an import.
#[derive(Debug, Clone, Serialize)]
pub struct ImportedChat {
    /// The agent's own id for it.
    pub id: String,
    /// The AHP URI of the session it is in now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Why it was not added. `None` when it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Skipped>,
    /// The same in words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ImportedChat {
    fn skipped(id: String, why: Skipped, session: Option<String>) -> Self {
        let message = match why {
            Skipped::NotFound => {
                "the agent has no such chat on this machine; list its chats again".to_owned()
            }
            Skipped::AlreadyHere => "this chat is in Labby already".to_owned(),
            Skipped::NoFolder => {
                "the agent does not say which folder this chat ran in, so it could not be opened"
                    .to_owned()
            }
            Skipped::Leaving => {
                "this chat is just being removed from Labby; try again in a moment".to_owned()
            }
            Skipped::Busy => {
                "the agent was starting a session for someone else, and this chat could be that one; try again in a moment".to_owned()
            }
        };
        Self {
            id,
            session,
            skipped: Some(why),
            message: Some(message),
        }
    }
}

impl<S, P, A, M> Host<S, P, A, M>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    /// The chats the agent has under the machine's own login. One that is a
    /// session of another owner is left out.
    pub async fn list_chats(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<ChatPage> {
        self.chats(
            owner,
            provider,
            account,
            StoredChatQuery::Page { cursor, limit },
            limit,
        )
        .await
    }

    /// Machine sessions for the combined list. Exclude chats already represented
    /// by a Labby session, including further chats in the same session.
    pub async fn outside_chats(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        cursor: Option<&str>,
        limit: usize,
        archived: bool,
    ) -> Result<ChatPage> {
        self.chats(
            owner,
            provider,
            account,
            StoredChatQuery::Outside {
                cursor,
                limit,
                archived,
            },
            limit,
        )
        .await
    }

    async fn chats(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        query: StoredChatQuery<'_>,
        limit: usize,
    ) -> Result<ChatPage> {
        if !(1..=MAX_CHATS).contains(&limit) {
            return Err(AgentHostError::InvalidRequest(format!(
                "limit must be from 1 to {MAX_CHATS}"
            )));
        }
        let inner = &self.inner;
        let account = machine_account(inner, owner, provider, account).await?;
        let outside = matches!(query, StoredChatQuery::Outside { .. });
        let stored = inner
            .provider
            .stored_chats(provider, &account, query)
            .await?;
        // Before the index is read: a session that has its id since is there.
        let unnamed = inner.dispatcher.lock().unnamed_of_others(owner, provider);
        let mut chats = Vec::with_capacity(stored.chats.len());
        for chat in stored.chats {
            let session = match held(inner, owner, provider, &chat.id).await? {
                Held::Free if unnamed.iter().any(|one| one.can_be(chat.updated_at)) => continue,
                Held::Own(_) | Held::Leaving if outside => continue,
                Held::Free | Held::Leaving => None,
                Held::Own(session) => Some(session),
                Held::Other => continue,
            };
            chats.push(ListedChat {
                id: chat.id,
                agent: provider,
                folder_exists: tokio::fs::metadata(&chat.folder)
                    .await
                    .is_ok_and(|found| found.is_dir()),
                folder: chat.folder,
                title: chat.title,
                updated_at: chat.updated_at,
                archived: chat.archived,
                status: chat.status,
                session,
            });
        }
        Ok(ChatPage {
            chats,
            next_cursor: stored.next_cursor,
        })
    }

    /// Add the chats with these ids as sessions of `owner`. It can be repeated:
    /// a chat that is a session already is left as it is, so after an error the
    /// same ids can be sent again. Says for each id, in their order, what became
    /// of it.
    pub async fn import_chats(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        ids: Vec<String>,
    ) -> Result<Vec<ImportedChat>> {
        let different = ids.iter().collect::<std::collections::HashSet<_>>().len();
        let blank = ids.iter().any(|id| id.trim().is_empty());
        if blank || different != ids.len() || !(1..=MAX_CHATS).contains(&ids.len()) {
            return Err(AgentHostError::InvalidRequest(format!(
                "ids must be 1 to {MAX_CHATS} different chat ids"
            )));
        }
        let launch = machine_account(&self.inner, owner, provider, account).await?;
        let stored = self
            .inner
            .provider
            .stored_chats(provider, &launch, StoredChatQuery::Ids(&ids))
            .await?;
        self.add_chats(owner, provider, account, ids, stored).await
    }

    async fn add_chats(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        ids: Vec<String>,
        stored: StoredChats,
    ) -> Result<Vec<ImportedChat>> {
        let (inner, owner, account) = (Arc::clone(&self.inner), owner.clone(), account.clone());
        // Also to its end when the caller goes away: rows without their
        // sessions, or claims on chats, would be left.
        let import = async move { import(&inner, &owner, provider, &account, ids, stored).await };
        tokio::spawn(import)
            .await
            .map_err(|_| std::io::Error::other("the import broke off"))?
    }
}

impl<S: SessionStore + 'static, A: AccountResolver + 'static, M: Mapper<Arc<AcpProviderRuntime>>>
    Host<S, Arc<AcpProviderRuntime>, A, M>
{
    /// Continue one finished session using its original agent id and folder.
    pub async fn continue_chat(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        id: &str,
    ) -> Result<Vec<ImportedChat>> {
        let page = self
            .chat_history(owner, provider, account, id, None)
            .await?;
        if let Some(reason) = page["read_only_reason"].as_str() {
            return Err(AgentHostError::Conflict(reason.into()));
        }
        let launch = machine_account(&self.inner, owner, provider, account).await?;
        let stored = self
            .inner
            .provider
            .outside(provider, &launch, None, 1, false, Some(id))
            .await?;
        let [chat] = stored.chats.as_slice() else {
            return Err(AgentHostError::NotFound("outside chat".into()));
        };
        if chat.id != id || matches!(chat.status, ChatStatus::Running | ChatStatus::Waiting) {
            return Err(AgentHostError::Conflict(
                "This chat is in use elsewhere".into(),
            ));
        }
        self.add_chats(owner, provider, account, vec![id.into()], stored)
            .await
    }

    /// Read one machine history without opening a writable Labby session.
    pub async fn chat_history(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<serde_json::Value> {
        let inner = &self.inner;
        let account = machine_account(inner, owner, provider, account).await?;
        let missing = || AgentHostError::NotFound("outside chat".into());
        if !uuid::Uuid::try_parse(id).is_ok_and(|u| u.to_string() == id)
            || !matches!(held(inner, owner, provider, id).await?, Held::Free)
        {
            return Err(missing());
        }
        let history = inner
            .provider
            .history(provider, &account)
            .ok_or_else(missing)?;
        let page = inner.provider.outside_history(history, id, cursor).await?;
        let unnamed = inner.dispatcher.lock().unnamed_of_others(owner, provider);
        if !unnamed.is_empty() || !matches!(held(inner, owner, provider, id).await?, Held::Free) {
            return Err(missing());
        }
        Ok(page)
    }
}

/// The account's login, if it is the machine's own and `owner` may use it. Only
/// that one has chats from outside Labby.
async fn machine_account<S, P, A: AccountResolver, M>(
    inner: &Inner<S, P, A, M>,
    owner: &OwnerId,
    provider: ProviderKind,
    account: &AccountId,
) -> Result<AccountLaunch> {
    if !crate::accounts::is_machine_login(account) {
        return Err(AgentHostError::InvalidRequest(
            "only the account that uses this machine's own login has chats from outside Labby; pick that one, or add it".into(),
        ));
    }
    let accounts = &inner.accounts;
    accounts.resolve(owner, provider, Some(account)).await
}

/// Whose session an agent's chat is.
enum Held {
    Free,
    /// The caller's, with the session that shows it.
    Own(String),
    /// The caller's, but on its way out.
    Leaving,
    Other,
}

async fn held<S: SessionStore, P, A, M>(
    inner: &Inner<S, P, A, M>,
    owner: &OwnerId,
    provider: ProviderKind,
    id: &str,
) -> Result<Held> {
    let record = inner.store.find_by_provider_session(provider, id).await?;
    let former = inner.store.former_owner(provider, id).await?;
    let coming = super::super::moving::comes_with(inner, provider, id).await;
    let core = inner.dispatcher.lock();
    let holder = match record {
        Some(record) => Some((dispatchable::session_uri(record.id.as_str()), record.owner)),
        // One that a client is just resuming has no row yet.
        // Nor has one that is on its way here from another Labby.
        None => (core.resumed.get(&(provider, id.to_owned())).cloned())
            .or_else(|| coming.map(|one| (dispatchable::session_uri(one.id.as_str()), one.owner))),
    };
    Ok(match holder {
        // Labby let go of it, and what is in it is still that person's.
        None if former.is_some_and(|by| &by != owner) => Held::Other,
        None => Held::Free,
        Some((uri, by)) if &by == owner && core.is_disposing(&uri) => Held::Leaving,
        Some((uri, by)) if &by == owner => Held::Own(core.shown_in(&uri)),
        Some(_) => Held::Other,
    })
}

async fn import<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    owner: &OwnerId,
    provider: ProviderKind,
    account: &AccountId,
    ids: Vec<String>,
    stored: StoredChats,
) -> Result<Vec<ImportedChat>>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let began = std::time::Instant::now();
    // One at a time: a chat that another import claims can still turn out not
    // to be written.
    let _writing = inner.importing.lock().await;
    let known: std::collections::HashSet<String> =
        stored.chats.iter().map(|chat| chat.id.clone()).collect();
    let mut readers = std::collections::HashSet::new();
    for chat in &stored.chats {
        if inner.store.only_reads(&chat.id).await? {
            readers.insert(chat.id.clone());
        }
    }
    let mut sessions = Vec::new();
    let mut no_folder = std::collections::HashSet::new();
    let mut busy = std::collections::HashSet::new();
    let mut coming = std::collections::HashSet::new();
    for id in &known {
        let comes = super::super::moving::comes_with(inner, provider, id).await;
        coming.extend(comes.map(|_| id.clone()));
    }
    {
        // Claimed under the lock that a client's own resume checks, so the two
        // cannot both take a chat.
        let mut core = inner.dispatcher.lock();
        let unnamed = core.unnamed_of_others(owner, provider);
        for chat in stored.chats {
            let could_be = |one: &Unnamed| one.until.is_none() || one.can_be(chat.updated_at);
            if unnamed.iter().any(could_be) {
                busy.insert(chat.id);
                continue;
            }
            let key = (provider, chat.id.clone());
            if coming.contains(&chat.id) {
                // It is left to the move.
            } else if !chat.folder.is_absolute() {
                no_folder.insert(chat.id);
            } else if let Entry::Vacant(free) = core.resumed.entry(key) {
                let read_only = readers.contains(&chat.id);
                let (mut record, mut extras) = session(owner, provider, account, chat);
                record.read_only = read_only;
                extras.read_only = read_only;
                let uri = dispatchable::session_uri(record.id.as_str());
                free.insert((uri, owner.clone()));
                sessions.push((record, extras));
            }
        }
    }
    let written = inner.store.add_sessions(sessions.clone()).await;
    let queues = {
        let mut core = inner.dispatcher.lock();
        let added = written.as_ref().ok();
        let is_added = |id: &SessionId| added.is_some_and(|added| added.contains(id));
        sessions.retain(|(record, _)| {
            let added = is_added(&record.id);
            if !added && let Some(id) = record.provider_session_id.clone() {
                core.resumed.remove(&(provider, id));
            }
            added
        });
        core.hydrate(sessions.clone())
    };
    written?;
    for (uri, jobs) in queues {
        tokio::spawn(run_session(Arc::downgrade(inner), uri, jobs));
    }

    let mut added: std::collections::HashMap<String, String> = sessions
        .into_iter()
        .filter_map(|(record, _)| {
            let uri = dispatchable::session_uri(record.id.as_str());
            Some((record.provider_session_id?, uri))
        })
        .collect();
    let count = added.len();
    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        results.push(if let Some(session) = added.remove(&id) {
            ImportedChat {
                id,
                session: Some(session),
                skipped: None,
                message: None,
            }
        } else if no_folder.contains(&id) {
            ImportedChat::skipped(id, Skipped::NoFolder, None)
        } else {
            // Another owner's is not told apart from one that is not there.
            match held(inner, owner, provider, &id).await? {
                Held::Own(session) => {
                    ImportedChat::skipped(id, Skipped::AlreadyHere, Some(session))
                }
                Held::Leaving => ImportedChat::skipped(id, Skipped::Leaving, None),
                Held::Free if busy.contains(&id) => ImportedChat::skipped(id, Skipped::Busy, None),
                // Such as one that a client was just resuming, in vain.
                Held::Free if known.contains(&id) => {
                    return Err(AgentHostError::Conflict(
                        "one of these chats was in use until just now; send the same ids again"
                            .into(),
                    ));
                }
                Held::Free | Held::Other => ImportedChat::skipped(id, Skipped::NotFound, None),
            }
        });
    }
    let skipped = |why| {
        results
            .iter()
            .filter(|one| one.skipped == Some(why))
            .count()
    };
    tracing::info!(
        surface = "agent_host",
        action = "import_chats",
        provider = provider.as_str(),
        %account,
        added = count,
        already_here = skipped(Skipped::AlreadyHere),
        not_found = skipped(Skipped::NotFound),
        no_folder = skipped(Skipped::NoFolder),
        leaving = skipped(Skipped::Leaving),
        busy = skipped(Skipped::Busy),
        elapsed_ms = began.elapsed().as_millis(),
        "added chats from outside Labby"
    );
    Ok(results)
}

/// A chat of an agent as a session. The agent does not say when it began, so
/// that is taken to be when it was last used.
fn session(
    owner: &OwnerId,
    provider: ProviderKind,
    account: &AccountId,
    chat: StoredChat,
) -> (SessionRecord, SessionExtras) {
    let at = chat.updated_at.unwrap_or_else(jiff::Timestamp::now);
    let record = SessionRecord {
        id: SessionId::new(uuid::Uuid::new_v4().to_string()),
        owner: owner.clone(),
        provider,
        account: Some(account.clone()),
        provider_session_id: Some(chat.id),
        working_directories: vec![chat.folder],
        title: chat.title,
        created_at: at,
        updated_at: at,
        read_only: false,
    };
    // Both, so that the agent is not told to archive it again.
    let extras = SessionExtras {
        archived: chat.archived,
        agent_archived: chat.archived,
        unopened: true,
        ..SessionExtras::default()
    };
    (record, extras)
}
