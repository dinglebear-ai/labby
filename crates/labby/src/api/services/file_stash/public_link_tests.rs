//! Public links through the router, as a stranger with a browser sees them.

use super::*;
use http_body_util::BodyExt as _;

struct World {
    router: Router,
    service: FileStashService,
    owner: crate::access::AccessPrincipalId,
    runtime: Arc<crate::file_stash::FileStashRuntime>,
    _temp: tempfile::TempDir,
}

async fn world() -> World {
    let (router, service, owner, runtime, _temp) = ready_router_fixture().await;
    World {
        router,
        service,
        owner,
        runtime,
        _temp,
    }
}

impl World {
    async fn call(&self, action: &str, params: serde_json::Value) -> Response {
        let body = serde_json::json!({"action":action,"params":params}).to_string();
        let request = Request::post("/v1/stash")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        self.router.clone().oneshot(request).await.unwrap()
    }

    /// Save a page and make a link to it. Returns the file's ID and the link.
    async fn link(&self, name: &str, mut options: serde_json::Value) -> serde_json::Value {
        use base64::Engine as _;
        let saved = self
            .call(
                "stash.save_file",
                serde_json::json!({"filename":name,"data":base64::engine::general_purpose::STANDARD.encode(CONTENT)}),
            )
            .await;
        options["file_id"] = json(saved).await["file_id"].clone();
        let made = self.call("stash.public_links.create", options).await;
        assert_eq!(made.status(), StatusCode::OK);
        json(made).await
    }

    async fn send(&self, method: &str, path: &str, cookies: &str, form: &str) -> Response {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, cookies)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .extension(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 4_000))))
            .body(Body::from(form.to_owned()))
            .unwrap();
        self.router.clone().oneshot(request).await.unwrap()
    }

    async fn status(&self, path: &str, cookies: &str) -> StatusCode {
        self.send("GET", path, cookies, "").await.status()
    }
}

const CONTENT: &str = "<h1>Plan</h1>";

async fn json(response: Response) -> serde_json::Value {
    serde_json::from_str(&text(response).await).unwrap()
}

async fn text(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn path(link: &serde_json::Value) -> String {
    let url = link["url"].as_str().unwrap();
    let path = url.strip_prefix("https://labby.example").unwrap();
    for logged in [path.to_owned(), format!("{path}/sign-in")] {
        assert_eq!(
            crate::api::route_observability::loggable_request_path(&logged),
            "/s/<slug>"
        );
    }
    path.to_owned()
}

/// What a browser would send back.
fn cookies(response: &Response) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|cookie| cookie.to_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ")
}

#[tokio::test]
async fn a_link_opens_again_and_again_until_it_is_turned_off() {
    let world = world().await;
    let link = world
        .link("plan.html", serde_json::json!({"slug":"Q4-Plan"}))
        .await;
    assert_eq!(link["url"], "https://labby.example/s/q4-plan");
    assert_eq!(link["has_password"], false);
    let path = path(&link);
    for _ in 0..3 {
        let opened = world.send("GET", &path, "", "").await;
        assert_eq!(opened.status(), StatusCode::OK);
        assert_eq!(text(opened).await, CONTENT);
    }
    assert_eq!(world.status("/s/Q4-PLAN", "").await, StatusCode::OK);
    let head = world.send("HEAD", &path, "", "").await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "13");

    let listed = json(
        world
            .call("stash.public_links.list", serde_json::json!({}))
            .await,
    )
    .await;
    assert_eq!(listed["links"].as_array().unwrap().len(), 1);
    assert_eq!(listed["links"][0]["display_name"], "plan.html");
    let taken = world
        .call(
            "stash.public_links.create",
            serde_json::json!({"file_id":link["file_id"],"slug":"q4-plan"}),
        )
        .await;
    assert_eq!(taken.status(), StatusCode::CONFLICT);
    let revoked = world
        .call(
            "stash.public_links.revoke",
            serde_json::json!({"file_id":link["file_id"],"link_id":link["link_id"]}),
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::OK);
    let gone = world.send("GET", &path, "", "").await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    // The same answer as for an address that never was.
    assert_eq!(
        text(gone).await,
        text(world.send("GET", "/s/never-was", "", "").await).await
    );
    world.runtime.shutdown().await;
}

