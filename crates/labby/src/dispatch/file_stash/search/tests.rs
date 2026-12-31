use super::*;

#[test]
fn a_query_becomes_quoted_word_prefixes() {
    assert_eq!(
        match_expression("  heron  nest ").as_deref(),
        Some("\"heron\"* \"nest\"*")
    );
    // Search syntax and quotes are only text.
    assert_eq!(
        match_expression("AND say\"so NEAR(a b)").as_deref(),
        Some("\"AND\"* \"say\"\"so\"* \"NEAR(a\"* \"b)\"*")
    );
    for nothing in ["\"", "*", " ", "-- ()", "\"\"*"] {
        assert_eq!(match_expression(nothing), None, "{nothing:?}");
    }
}

#[test]
fn an_excerpt_is_one_short_plain_line() {
    assert_eq!(
        excerpt("a\tquiet\r\n heron\u{7}nest "),
        "a quiet heron nest"
    );
    let long = excerpt(&"word ".repeat(100));
    assert_eq!(long.chars().count(), 200);
    assert!(long.ends_with('…'));
}

#[test]
fn only_name_and_content_can_be_searched() {
    assert_eq!(SearchIn::parse(None).unwrap(), SearchIn::Name);
    assert_eq!(SearchIn::parse(Some("name")).unwrap(), SearchIn::Name);
    assert_eq!(SearchIn::parse(Some("content")).unwrap(), SearchIn::Content);
    assert!(SearchIn::parse(Some("both")).is_err());
}

#[cfg(target_os = "linux")]
mod stored {
    use super::*;

    async fn fixture() -> (FileStashService, Arc<FileStashRuntime>, tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = Arc::new(FileStashRuntime::initialize(temp.path().join("stash")).await);
        runtime.wait_for_recovery().await;
        let service = FileStashService::new(
            runtime.clone(),
            Arc::new(AccessRuntime::blocked_unavailable()),
            50,
            128,
        );
        (service, runtime, temp)
    }

    async fn call(
        service: &FileStashService,
        owner: &PrincipalId,
        action: &str,
        params: Value,
    ) -> Result<Value, ToolError> {
        let allow = async { Ok::<(), ToolError>(()) };
        dispatch_with_final_check(service, owner, "mcp", action, params, None, allow).await
    }

