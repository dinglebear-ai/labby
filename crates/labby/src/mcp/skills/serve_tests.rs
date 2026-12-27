use super::*;

#[cfg(feature = "gateway")]
#[test]
fn skills_oauth_subject_respects_transport_and_verified_scope() {
    let auth = |scopes: &[&str]| labby_auth::auth_context::AuthContext {
        sub: "reader".to_owned(),
        actor_key: None,
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        issuer: "test".to_owned(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let shared = crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
    assert_eq!(
        skill_oauth_subject(None, None, AbsentAuth::TrustedLocal).as_deref(),
        Some(shared)
    );
    assert_eq!(
        skill_oauth_subject(None, None, AbsentAuth::Untrusted),
        None,
        "an in-process peer without propagated auth cannot inherit shared credentials"
    );
    assert_eq!(
        skill_oauth_subject(
            Some(&auth(&["lab:admin"])),
            Some("admin"),
            AbsentAuth::Untrusted
        )
        .as_deref(),
        Some(shared)
    );
    assert_eq!(
        skill_oauth_subject(
            Some(&auth(&["lab:read"])),
            Some("reader"),
            AbsentAuth::Untrusted
        )
        .as_deref(),
        Some("reader")
    );
    assert_eq!(
        skill_oauth_subject(Some(&auth(&["lab:read"])), None, AbsentAuth::Untrusted),
        None
    );
}

#[test]
fn skill_cursor_error_matches_other_list_error_classification() {
    let mapped = skill_read_error(ToolError::Sdk {
        sdk_kind: "invalid_cursor".into(),
        message: "skills/list cursor is invalid or stale".into(),
    });
    assert_eq!(mapped.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert_eq!(mapped.message, "Skill listing cursor is invalid or stale");
    let data = mapped.data.unwrap();
    let ordinary = crate::mcp::pagination::invalid_cursor("cursor is malformed")
        .data
        .unwrap();
    for field in ["kind", "origin", "recovery", "side_effects"] {
        assert_eq!(data[field], ordinary[field], "{field}");
    }
}

#[test]
fn skill_read_error_reserves_invalid_params_for_malformed_requests() {
    let malformed = skill_read_error(ToolError::InvalidParam {
        message: "bad uri".into(),
        param: "uri".into(),
    });
    assert_eq!(malformed.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert_eq!(malformed.message, "Invalid skill request");

    let missing = skill_read_error(ToolError::Sdk {
        sdk_kind: "not_found".into(),
        message: "unavailable file".into(),
    });
    assert_eq!(missing.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert!(missing.data.is_none());

    for transient in [
        ToolError::Sdk {
            sdk_kind: "runtime_unavailable".into(),
            message: "connect 10.0.0.7:8443 refused".into(),
        },
        ToolError::Sdk {
            sdk_kind: "timeout".into(),
            message: "upstream timed out".into(),
        },
        ToolError::Sdk {
            sdk_kind: "service_unavailable".into(),
            message: "provider unavailable".into(),
        },
    ] {
        let kind = transient.kind().to_owned();
        let mapped = skill_read_error(transient);
        assert_ne!(
            mapped.code,
            rmcp::model::ErrorCode::INVALID_PARAMS,
            "{kind}"
        );
        assert!(!mapped.message.contains("10.0.0.7"));
        let data = mapped.data.expect("structured error data");
        assert_eq!(data["kind"], kind);
    }
}

#[tokio::test]
async fn mcp_import_rejects_acquisition_bytes_and_routes_exact_selector() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = AtomicUsize::new(0);
    let raw = serde_json::json!({
        "acquisition": { "interchange": {}, "files": [] },
        "expected_library_version": 0,
        "idempotency_key": "raw-bytes"
    });
    assert!(
        dispatch_public_import(raw, |_| async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::Value::Null)
        })
        .await
        .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let selector = serde_json::json!({
        "source": {
            "kind": "repository",
            "connection_id": "configured-repo",
            "artifact_id": "artifact",
            "revision_id": format!("sha256:{}", "0".repeat(64))
        },
        "expected_library_version": 0,
        "idempotency_key": "selector"
    });
    let result = dispatch_public_import(selector, |params| async {
        calls.fetch_add(1, Ordering::SeqCst);
        let crate::dispatch::skill_library::params::SourceSelector::Repository {
            connection_id,
            artifact_id,
            revision_id,
        } = params.source;
        assert_eq!(connection_id, "configured-repo");
        assert_eq!(artifact_id, "artifact");
        assert_eq!(revision_id, format!("sha256:{}", "0".repeat(64)));
        Ok(serde_json::json!({"outcome": "committed"}))
    })
    .await
    .unwrap();
    assert_eq!(result["outcome"], "committed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn malformed_skill_library_headers_are_not_treated_as_missing() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "x-labby-project-id",
        axum::http::HeaderValue::from_bytes(b"\xff").unwrap(),
    );
    headers.insert(
        "x-request-id",
        axum::http::HeaderValue::from_bytes(b"\xfe").unwrap(),
    );

    let project_error = optional_header_str(&headers, "x-labby-project-id").unwrap_err();
    assert_eq!(project_error.kind(), "invalid_param");
    assert_eq!(project_error.extra_fields()["param"], "x-labby-project-id");
    let request_error = optional_header_str(&headers, "x-request-id").unwrap_err();
    assert_eq!(request_error.kind(), "invalid_param");
    assert_eq!(request_error.extra_fields()["param"], "x-request-id");
}

fn write_native_skill(root: &std::path::Path, version: &str) {
    let dir = root.join("native-race");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: native-race\ndescription: {version}\n---\n\n{version}\n"),
    )
    .unwrap();
    std::fs::write(dir.join("notes.md"), format!("support-{version}\n")).unwrap();
}

#[tokio::test]
async fn native_list_and_get_are_pinned_during_refresh() {
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
    use labby_runtime::skills::wire::SKILLS_LIST_METHOD;

    let temp = tempfile::tempdir().unwrap();
    write_native_skill(temp.path(), "old");
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
    let pinned = SkillRegistryContext::from_generation(manager.generation());
    write_native_skill(temp.path(), "new");
    manager.refresh(None).unwrap();

    let listed =
        dispatch_native_with_registry(&CustomRequest::new(SKILLS_LIST_METHOD, None), &pinned)
            .await
            .unwrap();
    let listing: SkillsListResult = serde_json::from_value(listed.0).unwrap();
    let entry = listing
        .skills
        .iter()
        .find(|entry| entry.uri == "skill://labby/native-race/SKILL.md")
        .unwrap();
    assert_eq!(entry.frontmatter["description"], "old");

    let invalid_cursor = dispatch_native_with_registry(
        &CustomRequest::new(
            SKILLS_LIST_METHOD,
            Some(serde_json::json!({ "cursor": "not-issued-by-labby" })),
        ),
        &pinned,
    )
    .await
    .unwrap_err();
    assert_eq!(invalid_cursor.code, rmcp::model::ErrorCode::INVALID_PARAMS);

    let got = dispatch_native_with_registry(
        &CustomRequest::new(
            SKILLS_GET_METHOD,
            Some(serde_json::json!({ "uri": entry.uri })),
        ),
        &pinned,
    )
    .await
    .unwrap();
    assert_eq!(got.0["ttlMs"], 0);
    assert_eq!(got.0["cacheScope"], CACHE_SCOPE_PRIVATE);
    let result: SkillsGetResult = serde_json::from_value(got.0).unwrap();
    let resource = result
        .skill
        .resources
        .as_ref()
        .unwrap()
        .iter()
        .find(|resource| resource.uri.ends_with("/notes.md"))
        .unwrap();
    let file = crate::skills::facade::read_visible_skill_file(&pinned, &resource.uri)
        .await
        .unwrap();
    assert_eq!(resource.digest, file.digest);
    assert!(
        labby_runtime::skills::parse_digest(&resource.digest)
            .unwrap()
            .matches(file.text().unwrap().as_bytes())
    );
    let resource_file =
        crate::mcp::handlers_resources::read_skill_resource_with_registry(&pinned, &resource.uri)
            .await
            .unwrap();
    assert_eq!(resource_file.digest, resource.digest);
    assert_eq!(resource_file.text(), file.text());
    assert_eq!(resource_file.text(), Some("support-old\n"));

    let current = SkillRegistryContext::from_generation(manager.generation());
    let current_file =
        crate::mcp::handlers_resources::read_skill_resource_with_registry(&current, &resource.uri)
            .await
            .unwrap();
    assert_eq!(current_file.text(), Some("support-new\n"));
    assert_ne!(current_file.digest, resource_file.digest);
}

#[tokio::test]
async fn only_a_cursor_from_the_same_current_listing_is_accepted() {
    use crate::skills::directory::{DirectoryPage, DirectoryParams, directory_page};
    use crate::skills::facade::first_party_skill_listing;
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};

    let temp = tempfile::tempdir().unwrap();
    write_native_skill(temp.path(), "old");
    for index in 0..140 {
        let name = format!("page-{index:03}");
        let dir = temp.path().join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Fixture\n---\n\nRead only.\n"),
        )
        .unwrap();
        std::fs::write(
            temp.path().join(format!("native-race/file-{index:03}.md")),
            "Read only.\n",
        )
        .unwrap();
    }
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
    let current = SkillRegistryContext::from_generation(manager.generation());
    let list = async |registry: &SkillRegistryContext, cursor: Option<&str>| {
        dispatch_native_with_registry(
            &CustomRequest::new(
                SKILLS_LIST_METHOD,
                Some(serde_json::json!({ "cursor": cursor })),
            ),
            registry,
        )
        .await
        .map(|result| serde_json::from_value::<SkillsListResult>(result.0).unwrap())
    };
    let directory = |registry: &SkillRegistryContext,
                     uri: &str,
                     cursor: Option<&str>|
     -> Result<DirectoryPage, ErrorData> {
        let params = DirectoryParams {
            uri: uri.to_owned(),
            cursor: cursor.map(str::to_owned),
        };
        directory_page(
            &first_party_skill_listing(registry),
            &params,
            &registry.catalog_visibility_key(),
        )
        .map_err(skill_read_error)
    };
    let folder = "skill://labby/native-race";
    let list_cursor = list(&current, None).await.unwrap().next_cursor.unwrap();
    let directory_cursor = directory(&current, folder, None)
        .unwrap()
        .next_cursor
        .unwrap();
    list(&current, Some(&list_cursor)).await.unwrap();
    directory(&current, folder, Some(&directory_cursor)).unwrap();

    let foreign = [
        String::new(),
        " ".to_owned(),
        ":".to_owned(),
        "0".to_owned(),
        "v1:100:0000000000000001".to_owned(),
        "\u{0}\u{1F9EA}:\n".to_owned(),
        "x".repeat(1 << 20),
        format!("{list_cursor} "),
        format!("{list_cursor}:128"),
        format!("{}:-128", list_cursor.rsplit_once(':').unwrap().0),
        format!("{}:{}0", list_cursor.rsplit_once(':').unwrap().0, u64::MAX),
    ];
    let mut rejected = Vec::new();
    for cursor in foreign.iter().chain([&directory_cursor]) {
        rejected.push((list(&current, Some(cursor)).await.err(), cursor));
    }
    for cursor in foreign.iter().chain([&list_cursor]) {
        rejected.push((directory(&current, folder, Some(cursor)).err(), cursor));
    }
    rejected.push((
        directory(
            &current,
            "skill://labby/using-labby",
            Some(&directory_cursor),
        )
        .err(),
        &directory_cursor,
    ));

    write_native_skill(temp.path(), "new");
    manager.refresh(None).unwrap();
    let refreshed = SkillRegistryContext::from_generation(manager.generation());
    rejected.push((
        list(&refreshed, Some(&list_cursor)).await.err(),
        &list_cursor,
    ));
    rejected.push((
        directory(&refreshed, folder, Some(&directory_cursor)).err(),
        &directory_cursor,
    ));
    for (error, cursor) in rejected {
        let cursor = cursor.chars().take(200).collect::<String>();
        let error = error.unwrap_or_else(|| panic!("accepted {cursor:?}"));
        assert_eq!(
            error.code,
            rmcp::model::ErrorCode::INVALID_PARAMS,
            "{cursor:?}"
        );
        let data = error.data.unwrap();
        assert_eq!(data["kind"], "invalid_cursor", "{cursor:?}");
        assert_eq!(data["recovery"]["action"], "rediscover", "{cursor:?}");
        assert!(!data.to_string().contains("xxx"), "cursor echoed back");
    }
    // The snapshot the cursors came from still serves them.
    list(&current, Some(&list_cursor)).await.unwrap();
    directory(&current, folder, Some(&directory_cursor)).unwrap();
}

