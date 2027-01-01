//! Telling a waiting agent that a file landed, so that a handoff needs no
//! checking over and over. A watch names a folder of one stash and the inbox
//! of the agent that asked; every file saved or moved there sends that inbox
//! one notice.

use super::*;
#[cfg(feature = "gateway")]
use crate::dispatch::codemode_notices::{NoticeLevel, NoticeProducer, NoticeStore, PublishNotice};
#[cfg(feature = "gateway")]
use crate::file_stash::{StillAllowed, WatchRefused, covers};

const DEFAULT_WATCH_SECONDS: u64 = 3_600;
const MAX_WATCH_SECONDS: u64 = 86_400;
/// A notice waits for its reader this long at most, and never past its watch.
const MAX_NOTICE_SECONDS: u64 = 3_600;
/// Who the notices are from, as the reader sees it.
const SOURCE: &str = "labby.stash";
/// The longest notice the inbox takes.
const MAX_MESSAGE_BYTES: usize = 384;
/// Room for a folder and for a filename in a notice. With the words around
/// them, the size and the ID, the message stays within `MAX_MESSAGE_BYTES`.
const FOLDER_BYTES: usize = 120;
const NAME_BYTES: usize = 170;

pub(super) const WATCH_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "folder",
        ty: "string",
        required: true,
        description: "Folder to watch, with the folders inside it; an empty string watches files in no folder",
    },
    ParamSpec {
        name: "valid_for_seconds",
        ty: "integer",
        required: false,
        description: "How long the watch lasts, from 1 to 86400; defaults to 3600",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

#[derive(Debug, Serialize)]
pub(crate) struct WatchView {
    pub watching: bool,
    pub folder: String,
    /// Unix seconds. Watch again before then to keep being told.
    pub expires_at: u64,
    /// Where the notices arrive: the caller's own notification inbox.
    pub inbox: String,
}

/// What agent notifications a stash service can use: the store that notices
/// go to, and the inbox of the caller if it has one.
#[cfg(feature = "gateway")]
#[derive(Clone, Default)]
pub(super) struct Notices {
    store: Option<NoticeStore>,
    inbox: Option<(String, StillAllowed)>,
}

fn notifications_off() -> ToolError {
    service_error(
        "service_unavailable",
        "stash.watch needs agent notifications, which are off on this Labby",
    )
}

impl FileStashService {
    /// Send notices about landed files through `store`, unless it is off.
    #[cfg(feature = "gateway")]
    pub(crate) fn with_notices(mut self, store: &NoticeStore) -> Self {
        self.notices.store = store.is_enabled().then(|| store.clone());
        self
    }

    /// Name the caller's own notification inbox, taken from its authenticated
    /// connection and never from its parameters. `still_allowed` asks anew
    /// whether that caller may watch the stash it selected.
    #[cfg(feature = "gateway")]
    pub(crate) fn with_inbox(mut self, inbox: String, still_allowed: StillAllowed) -> Self {
        self.notices.inbox = Some((inbox, still_allowed));
        self
    }

    /// Tell the caller's inbox about every file that lands in `folder` of
    /// `owner`'s stash, or in a folder inside it, for a while.
    #[cfg(feature = "gateway")]
    pub(super) fn watch(
        &self,
        owner: &PrincipalId,
        folder: &str,
        valid_for: Option<u64>,
    ) -> Result<WatchView, ToolError> {
        let folder = normalize_folder(folder)?;
        let valid_for = valid_for.unwrap_or(DEFAULT_WATCH_SECONDS);
        if !(1..=MAX_WATCH_SECONDS).contains(&valid_for) {
            return Err(invalid_because(
                "valid_for_seconds",
                format!("must be from 1 to {MAX_WATCH_SECONDS}"),
            ));
        }
        if self.notices.store.is_none() {
            return Err(notifications_off());
        }
        // Only a caller with an inbox can be told anything. The web and plain
        // HTTP have none.
        let Some((inbox, still_allowed)) = self.notices.inbox.clone() else {
            return Err(invalid_because(
                "action",
                "stash.watch works only from an agent's MCP connection, where notices can reach the agent",
            ));
        };
        let now = unix_millis()? / 1_000;
        let expires_at = now + valid_for;
        self.runtime
            .watches()
            .watch(
                owner.as_str(),
                &folder,
                &inbox,
                still_allowed,
                now,
                expires_at,
            )
            .map_err(|refused| {
                service_error(
                    "quota_exceeded",
                    match refused {
                        WatchRefused::OwnerFull => {
                            "this stash already has 16 watches; wait for one to end"
                        }
                        WatchRefused::Full => {
                            "this Labby already holds 256 stash watches; try again later"
                        }
                    },
                )
            })?;
        Ok(WatchView {
            watching: true,
            folder,
            expires_at,
            inbox,
        })
    }

    /// Without agent notifications there is nobody to tell.
    #[cfg(not(feature = "gateway"))]
    pub(super) fn watch(
        &self,
        _owner: &PrincipalId,
        _folder: &str,
        _valid_for: Option<u64>,
    ) -> Result<WatchView, ToolError> {
        Err(notifications_off())
    }

    /// Tell whoever watches its folder that `file_id` was saved in `owner`'s
    /// stash. Call it once the save is sure to stay. It never waits and never
    /// fails: the telling happens on its own, after the save has answered.
    pub(crate) fn announce_landed(&self, owner: &PrincipalId, file_id: &str) {
        self.announce(owner, file_id, None);
    }

    /// Like `announce_landed`, for a file that was moved out of folder `from`.
    /// A watch that already covered the file where it was is not told again.
    pub(crate) fn announce_moved(&self, owner: &PrincipalId, file_id: &str, from: Option<String>) {
        self.announce(owner, file_id, from);
    }

    /// The folder `file_id` is in before a move, if anyone watches this stash
    /// and so needs to know. A stash nobody watches is not read for it.
    pub(super) async fn folder_before_move(
        &self,
        owner: &PrincipalId,
        file_id: &str,
    ) -> Option<String> {
        if !self.watched(owner) {
            return None;
        }
        self.metadata(owner, file_id)
            .await
            .ok()
            .map(|file| file.folder)
    }

    #[cfg(feature = "gateway")]
    fn watched(&self, owner: &PrincipalId) -> bool {
        self.notices.store.is_some()
            && unix_millis()
                .is_ok_and(|now| self.runtime.watches().any(owner.as_str(), now / 1_000))
    }

    #[cfg(not(feature = "gateway"))]
    #[allow(clippy::unused_self)]
    const fn watched(&self, _owner: &PrincipalId) -> bool {
        false
    }

    #[cfg(feature = "gateway")]
    fn announce(&self, owner: &PrincipalId, file_id: &str, from: Option<String>) {
        let Some(store) = self.notices.store.clone() else {
            return;
        };
        if !self.watched(owner) {
            return;
        }
        let (service, owner, file_id) = (self.clone(), owner.clone(), file_id.to_owned());
        let task = tokio::spawn(async move {
            service
                .tell_watchers(&store, &owner, &file_id, from.as_deref())
                .await;
        });
        #[cfg(test)]
        self.runtime.watches().track(task);
        #[cfg(not(test))]
        drop(task);
    }

    #[cfg(not(feature = "gateway"))]
    #[allow(clippy::unused_self)]
    fn announce(&self, _owner: &PrincipalId, _file_id: &str, _from: Option<String>) {}

    #[cfg(feature = "gateway")]
    async fn tell_watchers(
        &self,
        store: &NoticeStore,
        owner: &PrincipalId,
        file_id: &str,
        from: Option<&str>,
    ) {
        // Read as the owner the watch was made for: a watcher only ever hears
        // of files of that same stash.
        let Ok(file) = self.metadata(owner, file_id).await else {
            return;
        };
        let Ok(now) = unix_millis().map(|now| now / 1_000) else {
            return;
        };
        // Watchers are agents, for which a file that is off is not there.
        if !file.owned || !file.agent_access {
            return;
        }
        let message = landed_message(&file);
        let landing = ulid::Ulid::new();
        for watcher in self
            .runtime
            .watches()
            .watchers(owner.as_str(), &file.folder, now)
        {
            if from.is_some_and(|from| covers(&watcher.folder, from)) {
                continue;
            }
            // Who left the Team since, or lost their access, hears nothing.
            if !(watcher.still_allowed)().await {
                tracing::debug!(
                    file_id = %file.file_id,
                    "file stash watcher may not watch this stash any more"
                );
                continue;
            }
            let notice = PublishNotice {
                inbox_id: watcher.inbox,
                source: SOURCE.to_owned(),
                level: NoticeLevel::Info,
                message: message.clone(),
                // Times are whole seconds, and two saves can fall in one.
                dedupe_key: format!("landed:{landing}"),
                ttl_seconds: u32::try_from(watcher.remaining_seconds.clamp(1, MAX_NOTICE_SECONDS))
                    .unwrap_or(1),
            };
            let producer = NoticeProducer {
                actor: SOURCE.to_owned(),
                admin: true,
            };
            // Best effort. A full or busy inbox costs the watcher this notice,
            // never the saver the file. The filename stays out of the log.
            if let Err(error) = store.publish(producer, notice).await {
                tracing::debug!(
                    kind = error.kind(),
                    file_id = %file.file_id,
                    "file stash watcher was not told that a file landed"
                );
            }
        }
    }
}

/// What a watcher reads. Names are cleaned like the names in a question to a
/// person, and cut so that the whole message fits whatever they hold.
fn landed_message(file: &FileView) -> String {
    let place = if file.folder.is_empty() {
        "your stash, in no folder".to_owned()
    } else {
        format!("your stash folder {}", clipped(&file.folder, FOLDER_BYTES))
    };
    let message = format!(
        "A file landed in {place}: {} ({}). Its ID is {}.",
        clipped(&file.display_name, NAME_BYTES),
        confirm::size_label(file.size_bytes),
        file.file_id
    );
    debug_assert!(message.len() <= MAX_MESSAGE_BYTES);
    message
}

/// `name` cleaned and quoted for a reader, in at most `most` bytes.
fn clipped(name: &str, most: usize) -> String {
    const CUT: &str = "…";
    let shown = confirm::shown(name);
    if shown.len() <= most {
        return shown;
    }
    let whole = shown.trim_matches('"').trim_end_matches(CUT);
    let room = most.saturating_sub(CUT.len() + 2);
    let mut end = 0;
    for (start, character) in whole.char_indices() {
        if start + character.len_utf8() > room {
            break;
        }
        end = start + character.len_utf8();
    }
    format!("\"{}{CUT}\"", &whole[..end])
}

#[cfg(all(test, feature = "gateway", target_os = "linux"))]
mod tests;
