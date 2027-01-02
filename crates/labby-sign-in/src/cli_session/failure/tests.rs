use super::*;

fn next(error: &ToolError) -> String {
    error.to_agent_value()["recovery"]["guidance"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_failed_sign_in_says_what_why_and_what_next() {
    let server = Url::parse("https://labby.example").unwrap();
    let egress = |kind, message: &str| {
        anyhow::Error::from(OauthError::Egress {
            kind,
            message: message.into(),
        })
    };
    for (error, kind, says) in [
        (
            Failure::Busy {
                doing: Doing::SigningIn,
                pid: Some(42),
            }
            .into(),
            "conflict",
            "process 42",
        ),
        (Failure::TimedOut.into(), "timeout", "five minutes"),
        (
            Failure::NoBrowserSignIn.into(),
            "invalid_param",
            "no browser sign-in",
        ),
        (
            egress(OAuthEgressKind::DnsError, "no such host"),
            "dns_error",
            "no such host",
        ),
        (
            OauthError::NeedsReauth("access was denied".into()).into(),
            "auth_failed",
            ": access was denied.",
        ),
    ] {
        let told = of_login(&server, &error);
        assert_eq!(told.kind(), kind);
        assert!(told.user_message().contains(says), "{told}");
        assert!(told.user_message().contains("https://labby.example"));
        assert_ne!(next(&told), "");
    }
}

#[test]
fn a_saved_sign_in_is_called_dead_only_when_it_is() {
    let server = Url::parse("https://labby.example").unwrap();
    let login = "Run `labby auth login --server https://labby.example`, then";
    // As the manager reports a refresh that the server answered with an error.
    let answered = |said: &str| OauthError::Egress {
        kind: OAuthEgressKind::UpstreamError,
        message: format!("Token refresh failed: Server returned error response: {said}"),
    };
    for (error, says) in [
        (
            OauthError::NeedsReauth("rejected".into()),
            "expired or was revoked",
        ),
        (
            answered("oauth_needs_reauth: google refresh token is revoked"),
            "expired or was revoked",
        ),
        (
            answered("invalid_client: unknown client"),
            "no longer takes",
        ),
    ] {
        let told = of_saved(&server, &error.into());
        assert_eq!(told.kind(), "auth_failed");
        assert!(told.user_message().contains(says), "{told}");
        assert!(next(&told).starts_with(login), "{told}");
    }
    for error in [
        answered("server_error: try later"),
        OauthError::Egress {
            kind: OAuthEgressKind::Timeout,
            message: "no answer".into(),
        },
    ] {
        let told = of_saved(&server, &error.into());
        assert_ne!(told.kind(), "auth_failed");
        assert!(next(&told).starts_with("Check that Labby runs"), "{told}");
    }
}

#[test]
fn a_fault_on_this_computer_is_not_blamed_on_the_server() {
    let server = Url::parse("https://labby.example").unwrap();
    let told = of_login(&server, &std::io::Error::other("disk full").into());
    assert_eq!(told.kind(), "internal_error");
    assert!(told.user_message().contains("disk full"));
    assert!(next(&told).starts_with("Fix that"));
}

#[test]
fn the_log_never_repeats_what_a_server_sent() {
    let sent = "invalid_grant: no such code=opaque-code-1";
    for error in [
        anyhow::Error::from(OauthError::Internal(sent.into())),
        OauthError::Egress {
            kind: OAuthEgressKind::UpstreamError,
            message: sent.into(),
        }
        .into(),
        anyhow::anyhow!("{sent}"),
    ] {
        assert_eq!(for_log(&error), "invalid_grant");
    }
    let away = OauthError::Egress {
        kind: OAuthEgressKind::DnsError,
        message: "no such host".into(),
    };
    assert_eq!(for_log(&away.into()), "no such host");
}

#[test]
fn a_cause_shows_no_token() {
    let server = Url::parse("https://labby.example").unwrap();
    let error = anyhow::anyhow!("rejected Bearer abcdefghijklmnopqrstuvwxyz012345");
    for told in [of_login(&server, &error), of_saved(&server, &error)] {
        assert!(!told.to_string().contains("abcdefghijklmnop"), "{told}");
    }
}