#[tokio::test]
async fn a_shared_page_cannot_act_as_labby() {
    let world = world().await;
    let header =
        |response: &Response, name: &str| response.headers()[name].to_str().unwrap().to_owned();
    let page = path(&world.link("a.html", serde_json::json!({})).await);
    let shown = world.send("GET", &page, "", "").await;
    assert_eq!(header(&shown, "content-type"), "text/html; charset=utf-8");
    assert!(header(&shown, "content-disposition").starts_with("inline; filename=\"a.html\""));
    let policy = header(&shown, "content-security-policy");
    assert!(policy.contains("sandbox allow-scripts"));
    assert!(!policy.contains("allow-same-origin"));
    assert!(policy.contains("connect-src 'none'"));
    assert_eq!(header(&shown, "x-content-type-options"), "nosniff");
    assert_eq!(header(&shown, "cache-control"), "private, no-store");

    let saved = world
        .send("GET", &format!("{page}?download=1"), "", "")
        .await;
    assert_eq!(header(&saved, "content-type"), "application/octet-stream");
    assert!(header(&saved, "content-disposition").starts_with("attachment"));

    let picture = path(&world.link("a.svg", serde_json::json!({})).await);
    let shown = world.send("GET", &picture, "", "").await;
    assert!(header(&shown, "content-security-policy").ends_with("; sandbox"));
    let unknown = path(&world.link("a.bin", serde_json::json!({})).await);
    let saved = world.send("GET", &unknown, "", "").await;
    assert!(header(&saved, "content-disposition").starts_with("attachment"));
    world.runtime.shutdown().await;
}

