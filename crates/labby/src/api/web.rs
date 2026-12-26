use super::state::AppState;
use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};

/// Whether the embedded SPA bundle (`index.html`) shipped in this binary.
///
/// Delegates to `labby-web`, which owns the build-time embedded asset
/// table. Used by the serve path and router tests to decide whether the
/// embedded fallback is meaningful. Always `false` when the `web-ui`
/// feature (pulled in by `gateway`) is disabled, since no asset bundle is
/// compiled in for that build.
#[cfg(feature = "web-ui")]
pub fn embedded_web_assets_available() -> bool {
    labby_web::embedded_assets_available()
}

#[cfg(not(feature = "web-ui"))]
pub fn embedded_web_assets_available() -> bool {
    false
}

/// Content Security Policy for every HTML page of the operator console.
///
/// `srcdoc` and `blob:` frames inherit the policy of the page that opens them,
/// and the static export starts from inline scripts that differ on every page.
/// Keep directives that limit scripts, styles, connections, images, frames,
/// forms or the base URL out of it, or MCP Apps shown in the console stop
/// working. `frame-ancestors` does not apply to those frames.
pub(super) const PAGE_CONTENT_SECURITY_POLICY: &str = "frame-ancestors 'none'; object-src 'none'";

/// Turn a resolved asset into an axum response, honoring `HEAD` (headers only).
#[cfg(feature = "web-ui")]
fn web_asset_response(asset: labby_web::AssetResponse, method: &Method) -> Response {
    use axum::body::Body;
    use axum::http::header;

    let labby_web::AssetResponse {
        bytes,
        content_type,
        cache_control,
    } = asset;
    let mut response = Response::new(if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    });
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(content_type),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static(cache_control),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    if content_type.starts_with("text/html") {
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            header::HeaderValue::from_static(PAGE_CONTENT_SECURITY_POLICY),
        );
    }
    response
}

#[cfg(feature = "web-ui")]
pub async fn serve_web_request(State(state): State<AppState>, request: Request) -> Response {
    use labby_web::{AssetSource, serve_asset};

    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::NOT_FOUND.into_response();
    }

    // Source precedence is product policy and stays here: a configured directory
    // always wins; the embedded bundle is the no-config fallback. When neither
    // is available there is nothing to serve. Asset lookup, symlink-escape
    // rejection, and header derivation live in `labby-web`.
    let source = if let Some(base_dir) = state.web_assets_dir.as_deref() {
        AssetSource::Directory(base_dir.to_path_buf())
    } else if state.embedded_web_assets {
        AssetSource::Embedded
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };

    // The web router is the product's final fallback, so an extensionless miss
    // is not automatically a browser navigation. Keep the asset crate's SPA
    // resolution reusable, but only opt product-owned UI routes into its
    // index.html fallback. Otherwise absent API/protocol routes (including a
    // configured protected-MCP host whose route is currently absent) would be
    // converted into successful HTML responses.
    let path = request.uri().path();
    if (is_web_navigation(path) || std::path::Path::new(path).extension().is_some())
        && let Ok(asset) = serve_asset(path, &source).await
    {
        return web_asset_response(asset, request.method());
    }

    // Every miss is a 404. Only a client that asks for HTML gets a page with
    // it; API and protocol clients keep the empty body. `Vary` keeps a shared
    // cache from giving one client the answer of the other.
    let vary = [(axum::http::header::VARY, "accept")];
    if accepts_html(request.headers())
        && let Ok(page) = serve_asset("/404.html", &source).await
    {
        let mut response = web_asset_response(page, request.method());
        *response.status_mut() = StatusCode::NOT_FOUND;
        // The asset's own policy lets browsers keep it for a year, which would
        // hide a page that a later version adds at this address.
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        return (vary, response).into_response();
    }
    (StatusCode::NOT_FOUND, vary).into_response()
}

