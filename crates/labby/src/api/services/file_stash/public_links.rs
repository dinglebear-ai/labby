//! `/s/{slug}`: a stash file for whoever has the address, after the steps its
//! owner asks for. A visitor never signs in to Labby itself: what they passed is
//! a signed cookie that only this link's address receives.

use super::*;
use crate::{
    dispatch::file_stash::{PASSED_SECONDS, Passed, USE_SECONDS, Visited},
    file_stash::PendingVisit,
};
use axum::{extract::Form, response::Redirect};
use labby_auth::{
    config::InboundProviderKind,
    pages::{
        SharedFileAbout, SharedFileGate, SharedFileNotice, shared_file_gate, shared_file_notice,
    },
    session::{append_set_cookie, read_cookie},
};

const PATH: &str = "/s/{slug}";
const SIGN_IN_PATH: &str = "/s/{slug}/sign-in";
const SIGNED_IN_PATH: &str = "/s/{slug}/signed-in";
const FORM_LIMIT: usize = 4 * 1024;

const PASSWORD_COOKIE: &str = "labby_share_password";
const DOMAIN_COOKIE: &str = "labby_share_domain";
const USE_COOKIE: &str = "labby_share_use";
const NONCE_COOKIE: &str = "labby_share_sign_in";

pub(crate) fn public_descriptors() -> Vec<RouteDescriptor> {
    [
        ("GET", PATH, "stash_public_open", "none_expected"),
        (
            "POST",
            PATH,
            "stash_public_unlock",
            "counts one use of a limited link",
        ),
        (
            "GET",
            SIGN_IN_PATH,
            "stash_public_sign_in",
            "starts a visitor's sign-in",
        ),
        (
            "GET",
            SIGNED_IN_PATH,
            "stash_public_signed_in",
            "none_expected",
        ),
    ]
    .into_iter()
    .map(|(method, path, handler, effects)| {
        RouteDescriptor::new(method, path, handler, "stash", RouteAuth::Public)
            .when("Linux; the address, with the limits its owner set, is the only credential")
            .private_no_store()
            .non_enumerating()
            .side_effects(effects)
    })
    .collect()
}

pub(crate) fn public_routes() -> RouteGroup {
    public_descriptors()
        .into_iter()
        .fold(RouteGroup::empty(), |group, descriptor| {
            let method = match (descriptor.method, descriptor.path.as_str()) {
                ("GET", PATH) => get(open),
                ("POST", PATH) => {
                    post(unlock).layer(axum::extract::DefaultBodyLimit::max(FORM_LIMIT))
                }
                ("GET", SIGN_IN_PATH) => get(sign_in),
                ("GET", SIGNED_IN_PATH) => get(signed_in),
                _ => unreachable!("descriptor and route table must stay aligned"),
            };
            group.route(descriptor, method)
        })
}

#[derive(Default, Deserialize)]
struct OpenQuery {
    /// Save the file instead of showing it.
    download: Option<String>,
    /// Set after a sign-in that this link does not accept.
    refused: Option<String>,
}

#[derive(Deserialize)]
struct SignedInQuery {
    #[serde(default)]
    proof: String,
    download: Option<String>,
}

#[derive(Default, Deserialize)]
struct UnlockForm {
    password: Option<String>,
}

fn passed(headers: &HeaderMap) -> Passed {
    Passed {
        password: read_cookie(headers, PASSWORD_COOKIE),
        domain: read_cookie(headers, DOMAIN_COOKIE),
        used: read_cookie(headers, USE_COOKIE),
    }
}

/// A cookie that goes back only to this link. `Lax` rather than `Strict`,
/// because people arrive from other sites, the sign-in among them.
fn cookie(address: &str, name: &str, value: &str, seconds: i64) -> String {
    let url = url::Url::parse(address).ok();
    let path = url.as_ref().map_or("/s", |url| url.path());
    let secure = url.as_ref().is_none_or(|url| url.scheme() == "https");
    format!(
        "{name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={seconds}{}",
        if secure { "; Secure" } else { "" }
    )
}

