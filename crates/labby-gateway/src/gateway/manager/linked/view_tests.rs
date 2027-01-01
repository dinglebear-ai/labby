use super::*;
use crate::upstream::pool::linked::{LinkedNames, LinkedSnippet};
use crate::upstream::pool::testsupport::{named_test_upstream_config, test_tool};
use serde_json::json;

const ROW: usize = 100;

fn state(namespaces: &[&str], snippets: &[&str]) -> LinkedState {
    let link: Arc<str> = Arc::from("link");
    let tool = |namespace: &str| LinkedTool {
        tool: crate::upstream::pool::cached_upstream_tool(
            test_tool(&format!("{namespace}::find")),
            &link,
        )
        .1,
        path: Vec::new(),
        bytes: ROW,
    };
    let snippet = LinkedSnippet {
        bytes: ROW,
        description: None,
        tags: Vec::new(),
        inputs: BTreeMap::new(),
        path: Vec::new(),
    };
    LinkedState {
        catalog: Some(Arc::new(LinkedCatalog {
            namespaces: namespaces
                .iter()
                .map(|name| ((*name).into(), [("find".into(), tool(name))].into()))
                .collect(),
            snippets: snippets
                .iter()
                .map(|name| ((*name).into(), snippet.clone()))
                .collect(),
            ..LinkedCatalog::default()
        })),
        names: Some(Arc::new(LinkedNames {
            namespaces: namespaces.iter().map(|name| (*name).into()).collect(),
            snippets: snippets.iter().map(|name| (*name).into()).collect(),
        })),
        connected: true,
        labby: true,
        ..LinkedState::default()
    }
}

/// A link that lost its list with its connection.
fn away(state: LinkedState) -> LinkedState {
    LinkedState {
        catalog: None,
        connected: false,
        ..state
    }
}

fn view(states: Vec<(&str, LinkedState)>) -> LinkedView {
    let configured = states
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect::<Vec<_>>();
    let states = states
        .into_iter()
        .map(|(name, state)| (named_test_upstream_config(name), state))
        .collect();
    LinkedView::new(&configured, states, None)
}

fn link_of(view: &LinkedView, name: &str) -> Option<String> {
    view.find(name)
        .expect("one spelling")
        .map(|namespace| namespace.link.clone())
}

fn snippet_links(view: &LinkedView, name: &str) -> Vec<String> {
    view.snippet(name)
        .into_iter()
        .map(|target| target.link)
        .collect()
}

#[test]
fn a_qualified_name_reaches_its_link_whatever_others_list() {
    for other in ["alpha", "zeta"] {
        let view = view(vec![
            ("main", state(&["tracker"], &["parts"])),
            (other, state(&["main.tracker"], &["main.parts"])),
        ]);
        assert_eq!(link_of(&view, "main.tracker").as_deref(), Some("main"));
        assert_eq!(link_of(&view, "tracker").as_deref(), Some("main"));
        let own = format!("{other}.main.tracker");
        assert_eq!(link_of(&view, &own).as_deref(), Some(other));
        assert_eq!(snippet_links(&view, "main.parts"), ["main"]);
        assert_eq!(
            snippet_links(&view, &format!("{other}.main.parts")),
            [other]
        );
        let shown = view.snippet_names(&BTreeSet::new());
        assert!(
            shown
                .iter()
                .any(|(name, link, _)| *name == format!("{other}.main.parts") && *link == other),
            "{shown:?}"
        );
    }
}

#[test]
fn a_link_that_is_away_keeps_its_names() {
    let view = view(vec![
        ("east", away(state(&["tracker"], &["parts"]))),
        ("west", state(&["tracker"], &["parts"])),
    ]);
    assert_eq!(link_of(&view, "tracker"), None);
    assert_eq!(link_of(&view, "east.tracker").as_deref(), Some("east"));
    assert_eq!(link_of(&view, "west.tracker").as_deref(), Some("west"));
    assert_eq!(snippet_links(&view, "parts"), ["east", "west"]);
    // It has nothing to show, and nothing is on its way.
    assert_eq!(
        view.discovery_tools(&BTreeSet::new(), &mut view.room())
            .len(),
        1
    );
    assert!(!view.incomplete());
}

