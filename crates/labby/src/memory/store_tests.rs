use super::{Fact, Store};
use crate::memory::{MAX_FACTS, MemoryError, PAGE};

fn save(store: &mut Store, text: &str) -> Result<(Fact, bool), MemoryError> {
    store.save(&[(text, None)]).unwrap().pop().unwrap()
}

fn texts(store: &Store) -> Vec<String> {
    let page = store.list(None).unwrap();
    page.facts.into_iter().map(|fact| fact.text).collect()
}

fn words(text: &str) -> Vec<String> {
    crate::memory::words::terms(text)
}

#[test]
fn a_fact_is_kept_once_and_the_newest_is_first() {
    let root = tempfile::tempdir().unwrap();
    assert!(Store::open(root.path(), "ada").unwrap().is_none());
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    let (first, new) = save(&mut store, "Lane 2 is slow on Mondays").unwrap();
    assert!(new);
    let (again, new) = save(&mut store, "  Lane 2 is slow on Mondays ").unwrap();
    assert_eq!((again, new), (first, false));
    save(&mut store, "Plans go in the weekly doc").unwrap();
    drop(store);

    let store = Store::open(root.path(), "ada").unwrap().unwrap();
    assert_eq!(
        texts(&store),
        ["Plans go in the weekly doc", "Lane 2 is slow on Mondays"]
    );
}

#[test]
fn a_fact_that_is_empty_too_long_or_secret_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    assert!(save(&mut store, &"山".repeat(1000)).is_ok());
    assert_eq!(
        save(&mut store, &"山".repeat(1001)),
        Err(MemoryError::Length)
    );
    assert_eq!(save(&mut store, "  \n"), Err(MemoryError::Length));
    let secret = "The lab password is Tr0ub4dor&3";
    assert_eq!(save(&mut store, secret), Err(MemoryError::Secret));
    let (fact, _) = save(&mut store, "The lab password is in Vault").unwrap();
    assert_eq!(
        store.edit(fact.id, &fact.text, secret),
        Err(MemoryError::Secret)
    );
    assert_eq!(store.fact(fact.id).unwrap(), Some(fact));
    // Nothing of a refused fact is left in the file.
    let bytes = std::fs::read(Store::path(root.path(), "ada")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("Tr0ub4dor"));
}

#[test]
fn an_edit_needs_the_text_it_changes_and_keeps_the_id() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    let (old, _) = save(&mut store, "Atlas prefers lane 2").unwrap();
    store.keep_vector(&old, "maker", &[1.0, 0.0]).unwrap();
    let (other, _) = save(&mut store, "Borealis prefers lane 9").unwrap();
    assert_eq!(
        store.edit(old.id, &old.text, &other.text),
        Err(MemoryError::Duplicate)
    );
    let new = store
        .edit(old.id, &old.text, "Atlas prefers lane 3")
        .unwrap();
    assert_eq!(
        (new.id, new.text.as_str()),
        (old.id, "Atlas prefers lane 3")
    );
    assert_eq!(
        store.edit(old.id, &old.text, "Atlas prefers lane 4"),
        Err(MemoryError::Changed)
    );
    assert_eq!(store.edit(99, "x", "y"), Err(MemoryError::Gone));
    assert_eq!(store.with_words(&words("2")).unwrap(), Vec::<i64>::new());
    assert_eq!(store.with_words(&words("3")).unwrap(), [old.id]);
    // The old text's vector is gone, and cannot come back late.
    store.keep_vector(&old, "maker", &[1.0, 0.0]).unwrap();
    assert_eq!(
        store.near("maker", &[1.0, 0.0], 0.2).unwrap(),
        Vec::<(i64, f32)>::new()
    );
}

#[test]
fn forgetting_needs_the_text_and_never_gives_an_id_again() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    let (fact, _) = save(&mut store, "Atlas prefers lane 2").unwrap();
    assert_eq!(
        store.forget(fact.id, "Atlas prefers lane 3"),
        Err(MemoryError::Changed)
    );
    assert_eq!(store.forget(fact.id, &fact.text), Ok(true));
    assert_eq!(store.forget(fact.id, &fact.text), Ok(false));
    assert_eq!(
        store.with_words(&words("atlas")).unwrap(),
        Vec::<i64>::new()
    );
    let (next, _) = save(&mut store, "Atlas prefers lane 2").unwrap();
    assert!(next.id > fact.id);
}

