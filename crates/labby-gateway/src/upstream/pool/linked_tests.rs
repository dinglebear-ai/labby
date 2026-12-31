use super::fetch::{FetchError, add_page, build_catalog, mark_linked};
use super::*;
use crate::upstream::pool::helpers::cached_upstream_tool;
use crate::upstream::pool::testsupport::{named_test_upstream_config, test_tool};
use serde_json::json;

fn tool_row(namespace: &str, name: &str) -> serde_json::Value {
    json!({ "kind": "tool", "namespace": namespace, "tool": test_tool(name) })
}

fn catalog(config: &UpstreamConfig, entries: Vec<serde_json::Value>) -> LinkedCatalog {
    build_catalog(config, "far".into(), "1".into(), 0, entries)
}

fn ids(catalog: &LinkedCatalog) -> Vec<String> {
    catalog
        .namespaces
        .values()
        .flat_map(BTreeMap::values)
        .map(|linked| linked.tool.tool.name.to_string())
        .collect()
}

#[test]
fn rows_that_cannot_be_named_or_read_are_left_out_alone() {
    let catalog = catalog(
        &named_test_upstream_config("main"),
        vec![
            tool_row("tracker", "find"),
            tool_row("a::b", "find"),
            tool_row("__snippets", "find"),
            tool_row("tracker", ""),
            json!({ "kind": "something new" }),
            json!(7),
            json!({ "kind": "snippet", "name": "parts" }),
            json!({ "kind": "snippet", "name": "../parts" }),
        ],
    );
    assert_eq!(ids(&catalog), ["tracker::find"]);
    assert_eq!(catalog.snippets.keys().collect::<Vec<_>>(), ["parts"]);
    let linked = &catalog.namespaces["tracker"]["find"];
    assert!(is_linked_tool(&linked.tool.tool));
    assert_eq!(linked.path, ["far"]);
}

#[test]
fn a_links_own_exposure_applies_to_what_is_behind_it() {
    let mut config = named_test_upstream_config("main");
    config.expose_tools = Some(vec!["tracker::*".into()]);
    let rows = || {
        vec![
            tool_row("tracker", "find"),
            tool_row("wiki", "find"),
            json!({ "kind": "snippet", "name": "parts" }),
        ]
    };
    let shown = catalog(&config, rows());
    assert_eq!(ids(&shown), ["tracker::find"]);
    // Snippets run through the link's `codemode`, which is not exposed.
    assert!(shown.snippets.is_empty());
    config.expose_tools = Some(vec!["codemode".into()]);
    let shown = catalog(&config, rows());
    assert_eq!(ids(&shown), [""; 0]);
    assert_eq!(shown.snippets.len(), 1);
}

#[test]
fn a_list_over_the_limits_is_an_error_and_not_a_part_of_it() {
    let (mut entries, mut bytes) = (Vec::new(), 0);
    add_page(&mut entries, &mut bytes, vec![json!(1); MAX_LINKED_ENTRIES]).expect("fits");
    let more = add_page(&mut entries, &mut bytes, vec![json!(1)]);
    assert!(matches!(more, Err(FetchError::Bounds)));

    let large = json!("x".repeat(crate::upstream::pool::helpers::max_response_bytes()));
    let more = add_page(&mut Vec::new(), &mut 0, vec![large]);
    assert!(matches!(more, Err(FetchError::Bounds)));
}

#[test]
fn an_ordinary_server_cannot_claim_the_marker() {
    let mut tool = test_tool("find");
    mark_linked(&mut tool);
    let cached = cached_upstream_tool(tool, &Arc::from("plain")).1;
    assert!(!is_linked_tool(&cached.tool));
}

