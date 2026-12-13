use std::collections::HashMap;

use labby_runtime::gateway_config::ProtectedMcpRouteConfig;

#[derive(Debug, Clone, Default)]
pub struct ProtectedRouteIndex {
    routes: HashMap<String, Vec<ProtectedMcpRouteConfig>>,
}

impl ProtectedRouteIndex {
    #[must_use]
    pub fn from_routes(routes: &[ProtectedMcpRouteConfig]) -> Self {
        let mut index = Self::default();
        for route in routes.iter().filter(|route| route.enabled) {
            let host = normalize_route_host(&route.public_host)
                .unwrap_or_else(|| route.public_host.to_ascii_lowercase());
            index.routes.entry(host).or_default().push(route.clone());
        }
        for routes in index.routes.values_mut() {
            routes.sort_by_key(|right| std::cmp::Reverse(right.public_path.len()));
        }
        index
    }

    /// Resolve a request by `Host` and path. A route with a port matches only
    /// requests for that port; a route without one (HTTPS default) matches
    /// its host on any port, as before ports were allowed.
    #[must_use]
    pub fn resolve(&self, host: &str, path: &str) -> Option<ProtectedMcpRouteConfig> {
        let path = normalize_request_path(path);
        self.candidate_routes(host)?.find_map(|routes| {
            routes
                .iter()
                .find(|route| path_matches_prefix(&path, &route.public_path))
                .cloned()
        })
    }

    fn candidate_routes<'a>(
        &'a self,
        host: &str,
    ) -> Option<impl Iterator<Item = &'a Vec<ProtectedMcpRouteConfig>>> {
        let (with_port, bare) = request_host_keys(host)?;
        let exact = self.routes.get(&with_port);
        let fallback = (bare != with_port)
            .then(|| self.routes.get(&bare))
            .flatten();
        Some(exact.into_iter().chain(fallback))
    }

    #[must_use]
    pub fn resolve_exact_metadata_path(
        &self,
        host: &str,
        metadata_path: &str,
    ) -> Option<ProtectedMcpRouteConfig> {
        const PREFIX: &str = "/.well-known/oauth-protected-resource";
        let suffix = metadata_path.strip_prefix(PREFIX)?;
        let public_path = if suffix.is_empty() { "/mcp" } else { suffix };
        self.candidate_routes(host)?.find_map(|routes| {
            routes
                .iter()
                .find(|route| route.public_path == public_path)
                .cloned()
        })
    }
}

/// Index key for a configured route: lowercase host plus any non-443 port.
fn normalize_route_host(raw: &str) -> Option<String> {
    labby_runtime::gateway_config::normalize_public_host_port(raw)
}

/// Keys for a request's `Host` (or first `X-Forwarded-Host`) value: the host
/// with its port, and the host alone.
fn request_host_keys(raw: &str) -> Option<(String, String)> {
    let first = raw.split(',').next().unwrap_or(raw);
    let with_port = labby_runtime::gateway_config::normalize_public_host_port(first)?;
    let bare = match with_port.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host.to_string(),
        _ => with_port.clone(),
    };
    Some((with_port, bare))
}

pub(crate) fn canonical_route_resource(route: &ProtectedMcpRouteConfig) -> Option<String> {
    Some(format!(
        "https://{}{}",
        normalize_route_host(&route.public_host)?,
        normalize_request_path(&route.public_path)
    ))
}

fn normalize_request_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path).trim();
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    let prefix = prefix.trim_end_matches('/');
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(name: &str, host: &str, path: &str) -> ProtectedMcpRouteConfig {
        ProtectedMcpRouteConfig {
            name: name.to_string(),
            enabled: true,
            public_host: host.to_string(),
            public_path: path.to_string(),
            upstream: None,
            backend_url: "http://100.64.0.10:3100".to_string(),
            backend_mcp_path: "/mcp".to_string(),
            scopes: vec!["mcp:read".to_string(), "mcp:write".to_string()],
            health_path: None,
            target: None,
        }
    }

    #[test]
    fn route_with_port_matches_only_that_port() {
        let index = ProtectedRouteIndex::from_routes(&[
            route("vml", "Mac.Example.ts.net:5300", "/vml"),
            route("default", "mac.example.ts.net", "/other"),
        ]);

        assert_eq!(
            index
                .resolve("mac.example.ts.net:5300", "/vml/mcp")
                .expect("port route")
                .name,
            "vml"
        );
        assert!(index.resolve("mac.example.ts.net", "/vml").is_none());
        assert!(index.resolve("mac.example.ts.net:8443", "/vml").is_none());
        assert_eq!(
            index
                .resolve("mac.example.ts.net:5300", "/other")
                .expect("portless route still matches any port")
                .name,
            "default"
        );
        assert_eq!(
            index
                .resolve_exact_metadata_path(
                    "mac.example.ts.net:5300",
                    "/.well-known/oauth-protected-resource/vml"
                )
                .expect("metadata")
                .name,
            "vml"
        );
        assert_eq!(
            canonical_route_resource(&route("vml", "MAC.example.ts.net:5300", "/vml")).as_deref(),
            Some("https://mac.example.ts.net:5300/vml")
        );
        assert_eq!(
            canonical_route_resource(&route("vml", "mac.example.ts.net:443", "/vml")).as_deref(),
            Some("https://mac.example.ts.net/vml")
        );
    }

    #[test]
    fn resolves_by_host_and_longest_path_prefix() {
        let index = ProtectedRouteIndex::from_routes(&[
            route("mcp", "mcp.example.com", "/mcp"),
            route("openapi", "mcp.example.com", "/mcp/openapi/foo"),
            route("other-host", "other.example.com", "/mcp/openapi/foo"),
        ]);

        assert_eq!(
            index
                .resolve("mcp.example.com", "/mcp/openapi/foo")
                .expect("exact nested")
                .name,
            "openapi"
        );
        assert_eq!(
            index
                .resolve("mcp.example.com", "/mcp/openapi/foo/sse")
                .expect("nested prefix")
                .name,
            "openapi"
        );
        assert_eq!(
            index
                .resolve("mcp.example.com", "/mcp/other")
                .expect("root prefix")
                .name,
            "mcp"
        );
        assert_eq!(
            index
                .resolve("other.example.com", "/mcp/openapi/foo")
                .expect("host scoped")
                .name,
            "other-host"
        );
        assert!(index.resolve("mcp.example.com", "/mcproxy").is_none());
    }
}
