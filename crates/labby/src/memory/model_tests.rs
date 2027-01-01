use std::path::PathBuf;
use std::sync::Arc;

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{MiniLm, Model, NETWORK, Source, TOKENIZER, is_allowed, is_sum};
use crate::memory::Memory;

#[tokio::test]
async fn a_file_with_another_sum_is_refused_and_not_kept() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tokenizer.json"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"something else".to_vec()))
        .mount(&server)
        .await;
    let root = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::new(root.path(), Source::Web(server.uri())));
    assert!(model.loaded().await.is_none());
    let problem = model.problem().unwrap();
    assert!(problem.contains("not the one Labby expects"), "{problem}");
    assert!(!root.path().join("memory/model/tokenizer.json").exists());
    // It is not asked for again at once.
    assert!(model.get().is_none());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_web_failure_is_told_without_the_address() {
    let server = MockServer::start().await;
    let root = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::new(root.path(), Source::Web(server.uri())));
    assert!(model.loaded().await.is_none());
    let problem = model.problem().unwrap();
    assert!(
        problem.contains("404") && !problem.contains("127.0.0.1"),
        "{problem}"
    );
}

#[tokio::test]
async fn a_load_that_panics_is_told_to_who_waits_for_it() {
    let root = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::new(root.path(), Source::Broken));
    let waiting = tokio::time::timeout(std::time::Duration::from_secs(10), model.loaded());
    assert!(waiting.await.expect("the wait ends").is_none());
    assert!(model.problem().unwrap().contains("broke off"));
}

#[test]
fn the_model_comes_over_https_or_from_this_machine() {
    let allowed = |url: &str| is_allowed(&url::Url::parse(url).unwrap());
    assert!(allowed("https://mirror.example/model") && allowed("http://127.0.0.1:8080/model"));
    assert!(!allowed("http://mirror.example/model") && !allowed("file:///tmp/model"));
    assert!(!allowed("http://127.0.0.1.example/model"));
}

/// The folder with the real files, which are too big to keep here:
/// `tokenizer.json` and `model_quantized.onnx` of the version in `HOME`.
fn real_files() -> Option<PathBuf> {
    std::env::var_os("LABBY_TEST_MEMORY_MODEL").map(PathBuf::from)
}

#[tokio::test]
async fn the_real_model_finds_what_shares_no_word() {
    let Some(folder) = real_files() else { return };
    let tokenizer = std::fs::read(folder.join("tokenizer.json")).unwrap();
    let network = std::fs::read(folder.join("model_quantized.onnx")).unwrap();
    assert!(is_sum(&tokenizer, TOKENIZER.1) && is_sum(&network, NETWORK.1));
    let model = MiniLm::load(&tokenizer, network).unwrap();
    let root = tempfile::tempdir().unwrap();
    let memory = Memory::new(root.path(), Model::ready(Arc::new(model)));
    for text in [
        "Billing questions go to Riley",
        "The team standup is at 9:30 Pacific",
        "Lane 2 is slow on Mondays",
    ] {
        memory.save("ada", text.to_owned()).await.unwrap();
    }
    while !memory.filling().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    for (query, first) in [
        (
            "who handles invoices",
            Some("Billing questions go to Riley"),
        ),
        (
            "when do we meet each morning",
            Some("The team standup is at 9:30 Pacific"),
        ),
        ("why is lane 2 slow", Some("Lane 2 is slow on Mondays")),
        ("write me a haiku about cats", None),
    ] {
        let found = memory.search("ada", query.to_owned(), 5).await.unwrap();
        assert_eq!(
            found.first().map(|fact| fact.text.as_str()),
            first,
            "{query}"
        );
    }
}