#[test]
fn a_failure_keeps_the_names_and_is_not_waited_for_twice() {
    let lists = LinkedCatalogs::default();
    let key: LinkedKey = ("main".into(), "f".into(), None);
    assert_eq!(lists.currency(&key), (false, false));
    let found = catalog(
        &named_test_upstream_config("main"),
        vec![tool_row("tracker", "find")],
    );
    lists.store(key.clone(), 0, Ok(Fetched::New(found, false)));
    assert_eq!(lists.currency(&key), (true, true));
    lists.store(key.clone(), 0, Err("gone".into()));
    let state = lists.read(&key);
    assert_eq!(state.failure.as_deref(), Some("gone"));
    assert!(state.labby && state.catalog.is_some());
    assert!(lists.currency(&key).1);
    lists.store(key.clone(), 0, Ok(Fetched::Unchanged { partial: false }));
    assert_eq!(lists.read(&key).failure, None);
}

#[test]
fn a_fetch_from_before_a_forget_brings_nothing_back() {
    let lists = LinkedCatalogs::default();
    let key = |subject: &str| -> LinkedKey { ("main".into(), "f".into(), Some(subject.into())) };
    let new = || Ok(Fetched::New(LinkedCatalog::default(), false));
    lists.store(key("ann"), 0, new());
    lists.store(key("bob"), 0, new());
    lists.forget("main", Some("ann"));
    assert!(lists.entries.get(&key("ann")).is_none());
    assert!(lists.entries.get(&key("bob")).is_some());
    lists.store(key("ann"), 0, new());
    assert!(lists.entries.get(&key("ann")).is_none());
}

fn listed(rows: &[&str]) -> LinkedCatalog {
    catalog(
        &named_test_upstream_config("main"),
        rows.iter().map(|row| tool_row(row, "find")).collect(),
    )
}

fn names(lists: &LinkedCatalogs, key: &LinkedKey) -> Vec<String> {
    lists
        .read(key)
        .names
        .map(|names| names.namespaces.iter().cloned().collect())
        .unwrap_or_default()
}

#[test]
fn names_outlive_the_list_and_a_partial_one_drops_none() {
    let lists = LinkedCatalogs::default();
    let key: LinkedKey = ("main".into(), "f".into(), None);
    lists.store(
        key.clone(),
        0,
        Ok(Fetched::New(listed(&["tracker", "wiki"]), false)),
    );
    lists.forget("main", None);
    let state = lists.read(&key);
    assert!(state.catalog.is_none() && state.labby && !state.current);
    assert_eq!(lists.currency(&key), (false, false));
    assert_eq!(names(&lists, &key), ["tracker", "wiki"]);
    let store = |rows: &[&str], partial| {
        let generation = lists.generation.load(Ordering::Acquire);
        lists.store(
            key.clone(),
            generation,
            Ok(Fetched::New(listed(rows), partial)),
        );
    };
    store(&["notes"], true);
    assert_eq!(names(&lists, &key), ["notes", "tracker", "wiki"]);
    store(&["notes"], false);
    assert_eq!(names(&lists, &key), ["notes"]);
}

#[test]
fn an_unchanged_answer_still_says_whether_it_is_partial() {
    let lists = LinkedCatalogs::default();
    let key: LinkedKey = ("main".into(), "f".into(), None);
    lists.store(key.clone(), 0, Ok(Fetched::New(listed(&["tracker"]), true)));
    assert!(lists.read(&key).partial);
    lists.store(key.clone(), 0, Ok(Fetched::Unchanged { partial: false }));
    assert!(!lists.read(&key).partial);
    lists.store(key.clone(), 0, Ok(Fetched::Unchanged { partial: true }));
    assert!(lists.read(&key).partial);
    // Of a list that was dropped meanwhile, "unchanged" is worth nothing.
    lists.entries.get_mut(&key).expect("kept").catalog = None;
    lists.store(key.clone(), 0, Ok(Fetched::Unchanged { partial: false }));
    assert!(!lists.read(&key).current);
}

#[test]
fn an_old_failure_is_waited_for_again() {
    let lists = LinkedCatalogs::default();
    let key: LinkedKey = ("main".into(), "f".into(), None);
    lists.store(
        key.clone(),
        0,
        Ok(Fetched::New(listed(&["tracker"]), false)),
    );
    lists.store(key.clone(), 0, Err("gone".into()));
    assert!(lists.currency(&key).1);
    assert!(!lists.read(&key).current);
    if let Some(long_ago) = Instant::now().checked_sub(FAILURE_HOLD) {
        lists.entries.get_mut(&key).expect("kept").asked_at = long_ago;
        assert!(!lists.currency(&key).1);
    }
}

