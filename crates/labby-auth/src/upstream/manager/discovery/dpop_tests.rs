use super::*;

#[test]
fn metadata_holds_for_its_own_address_and_what_is_below_it() {
    for (resource, upstream, holds) in [
        ("https://a.example", "https://a.example/", true),
        ("https://a.example/", "https://a.example/", true),
        ("https://a.example", "https://a.example/mcp", true),
        ("https://a.example/mcp", "https://a.example/mcp", true),
        ("https://a.example/mcp/", "https://a.example/mcp", true),
        ("https://a.example/other", "https://a.example/mcp", false),
        ("https://a.example/mc", "https://a.example/mcp", false),
        ("https://a.example/mcp/x", "https://a.example/mcp", false),
        ("https://b.example", "https://a.example/mcp", false),
        ("http://a.example", "https://a.example/mcp", false),
        ("no address", "https://a.example/mcp", false),
    ] {
        let upstream = url::Url::parse(upstream).unwrap();
        assert_eq!(covers(resource, &upstream), holds, "{resource} {upstream}");
    }
}
