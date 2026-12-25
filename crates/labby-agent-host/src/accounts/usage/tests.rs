use super::super::tests::{fixture, owner};
use super::*;
use crate::{AccountResolver as _, AgentHostError, SecretValue};

fn in_an_hour() -> i64 {
    jiff::Timestamp::now().as_second() + 3600
}

fn report(info: Value) -> Value {
    json!({ "update": { "sessionUpdate": "usage_update", "_meta": { "_claude/rateLimit": info } } })
}

fn account() -> AccountId {
    AccountId::new("a")
}

#[test]
fn a_claude_report_gives_every_window_it_measured() {
    let reports = ClaudeReports::default();
    let resets = in_an_hour();
    reports.note(
        &account(),
        &report(json!({
            "status": "allowed_warning", "rateLimitType": "seven_day",
            "utilization": 0.91, "resetsAt": resets,
            "unifiedWindows": {
                "five_hour": { "utilization": 0.17, "resetsAt": resets, "status": "allowed" },
                "seven_day": { "utilization": 0.5, "resetsAt": resets, "status": "allowed" },
            },
        })),
    );
    let (windows, message) = reports.read(&account());
    let seen: Vec<_> = windows
        .iter()
        .map(|window| {
            (
                window.name.as_str(),
                window.used_percent,
                window.limit_reached,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [("5-hour", Some(17.0), false), ("Weekly", Some(91.0), false)]
    );
    assert_eq!(message, None);
}

#[test]
fn a_claude_window_leaves_when_it_resets() {
    let reports = ClaudeReports::default();
    let past = jiff::Timestamp::now().as_second() - 1;
    reports.note(
        &account(),
        &report(json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": past })),
    );
    let (windows, message) = reports.read(&account());
    assert_eq!(windows, []);
    assert!(message.unwrap().contains("not known yet"));
}

#[test]
fn a_claude_window_without_a_percentage_is_not_shown_as_unused() {
    let reports = ClaudeReports::default();
    let resets = in_an_hour();
    reports.note(
        &account(),
        &report(json!({ "status": "allowed", "rateLimitType": "five_hour", "resetsAt": resets })),
    );
    reports.note(
        &account(),
        &report(json!({ "status": "rejected", "rateLimitType": "seven_day", "resetsAt": resets })),
    );
    let (windows, _) = reports.read(&account());
    assert_eq!(windows[0].used_percent, None);
    assert!(!windows[0].limit_reached);
    assert!(windows[1].limit_reached);
}

#[test]
fn odd_claude_reports_change_nothing() {
    let reports = ClaudeReports::default();
    for info in [
        json!(null),
        json!("text"),
        json!([1]),
        json!({ "rateLimitType": "five_hour", "resetsAt": "soon" }),
        json!({ "rateLimitType": "five_hour", "resetsAt": 1e300 }),
        json!({ "rateLimitType": "new_kind", "resetsAt": in_an_hour() }),
        json!({ "unifiedWindows": [], "rateLimitType": 5 }),
    ] {
        reports.note(&account(), &report(info));
    }
    reports.note(&account(), &json!({}));
    assert!(reports.lock().is_empty());
}

#[tokio::test]
async fn usage_is_the_owners_alone_and_goes_with_the_account() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let mut ids = Vec::new();
    for label in ["personal", "work"] {
        let added = accounts.add_claude(&jake, label, SecretValue::new("tok"));
        ids.push(added.await.unwrap().id);
    }
    accounts.note_update(
        &ids[0],
        &report(json!({
            "status": "allowed", "rateLimitType": "five_hour",
            "utilization": 0.4, "resetsAt": in_an_hour(),
        })),
    );
    let usage = accounts.usage(&jake, &ids[0]).await.unwrap();
    assert_eq!(usage.windows[0].used_percent, Some(40.0));
    // The other account has not said anything.
    let other = accounts.usage(&jake, &ids[1]).await.unwrap();
    assert!(other.windows.is_empty() && other.message.is_some());
    assert!(matches!(
        accounts.usage(&owner("user-eli"), &ids[0]).await,
        Err(AgentHostError::Forbidden)
    ));

    accounts.remove(&jake, &ids[0]).await.unwrap();
    assert!(accounts.claude_reports.lock().is_empty());
}

#[test]
fn codex_windows_are_named_by_their_length_and_model() {
    let (windows, message) = codex_reading(&json!({
        "rateLimits": { "primary": { "usedPercent": 1 } },
        "rateLimitsByLimitId": {
            "codex": {
                "limitName": null,
                "primary": { "usedPercent": 25, "windowDurationMins": 300, "resetsAt": 1_800_000_000 },
                "secondary": { "usedPercent": 100, "windowDurationMins": 10_080, "resetsAt": null },
            },
            "small": {
                "limitName": "Small",
                "primary": { "usedPercent": 3, "windowDurationMins": 1440 },
                "rateLimitReachedType": "rate_limit_reached",
            },
        },
    }));
    let seen: Vec<_> = windows
        .iter()
        .map(|window| {
            (
                window.name.as_str(),
                window.used_percent,
                window.limit_reached,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("5-hour", Some(25.0), false),
            ("Weekly", Some(100.0), true),
            ("1-day, Small", Some(3.0), false),
        ]
    );
    assert_eq!(windows[0].resets_at.unwrap().as_second(), 1_800_000_000);
    assert_eq!(message, None);
}

#[test]
fn codex_answers_without_windows_say_so() {
    for (answer, says) in [
        (json!({}), "named no limits"),
        (json!({ "rateLimits": {} }), "named no limits"),
        (
            json!({ "rateLimits": { "rateLimitReachedType": "workspace_owner_credits_depleted" } }),
            "reached a limit",
        ),
        (
            json!({
                "ordinaryUsageAllowed": false,
                "rateLimits": { "primary": { "usedPercent": 40 } },
            }),
            "reached a limit",
        ),
    ] {
        let (_, message) = codex_reading(&answer);
        assert!(message.unwrap().contains(says), "{answer}");
    }
}

/// A stand-in `codex` that answers the usage read with `answer`.
#[cfg(unix)]
async fn ask(answer: &str) -> (tempfile::TempDir, AccountUsage) {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, accounts) = fixture();
    let fake = dir.path().join("fake-codex");
    std::fs::write(
        &fake,
        format!(
            r#"#!/bin/sh
[ "$1" = app-server ] || exit 1
[ -z "$CARGO_PKG_NAME" ] || exit 1
[ "$(pwd -P)" = "$(cd "$CODEX_HOME" && pwd -P)" ] || exit 1
read -r line; case "$line" in *'"initialize"'*) ;; *) exit 1 ;; esac
echo 'a line that is not JSON'
echo '{{"id":1,"result":{{}}}}'
read -r line; case "$line" in *'"initialized"'*) ;; *) exit 1 ;; esac
read -r line; case "$line" in *'"account/rateLimits/read"'*) ;; *) exit 1 ;; esac
echo '{{"method":"account/updated","params":{{}}}}'
{answer}
# Waits for its input to close, then leaves a mark.
read -r line
echo stopped > "$CODEX_HOME/stopped"
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let accounts = accounts.with_codex_program(&fake);
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();
    let usage = accounts.usage(&jake, &account.id).await.unwrap();
    std::fs::rename(login.codex_home, dir.path().join("home")).unwrap();
    (dir, usage)
}