    /// The IDs a search answers with, in its order.
    async fn found(service: &FileStashService, who: &PrincipalId, params: Value) -> Vec<String> {
        call(service, who, "stash.search", params).await.unwrap()["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["file_id"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn document(
        service: &FileStashService,
        owner: &PrincipalId,
        name: &str,
        folder: &str,
        content: &str,
        replace: bool,
    ) -> String {
        call(
            service,
            owner,
            "stash.save_text",
            serde_json::json!({"filename":name,"folder":folder,"content":content,"replace":replace}),
        )
        .await
        .unwrap()["file_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn a_word_inside_a_document_finds_it_for_those_who_may_read_it() {
        use base64::Engine as _;
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let reader = PrincipalId::for_test("reader");
        let stranger = PrincipalId::for_test("stranger");
        let notes = document(
            &service,
            &owner,
            "notes.md",
            "birds",
            "# Field notes\nThe quiet heron\tnests by the river.\n",
            false,
        )
        .await;
        document(&service, &owner, "other.md", "", "nothing to see", false).await;
        document(&service, &stranger, "theirs.md", "", "their heron", false).await;
        let binary = call(
            &service,
            &owner,
            "stash.save_file",
            serde_json::json!({
                "filename":"heron.bin",
                "data":base64::engine::general_purpose::STANDARD.encode(b"heron\0\xff"),
            }),
        )
        .await
        .unwrap()["file_id"]
            .as_str()
            .unwrap()
            .to_owned();

        let page = call(
            &service,
            &owner,
            "stash.search",
            serde_json::json!({"query":"heron","in":"content"}),
        )
        .await
        .unwrap();
        let files = page["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["file_id"], notes.as_str());
        assert_eq!(
            files[0]["snippet"],
            "# Field notes The quiet heron nests by the river."
        );
        assert_eq!(files[0]["version_count"], 0);
        assert!(page["next_cursor"].is_null());

        let content = |query: &str| serde_json::json!({"query":query,"in":"content"});
        assert_eq!(
            found(&service, &owner, content("RIV her")).await,
            [notes.clone()]
        );
        assert!(
            found(&service, &owner, content("heron absent"))
                .await
                .is_empty()
        );
        // The name search is what it was: names only, and no snippet.
        let by_name = call(
            &service,
            &owner,
            "stash.search",
            serde_json::json!({"query":"heron"}),
        )
        .await
        .unwrap();
        assert_eq!(by_name["files"].as_array().unwrap().len(), 1);
        assert_eq!(by_name["files"][0]["file_id"], binary.as_str());
        assert!(by_name["files"][0].get("snippet").is_none());
        assert_eq!(
            found(
                &service,
                &owner,
                serde_json::json!({"query":"heron","in":"name"})
            )
            .await,
            [binary]
        );
        assert!(
            found(&service, &owner, serde_json::json!({"query":"river"}))
                .await
                .is_empty()
        );

        // The folder filter applies to content matches too.
        let in_folder =
            |folder: &str| serde_json::json!({"query":"heron","in":"content","folder":folder});
        assert_eq!(
            found(&service, &owner, in_folder("birds")).await,
            [notes.clone()]
        );
        assert!(found(&service, &owner, in_folder("fish")).await.is_empty());

        // Sharing a file shares what a search finds in it, and nothing else.
        assert!(found(&service, &reader, content("heron")).await.is_empty());
        service
            .create_grant_validated(&owner, &notes, &reader)
            .await
            .unwrap();
        let shared = call(&service, &reader, "stash.search", content("heron"))
            .await
            .unwrap();
        assert_eq!(shared["files"].as_array().unwrap().len(), 1);
        assert_eq!(shared["files"][0]["file_id"], notes.as_str());
        assert!(
            shared["files"][0]["snippet"]
                .as_str()
                .unwrap()
                .contains("quiet heron")
        );

        // Nothing a caller types is search syntax, and nothing is an error.
        for odd in [
            "\"", "*", "AND", "", "  ", "a OR", "NEAR(", "heron*", "^heron", "-", "body:x",
            "\"\"\"", "{a b}",
        ] {
            call(&service, &owner, "stash.search", content(odd))
                .await
                .unwrap_or_else(|error| panic!("{odd:?}: {error}"));
        }
        assert_eq!(
            found(&service, &owner, content("heron*")).await,
            [notes.clone()]
        );
        assert_eq!(
            call(
                &service,
                &owner,
                "stash.search",
                serde_json::json!({"query":"heron","in":"both"}),
            )
            .await
            .unwrap_err()
            .kind(),
            "invalid_param"
        );

        // Replaced text is forgotten and the new text is found.
        assert_eq!(
            document(
                &service,
                &owner,
                "notes.md",
                "birds",
                "An owl instead",
                true
            )
            .await,
            notes
        );
        assert!(found(&service, &owner, content("heron")).await.is_empty());
        assert_eq!(
            found(&service, &owner, content("owl")).await,
            [notes.clone()]
        );
        // An older copy that is brought back is searchable again.
        let older = call(
            &service,
            &owner,
            "stash.versions",
            serde_json::json!({"file_id":notes}),
        )
        .await
        .unwrap();
        call(
            &service,
            &owner,
            "stash.restore_version",
            serde_json::json!({"file_id":notes,"version":older[1]["version"]}),
        )
        .await
        .unwrap();
        assert_eq!(
            found(&service, &reader, content("heron")).await,
            [notes.clone()]
        );
        assert!(found(&service, &owner, content("owl")).await.is_empty());

        // An expired file and a deleted file are not found.
        let (store, _) = service.stores().await.unwrap();
        store.expire_file_now(notes.clone()).await;
        assert!(found(&service, &owner, content("heron")).await.is_empty());
        let gone = document(&service, &owner, "gone.md", "", "a heron, briefly", false).await;
        assert_eq!(
            found(&service, &owner, content("heron")).await,
            [gone.clone()]
        );
        call(
            &service,
            &owner,
            "stash.delete",
            serde_json::json!({"file_id":gone}),
        )
        .await
        .unwrap();
        assert!(found(&service, &owner, content("heron")).await.is_empty());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn content_matches_come_in_pages_and_the_janitor_indexes_what_a_save_missed() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let mut ids = Vec::new();
        for n in 0..3 {
            ids.push(document(&service, &owner, &format!("{n}.md"), "", "heron", false).await);
        }
        let first = call(
            &service,
            &owner,
            "stash.search",
            serde_json::json!({"query":"heron","in":"content","limit":2}),
        )
        .await
        .unwrap();
        assert_eq!(first["files"].as_array().unwrap().len(), 2);
        let rest = found(
            &service,
            &owner,
            serde_json::json!({"query":"heron","in":"content","limit":2,"cursor":first["next_cursor"]}),
        )
        .await;
        assert_eq!(rest.len(), 1);
        assert!(
            !first["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["file_id"] == rest[0].as_str())
        );

        // Forget what was indexed, as for files stored before the index was.
        let (store, blobs) = service.stores().await.unwrap();
        for id in &ids {
            let file = store
                .authorized_file(owner.as_str().to_owned(), id.clone())
                .await
                .unwrap();
            store
                .set_file_text(id.clone(), file.blob_key, None)
                .await
                .unwrap();
        }
        let all = serde_json::json!({"query":"heron","in":"content"});
        assert!(found(&service, &owner, all.clone()).await.is_empty());
        assert_eq!(
            blobs
                .index_missing_text(&CancellationToken::new())
                .await
                .unwrap(),
            0
        );
        store.forget_text_for_test().await;
        assert_eq!(
            blobs
                .index_missing_text(&CancellationToken::new())
                .await
                .unwrap(),
            3
        );
        assert_eq!(found(&service, &owner, all).await.len(), 3);
        runtime.shutdown().await;
    }
}
