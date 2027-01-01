use std::collections::BTreeMap;

use rmcp::model::{ClientCapabilities, CustomNotification, JsonObject};
use serde_json::json;

use super::*;

fn settings(value: Value) -> JsonObject {
    value.as_object().cloned().unwrap()
}

fn declaration(upstream: &str, entries: &[(&str, Value)]) -> UpstreamExtensionDeclaration {
    UpstreamExtensionDeclaration {
        upstream: upstream.to_owned(),
        extensions: entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), settings(value.clone())))
            .collect(),
        experimental: BTreeMap::new(),
    }
}

#[test]
fn extension_namespaces_follow_the_extension_name() {
    assert!(method_belongs_to(
        "files/upload",
        "io.modelcontextprotocol/files"
    ));
    assert!(method_belongs_to(
        "io.modelcontextprotocol/files/upload",
        "io.modelcontextprotocol/files"
    ));
    assert!(method_belongs_to("foo/bar", "com.example/foo"));
    assert!(!method_belongs_to("foobar/x", "com.example/foo"));
    assert!(!method_belongs_to("foo/", "com.example/foo"));
    assert!(!method_belongs_to("foo", "com.example/foo"));
    assert!(notification_belongs_to(
        "notifications/foo/ping",
        "com.example/foo"
    ));
    assert!(notification_belongs_to(
        "notifications/foo",
        "com.example/foo"
    ));
    assert!(notification_belongs_to(
        "notifications/claude/channel",
        "claude/channel"
    ));
    assert!(!notification_belongs_to("foo/ping", "com.example/foo"));
}

#[test]
fn core_namespaces_are_never_claimed_by_an_extension() {
    assert!(!method_belongs_to("tools/secret", "com.example/tools"));
    assert!(!notification_belongs_to(
        "notifications/tools/list_changed",
        "com.example/tools"
    ));
    assert!(is_core_method("resources/whatever"));
    assert!(!is_core_method("files/upload"));
}

#[test]
fn notifications_need_a_declared_non_owned_key() {
    let mut capabilities = ClientCapabilities::default();
    assert!(!client_declares_notification(
        &capabilities,
        "notifications/foo/ping"
    ));
    capabilities.extensions = Some(BTreeMap::from([
        ("com.example/foo".to_owned(), JsonObject::new()),
        (
            "io.modelcontextprotocol/events".to_owned(),
            JsonObject::new(),
        ),
    ]));
    assert!(client_declares_notification(
        &capabilities,
        "notifications/foo/ping"
    ));
    // Events is Labby-owned: Labby's own handlers deliver those.
    assert!(!client_declares_notification(
        &capabilities,
        "notifications/events/event"
    ));
    capabilities.experimental = Some(BTreeMap::from([(
        "claude/channel".to_owned(),
        JsonObject::new(),
    )]));
    assert!(client_declares_notification(
        &capabilities,
        "notifications/claude/channel"
    ));
}

#[test]
fn attribution_tags_and_replaces_the_upstream() {
    let mut notification = CustomNotification::new("notifications/foo/ping", Some(json!({"n": 1})));
    notification
        .get_meta_mut()
        .0
        .0
        .insert(UPSTREAM_META_KEY.to_owned(), json!("inner"));
    attribute_notification(&mut notification, "outer");
    let wire = serde_json::to_value(&notification).unwrap();
    assert_eq!(wire["params"]["_meta"][UPSTREAM_META_KEY], "outer");
    assert_eq!(wire["params"]["n"], 1);
    let round_trip = CustomNotification::from(ExtensionNotification::from(notification));
    assert_eq!(serde_json::to_value(&round_trip).unwrap(), wire);
}

#[test]
fn aggregation_is_a_union_filtered_by_visibility() {
    let declarations = vec![
        declaration("alpha", &[("com.example/foo", json!({"version": 1}))]),
        declaration("beta", &[("io.modelcontextprotocol/files", json!({}))]),
        declaration("team-b", &[("com.example/secret", json!({}))]),
    ];
    let aggregated = aggregate_extensions(&declarations, |name| name != "team-b");
    assert_eq!(
        aggregated.extensions.keys().collect::<Vec<_>>(),
        ["com.example/foo", "io.modelcontextprotocol/files"]
    );
    assert_eq!(
        aggregated.extensions["com.example/foo"],
        settings(json!({"version": 1}))
    );
    assert!(!aggregated.extensions.contains_key("com.example/secret"));
}

