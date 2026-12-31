use std::sync::Arc;

use labby_runtime::work::{self, Kind};

use super::*;
use crate::in_place::control::Control;
use crate::in_place::door::Door;

const BRIEF: Patience = Patience {
    silent: Duration::from_millis(300),
    copying: Duration::from_millis(300),
    starting: Duration::from_millis(300),
};

fn root() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    root
}

fn handoff(root: &Path, wait: Duration) -> Handoff {
    Handoff {
        root: root.to_path_buf(),
        ..Handoff::restart(Wait::UpTo(wait))
    }
}

async fn new_version(root: &Path, ready: bool) -> (Control, Arc<Door>) {
    order::write(root, &Order::new("new".into())).unwrap();
    let door = Door::held(root);
    let control = Control::start(root, Arc::clone(&door), "new".into())
        .await
        .unwrap();
    control.ready_when(move || Box::pin(async move { ready }));
    (control, door)
}

#[tokio::test]
async fn it_waits_for_work_and_then_closes_the_door() {
    let root = root();
    let door = Door::open();
    let _control = Control::start(root.path(), Arc::clone(&door), "old".into())
        .await
        .unwrap();
    let work = work::begin(Kind::Script);
    let handoff = handoff(root.path(), Duration::from_secs(20));
    let closing = handoff.close();
    tokio::pin!(closing);
    tokio::time::timeout(LOOK * 3, &mut closing)
        .await
        .unwrap_err();
    assert_eq!(door.position(), Position::Open);
    drop(work);
    closing.await.unwrap();
    assert_eq!(door.position(), Position::Closed);
    // Nothing was restarted, so undoing it is to open the door.
    handoff.undo().await.unwrap();
    assert_eq!(door.position(), Position::Open);
}

#[tokio::test]
async fn it_gives_up_when_the_work_does_not_end() {
    let root = root();
    let door = Door::open();
    let _control = Control::start(root.path(), Arc::clone(&door), "old".into())
        .await
        .unwrap();
    let _work = (work::begin(Kind::Agent), work::begin(Kind::Agent));
    let error = handoff(root.path(), Duration::ZERO)
        .wait()
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "host_service_busy");
    assert!(error.user_message().contains("2 agent turns"), "{error:?}");
    assert_eq!(door.position(), Position::Open);
}

#[tokio::test]
async fn a_version_without_the_socket_is_not_waited_for() {
    let root = root();
    let handoff = handoff(root.path(), Duration::from_mins(5));
    handoff.wait().await.unwrap();
    handoff.close().await.unwrap();
}

#[tokio::test]
async fn a_version_that_is_ready_is_released() {
    let root = root();
    let (_control, door) = new_version(root.path(), true).await;
    let copying = Arc::clone(&door);
    tokio::spawn(async move {
        tokio::time::sleep(LOOK).await;
        copying.copied();
    });
    let released = Cell::new(false);
    release(root.path(), "new", BRIEF, async || true, &released)
        .await
        .unwrap();
    assert!(released.get() && door.is_released());
    refuse_unfinished(root.path()).unwrap();
}

#[tokio::test]
async fn one_that_is_not_is_never_released() {
    let root = root();
    let released = Cell::new(false);
    release(root.path(), "new", BRIEF, async || true, &released)
        .await
        .unwrap_err();
    let (_control, door) = new_version(root.path(), false).await;
    for expected in ["copying", "ready"] {
        let error = release(root.path(), "new", BRIEF, async || true, &released)
            .await
            .unwrap_err();
        assert!(error.user_message().contains(expected), "{error:?}");
        door.copied();
    }
    release(root.path(), "newer", BRIEF, async || true, &released)
        .await
        .unwrap_err();
    let patient = Patience {
        starting: Duration::from_mins(5),
        ..BRIEF
    };
    let error = release(root.path(), "new", patient, async || false, &released)
        .await
        .unwrap_err();
    assert!(error.user_message().contains("ended"), "{error:?}");
    assert!(!released.get() && !door.is_released());
    refuse_unfinished(root.path()).unwrap_err();
}

#[test]
fn work_is_named_in_words() {
    let running = [("event delivery", 2), ("agent turn", 1), ("request", 3)]
        .map(|(kind, count)| (kind.to_owned(), count));
    assert_eq!(
        in_words(&running.into()),
        "1 agent turn, 2 event deliveries, 3 requests"
    );
}

#[tokio::test]
async fn one_that_cannot_open_its_door_is_given_up() {
    let root = root();
    let (_control, door) = new_version(root.path(), true).await;
    door.copied();
    let order = root.path().join(order::FILE);
    std::fs::remove_file(&order).unwrap();
    // Not even root can remove this as a file.
    std::fs::create_dir(&order).unwrap();
    let released = Cell::new(false);
    let error = release(root.path(), "new", BRIEF, async || true, &released)
        .await
        .unwrap_err();
    assert!(error.user_message().contains("order"), "{error:?}");
    assert!(!released.get() && !door.is_released());
}
