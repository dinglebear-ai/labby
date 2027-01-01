use super::*;
use crate::skills::local::LocalSkill;
use crate::skills::providers::{ArtifactSkillAccess, FirstPartySkillProviders};
use labby_runtime::artifacts::LibraryOwnership;
use labby_runtime::skills::wire::SkillResource;

#[test]
fn invalid_cursor_keeps_the_list_error_kind_and_message() {
    for message in [
        "skills/list cursor is invalid or stale",
        "skills/list cursor is outside the current catalog",
    ] {
        let error = invalid_cursor(message);
        assert_eq!(error.kind(), "invalid_cursor");
        assert_eq!(error.user_message(), message);
    }
}

#[test]
fn emitted_provider_errors_have_registered_origins() {
    use SkillProviderError as E;
    use labby_runtime::agent_error::{AgentErrorOrigin, origin_for_kind};
    for (error, origin) in [
        (
            E::InvalidRequest {
                field: "uri",
                reason: "invalid",
            },
            AgentErrorOrigin::Validation,
        ),
        (E::WrongProvider, AgentErrorOrigin::Validation),
        (E::SkillNotFound, AgentErrorOrigin::Discovery),
        (E::ResourceNotFound, AgentErrorOrigin::Discovery),
        (E::ManifestStale, AgentErrorOrigin::Validation),
        (
            E::Integrity { reason: "digest" },
            AgentErrorOrigin::Validation,
        ),
        (
            E::LimitExceeded {
                what: "bytes",
                limit: 1,
            },
            AgentErrorOrigin::Budget,
        ),
        (E::DeadlineExceeded, AgentErrorOrigin::UpstreamTransport),
        (
            E::RateLimited {
                message: "alpha is rate limiting this gateway; retry after 40 s".into(),
            },
            AgentErrorOrigin::Budget,
        ),
        (
            E::Unavailable {
                reason: "offline".into(),
            },
            AgentErrorOrigin::UpstreamTransport,
        ),
        (
            E::Provider {
                reason: "failed".into(),
            },
            AgentErrorOrigin::UpstreamTransport,
        ),
    ] {
        let local = first_party_provider_error_to_tool(error.clone());
        assert_eq!(origin_for_kind(local.kind()), origin);
        #[cfg(feature = "gateway")]
        assert_eq!(
            origin_for_kind(provider_error_to_tool(error).kind()),
            origin
        );
    }
}