fn refused(error: &ToolError) -> Response {
    let (status, notice, title, message) = match error.kind() {
        "rate_limited" => (
            StatusCode::TOO_MANY_REQUESTS,
            SharedFileNotice::Locked,
            "Too many tries",
            "This link got too many wrong passwords. Try again in 10 minutes.",
        ),
        "busy" | "service_unavailable" => (
            StatusCode::SERVICE_UNAVAILABLE,
            SharedFileNotice::Busy,
            "Try again in a moment",
            "The file can’t be opened right now.",
        ),
        _ => (
            StatusCode::NOT_FOUND,
            SharedFileNotice::Ended,
            "This link doesn’t open anything",
            "It may have ended, been turned off, or been used up. Ask whoever sent it for a new one.",
        ),
    };
    shared_file_notice(status, notice, title, message)
}

/// The link's own address, still asking to save the file if the visitor did.
fn back_to(address: &str, download: bool) -> String {
    format!("{address}{}", if download { "?download=1" } else { "" })
}

/// The page for the visitor's next step. Its form goes back to the address the
/// visitor is on, `download` included.
fn gate(
    state: &AppState,
    address: &str,
    visited: &Visited,
    problem: Option<&str>,
    download: bool,
) -> Response {
    let needs = visited.needs;
    // Without one the sign-in itself says that it cannot start.
    let provider = state
        .oauth_state
        .as_deref()
        .map_or(InboundProviderKind::Oidc, |auth| {
            auth.inbound_provider.kind()
        });
    let sign_in = back_to(&format!("{address}/sign-in"), download);
    let times = match visited.uses_left() {
        Some(1) => "This link can be opened one more time.".to_owned(),
        Some(left) => format!("This link can be opened {left} more times."),
        None => String::new(),
    };
    let (message, gate) = if needs.sign_in {
        (
            "Sign in with your work account to open this file.",
            SharedFileGate::SignIn {
                href: &sign_in,
                provider,
            },
        )
    } else if needs.password {
        (
            "Enter the password you got with this link.",
            SharedFileGate::Open { password: true },
        )
    } else {
        (&*times, SharedFileGate::Open { password: false })
    };
    let time_left = visited.time_left();
    let about = SharedFileAbout {
        name: visited.name(),
        content_type: &visited.link.content_type,
        size: &visited.size(),
        time_left: time_left.as_deref(),
    };
    shared_file_gate(StatusCode::FORBIDDEN, &about, message, problem, gate)
}

async fn open(
    State(state): State<AppState>,
    DownloadTransport { method, peer }: DownloadTransport,
    Path(slug): Path<String>,
    Query(query): Query<OpenQuery>,
    headers: HeaderMap,
) -> Response {
    let started = std::time::Instant::now();
    let stash = service(&state);
    let head = method == Method::HEAD;
    let mut file_id = None;
    let opened: Result<Response, ToolError> = async {
        let visited = stash.visit(&slug, &passed(&headers)).await?;
        file_id = Some(visited.link.file_id.clone());
        if !visited.needs.nothing() {
            let address = stash.public_link_url(&visited.link.slug)?;
            let problem = (visited.needs.sign_in && query.refused.is_some())
                .then_some("That account can’t open this file. Try another one.");
            let download = query.download.is_some();
            return Ok(gate(&state, &address, &visited, problem, download));
        }
        send(
            &stash,
            &visited,
            query.download.is_some(),
            head,
            started,
            peer,
        )
        .await
    }
    .await;
    match opened {
        Ok(response) => response,
        Err(error) => {
            crate::dispatch::file_stash::observe_operation(
                "api",
                "stash.public_links.open",
                "error",
                file_id.as_deref(),
                None,
                None,
                false,
                u64::try_from(started.elapsed().as_millis())
                    .unwrap_or(u64::MAX)
                    .max(1),
                Some(error.kind()),
            );
            refused(&error)
        }
    }
}

