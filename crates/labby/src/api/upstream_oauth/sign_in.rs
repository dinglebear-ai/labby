//! `GET /auth/upstream/sign-in/{id}`: where a sign-in link opens.
//!
//! The link's id alone signs in nobody. The browser must belong to the person
//! whose credential it renews, or to an administrator for the gateway's own.
//! Only then does the server's own authorization start, and the browser moves
//! on to it.

use axum::{
    body::Body,
    extract::{Extension, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::Response,
    routing::get,
};
use labby_auth::VerifiedIdentity;
use labby_auth::pages::{OAuthPage, consent, response};
use labby_gateway::gateway::sign_in::{SIGN_IN_PATH, SignInState};
use tracing::{info, warn};

use super::{BrowserOwner, browser, browser_owner};
use crate::api::oauth::AuthContext;
use crate::api::route_registry::{RouteAuth, RouteDescriptor, RouteGroup};
use crate::api::services::gateway::require_platform_authority;
use crate::api::state::AppState;
use crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;

const NOT_STARTED: &str = "Sign-in Not Started";

pub(crate) fn descriptor() -> RouteDescriptor {
    RouteDescriptor::new(
        "GET",
        "/auth/upstream/sign-in/{id}",
        "sign_in",
        "upstream_oauth",
        RouteAuth::BrowserSession,
    )
    .feature("gateway")
    .when("mounted only when bearer or OAuth authentication is configured")
}

pub(crate) fn routes() -> RouteGroup {
    RouteGroup::empty().route(descriptor(), get(sign_in))
}

async fn sign_in(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Extension(auth): Extension<AuthContext>,
    identity: Option<Extension<VerifiedIdentity>>,
    headers: HeaderMap,
) -> Response {
    let Some(manager) = state.gateway_manager.clone() else {
        return browser::expired();
    };
    let Some(target) = manager.sign_in_target(&id) else {
        return browser::expired();
    };
    let upstream = target.upstream;
    if target.state == SignInState::Done {
        return response(
            StatusCode::OK,
            OAuthPage::Success,
            "Already Signed In",
            &format!("{upstream} is signed in. You can close this page and go back to your app."),
        );
    }
    if target.subject == SHARED_GATEWAY_OAUTH_SUBJECT {
        let authority = require_platform_authority(
            &state,
            Some(&auth),
            identity.as_ref().map(|identity| &identity.0),
            "gateway.oauth.start",
        )
        .await;
        let allowed = match authority {
            Ok(authority) => authority.validate_before_external_effect().await,
            Err(error) => Err(error),
        };
        if let Err(error) = allowed {
            warn!(
                surface = "api",
                service = "upstream_oauth",
                action = "sign_in",
                upstream = %upstream,
                kind = error.kind(),
                "sign-in link opened without the authority to renew a shared credential"
            );
            return response(
                StatusCode::FORBIDDEN,
                OAuthPage::Error,
                NOT_STARTED,
                &format!(
                    "{upstream} uses one sign-in for this whole Labby, and only an administrator can renew it. Sign in to Labby as an administrator, then open the link again."
                ),
            );
        }
    } else {
        match browser_owner(
            &state,
            &manager,
            &upstream,
            &target.subject,
            Some(auth),
            &headers,
        )
        .await
        {
            BrowserOwner::Same => {}
            BrowserOwner::AddressChanged => return browser::address_changed(&upstream),
            BrowserOwner::Other => {
                return browser::explain_account(&state, &headers, &upstream, &target.subject)
                    .await;
            }
        }
    }
    let begun =
        crate::dispatch::gateway::oauth::begin_authorization(&manager, &upstream, &target.subject)
            .await
            .map_err(|error| error.kind().to_owned())
            .and_then(|begun| {
                url::Url::parse(&begun.authorization_url)
                    .map_err(|_| "invalid_authorization_url".into())
            });
    match begun {
        Ok(url) => {
            info!(
                surface = "api",
                service = "upstream_oauth",
                action = "sign_in",
                upstream = %upstream,
                "upstream authorization started from a sign-in link"
            );
            browser::handover(&url)
        }
        Err(kind) => {
            warn!(
                surface = "api",
                service = "upstream_oauth",
                action = "sign_in",
                upstream = %upstream,
                kind,
                "upstream authorization could not start from a sign-in link"
            );
            response(
                StatusCode::BAD_GATEWAY,
                OAuthPage::Error,
                NOT_STARTED,
                &format!(
                    "{upstream} did not answer as its sign-in needs. Open the link again in a moment. If that keeps happening, ask whoever runs this Labby."
                ),
            )
        }
    }
}

/// Turn the API's answer to a browser that is not signed in to Labby into a
/// page. With a Google login the browser goes there by itself; this is for the
/// rest, above all a Labby whose web app is opened with its token.
pub(crate) async fn explain_login(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let answer = next.run(request).await;
    let html = answer
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/html"));
    if html
        || !matches!(
            answer.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        )
    {
        return answer;
    }
    if answer.status() == StatusCode::FORBIDDEN {
        return response(
            StatusCode::FORBIDDEN,
            OAuthPage::Error,
            NOT_STARTED,
            "The account signed in to Labby in this browser may not do this. Sign in to Labby with the account your app uses, then open the link again.",
        );
    }
    // The button matters: a browser that came from another site leaves the
    // cookie of a token login out until it moves on from a page of Labby's own.
    let again = path
        .rsplit_once('/')
        .and_then(|(_, id)| sign_in_url(state.auth_config.as_deref()?, id));
    let Some(again) = again else {
        return browser::expired();
    };
    let mut page = consent(
        "Sign In to Labby First",
        "This link works in a browser that is signed in to Labby. Sign in to Labby in another tab if you have not, then continue here.",
        &again,
    );
    *page.status_mut() = StatusCode::UNAUTHORIZED;
    page
}

/// The address of the link ID, or of [`SIGN_IN_PATH`] itself for none.
pub(crate) fn sign_in_url(config: &labby_auth::config::AuthConfig, id: &str) -> Option<url::Url> {
    config.browser_url(&format!("{SIGN_IN_PATH}{id}"))
}