#[tokio::test]
async fn native_pages_reuse_immutable_catalog_without_rebuilding() {
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
    #[cfg(target_os = "macos")]
    let root = tempfile::tempdir_in("/private/tmp").unwrap();
    #[cfg(not(target_os = "macos"))]
    let root = tempfile::tempdir().unwrap();
    for index in 0..385 {
        let dir = root.path().join(format!("page-{index:03}"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: page-{index:03}\ndescription: pagination\n---\n\n# Body\n"),
        )
        .unwrap();
    }
    let manager = FirstPartyGenerationManager::new(
        root.path().to_path_buf(),
        GenerationLimits {
            active_skills: 512,
            ..GenerationLimits::default()
        },
    );
    let generation = manager.generation();
    assert!(
        generation.providers.discover().len() >= 385,
        "fixture Skill admission failed: {:?}",
        generation.rejected
    );
    let context = SkillRegistryContext::from_generation(generation);
    let first = native_catalog_snapshot(&context).await.unwrap();
    let mut cursor = None;
    let mut count = 0;
    let mut pages = 0;
    loop {
        // Native MCP requests reconstruct their context on every page.
        let generation = manager.generation();
        assert!(
            generation.providers.discover().len() >= 385,
            "fixture Skill admission failed: {:?}",
            generation.rejected
        );
        let context = SkillRegistryContext::from_generation(generation);
        let snapshot = native_catalog_snapshot(&context).await.unwrap();
        assert!(
            Arc::ptr_eq(&first, &snapshot),
            "unchanged native traversal must reuse its assembled catalog"
        );
        let page = list_visible_skills_page(&context, cursor.as_deref())
            .await
            .unwrap();
        count += page.skills.len();
        pages += 1;
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, 4);
    assert!(count >= 385);
}

#[test]
fn native_pages_from_oversized_catalog_only_inflate_the_requested_page() {
    let context = artifact_context(SkillVisibility::Private)
        .with_artifact_access(artifact_access("tenant-a", "owner", false));
    for origins in [10, 100] {
        let mut listing = first_party_skill_listing(&context);
        let base = listing.skills.first().unwrap().clone();
        listing.skills = (0..origins * 256)
            .map(|i| {
                let mut entry = base.clone();
                entry.uri = format!("skill://origin-{}/skill-{i}/SKILL.md", i / 256);
                entry
                    .frontmatter
                    .insert("description".into(), "x".repeat(4000).into());
                entry
            })
            .collect();
        let (snapshot, bytes) =
            NativeCatalogSnapshot::new(listing, "oversized".into(), std::time::Instant::now())
                .unwrap();
        assert!(bytes < NATIVE_CATALOG_CACHE_BYTES);
        assert_eq!(snapshot.listing.skills.len(), 0);
        for cursor in [
            "not-issued-by-labby".to_owned(),
            encode_list_cursor(&context, "replaced", NATIVE_SKILLS_LIST_PAGE_SIZE),
            encode_list_cursor(&context, "oversized", 0),
            encode_list_cursor(&context, "oversized", 1),
            encode_list_cursor(&context, "oversized", origins * 256),
        ] {
            assert_eq!(
                snapshot.page(&context, Some(&cursor)).unwrap_err().kind(),
                "invalid_cursor",
                "{cursor}"
            );
        }
        let started = std::time::Instant::now();
        let mut cursor = None;
        let mut count = 0;
        loop {
            let page = snapshot.page(&context, cursor.as_deref()).unwrap();
            assert_eq!(
                page.skills[0].uri,
                format!("skill://origin-{}/skill-{count}/SKILL.md", count / 256)
            );
            count += page.skills.len();
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(count, origins * 256);
        eprintln!(
            "{origins} origins, {count} rows, {bytes} retained bytes, traversal {:?}",
            started.elapsed()
        );
    }
}

#[cfg(feature = "gateway")]
#[test]
fn direct_page_serializes_reachable_tools_once_for_an_origin() {
    let context = artifact_context(SkillVisibility::Private)
        .with_artifact_access(artifact_access("tenant-a", "owner", false));
    let mut listing = first_party_skill_listing(&context);
    let mut entry = listing.skills[0].clone();
    entry.uri = "skill://origin/skill/SKILL.md".into();
    let tools = (0..100)
        .map(|i| format!("origin-tool-{i:03}"))
        .collect::<Vec<_>>();
    let mut meta = aggregate::origin_meta("origin", ToolAccess::Direct, &tools);
    entry.meta = Some(meta.clone());
    listing.skills = vec![entry.clone(); 256];
    let before = serde_json::to_string(&listing).unwrap();
    let mut proxied = ProxiedSkills::default();
    proxied.take_origin_tools("origin", &mut meta);
    entry.meta = Some(meta);
    listing.skills.fill(entry);
    listing.meta = Some(serde_json::Map::from_iter([(
        aggregate::SKILL_ORIGINS_META_KEY.into(),
        proxied.origins.into(),
    )]));
    let after = serde_json::to_string(&listing).unwrap();
    assert_eq!(before.matches("origin-tool-099").count(), 256);
    assert_eq!(after.matches("origin-tool-099").count(), 1);
    let page = paginate_visible_skills(&context, listing, None).unwrap();
    assert_eq!(
        page.meta.unwrap()[aggregate::SKILL_ORIGINS_META_KEY]["origin"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    eprintln!(
        "256 skills, 100 tools: {} bytes before and {} after",
        before.len(),
        after.len()
    );
}

#[tokio::test]
async fn native_page_cache_retains_more_than_32_small_caller_catalogs() {
    let base = artifact_context(SkillVisibility::Private);
    let owner = base
        .clone()
        .with_artifact_access(artifact_access("tenant-a", "owner", false));
    let before = native_catalog_snapshot(&owner).await.unwrap();
    for index in 0..40 {
        let caller = base.clone().with_artifact_access(artifact_access(
            "tenant-a",
            &format!("other-{index}"),
            false,
        ));
        let private = native_catalog_snapshot(&caller).await.unwrap();
        assert!(
            private
                .listing
                .skills
                .iter()
                .all(|skill| skill.uri != "skill://labby/artifact/SKILL.md")
        );
    }
    assert!(Arc::ptr_eq(
        &before,
        &native_catalog_snapshot(&owner).await.unwrap()
    ));
}

#[tokio::test]
async fn native_page_cache_keeps_artifact_callers_isolated() {
    let base = artifact_context(SkillVisibility::Private);
    let owner = base
        .clone()
        .with_artifact_access(artifact_access("tenant-a", "owner", false));
    let stranger = base.with_artifact_access(artifact_access("tenant-a", "stranger", false));
    let owner_page = list_visible_skills_page(&owner, None).await.unwrap();
    assert!(
        owner_page
            .skills
            .iter()
            .any(|entry| entry.uri == "skill://labby/artifact/SKILL.md")
    );
    let stranger_page = list_visible_skills_page(&stranger, None).await.unwrap();
    assert!(
        !stranger_page
            .skills
            .iter()
            .any(|entry| entry.uri == "skill://labby/artifact/SKILL.md")
    );
}

#[tokio::test]
#[cfg(all(feature = "gateway", feature = "proxy-testkit", unix))]
async fn a_slow_server_does_not_hold_up_a_person_and_is_asked_once() {
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
    use labby_gateway::gateway::manager::GatewayRuntimeHandle;
    use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
    use serde_json::json;
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(Arc::new(UpstreamPool::new()))).await;
    let gateway = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ),
    );
    // It starts and never says a word.
    let config: UpstreamConfig = serde_json::from_value(
        json!({"name": "slow", "command": "sleep", "args": ["20"], "proxy_skills": true}),
    )
    .unwrap();
    gateway
        .seed_config_unchecked_for_tests(GatewayConfig {
            upstream: vec![config],
            ..GatewayConfig::default()
        })
        .await;
    let root = tempfile::tempdir().unwrap();
    let context = SkillRegistryContext::from_generation_with_manager(
        FirstPartyGenerationManager::new(root.path().to_path_buf(), GenerationLimits::default())
            .generation(),
        gateway,
        SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct),
    );
    let key = native_catalog_identity(&context).await.unwrap().key;
    let wait = std::time::Duration::from_millis(200);
    let loads = || LOADING_CATALOGS.lock().unwrap().get(&key).cloned();
    assert!(
        skill_listing_within(&context, wait)
            .await
            .unwrap()
            .is_none()
    );
    let first = loads().expect("the load goes on");
    assert!(
        skill_listing_within(&context, wait)
            .await
            .unwrap()
            .is_none()
    );
    let second = loads().expect("the load still goes on");
    assert!(first.same_channel(&second), "asking again joins it");
}

#[tokio::test]
#[cfg(all(feature = "gateway", feature = "proxy-testkit"))]
async fn native_page_cache_rejects_replaced_upstream_catalog() {
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
    use labby_gateway::gateway::manager::GatewayRuntimeHandle;
    use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
    use serde_json::json;
    let listing = |description: &str| {
        let entries = (0..129).map(|index| {
            let uri = format!("skill://native/page-{index:03}/SKILL.md");
            json!({"uri": uri, "frontmatter": {"name": format!("page-{index:03}"), "description": description},
                "resources": [{"uri": uri, "digest": ResourceDigest::of_bytes(b"body").to_wire(), "size": 4}]})
        }).collect::<Vec<_>>();
        json!({"resultType": "complete", "skills": entries, "ttlMs": 30000})
    };
    let pool = Arc::new(UpstreamPool::new());
    pool.insert_scripted_skills_server_for_tests(
        "up",
        listing("old"),
        json!({}),
        std::collections::HashMap::new(),
    )
    .await;
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(Arc::clone(&pool))).await;
    let gateway = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ),
    );
    let config: UpstreamConfig =
        serde_json::from_value(json!({"name": "up", "command": "true", "proxy_skills": true}))
            .unwrap();
    gateway
        .seed_config_unchecked_for_tests(GatewayConfig {
            upstream: vec![config],
            ..GatewayConfig::default()
        })
        .await;
    let root = tempfile::tempdir().unwrap();
    let generation =
        FirstPartyGenerationManager::new(root.path().to_path_buf(), GenerationLimits::default())
            .generation();
    let context = SkillRegistryContext::from_generation_with_manager(
        Arc::clone(&generation),
        gateway,
        SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct),
    );
    assert!(
        native_catalog_identity(&context)
            .await
            .is_some_and(|identity| identity.ttl_ms == 0),
        "cold origins have a bounded cache identity with zero downstream TTL"
    );
    let first = list_visible_skills_page(&context, None).await.unwrap();
    let cursor = first.next_cursor.unwrap();
    let warm = native_catalog_snapshot(&context).await.unwrap();
    assert!(
        list_visible_skills_page(&context, Some(&cursor))
            .await
            .is_ok()
    );
    let reused = native_catalog_snapshot(&context).await.unwrap();
    assert!(
        Arc::ptr_eq(&warm, &reused),
        "warm federated pages reuse the assembled snapshot"
    );
    pool.invalidate_upstream_skills("up").await;
    pool.insert_scripted_skills_server_for_tests(
        "up",
        listing("new"),
        json!({}),
        std::collections::HashMap::new(),
    )
    .await;
    let stale = list_visible_skills_page(&context, Some(&cursor))
        .await
        .unwrap_err();
    assert_eq!(stale.kind(), "invalid_cursor");
    assert_eq!(context.generation_id(), generation.id);
}

