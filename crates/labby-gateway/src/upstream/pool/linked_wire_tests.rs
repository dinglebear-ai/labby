#![allow(clippy::disallowed_methods)] // fixtures construct upstream Tool values directly
use super::*;

#[test]
fn a_tool_entry_round_trips_with_its_descriptor() {
    let schema = json!({"type": "object", "properties": {"q": {"type": "string"}}});
    let mut tool = Tool::new(
        "find",
        "Find things",
        std::sync::Arc::new(schema.as_object().unwrap().clone()),
    );
    tool.meta = Some(MetaObject(serde_json::Map::from_iter([(
        "ui".to_owned(),
        json!({"resourceUri": "ui://tracker/board.html"}),
    )])));
    let entry = LinkedEntry::Tool {
        namespace: "tracker".into(),
        tool,
        address: vec!["deep".into(), "tracker".into()],
        path: vec!["b".into()],
    };
    let value = serde_json::to_value(&entry).unwrap();
    assert_eq!(value["kind"], "tool");
    assert_eq!(value["tool"]["name"], "find");
    let back: LinkedEntry = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), value);
}

#[test]
fn the_marker_is_read_bumped_and_removed() {
    let mut meta = None;
    assert_eq!(marked_hops(meta.as_ref()), None);
    mark(&mut meta, 3, false);
    assert_eq!(marked_hops(meta.as_ref()), Some(3));
    assert!(!marked_read_only(meta.as_ref()));
    mark(&mut meta, 4, true);
    assert_eq!(marked_hops(meta.as_ref()), Some(4));
    assert!(marked_read_only(meta.as_ref()));
    clear_mark(&mut meta);
    assert_eq!(marked_hops(meta.as_ref()), None);
}

#[test]
fn names_that_would_break_an_id_are_refused() {
    for name in [
        "",
        " a",
        "a::b",
        "a\nb",
        &"x".repeat(MAX_LINKED_NAME_BYTES + 1),
    ] {
        assert!(!usable_name(name), "{name:?}");
    }
    for name in ["tracker", "main.tracker", "forge.safe", "a:b", "ünï"] {
        assert!(usable_name(name), "{name:?}");
    }
}

#[test]
fn a_row_does_not_go_back_or_too_far_and_agents_do_not_see_its_path() {
    let near = ["near".to_owned()];
    let mut meta = None;
    assert!(pass_on(&mut meta, &near));
    set_behind(&mut meta, "far");
    set_behind(&mut meta, "middle");
    assert!(pass_on(&mut meta, &near));
    assert!(!pass_on(&mut meta, &["far".to_owned()]));
    assert!(pass_on(&mut meta, &[]));
    assert_eq!(meta, None);
    for hop in 0..MAX_LINK_HOPS {
        assert!(pass_on(&mut meta, &near));
        set_behind(&mut meta, &hop.to_string());
    }
    assert!(!pass_on(&mut meta, &near));
}