async fn send(
    stash: &FileStashService,
    visited: &Visited,
    download: bool,
    head: bool,
    started: std::time::Instant,
    peer: Option<SocketAddr>,
) -> Result<Response, ToolError> {
    let (file, opened) = stash.open_visited(visited).await?;
    let mut response =
        attachment(opened, &file, head, started, peer).map_err(|error| error.error)?;
    let headers = response.headers_mut();
    headers.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let (false, Some(shown)) = (download, Shown::of(&file.content_type)) {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(shown.content_type),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(shown.policy),
        );
        if let Some(name) = headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("attachment"))
            .and_then(|name| HeaderValue::from_str(&format!("inline{name}")).ok())
        {
            headers.insert(header::CONTENT_DISPOSITION, name);
        }
    }
    Ok(response)
}

/// How a browser shows a file on Labby's own address without letting it act as
/// Labby. Every type that can hold script gets `sandbox`, which puts it on an
/// origin of its own with none of Labby's cookies or storage.
struct Shown {
    content_type: &'static str,
    policy: &'static str,
}

impl Shown {
    const STILL: &'static str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'none'; sandbox";
    /// A page runs its own scripts, and libraries it loads over HTTPS. Forms
    /// and script requests are blocked, and it has nothing of Labby to leak.
    const PAGE: &'static str = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' https:; style-src 'unsafe-inline' https:; img-src data: blob: https:; font-src data: https:; media-src data: blob: https:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'; sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox";
    /// Browsers refuse to show a PDF in a sandbox. Its viewer is the browser's
    /// own and keeps the file away from the page's origin.
    const PDF: &'static str = "frame-ancestors 'none'";

    /// `None` for a file that is saved instead of shown.
    fn of(content_type: &str) -> Option<Self> {
        let essence = content_type.split(';').next()?.trim().to_ascii_lowercase();
        let (content_type, policy) = match essence.as_str() {
            "image/png" => ("image/png", Self::STILL),
            "image/jpeg" => ("image/jpeg", Self::STILL),
            "image/gif" => ("image/gif", Self::STILL),
            "image/webp" => ("image/webp", Self::STILL),
            "image/avif" => ("image/avif", Self::STILL),
            "image/svg+xml" => ("image/svg+xml", Self::STILL),
            "application/pdf" => ("application/pdf", Self::PDF),
            "text/html" => ("text/html; charset=utf-8", Self::PAGE),
            "application/json" => ("text/plain; charset=utf-8", Self::STILL),
            text if text.starts_with("text/") => ("text/plain; charset=utf-8", Self::STILL),
            _ => return None,
        };
        Some(Self {
            content_type,
            policy,
        })
    }
}

async fn unlock(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<OpenQuery>,
    headers: HeaderMap,
    form: Result<Form<UnlockForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let stash = service(&state);
    let download = query.download.is_some();
    let unlocked = observe_api("stash.public_links.unlock", None, None, false, async {
        let form = form.map(|Form(form)| form).unwrap_or_default();
        let visited = stash.visit(&slug, &passed(&headers)).await?;
        crate::dispatch::file_stash::capture_observation_details(
            Some(&visited.link.file_id),
            None,
            None,
        );
        let address = stash.public_link_url(&visited.link.slug)?;
        if visited.needs.sign_in {
            return Ok(gate(&state, &address, &visited, None, download));
        }
        let Some(unlocked) = stash.unlock(&visited, form.password.as_deref()).await? else {
            return Ok(gate(
                &state,
                &address,
                &visited,
                Some("That password isn’t right."),
                download,
            ));
        };
        let mut response = Redirect::to(&back_to(&address, download)).into_response();
        for (name, value, seconds) in [
            (PASSWORD_COOKIE, unlocked.password, PASSED_SECONDS),
            (USE_COOKIE, unlocked.used, USE_SECONDS),
        ] {
            if let Some(value) = value {
                append_set_cookie(&mut response, &cookie(&address, name, &value, seconds));
            }
        }
        Ok(no_store(response))
    })
    .await;
    unlocked.unwrap_or_else(|error| refused(&error.error))
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

fn random() -> Result<String, ToolError> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|_| stable("service_unavailable").error)?;
    Ok(hex::encode(bytes))
}

