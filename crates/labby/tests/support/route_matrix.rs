use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(crate) struct RouteDescriptor {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) handler_group: String,
    pub(crate) handler_identity: String,
    pub(crate) feature: Option<String>,
    pub(crate) runtime_condition: Option<String>,
    pub(crate) auth_required: bool,
    pub(crate) bearer_only: bool,
    pub(crate) bootstrap_proof: bool,
    pub(crate) session_cookie_allowed: bool,
    pub(crate) csrf_required: bool,
    pub(crate) host_validation: bool,
    pub(crate) master_only: bool,
    pub(crate) cache_posture: String,
    pub(crate) failure_disclosure: String,
    pub(crate) side_effects: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum RequestClass {
    Public,
    Bearer,
    MessageBridgeProof,
    BrowserSession,
    BootstrapProof,
    OAuthProtocol,
    RelayAdmin,
    HostValidated,
    Development,
    StaticAsset,
    Mcp,
    RelayKey,
    ServiceDispatch,
}

#[derive(Clone, Debug)]
pub(crate) struct RouteCase {
    pub(crate) descriptor: RouteDescriptor,
    pub(crate) path: String,
    pub(crate) class: RequestClass,
    pub(crate) body: Option<&'static str>,
}

impl RouteCase {
    pub(crate) fn key(&self) -> String {
        format!("{} {}", self.descriptor.method, self.descriptor.path)
    }

    pub(crate) fn permits_runtime_absence(&self) -> bool {
        self.descriptor.runtime_condition.is_some()
            || self
                .descriptor
                .feature
                .as_deref()
                .is_some_and(|feature| !feature_is_compiled(feature))
    }