#[cfg(unix)]
#[tokio::test]
async fn codex_is_asked_in_the_accounts_home_and_stops_afterwards() {
    let (dir, usage) = ask(
        r#"echo '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":12,"windowDurationMins":300}}}}'"#,
    )
    .await;
    assert_eq!(usage.message, None);
    assert_eq!(usage.windows[0].used_percent, Some(12.0));
    assert!(dir.path().join("home/stopped").is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn a_codex_failure_is_told_without_its_text() {
    let (_dir, usage) =
        ask(r#"echo '{"id":2,"error":{"code":-32600,"message":"made-up-secret"}}'"#).await;
    assert_eq!(usage.windows, []);
    assert!(!usage.message.unwrap().contains("made-up-secret"));
    let (_dir, usage) = ask("exit 3").await;
    assert_eq!(usage.message.as_deref(), Some("could not ask Codex"));
}

#[tokio::test]
async fn codex_that_is_not_there_or_not_signed_in_is_said() {
    let (dir, accounts) = fixture();
    let accounts = accounts.with_codex_program(dir.path().join("no-such-codex"));
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    let usage = accounts.usage(&jake, &account.id).await.unwrap();
    assert_eq!(usage.message.as_deref(), Some("not signed in"));
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();
    let usage = accounts.usage(&jake, &account.id).await.unwrap();
    assert!(usage.message.unwrap().contains("not installed"));
}