async fn sign_in(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(slug): Path<String>,
    Query(query): Query<OpenQuery>,
    headers: HeaderMap,
) -> Response {
    let stash = service(&state);
    let download = query.download.is_some();
    let unavailable = || refused(&stable("service_unavailable").error);
    let visited = match stash.visit(&slug, &passed(&headers)).await {
        Ok(visited) => visited,
        Err(error) => return refused(&error),
    };
    let Ok(address) = stash.public_link_url(&visited.link.slug) else {
        return unavailable();
    };
    if !visited.needs.sign_in {
        return no_store(Redirect::to(&back_to(&address, download)).into_response());
    }
    let (Some(auth), Ok(nonce)) = (state.oauth_state.as_deref(), random()) else {
        return unavailable();
    };
    let (request, sign_in, provider) = match labby_auth::visitor::begin(auth, addr).await {
        Ok(started) => started,
        Err(error) => {
            tracing::warn!(kind = error.kind(), "public link sign-in did not start");
            return unavailable();
        }
    };
    let pending = PendingVisit {
        slug: visited.link.slug.clone(),
        link_id: visited.link.link_id.clone(),
        nonce: nonce.clone(),
        download,
        sign_in,
    };
    if !stash.keep_visitor(request, pending) {
        return unavailable();
    }
    let mut response = Redirect::to(provider.as_str()).into_response();
    append_set_cookie(&mut response, &cookie(&address, NONCE_COOKIE, &nonce, 600));
    no_store(response)
}

/// Take a sign-in callback that belongs to a public link. `None` leaves it to
/// Labby's own sign-in, which shares the address the provider knows.
pub(crate) async fn finish_visitor_sign_in(
    state: &AppState,
    addr: SocketAddr,
    query: &labby_auth::types::CallbackQuery,
) -> Option<Response> {
    let stash = service(state);
    let visit = stash.returning_visitor(&query.state)?;
    let auth = state.oauth_state.as_deref()?;
    let answered: Result<Response, ToolError> = async {
        let address = stash.public_link_url(&visit.slug)?;
        let domain = labby_auth::visitor::finish(auth, addr, &visit.sign_in, query)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(kind = error.kind(), "public link sign-in failed");
                None
            });
        // The link may live on another host than the callback, so the proof
        // travels in the address. It is worthless without the browser's nonce.
        let download = if visit.download { "&download=1" } else { "" };
        let next = match stash.admit_visitor(&visit, domain.as_deref()).await? {
            Some(proof) => format!("{address}/signed-in?proof={proof}{download}"),
            None => format!("{address}?refused=1{download}"),
        };
        Ok(no_store(Redirect::to(&next).into_response()))
    }
    .await;
    Some(answered.unwrap_or_else(|error| refused(&error)))
}

async fn signed_in(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<SignedInQuery>,
    headers: HeaderMap,
) -> Response {
    let stash = service(&state);
    let welcomed: Result<Response, ToolError> = async {
        let visited = stash.visit(&slug, &passed(&headers)).await?;
        let address = stash.public_link_url(&visited.link.slug)?;
        let nonce = read_cookie(&headers, NONCE_COOKIE).unwrap_or_default();
        let proof = stash
            .welcome_visitor(&visited.link, &nonce, &query.proof)
            .await?
            .filter(|_| !nonce.is_empty());
        let next = back_to(&address, query.download.is_some());
        let mut response = Redirect::to(&next).into_response();
        if let Some(proof) = proof {
            append_set_cookie(
                &mut response,
                &cookie(&address, DOMAIN_COOKIE, &proof, PASSED_SECONDS),
            );
            append_set_cookie(&mut response, &cookie(&address, NONCE_COOKIE, "", 0));
        }
        Ok(no_store(response))
    }
    .await;
    welcomed.unwrap_or_else(|error| refused(&error))
}
