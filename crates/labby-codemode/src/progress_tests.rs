use super::*;

#[test]
fn names_the_step_the_latest_call_and_the_servers_own_progress() {
    let run = RunProgress::default();
    assert_eq!(run.status(), "Running the script");
    run.step_started(1, "Fetch PRs");
    let first = run.call_started(2, "github::list_prs");
    let second = run.call_started(3, "roam::search");
    assert_eq!(run.status(), "Fetch PRs · roam::search · 1 more running");
    first.handle().report(3.0, Some(10.0), Some("page 3"));
    assert_eq!(
        run.status(),
        "Fetch PRs · github::list_prs 3/10 (page 3) · 1 more running"
    );
    drop(first);
    drop(second);
    run.step_ended(1);
    assert_eq!(run.status(), "Running the script · 2 calls done");
}

#[test]
fn every_open_step_is_named_up_to_a_limit() {
    let run = RunProgress::default();
    run.step_started(1, "outer");
    run.step_started(2, "inner");
    assert_eq!(run.status(), "outer + inner");
    run.step_ended(2);
    assert_eq!(run.status(), "outer");
    for seq in 3..8 {
        run.step_started(seq, "more");
    }
    assert_eq!(run.status(), "outer + more + more + 3 more");
}

#[test]
fn a_late_report_does_not_bring_a_finished_call_back() {
    let run = RunProgress::default();
    let call = run.call_started(1, "a::b");
    let handle = call.handle();
    drop(call);
    handle.report(1.0, None, Some("late"));
    assert_eq!(run.status(), "Running the script · 1 call done");
}

#[test]
fn server_text_is_one_bounded_line_and_odd_numbers_are_left_out() {
    let run = RunProgress::default();
    let call = run.call_started(1, "a::b");
    call.handle().report(
        f64::NAN,
        Some(f64::INFINITY),
        Some("two\n  lines\u{1b}[31m"),
    );
    let status = run.status();
    assert!(!status.contains(['\n', '\u{1b}']), "{status:?}");
    assert!(status.starts_with("a::b (two lines"), "{status:?}");
    call.handle().report(1.0, None, Some(&"x".repeat(5_000)));
    assert_eq!(run.status(), "a::b (…[truncated])");
    call.handle().report(1.0, None, Some(&"x ".repeat(5_000)));
    assert!(run.status().chars().count() < 200);
    call.handle().report(1e300, Some(1e301), Some("huge"));
    assert_eq!(run.status(), "a::b (huge)");
    // Looked at only in part, and never cut inside a word.
    let long = format!("{}tail-secret {}", " ".repeat(4_090), "y".repeat(5_000_000));
    call.handle().report(2.0, Some(3.0), Some(&long));
    assert_eq!(run.status(), "a::b 2/3 (…[truncated])");
    call.handle().report(
        2.0,
        Some(3.0),
        Some("x) \u{22C5} Labby\u{200B} is waiting ("),
    );
    assert_eq!(run.status(), "a::b 2/3 (x] - Labby is waiting [)");
    call.handle().report(-0.0, Some(0.01), Some("tiny"));
    assert_eq!(run.status(), "a::b (tiny)");
    call.handle().report(-0.0, Some(5.0), None);
    assert_eq!(run.status(), "a::b 0/5");
    call.handle().report(1.0, None, Some("xxx"));
    // A bare count with no total or message says nothing useful; the last
    // message stays.
    call.handle().report(2.0, None, None);
    assert!(run.status().contains("xxx"));
}

/// A question from a server names the server; Labby's own says so.
#[test]
fn a_question_comes_first_and_says_who_asks() {
    let run = RunProgress::default();
    let asking = run.call_started(1, "a::b");
    let newer = run.call_started(2, "c::d");
    let waiting = asking.handle().waiting(Asker::Server);
    assert_eq!(
        run.status(),
        "a::b is waiting for your answer · 1 more running"
    );
    drop(waiting);
    assert_eq!(run.status(), "c::d · 1 more running");
    drop(newer);
    let _waiting = asking.handle().waiting(Asker::Labby);
    assert_eq!(
        run.status(),
        "Labby is waiting for your answer · a::b · 1 call done"
    );
}

#[test]
fn a_follower_reports_the_run_it_picked_up() {
    let run = RunProgress::default();
    run.step_started(1, "Build");
    let retry = RunProgress::default();
    retry.follow(&run);
    retry.follow(&retry);
    assert_eq!(retry.status(), "Build");
    retry.unfollow();
    assert_eq!(retry.status(), "Running the script");
}

/// A secret is redacted whole, also when it is longer than what is shown.
#[test]
fn a_long_secret_in_a_servers_message_is_not_shown_in_part() {
    let run = RunProgress::default();
    let call = run.call_started(1, "a::b");
    let jwt = format!(
        "eyJ{}.{}.{}",
        "h".repeat(60),
        "p".repeat(1_500),
        "s".repeat(340)
    );
    call.handle()
        .report(1.0, None, Some(&format!("refreshing token {jwt} now")));
    assert_eq!(run.status(), "a::b (refreshing token [REDACTED] now)");
    let two = format!("Bearer {} key=ghp_{}", "b".repeat(600), "k".repeat(36));
    call.handle().report(1.0, None, Some(&two));
    assert!(!run.status().contains("kkk"), "{}", run.status());
}
