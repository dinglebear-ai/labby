use super::*;

fn varies_by_accept(headers: &HeaderMap) -> usize {
    headers
        .get_all(header::VARY)
        .iter()
        .flat_map(|value| value.to_str().unwrap().split(','))
        .filter(|name| name.trim().eq_ignore_ascii_case("accept"))
        .count()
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
        let (status, headers, body) = answer(&app, Method::HEAD, path, Some(BROWSER_ACCEPT)).await;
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
    let listed: BTreeSet<String> = super::super::WEB_PAGES
        .iter()
        .map(|&page| page.into())
        .collect();
    assert_eq!(listed, pages, "left: listed by the host, right: in the app");

    let (_dir, app) = console_from_directory();
    for page in &pages {
        for path in [page.clone(), format!("{}/", page.trim_end_matches('/'))] {
            let (status, _, body) = answer(&app, Method::GET, &path, Some(BROWSER_ACCEPT)).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(body, "<html>Labby</html>", "{path}");
        }
    }
}
