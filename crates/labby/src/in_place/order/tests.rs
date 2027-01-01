use super::*;

#[test]
fn an_order_is_read_until_it_is_taken_back() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(read(root.path()).unwrap(), None);
    let order = Order::new("ab".into());
    write(root.path(), &order).unwrap();
    assert_eq!(read(root.path()).unwrap(), Some(order));
    retire(root.path()).unwrap();
    assert_eq!(read(root.path()).unwrap(), None);
    retire(root.path()).unwrap();
}

#[test]
fn what_others_could_have_written_is_no_order() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(FILE);
    write(root.path(), &Order::new("ab".into())).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    read(root.path()).unwrap_err();
    let elsewhere = root.path().join("elsewhere");
    fs::rename(&path, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    read(root.path()).unwrap_err();
}

#[test]
fn the_running_program_has_the_digest_of_its_file() {
    let file = std::env::current_exe().unwrap();
    assert_eq!(own_digest().unwrap(), digest(&file).unwrap());
}
