use super::*;
use crate::in_place::order::{self, Order};

fn root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    root
}

#[tokio::test]
async fn it_says_what_runs_and_closes_when_nothing_does() {
    let root = root();
    let control = Control::start(root.path(), Door::open(), "ab".into())
        .await
        .unwrap();
    let work = work::begin(Kind::Agent);
    let answer = ask(root.path(), Ask::Close).await.unwrap();
    assert_eq!(answer.door, Position::Open);
    assert_eq!(answer.running, BTreeMap::from([("agent turn".into(), 1)]));
    assert_eq!((answer.sha256.as_str(), answer.ready), ("ab", false));
    drop(work);
    let answer = ask(root.path(), Ask::Close).await.unwrap();
    assert_eq!(answer.door, Position::Closed);
    let answer = ask(root.path(), Ask::Open).await.unwrap();
    assert_eq!(answer.door, Position::Open);
    drop(control);
    assert!(!root.path().join(SOCKET).exists());
    ask(root.path(), Ask::Status).await.unwrap_err();
}

#[tokio::test]
async fn a_crashed_versions_socket_is_replaced_but_no_other_file() {
    let root = root();
    let path = root.path().join(SOCKET);
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    let control = Control::start(root.path(), Door::open(), "ab".into())
        .await
        .unwrap();
    ask(root.path(), Ask::Status).await.unwrap();
    drop(control);
    fs::write(&path, "kept").unwrap();
    assert!(
        Control::start(root.path(), Door::open(), "ab".into())
            .await
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), b"kept");
}

#[tokio::test]
async fn a_folder_open_to_others_gets_no_socket() {
    let root = root();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o750)).unwrap();
    assert!(
        Control::start(root.path(), Door::open(), "ab".into())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_abandoned_new_version_serves_once_it_is_ready() {
    let root = root();
    order::write(root.path(), &Order::new("ab".into())).unwrap();
    let door = Door::held(root.path());
    door.copied();
    let shared = |ready: bool| {
        let shared = Shared {
            door: Arc::clone(&door),
            sha256: "ab".into(),
            ready: OnceLock::new(),
            heard: Mutex::new(Instant::now()),
        };
        drop(
            shared
                .ready
                .set(Box::new(move || Box::pin(async move { ready }))),
        );
        Arc::new(shared)
    };
    let after = Duration::from_millis(100);
    let never = serve_if_abandoned(shared(false), after);
    tokio::time::timeout(after * 5, never).await.unwrap_err();
    assert!(order::read(root.path()).unwrap().is_some());
    serve_if_abandoned(shared(true), after).await;
    assert!(door.is_released());
    assert_eq!(order::read(root.path()).unwrap(), None);
}
