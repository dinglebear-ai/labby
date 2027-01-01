//! Opening a public link: which steps a visitor still has to take, and the file
//! once they have taken them all. The visitor is a stranger throughout.

use super::*;
use crate::file_stash::{PendingVisit, PublicLink, Visit};

/// How long a browser that passed a step keeps it.
pub(crate) const PASSED_SECONDS: i64 = 8 * 60 * 60;
/// How long one use lasts, so that a reload or a broken download is no new one.
pub(crate) const USE_SECONDS: i64 = 15 * 60;
/// How long a finished sign-in waits for its browser.
const RETURN_SECONDS: i64 = 2 * 60;
/// Visitors share downloads among themselves, never the owner's own.
const VISITORS: &str = "\0public-links";

/// What a visitor's browser says it did, as signed values.
#[derive(Debug, Default)]
pub(crate) struct Passed {
    pub(crate) password: Option<String>,
    pub(crate) domain: Option<String>,
    pub(crate) used: Option<String>,
}

/// What is left to do before the file opens.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct StillNeeds {
    pub(crate) sign_in: bool,
    pub(crate) password: bool,
    pub(crate) one_use: bool,
}

impl StillNeeds {
    pub(crate) const fn nothing(self) -> bool {
        !self.sign_in && !self.password && !self.one_use
    }
}

/// A live link whose owner may still use the stash.
pub(crate) struct Visited {
    pub(crate) link: PublicLink,
    pub(crate) needs: StillNeeds,
    owner: PrincipalId,
    _lease: crate::access::ActiveFileStashPrincipalLease,
}

/// Values for the visitor's browser after an unlock.
pub(crate) struct Unlocked {
    pub(crate) password: Option<String>,
    pub(crate) used: Option<String>,
}

impl Visited {
    /// The file's name, for a visitor who may know it: after the password and
    /// the sign-in, or before them when the owner said so.
    pub(crate) fn name(&self) -> Option<&str> {
        let known = self.link.show_name || !(self.needs.sign_in || self.needs.password);
        known.then_some(self.link.display_name.as_str())
    }

    pub(crate) fn size(&self) -> String {
        confirm::size_label(self.link.size_bytes)
    }

    /// How long the link still works, such as "6 days", if it ends.
    pub(crate) fn time_left(&self) -> Option<String> {
        let (link, file) = (self.link.expires_at, self.link.file_expires_at);
        let ends = link.into_iter().chain(file).min()?;
        Some(time_left(ends - crate::file_stash::unix_now()))
    }

    /// How often the link can still be opened, if that is limited.
    pub(crate) fn uses_left(&self) -> Option<u32> {
        let most = self.link.max_uses?;
        Some(most.saturating_sub(self.link.uses))
    }
}

/// Rounded, so that a link made a moment ago for a week has 7 days.
fn time_left(seconds: i64) -> String {
    let seconds = u32::try_from(seconds.max(60)).unwrap_or(u32::MAX);
    let unit = match seconds {
        84_600.. => 86_400,
        3_570.. => 3_600,
        _ => 60,
    };
    let rounded = seconds.saturating_add(unit / 2) / unit * unit;
    public_links::duration_label(rounded)
}

impl FileStashService {
    /// Find the link at `slug` and what this visitor still has to do. A link
    /// that is used up is gone for everyone but those who are using it.
    pub(crate) async fn visit(&self, slug: &str, passed: &Passed) -> Result<Visited, ToolError> {
        let (store, _) = self.stores().await?;
        let link = store
            .public_link(slug.to_ascii_lowercase())
            .await
            .map_err(map_error)?;
        let (owner, lease) = self
            .access_runtime
            .resolve_active_file_stash_recipient(link.owner_principal_id.clone())
            .await
            .map_err(map_principal_resolution)?;
        let lacks = |visit, value: &Option<String>| {
            !value
                .as_deref()
                .is_some_and(|value| store.check_visit(visit, &link.link_id, "", value))
        };
        let needs = StillNeeds {
            sign_in: !link.email_domains.is_empty() && lacks(Visit::Domain, &passed.domain),
            password: link.password_hash.is_some() && lacks(Visit::Password, &passed.password),
            one_use: link.max_uses.is_some() && lacks(Visit::Use, &passed.used),
        };
        if needs.one_use && link.max_uses.is_some_and(|most| link.uses >= most) {
            return Err(map_error(FileStashStoreError::NotFound));
        }
        Ok(Visited {
            link,
            needs,
            owner,
            _lease: lease,
        })
    }