#[test]
fn disagreeing_settings_keep_only_agreed_entries_in_any_order() {
    let alpha = declaration(
        "alpha",
        &[("com.example/foo", json!({"mode": "a", "shared": true}))],
    );
    let beta = declaration(
        "beta",
        &[("com.example/foo", json!({"mode": "b", "shared": true}))],
    );
    let forward = aggregate_extensions(&[alpha.clone(), beta.clone()], |_| true);
    let reverse = aggregate_extensions(&[beta, alpha], |_| true);
    assert_eq!(forward, reverse);
    assert_eq!(
        forward.extensions["com.example/foo"],
        settings(json!({"shared": true}))
    );
}

#[test]
fn labby_owned_keys_are_never_taken_from_upstreams() {
    let capabilities = rmcp::model::ServerCapabilities::builder()
        .enable_extensions_with(BTreeMap::from([
            (
                "io.modelcontextprotocol/skills".to_owned(),
                JsonObject::new(),
            ),
            ("io.modelcontextprotocol/ui".to_owned(), JsonObject::new()),
            ("com.example/foo".to_owned(), JsonObject::new()),
        ]))
        .enable_experimental_with(BTreeMap::from([
            (
                "io.modelcontextprotocol/events".to_owned(),
                JsonObject::new(),
            ),
            ("com.example/bar".to_owned(), JsonObject::new()),
        ]))
        .build();
    let declared = declaration_from_capabilities("alpha", &capabilities).unwrap();
    assert_eq!(
        declared.extensions.keys().collect::<Vec<_>>(),
        ["com.example/foo"]
    );
    assert_eq!(
        declared.experimental.keys().collect::<Vec<_>>(),
        ["com.example/bar"]
    );
    assert!(!declared.owns_method("events/poll"));
    let mut own = Some(BTreeMap::from([(
        "com.example/foo".to_owned(),
        settings(json!({"labby": true})),
    )]));
    merge_missing(
        &mut own,
        BTreeMap::from([(
            "com.example/foo".to_owned(),
            settings(json!({"upstream": true})),
        )]),
    );
    assert_eq!(
        own.unwrap()["com.example/foo"],
        settings(json!({"labby": true}))
    );
}

#[test]
fn oversized_entries_are_dropped_and_counts_bounded() {
    let mut map = BTreeMap::new();
    map.insert(
        "com.example/huge".to_owned(),
        settings(json!({"blob": "x".repeat(MAX_PASSTHROUGH_SETTINGS_BYTES)})),
    );
    for index in 0..(MAX_PASSTHROUGH_ENTRIES + 5) {
        map.insert(format!("com.example/e{index:03}"), JsonObject::new());
    }
    let bounded = bounded_passthrough_map(Some(map)).unwrap();
    assert_eq!(bounded.len(), MAX_PASSTHROUGH_ENTRIES);
    assert!(!bounded.contains_key("com.example/huge"));
}

#[test]
fn routing_picks_the_single_declarer_and_requires_a_hint_otherwise() {
    let declarations = vec![
        declaration("alpha", &[("com.example/foo", json!({}))]),
        declaration("beta", &[("com.example/foo", json!({}))]),
        declaration("gamma", &[("io.modelcontextprotocol/files", json!({}))]),
    ];
    assert_eq!(
        resolve_extension_route("files/upload", &declarations, |_| true, None),
        ExtensionRoute::Upstream("gamma".to_owned())
    );
    assert_eq!(
        resolve_extension_route("foo/echo", &declarations, |_| true, None),
        ExtensionRoute::Ambiguous {
            candidates: vec!["alpha".to_owned(), "beta".to_owned()]
        }
    );
    assert_eq!(
        resolve_extension_route("foo/echo", &declarations, |_| true, Some("beta")),
        ExtensionRoute::Upstream("beta".to_owned())
    );
    assert_eq!(
        resolve_extension_route("foo/echo", &declarations, |_| true, Some("gamma")),
        ExtensionRoute::HintMismatch {
            hint: "gamma".to_owned(),
            candidates: vec!["alpha".to_owned(), "beta".to_owned()]
        }
    );
    // Visibility removes a candidate, which also removes the ambiguity.
    assert_eq!(
        resolve_extension_route("foo/echo", &declarations, |name| name != "beta", None),
        ExtensionRoute::Upstream("alpha".to_owned())
    );
    assert_eq!(
        resolve_extension_route("unknown/method", &declarations, |_| true, None),
        ExtensionRoute::NotExtension
    );
    assert_eq!(
        resolve_extension_route("tools/foo", &declarations, |_| true, None),
        ExtensionRoute::NotExtension
    );
}