/// Whether `Accept` names `text/html`, as a browser opening a page does.
/// Wildcards do not count: scripts, images and API clients send those. Neither
/// does `text/html;q=0`, which refuses it.
#[cfg(feature = "web-ui")]
fn accepts_html(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get_all(axum::http::header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|range| {
            let mut parts = range.split(';').map(str::trim);
            parts
                .next()
                .is_some_and(|media_type| media_type.eq_ignore_ascii_case("text/html"))
                && !parts.any(|parameter| {
                    parameter
                        .split_once('=')
                        .filter(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
                        .and_then(|(_, weight)| weight.trim().parse::<f32>().ok())
                        == Some(0.0)
                })
        })
}

/// Address of every page of the console, without a trailing slash. A page that is
/// added, moved or removed under `apps/web/app` changes this list with it.
#[cfg(feature = "web-ui")]
const WEB_PAGES: &[&str] = &[
    "/",
    "/agent-usage",
    "/agents",
    "/attention",
    "/browsers",
    "/clients",
    "/code-mode",
    "/create",
    "/design-system",
    "/devices",
    "/docs",
    "/gateway",
    "/gateways",
    "/host",
    "/imports",
    "/library",
    "/loadouts",
    "/logs",
    "/mcp/code-mode",
    "/requests",
    "/routes",
    "/settings",
    "/settings/accounts",
    "/settings/advanced",
    "/settings/authentication",
    "/settings/backup",
    "/settings/core",
    "/settings/credentials",
    "/settings/design-system",
    "/settings/devices",
    "/settings/doctor",
    "/settings/extract",
    "/settings/features",
    "/settings/notifications",
    "/settings/relay",
    "/settings/service",
    "/settings/services",
    "/settings/setup",
    "/settings/sign-in",
    "/settings/surfaces",
    "/settings/teams",
    "/skill-sources",
    "/skills",
    "/snippets",
    "/stash",
    "/tools",
    "/traces",
    "/usage",
];

#[cfg(feature = "web-ui")]
fn is_web_navigation(path: &str) -> bool {
    // Preserve the root route: stripping its only slash would turn it into an
    // empty string and incorrectly disable the embedded index page.
    let normalized = if path == "/" {
        path
    } else {
        path.strip_suffix('/').unwrap_or(path)
    };
    WEB_PAGES.contains(&normalized)
}

/// No asset bundle is compiled in without `web-ui` — the SPA fallback route
/// is never mounted in that build (see `router.rs`'s `web_assets_enabled()`
/// gate), but this stub keeps the handler path referenceable from shared,
/// always-compiled code.
#[cfg(not(feature = "web-ui"))]
pub async fn serve_web_request(State(_state): State<AppState>, _request: Request) -> Response {
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(all(test, feature = "web-ui"))]
mod tests {
    use std::{collections::BTreeSet, fs};

    use axum::{
        body::Body,
        http::{HeaderMap, Method, Request, StatusCode, header},
    };
    use tower::ServiceExt;

    use crate::api::{router::build_router_with_bearer, state::AppState};

    async fn headers(app: &axum::Router, method: Method, path: &str) -> HeaderMap {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "path: {path}");
        response.headers().clone()
    }

    fn policy(headers: &HeaderMap) -> Option<&str> {
        headers
            .get(header::CONTENT_SECURITY_POLICY)
            .map(|value| value.to_str().unwrap())
    }

    fn varies_by_accept(headers: &HeaderMap) -> usize {
        headers
            .get_all(header::VARY)
            .iter()
            .flat_map(|value| value.to_str().unwrap().split(','))
            .filter(|name| name.trim().eq_ignore_ascii_case("accept"))
            .count()
    }

    fn nosniff(headers: &HeaderMap) -> bool {
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .is_some_and(|value| value == "nosniff")
    }

    /// The source list a browser applies for `directive`, following the
    /// `default-src` fallback. `None` means the policy leaves it alone.
    fn sources<'a>(policy: &'a str, directive: &str) -> Option<&'a str> {
        let find = |name: &str| {
            policy.split(';').find_map(|part| {
                let (key, value) = part.trim().split_once(' ')?;
                (key == name).then_some(value)
            })
        };
        let falls_back = directive.ends_with("-src");
        find(directive).or_else(|| falls_back.then(|| find("default-src")).flatten())
    }

    fn console_from_directory() -> (tempfile::TempDir, axum::Router) {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("index.html", "<html>Labby</html>"),
            ("404.html", "<html>Missing</html>"),
            ("app.js", "void 0"),
            ("worker.mjs", "void 0"),
            ("app.css", "a{}"),
            ("icon.svg", "<svg/>"),
            ("index.txt", "payload"),
            ("guide.md", "# Guide"),
        ] {
            fs::write(dir.path().join(name), body).unwrap();
        }
        let state = AppState::new().with_web_assets_dir(dir.path().to_path_buf());
        (dir, build_router_with_bearer(state, None, None))
    }

    #[tokio::test]
    async fn console_pages_refuse_framing_plugins_and_type_guessing() {
        let (_dir, app) = console_from_directory();
        for method in [Method::GET, Method::HEAD] {
            for path in [
                "/",
                "/browsers",
                "/browsers/",
                "/settings/core",
                "/mcp/code-mode/",
                "/index.html",
                "/404.html",
            ] {
                let headers = headers(&app, method.clone(), path).await;
                let policy = policy(&headers)
                    .unwrap_or_else(|| panic!("{method} {path} has no Content-Security-Policy"));
                assert_eq!(
                    sources(policy, "frame-ancestors"),
                    Some("'none'"),
                    "{path}: {policy}"
                );
                assert_eq!(
                    sources(policy, "object-src"),
                    Some("'none'"),
                    "{path}: {policy}"
                );
                assert!(nosniff(&headers), "{method} {path} can be sniffed");
                assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
            }
        }
    }

    #[tokio::test]
    async fn console_assets_keep_their_declared_type_and_carry_no_page_policy() {
        let (_dir, app) = console_from_directory();
        for (path, content_type) in [
            ("/app.js", "application/javascript; charset=utf-8"),
            ("/worker.mjs", "application/javascript; charset=utf-8"),
            ("/app.css", "text/css; charset=utf-8"),
            ("/icon.svg", "image/svg+xml"),
            ("/index.txt", "text/plain; charset=utf-8"),
            ("/guide.md", "application/octet-stream"),
        ] {
            let headers = headers(&app, Method::GET, path).await;
            assert!(nosniff(&headers), "{path} can be sniffed");
            assert_eq!(headers[header::CONTENT_TYPE], content_type, "{path}");
            assert_eq!(policy(&headers), None, "{path}");
        }
    }

    /// `srcdoc` and `blob:` frames inherit the policy of the page that opens
    /// them, so a limit here also binds every MCP App shown in the console.
    #[tokio::test]
    async fn console_page_policy_leaves_page_and_app_frame_resources_alone() {
        let (_dir, app) = console_from_directory();
        let headers = headers(&app, Method::GET, "/mcp/code-mode/").await;
        let policy = policy(&headers).expect("console page policy");
        for directive in [
            "script-src",
            "style-src",
            "connect-src",
            "img-src",
            "font-src",
            "media-src",
            "frame-src",
            "worker-src",
            "manifest-src",
            "base-uri",
            "form-action",
        ] {
            assert_eq!(sources(policy, directive), None, "{directive}: {policy}");
        }
        for word in ["sandbox", "require-trusted-types-for", "trusted-types"] {
            assert!(!policy.contains(word), "{word}: {policy}");
        }
    }

    const BROWSER_ACCEPT: &str =
        "text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,*/*;q=0.8";

    async fn answer(
        app: &axum::Router,
        method: Method,
        path: &str,
        accept: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT, accept);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        (parts.status, parts.headers, body)
    }

    #[tokio::test]
    async fn a_browser_at_an_address_without_a_page_gets_the_not_found_page() {
        let (_dir, app) = console_from_directory();
        for path in [
            "/nope",
            "/404",
            "/skills/foo",
            "/definitions",
            "/projects",
            "/projects/",
            "/tasks",
            "/settings/nope",
            "/settings/nope/",
            "/settings/core/nope",
            "/settings//",
            "/missing.html",
            "/%F0%9F%A6%80",
        ] {
            for accept in [BROWSER_ACCEPT, "application/xml, Text/HTML ;q=0.9"] {
                let (status, headers, body) = answer(&app, Method::GET, path, Some(accept)).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
                assert_eq!(body, "<html>Missing</html>", "{path}");
                assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
                assert_eq!(headers[header::CACHE_CONTROL], "no-store", "{path}");
                assert_eq!(varies_by_accept(&headers), 1, "{path}");
                assert!(policy(&headers).is_some(), "{path} has no policy");
                assert!(nosniff(&headers), "{path} can be sniffed");
            }
            let (status, headers, body) =
                answer(&app, Method::HEAD, path, Some(BROWSER_ACCEPT)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "HEAD {path}");
            assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
            assert_eq!(body, "", "HEAD {path}");
        }
    }

    #[tokio::test]
    async fn a_client_that_does_not_ask_for_html_gets_a_bare_not_found() {
        let (_dir, app) = console_from_directory();
        let bare = |(status, headers, body): (StatusCode, HeaderMap, String), what: &str| {
            assert_eq!(status, StatusCode::NOT_FOUND, "{what}");
            assert_eq!(headers.get(header::CONTENT_TYPE), None, "{what}");
            assert_eq!(body, "", "{what}");
        };
        for path in ["/nope", "/projects", "/settings/nope", "/missing.js"] {
            for accept in [
                None,
                Some("*/*"),
                Some("text/*"),
                Some("text/html;q=0, application/json"),
                Some("text/html; Q=0.0"),
                Some("application/xhtml+xml"),
                Some("application/json, text/event-stream"),
                Some("image/avif,image/webp,*/*;q=0.8"),
            ] {
                let what = format!("{path} {accept:?}");
                let given = answer(&app, Method::GET, path, accept).await;
                assert_eq!(varies_by_accept(&given.1), 1, "{what}");
                bare(given, &what);
            }
            let posted = answer(&app, Method::POST, path, Some(BROWSER_ACCEPT)).await;
            bare(posted, &format!("POST {path}"));
        }

        // An export without the page still answers, and never with the start page.
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("index.html"), "<html>Labby</html>").unwrap();
        let state = AppState::new().with_web_assets_dir(dir.path().to_path_buf());
        let app = build_router_with_bearer(state, None, None);
        let missing = answer(&app, Method::GET, "/nope", Some(BROWSER_ACCEPT)).await;
        bare(missing, "an export without a not-found page");
    }

    /// Adds the address of each `page.tsx` below `dir`. A `(group)` folder is
    /// not part of an address.
    fn page_addresses(dir: &std::path::Path, address: &str, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let name = entry.file_name().into_string().unwrap();
            if entry.path().is_dir() {
                let group = name.starts_with('(');
                let below = if group {
                    address.to_owned()
                } else {
                    format!("{address}/{name}")
                };
                page_addresses(&entry.path(), &below, found);
            } else if name == "page.tsx" {
                found.insert(if address.is_empty() { "/" } else { address }.to_owned());
            }
        }
    }

    #[tokio::test]
    async fn the_page_list_names_exactly_the_pages_of_the_web_app() {
        let app_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/web/app");
        if !app_dir.is_dir() {
            return; // Source checkout without the web app.
        }
        let mut pages = BTreeSet::new();
        page_addresses(&app_dir, "", &mut pages);
        let listed: BTreeSet<String> = super::WEB_PAGES.iter().map(|&page| page.into()).collect();
        assert_eq!(listed, pages, "left: listed by the host, right: in the app");

        let (_dir, app) = console_from_directory();
        for page in &pages {
            for path in [page.clone(), format!("{}/", page.trim_end_matches('/'))] {
                let (status, _, body) =
                    answer(&app, Method::GET, &path, Some(BROWSER_ACCEPT)).await;
                assert_eq!(status, StatusCode::OK, "{path}");
                assert_eq!(body, "<html>Labby</html>", "{path}");
            }
        }
    }

    #[tokio::test]
    async fn every_page_of_the_built_export_works_under_its_policy() {
        if !super::embedded_web_assets_available() {
            eprintln!(
                "skipping: apps/web/out/index.html missing — \
                 run `pnpm --filter gateway-admin build` to populate"
            );
            return;
        }
        let app = build_router_with_bearer(AppState::new().with_embedded_web_assets(), None, None);
        let mut inline_scripts = 0;
        let mut pages = 0;
        for path in labby_web::embedded_asset_paths() {
            // Extensionless files are not routes of their own.
            if std::path::Path::new(path).extension().is_none() {
                continue;
            }
            let headers = headers(&app, Method::HEAD, &format!("/{path}")).await;
            assert!(nosniff(&headers), "{path} can be sniffed");
            // With sniffing off, a script or style sheet loads only under its own type.
            let content_type = headers[header::CONTENT_TYPE].to_str().unwrap();
            if path.ends_with(".js") {
                assert!(content_type.starts_with("application/javascript"), "{path}");
            } else if path.ends_with(".css") {
                assert!(content_type.starts_with("text/css"), "{path}");
            }
            if !path.ends_with(".html") {
                continue;
            }
            pages += 1;
            let policy = policy(&headers).unwrap_or_else(|| panic!("{path} has no policy"));
            let html = std::str::from_utf8(labby_web::embedded_asset(path).unwrap()).unwrap();
            for blocked in ["<object", "<embed"] {
                assert!(!html.contains(blocked), "{path} uses {blocked}: {policy}");
            }
            inline_scripts += html.matches("<script>").count();
            assert_eq!(sources(policy, "script-src"), None, "{path}: {policy}");
        }
        assert!(pages > 20, "expected the console's pages, found {pages}");
        assert!(
            inline_scripts >= pages,
            "found {inline_scripts} inline scripts"
        );

        let (status, _, body) = answer(&app, Method::GET, "/nope", Some(BROWSER_ACCEPT)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("Page not found"), "the export's own page");
    }

    #[tokio::test]
    async fn standalone_app_pages_carry_the_console_page_policy() {
        let (_dir, app) = console_from_directory();
        let console = headers(&app, Method::GET, "/").await;
        for path in ["/apps", "/apps/", "/apps/server-logs", "/apps/server-logs/"] {
            let headers = headers(&app, Method::GET, path).await;
            assert!(policy(&headers).is_some(), "{path} has no policy");
            assert_eq!(policy(&headers), policy(&console), "{path}");
            assert!(nosniff(&headers), "{path} can be sniffed");
            assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        }
    }
}
