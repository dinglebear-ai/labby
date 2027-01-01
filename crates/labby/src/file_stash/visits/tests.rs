use super::*;

#[test]
fn wrong_passwords_run_out_per_link_and_right_ones_do_not() {
    let visits = LinkVisits::default();
    for _ in 0..100 {
        assert!(visits.may_try("one"));
        visits.try_was_right("one");
    }
    for _ in 0..MAX_TRIES {
        assert!(visits.may_try("one"));
    }
    assert!(!visits.may_try("one"));
    assert!(visits.may_try("two"));
}