    /// Take the steps a form can take: the password, then one use. `None` means
    /// the password was wrong.
    pub(crate) async fn unlock(
        &self,
        visited: &Visited,
        password: Option<&str>,
    ) -> Result<Option<Unlocked>, ToolError> {
        let Visited { link, needs, .. } = visited;
        if needs.sign_in {
            return Err(map_error(FileStashStoreError::NotFound));
        }
        let (store, _) = self.stores().await?;
        let mut unlocked = Unlocked {
            password: None,
            used: None,
        };
        if let (true, Some(hash)) = (needs.password, &link.password_hash) {
            if !self.runtime.visits().may_try(&link.link_id) {
                return Err(service_error(
                    "rate_limited",
                    "too many wrong passwords; try again in 10 minutes",
                ));
            }
            let given = password.unwrap_or_default().to_owned();
            if given.len() > 256 || !public_links::passwords::matches(given, hash.clone()).await? {
                return Ok(None);
            }
            self.runtime.visits().try_was_right(&link.link_id);
            unlocked.password =
                Some(store.sign_visit(Visit::Password, &link.link_id, "", PASSED_SECONDS));
        }
        if needs.one_use {
            store
                .use_public_link(link.link_id.clone())
                .await
                .map_err(map_error)?;
            unlocked.used = Some(store.sign_visit(Visit::Use, &link.link_id, "", USE_SECONDS));
        }
        Ok(Some(unlocked))
    }

    /// The file behind a link with nothing left to do.
    pub(crate) async fn open_visited(
        &self,
        visited: &Visited,
    ) -> Result<(FileView, OpenedBlob), ToolError> {
        if !visited.needs.nothing() {
            return Err(map_error(FileStashStoreError::NotFound));
        }
        let opened = self
            .open_as(&visited.owner, &visited.link.file_id, None, false, VISITORS)
            .await?;
        // The link may have been turned off while the file was opened.
        let (store, _) = self.stores().await?;
        let now = store
            .public_link(visited.link.slug.clone())
            .await
            .map_err(map_error)?;
        if now.link_id != visited.link.link_id {
            return Err(map_error(FileStashStoreError::NotFound));
        }
        Ok(opened)
    }

    /// Remember a visitor who goes to sign in. `false` when there are too many.
    pub(crate) fn keep_visitor(&self, state: String, visit: PendingVisit) -> bool {
        self.runtime.visits().keep_sign_in(state, visit)
    }

    pub(crate) fn returning_visitor(&self, state: &str) -> Option<PendingVisit> {
        self.runtime.visits().take_sign_in(state)
    }

    /// What a visitor brings back to the link after signing in with an address
    /// at `domain`, or `None` when the link is not for that domain.
    pub(crate) async fn admit_visitor(
        &self,
        visit: &PendingVisit,
        domain: Option<&str>,
    ) -> Result<Option<String>, ToolError> {
        let (store, _) = self.stores().await?;
        let link = store
            .public_link(visit.slug.clone())
            .await
            .map_err(map_error)?;
        let allowed = link.link_id == visit.link_id
            && domain.is_some_and(|domain| link.email_domains.iter().any(|one| one == domain));
        Ok(allowed.then(|| {
            store.sign_visit(Visit::SignedIn, &link.link_id, &visit.nonce, RETURN_SECONDS)
        }))
    }

    /// Turn what `admit_visitor` gave into the browser's own proof. `nonce` is
    /// the cookie of the browser that started the sign-in.
    pub(crate) async fn welcome_visitor(
        &self,
        link: &PublicLink,
        nonce: &str,
        proof: &str,
    ) -> Result<Option<String>, ToolError> {
        let (store, _) = self.stores().await?;
        Ok(store
            .check_visit(Visit::SignedIn, &link.link_id, nonce, proof)
            .then(|| store.sign_visit(Visit::Domain, &link.link_id, "", PASSED_SECONDS)))
    }
}

#[cfg(test)]
#[path = "visiting_tests.rs"]
mod tests;
