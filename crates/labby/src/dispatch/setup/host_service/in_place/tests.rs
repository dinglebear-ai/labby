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
async fn a_version_that_was_left_held_is_not_waited_for() {
    let root = root();
    let (_control, door) = new_version(root.path(), false).await;
    let handoff = handoff(root.path(), Duration::ZERO);
    handoff.close().await.unwrap();
    door.copied();
    handoff.close().await.unwrap();
    assert_eq!(door.position(), Position::Held);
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
async fn one_that_does_not_answer_is_taken_for_busy() {
    let root = root();
    let socket = root.path().join(control::SOCKET);
    let silent = tokio::net::UnixListener::bind(&socket).unwrap();
    let hangs_up = tokio::spawn(async move {
        loop {
            drop(silent.accept().await.unwrap());
        }
    });
    let brief = handoff(root.path(), LOOK * 3);
    for error in [brief.wait().await, brief.close().await] {
        let error = error.unwrap_err();
        assert_eq!(error.kind(), "host_service_busy");
        assert!(error.user_message().contains("does not say"), "{error:?}");
    }
    // Its socket is still there, but it ended.
    hangs_up.abort();
    drop(hangs_up.await);
    assert!(socket.exists());
    brief.wait().await.unwrap();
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

#[tokio::test]
async fn the_order_is_there_before_the_program_it_is_about() {
    let root = root();
    let source = root.path().join("source");
    let installed = root.path().join("installed");
    std::fs::write(&installed, "old").unwrap();
    let mut handoff = handoff(root.path(), Duration::ZERO);
    handoff.order = Some(Order::new("new".into()));
    handoff.program = Some((source.clone(), installed.clone()));
    // Cut off in between, here by a program that is not there.
    handoff.put_in_place().unwrap_err();
    assert!(order::read(root.path()).unwrap().is_some());
    assert_eq!(std::fs::read(&installed).unwrap(), b"old");
    // Nothing was restarted, so nothing may be left for the next start.
    handoff.undo().await.unwrap();
    assert!(order::read(root.path()).unwrap().is_none());
    std::fs::write(&source, "new").unwrap();
    handoff.put_in_place().unwrap();
    assert!(order::read(root.path()).unwrap().is_some());
    assert_eq!(std::fs::read(&installed).unwrap(), b"new");
}

#[tokio::test]
async fn an_order_that_was_taken_back_meanwhile_is_written_again() {
    use std::io::Write as _;

    let root = root();
    let source = root.path().join("source");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&source)
            .status()
            .unwrap()
            .success()
    );
    let mut handoff = handoff(root.path(), Duration::ZERO);
    let order = Order::new("new".into());
    handoff.order = Some(order.clone());
    handoff.program = Some((source.clone(), root.path().join("installed")));
    // The older program starts while the new one is copied.
    let at = root.path().to_path_buf();
    let older = std::thread::spawn(move || {
        let mut program = std::fs::File::options().write(true).open(source).unwrap();
        order::retire(&at).unwrap();
        program.write_all(b"new").unwrap();
    });
    handoff.put_in_place().unwrap();
    older.join().unwrap();
    assert_eq!(order::read(root.path()).unwrap(), Some(order));
}

#[test]
fn the_watchdog_is_quiet_only_while_the_command_runs() {
    let root = root();
    let path = root.path().join("lock");
    let quiet = quiet_watchdog(&path).unwrap();
    let probe = std::fs::File::open(&path).unwrap();
    probe.try_lock().unwrap_err();
    drop(quiet);
    probe.try_lock().unwrap();
}

#[test]
fn an_order_that_was_cut_off_is_finished_or_forgotten() {
    let root = root();
    let installed = root.path().join("installed");
    std::fs::write(&installed, "new").unwrap();
    let order = Order::new(order::digest(&installed).unwrap());
    order::write(root.path(), &order).unwrap();
    assert_eq!(
        left_order(root.path(), &installed).unwrap(),
        Some(order.clone())
    );
    // Once the new version has a copy, it may have changed the state.
    state_copy::take(root.path(), &order.id, &[]).unwrap();
    forget_unstarted(root.path()).unwrap();
    assert!(order::read(root.path()).unwrap().is_some());
    // That copy stays, and says nothing about the next update.
    let next = Order::new("next".into());
    order::write(root.path(), &next).unwrap();
    assert_eq!(left_order(root.path(), &installed).unwrap(), None);
    forget_unstarted(root.path()).unwrap();
    assert!(order::read(root.path()).unwrap().is_none());
}