#[test]
fn native_only_capability_advertises_directory_read() {
    let extensions = crate::mcp::server::mcp_extensions_for_test();
    let declared = extensions
        .get(labby_runtime::skills::wire::SKILLS_EXTENSION_KEY)
        .expect("skills extension is advertised when the feature is on");
    assert_eq!(
        declared.get("directoryRead"),
        Some(&serde_json::Value::Bool(true))
    );
}

#[tokio::test]
async fn first_party_get_rejects_a_supporting_file_uri() {
    let uri = "skill://labby/using-snippets/README.md";
    let registry = SkillRegistryContext::first_party_only();
    assert!(get_visible_skill(&registry, uri).await.unwrap().is_none());
}

#[tokio::test]
async fn every_first_party_manifest_file_verifies_against_served_bytes() {
    let registry = SkillRegistryContext::first_party_only();
    let listing = list_visible_skills(&registry).await;
    assert_ne!(
        listing.skills,
        Vec::<labby_runtime::skills::wire::SkillEntry>::new()
    );
    for entry in &listing.skills {
        for resource in entry.resources.as_ref().expect("manifest") {
            let file = crate::skills::facade::read_visible_skill_file(&registry, &resource.uri)
                .await
                .expect("every listed file is served");
            let digest =
                labby_runtime::skills::parse_digest(&resource.digest).expect("valid digest");
            assert!(
                digest.matches(file.text().unwrap().as_bytes()),
                "{} failed",
                resource.uri
            );
        }
    }
}

