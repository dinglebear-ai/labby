use super::*;

#[test]
fn widgets_and_layouts_are_native() {
    for uri in [
        "ui://app/w",
        "UI://app/w",
        "a2ui://app/card",
        "A2UI://app/card",
    ] {
        assert!(is_native_ui_uri(uri), "{uri}");
        assert_eq!(authority(uri), Some("app"), "{uri}");
    }
    for uri in [
        "",
        "ui:/x",
        "xui://app",
        "b2ui://app",
        "file:///ui://x",
        "lab://upstream/a/a2ui://b",
    ] {
        assert!(!is_native_ui_uri(uri), "{uri}");
    }
    assert_eq!(authority("a2ui://?x"), None);
}

#[test]
fn labby_hosts_are_reserved_for_layouts_too() {
    for uri in [
        "a2ui://lab/x",
        "A2UI://Lab:1/x",
        "a2ui://me@labby",
        "a2ui://lab?x",
    ] {
        assert!(is_reserved_labby_ui_uri(uri), "{uri}");
        assert!(read_refusal("up", uri, true).is_some(), "{uri}");
    }
    assert!(!is_reserved_labby_ui_uri("a2ui://lab.vendor/x"));
}

#[test]
fn an_untrusted_layout_is_refused() {
    assert!(read_refusal("up", "a2ui://up/card", false).is_some());
    assert!(read_refusal("up", "a2ui://up/card", true).is_none());
}
