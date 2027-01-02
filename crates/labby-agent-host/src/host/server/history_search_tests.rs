use super::*;
const ID: &str = "abc13eea-619d-47ca-8e67-85ca8d36bc74";

fn record(provider: ProviderKind) -> SessionRecord {
    SessionRecord {
        id: SessionId::new("fixture"),
        owner: OwnerId::new("fixture-owner"),
        provider,
        account: Some(AccountId::new("fixture-account")),
        provider_session_id: Some(ID.into()),
        working_directories: vec![PathBuf::from("/fixture")],
        title: Some("Unhelpful title".into()),
        created_at: jiff::Timestamp::UNIX_EPOCH,
        updated_at: jiff::Timestamp::UNIX_EPOCH,
        read_only: false,
    }
}
#[test]
fn codex_only_own_human_messages() {
    let data = [
        json!({"type":"session_meta","payload":{"cwd":"/fixture","id":ID}}),
        json!({"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"ignore"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"injected context"}]}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"benchmark session startup"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","output":"ignore"}}),
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    assert_eq!(
        utterances(&data, &record(ProviderKind::Codex)).unwrap(),
        ["benchmark session startup"]
    );
    assert!(
        utterances(
            &data.replace("/fixture", "/other"),
            &record(ProviderKind::Codex)
        )
        .is_none()
    );
}

#[test]
fn claude_filters_meta_tool_outputs_and_other_projects() {
    let msg = |cwd: &str, meta: bool, block: Value| {
        json!({
            "type":"user","sessionId":ID,"cwd":cwd,"isMeta":meta,
            "message":{"role":"user","content":[block]}
        })
    };
    let data = [
        msg(
            "/fixture",
            false,
            json!({"type":"text","text":"GPUI loadouts"}),
        ),
        msg("/fixture", true, json!({"type":"text","text":"hidden"})),
        msg(
            "/other",
            false,
            json!({"type":"text","text":"other workspace"}),
        ),
        msg(
            "/fixture",
            false,
            json!({"type":"tool_result","content":"not utterance"}),
        ),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    assert_eq!(
        utterances(&data, &record(ProviderKind::Claude)).unwrap(),
        ["GPUI loadouts"]
    );
}

#[test]
fn endpoint_and_similarity() {
    assert!(Search::new("https://user:pass@example.invalid/").is_none());
    assert!(Search::new("https://example.invalid/?token=x").is_none());
    assert!(Search::new("file:///tmp/file").is_none());
    assert_eq!(cosine(&[1., 0.], &[1., 0.]), Some(1.));
    assert_eq!(cosine(&[1., 0.], &[0., 1.]), Some(0.));
    assert_eq!(cosine(&[0., 0.], &[0., 1.]), None);
}

#[cfg(unix)]
#[test]
fn only_exact_regular_owned_history_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let folder = root.join("projects/fixture");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join(format!("{ID}.jsonl"));
    let elsewhere = root.join("outside");
    let text = json!({"type":"user","sessionId":ID,"cwd":"/fixture","message":{"role":"user","content":"topic"}}).to_string();
    std::fs::write(&elsewhere, &text).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
    assert_eq!(
        transcript(&root, &record(ProviderKind::Claude)),
        Vec::<String>::new()
    );
    std::fs::remove_file(&file).unwrap();
    std::fs::hard_link(&elsewhere, &file).unwrap();
    assert_eq!(
        transcript(&root, &record(ProviderKind::Claude)),
        Vec::<String>::new()
    );
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, &text).unwrap();
    assert_eq!(transcript(&root, &record(ProviderKind::Claude)), ["topic"]);
}

#[tokio::test]
async fn tei_fixture_receives_only_submitted_text_and_returns_finite_vectors() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };
    drop(rustls::crypto::ring::default_provider().install_default());
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embed"))
        .and(body_json(
            json!({"inputs":["query","synthetic excerpt"],"truncate":true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([[1.0, 0.0], [0.9, 0.1]])))
        .expect(1)
        .mount(&server)
        .await;
    let search = Search::new(&server.uri()).unwrap();
    let vectors = search
        .embed(&["query".into(), "synthetic excerpt".into()])
        .await
        .unwrap();
    assert!(cosine(&vectors[0], &vectors[1]).unwrap() > 0.9);
}

#[test]
fn local_search_prefers_phrases_and_ignores_unrelated_excerpts() {
    let words = local_terms("Session startup");
    assert!(
        local_score(&words, "SESSION startup benchmark")
            > local_score(&words, "startup time of a session")
    );
    assert!(local_score(&words, "session list") > 0.0);
    assert_eq!(local_score(&words, "other chat"), 0.0);
    assert_eq!(local_score(&local_terms("!!!"), "test"), 0.0);
}
