use std::sync::Arc;
use std::time::Duration;

use super::model::{Embed, Model, Source};
use super::store::{Fact, Store};
use super::{Limits, Memory, MemoryError};

/// Knows two subjects, and puts a text that names neither far from both.
struct Subjects;

impl Embed for Subjects {
    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
        Ok(if has(&["Billing", "invoices"]) {
            vec![1.0, 0.0, 0.0]
        } else if has(&["standup", "meet"]) {
            vec![0.0, 1.0, 0.0]
        } else if has(&["broken"]) {
            return Err("made to fail".to_owned());
        } else {
            vec![0.0, 0.0, 1.0]
        })
    }
}

fn with_subjects(root: &std::path::Path) -> Memory {
    Memory::new(root, Model::ready(Arc::new(Subjects)))
}

async fn save(memory: &Memory, owner: &str, text: &str) -> Fact {
    memory.save(owner, text.to_owned()).await.unwrap().0
}

async fn search(memory: &Memory, owner: &str, query: &str) -> Vec<String> {
    let facts = memory.search(owner, query.to_owned(), 5).await.unwrap();
    facts.into_iter().map(|fact| fact.text).collect()
}

async fn filled(memory: &Memory) {
    for _ in 0..500 {
        if memory.filling().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the vectors were never made");
}

#[tokio::test]
async fn facts_are_found_by_meaning_once_they_have_vectors() {
    let root = tempfile::tempdir().unwrap();
    let memory = with_subjects(root.path());
    save(&memory, "ada", "Billing questions go to Riley").await;
    save(&memory, "ada", "The standup is at 9:30").await;
    save(&memory, "ada", "The broken lift is on floor 2").await;
    filled(&memory).await;
    memory.fill("ada");
    filled(&memory).await;
    assert_eq!(
        search(&memory, "ada", "who handles invoices").await,
        ["Billing questions go to Riley"]
    );
    // The model fails on this fact, and on this question. Words still work.
    assert_eq!(
        search(&memory, "ada", "broken lift").await,
        ["The broken lift is on floor 2"]
    );
    let recalled = memory
        .recall(
            "ada",
            "Who handles invoices?".to_owned(),
            None,
            Limits::default(),
        )
        .await
        .unwrap();
    assert!(recalled.on);
    assert!(recalled.text.ends_with("\n- Billing questions go to Riley"));
    assert_eq!(
        search(&memory, "ada", "a haiku about cats").await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn nobody_reads_changes_or_counts_the_facts_of_another() {
    let root = tempfile::tempdir().unwrap();
    let memory = with_subjects(root.path());
    let fact = save(&memory, "ada", "Billing questions go to Riley").await;
    filled(&memory).await;
    for query in ["billing riley", "who handles invoices"] {
        assert_eq!(search(&memory, "bob", query).await, Vec::<String>::new());
    }
    assert_eq!(
        memory.list("bob", None).await.unwrap().facts,
        Vec::<Fact>::new()
    );
    let recalled = memory
        .recall("bob", fact.text.clone(), None, Limits::default())
        .await
        .unwrap();
    assert!(recalled.facts.is_empty() && recalled.text.is_empty());
    assert_eq!(memory.settings("bob", None).await.unwrap().facts, 0);
    assert_eq!(
        memory
            .edit("bob", fact.id, fact.text.clone(), "Mine now".to_owned())
            .await,
        Err(MemoryError::Gone)
    );
    assert_eq!(
        memory.forget("bob", fact.id, fact.text.clone()).await,
        Ok(false)
    );
    memory.settings("bob", Some(false)).await.unwrap();
    assert!(memory.settings("ada", None).await.unwrap().on);
    // The same id can name a fact of each.
    let own = save(&memory, "carol", "The standup is at 9:30").await;
    assert_eq!(own.id, fact.id);
    assert_eq!(memory.list("ada", None).await.unwrap().facts, [fact]);
}

#[tokio::test]
async fn while_off_facts_can_be_listed_and_forgotten_only() {
    let root = tempfile::tempdir().unwrap();
    let memory = with_subjects(root.path());
    let fact = save(&memory, "ada", "Billing questions go to Riley").await;
    assert!(!memory.settings("ada", Some(false)).await.unwrap().on);
    assert_eq!(
        memory.save("ada", "Lane 4 is new".to_owned()).await,
        Err(MemoryError::Off)
    );
    assert_eq!(
        memory.search("ada", "billing".to_owned(), 5).await,
        Err(MemoryError::Off)
    );
    assert_eq!(
        memory
            .edit("ada", fact.id, fact.text.clone(), "Other".to_owned())
            .await,
        Err(MemoryError::Off)
    );
    let recalled = memory
        .recall("ada", fact.text.clone(), None, Limits::default())
        .await
        .unwrap();
    assert!(!recalled.on && recalled.facts.is_empty() && recalled.text.is_empty());
    assert_eq!(memory.list("ada", None).await.unwrap().facts.len(), 1);
    assert_eq!(memory.forget("ada", fact.id, fact.text).await, Ok(true));
}

#[tokio::test]
async fn an_import_keeps_what_it_can_and_can_be_repeated() {
    let root = tempfile::tempdir().unwrap();
    let memory = with_subjects(root.path());
    let at: jiff::Timestamp = "2026-11-02T10:00:00Z".parse().unwrap();
    let facts = vec![
        ("Lane 2 is slow on Mondays".to_owned(), Some(at)),
        ("password=made-up-secret".to_owned(), None),
        ("Plans go in the weekly doc".to_owned(), None),
    ];
    let kept = memory.save_all("ada", facts.clone()).await.unwrap();
    assert_eq!(kept[0].as_ref().unwrap().0.at, "2026-11-02T10:00:00.000Z");
    assert!(kept[0].as_ref().unwrap().1 && kept[2].as_ref().unwrap().1);
    assert_eq!(kept[1], Err(MemoryError::Secret));
    let again = memory.save_all("ada", facts).await.unwrap();
    assert!(!again[0].as_ref().unwrap().1 && !again[2].as_ref().unwrap().1);
    assert_eq!(memory.settings("ada", None).await.unwrap().facts, 2);
}

#[tokio::test]
async fn reading_or_refusing_makes_no_file() {
    let root = tempfile::tempdir().unwrap();
    let memory = with_subjects(root.path());
    assert_eq!(
        search(&memory, "ada", "anything").await,
        Vec::<String>::new()
    );
    assert!(memory.settings("ada", None).await.unwrap().on);
    assert_eq!(
        memory
            .save("ada", "password=made-up-secret".to_owned())
            .await,
        Err(MemoryError::Secret)
    );
    assert!(!Store::path(root.path(), "ada").exists());
}

#[tokio::test]
async fn words_still_find_facts_without_the_model_and_the_settings_say_why() {
    let root = tempfile::tempdir().unwrap();
    let memory = Memory::new(root.path(), Model::new(root.path(), Source::Nowhere));
    save(&memory, "ada", "Billing questions go to Riley").await;
    filled(&memory).await;
    assert_eq!(
        search(&memory, "ada", "billing").await,
        ["Billing questions go to Riley"]
    );
    let problem = memory.settings("ada", None).await.unwrap().problem.unwrap();
    assert!(problem.contains("LABBY_MEMORY_OFFLINE"), "{problem}");
}