#[test]
fn native_cursor_rejects_changed_upstream_catalog_with_same_local_generation() {
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};

    let root = tempfile::tempdir().unwrap();
    let manager =
        FirstPartyGenerationManager::new(root.path().to_path_buf(), GenerationLimits::default());
    let context = SkillRegistryContext::from_generation(manager.generation());
    let entry = |index: usize| SkillEntry {
        uri: format!("skill://upstream/page-{index:03}/SKILL.md"),
        frontmatter: Default::default(),
        resources: Some(Vec::new()),
        meta: None,
    };
    let listing = SkillsListResult {
        skills: (0..129).map(entry).collect(),
        ..SkillsListResult::default()
    };
    let first = paginate_visible_skills(&context, listing.clone(), None).unwrap();
    let cursor = first.next_cursor.unwrap();
    assert_eq!(
        paginate_visible_skills(&context, listing.clone(), Some(&cursor))
            .unwrap()
            .skills
            .len(),
        1
    );

    let prefix = cursor.rsplit_once(':').unwrap().0;
    for offset in ["0", "1", "+128", "0128", "129"] {
        let invalid = format!("{prefix}:{offset}");
        let error = paginate_visible_skills(&context, listing.clone(), Some(&invalid)).unwrap_err();
        assert_eq!(error.kind(), "invalid_cursor", "{offset}");
    }

    let mut changed = listing;
    changed.skills.insert(0, entry(999));
    let digest = catalog_digest(&changed).unwrap();
    for cursor in [
        cursor,
        "not-issued-by-labby".to_owned(),
        encode_list_cursor(&context, &digest, changed.skills.len() + 1),
    ] {
        let error = paginate_visible_skills(&context, changed.clone(), Some(&cursor)).unwrap_err();
        assert_eq!(error.kind(), "invalid_cursor", "{cursor}");
    }
}

#[test]
fn code_mode_skill_context_guard_is_unique_and_removes_context_on_drop() {
    let guard = register_code_mode_skill_context(SkillRegistryContext::first_party_only());
    let token = guard.token().to_string();
    let second = register_code_mode_skill_context(SkillRegistryContext::first_party_only());

    assert_ne!(
        token,
        second.token(),
        "request context tokens must be unique"
    );
    assert!(
        code_mode_skill_context(&token).is_some(),
        "registered context must be resolvable while its guard is alive"
    );

    drop(guard);

    assert!(
        code_mode_skill_context(&token).is_none(),
        "dropping the request guard must make the authorization context unusable"
    );
    assert!(
        code_mode_skill_context(second.token()).is_some(),
        "dropping one guard must not affect another request context"
    );
}

#[cfg(feature = "gateway")]
#[test]
fn unavailable_pool_marks_every_configured_upstream_incomplete() {
    let proxied = unavailable_proxied_skills(2);
    assert_eq!(proxied.unreachable_upstreams, 2);
    assert_eq!(proxied.cache_scope.as_deref(), Some(CACHE_SCOPE_PRIVATE));
    assert_eq!(proxied.entries, Vec::<SkillEntry>::new());
}