#[test]
fn pages_go_back_to_the_oldest_fact_and_memory_has_an_end() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    let many: Vec<String> = (0..=MAX_FACTS).map(|n| format!("Fact {n}")).collect();
    let many: Vec<_> = many.iter().map(|text| (text.as_str(), None)).collect();
    let mut kept = store.save(&many).unwrap();
    assert_eq!(kept.pop(), Some(Err(MemoryError::Full)));
    assert!(kept.iter().all(Result::is_ok));
    // A repeat is no new fact.
    assert!(save(&mut store, "Fact 0").is_ok());

    let (mut seen, mut before) = (0, None);
    loop {
        let page = store.list(before).unwrap();
        seen += page.facts.len();
        let Some(next) = page.next_before else { break };
        assert_eq!(page.facts.len(), PAGE);
        before = Some(next.parse().unwrap());
    }
    assert_eq!(seen, MAX_FACTS as usize);
}

#[test]
fn nothing_is_saved_or_edited_once_memory_is_off() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    assert!(store.is_on().unwrap());
    let (fact, _) = save(&mut store, "Lane 2 is slow").unwrap();
    store.turn(false).unwrap();
    assert!(!store.is_on().unwrap());
    assert_eq!(
        store.save(&[("Lane 4 is new", None)]),
        Err(MemoryError::Off)
    );
    assert_eq!(
        store.edit(fact.id, &fact.text, "Lane 2 is fast"),
        Err(MemoryError::Off)
    );
    assert_eq!(texts(&store), ["Lane 2 is slow"]);
    store.turn(true).unwrap();
    assert!(save(&mut store, "Lane 4 is new").is_ok());
}

#[test]
fn only_vectors_of_the_same_maker_and_length_count() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    let mut ids = Vec::new();
    for (text, maker, vector) in [
        ("near", "new", vec![0.9, 0.1]),
        ("nearest", "new", vec![1.0, 0.0]),
        ("far", "new", vec![0.0, 1.0]),
        ("old", "old", vec![1.0, 0.0]),
        ("short", "new", vec![1.0]),
    ] {
        let (fact, _) = save(&mut store, text).unwrap();
        store.keep_vector(&fact, maker, &vector).unwrap();
        ids.push(fact.id);
    }
    let near: Vec<i64> = store
        .near("new", &[1.0, 0.0], 0.25)
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(near, [ids[1], ids[0]]);
    let left = store.without_vector("new", 0).unwrap();
    assert_eq!(
        left.iter().map(|fact| fact.id).collect::<Vec<_>>(),
        [ids[3]]
    );
}

#[test]
fn a_file_from_a_newer_labby_or_a_damaged_one_is_left_alone() {
    let root = tempfile::tempdir().unwrap();
    drop(Store::open_or_create(root.path(), "ada").unwrap());
    let path = Store::path(root.path(), "ada");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 9).unwrap();
    drop(db);
    assert!(matches!(
        Store::open(root.path(), "ada"),
        Err(MemoryError::Store(_))
    ));
    std::fs::write(
        &path,
        b"not a database, and long enough to be read as one".repeat(20),
    )
    .unwrap();
    assert_eq!(
        Store::open(root.path(), "ada").err(),
        Some(MemoryError::Store("its file is damaged".to_owned()))
    );
}

#[cfg(unix)]
#[test]
fn only_the_user_that_runs_labby_can_read_the_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().unwrap();
    drop(Store::open_or_create(root.path(), "ada").unwrap());
    let path = Store::path(root.path(), "ada");
    let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert!(!path.to_string_lossy().contains("ada.db"));
}

#[test]
fn a_forgotten_text_is_gone_from_the_file() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open_or_create(root.path(), "ada").unwrap();
    for n in 0..20 {
        save(&mut store, &format!("An ordinary fact number {n}")).unwrap();
    }
    let (first, _) = save(&mut store, "Zanzibarwest is private").unwrap();
    let (second, _) = save(&mut store, "Quillonfarth is private").unwrap();
    store.forget(first.id, &first.text).unwrap();
    store
        .edit(second.id, &second.text, "Nothing to see")
        .unwrap();
    drop(store);
    let folder = root.path().join("memory");
    for file in std::fs::read_dir(folder).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_lowercase();
        // The index keeps the stem of a word.
        for left in ["zanzibarw", "quillonf"] {
            assert!(!text.contains(left), "{left}");
        }
    }
}