#[test]
fn a_bare_name_waits_for_every_first_list() {
    let first = LinkedState {
        connected: true,
        labby: true,
        pending: true,
        ..LinkedState::default()
    };
    let known = || ("east", state(&["tracker"], &["parts"]));
    let waiting = view(vec![known(), ("west", first.clone())]);
    assert_eq!(link_of(&waiting, "tracker"), None);
    assert_eq!(link_of(&waiting, "east.tracker").as_deref(), Some("east"));
    assert_eq!(snippet_links(&waiting, "parts"), [""; 0]);
    assert_eq!(snippet_links(&waiting, "east.parts"), ["east"]);
    // One that cannot list anything does not hold the others up for good.
    let failed = LinkedState {
        failure: Some("broken".into()),
        ..first
    };
    let settled = view(vec![known(), ("west", failed)]);
    assert_eq!(link_of(&settled, "tracker").as_deref(), Some("east"));
}

#[test]
fn only_a_link_that_lists_what_is_behind_it_hides_its_own_tools() {
    let mut plain = state(&[], &[]);
    plain.catalog = Some(Arc::new(LinkedCatalog::not_listed()));
    let view = view(vec![("on", state(&["tracker"], &[])), ("off", plain)]);
    assert!(view.leaves_out("on", "gateway"));
    assert!(!view.leaves_out("off", "find"));
    assert!(view.leaves_out("off", "codemode"));
    assert!(!view.leaves_out("tracker", "codemode"));
}

#[test]
fn a_very_large_link_only_costs_itself() {
    let view = view(vec![
        ("large", state(&["a", "b", "c"], &["parts"])),
        ("small", state(&["d"], &["steps"])),
    ]);
    let shown = BTreeSet::new();
    let mut room = view.room_in(4 * ROW);
    let names = view
        .discovery_tools(&shown, &mut room)
        .iter()
        .map(|row| row.upstream_name.to_string())
        .collect::<Vec<_>>();
    assert_eq!(names, ["a", "b", "d"]);
    let snippets = view.discovery_snippets(&shown, &BTreeSet::new(), &mut room);
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0].name, "steps");
}

#[test]
fn prompts_and_resources_two_links_away_get_the_name_of_their_server() {
    let mut near = state(&["tracker"], &[]);
    Arc::make_mut(near.catalog.as_mut().expect("a list"))
        .addresses
        .insert("tracker".into(), vec!["deep".into(), "tracker".into()]);
    let view = view(vec![("main", near)]);
    let entry = |kind, id: &str| CatalogDescriptor::metadata(kind, "main", id, "x", "x", vec![]);
    let mut entries = [
        entry(
            CodeModeCatalogKind::Resource,
            "resource::main::lab://upstream/deep/lab://upstream/tracker/note://x",
        ),
        entry(
            CodeModeCatalogKind::Prompt,
            "prompt::main::deep/tracker/ask",
        ),
        entry(CodeModeCatalogKind::Prompt, "prompt::main::tracker/ask"),
    ];
    view.name_metadata(&mut entries);
    assert_eq!(
        json!(entries.iter().map(|entry| &entry.id).collect::<Vec<_>>()),
        json!([
            "resource::tracker::note://x",
            "prompt::tracker::ask",
            "prompt::main::tracker/ask"
        ])
    );
}

#[test]
fn every_tool_that_runs_code_can_reach_what_a_link_hides() {
    for (exposed, gap) in [
        ("codemode", true),
        ("codemode_ui", true),
        ("snippets", true),
        ("labby::*", true),
        ("github::*", false),
    ] {
        let mut link = state(&["github"], &[]);
        link.catalog = Some(Arc::new(LinkedCatalog {
            hidden: vec![test_tool("mail::send")],
            instance: "far".into(),
            ..LinkedCatalog::default()
        }));
        let mut view = view(vec![("main", link)]);
        let (upstream, _) = view.links.get_mut("main").expect("link");
        upstream.expose_tools = Some(vec![exposed.into()]);
        assert_eq!(!view.gaps().is_empty(), gap, "{exposed}");
    }
}