#[tokio::test]
async fn resolution_preserves_invalid_uri_errors() {
    let context = SkillRegistryContext::first_party_only();
    let invalid = resolve_visible_skill(&context, "not a skill uri")
        .await
        .expect_err("malformed identifiers are not reported as absence");
    assert!(matches!(invalid, ToolError::InvalidParam { .. }));
    assert_eq!(
        invalid.user_message(),
        "invalid skill URI `not a skill uri`: expected a `<scheme>://` prefix"
    );
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn reading_an_invalid_uri_reports_one_readable_sentence() {
    let context = SkillRegistryContext::first_party_only();
    let Err(invalid) = read_visible_skill_file(&context, "other://labby/x/SKILL.md").await else {
        panic!("a URI of another scheme names no visible skill file");
    };
    assert!(matches!(invalid, ToolError::InvalidParam { .. }));
    assert_eq!(
        invalid.user_message(),
        "invalid skill URI `other://labby/x/SKILL.md`: expected the `skill://` scheme"
    );
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn resolution_preserves_missing_runtime_errors() {
    let mut root_context = SkillRegistryContext::first_party_only();
    root_context.scope = SkillCallerScope::root(None, ToolAccess::Direct);
    let unavailable = resolve_visible_skill(&root_context, "skill://remote/demo/SKILL.md")
        .await
        .expect_err("a missing gateway runtime is not reported as absence");
    assert_eq!(unavailable.kind(), "runtime_unavailable");
}

fn artifact_context(visibility: SkillVisibility) -> SkillRegistryContext {
    use std::collections::BTreeMap;

    use crate::skills::registry::FirstPartyGeneration;
    use labby_runtime::artifacts::LibraryOwnership;
    use labby_runtime::skills::ResourceDigest;
    use labby_runtime::skills::wire::SkillEntry;

    let manifest = "skill://labby/artifact/SKILL.md";
    let support = "skill://labby/artifact/notes.md";
    let body = "---\nname: artifact\ndescription: private\n---\n\nbody\n";
    let notes = "owner notes";
    let skill = LocalSkill {
        unlisted: false,
        entry: SkillEntry {
            uri: manifest.to_owned(),
            frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(body).unwrap(),
            resources: Some(vec![
                SkillResource {
                    uri: manifest.to_owned(),
                    digest: ResourceDigest::of_bytes(body.as_bytes()).to_wire(),
                    size: body.len() as u64,
                },
                SkillResource {
                    uri: support.to_owned(),
                    digest: ResourceDigest::of_bytes(notes.as_bytes()).to_wire(),
                    size: notes.len() as u64,
                },
            ]),
            meta: None,
        },
        files: Arc::new(BTreeMap::from([
            (manifest.to_owned(), body.as_bytes().to_vec()),
            (support.to_owned(), notes.as_bytes().to_vec()),
        ])),
    };
    let providers = FirstPartySkillProviders::from_artifact_skills([(
        skill,
        ArtifactSkillAccess {
            ownership: LibraryOwnership::canonical(
                LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
                LibraryActorId::from_canonical_projection("owner").unwrap(),
            ),
            visibility,
        },
    )]);
    SkillRegistryContext::from_generation(Arc::new(FirstPartyGeneration {
        id: 7,
        digest: "digest".to_owned(),
        active_digest: "active".to_owned(),
        providers,
        rejected: Vec::new(),
        local_epoch: 0,
        artifact_rejected: Vec::new(),
        bytes: body.len() + notes.len(),
        resources: 2,
        degraded: None,
    }))
}

fn artifact_access_with_platform_role(
    tenant: &str,
    actor: &str,
    is_admin: bool,
    is_platform_admin: bool,
) -> ArtifactAccessSnapshot {
    ArtifactAccessSnapshot::new(
        LibraryTenantId::from_canonical_projection(tenant).unwrap(),
        LibraryActorId::from_canonical_projection(actor).unwrap(),
        LibraryActorId::from_canonical_projection("project").unwrap(),
        BTreeSet::new(),
        is_admin,
        is_platform_admin,
    )
}

fn artifact_access(tenant: &str, actor: &str, is_admin: bool) -> ArtifactAccessSnapshot {
    artifact_access_with_platform_role(tenant, actor, is_admin, false)
}

use labby_runtime::skills::ResourceDigest;

#[tokio::test]
async fn skill_resource_cursor_rejects_changed_authorization_view() {
    let context = artifact_context(SkillVisibility::Private)
        .with_artifact_access(artifact_access("tenant-a", "owner", false));
    let key = context.catalog_visibility_key();
    let runtime = crate::mcp::runtime::McpRouteRuntime::default();
    runtime
        .store_resource_snapshot(
            key.clone(),
            "rev".to_owned(),
            Arc::from(vec![rmcp::model::Resource::new(
                "skill://private/demo/SKILL.md",
                "demo",
            )]),
            Default::default(),
            None,
        )
        .await;
    assert!(runtime.resource_snapshot(&key, "rev").await.is_some());
    let mut variants = Vec::new();
    let mut project = context.clone();
    project.artifact_access.as_mut().unwrap().project_id =
        LibraryActorId::from_canonical_projection("other-project").unwrap();
    variants.push(project);
    let mut teams = context.clone();
    teams
        .artifact_access
        .as_mut()
        .unwrap()
        .team_ids
        .insert(LibraryActorId::from_canonical_projection("other-team").unwrap());
    variants.push(teams);
    let mut actor = context.clone();
    actor.artifact_access.as_mut().unwrap().actor_id =
        LibraryActorId::from_canonical_projection("other-actor").unwrap();
    variants.push(actor);
    let mut scope = context.clone();
    scope.scope = SkillCallerScope::root(Some("subject".to_owned()), ToolAccess::Direct);
    variants.push(scope);
    let mut withdrawn = context.clone();
    withdrawn.first_party = SkillRegistryContext::first_party_only().first_party;
    assert!(
        first_party_skill_listing(&withdrawn)
            .skills
            .iter()
            .all(|skill| skill.uri != "skill://labby/artifact/SKILL.md")
    );
    variants.push(withdrawn);
    for variant in variants {
        assert_ne!(variant.catalog_visibility_key(), key);
        assert!(
            runtime
                .resource_snapshot(&variant.catalog_visibility_key(), "rev")
                .await
                .is_none()
        );
    }
}

#[test]
fn discovery_scope_intersects_without_broadening_request_authority() {
    let mut context = SkillRegistryContext::first_party_only();
    context.scope = SkillCallerScope::restricted(
        ["allowed".to_string(), "other".to_string()],
        Some("alice".to_string()),
        ToolAccess::CodeModeOnly,
    );
    let allowed = BTreeSet::from(["allowed".to_string(), "forbidden".to_string()]);
    let narrowed = context.narrowed_to_upstreams(Some(&allowed));
    assert!(narrowed.scope.allows_upstream("allowed"));
    assert!(!narrowed.scope.allows_upstream("other"));
    assert!(!narrowed.scope.allows_upstream("forbidden"));
    assert_eq!(narrowed.scope.subject(), Some("alice"));
    assert_eq!(narrowed.scope.tool_access(), ToolAccess::CodeModeOnly);
    assert!(Arc::ptr_eq(&context.first_party, &narrowed.first_party));
    assert!(
        context.scope.allows_upstream("other"),
        "original context is unchanged"
    );
    assert_eq!(context.narrowed_to_upstreams(None).scope, context.scope);
    assert!(
        !context
            .narrowed_to_upstreams(Some(&BTreeSet::new()))
            .scope
            .allows_upstream("allowed")
    );
}

#[test]
fn discovery_scope_narrows_root_and_never_expands_first_party_only() {
    let mut context = SkillRegistryContext::first_party_only();
    let allowed = BTreeSet::from(["macpoo".to_string()]);
    assert!(
        !context
            .narrowed_to_upstreams(Some(&allowed))
            .scope
            .allows_upstream("macpoo")
    );
    context.scope = SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct);
    let narrowed = context.narrowed_to_upstreams(Some(&allowed));
    assert!(narrowed.scope.allows_upstream("macpoo"));
    assert!(!narrowed.scope.allows_upstream("depot"));
    assert_eq!(narrowed.scope.subject(), Some("alice"));
}

#[tokio::test]
async fn discovery_scope_preserves_private_artifact_authorization() {
    let private = artifact_context(SkillVisibility::Private);
    let allowed = BTreeSet::from(["macpoo".to_string()]);
    let denied = private.narrowed_to_upstreams(Some(&allowed));
    assert!(
        get_visible_skill(&denied, "skill://labby/artifact/SKILL.md")
            .await
            .unwrap()
            .is_none()
    );
    let owner = private.with_artifact_access(artifact_access("tenant-a", "owner", false));
    let narrowed = owner.narrowed_to_upstreams(Some(&allowed));
    assert!(
        get_visible_skill(&narrowed, "skill://labby/artifact/SKILL.md")
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        read_visible_skill_file(&narrowed, "skill://labby/artifact/notes.md")
            .await
            .unwrap()
            .text(),
        Some("owner notes")
    );
}

#[test]
fn default_scope_is_first_party_only() {
    let scope = SkillCallerScope::default();
    assert!(!scope.allows_upstream("github"));
    assert!(scope.subject().is_none());
}

#[test]
fn root_scope_allows_every_upstream() {
    let scope = SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct);
    assert!(scope.allows_upstream("github"));
    assert!(scope.allows_upstream("gitlab"));
    assert_eq!(scope.subject(), Some("alice"));
}

