use super::*;

#[test]
fn a_nested_adapter_carries_both_names() {
    assert_eq!(run_env(None, "b"), "b");
    assert_eq!(run_env(Some(""), "b"), "b");
    assert_eq!(run_env(Some("a"), "b"), "a,b");
    assert_ne!(new_run(), new_run());
}

#[cfg(target_os = "linux")]
#[test]
fn only_a_whole_name_in_its_own_variable_counts() {
    let environ = b"PATH=/bin\0LABBY_AGENT_RUN=aa,bb\0ODD=\xff";
    assert!(linux::names(environ, "aa") && linux::names(environ, "bb"));
    for other in ["a", "b", "aa,bb", "/bin", ""] {
        assert!(!linux::names(environ, other), "{other}");
    }
    assert!(!linux::names(
        b"NOT_LABBY_AGENT_RUN=aa\0LABBY_AGENT_RUN_2=aa",
        "aa"
    ));
    assert!(!linux::names(b"NOTE=LABBY_AGENT_RUN=aa\0", "aa"));
    assert!(!linux::names(b"", "aa"));
}

/// Programs that follow one another, each in a session of its own, so that
/// none is there for long.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_program_that_keeps_starting_itself_again_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let beats = dir.path().join("beats");
    let script = dir.path().join("again.sh");
    let text = "trap '' TERM\necho >> \"$1\"\nsleep 0.03\nsetsid sh \"$0\" \"$1\" &\n";
    std::fs::write(&script, text).unwrap();
    let run = new_run();
    let mut first = tokio::process::Command::new("sh")
        .args([&script, &beats])
        .env(RUN_ENV, &run)
        .spawn()
        .unwrap();
    first.wait().await.unwrap();
    let count = || std::fs::read(&beats).unwrap().len();
    // The first shell can exit before its detached successor has run.
    super::super::conformance_tests::eventually(|| count() > 1).await;
    let _scope = stop(&run, Duration::from_millis(100), UpdateLease::new(())).await;
    let seen = count();
    assert!(seen > 1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(count(), seen, "it goes on");
}

#[tokio::test]
async fn a_timed_out_cleanup_keeps_its_lease_until_the_actual_worker_returns() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Count(Arc<AtomicUsize>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let active = Arc::new(AtomicUsize::new(1));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let outcome = observe_cleanup(
        UpdateLease::new(Count(active.clone())),
        Duration::from_millis(10),
        move || {
            held.recv().unwrap();
            ScopeObservation::NoMembersObserved
        },
    )
    .await;
    assert_eq!(outcome, ScopeObservation::Unknown);
    assert_eq!(active.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while active.load(Ordering::SeqCst) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cleanup_worker_failure_is_not_no_members_observed() {
    assert_eq!(
        observe_cleanup(UpdateLease::new(()), Duration::from_secs(1), || panic!(
            "synthetic worker failed"
        ),)
        .await,
        ScopeObservation::Unknown
    );
    assert_eq!(
        observe_cleanup(UpdateLease::new(()), Duration::from_secs(1), || {
            ScopeObservation::NoMembersObserved
        },)
        .await,
        ScopeObservation::NoMembersObserved
    );
}
