//! What `subscriptions/listen` tells about Stash files.

use std::time::Duration;

use rmcp::RoleServer;
use rmcp::service::RequestContext;

use super::selected_stash_owner;
use crate::dispatch::file_stash::{
    ResourceTarget, StashCaller, StashListener, StashNews, parse_stash_uri,
};
use crate::mcp::context::verified_identity_from_extensions;
use crate::mcp::peers::NotificationTarget;
use crate::mcp::server::LabMcpServer;

/// Most Stash files one subscription listens for. Others are left out of its
/// acknowledgment.
const MAX_FILES: usize = 256;
/// What `uri` names, if it can be listened to: a file by its ID, and with the
/// filesystems extension on also a file or folder by its path.
fn listened(uri: &str) -> Option<ResourceTarget> {
    if let Ok(file_id) = parse_stash_uri(uri) {
        return Some(ResourceTarget::File(file_id));
    }
    crate::mcp::resource_operations::is_enabled()
        .then(|| ResourceTarget::parse(uri).ok())
        .flatten()
        // The top is two folders that are always there, so it never changes.
        .filter(|target| !matches!(target, ResourceTarget::Root))
}

/// Pause before a caller without rights in the Stash is looked up again.
const NO_RIGHTS: Duration = Duration::from_mins(5);

impl LabMcpServer {
    /// Whether this route can tell about changes to Stash files at all.
    /// Whether a caller may hear of a given file is asked for each change.
    pub(crate) fn stash_changes_served(&self) -> bool {
        self.transport_label == "http"
            && self.file_stash_caller_bound()
            && self.route_scope.exposes_resources()
            && self.service_visible_on_mcp("stash")
            && self.file_stash_runtime.is_served()
    }

    /// Whether `uri` may be listened to beside `taken` others, which it then
    /// counts toward. The answer is the same for a file that does not exist and
    /// one that is not the caller's.
    pub(crate) fn take_stash_uri(&self, uri: &str, taken: &mut usize) -> bool {
        let free = *taken < MAX_FILES && self.stash_changes_served() && listened(uri).is_some();
        *taken += usize::from(free);
        free
    }

    /// Hear of changes from now on, if `target` listens for any the Stash makes.
    pub(crate) fn listen_to_stash(
        &self,
        context: &RequestContext<RoleServer>,
        target: &NotificationTarget,
    ) -> Option<StashListener> {
        let wanted = target.wants_resource_list_changed()
            || target
                .resource_subscriptions()
                .iter()
                .any(|uri| listened(uri).is_some());
        if !wanted || !self.stash_changes_served() || !self.file_stash_resources_visible(context) {
            return None;
        }
        let (kind, id) = selected_stash_owner(Some(&context.meta)).ok()?;
        let (kind, id) = self
            .route_stash_owner(kind.as_deref(), id.as_deref())
            .ok()?;
        Some(
            self.file_stash_service().listener(StashCaller {
                identity: verified_identity_from_extensions(&context.extensions)?.clone(),
                ceiling: self.authority_ceiling(context).ok()?,
                grant: context
                    .extensions
                    .get::<axum::http::request::Parts>()
                    .and_then(|parts| parts.extensions.get())
                    .cloned(),
                owner_kind: kind.map(str::to_owned),
                owner_id: id.map(str::to_owned),
            }),
        )
    }
}

/// Pass the Stash's news on to `target`. Returns only when some could not be
/// handed over: its stream has to end then, so that the client opens another.
/// A caller without rights is silent here, and the stream stays for its other
/// news.
pub(crate) async fn tell_stash_changes(
    listener: Option<StashListener>,
    target: &NotificationTarget,
) {
    let Some(mut listener) = listener else {
        return std::future::pending().await;
    };
    // A client that comes back may have missed a change to its files, and one
    // could have happened since this subscription was acknowledged: have it read
    // them again. Lists it reads itself when it opens a subscription, as with
    // every other source of list changes here.
    let mut lists = false;
    loop {
        if !listener.admitted().await {
            lists = true;
            tokio::time::sleep(NO_RIGHTS).await;
            continue;
        }
        if !pass_on(&StashNews::Missed, &listener, target, lists).await {
            return;
        }
        while let Some(told) = listener.next().await {
            if !pass_on(&told, &listener, target, true).await {
                return;
            }
        }
        // Who gets rights back sees another list, too.
        lists = true;
    }
}

/// Hand one piece of news over, and unless `lists` nothing about the list.
/// Says whether that worked.
async fn pass_on(
    news: &StashNews,
    listener: &StashListener,
    target: &NotificationTarget,
    lists: bool,
) -> bool {
    let files: &[String] = target.resource_subscriptions();
    let updated: std::collections::BTreeSet<&String> = match news {
        StashNews::Updated(_) => files
            .iter()
            .filter(|file| listened(file).is_some_and(|target| listener.told_of(&target)))
            .collect(),
        StashNews::Listed => std::collections::BTreeSet::new(),
        StashNews::Missed => files
            .iter()
            .filter(|file| listened(file).is_some())
            .collect(),
    };
    for uri in updated {
        if !handed_over(target.notify_resource_updated(uri)).await {
            return false;
        }
    }
    !lists
        || matches!(news, StashNews::Updated(_))
        || !target.wants_resource_list_changed()
        || handed_over(target.notify_resource_list_changed()).await
}

pub(crate) async fn handed_over(notice: impl Future<Output = Result<(), ()>>) -> bool {
    let timeout = crate::config::resolved_catalog_notification_timeout();
    matches!(tokio::time::timeout(timeout, notice).await, Ok(Ok(())))
}
