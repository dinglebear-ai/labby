//! Which browser may finish a personal sign-in, and what the others are told.
//!
//! The authorization server returns to the gateway's address, but the Labby
//! session cookie exists only where browser logins land, which can be another
//! host. A browser without the right session is handed there once, asked to log
//! in once, and otherwise told which account the sign-in belongs to.

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use labby_auth::config::MAX_LOGIN_RETURN_BYTES;
use labby_auth::pages::{OAuthPage, response};
use tracing::warn;

use super::CallbackQuery;
use crate::api::state::AppState;
use crate::dispatch::agent_host::peers::Filed;

const CALLBACK_PATH: &str = "/auth/upstream/callback";

/// How far this browser has come. It only ever moves forward, so a browser
/// that keeps no cookie, or a proxy that rewrites the host, cannot loop.
const MOVED: &str = "moved";
const LOGGED_IN: &str = "logged_in";

/// The answer for a browser that is not the one that started `owner`'s sign-in.
/// The pending sign-in is left as it was.
pub(super) async fn redirect_or_explain(
    state: &AppState,
    query: &CallbackQuery,
    headers: &HeaderMap,
    upstream: &str,
    owner: &str,
) -> Response {
    let step = query.labby_step.as_deref();
    if let (Some(auth), Some(code), None) = (&state.oauth_state, &query.code, &query.error) {
        let config = &auth.config;
        let signed_in = super::callback_subject(state, None, headers).await.is_ok();
        let resume = |step: &str| {
            let mut url = config.browser_url(CALLBACK_PATH)?;
            url.query_pairs_mut()
                .append_pair("code", code)
                .append_pair("state", &query.state)
                .append_pair("labby_step", step);
            if let Some(issuer) = &query.iss {
                url.query_pairs_mut().append_pair("iss", issuer);
            }
            Some(url)
        };
        if step.is_none()
            && let Some(url) = resume(MOVED)
            && !arrived_at(headers, &url)
        {
            return handover(&url);
        }
        if step != Some(LOGGED_IN)
            && !signed_in
            && let Some(back) = resume(LOGGED_IN)
            && let Some(mut login) = config.browser_url(&config.login_path)
        {
            let back = &back[url::Position::BeforePath..];
            // The login would drop a longer address and strand the browser.
            if back.len() <= MAX_LOGIN_RETURN_BYTES {
                login.query_pairs_mut().append_pair("return_to", back);
                return handover(&login);
            }
        }
    }
    explain(state, query, headers, upstream, owner).await
}

async fn explain(
    state: &AppState,
    query: &CallbackQuery,
    headers: &HeaderMap,
    upstream: &str,
    owner: &str,
) -> Response {
    warn!(
        surface = "api",
        service = "upstream_oauth",
        action = "callback",
        upstream,
        kind = "browser_not_owner",
        "personal oauth callback opened in a browser without the caller's session"
    );
    let title = "Sign-in Not Finished";
    if query.error.is_some() {
        return response(
            StatusCode::UNAUTHORIZED,
            OAuthPage::Error,
            title,
            &format!("Access to {upstream} was not approved. Start it again from your app."),
        );
    }
    explain_account(state, headers, upstream, owner).await
}

/// Which account a sign-in to UPSTREAM needs, and which one is here.
pub(super) async fn explain_account(
    state: &AppState,
    headers: &HeaderMap,
    upstream: &str,
    owner: &str,
) -> Response {
    let title = "Sign-in Not Finished";
    let needed = owner_email(state, owner)
        .await
        .unwrap_or_else(|| "the account that started it".into());
    match browser_account(state, headers).await {
        Some(current) => response(
            StatusCode::FORBIDDEN,
            OAuthPage::Error,
            title,
            &format!(
                "This sign-in to {upstream} belongs to {needed}, but this browser is signed in to Labby as {current}. Sign in to Labby as {needed}, then open the link again. If it has run out, start it again from your app."
            ),
        ),
        None => response(
            StatusCode::UNAUTHORIZED,
            OAuthPage::Error,
            title,
            &format!(
                "This sign-in to {upstream} needs a browser that is signed in to Labby as {needed}. Sign in to Labby, then open the link again. If it has run out, start it again from your app."
            ),
        ),
    }
}

/// A sign-in that is unknown, used or older than its few minutes.
pub(super) fn expired() -> Response {
    response(
        StatusCode::UNAUTHORIZED,
        OAuthPage::Expired,
        "Sign-in Link Expired",
        "This sign-in link has run out or was already used. Start it again from your app.",
    )
}

/// The link's target changed while its sign-in was under way.
pub(super) fn address_changed(upstream: &str) -> Response {
    response(
        StatusCode::UNAUTHORIZED,
        OAuthPage::Error,
        "Sign-in Not Finished",
        &format!(
            "The address of {upstream} changed after this sign-in started. Start it again from your app."
        ),
    )
}

/// The addresses carry a one-time code, so they stay out of caches and referrers.
pub(super) fn handover(url: &url::Url) -> Response {
    let mut response = Redirect::to(url.as_str()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn arrived_at(headers: &HeaderMap, url: &url::Url) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|host| url::Url::parse(&format!("{}://{host}", url.scheme())).ok());
    host.is_some_and(|host| {
        host.host_str() == url.host_str()
            && host.port_or_known_default() == url.port_or_known_default()
    })
}

async fn owner_email(state: &AppState, owner: &str) -> Option<String> {
    let auth = state.oauth_state.as_ref()?;
    let (issuer, subject) = match Filed::parse(owner) {
        Some(filed) => (filed.issuer, filed.subject),
        None => (
            auth.inbound_provider_binding().identity_issuer,
            owner.to_owned(),
        ),
    };
    auth.store
        .current_verified_inbound_email(&issuer, &subject)
        .await
        .inspect_err(|error| warn!(kind = error.kind(), "sign-in owner lookup failed"))
        .ok()?
}

async fn browser_account(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let auth = state.oauth_state.as_ref()?;
    let session = labby_auth::session::read_cookie(headers, &auth.config.session_cookie_name)?;
    let session = auth.store.find_browser_session(&session).await.ok()??;
    Some(session.email.unwrap_or_else(|| "another account".into()))
}