    pub(crate) fn is_compiled(&self) -> bool {
        self.descriptor
            .feature
            .as_deref()
            .is_none_or(feature_is_compiled)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SecurityInvariant {
    pub(crate) name: &'static str,
    pub(crate) class: RequestClass,
}

pub(crate) const SECURITY_INVARIANTS: &[SecurityInvariant] = &[
    SecurityInvariant {
        name: "public",
        class: RequestClass::Public,
    },
    SecurityInvariant {
        name: "bearer",
        class: RequestClass::Bearer,
    },
    SecurityInvariant {
        name: "message-bridge-proof",
        class: RequestClass::MessageBridgeProof,
    },
    SecurityInvariant {
        name: "browser-session",
        class: RequestClass::BrowserSession,
    },
    SecurityInvariant {
        name: "bootstrap-proof",
        class: RequestClass::BootstrapProof,
    },
    SecurityInvariant {
        name: "relay-admin",
        class: RequestClass::RelayAdmin,
    },
    SecurityInvariant {
        name: "mcp",
        class: RequestClass::Mcp,
    },
    SecurityInvariant {
        name: "relay-key",
        class: RequestClass::RelayKey,
    },
    SecurityInvariant {
        name: "oauth-protocol",
        class: RequestClass::OAuthProtocol,
    },
    SecurityInvariant {
        name: "host-validated",
        class: RequestClass::HostValidated,
    },
    SecurityInvariant {
        name: "development",
        class: RequestClass::Development,
    },
    SecurityInvariant {
        name: "static-asset",
        class: RequestClass::StaticAsset,
    },
    SecurityInvariant {
        name: "service-dispatch",
        class: RequestClass::ServiceDispatch,
    },
];

// Reviewed union: the access service route, owner-link consume, native CLI
// metadata, and the handler-authenticated
// POST /auth/bearer-session exchange, and the admin-only GET /v1/notifications
// inbox route and POST /v1/notifications/agent publication, the caller-authenticated
// GET /v1/stash/folders listing and GET /v1/stash/changes stream, the GET and
// POST /v1/stash/approvals/{id} that only a signed-in browser may answer, and
// local setup handoff minting plus one-shot redemption and the opt-in
// local messaging bridge proof plus the provider-selected Linear OAuth callback
// and the GET /login callback of the OIDC provider, plus the opt-in verified
// team MCP OAuth callback GET /auth/mcp-team/callback,
// and the admin-only POST /v1/skill_sources dispatch for git skill sources,
// and the admin-only POST /v1/discover dispatch for Discover,
// and the POST /v1/a2ui dispatch for A2UI,
// and the admin-only POST /v1/oauth_relay dispatch for OAuth relay machines,
// and the caller-authenticated POST /v1/memory dispatch for the caller's own facts,
// and the admin-only GET /v1/agent-host AHP WebSocket upgrade, its relay to a
// linked Labby or a device (GET /v1/agent-host/peers/{name}), its
// POST account-action dispatch, here and on a device
// (POST /v1/agent-host/peers/{name}), and /agent-relay for the owner's other
// machines: POST join takes a one-time code, and POST call and GET connect,
// tunnel and hosts/{name} take only the machine's own key,
// and the public POST /webhooks/{address} for signed events,
// and the one-time GET and PUT /stash-links/{token},
// and public Stash links: GET and POST /s/{slug}, and the visitor's sign-in at
// GET /s/{slug}/sign-in and GET /s/{slug}/signed-in,
// and the signed-in GET /auth/upstream/sign-in/{id} that opens an upstream's
// sign-in for a run that waits for it.
pub(crate) const PINNED_ROUTE_COUNT: usize = 141;
pub(crate) const PINNED_METHOD_PATH_SHA256: &str =
    "8085b4fa84be8e9685d7b9e3bfa9a147cac9e3afaf73ea49b75fcc12439c7890";

const MESSAGE_BRIDGE_PROOF: &str = "/v1/notifications/agent/message-bridge-proof";

impl SecurityInvariant {
    pub(crate) fn validate_descriptor(&self, route: &RouteDescriptor) -> Result<(), String> {
        let mutation = matches!(route.method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE");
        let expected = match self.class {
            RequestClass::Public | RequestClass::StaticAsset => {
                (false, false, false, false, false, false)
            }
            RequestClass::Bearer => (true, false, false, false, false, false),
            RequestClass::MessageBridgeProof => (true, true, false, false, false, false),
            RequestClass::BrowserSession => {
                let host = matches!(route.handler_group.as_str(), "doctor" | "setup")
                    || route.path == "/auth/local-session";
                (true, false, false, true, mutation, host)
            }
            RequestClass::BootstrapProof => (true, false, true, false, false, true),
            RequestClass::OAuthProtocol => {
                let protected = route.auth_required;
                (
                    protected,
                    false,
                    false,
                    protected,
                    protected && mutation,
                    false,
                )
            }
            RequestClass::RelayAdmin => (true, false, false, true, mutation, false),
            RequestClass::HostValidated => (true, true, false, false, false, true),
            RequestClass::Development => (true, false, false, true, false, false),
            RequestClass::Mcp | RequestClass::RelayKey => (true, true, false, false, false, false),
            RequestClass::ServiceDispatch => (true, false, false, true, false, false),
        };
        let actual = (
            route.auth_required,
            route.bearer_only,
            route.bootstrap_proof,
            route.session_cookie_allowed,
            route.csrf_required,
            route.host_validation,
        );
        if actual != expected {
            return Err(format!(
                "{} security axes mismatch for {} {}: expected {expected:?}, got {actual:?}",
                self.name, route.method, route.path
            ));
        }
        if self.class == RequestClass::MessageBridgeProof
            && (route.cache_posture != "private, no-store"
                || route.failure_disclosure != "uniform non-enumerating denial"
                || route.runtime_condition.is_none())
        {
            return Err(
                "the opt-in bridge proof requires private, non-enumerating responses".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn validate_invalid_outcome(
        &self,
        route: &RouteDescriptor,
        status: reqwest::StatusCode,
    ) -> Result<(), String> {
        // OAuth session discovery and idempotent logout deliberately expose an
        // anonymous protocol result even though a valid session enriches it.
        if self.class == RequestClass::OAuthProtocol {
            return if status.is_server_error() {
                Err(format!(
                    "{} {} returned protocol server failure {status}",
                    route.method, route.path
                ))
            } else {
                Ok(())
            };
        }
        if route.auth_required
            && !matches!(
                status,
                reqwest::StatusCode::UNAUTHORIZED
                    | reqwest::StatusCode::FORBIDDEN
                    | reqwest::StatusCode::NOT_FOUND
            )
        {
            return Err(format!(
                "{} {} accepted invalid credentials with {status}",
                route.method, route.path
            ));
        }
        Ok(())
    }
}

pub(crate) fn invariant_for(class: RequestClass) -> &'static SecurityInvariant {
    SECURITY_INVARIANTS
        .iter()
        .find(|invariant| invariant.class == class)
        .expect("every request class has a security invariant")
}

pub(crate) fn route_cases() -> Result<Vec<RouteCase>, String> {
    let descriptors: Vec<RouteDescriptor> =
        serde_json::from_str(include_str!("../../../../docs/generated/api-routes.json"))
            .map_err(|error| format!("parse generated route inventory: {error}"))?;
    let mut seen = BTreeSet::new();
    let mut cases = Vec::with_capacity(descriptors.len());
    for descriptor in descriptors {
        let key = format!("{} {}", descriptor.method, descriptor.path);
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate route recipe: {key}"));
        }
        cases.push(RouteCase {
            path: sample_path(&descriptor.path)?,
            class: classify(&descriptor),
            body: request_body(&descriptor),
            descriptor,
        });
    }
    Ok(cases)
}

fn classify(route: &RouteDescriptor) -> RequestClass {
    if route.method == "POST" && route.path == MESSAGE_BRIDGE_PROOF {
        RequestClass::MessageBridgeProof
    } else if route.bootstrap_proof {
        RequestClass::BootstrapProof
    } else if route.handler_group == "mcp" || route.handler_group == "protected_mcp" {
        RequestClass::Mcp
    } else if route.path.starts_with("/agent-relay/") && route.auth_required {
        RequestClass::RelayKey
    } else if route.handler_group == "oauth_relay" && route.auth_required {
        RequestClass::RelayAdmin
    } else if route.path == "/auth/setup-handoff/start" {
        // This local bearer capability mint is not a browser OAuth protocol route.
        RequestClass::HostValidated
    } else if route.handler_group == "oauth" {
        RequestClass::OAuthProtocol
    } else if route.handler_group == "dev" {
        RequestClass::Development
    } else if route.handler_group == "apps" && route.path.contains("assets") {
        RequestClass::StaticAsset
    } else if route.handler_group == "services" {
        RequestClass::ServiceDispatch
    } else if route.session_cookie_allowed {
        RequestClass::BrowserSession
    } else if route.host_validation {
        RequestClass::HostValidated
    } else if route.auth_required {
        RequestClass::Bearer
    } else {
        RequestClass::Public
    }
}

fn feature_is_compiled(feature: &str) -> bool {
    (feature == "gateway" && cfg!(feature = "gateway"))
        || (feature == "skills" && cfg!(feature = "skills"))
        || (feature == "lab-admin" && cfg!(feature = "lab-admin"))
        || (feature == "api-docs" && cfg!(feature = "api-docs"))
        || (feature == "systemd" && cfg!(feature = "systemd"))
}

fn request_body(route: &RouteDescriptor) -> Option<&'static str> {
    if route.method == "POST" && route.path == MESSAGE_BRIDGE_PROOF {
        return Some(
            r#"{"installation":"unissued","nonce":"unissued","sent_at":0,"mac":"unissued"}"#,
        );
    }
    if route.method == "POST" && route.path == "/v1/notifications/agent" {
        return Some(
            r#"{"inbox_id":"inbox_01ARZ3NDEKTSV4RRFFQ69G5FAV","source":"route-matrix","level":"info","message":"Qualification notice","dedupe_key":"route-matrix-event"}"#,
        );
    }
    if route.method == "POST" && route.path == "/auth/setup-handoff/redeem" {
        // Reach the one-shot proof boundary with a valid schema and unissued token.
        return Some(r#"{"token":"unissued-route-matrix-proof"}"#);
    }
    match (route.method.as_str(), route.handler_group.as_str()) {
        ("POST", "mcp") => Some(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"route-matrix","version":"1"}}}"#,
        ),
        ("POST" | "PUT", _) => Some("{}"),
        _ => None,
    }
}

fn sample_path(template: &str) -> Result<String, String> {
    if matches!(
        template,
        "/auth/linear/callback" | "/auth/mcp-team/callback"
    ) {
        // An unissued state reaches protocol validation without a provider exchange.
        return Ok(format!(
            "{template}?state=unissued-route-matrix&code=fixture-code"
        ));
    }
    let substitutions = BTreeMap::from([
        ("{machine_id}", "missing-machine"),
        ("{credential_id}", "missing-credential"),
        ("{email}", "nobody%40example.invalid"),
        ("{interaction}", "missing-interaction"),
        ("{operation_id}", "missing-operation"),
        ("{provider_id}", "missing-provider"),
        ("{file_id}", "01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        ("{grant_id}", "01ARZ3NDEKTSV4RRFFQ69G5FAW"),
        ("{ticket}", "unissued-route-matrix-ticket"),
        ("{address}", "unopened-webhook"),
        ("{token}", "unissued-stash-link"),
        ("{slug}", "unissued-public-link"),
        ("{id}", "missing-upload"),
        ("{name}", "missing"),
        ("{service}", "doctor"),
        ("{*route}", "missing"),
        ("{*rest}", "missing"),
        ("{*suffix}", "missing"),
        ("{runtime_protected_mcp_route}", "operator"),
    ]);
    let mut path = template.to_owned();
    for (parameter, sample) in substitutions {
        path = path.replace(parameter, sample);
    }
    if path.contains('{') || path.contains('}') {
        return Err(format!(
            "route template lacks a sample substitution: {template}"
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest as _, Sha256};

    #[test]
    fn every_inventory_row_has_exactly_one_complete_recipe() {
        let cases = route_cases().expect("route cases");
        assert!(!cases.is_empty());
        assert_eq!(
            cases
                .iter()
                .map(RouteCase::key)
                .collect::<BTreeSet<_>>()
                .len(),
            cases.len()
        );
        assert!(
            cases
                .iter()
                .all(|case| case.path.starts_with('/') && !case.path.contains('{'))
        );
        let pinned_material = cases
            .iter()
            .map(RouteCase::key)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        assert_eq!(cases.len(), PINNED_ROUTE_COUNT);
        assert_eq!(
            hex::encode(Sha256::digest(pinned_material.as_bytes())),
            PINNED_METHOD_PATH_SHA256,
            "the independent method/path denominator changed; review and deliberately repin"
        );
    }

    #[test]
    fn provider_selected_callbacks_have_protocol_recipes() {
        let cases = route_cases().expect("route cases");
        for key in ["GET /auth/linear/callback", "GET /auth/mcp-team/callback"] {
            let callback = cases
                .iter()
                .find(|case| case.key() == key)
                .expect("provider-selected OAuth callback");
            assert_eq!(callback.class, RequestClass::OAuthProtocol);
            assert!(callback.permits_runtime_absence());
            assert!(callback.path.contains("state=unissued-route-matrix"));
            invariant_for(callback.class)
                .validate_descriptor(&callback.descriptor)
                .expect("callback security axes");
        }
    }

    #[test]
    fn agent_notification_publication_has_an_authenticated_mutation_recipe() {
        let cases = route_cases().expect("route cases");
        let publish = cases
            .iter()
            .find(|case| case.key() == "POST /v1/notifications/agent")
            .expect("agent notification publication recipe");
        assert_eq!(publish.class, RequestClass::BrowserSession);
        assert_eq!(publish.descriptor.handler_identity, "publish_agent");
        assert!(publish.descriptor.auth_required);
        assert!(publish.descriptor.master_only);
        assert!(publish.descriptor.csrf_required);
        invariant_for(publish.class)
            .validate_descriptor(&publish.descriptor)
            .expect("publication security axes");
        let body: serde_json::Value = serde_json::from_str(publish.body.expect("publication body"))
            .expect("valid JSON recipe");
        assert_eq!(body["level"], "info");
        assert!(body["inbox_id"].as_str().unwrap().starts_with("inbox_"));
        assert!(body["dedupe_key"].as_str().is_some());
    }

    #[test]
    fn bearer_session_exchange_uses_the_handler_authenticated_protocol_recipe() {
        let cases = route_cases().expect("route cases");
        let exchange = cases
            .iter()
            .find(|case| case.key() == "POST /auth/bearer-session")
            .expect("bearer exchange recipe");
        assert_eq!(exchange.class, RequestClass::OAuthProtocol);
        assert_eq!(exchange.descriptor.handler_identity, "auth_bearer_session");
        // Credential exchange authenticates in its handler before issuing a cookie.
        assert!(!exchange.descriptor.auth_required);
        assert!(!exchange.descriptor.session_cookie_allowed);
        invariant_for(exchange.class)
            .validate_descriptor(&exchange.descriptor)
            .expect("protocol security axes");
    }

    #[test]
    fn local_setup_handoff_preserves_separate_mint_and_consume_authorities() {
        let cases = route_cases().expect("route cases");
        for (path, class, master, effect) in [
            (
                "/auth/setup-handoff/start",
                RequestClass::HostValidated,
                true,
                "creates short-lived local setup capability",
            ),
            (
                "/auth/setup-handoff/redeem",
                RequestClass::BootstrapProof,
                false,
                "consumes one-shot capability and creates browser session",
            ),
        ] {
            let case = cases
                .iter()
                .find(|case| case.descriptor.path == path)
                .expect("handoff route recipe");
            assert_eq!(case.descriptor.method, "POST");
            assert_eq!(case.class, class);
            assert_eq!(case.descriptor.master_only, master);
            assert_eq!(case.descriptor.cache_posture, "private, no-store");
            assert_eq!(
                case.descriptor.failure_disclosure,
                "uniform non-enumerating denial"
            );
            assert_eq!(case.descriptor.side_effects, effect);
            let invariant = invariant_for(class);
            invariant
                .validate_descriptor(&case.descriptor)
                .expect("explicit handoff authority axes");
            invariant
                .validate_invalid_outcome(&case.descriptor, reqwest::StatusCode::FORBIDDEN)
                .expect("unissued or unauthorized handoff denied");
            assert!(
                invariant
                    .validate_invalid_outcome(&case.descriptor, reqwest::StatusCode::OK)
                    .is_err()
            );
        }
        let redeem = cases
            .iter()
            .find(|case| case.descriptor.path == "/auth/setup-handoff/redeem")
            .unwrap();
        assert_eq!(
            redeem.body,
            Some(r#"{"token":"unissued-route-matrix-proof"}"#)
        );
    }

    #[test]
    fn security_oracle_covers_each_protected_request_class() {
        let cases = route_cases().expect("route cases");
        for class in cases
            .iter()
            .filter(|case| case.descriptor.auth_required)
            .map(|case| case.class)
            .collect::<BTreeSet<_>>()
        {
            assert!(
                SECURITY_INVARIANTS
                    .iter()
                    .any(|invariant| invariant.class == class),
                "missing security invariant for {class:?}"
            );
        }
        for case in &cases {
            let result = invariant_for(case.class).validate_descriptor(&case.descriptor);
            assert!(result.is_ok(), "{}: {result:?}", case.key());
        }
    }

    #[test]
    fn every_security_axis_is_kill_sensitive_across_route_classes() {
        let cases = route_cases().expect("route cases");
        for class in SECURITY_INVARIANTS.iter().map(|invariant| invariant.class) {
            let Some(case) = cases.iter().find(|case| case.class == class) else {
                continue;
            };
            for axis in 0..6 {
                let mut killed = case.descriptor.clone();
                match axis {
                    0 => killed.auth_required = !killed.auth_required,
                    1 => killed.bearer_only = !killed.bearer_only,
                    2 => killed.bootstrap_proof = !killed.bootstrap_proof,
                    3 => killed.session_cookie_allowed = !killed.session_cookie_allowed,
                    4 => killed.csrf_required = !killed.csrf_required,
                    5 => killed.host_validation = !killed.host_validation,
                    _ => unreachable!(),
                }
                assert!(
                    invariant_for(class).validate_descriptor(&killed).is_err(),
                    "{class:?} axis {axis} mutation survived for {}",
                    case.key()
                );
            }
        }
    }
}
