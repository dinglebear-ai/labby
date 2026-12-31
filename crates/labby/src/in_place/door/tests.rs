use super::*;

async fn admitted(door: &Door) -> bool {
    matches!(door.enter().await, Entry::Admitted(_))
}

#[tokio::test]
async fn the_door_closes_only_when_nothing_runs() {
    let door = Door::open();
    let Entry::Admitted(work) = door.enter().await else {
        panic!("an open door refused a request");
    };
    assert!(!door.close_if_idle());
    assert_eq!(door.position(), Position::Open);
    drop(work);
    assert!(door.close_if_idle());
    assert!(!admitted(&door).await);
    door.release().unwrap();
    assert!(admitted(&door).await);
}

#[tokio::test]
async fn a_door_closed_for_nothing_opens_again() {
    let door = Door::open();
    assert!(door.close_if_idle());
    let Some(before) = Instant::now().checked_sub(CLOSED_FOR) else {
        return; // The computer has just started.
    };
    door.inner.lock().unwrap().closed_at = before;
    assert!(admitted(&door).await);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn requests_wait_for_the_new_version_and_the_order_goes_first() {
    use super::super::order;

    let root = tempfile::tempdir().unwrap();
    order::write(root.path(), &order::Order::new("ab".into())).unwrap();
    let door = Door::held(root.path());
    let waiting = tokio::spawn({
        let door = Arc::clone(&door);
        async move { admitted(&door).await }
    });
    tokio::task::yield_now().await;
    door.release().unwrap_err();
    door.copied();
    assert!(!door.is_released());
    assert!(!waiting.is_finished());
    door.release().unwrap();
    assert_eq!(order::read(root.path()).unwrap(), None);
    assert!(door.is_released());
    assert!(waiting.await.unwrap());
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn a_request_does_not_wait_forever() {
    let door = Door::held(Path::new("/nonexistent"));
    assert!(!admitted(&door).await);
}
