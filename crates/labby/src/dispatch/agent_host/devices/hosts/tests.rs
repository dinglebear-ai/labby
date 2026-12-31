use super::*;

#[test]
fn a_route_is_where_ssh_goes() {
    let said = |lines: &[&str]| {
        let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
        Route::parse(&lines)
    };
    let direct = said(&["user me", "hostname 10.0.0.5", "port 22"]);
    assert_eq!((direct.host.as_str(), direct.jumps), ("10.0.0.5", false));
    assert!(said(&["hostname a", "proxyjump gate"]).jumps);
    assert!(!said(&["hostname a", "proxyjump none", "proxycommand none"]).jumps);
}

#[test]
fn a_name_is_compared_without_its_domain_or_user() {
    for (host, name) in [
        ("Dev.example.com", "dev"),
        ("me@dev", "dev"),
        ("10.0.0.5", "10.0.0.5"),
        ("me@fd00::1", "fd00::1"),
    ] {
        assert_eq!(short(host), name);
    }
}

#[test]
fn only_a_link_with_a_port_says_which_machine_it_is() {
    let at = |url: &str| {
        let link = Linked {
            url: Some(url.to_string()),
            ..Linked::default()
        };
        link.direct()
    };
    assert_eq!(
        at("http://10.0.0.5:8765/mcp"),
        Some(("10.0.0.5".into(), 8765))
    );
    // It can be a proxy on another machine.
    assert_eq!(at("https://labby.example.com/mcp"), None);
}

#[test]
fn an_address_of_this_machine_is_its_own() {
    assert!(is_own(&"127.0.0.1".parse().unwrap()));
    // Set aside for documentation, so nobody has it.
    assert!(!is_own(&"203.0.113.1".parse().unwrap()));
}