#[test]
fn relay_projection_forwards_vendor_extensions_and_experimental() {
    let mut capabilities = ClientCapabilities::default();
    capabilities.extensions = Some(BTreeMap::from([
        ("com.example/foo".to_owned(), settings(json!({"level": 2}))),
        (
            "io.modelcontextprotocol/files".to_owned(),
            JsonObject::new(),
        ),
        (
            "io.modelcontextprotocol/ui".to_owned(),
            settings(json!({"mimeTypes": ["text/html;profile=mcp-app"], "x": 1})),
        ),
    ]));
    capabilities.experimental = Some(BTreeMap::from([(
        "claude/channel".to_owned(),
        JsonObject::new(),
    )]));
    let projected = super::super::relay_client_capabilities(capabilities);
    let extensions = projected.extensions.as_ref().unwrap();
    assert_eq!(extensions["com.example/foo"], settings(json!({"level": 2})));
    assert!(extensions.contains_key("io.modelcontextprotocol/files"));
    assert_eq!(
        extensions["io.modelcontextprotocol/ui"],
        settings(json!({"mimeTypes": ["text/html;profile=mcp-app"]}))
    );
    assert!(
        projected
            .experimental
            .unwrap()
            .contains_key("claude/channel")
    );
}

#[test]
fn capability_fingerprint_is_bounded_and_order_independent() {
    let mut first = ClientCapabilities::default();
    let mut a = JsonObject::new();
    a.insert("x".into(), json!(1));
    a.insert("y".into(), json!(2));
    first.extensions = Some(BTreeMap::from([("com.example/foo".to_owned(), a)]));
    let mut second = ClientCapabilities::default();
    let mut b = JsonObject::new();
    b.insert("y".into(), json!(2));
    b.insert("x".into(), json!(1));
    second.extensions = Some(BTreeMap::from([("com.example/foo".to_owned(), b)]));
    let first = super::super::relay_cache::capability_fingerprint(&first);
    assert_eq!(
        first,
        super::super::relay_cache::capability_fingerprint(&second)
    );
    assert!(first.starts_with("sha256:"));
    assert_eq!(first.len(), "sha256:".len() + 64);

    let mut many = ClientCapabilities::default();
    many.extensions = Some(
        (0..MAX_PASSTHROUGH_ENTRIES)
            .map(|index| {
                (
                    format!("com.example/e{index}"),
                    settings(json!({"blob": "y".repeat(1000)})),
                )
            })
            .collect(),
    );
    let many = super::super::relay_client_capabilities(many);
    assert_eq!(
        super::super::relay_cache::capability_fingerprint(&many).len(),
        first.len()
    );
}

#[test]
fn pooled_projection_withholds_tasks() {
    let mut capabilities = ClientCapabilities::builder()
        .enable_tasks()
        .enable_elicitation()
        .build();
    capabilities
        .extensions
        .get_or_insert_with(BTreeMap::new)
        .insert("com.example/foo".to_owned(), JsonObject::new());
    let pooled = super::super::pooled_client_capabilities(capabilities);
    let extensions = pooled.extensions.unwrap();
    assert!(!extensions.contains_key(rmcp::model::TASKS_EXTENSION_ID));
    assert!(extensions.contains_key("com.example/foo"));
    assert!(
        pooled.elicitation.is_none(),
        "the shared connection cannot answer input requests"
    );
}

#[test]
fn received_notification_meta_is_restored_without_replacing_entries() {
    let mut notification = CustomNotification::new("notifications/foo/ping", None);
    attribute_notification(&mut notification, "this-hop");
    let mut carried = rmcp::model::Extensions::new();
    carried.insert(rmcp::model::NotificationMetaObject::from(
        json!({"vendor/trace": "t-1", UPSTREAM_META_KEY: "nested"})
            .as_object()
            .cloned()
            .unwrap(),
    ));
    restore_notification_meta(&mut notification, Default::default(), &carried);
    let meta = &notification.get_meta().0.0;
    assert_eq!(meta["vendor/trace"], "t-1");
    assert_eq!(meta[UPSTREAM_META_KEY], "this-hop");
}

