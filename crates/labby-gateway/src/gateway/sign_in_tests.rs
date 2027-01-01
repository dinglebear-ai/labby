use super::*;

fn links() -> SignInLinks {
    SignInLinks {
        page: Some(
            "https://lab.example.com/auth/upstream/sign-in/"
                .parse()
                .unwrap(),
        ),
        ..SignInLinks::default()
    }
}

#[test]
fn a_sign_in_has_one_link_and_tells_no_name_in_it() {
    let links = links();
    let first = links.link("notes", "ana@example.com").unwrap();
    assert_eq!(first.id, links.link("notes", "ana@example.com").unwrap().id);
    assert_ne!(first.id, links.link("notes", "ben").unwrap().id);
    assert_ne!(first.id, links.link("mail", "ana@example.com").unwrap().id);
    assert!(!first.url.contains("ana"));
    assert!(
        first
            .url
            .ends_with(&format!("/auth/upstream/sign-in/{}", first.id))
    );
    assert!(links.target("guess").is_none());
    assert!(SignInLinks::default().link("notes", "ana").is_none());
}

#[tokio::test(start_paused = true)]
async fn waiting_ends_with_the_sign_in_of_that_person_only() {
    let links = links();
    let link = links.link("notes", "ana").unwrap();
    links.settle(SignInState::Done, |upstream, subject| {
        (upstream, subject) == ("notes", "ben")
    });
    assert_eq!(
        link.wait(Duration::from_secs(1)).await,
        SignInState::Waiting
    );
    links.settle(SignInState::Done, |upstream, subject| {
        (upstream, subject) == ("notes", "ana")
    });
    assert_eq!(link.wait(Duration::from_secs(1)).await, SignInState::Done);
    // A late refusal changes nothing, and the next lapse gets a new link.
    links.settle(SignInState::Declined, |_, _| true);
    assert_eq!(link.wait(Duration::ZERO).await, SignInState::Done);
    assert_ne!(links.link("notes", "ana").unwrap().id, link.id);
}

#[test]
fn instructions_fit_who_can_sign_in() {
    let link = links().link("notes", "ana").unwrap();
    let url = link.url.clone();
    let own = SignInHelp::Link {
        link,
        administrator: false,
    }
    .instructions("notes");
    assert!(own.contains(&url) && own.contains("same account") && own.contains("15 minutes"));
    let action = SignInHelp::Action {
        action: "gateway.oauth.authorize",
    }
    .instructions("notes");
    assert!(action.contains("gateway.oauth.authorize") && action.contains("\"notes\""));
    for help in [
        SignInHelp::ReadOnly,
        SignInHelp::Administrator,
        SignInHelp::Team,
        SignInHelp::Operator,
    ] {
        let text = help.instructions("notes");
        assert!(text.contains("not run") && !text.contains("http"), "{text}");
    }
}
