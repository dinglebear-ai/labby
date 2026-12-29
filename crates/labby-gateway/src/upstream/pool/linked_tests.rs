use super::fetch::{build_catalog, mark_linked};
use super::*;
use crate::upstream::pool::helpers::cached_upstream_tool;
use crate::upstream::pool::testsupport::{named_test_upstream_config, test_tool};
use serde_json::json;

fn tool_row(namespace: &str, name: &str) -> serde_json::Value {
    json!({ "kind": "tool", "namespace": namespace, "tool": test_tool(name) })
}

fn catalog(config: &UpstreamConfig, entries: Vec<serde_json::Value>) -> LinkedCatalog {
    build_catalog(config, "far".into(), "1".into(), false, 0, entries)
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
    lists.store(key.clone(), 0, Ok(Fetched::New(found)));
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
    let new = || Ok(Fetched::New(LinkedCatalog::default()));
    lists.store(key("ann"), 0, new());
    lists.store(key("bob"), 0, new());
    lists.forget("main", Some("ann"));
    assert!(lists.entries.get(&key("ann")).is_none());
    assert!(lists.entries.get(&key("bob")).is_some());
    lists.store(key("ann"), 0, new());
    assert!(lists.entries.get(&key("ann")).is_none());
}
