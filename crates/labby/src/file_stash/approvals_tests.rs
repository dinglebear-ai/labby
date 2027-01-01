use super::*;

fn waiting(asked: Asked) -> String {
    let Asked::Waiting { id, .. } = asked else {
        panic!("not waiting: {asked:?}");
    };
    id
}

#[test]
fn a_yes_counts_once_and_only_for_the_call_it_was_asked_about() {
    let held = StashApprovals::default();
    let id = waiting(held.ask("ada", "one", "Delete it?"));
    assert_eq!(waiting(held.ask("ada", "one", "Delete it?")), id);
    assert_eq!(held.view("ada", &id).unwrap().question, "Delete it?");
    assert_eq!(held.answer("ada", &id, true).unwrap().state, "approved");
    assert_ne!(waiting(held.ask("ada", "two", "Delete all?")), id);
    assert_ne!(waiting(held.ask("bob", "one", "Delete it?")), id);
    assert_eq!(held.ask("ada", "one", "Delete it?"), Asked::Approved);
    assert_ne!(waiting(held.ask("ada", "one", "Delete it?")), id);
}

#[test]
fn nobody_else_sees_or_answers_a_question_and_the_first_answer_stays() {
    let held = StashApprovals::default();
    let id = waiting(held.ask("ada", "one", "Delete it?"));
    assert!(held.view("bob", &id).is_none());
    assert!(held.answer("bob", &id, true).is_none());
    assert_eq!(held.answer("ada", &id, false).unwrap().state, "declined");
    assert_eq!(held.answer("ada", &id, true).unwrap().state, "declined");
    assert_eq!(held.ask("ada", "one", "Delete it?"), Asked::Declined);
}

#[test]
fn questions_end_and_one_person_cannot_hold_them_all() {
    let held = StashApprovals::default();
    let start = Instant::now();
    for call in 0..MAX_PER_PERSON {
        waiting(held.ask_at(start, "ada", &call.to_string(), "?"));
    }
    assert_eq!(held.ask_at(start, "ada", "more", "?"), Asked::Full);
    waiting(held.ask_at(start, "bob", "more", "?"));
    waiting(held.ask_at(start + LIFETIME, "ada", "more", "?"));
}
