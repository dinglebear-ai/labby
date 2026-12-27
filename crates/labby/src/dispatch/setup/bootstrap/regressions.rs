use super::*;

#[test]
fn bootstrap_adds_a_token_to_an_existing_env_without_one() {
    for original in [
        "",
        "# operator comment\nAPPRISE_URL=http://localhost\n",
        "LABBY_MCP_HTTP_TOKEN=\nLABBY_AUTH_MODE=bearer\n",
        "LABBY_SERVER_URL=http://localhost:9321\n",
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = dir.path().join(".env");
        std::fs::write(&env, original).expect("seed env");
        let BootstrapOutcome::Created { token, .. } =
            bootstrap_at(&env).expect("bootstrap existing env")
        else {
            panic!("expected a generated token for {original:?}")
        };
        let saved = super::super::SavedToken::read(&env).expect("read env");
        assert_eq!(saved.token(), Some(token.as_str()));
        assert_eq!(saved.auth_mode(), Some("bearer"));
        let body = std::fs::read_to_string(&env).expect("read env");
        for line in original
            .lines()
            .filter(|line| !line.starts_with("LABBY_MCP_HTTP_TOKEN"))
        {
            assert!(body.lines().any(|kept| kept == line), "{line} in {body}");
        }
    }
}

#[test]
fn bootstrap_declines_an_env_that_belongs_to_another_setup() {
    for (original, named) in [
        (
            "LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=\n",
            "https://a.example",
        ),
        (
            "LABBY_SERVER_URL=http://127.0.0.1:8765\n",
            "http://127.0.0.1:8765",
        ),
        ("LABBY_AUTH_MODE=oauth\n", "LABBY_AUTH_MODE=oauth"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = dir.path().join(".env");
        std::fs::write(&env, original).expect("seed env");
        let BootstrapOutcome::Declined { reason } = bootstrap_at(&env).expect("bootstrap declines")
        else {
            panic!("expected Declined for {original:?}")
        };
        assert!(reason.contains(named), "{reason}");
        assert_eq!(std::fs::read_to_string(&env).unwrap(), original);
    }
}

#[test]
fn concurrent_bootstraps_agree_on_one_token() {
    for original in [None, Some("APPRISE_URL=http://localhost\n")] {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = dir.path().join(".env");
        if let Some(original) = original {
            std::fs::write(&env, original).expect("seed env");
        }
        let tokens = std::thread::scope(|scope| {
            let runs = [0; 4].map(|_| scope.spawn(|| bootstrap_at(&env)));
            runs.map(|run| match run.join().expect("bootstrap thread") {
                Ok(
                    BootstrapOutcome::Created { token, .. }
                    | BootstrapOutcome::AlreadyPresent { token, .. },
                ) => token,
                _ => panic!("every run must end with a token"),
            })
        });
        let saved = super::super::SavedToken::read(&env).expect("read env");
        for token in &tokens {
            assert_eq!(saved.token(), Some(token.as_str()));
        }
    }
}
