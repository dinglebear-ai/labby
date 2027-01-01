use std::time::{Duration, Instant};

use super::holds_secret;

#[test]
fn keeps_facts_that_only_talk_about_a_secret_or_name_a_path() {
    for text in [
        "The lab root password is required",
        "The API key is stored in Vault",
        "The token is 1Password-managed",
        "For Atlas, the checkout is at /Users/fixture/workspace/atlas/e2e-checkout",
        "Atlas specs live in tests/specs/dashboard/notifications-settings.spec.ts",
        "For Atlas, name branches fixture-lane-three-inspection-followups-later",
        "Fixture builds go to /Users/Fixture/Code/MyProject2/src/README/components-v2",
        "The password is **required**",
        "The password is required!",
        "The API key is $ATLAS_API_KEY",
        "The API key is `$ATLAS_API_KEY_2`.",
        "The token is ${LAB_TOKEN2}",
        "The token is /run/secrets/lab2",
        "The API key is ~/.atlas/key2",
        "The passcode is 6-digit",
        "The password is base64-encoded",
        "The API key for Atlas is per-host, on 10.0.0.5",
        "The token for the host whose address is 10.0.0.12 lives in Vault",
        "My password manager is 1Password",
        "Fixed in 5e2271138 on lane-2",
        "Clone from https://github.com/example/atlas.git",
        "Use docker://example/atlas:1.2@sha256:0123456789abcdef",
        "Basic training starts on Tuesdays",
        "The access key ring hangs by the door",
        "Use bearer authentication for the API",
        "Name primary keys pk_customer_id",
        "Password: required for sudo",
        "Token: stored in Vault",
    ] {
        assert!(!holds_secret(text), "{text}");
    }
}

#[test]
fn finds_passwords_tokens_and_keys() {
    let long = [
        format!("Linear key lin_api_{}", "aB3".repeat(7)),
        format!("The lab uses AKIA{}", "A1".repeat(8)),
        format!("Push with ghp_{}", "aB3".repeat(10)),
        format!("The bot is xoxb-{}", "a1".repeat(8)),
        format!(
            "Use {}.{}.abc for the relay",
            "eyJhbGciOiJIUzI1", "eyJzdWIiOiIx"
        ),
        format!("-----BEGIN {} KEY-----", "RSA PRIVATE"),
    ];
    for text in long.iter().map(String::as_str).chain([
        "The deploy api_key=abcdef123456",
        "Use Bearer abcdefghijklmnop for the relay",
        "The relay key is Zx81KqP0aLmN3vR7tY2uW9sE4dF6gH1jK5lQ8bC0mT2",
        "Pin to 0123456789abcdef0123456789abcdef01234567 forever",
        "The relay credential is Zx81KqP0aLmN3/vR7tY2uW9sE4d/F6gH1jK5lQ8bC0mT2",
        "Use Zx81KqP0aLmN3-vR7tY2uW9sE4d_F6gH1jK5lQ8bC0mT2 for the relay",
        "The fixture secret is wJalrXUtnFEMI/K7MDENG/bPxRfiCYFIXTUREKEY",
        "Recovery code 8f3a-91bc-04de-7a2f-c3b1-55e0-9d4a-be12-6c7f-a0d3",
        "The lab root password is Tr0ub4dor&3",
        "Their API key was “x9-made-up”",
        "The password for root on tower-2 is Tr0ub4dor&3",
        "The API key for Atlas is ab12cd34",
        "The password is: Tr0ub4dor&3",
        "The password is now Tr0ub4dor&3",
        "The password was set to Tr0ub4dor&3",
        "The password is `Tr0ub4dor&3`",
        "The password is **Tr0ub4dor&3**",
        "**Password**: Tr0ub4dor&3",
        "LAB_PASSWORD=hunter22",
        "LAB_PASSWORD is hunter22",
        "The secret key is ab12cd34",
        "The passphrase is\nTr0ub4dor&3",
        "The password is $HUNTER2",
        "The password is $ecretword",
        "The database is postgres://root:hunter2@tower-2/db",
        r#"{"private_key": "ab12cd34ef56gh78"}"#,
        "Run it with --deploy-token ab12cd34ef56",
        "Send Authorization: Basic dXNlcjpwYXNz",
        "Sign in with Basic dXNlcjpwYXNzd29yZA==",
        "password=made-up-secret",
    ]) {
        assert!(holds_secret(text), "{text}");
    }
}

#[test]
fn answers_near_misses_at_once() {
    let started = Instant::now();
    holds_secret(&format!("My folder is /{}Z/1", "a".repeat(900)));
    for piece in [
        "password for a b ",
        "password for ",
        "password is \"*",
        "token is $a_",
        "token*",
        "a-",
        "://a:",
        "secret key ",
        "token=",
        "é password is ",
    ] {
        let text: String = piece.repeat(200).chars().take(1000).collect();
        holds_secret(&text);
    }
    assert!(started.elapsed() < Duration::from_secs(5));
}
