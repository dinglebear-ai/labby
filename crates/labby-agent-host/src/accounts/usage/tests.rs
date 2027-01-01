use super::super::tests::{fixture, owner};
use super::*;
use crate::accounts::Accounts;
use crate::{AccountResolver as _, AgentHostError, SecretValue};

fn in_an_hour() -> i64 {
    jiff::Timestamp::now().as_second() + 3600
}

fn report(info: Value) -> Value {
    json!({ "update": { "sessionUpdate": "usage_update", "_meta": { "_claude/rateLimit": info } } })
}

fn window(kind: &str, used: f64, resets_at: i64) -> Value {
    report(json!({
        "status": "allowed", "rateLimitType": kind, "utilization": used, "resetsAt": resets_at,
    }))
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
        Instant::now(),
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
        Instant::now(),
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
        Instant::now(),
        &report(json!({ "status": "allowed", "rateLimitType": "five_hour", "resetsAt": resets })),
    );
    reports.note(
        &account(),
        Instant::now(),
        &report(json!({ "status": "rejected", "rateLimitType": "seven_day", "resetsAt": resets })),
    );
    let (windows, _) = reports.read(&account());
    assert_eq!(windows[0].used_percent, None);
    assert!(!windows[0].limit_reached);
    assert!(windows[1].limit_reached);
}

#[test]
fn a_late_claude_report_takes_nothing_back() {
    let reports = ClaudeReports::default();
    let resets = in_an_hour();
    let note = |params: &Value| reports.note(&account(), Instant::now(), params);
    let first = || reports.read(&account()).0.remove(0);
    note(&window("five_hour", 0.9, resets));
    let read_at = first().read_at;
    note(&window("five_hour", 0.4, resets));
    note(&window("five_hour", 0.95, resets - 60));
    assert_eq!(
        (first().used_percent, first().read_at),
        (Some(90.0), read_at)
    );
    note(&report(
        json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": resets }),
    ));
    note(&window("five_hour", 0.92, resets));
    assert_eq!(
        (first().used_percent, first().limit_reached),
        (Some(92.0), true)
    );
    // The next window starts over.
    note(&window("five_hour", 0.1, resets + 18_000));
    assert_eq!(
        (first().used_percent, first().limit_reached),
        (Some(10.0), false)
    );
    // Refused until nobody knows when: what was said before is wrong.
    note(&report(
        json!({ "status": "rejected", "rateLimitType": "five_hour" }),
    ));
    assert_eq!(reports.read(&account()).0, []);
}

#[test]
fn a_refused_turn_says_that_the_limit_is_reached() {
    let reports = ClaudeReports::default();
    let limit =
        json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": in_an_hour() });
    let params = json!({ "error": { "data": { "errorKind": "rate_limit", "rateLimit": limit } } });
    reports.note(&account(), Instant::now(), &params);
    assert!(reports.read(&account()).0[0].limit_reached);

    assert!(refused_at_limit(&params));
    assert!(refused_at_limit(&json!({ "error": { "code": -32003 } })));
    let warned = json!({ "status": "allowed_warning" });
    assert!(!refused_at_limit(
        &json!({ "error": { "code": -32603, "data": { "rateLimit": warned } } })
    ));
    assert!(!refused_at_limit(&json!({ "stopReason": "end_turn" })));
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
        reports.note(&account(), Instant::now(), &report(info));
    }
    reports.note(&account(), Instant::now(), &json!({}));
    assert_eq!(reports.read(&account()).0, []);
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
        Instant::now(),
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

    let began = Instant::now();
    accounts.remove(&jake, &ids[0]).await.unwrap();
    // A chat that still runs under it says no more of it.
    accounts.note_update(&ids[0], began, &window("five_hour", 0.4, in_an_hour()));
    assert_eq!(accounts.claude_reports.read(&ids[0]).0, []);
}