/// Without a connection, only a plain upstream's kept declaration speaks for
/// everybody: an OAuth one came from one caller's sign-in.
#[tokio::test]
async fn a_kept_declaration_of_an_oauth_or_disabled_upstream_stays_hidden() {
    let pool = UpstreamPool::new();
    for name in ["plain", "oauth", "disabled"] {
        let mut config = super::super::testsupport::test_upstream_config();
        config.name = name.to_owned();
        config.enabled = name != "disabled";
        if name == "oauth" {
            config.oauth = Some(
                serde_json::from_value(json!({
                    "mode": "authorization_code_pkce",
                    "registration": {"strategy": "preregistered", "client_id": "made-up"}
                }))
                .unwrap(),
            );
        }
        let mut entry = super::super::entries::lazy_upstream_entry(&config, name.into());
        entry.extensions = Some(declaration(name, &[("com.example/foo", json!({}))]));
        pool.configured_upstreams.insert(name.to_owned(), config);
        pool.insert_entry_for_tests(name, entry).await;
    }
    let shown: Vec<_> = pool
        .upstream_extension_declarations()
        .await
        .into_iter()
        .map(|declaration| declaration.upstream)
        .collect();
    assert_eq!(shown, ["plain"]);
}

/// An upstream that is away keeps the declaration it made while it was
/// connected, so a switch changed meanwhile has to apply when it is read.
#[test]
fn a_switch_applies_to_a_declaration_kept_from_before() {
    use labby_runtime::mcp_extensions::interceptors::InterceptorsConfig;
    use labby_runtime::mcp_extensions::{
        McpExtension, McpExtensionsPreferences, SWITCHES_TEST_LOCK, install, restore,
    };
    let _switches = SWITCHES_TEST_LOCK.lock().unwrap();
    let key = McpExtension::Interceptors.spec().server_keys[0];
    let capabilities = rmcp::model::ServerCapabilities::builder()
        .enable_extensions_with(BTreeMap::from([(key.to_owned(), JsonObject::new())]))
        .build();
    let on = McpExtensionsPreferences {
        interceptors: InterceptorsConfig {
            enabled: Some(true),
            ..InterceptorsConfig::default()
        },
        ..Default::default()
    };
    let before = install(&on);
    let kept = lasting_declaration("alpha", &capabilities).unwrap();
    assert!(passed_through(kept.clone()).is_none());
    assert!(declaration_from_capabilities("alpha", &capabilities).is_none());

    let crowded = rmcp::model::ServerCapabilities::builder()
        .enable_extensions_with(
            (0..MAX_PASSTHROUGH_ENTRIES)
                .map(|index| format!("z.example/{index}"))
                .chain([key.to_owned()])
                .map(|key| (key, JsonObject::new()))
                .collect(),
        )
        .build();
    let declared = declaration_from_capabilities("alpha", &crowded).unwrap();
    assert_eq!(
        declared.extensions.len(),
        MAX_PASSTHROUGH_ENTRIES,
        "a key Labby owns takes no other key's place"
    );

    let mut client = ClientCapabilities::default();
    client.extensions = Some(BTreeMap::from([(key.to_owned(), JsonObject::new())]));
    let forwarded = super::super::relay_client_capabilities(client.clone());
    assert!(
        forwarded
            .extensions
            .is_none_or(|map| !map.contains_key(key))
    );
    restore(before);
    let forwarded = super::super::relay_client_capabilities(client);
    assert!(forwarded.extensions.unwrap().contains_key(key));
    assert!(passed_through(kept).is_some());
}

#[test]
fn a_method_of_an_extension_that_labby_implements_is_never_passed_on() {
    for method in [
        "tools/call",
        "skills/list",
        "io.modelcontextprotocol/skills/list",
        "ui/open",
    ] {
        assert!(is_reserved_method(method), "{method}");
    }
    assert!(!is_reserved_method("foo/do"));
    // The full name is unmistakable, so it stays the server's own.
    assert!(!is_reserved_method("com.example/skills/list"));
}