#[tokio::test]
async fn unknown_first_party_skill_uris_are_not_served() {
    let registry = SkillRegistryContext::first_party_only();
    let invalid = "skill://labby/using-labby/../escape.md";
    assert!(get_visible_skill(&registry, invalid).await.is_err());
    assert!(
        crate::skills::facade::read_visible_skill_file(&registry, invalid)
            .await
            .is_err()
    );

    for uri in ["skill://labby/nonexistent/SKILL.md"] {
        assert!(get_visible_skill(&registry, uri).await.unwrap().is_none());
        let missing =
            crate::mcp::handlers_resources::read_skill_resource_with_registry(&registry, uri)
                .await
                .map_err(skill_read_error)
                .unwrap_err();
        assert_eq!(missing.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(missing.data.is_none());
    }
}

#[test]
fn proxied_uri_reconstruction_removes_the_gateway_label() {
    assert_eq!(
        labby_runtime::skills::parse_skill_uri("skill://gh/skill/acme/refunds/SKILL.md")
            .expect("published URI")
            .upstream_uri_for_origin("gh")
            .expect("reconstructable skill URI"),
        "skill://acme/refunds/SKILL.md"
    );
    assert!(
        labby_runtime::skills::parse_skill_uri("skill://other/skill/acme/refunds/SKILL.md")
            .expect("published URI")
            .upstream_uri_for_origin("gh")
            .is_none()
    );
}
