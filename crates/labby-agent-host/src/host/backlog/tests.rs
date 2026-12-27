use super::*;

fn text(bytes: usize) -> Arc<String> {
    Arc::new("x".repeat(bytes))
}

#[test]
fn what_leaves_the_queue_makes_room() {
    let backlog = Backlog::default();
    let first = backlog.admit(text(6), 10).unwrap();
    let second = backlog.admit(text(4), 10).unwrap();
    assert!(backlog.admit(text(1), 10).is_none());
    assert_eq!(first.take().len(), 6);
    assert!(backlog.admit(text(6), 10).is_some());
    // Whether it was written or the connection is gone.
    drop(second);
    assert_eq!(backlog.news.load(Ordering::Relaxed), 0);
}

#[test]
fn one_message_above_the_limit_waits_beside_the_others() {
    let backlog = Backlog::default();
    let _small = backlog.admit(text(10), 10).unwrap();
    let large = backlog.admit(text(11), 10).unwrap();
    assert!(backlog.admit(text(11), 10).is_none());
    drop(large);
    assert!(backlog.admit(text(11), 10).is_some());
}

#[test]
fn answers_do_not_count_as_falling_behind() {
    let backlog = Backlog::default();
    let answer = backlog.answer(text(100));
    assert_eq!(backlog.answers(), 100);
    assert!(backlog.admit(text(10), 10).is_some());
    drop(answer);
    assert_eq!(backlog.answers(), 0);
}

#[test]
fn clients_share_one_text() {
    let (one, other) = (Backlog::default(), Backlog::default());
    let message = text(5);
    let first = one.admit(Arc::clone(&message), 10).unwrap();
    let second = other.admit(Arc::clone(&message), 10).unwrap();
    assert!(Arc::ptr_eq(&first.text, &second.text));
    drop(message);
    assert_eq!(first.take(), "xxxxx");
    assert_eq!(second.take(), "xxxxx");
}