#[test]
fn codex_windows_are_named_by_their_length_and_model() {
    let ((windows, message), hidden) = codex_reading(&json!({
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
    // No window of Small's shows it.
    assert_eq!(
        message.as_deref(),
        Some("Codex says the limit for Small is reached")
    );
    // Work with other models goes on.
    assert!(!hidden);
    assert_eq!(
        windows
            .iter()
            .map(|window| window.one_model)
            .collect::<Vec<_>>(),
        [false, false, true]
    );
}

#[test]
fn a_block_of_the_whole_codex_account_is_not_hidden_by_one_models_limit() {
    let ((_, message), hidden) = codex_reading(&json!({
        "ordinaryUsageAllowed": false,
        "rateLimitsByLimitId": {
            "codex": { "limitName": "Codex", "primary": { "usedPercent": 40 } },
            "small": { "limitName": "Small", "primary": { "usedPercent": 100 } },
        },
    }));
    assert_eq!(
        message.as_deref(),
        Some("Codex says this account has reached a limit")
    );
    assert!(hidden);
}

#[test]
fn codex_limits_without_a_name_go_by_their_id_and_keep_their_order() {
    let ((windows, _), _) = codex_reading(&json!({
        "rateLimitsByLimitId": {
            "b": { "primary": { "usedPercent": -5, "windowDurationMins": 300 } },
            "a": { "primary": { "usedPercent": "odd" }, "secondary": { "usedPercent": 2, "windowDurationMins": 300 } },
            "codex": { "primary": { "usedPercent": 1, "windowDurationMins": 300 } },
        },
    }));
    let seen: Vec<_> = windows
        .iter()
        .map(|window| (window.name.as_str(), window.used_percent))
        .collect();
    assert_eq!(
        seen,
        [
            ("5-hour", Some(1.0)),
            ("5-hour, a", Some(2.0)),
            ("5-hour, b", None),
        ]
    );
}

#[test]
fn a_codex_spending_limit_is_a_limit_too() {
    let read = |limit: &str, left: i32, reached: bool| {
        codex_reading(&json!({ "rateLimits": {
            "individualLimit": {
                "limit": limit, "used": "5", "remainingPercent": left, "resetsAt": 1_800_000_000,
            },
            "spendControlReached": reached,
        }}))
        .0
    };
    let (windows, message) = read("20", 75, false);
    assert_eq!(
        (
            windows[0].name.as_str(),
            windows[0].used_percent,
            windows[0].limit_reached
        ),
        ("Spending limit", Some(25.0), false)
    );
    assert_eq!(message, None);
    let (windows, message) = read("20", 1, true);
    assert!(windows[0].limit_reached);
    assert_eq!(message, None);
    let (windows, message) = read("unlimited", 100, false);
    assert_eq!(windows, []);
    assert!(message.unwrap().contains("named no limits"));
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
        let ((_, message), hidden) = codex_reading(&answer);
        assert!(message.unwrap().contains(says), "{answer}");
        assert_eq!(hidden, says == "reached a limit", "{answer}");
    }
}

/// A stand-in `codex` that runs `answer` once it is asked for the usage, and
/// an account signed in to with it.
#[cfg(unix)]
async fn answering(answer: &str) -> (tempfile::TempDir, Accounts, AccountId, std::path::PathBuf) {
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
    let (account, login) = accounts
        .add_codex(&owner("user-jake"), "work")
        .await
        .unwrap();
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();
    (dir, accounts, account.id, login.codex_home)
}

#[cfg(unix)]
async fn ask(answer: &str) -> (tempfile::TempDir, AccountUsage) {
    let (dir, accounts, id, home) = answering(answer).await;
    let usage = accounts.usage(&owner("user-jake"), &id).await.unwrap();
    std::fs::rename(home, dir.path().join("home")).unwrap();
    (dir, usage)
}

#[cfg(unix)]
const TWELVE: &str = r#"echo '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":12}}}}'"#;

/// `codex` can be a script around the real program, which a kill of the script
/// alone leaves running.
#[cfg(unix)]
#[tokio::test]
async fn a_read_that_fails_stops_all_that_codex_started() {
    let (_dir, accounts, id, home) = answering(
        r#"(sleep 5; echo alive > "$CODEX_HOME/alive") & head -c 2000000 /dev/zero | tr '\0' a; wait"#,
    )
    .await;
    let usage = accounts.usage(&owner("user-jake"), &id).await.unwrap();
    assert_eq!(usage.message.as_deref(), Some("could not ask Codex"));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!home.join("alive").exists());
}

/// Codex may be renewing the login, which a kill would lose.
#[cfg(unix)]
#[tokio::test]
async fn codex_can_save_its_login_when_nobody_waits_any_more() {
    let (_dir, accounts, id, home) =
        answering(r#"echo up > "$CODEX_HOME/up"; sleep 1; echo saved > "$CODEX_HOME/saved""#).await;
    let read = tokio::spawn({
        let id = id.clone();
        async move { accounts.usage(&owner("user-jake"), &id).await }
    });
    while !home.join("up").is_file() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    read.abort();
    for _ in 0..200 {
        if home.join("saved").is_file() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(home.join("saved").is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn an_answer_counts_though_codex_does_not_stop() {
    let (_dir, usage) = ask(&format!("{TWELVE}\nexec sleep 60")).await;
    assert_eq!(usage.windows[0].used_percent, Some(12.0));
}

#[cfg(unix)]
#[tokio::test]
async fn codex_that_says_too_much_or_nothing_is_given_up() {
    // Given up, but not killed while it may still be saving its login.
    let (_dir, accounts, id, home) = answering(&format!(
        r#"trap '' PIPE; head -c 2000000 /dev/zero | tr '\0' a; echo; {TWELVE}; sleep 0.3; echo saved > "$CODEX_HOME/saved""#
    ))
    .await;
    let usage = accounts.usage(&owner("user-jake"), &id).await.unwrap();
    assert_eq!(usage.message.as_deref(), Some("could not ask Codex"));
    assert!(home.join("saved").is_file(), "killed before it could stop");
    // The clock goes on by itself while nothing else happens.
    let (_dir, accounts, id, _home) = answering("read -r line").await;
    tokio::time::pause();
    let asked = tokio::time::Instant::now();
    let usage = accounts.usage(&owner("user-jake"), &id).await.unwrap();
    assert_eq!(
        usage.message.as_deref(),
        Some("Codex did not answer in time")
    );
    assert!(asked.elapsed() < Duration::from_secs(30));
}

#[cfg(unix)]
#[tokio::test]
async fn an_account_removed_during_a_read_leaves_no_folder() {
    let (_dir, accounts, id, home) = answering(&format!(
        r#"echo up > "$CODEX_HOME/up"; sleep 1; mkdir -p "$CODEX_HOME"; echo {{}} > "$CODEX_HOME/auth.json"; {TWELVE}"#
    ))
    .await;
    let jake = owner("user-jake");
    let remove = async {
        while !home.join("up").is_file() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        accounts.remove(&jake, &id).await.unwrap();
    };
    let (read, ()) = tokio::join!(accounts.usage(&jake, &id), remove);
    assert!(matches!(read, Err(AgentHostError::NotFound(_))));
    assert!(!home.exists());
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

/// Codex can print what its files hold, in whatever encoding that is.
#[cfg(unix)]
#[tokio::test]
async fn an_answer_counts_after_a_line_that_is_not_utf8() {
    let name = r#"printf '{"method":"account/updated","params":{"name":"caf\351"}}\n'"#;
    let (_dir, usage) = ask(&format!("printf 'caf\\351\\n'\n{name}\n{TWELVE}")).await;
    assert_eq!(usage.message, None);
    assert_eq!(usage.windows[0].used_percent, Some(12.0));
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
    assert!(usage.message.unwrap().starts_with("not signed in; "));
    std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();
    let usage = accounts.usage(&jake, &account.id).await.unwrap();
    assert!(usage.message.unwrap().contains("not installed"));
}

/// A reading that fails goes on with the last one, and says so.
#[cfg(unix)]
#[tokio::test]
async fn the_last_known_use_stands_in_when_codex_cannot_say() {
    let (_dir, accounts, id, home) = answering(r#"cat "$CODEX_HOME/answer""#).await;
    let jake = owner("user-jake");
    let resets = in_an_hour();
    let answer = json!({"id": 2, "result": {"rateLimits": {
        "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": resets},
        "secondary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": 1},
    }}});
    std::fs::write(home.join("answer"), format!("{answer}\n")).unwrap();
    let read = accounts.usage(&jake, &id).await.unwrap();
    assert_eq!((read.windows.len(), &read.message), (2, &None));

    std::fs::write(home.join("answer"), "{\"id\":2,\"error\":{\"code\":1}}\n").unwrap();
    let last = accounts.usage(&jake, &id).await.unwrap();
    // The weekly one has started over since.
    assert_eq!(last.windows, read.windows[..1]);
    assert!(last.limit_reached);
    assert_eq!(last.free_from().unwrap().as_second(), resets);
    assert!(
        last.message
            .unwrap()
            .ends_with("this is the last known use")
    );

    // A limit without a time cannot be kept, so nothing of that answer is.
    let fails = std::fs::read(home.join("answer")).unwrap();
    for lost in [
        json!({"ordinaryUsageAllowed": false, "rateLimits": {
            "primary": {"usedPercent": 12, "resetsAt": resets}}}),
        json!({"rateLimits": {"primary": {"usedPercent": 12, "resetsAt": resets},
            "secondary": {"usedPercent": 100}}}),
    ] {
        let answer = json!({"id": 2, "result": lost});
        std::fs::write(home.join("answer"), format!("{answer}\n")).unwrap();
        assert!(accounts.usage(&jake, &id).await.unwrap().limit_reached);
        std::fs::write(home.join("answer"), &fails).unwrap();
        assert_eq!(accounts.usage(&jake, &id).await.unwrap().windows, []);
    }

    // Another login can be another plan.
    let again = Ok(((read.windows.clone(), None), false));
    accounts.claude_reports.or_last(&id, Instant::now(), again);
    assert_eq!(accounts.usage(&jake, &id).await.unwrap().windows.len(), 1);
    accounts.claude_reports.forget(&id);
    let last = accounts.usage(&jake, &id).await.unwrap();
    assert_eq!(last.windows, []);
    assert!(!last.message.unwrap().contains("last known"));
    // Nor does an answer count that was asked for before that.
    let asked = Instant::now();
    accounts.claude_reports.forget(&id);
    let late = Ok(((read.windows, None), false));
    accounts.claude_reports.or_last(&id, asked, late);
    let last = accounts.usage(&jake, &id).await.unwrap();
    assert_eq!(last.windows, []);
}

#[test]
fn an_account_is_free_when_its_last_used_up_limit_starts_over() {
    let limit = |limit_reached, one_model, resets: Option<i64>| UsageWindow {
        name: "w".into(),
        used_percent: None,
        limit_reached,
        one_model,
        resets_at: resets.map(|at| jiff::Timestamp::from_second(at).unwrap()),
        read_at: jiff::Timestamp::now(),
    };
    let free = |windows| {
        let usage = AccountUsage {
            account_id: account(),
            windows,
            limit_reached: true,
            message: None,
        };
        usage.free_from().map(jiff::Timestamp::as_second)
    };
    let (soon, later) = (limit(true, false, Some(5)), limit(true, false, Some(9)));
    let others = [limit(false, false, Some(20)), limit(true, true, Some(30))];
    let all = [&[later.clone(), soon.clone()], &others[..]].concat();
    assert_eq!(free(all), Some(9));
    assert_eq!(free(vec![soon, limit(true, false, None)]), None);
    assert_eq!(free(Vec::new()), None);
}

/// Who picks an account sees which one would only refuse them.
#[tokio::test]
async fn an_account_at_its_limit_says_so_where_one_is_picked() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let mut ids = Vec::new();
    for label in ["one", "two"] {
        let token = SecretValue::new("not-real");
        ids.push(accounts.add_claude(&jake, label, token).await.unwrap().id);
    }
    let abouts = || async {
        let offered = accounts.session_config_property(&jake, crate::ProviderKind::Claude);
        offered.await.unwrap().unwrap().enum_descriptions
    };
    assert_eq!(abouts().await, None);
    let resets = in_an_hour();
    let refused = json!({"error": {"data": {"rateLimit": {
        "status": "rejected", "rateLimitType": "seven_day", "resetsAt": resets,
    }}}});
    accounts.note_update(&ids[1], Instant::now(), &refused);
    let at = jiff::Timestamp::from_second(resets).unwrap();
    let about = format!("At its limit until {}", at.strftime("%b %-d, %H:%M UTC"));
    assert_eq!(abouts().await, Some(vec![String::new(), about]));
}
