use super::*;

async fn html(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

const KNOWN: SharedFileAbout<'_> = SharedFileAbout {
    name: Some("<script>plan</script>.pdf"),
    content_type: "application/pdf",
    size: "2.4 MB",
    time_left: Some("6 days"),
};

/// Every page a visitor can land on, by the name of its state.
async fn pages() -> Vec<(&'static str, String)> {
    let gate = |problem, gate| {
        shared_file_gate(StatusCode::FORBIDDEN, &KNOWN, "A <b> word", problem, gate)
    };
    let sign_in = SharedFileGate::SignIn {
        href: "https://labby.example/s/a/sign-in?a=1&b=\"",
        provider: InboundProviderKind::Google,
    };
    let password = SharedFileGate::Open { password: true };
    let limited = SharedFileGate::Open { password: false };
    let notice = |notice| shared_file_notice(StatusCode::NOT_FOUND, notice, "Gone", "A <b> word");
    let mut pages = Vec::new();
    for (name, response) in [
        ("sign-in", gate(None, sign_in)),
        ("refused", gate(Some("No <i>"), sign_in)),
        ("password", gate(None, password)),
        ("wrong", gate(Some("No <i>"), password)),
        ("limited", gate(None, limited)),
        ("ended", notice(SharedFileNotice::Ended)),
        ("locked", notice(SharedFileNotice::Locked)),
        ("busy", notice(SharedFileNotice::Busy)),
    ] {
        pages.push((name, html(response).await));
    }
    pages
}

#[tokio::test]
async fn no_page_loads_or_runs_anything_or_takes_words_for_markup() {
    for (name, page) in pages().await {
        for refused in [
            "<script", "src=\"", "url(http", "@import", "<b>", "<i>", "<img",
        ] {
            assert!(!page.contains(refused), "{name}: {refused}");
        }
        assert!(page.contains("A &lt;b&gt; word"), "{name}");
        // The picture leaves a tag open for the icon.
        for tag in ["svg", "g", "form", "div", "main"] {
            let opened = page.matches(&format!("<{tag}>")).count()
                + page.matches(&format!("<{tag} ")).count();
            let closed = page.matches(&format!("</{tag}>")).count();
            assert_eq!(opened, closed, "{name}: {tag}");
        }
    }
}

#[tokio::test]
async fn a_wrong_password_is_tied_to_its_field() {
    for (name, page) in pages().await {
        let tied = page.contains(r#"aria-invalid="true" aria-describedby="problem""#);
        assert_eq!(tied, name == "wrong", "{name}");
        let said = page.contains(r#"id="problem" role="alert""#);
        assert_eq!(said, matches!(name, "wrong" | "refused"), "{name}");
    }
}

#[tokio::test]
async fn the_button_names_a_provider_that_people_know() {
    for (name, page) in pages().await {
        let named = page.contains("</svg>Continue with Google</a>");
        assert_eq!(named, matches!(name, "sign-in" | "refused"), "{name}");
    }
    assert!(sign_in_label(InboundProviderKind::Authelia).ends_with("with Authelia"));
    assert_eq!(sign_in_label(InboundProviderKind::Oidc), "Sign in");
}

#[test]
fn a_file_without_a_name_says_only_what_it_is() {
    let said = |about: SharedFileAbout<'_>| {
        let mut html = String::new();
        describe(&about, &mut html);
        html
    };
    let named = said(KNOWN);
    assert!(named.contains("&lt;script&gt;plan"));
    assert!(named.contains("PDF document · 2.4 MB · link ends in 6 days"));
    let plain = said(SharedFileAbout {
        name: None,
        time_left: None,
        ..KNOWN
    });
    assert!(plain.contains("<bdi>PDF document</bdi>"));
    assert!(plain.contains(r#"<p class="facts">2.4 MB</p>"#));
    for (content_type, word) in [
        ("IMAGE/PNG; x=y", "Picture"),
        ("text/x-rust", "Text"),
        (
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "Spreadsheet",
        ),
        ("", "File"),
    ] {
        assert_eq!(kind(content_type).0, word);
    }
}
