use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use super::*;
use crate::in_place::door::Position;
use crate::in_place::order::Order;

fn root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.path().join("a.db"), "old").unwrap();
    root
}

#[tokio::test]
async fn without_an_order_it_serves_at_once() {
    let root = root();
    let startup = start(root.path(), Vec::new()).await.unwrap();
    assert!(startup.door.is_released());
    assert!(startup.control.is_some());
    assert!(!root.path().join(state_copy::FOLDER).exists());
}

#[tokio::test]
async fn the_ordered_version_copies_the_state_and_waits() {
    let root = root();
    let order = Order::new(order::own_digest().unwrap());
    order::write(root.path(), &order).unwrap();
    let startup = start(root.path(), Vec::new()).await.unwrap();
    assert_eq!(startup.door.position(), Position::Held);
    drop(startup);
    // It ended early, and starts again.
    fs::write(root.path().join("a.db"), "half upgraded").unwrap();
    let startup = start(root.path(), Vec::new()).await.unwrap();
    assert_eq!(startup.door.position(), Position::Held);
    assert!(state_copy::put_back(root.path(), &order.id).unwrap());
    assert_eq!(fs::read(root.path().join("a.db")).unwrap(), b"old");
}

#[tokio::test]
async fn the_version_from_before_the_update_puts_its_state_back() {
    let root = root();
    let order = Order::new("the newer program".into());
    order::write(root.path(), &order).unwrap();
    state_copy::take(root.path(), &order.id, &[]).unwrap();
    fs::write(root.path().join("a.db"), "new").unwrap();
    let startup = start(root.path(), Vec::new()).await.unwrap();
    assert!(startup.door.is_released());
    assert_eq!(fs::read(root.path().join("a.db")).unwrap(), b"old");
    assert_eq!(order::read(root.path()).unwrap(), None);
}

#[tokio::test]
async fn an_order_for_a_program_that_never_started_is_left() {
    let root = root();
    let order = Order::new("the newer program".into());
    order::write(root.path(), &order).unwrap();
    let startup = start(root.path(), Vec::new()).await.unwrap();
    assert!(startup.door.is_released());
    assert_eq!(order::read(root.path()).unwrap(), Some(order));
}

#[tokio::test]
async fn a_damaged_order_does_not_keep_it_from_serving() {
    let root = root();
    fs::write(root.path().join(order::FILE), "{").unwrap();
    let startup = start(root.path(), Vec::new()).await.unwrap();
    assert!(startup.door.is_released());
}