#[test]
fn the_longest_unused_lists_make_room() {
    let lists = LinkedCatalogs::default();
    let key = |index: usize| -> LinkedKey { ("main".into(), "f".into(), Some(index.to_string())) };
    for index in 0..MAX_LISTS {
        lists.store(key(index), 0, Ok(Fetched::New(listed(&["tracker"]), false)));
        lists.read(&key(0));
    }
    lists.read(&key(0));
    lists.store(
        key(MAX_LISTS),
        0,
        Ok(Fetched::New(listed(&["tracker"]), false)),
    );
    assert_eq!(lists.entries.len(), MAX_LISTS);
    assert!(lists.entries.get(&key(0)).is_some());
    assert!(lists.entries.get(&key(1)).is_none());
}

/// A linked Labby that answers after DELAY, with one tool until it lists TOO_MANY.
#[derive(Clone, Default)]
struct ScriptedLabby {
    delay: Duration,
    too_many: Arc<std::sync::atomic::AtomicBool>,
}

impl rmcp::ServerHandler for ScriptedLabby {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        let mut capabilities = rmcp::model::ServerCapabilities::default();
        let mut extensions = rmcp::model::ExtensionCapabilities::new();
        extensions.insert(LINKED_EXTENSION_KEY.to_owned(), serde_json::Map::new());
        capabilities.extensions = Some(extensions);
        rmcp::model::ServerConfig::new(capabilities)
    }

    async fn on_custom_request(
        &self,
        _request: rmcp::model::CustomRequest,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CustomResult, rmcp::ErrorData> {
        tokio::time::sleep(self.delay).await;
        let (revision, entries) = if self.too_many.load(Ordering::Acquire) {
            ("2", vec![json!(1); MAX_LINKED_ENTRIES + 1])
        } else {
            ("1", vec![tool_row("tracker", "find")])
        };
        Ok(rmcp::model::CustomResult::new(
            json!({ "instance": "far", "revision": revision, "entries": entries }),
        ))
    }
}

#[tokio::test]
async fn the_lookups_of_one_run_wait_for_a_slow_link_once() {
    let slow = ScriptedLabby {
        delay: Duration::from_mins(1),
        ..ScriptedLabby::default()
    };
    let pool = crate::upstream::pool::testsupport::catalog_pool_with_server("main", slow).await;
    let config = named_test_upstream_config("main");
    let wait = Duration::from_secs(1);
    let started = Instant::now();
    for _ in 0..5 {
        let state = pool
            .linked_catalog(&config, None, LinkedLookup::Connected(wait))
            .await;
        assert!(state.pending && state.waiting());
    }
    assert!(started.elapsed() >= wait);
    assert!(started.elapsed() < wait * 3, "{:?}", started.elapsed());
}

#[tokio::test]
async fn a_list_that_grew_too_large_leaves_the_one_before() {
    let labby = ScriptedLabby::default();
    let too_many = Arc::clone(&labby.too_many);
    let pool = crate::upstream::pool::testsupport::catalog_pool_with_server("main", labby).await;
    let config = named_test_upstream_config("main");
    let lookup = LinkedLookup::Connected(Duration::from_secs(10));
    let state = pool.linked_catalog(&config, None, lookup).await;
    assert_eq!(state.failure, None);
    assert_eq!(ids(&state.catalog.expect("a list")), ["tracker::find"]);

    too_many.store(true, Ordering::Release);
    for mut entry in pool.linked.entries.iter_mut() {
        entry.next_fetch = Instant::now();
    }
    // The old list is served while the next one is fetched.
    let mut state = pool.linked_catalog(&config, None, lookup).await;
    for _ in 0..200 {
        if state.failure.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        state = pool.linked_catalog(&config, None, lookup).await;
    }
    let failure = state.failure.expect("a failure");
    assert!(failure.contains("5000 entries"), "{failure}");
    assert_eq!(ids(&state.catalog.expect("still there")), ["tracker::find"]);
}