#[test]
fn protected_scope_is_an_allowlist() {
    let scope = SkillCallerScope::restricted(
        ["github".to_string(), "docs".to_string()],
        None,
        ToolAccess::CodeModeOnly,
    );
    assert!(scope.allows_upstream("github"));
    assert!(scope.allows_upstream("docs"));
    assert!(!scope.allows_upstream("private"));
    assert_eq!(scope.tool_access(), ToolAccess::CodeModeOnly);
}

#[tokio::test]
async fn first_party_context_lists_and_reads_same_registry() {
    let context = SkillRegistryContext::first_party_only();
    let listing = list_visible_skills(&context).await;
    let entry = listing
        .skills
        .iter()
        .find(|entry| entry.uri == "skill://labby/using-labby/SKILL.md")
        .expect("bundled skill");
    let file = read_visible_skill_file(&context, &entry.uri)
        .await
        .expect("read");
    assert_eq!(file.skill_uri, entry.uri);
    assert!(file.text().unwrap().contains("name: using-labby"));
    let digest = entry
        .resources
        .as_ref()
        .and_then(|resources| resources.iter().find(|resource| resource.uri == entry.uri))
        .expect("SKILL.md digest");
    assert_eq!(file.digest, digest.digest);
    assert_eq!(listing.ttl_ms, Some(FIRST_PARTY_SKILLS_LIST_TTL_MS));
}

#[tokio::test]
async fn artifact_visibility_filters_manifest_and_unlisted_support_uri() {
    let private = artifact_context(SkillVisibility::Private);
    assert!(
        get_visible_skill(&private, "skill://labby/using-labby/SKILL.md")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        get_visible_skill(&private, "skill://labby/artifact/SKILL.md")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        get_visible_skill(&private, "skill://labby/artifact/notes.md")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        read_visible_skill_file(&private, "skill://labby/artifact/notes.md")
            .await
            .is_err()
    );

    let member = artifact_context(SkillVisibility::Private)
        .with_artifact_access(artifact_access("tenant-a", "member", false));
    assert!(
        get_visible_skill(&member, "skill://labby/artifact/SKILL.md")
            .await
            .unwrap()
            .is_none()
    );

    let owner = artifact_context(SkillVisibility::Private)
        .with_artifact_access(artifact_access("tenant-a", "owner", false));
    assert_eq!(
        read_visible_skill_file(&owner, "skill://labby/artifact/notes.md")
            .await
            .unwrap()
            .text(),
        Some("owner notes")
    );
    assert_eq!(
        list_visible_skills(&owner).await.cache_scope.as_deref(),
        Some(CACHE_SCOPE_PRIVATE)
    );

    let admin = artifact_context(SkillVisibility::Private)
        .with_artifact_access(artifact_access("tenant-a", "admin", true));
    assert!(
        resolve_visible_skill(&admin, "skill://labby/artifact/notes.md")
            .await
            .unwrap()
            .is_none(),
        "project administration does not grant access to another principal's private records"
    );

    let platform_admin = artifact_context(SkillVisibility::Private).with_artifact_access(
        artifact_access_with_platform_role("tenant-a", "platform-admin", true, true),
    );
    assert!(
        resolve_visible_skill(&platform_admin, "skill://labby/artifact/notes.md")
            .await
            .unwrap()
            .is_some()
    );

    let tenant_member = artifact_context(SkillVisibility::Tenant)
        .with_artifact_access(artifact_access("tenant-a", "member", false));
    assert!(
        resolve_visible_skill(&tenant_member, "skill://labby/artifact/notes.md")
            .await
            .unwrap()
            .is_some()
    );

    let cross_tenant = artifact_context(SkillVisibility::Tenant)
        .with_artifact_access(artifact_access("tenant-b", "owner", true));
    assert!(
        get_visible_skill(&cross_tenant, "skill://labby/artifact/notes.md")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn overlapping_artifact_resource_requires_access_to_every_owner() {
    use std::collections::BTreeMap;

    let shared_uri = "skill://labby/parent/child/shared.txt";
    let shared = "shared bytes";
    let make_skill = |name: &str, manifest: &str| {
        let body = format!("---\nname: {name}\ndescription: nested\n---\n");
        LocalSkill {
            unlisted: false,
            entry: SkillEntry {
                uri: manifest.to_owned(),
                frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(&body).unwrap(),
                resources: Some(vec![
                    SkillResource {
                        uri: manifest.to_owned(),
                        digest: ResourceDigest::of_bytes(body.as_bytes()).to_wire(),
                        size: body.len() as u64,
                    },
                    SkillResource {
                        uri: shared_uri.to_owned(),
                        digest: ResourceDigest::of_bytes(shared.as_bytes()).to_wire(),
                        size: shared.len() as u64,
                    },
                ]),
                meta: None,
            },
            files: Arc::new(BTreeMap::from([
                (manifest.to_owned(), body.into_bytes()),
                (shared_uri.to_owned(), shared.as_bytes().to_vec()),
            ])),
        }
    };
    let ownership = |actor: &str| {
        LibraryOwnership::canonical(
            LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
            LibraryActorId::from_canonical_projection(actor).unwrap(),
        )
    };
    let providers = FirstPartySkillProviders::from_artifact_skills([
        (
            make_skill("parent", "skill://labby/parent/SKILL.md"),
            ArtifactSkillAccess {
                ownership: ownership("owner"),
                visibility: SkillVisibility::Private,
            },
        ),
        (
            make_skill("child", "skill://labby/parent/child/SKILL.md"),
            ArtifactSkillAccess {
                ownership: ownership("child-owner"),
                visibility: SkillVisibility::Tenant,
            },
        ),
    ]);
    assert_eq!(providers.find_all(shared_uri).len(), 2);
    assert_eq!(providers.artifact_access(shared_uri).unwrap().len(), 2);
    let generation = Arc::new(FirstPartyGeneration {
        id: 8,
        digest: "nested".into(),
        active_digest: "nested-active".into(),
        providers,
        rejected: Vec::new(),
        local_epoch: 0,
        artifact_rejected: Vec::new(),
        bytes: shared.len(),
        resources: 3,
        degraded: None,
    });
    let member = SkillRegistryContext::from_generation(Arc::clone(&generation))
        .with_artifact_access(artifact_access("tenant-a", "member", false));
    let member_listing = list_visible_skills(&member).await;
    assert!(
        member_listing
            .skills
            .iter()
            .all(|entry| entry.uri != "skill://labby/parent/child/SKILL.md"),
        "a caller must not discover a skill whose complete resource set is unreadable"
    );
    assert!(read_visible_skill_file(&member, shared_uri).await.is_err());
    let owner = SkillRegistryContext::from_generation(generation)
        .with_artifact_access(artifact_access("tenant-a", "owner", false));
    assert_eq!(
        read_visible_skill_file(&owner, shared_uri)
            .await
            .unwrap()
            .text(),
        Some(shared)
    );
}

#[tokio::test]
async fn supporting_file_and_manifest_remain_on_the_captured_generation() {
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("pinned");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: pinned\ndescription: old\n---\n\nold\n",
    )
    .unwrap();
    std::fs::write(dir.join("notes.md"), "old notes").unwrap();
    let manager =
        FirstPartyGenerationManager::new(temp.path().to_path_buf(), GenerationLimits::default());
    let pinned = SkillRegistryContext::from_generation(manager.generation());
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: pinned\ndescription: new\n---\n\nnew\n",
    )
    .unwrap();
    std::fs::write(dir.join("notes.md"), "new notes").unwrap();
    manager.refresh(None).unwrap();

    let notes_uri = "skill://labby/pinned/notes.md";
    let old_entry = resolve_visible_skill(&pinned, notes_uri)
        .await
        .unwrap()
        .unwrap();
    let old_file = read_visible_skill_file(&pinned, notes_uri).await.unwrap();
    assert_eq!(old_entry.frontmatter["description"], "old");
    assert_eq!(old_file.text(), Some("old notes"));
    let resource = old_entry
        .resources
        .as_ref()
        .unwrap()
        .iter()
        .find(|resource| resource.uri == notes_uri)
        .unwrap();
    assert_eq!(resource.digest, old_file.digest);
    assert!(
        labby_runtime::skills::parse_digest(&resource.digest)
            .unwrap()
            .matches(old_file.text().unwrap().as_bytes())
    );
}

