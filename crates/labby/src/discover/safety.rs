//! Which addresses from a public list are not shown.
//!
//! Anyone can publish to the MCP Registry, and some entries try to send a
//! gateway back into its own network. These checks look only at how an address
//! is written. Before one is added, its name is resolved and checked again.

use labby_primitives::ssrf::{check_host_not_private, check_ip_not_private};

/// Services that answer with whatever private address the name spells.
const POINTS_BACK: [&str; 6] = [
    "rbndr.us",
    "nip.io",
    "sslip.io",
    "xip.io",
    "localtest.me",
    "lvh.me",
];
/// Tunnels whose addresses change or end without notice.
const TEMPORARY: [&str; 8] = [
    "trycloudflare.com",
    "ngrok.io",
    "ngrok.app",
    "ngrok-free.app",
    "ngrok-free.dev",
    "loca.lt",
    "serveo.net",
    "localhost.run",
];

fn is_under(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

fn is_private(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    let ip = host
        .parse()
        .is_ok_and(|ip| check_ip_not_private(ip, "host").is_err());
    ip || check_host_not_private(host).is_err()
}

/// Why `url` is not shown, if it is not. What a person fills in themself counts
/// as harmless here: an address at home is theirs to give.
pub(crate) fn refusal(url: &str) -> Option<&'static str> {
    let mut filled = String::new();
    let mut rest = url;
    while let Some((before, after)) = rest.split_once("${") {
        let (_, next) = after.split_once('}').unwrap_or(("", ""));
        filled.push_str(before);
        filled.push('x');
        rest = next;
    }
    filled.push_str(rest);
    let Ok(parsed) = url::Url::parse(&filled) else {
        return Some("Its address is not valid.");
    };
    if parsed.scheme() != "https" {
        return Some("Its address is not encrypted.");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Some("Its address has a login in it.");
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    if POINTS_BACK.iter().any(|domain| is_under(host, domain)) {
        return Some("Its name can point back into your own network.");
    }
    if is_private(host) {
        return Some("Its address is in a private network.");
    }
    if TEMPORARY.iter().any(|domain| is_under(host, domain)) {
        return Some("Its address is temporary and can change hands.");
    }
    let sends_back = parsed.query_pairs().any(|(_, value)| {
        url::Url::parse(&value).is_ok_and(|inner| {
            let inner = inner.host_str().unwrap_or_default().to_ascii_lowercase();
            !inner.is_empty()
                && (is_private(&inner) || POINTS_BACK.iter().any(|known| is_under(&inner, known)))
        })
    });
    sends_back.then_some("It sends Labby on to an address in your own network.")
}