#[tokio::test]
async fn a_password_is_asked_for_and_guesses_run_out() {
    let world = world().await;
    let link = world
        .link("a.html", serde_json::json!({"password":"open sesame"}))
        .await;
    assert_eq!(link["has_password"], true);
    assert!(!link.to_string().contains("sesame"));
    let path = path(&link);
    let asked = world.send("GET", &path, "", "").await;
    assert_eq!(asked.status(), StatusCode::FORBIDDEN);
    let asked = text(asked).await;
    assert!(asked.contains("type=\"password\""));
    assert!(!asked.contains(CONTENT) && !asked.contains("a.html"));
    // What it is, but not its name.
    assert!(
        asked.contains("Web page") && asked.contains(" bytes"),
        "{asked}"
    );
    let named = serde_json::json!({
        "password": "open sesame", "show_name": true, "expires_in_seconds": 604_800,
    });
    let named = world.link("named.html", named).await;
    assert_eq!(named["show_name"], true);
    let asked = text(world.send("GET", &self::path(&named), "", "").await).await;
    assert!(asked.contains("named.html"));
    assert!(asked.contains("link ends in 7 days"));
    // Nothing is left to keep from someone who only has to press a button.
    let limited = serde_json::json!({"max_uses": 2});
    let limited = world.link("limited.html", limited).await;
    let asked = text(world.send("GET", &self::path(&limited), "", "").await).await;
    assert!(asked.contains("limited.html") && asked.contains("2 more times"));

    let right = world.send("POST", &path, "", "password=open+sesame").await;
    assert_eq!(right.status(), StatusCode::SEE_OTHER);
    let set = right.headers()[header::SET_COOKIE].to_str().unwrap();
    for part in [format!("Path={path};"), "HttpOnly".into(), "Secure".into()] {
        assert!(set.contains(&part), "{set}");
    }
    assert_eq!(
        right.headers()[header::LOCATION],
        format!("https://labby.example{path}")
    );
    let mine = cookies(&right);
    assert_eq!(world.status(&path, &mine).await, StatusCode::OK);
    // The form goes back to the address it is on, so a download stays one.
    let saving = format!("{path}?download=1");
    let saving = world
        .send("POST", &saving, "", "password=open+sesame")
        .await;
    assert_eq!(
        saving.headers()[header::LOCATION],
        format!("https://labby.example{path}?download=1")
    );
    // The cookie of one link opens no other.
    let other = world
        .link("b.html", serde_json::json!({"password":"open sesame"}))
        .await;
    assert_eq!(
        world.status(&self::path(&other), &mine).await,
        StatusCode::FORBIDDEN
    );

    for _ in 0..30 {
        let wrong = world.send("POST", &path, "", "password=guess").await;
        assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
        assert_eq!(cookies(&wrong), "");
    }
    let shut = world.send("POST", &path, "", "password=open+sesame").await;
    assert_eq!(shut.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(world.status(&path, &mine).await, StatusCode::OK);
    world.runtime.shutdown().await;
}

#[tokio::test]
async fn a_limited_link_counts_people_who_open_it_and_not_previews() {
    let world = world().await;
    let link = world
        .link(
            "a.html",
            serde_json::json!({"max_uses":1,"password":"open sesame"}),
        )
        .await;
    let path = path(&link);
    // Looking, and a wrong password, use nothing up.
    for _ in 0..3 {
        assert_eq!(world.status(&path, "").await, StatusCode::FORBIDDEN);
    }
    world.send("POST", &path, "", "password=wrong+one").await;
    let opened = world.send("POST", &path, "", "password=open+sesame").await;
    let mine = cookies(&opened);
    // A reload is the same use, also once the link is used up.
    for _ in 0..2 {
        assert_eq!(world.status(&path, &mine).await, StatusCode::OK);
    }
    let listed = json(
        world
            .call(
                "stash.public_links.list",
                serde_json::json!({"file_id":link["file_id"]}),
            )
            .await,
    )
    .await;
    assert_eq!(listed["links"][0]["uses"], 1);
    let late = world.send("POST", &path, "", "password=open+sesame").await;
    assert_eq!(late.status(), StatusCode::NOT_FOUND);
    let password_only = mine.split("; ").next().unwrap();
    assert!(password_only.starts_with("labby_share_password="));
    assert_eq!(
        world.status(&path, password_only).await,
        StatusCode::NOT_FOUND
    );
    world.runtime.shutdown().await;
}

#[tokio::test]
async fn a_domain_limit_needs_a_sign_in_and_nothing_else_gets_past_it() {
    let world = world().await;
    let saved = world.link("a.html", serde_json::json!({})).await;
    let wanted = serde_json::json!({
        "file_id": saved["file_id"], "email_domains": ["corp.example"], "password": "open sesame",
    });
    // Refused rather than made without the limit.
    let refused = world
        .call("stash.public_links.create", wanted.clone())
        .await;
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    world.runtime.visits().allow_sign_in();
    let link = json(world.call("stash.public_links.create", wanted).await).await;
    let path = path(&link);
    let asked = world.send("GET", &path, "", "").await;
    assert_eq!(asked.status(), StatusCode::FORBIDDEN);
    let asked = text(asked).await;
    assert!(asked.contains(&format!("https://labby.example{path}/sign-in")));
    assert!(!asked.contains("type=\"password\""));
    let saving = world
        .send("GET", &format!("{path}?download=1"), "", "")
        .await;
    assert!(text(saving).await.contains("/sign-in?download=1\""));
    // The password alone does not help, nor does a made-up proof.
    let skipped = world.send("POST", &path, "", "password=open+sesame").await;
    assert_eq!(skipped.status(), StatusCode::FORBIDDEN);
    assert_eq!(cookies(&skipped), "");
    let forged = world
        .send(
            "GET",
            &format!("{path}/signed-in?proof=99999999999.00"),
            "labby_share_sign_in=x",
            "",
        )
        .await;
    assert_eq!(cookies(&forged), "");
    world.runtime.shutdown().await;
}

#[tokio::test]
async fn only_an_owner_makes_a_link_and_it_ends_with_the_file() {
    let world = world().await;
    let foreign = crate::access::AccessPrincipalId::for_test("someone-else");
    let theirs = world
        .service
        .save_text(&foreign, "theirs.md", "theirs", None, None)
        .await
        .unwrap();
    world
        .service
        .create_grant_validated(&foreign, &theirs.file_id, &world.owner)
        .await
        .unwrap();
    let passed_on = world
        .call(
            "stash.public_links.create",
            serde_json::json!({"file_id":theirs.file_id}),
        )
        .await;
    assert_eq!(passed_on.status(), StatusCode::NOT_FOUND);

    let link = world.link("a.html", serde_json::json!({})).await;
    let path = path(&link);
    for bad in [
        serde_json::json!({"slug":"../x"}),
        serde_json::json!({"password":"short"}),
        serde_json::json!({"password":7}),
        serde_json::json!({"max_uses":0}),
        serde_json::json!({"expires_in_seconds":1}),
        serde_json::json!({"email_domains":[]}),
    ] {
        let mut params = bad.clone();
        params["file_id"] = link["file_id"].clone();
        let refused = world.call("stash.public_links.create", params).await;
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    world
        .service
        .delete(&world.owner, link["file_id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(world.status(&path, "").await, StatusCode::NOT_FOUND);
    world.runtime.shutdown().await;
}