#[tokio::test]
#[cfg(all(feature = "gateway", feature = "skills", feature = "proxy-testkit"))]
async fn reminted_unlisted_supporting_uri_resolves_and_reads_through_gateway() {
    use std::collections::HashMap;

    use labby_gateway::gateway::manager::GatewayRuntimeHandle;
    use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
    use serde_json::json;

    let skill_body = "---\nname: unlisted\ndescription: a test skill\n---\n\n# Body\n";
    let native_skill_uri = "skill://native/unlisted/SKILL.md";
    let native_notes_uri = "skill://native/unlisted/notes.md";
    let reminted_skill_uri = "skill://up/skill/native/unlisted/SKILL.md";
    let reminted_notes_uri = "skill://up/skill/native/unlisted/notes.md";
    let notes_digest = ResourceDigest::of_bytes(b"supporting notes").to_wire();
    let parent_body = "---\nname: parent\ndescription: parent skill\n---\n";
    let child_body = "---\nname: child\ndescription: child skill\n---\n";
    let parent_uri = "skill://native/parent/SKILL.md";
    let child_uri = "skill://native/parent/child/SKILL.md";
    let shared_uri = "skill://native/parent/child/shared.txt";
    let shared_body = "shared supporting bytes";
    let shared_resource = json!({
        "uri": shared_uri,
        "digest": ResourceDigest::of_bytes(shared_body.as_bytes()).to_wire(),
        "size": shared_body.len()
    });
    let nested_listing = json!({
        "resultType": "complete",
        "skills": [
            {
                "uri": parent_uri,
                "frontmatter": { "name": "parent", "description": "parent skill" },
                "resources": [
                    { "uri": parent_uri, "digest": ResourceDigest::of_bytes(parent_body.as_bytes()).to_wire(), "size": parent_body.len() },
                    { "uri":"skill://native/parent/unique.txt", "digest":ResourceDigest::of_bytes(b"unique").to_wire(),"size":6 },
                    shared_resource.clone()
                ]
            },
            {
                "uri": child_uri,
                "frontmatter": { "name": "child", "description": "child skill" },
                "resources": [
                    { "uri": child_uri, "digest": ResourceDigest::of_bytes(child_body.as_bytes()).to_wire(), "size": child_body.len() },
                    shared_resource
                ]
            }
        ]
    });
    let unlisted_entry = json!({
        "uri": native_skill_uri,
        "frontmatter": { "name": "unlisted", "description": "a test skill" },
        "resources": [
            {
                "uri": native_skill_uri,
                "digest": ResourceDigest::of_bytes(skill_body.as_bytes()).to_wire(),
                "size": skill_body.len()
            },
            { "uri": native_notes_uri, "digest": notes_digest, "size": "supporting notes".len() }
        ]
    });

    let pool = Arc::new(UpstreamPool::new());
    pool.insert_scripted_skills_server_for_tests(
        "up",
        nested_listing,
        unlisted_entry,
        HashMap::from([
            (native_skill_uri.to_string(), skill_body.to_string()),
            (native_notes_uri.to_string(), "supporting notes".to_string()),
            (parent_uri.to_string(), parent_body.to_string()),
            (child_uri.to_string(), child_body.to_string()),
            (shared_uri.to_string(), shared_body.to_string()),
        ]),
    )
    .await;

    let upstream = UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: "up".to_string(),
        url: None,
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
        command: Some("true".to_string()),
        args: Vec::new(),
        env: Default::default(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: true,
        proxy_apps: false,
        share_with_members: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    };
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(pool)).await;
    let gateway_manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ),
    );
    gateway_manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            upstream: vec![upstream],
            ..GatewayConfig::default()
        })
        .await;
    let generation_root = tempfile::tempdir().unwrap();
    let generation_skill = generation_root.path().join("generation-marker");
    std::fs::create_dir_all(&generation_skill).unwrap();
    std::fs::write(
        generation_skill.join("SKILL.md"),
        "---\nname: generation-marker\ndescription: old\n---\n",
    )
    .unwrap();
    let generation_manager = crate::skills::registry::FirstPartyGenerationManager::new(
        generation_root.path().to_path_buf(),
        crate::skills::registry::GenerationLimits::default(),
    );
    let pinned_generation = generation_manager.generation();
    let pinned_id = pinned_generation.id;
    let context = SkillRegistryContext::from_generation_with_manager(
        pinned_generation,
        gateway_manager,
        SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct),
    );
    std::fs::write(
        generation_skill.join("SKILL.md"),
        "---\nname: generation-marker\ndescription: new\n---\n",
    )
    .unwrap();
    generation_manager.refresh(None).unwrap();
    assert_ne!(pinned_id, generation_manager.generation().id);
    assert_eq!(context.generation_id(), pinned_id);

    let listing = list_visible_skills(&context).await;
    assert!(
        listing
            .skills
            .iter()
            .any(|entry| entry.uri.ends_with("/parent/SKILL.md"))
    );
    assert!(
        listing
            .skills
            .iter()
            .any(|entry| entry.uri.ends_with("/parent/child/SKILL.md"))
    );
    let folder = async |uri: &str| {
        let params = crate::skills::directory::DirectoryParams {
            uri: uri.to_owned(),
            cursor: None,
        };
        let listing = directory_skill_listing(&context, uri).await?;
        crate::skills::directory::directory_page(
            &listing,
            &params,
            &context.catalog_visibility_key(),
        )
        .map(|page| {
            page.resources
                .into_iter()
                .map(|child| (child.name, child.mime_type))
                .collect::<Vec<_>>()
        })
    };
    let kind = |kind: &str| Some(kind.to_owned());
    assert_eq!(
        folder("skill://up/skill/native/parent").await.unwrap(),
        [
            ("SKILL.md".to_owned(), kind("text/markdown")),
            ("child".to_owned(), kind("inode/directory")),
            ("unique.txt".to_owned(), None),
        ],
        "a connected server's folder shows its own files and skills"
    );
    assert!(
        folder("skill://labby/generation-marker")
            .await
            .unwrap()
            .iter()
            .any(|(name, _)| name == "SKILL.md"),
        "Labby's own folders stay open beside it"
    );
    for unknown in ["skill://up/skill/native/none", "skill://other/skill/a"] {
        assert_eq!(folder(unknown).await.unwrap_err().kind(), "invalid_param");
    }
    let listed_owner = resolve_visible_skill(&context, "skill://up/skill/native/parent/unique.txt")
        .await
        .unwrap()
        .expect("listed supporting file owner");
    assert!(listed_owner.uri.ends_with("/parent/SKILL.md"));
    let reminted_shared_uri = "skill://up/skill/native/parent/child/shared.txt";
    let shared_file = read_visible_skill_file(&context, reminted_shared_uri)
        .await
        .expect("identically bound nested supporting resource remains readable");
    assert_eq!(shared_file.text(), Some(shared_body));

    let fetched = get_visible_skill(&context, reminted_skill_uri)
        .await
        .unwrap()
        .expect("unlisted skill resolves through skills/get");
    assert_eq!(fetched.uri, reminted_skill_uri);

    let entry = resolve_visible_skill(&context, reminted_notes_uri)
        .await
        .unwrap()
        .expect("unlisted supporting URI resolves through cached ownership");
    assert_eq!(entry.uri, reminted_skill_uri);
    assert!(entry.resources.as_ref().is_some_and(|resources| {
        resources
            .iter()
            .any(|resource| resource.uri == reminted_notes_uri)
    }));

    let file = read_visible_skill_file(&context, reminted_notes_uri)
        .await
        .expect("cached owner binds the supporting resource read");
    assert_eq!(file.uri, reminted_notes_uri);
    assert_eq!(file.skill_uri, reminted_skill_uri);
    assert_eq!(file.origin, "up");
    assert_eq!(file.digest, notes_digest);
    assert_eq!(file.text(), Some("supporting notes"));
}

