//! Hearing about changes to stored files: what every adapter passes on to the
//! apps that show them.

use std::sync::Arc;
use std::time::Duration;

use labby_auth::{VerifiedIdentity, auth_context::VerifiedOAuthGrant};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::Instant;

use super::resource_ops::split_path;
use super::{FileStashService, ResourceTarget, authorize_owner, search_key};
use crate::access::{AccessRuntime, AuthorityCeiling};
use crate::dispatch::error::ToolError;
use crate::file_stash::{FileStashStatus, PrincipalId, Reader, StashChange, StashTold};

/// One save can change several files, and an app that is told reads its whole
/// list again, so changes this close together are told as one.
const LIST_PAUSE: Duration = Duration::from_secs(1);
/// Pause before asking again whether a caller may hear of changes.
const ASK_AGAIN: Duration = Duration::from_secs(1);
/// How many times in a row the answer must be no. A lookup that fails can also
/// say no, and so can one while someone's rights are being edited.
const REFUSALS: u32 = 3;
/// How many times to ask when there is no answer.
const ASKS: u32 = 30;
/// Time after which the rights of a listener that hears nothing are looked up.
const RIGHTS_LAST: Duration = Duration::from_mins(5);

/// What a listener is told. Never what a file holds, only that it is time to
/// read again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StashNews {
    /// The file at this address holds something else, is described
    /// differently, or can be read no more.
    Updated(String),
    /// The caller's list of files is another one.
    Listed,
    /// Some changes went by unheard, so anything can be another one.
    Missed,
}

/// Who listens, and in which Stash. The rights are looked up again for each
/// change and every few minutes, since a listener can stay for long.
pub(crate) struct StashCaller {
    pub(crate) identity: VerifiedIdentity,
    pub(crate) ceiling: AuthorityCeiling,
    /// The consent behind an OAuth token, which can be withdrawn.
    pub(crate) grant: Option<VerifiedOAuthGrant>,
    pub(crate) owner_kind: Option<String>,
    pub(crate) owner_id: Option<String>,
}

impl StashCaller {
    async fn principal(&self, access: &AccessRuntime) -> Result<PrincipalId, ToolError> {
        if let Some(grant) = &self.grant {
            match grant.is_current().await {
                Ok(true) => {}
                Ok(false) => return Err(super::service_error("not_found", "sign-in is over")),
                Err(_) => {
                    return Err(super::service_error(
                        "service_unavailable",
                        "sign-in could not be checked",
                    ));
                }
            }
        }
        let authorized = authorize_owner(
            access,
            self.identity.clone(),
            self.ceiling.clone(),
            self.owner_kind.as_deref(),
            self.owner_id.as_deref(),
            "stash.resources.read",
        )
        .await?;
        authorized
            .validate_before_commit()
            .await
            .map_err(super::map_principal_resolution)?;
        Ok((*authorized).clone())
    }
}

/// The changes one caller may hear of, as they happen.
pub(crate) struct StashListener {
    access: Arc<AccessRuntime>,
    reader: Reader,
    caller: StashCaller,
    changes: broadcast::Receiver<StashTold>,
    /// Whom the caller acted for when last asked.
    known: Option<PrincipalId>,
    /// When to ask that again.
    rights_due: Instant,
    /// When to tell that the list changed, if it did.
    list_due: Option<Instant>,
    /// What the last [`StashNews::Updated`] was about.
    last: Option<Arc<StashChange>>,
}

impl FileStashService {
    /// Listen from now on. What changed before is the caller's to read.
    pub(crate) fn listener(&self, caller: StashCaller) -> StashListener {
        StashListener {
            access: Arc::clone(&self.access_runtime),
            reader: self.reader.clone(),
            caller,
            changes: self.runtime.changes().listen(),
            known: None,
            rights_due: Instant::now() + RIGHTS_LAST,
            list_due: None,
            last: None,
        }
    }

