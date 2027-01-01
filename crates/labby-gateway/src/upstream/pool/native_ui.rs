//! UI resource URIs that keep their own name through the gateway.
//!
//! An MCP Apps widget (`ui://`) and an A2UI layout (`a2ui://`) are read by the
//! host under the exact URI that a tool's `_meta` or a tool result names, so
//! Labby never rewrites them to `lab://upstream/…`. It finds the upstream that
//! owns one instead, and applies one trust rule to both (`proxy_apps`).

use super::capability_call::CapabilityCallError;

const SCHEMES: &[&str] = &["ui://", "a2ui://"];

/// Hosts of native UI URIs that only Labby may serve.
const RESERVED_LABBY_UI_HOSTS: &[&str] = &["lab", "labby"];

fn after_scheme(uri: &str) -> Option<&str> {
    SCHEMES.iter().find_map(|scheme| {
        uri.get(..scheme.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(scheme))
            .and_then(|_| uri.get(scheme.len()..))
    })
}

/// Whether `uri` is an MCP Apps widget (`ui://`) or an A2UI layout (`a2ui://`).
#[must_use]
pub fn is_native_ui_uri(uri: &str) -> bool {
    after_scheme(uri).is_some()
}

/// The authority of a native UI URI. Fallback ownership evidence: an upstream
/// whose name equals it may serve a URI that no catalog lists.
pub(super) fn authority(uri: &str) -> Option<&str> {
    after_scheme(uri)?
        .split(['/', '?', '#'])
        .next()
        .filter(|authority| !authority.is_empty())
}

/// Whether a native UI URI names a host reserved for Labby.
///
/// The authority is normalized (case, userinfo, port) so lookalike spellings
/// such as `UI://Lab:1/x`, `ui://x@lab/x`, or `a2ui://lab?x` cannot pass as an
/// upstream URI while presenting as Labby's.
#[must_use]
pub fn is_reserved_labby_ui_uri(uri: &str) -> bool {
    let Some(authority) = authority(uri) else {
        return false;
    };
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    RESERVED_LABBY_UI_HOSTS
        .iter()
        .any(|reserved| host.eq_ignore_ascii_case(reserved))
}

/// Refuse a native UI read unless the upstream's UI is trusted (`proxy_apps`)
/// and the host is not reserved for Labby.
///
/// Every read path applies this to the bare upstream URI: the native reverse
/// lookup, `lab://upstream/<name>/ui://…`, the OAuth subject path, and relays.
/// Other resources pass through untouched.
pub(super) fn read_refusal(
    upstream: &str,
    uri: &str,
    proxy_apps: bool,
) -> Option<CapabilityCallError> {
    if !is_native_ui_uri(uri) {
        return None;
    }
    if is_reserved_labby_ui_uri(uri) {
        return Some(CapabilityCallError::NotExposed {
            message: format!("the host of `{uri}` is reserved for Labby"),
        });
    }
    (!proxy_apps).then(|| CapabilityCallError::NotExposed {
        message: format!(
            "UI resources from upstream `{upstream}` are not trusted (`proxy_apps = false`)"
        ),
    })
}

#[cfg(test)]
#[path = "native_ui_tests.rs"]
mod tests;