/// Poll the usage store until `count` rows land; writes are detached.
#[cfg(feature = "gateway")]
async fn usage_rows(
    store: &labby_gateway::usage::UsageStore,
    count: usize,
) -> Vec<labby_gateway::usage::query::UpstreamCallRecordView> {
    for _ in 0..200 {
        let (rows, _, _) = store
            .list_calls(labby_gateway::usage::query::UsageCallsQuery {
                limit: 100,
                ..Default::default()
            })
            .await
            .unwrap();
        if rows.len() >= count {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("usage store never reached {count} rows");
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn skill_reads_and_gets_are_counted_by_origin_and_name() {
    use labby_gateway::gateway::manager::GatewayRuntimeHandle;
    let directory = tempfile::tempdir().unwrap();
    let store = Arc::new(
        labby_gateway::usage::UsageStore::open(directory.path().join("usage.db"))
            .await
            .unwrap(),
    );
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_usage_store(Arc::clone(&store)),
    );
    let context = SkillRegistryContext::with_manager(
        manager,
        SkillCallerScope::root(None, ToolAccess::Direct),
    );
    let skill_md = "skill://labby/using-labby/SKILL.md";
    let entry = resolve_visible_skill(&context, skill_md)
        .await
        .unwrap()
        .expect("bundled skill resolves");
    read_visible_skill_file(&context, skill_md).await.unwrap();
    let supporting = entry
        .resources
        .iter()
        .flatten()
        .map(|resource| resource.uri.clone())
        .find(|uri| uri != skill_md);
    if let Some(uri) = &supporting {
        read_visible_skill_file(&context, uri).await.unwrap();
    }
    assert!(
        read_visible_skill_file(&context, "skill://labby/no-such-skill/SKILL.md")
            .await
            .is_err()
    );
    // Invalid input is not a use, and neither is a miss on an origin that
    // does not exist: callers must not be able to mint usage rows.
    assert!(
        read_visible_skill_file(&context, "not a skill uri")
            .await
            .is_err()
    );
    drop(read_visible_skill_file(&context, "skill://no-such-origin/x/SKILL.md").await);
    // `skills/get` answers only for the skill's own URI.
    if let Some(uri) = &supporting {
        assert!(get_visible_skill(&context, uri).await.unwrap().is_none());
    }

    let expected = 3 + 2 * usize::from(supporting.is_some());
    let rows = usage_rows(&store, expected).await;
    let mut seen = rows
        .iter()
        .map(|row| {
            assert_eq!(row.capability, "skills");
            (
                row.operation.as_str(),
                row.upstream.as_str(),
                row.tool.as_str(),
                row.outcome.as_str(),
            )
        })
        .collect::<Vec<_>>();
    seen.sort_unstable();
    let mut want = vec![
        ("skill.get", "labby", "using-labby", "ok"),
        ("skill.read", "labby", "using-labby", "ok"),
        ("skill.read", "labby", "(unresolved)", "not_found"),
    ];
    if supporting.is_some() {
        want.push(("skill.file.read", "labby", "using-labby", "ok"));
        want.push(("skill.get", "labby", "(unresolved)", "not_found"));
    }
    want.sort_unstable();
    assert_eq!(rows.len(), expected, "{seen:?}");
    assert_eq!(seen.len(), want.len());
    assert_eq!(seen, want);
}

#[tokio::test]
async fn first_party_only_context_records_nothing_and_never_panics() {
    // No manager means no usage store; recording must be a silent no-op.
    let context = SkillRegistryContext::first_party_only();
    record_skill_use(
        &context,
        "skill.read",
        Some("skill://labby/using-labby/SKILL.md"),
        "skill://labby/using-labby/SKILL.md",
        "ok",
        std::time::Instant::now(),
    )
    .await;
}

#[tokio::test]
async fn an_unlisted_skill_is_found_by_code_mode_and_read_by_its_uri_only() {
    use crate::skills::local::{SkillRoot, load_skill_roots_bounded};

    let dir = tempfile::tempdir().unwrap();
    for name in ["listed", "hidden"] {
        let folder = dir.path().join(name).join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let body = format!("---\nname: {name}\ndescription: about {name}\n---\nbody\n");
        std::fs::write(folder.join("SKILL.md"), body).unwrap();
    }
    let root = |name: &str| SkillRoot {
        unlisted: name == "hidden",
        ..SkillRoot::checkout(dir.path().join(name), "team", name)
    };
    let loaded = load_skill_roots_bounded(&[root("listed"), root("hidden")], None).unwrap();
    let mut context = artifact_context(SkillVisibility::Private);
    let generation = Arc::get_mut(&mut context.first_party).unwrap();
    generation.providers = FirstPartySkillProviders::from_local_skills(loaded.skills.into_values());

    let names = |context: &SkillRegistryContext| {
        let listing = first_party_skill_listing(context).skills.into_iter();
        let names = listing.map(|skill| skill.frontmatter_str("name").unwrap().to_owned());
        names
            .filter(|name| ["listed", "hidden"].contains(&name.as_str()))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&context), ["listed"]);
    let shared = context.first_party.providers.shared_skills();
    assert!(shared.iter().all(|skill| skill.name != "hidden"));
    let hidden = "skill://labby/hidden/SKILL.md";
    let read = get_visible_skill(&context, hidden).await.unwrap();
    assert_eq!(read.unwrap().uri, hidden);

    let guard = register_code_mode_skill_context(context.clone());
    let code_mode = code_mode_skill_context(guard.token()).unwrap();
    assert_eq!(names(&code_mode), ["hidden", "listed"]);
    assert_ne!(
        code_mode.catalog_visibility_key(),
        context.catalog_visibility_key()
    );
}

#[tokio::test]
#[cfg(all(feature = "gateway", feature = "proxy-testkit"))]
async fn a_route_that_lists_its_skills_has_those_and_no_others() {
    use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
    use labby_gateway::gateway::manager::GatewayRuntimeHandle;
    use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
    use serde_json::json;
    let entries = ["wanted", "other"].map(|name| {
        let uri = format!("skill://native/{name}/SKILL.md");
        json!({"uri": uri, "frontmatter": {"name": name, "description": "about triage"},
            "resources": [{"uri": uri, "digest": ResourceDigest::of_bytes(b"body").to_wire(), "size": 4}]})
    });
    let pool = Arc::new(UpstreamPool::new());
    pool.insert_scripted_skills_server_for_tests(
        "up",
        json!({"resultType": "complete", "skills": entries, "ttlMs": 30000}),
        json!({}),
        std::collections::HashMap::new(),
    )
    .await;
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(pool)).await;
    let gateway = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ),
    );
    let up: UpstreamConfig =
        serde_json::from_value(json!({"name": "up", "command": "true", "proxy_skills": true}))
            .unwrap();
    gateway
        .seed_config_unchecked_for_tests(GatewayConfig {
            upstream: vec![up],
            ..GatewayConfig::default()
        })
        .await;
    let root = tempfile::tempdir().unwrap();
    for name in ["mine", "hidden"] {
        let dir = root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let text = format!("---\nname: {name}\ndescription: about triage\n---\n\n{name}\n");
        std::fs::write(dir.join("SKILL.md"), text).unwrap();
        std::fs::write(dir.join("notes.md"), "notes").unwrap();
    }
    let generation =
        FirstPartyGenerationManager::new(root.path().to_path_buf(), GenerationLimits::default())
            .generation();
    let (mine, wanted) = (
        "skill://labby/mine/SKILL.md",
        "skill://up/skill/native/wanted/SKILL.md",
    );
    // The route selects no server, so `up` is there for the listed skill only.
    let context = |only: Option<&[&str]>| {
        let scope = SkillCallerScope::restricted([], Some("alice".into()), ToolAccess::Direct);
        SkillRegistryContext::from_generation_with_manager(
            Arc::clone(&generation),
            Arc::clone(&gateway),
            scope,
        )
        .with_only_skills(only.map(|only| only.iter().map(|uri| (*uri).to_string()).collect()))
    };
    let uris = |listing: SkillsListResult| {
        listing
            .skills
            .into_iter()
            .map(|entry| entry.uri)
            .collect::<BTreeSet<_>>()
    };
    let both = BTreeSet::from([mine.to_string(), wanted.to_string()]);

    let held = context(Some(&[mine, wanted]));
    assert_eq!(uris(list_visible_skills(&held).await), both);
    // A cap on the results is not spent on what the list leaves out.
    assert_eq!(
        uris(list_visible_skills_bounded(&held, Some(1)).await),
        both
    );
    let found = search_visible_skills_bounded(&held, "triage", 5, |_| {}).await;
    assert_eq!(uris(found), both);
    let narrowed = held.narrowed_to_upstreams(Some(&BTreeSet::new()));
    assert_eq!(uris(list_visible_skills(&narrowed).await), both);
    // A linked Labby that waits for this list is not asked, listed or not.
    let waiting = held.asking_only(&BTreeSet::new());
    assert_eq!(
        uris(list_visible_skills(&waiting).await),
        BTreeSet::from([mine.to_string()])
    );
    let page = list_visible_skills_page(&held, None).await.unwrap();
    let origins = page.meta.as_ref().unwrap()[aggregate::SKILL_ORIGINS_META_KEY].clone();
    assert_eq!(origins["up"], json!([]), "its tools are not in reach");

    for uri in [mine, wanted, "skill://labby/mine/notes.md"] {
        let found = resolve_visible_skill(&held, uri).await.unwrap();
        assert!(found.is_some(), "{uri}");
    }
    assert!(
        read_visible_skill_file(&held, "skill://labby/mine/notes.md")
            .await
            .is_ok()
    );
    for uri in [
        "skill://labby/hidden/SKILL.md",
        "skill://labby/hidden/notes.md",
        "skill://up/skill/native/other/SKILL.md",
    ] {
        assert!(resolve_visible_skill(&held, uri).await.unwrap().is_none());
        let refused = read_visible_skill_file(&held, uri).await.unwrap_err();
        assert_eq!(refused.kind(), "not_found", "{uri}");
    }
    assert!(uris(list_visible_skills(&context(Some(&[]))).await).is_empty());
    let all = uris(list_visible_skills(&context(None)).await);
    assert!(all.contains("skill://labby/hidden/SKILL.md") && !all.contains(wanted));
}
