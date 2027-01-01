//! `GET /v1/stash/changes`: an app that shows a person's files hears when to
//! read them again. The messages are MCP's own, those of `subscriptions/listen`
//! on `/mcp`. Here they also cover files that are off for agents, which do not
//! exist over MCP.

use std::convert::Infallible;
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use labby_auth::auth_context::VerifiedOAuthGrant;
use rmcp::model::{
    ResourceListChangedNotification, ResourceUpdatedNotification, ResourceUpdatedNotificationParam,
    ServerNotification,
};

use super::*;
use crate::dispatch::file_stash::{StashCaller, StashNews};

/// Time after which a stream ends and the app opens another, so that a sign-in
/// that is over does not keep one open.
const STREAM_LIFE: Duration = Duration::from_mins(15);
/// Most streams open at a time, of everyone and of one sign-in.
const MAX_STREAMS: usize = 512;
const MAX_STREAMS_EACH: usize = 32;

/// Who has a stream open now, once for each.
#[derive(Default)]
pub(crate) struct StashListeners(Mutex<Vec<VerifiedIdentity>>);

/// One open stream, for as long as this is kept.
struct Seat(Arc<StashListeners>, VerifiedIdentity);

impl StashListeners {
    fn seated(&self) -> std::sync::MutexGuard<'_, Vec<VerifiedIdentity>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take(self: &Arc<Self>, who: VerifiedIdentity) -> Option<Seat> {
        let mut seated = self.seated();
        let own = seated.iter().filter(|one| **one == who).count();
        if seated.len() >= MAX_STREAMS || own >= MAX_STREAMS_EACH {
            return None;
        }
        seated.push(who.clone());
        Some(Seat(Arc::clone(self), who))
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut seated = self.0.seated();
        if let Some(index) = seated.iter().position(|one| *one == self.1) {
            seated.swap_remove(index);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnerQuery {
    owner_kind: Option<String>,
    owner_id: Option<String>,
}

pub(super) async fn changes(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    grant: Option<axum::Extension<VerifiedOAuthGrant>>,
    crate::api::extract::Query(owner): crate::api::extract::Query<OwnerQuery>,
) -> Result<Response, ApiError> {
    observe_api("stash.changes", None, None, false, async {
        let (header_kind, header_id) = selected_owner_headers(&headers);
        let kind = owner.owner_kind.as_deref().or(header_kind);
        let id = owner.owner_id.as_deref().or(header_id);
        let Some(axum::Extension(identity)) = identity else {
            return Err(stable("not_found"));
        };
        let caller = StashCaller {
            identity: identity.clone(),
            ceiling: ceiling(auth.as_ref()),
            grant: grant.map(|grant| grant.0),
            owner_kind: kind.map(str::to_owned),
            owner_id: id.map(str::to_owned),
        };
        let stash = service(&state);
        // Asked here too, so that a caller without rights is refused instead of
        // getting a stream that says nothing.
        stash.check_listener(&caller).await?;
        let seat = state
            .stash_listeners
            .take(identity)
            .ok_or_else(|| stable("rate_limited"))?;
        let listener = stash.listener(caller);
        let over = tokio::time::Instant::now() + STREAM_LIFE;
        // First of all, have the app read what changed while nobody listened.
        let news = futures::stream::unfold(
            (
                listener,
                seat,
                state.stopping.clone(),
                Some(StashNews::Missed),
            ),
            move |(mut listener, seat, stopping, first)| async move {
                let news = match first {
                    Some(first) => first,
                    None => tokio::select! {
                        news = listener.next() => news?,
                        () = stopping.cancelled() => return None,
                        () = tokio::time::sleep_until(over) => return None,
                    },
                };
                Some((message(news), (listener, seat, stopping, None)))
            },
        );
        let mut response = Sse::new(news)
            .keep_alive(KeepAlive::default())
            .into_response();
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        // nginx would otherwise hold messages back to fill its buffer.
        response
            .headers_mut()
            .insert("x-accel-buffering", HeaderValue::from_static("no"));
        Ok(response)
    })
    .await
}

fn message(news: StashNews) -> Result<Event, Infallible> {
    let notification = match news {
        StashNews::Updated(uri) => ServerNotification::ResourceUpdatedNotification(
            ResourceUpdatedNotification::new(ResourceUpdatedNotificationParam::new(uri)),
        ),
        // No app says here which files it shows, so this covers them all.
        StashNews::Listed | StashNews::Missed => {
            ServerNotification::ResourceListChangedNotification(
                ResourceListChangedNotification::default(),
            )
        }
    };
    let mut body = serde_json::json!(notification);
    body["jsonrpc"] = "2.0".into();
    Ok(Event::default().data(body.to_string()))
}