    /// Refuse a caller that could hear nothing: one without rights, or any while
    /// this Labby's Stash does not work.
    pub(crate) async fn check_listener(&self, caller: &StashCaller) -> Result<(), ToolError> {
        caller.principal(&self.access_runtime).await?;
        match self.runtime.status().await {
            FileStashStatus::Ready | FileStashStatus::Recovering => Ok(()),
            FileStashStatus::Blocked(_) | FileStashStatus::Shutdown => Err(super::service_error(
                "service_unavailable",
                "File Stash is unavailable",
            )),
        }
    }
}

impl StashListener {
    /// Whether the caller may still hear of changes.
    pub(crate) async fn admitted(&mut self) -> bool {
        self.principal().await.is_some()
    }

    /// Whom the caller acts for now, or `None` once they may hear nothing more.
    async fn principal(&mut self) -> Option<&PrincipalId> {
        let mut refusals = 0;
        for _ in 0..ASKS {
            match self.caller.principal(&self.access).await {
                Ok(principal) => {
                    self.rights_due = Instant::now() + RIGHTS_LAST;
                    return Some(self.known.insert(principal));
                }
                Err(error)
                    if matches!(error.kind(), "not_found" | "forbidden" | "invalid_param") =>
                {
                    refusals += 1;
                    if refusals == REFUSALS {
                        return None;
                    }
                }
                Err(_) => refusals = 0,
            }
            tokio::time::sleep(ASK_AGAIN).await;
        }
        None
    }

    /// Whether the last file this told of is, or was, at `target`, or in it or
    /// below it.
    pub(crate) fn told_of(&self, target: &ResourceTarget) -> bool {
        let (Some(change), Some(principal)) = (&self.last, &self.known) else {
            return false;
        };
        let principal = principal.as_str();
        let places = change.places_of(principal);
        match target {
            ResourceTarget::File(file_id) => *file_id == change.file_id,
            ResourceTarget::Shared => change.shared_with(principal),
            // The top lists two folders that are always there.
            ResourceTarget::Root => false,
            ResourceTarget::Tree(path) if path.is_empty() => !places.is_empty(),
            ResourceTarget::Tree(path) => places.iter().any(|(folder, name)| {
                // A file answers to its name in any case, a folder only to its own.
                let (wanted_folder, wanted_name) = split_path(path);
                if folder == wanted_folder && search_key(name) == search_key(wanted_name) {
                    return true;
                }
                let at = if folder.is_empty() {
                    name.clone()
                } else {
                    format!("{folder}/{name}")
                };
                at.strip_prefix(path.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            }),
        }
    }

    /// The next news, or `None` once the caller may hear nothing more.
    pub(crate) async fn next(&mut self) -> Option<StashNews> {
        loop {
            let due = self.list_due.unwrap_or(self.rights_due);
            let change = tokio::select! {
                change = self.changes.recv() => change,
                () = tokio::time::sleep_until(due) => {
                    self.principal().await?;
                    if self.list_due.take().is_some() {
                        return Some(StashNews::Listed);
                    }
                    continue;
                }
            };
            match change {
                Ok(Some(change)) => {
                    // Most changes are other people's: ask about no rights then.
                    let reader = self.reader.clone();
                    let concerns =
                        |principal: &PrincipalId| change.concerns(principal.as_str(), &reader);
                    if !self.known.as_ref().is_none_or(concerns) {
                        continue;
                    }
                    if !concerns(self.principal().await?) {
                        continue;
                    }
                    if change.relisted {
                        self.list_due
                            .get_or_insert_with(|| Instant::now() + LIST_PAUSE);
                    }
                    let uri = change.uri();
                    self.last = Some(change);
                    return Some(StashNews::Updated(uri));
                }
                Ok(None) | Err(RecvError::Lagged(_)) => {
                    self.list_due = None;
                    self.principal().await?;
                    return Some(StashNews::Missed);
                }
                Err(RecvError::Closed) => return None,
            }
        }
    }
}
