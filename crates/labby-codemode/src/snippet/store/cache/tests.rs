use super::*;
fn entry(bytes: usize) -> Result<Metadata, ToolError> {
    Ok((
        Some("x".repeat(bytes)),
        vec![],
        BTreeMap::new(),
        None,
        "digest".into(),
    ))
}
#[test]
fn entries_bytes_errors_and_revision_replacement_are_bounded() {
    let mut cache = Cache::default();
    for n in 0..200 {
        cache.insert(format!("name-{n}"), "digest".into(), false, entry(100_000));
    }
    assert!(cache.bytes <= MAX_BYTES);
    assert!(cache.entries.len() <= MAX_ENTRIES);
    let count = cache.entries.len();
    let name = cache.entries.back().unwrap().0.clone();
    cache.insert(name.clone(), "changed".into(), false, entry(100_000));
    assert_eq!(cache.entries.len(), count);
    assert!(cache.bytes <= MAX_BYTES);
    assert_eq!(
        cache.entries.iter().filter(|entry| entry.0 == name).count(),
        1
    );
    assert_eq!(cache.entries.back().unwrap().1, "changed");
    cache.insert(
        "huge".into(),
        "digest".into(),
        false,
        entry(MAX_ENTRY_BYTES),
    );
    assert_eq!(cache.entries.len(), count);
    assert_eq!(cache.entries.back().unwrap().0, name);
    cache.insert(
        name.clone(),
        "oversized-revision".into(),
        false,
        entry(MAX_ENTRY_BYTES),
    );
    assert!(cache.entries.iter().all(|entry| entry.0 != name));
    assert_eq!(cache.entries.len(), count - 1);
    cache.insert(
        "error".into(),
        "digest".into(),
        false,
        Err(ToolError::InvalidParam {
            message: "x".repeat(100_000),
            param: "body".into(),
        }),
    );
    assert!(cache.bytes <= MAX_BYTES);
    assert!(
        cache
            .entries
            .iter()
            .find(|entry| entry.0 == "error")
            .unwrap()
            .4
            >= 100_000
    );
}
#[test]
fn nested_defaults_and_tool_strings_are_charged() {
    let mut inputs = BTreeMap::new();
    inputs.insert(
        "nested".into(),
        SnippetInputSpec {
            ty: SnippetInputType::Json,
            required: false,
            nullable: false,
            default: Some(serde_json::json!({"array":["x".repeat(10_000)]})),
            description: Some("description".into()),
        },
    );
    let tools =
        SnippetToolDeclarations::try_from(vec![format!("test::{}", "x".repeat(1000))]).unwrap();
    let metadata = Ok((
        None,
        vec!["tag".into()],
        inputs,
        Some(tools),
        "digest".into(),
    ));
    assert!(metadata_bytes(&metadata) > 11_000);
}

#[test]
fn metadata_cache_distinguishes_source_formats_for_identical_bytes() {
    let code = "async () => ({text:'```js'})";
    let javascript = metadata(
        "format-cache",
        code,
        SnippetSource::User,
        SnippetSourceFormat::JavaScript,
        crate::snippet_check::start_deadline(),
    )
    .expect("raw JavaScript is discoverable");
    assert_eq!(javascript.4, digest(code));
    assert!(
        metadata(
            "format-cache",
            code,
            SnippetSource::User,
            SnippetSourceFormat::Markdown,
            crate::snippet_check::start_deadline(),
        )
        .is_err()
    );
    assert!(
        metadata(
            "format-cache",
            code,
            SnippetSource::User,
            SnippetSourceFormat::JavaScript,
            crate::snippet_check::start_deadline(),
        )
        .is_ok()
    );
}

#[test]
fn scanning_beyond_capacity_preserves_reusable_metadata() {
    let mut cache = Cache::default();
    for index in 0..MAX_ENTRIES * 2 {
        cache.insert(index.to_string(), "revision".into(), false, entry(8));
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES);
    let first_scan_hits = cache
        .entries
        .iter()
        .filter(|entry| entry.0.parse::<usize>().unwrap() < MAX_ENTRIES)
        .count();
    assert_eq!(first_scan_hits, MAX_ENTRIES - 1);

    // Nor does the rest of a scan displace a check that took too long.
    let slow = Err(crate::snippet_check::took_too_long(Duration::from_secs(10)));
    cache.insert("slow".into(), "revision".into(), false, slow);
    cache.insert("next".into(), "revision".into(), false, entry(8));
    let now = Instant::now();
    assert!(cache.get("slow", "revision", false, now).is_some());
}

/// The caller cannot tell them apart, but only one may pass next time.
#[test]
fn a_check_that_took_too_long_reads_like_a_verdict_but_is_not_final() {
    let slow = crate::snippet_check::took_too_long(Duration::from_secs(10));
    let verdict = ToolError::InvalidParam {
        message: "snippet takes longer than 10 seconds to check; if the server is busy, try again"
            .to_string(),
        param: "body".to_string(),
    };
    assert_eq!(slow.to_string(), verdict.to_string());
    assert!(may_pass_next_time(&slow));
    assert!(!may_pass_next_time(&verdict));
}

/// Every Code Mode run lists the snippets, so each would wait for it again.
#[test]
fn a_check_that_took_too_long_is_tried_again_only_after_a_while() {
    let slow = Err(crate::snippet_check::took_too_long(Duration::from_secs(10)));
    let no_runner = Err(ToolError::internal_message("no runner in time"));
    assert!(is_kept(&slow));
    assert!(!is_kept(&no_runner));

    let mut cache = Cache::default();
    cache.insert("slow".into(), "digest".into(), false, slow);
    cache.insert("good".into(), "digest".into(), false, entry(8));
    let now = Instant::now();
    assert!(cache.get("slow", "digest", false, now).unwrap().is_err());
    assert!(cache.get("slow", "edited", false, now).is_none());
    let later = now + SLOW_CHECK_KEPT;
    assert!(cache.get("slow", "digest", false, later).is_none());
    assert!(cache.get("good", "digest", false, later).unwrap().is_ok());
}
