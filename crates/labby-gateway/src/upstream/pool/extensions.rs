//! Generic passthrough for MCP extensions (SEP-2133) and `experimental`.
//!
//! Labby implements a few extensions itself (Tasks, MCP Apps, Skills, Events)
//! and owns their methods. Every other extension key an upstream declares, and
//! every `experimental` key, is passed through without Labby code for that
//! extension:
//!
//! - **Advertisement.** [`aggregate_extensions`] folds the declarations of the
//!   upstreams a caller may see into Labby's own capability map.
//! - **Client capabilities.** [`super::relay_client_capabilities`] keeps the
//!   downstream client's extension and experimental settings (bounded), so the
//!   upstream sees what the real client supports.
//! - **Methods.** [`resolve_extension_route`] maps a request whose method Labby
//!   does not own to the one upstream that declared the extension.
//! - **Notifications.** [`client_declares_notification`] and
//!   [`attribute_notification`] decide whether an upstream notification may
//!   reach a client and tag it with the upstream that sent it.
//!
//! SEP-2133 does not fix how extension methods are named. Existing extensions
//! put them under the extension name (`io.modelcontextprotocol/skills` owns
//! `skills/*`, Events owns `events/*` and `notifications/events/*`), so a key
//! `vendor/name` owns the method namespaces `name/` and `vendor/name/` and the
//! notification namespaces `notifications/name` and
//! `notifications/vendor/name`. An experimental key is matched the same way.

use std::collections::BTreeMap;

use rmcp::model::{
    ClientCapabilities, CustomNotification, ExperimentalCapabilities, ExtensionCapabilities,
    GetMeta as _, JsonObject,
};
use serde_json::Value;

use labby_runtime::gateway_config::UpstreamConfig;

use super::UpstreamPool;

/// `_meta` key naming the Labby upstream an extension notification came from,
/// and the routing hint a client may set to pick an upstream for a request.
pub const UPSTREAM_META_KEY: &str = "ai.dinglebear.labby/upstream";

/// The MCP files extension (SEP-3635). Labby passes its targets through on
/// direct tool calls (see the labby crate's `files_extension` module), but
/// does not implement it for Code Mode, so Code Mode never declares it.
pub const FILES_EXTENSION_ID: &str = "io.modelcontextprotocol/files";

/// OpenAI's @-mention search. Its settings name the tool that answers.
pub const MENTIONS_EXTENSION_ID: &str = "openai/mentions";

/// Extensions Labby implements itself. Upstream declarations of these keys are
/// never advertised or routed generically; Labby's own handlers win.
pub const LABBY_OWNED_EXTENSIONS: &[&str] = &[
    rmcp::model::TASKS_EXTENSION_ID,
    "io.modelcontextprotocol/ui",
    "io.modelcontextprotocol/skills",
    "io.modelcontextprotocol/events",
    super::linked_wire::LINKED_EXTENSION_KEY,
];

/// Method namespaces of the core protocol. An extension can never claim one,
/// whatever its key, so `com.example/tools` does not capture `tools/*`.
const CORE_NAMESPACES: &[&str] = &[
    "completion",
    "elicitation",
    "initialize",
    "logging",
    "notifications",
    "ping",
    "prompts",
    "resources",
    "roots",
    "sampling",
    "server",
    "subscriptions",
    "tasks",
    "tools",
];

/// Most extension or experimental entries forwarded, advertised or kept per map.
pub const MAX_PASSTHROUGH_ENTRIES: usize = 32;
/// Largest serialized settings object kept for one entry.
pub const MAX_PASSTHROUGH_SETTINGS_BYTES: usize = 4096;
/// Longest key kept.
pub(super) const MAX_PASSTHROUGH_KEY_BYTES: usize = 256;

/// Whether Labby implements `key` itself: always, or through an optional
/// extension that is on.
pub fn is_labby_owned_extension(key: &str) -> bool {
    LABBY_OWNED_EXTENSIONS.contains(&key) || labby_runtime::mcp_extensions::owns_server_key(key)
}

/// Whether a client's declaration of `key` stops at Labby instead of reaching
/// connected servers.
pub fn withholds_client_extension(key: &str) -> bool {
    LABBY_OWNED_EXTENSIONS.contains(&key)
        || labby_runtime::mcp_extensions::withholds_client_key(key)
}

/// Method namespaces an extension or experimental key owns: the full key and
/// its last path segment.
fn namespaces(key: &str) -> impl Iterator<Item = &str> {
    let short = key.rsplit('/').next().filter(|short| *short != key);
    std::iter::once(key)
        .chain(short)
        .filter(|namespace| !namespace.is_empty() && !CORE_NAMESPACES.contains(namespace))
}

fn under_namespace(method: &str, namespace: &str) -> bool {
    method
        .strip_prefix(namespace)
        .is_some_and(|rest| rest.len() > 1 && rest.starts_with('/'))
}

/// Whether a request method belongs to the extension or experimental `key`.
pub fn method_belongs_to(method: &str, key: &str) -> bool {
    namespaces(key).any(|namespace| under_namespace(method, namespace))
}

/// Whether a notification method belongs to the extension or experimental `key`.
pub fn notification_belongs_to(method: &str, key: &str) -> bool {
    let Some(rest) = method.strip_prefix("notifications/") else {
        return false;
    };
    namespaces(key).any(|namespace| rest == namespace || under_namespace(rest, namespace))
}

/// Whether the method's leading segment is a core protocol namespace.
pub fn is_core_method(method: &str) -> bool {
    let head = method.split('/').next().unwrap_or(method);
    CORE_NAMESPACES.contains(&head)
}

/// Whether METHOD is never passed on: the core protocol's, or one of an
/// extension Labby implements itself, whichever key a server declares it with.
/// `com.example/skills` does not capture `skills/list`.
pub fn is_reserved_method(method: &str) -> bool {
    use labby_runtime::mcp_extensions::{McpExtension, enabled};
    is_core_method(method)
        || LABBY_OWNED_EXTENSIONS
            .iter()
            .chain(
                McpExtension::ALL
                    .into_iter()
                    .filter(|extension| enabled(*extension))
                    .flat_map(|extension| extension.spec().server_keys),
            )
            .any(|key| method_belongs_to(method, key))
}

/// Extension and experimental keys a client declared, Labby-owned ones aside.
/// This decides on notifications and methods, which are Labby's for every key it
/// owns, also for one that [`withholds_client_extension`] lets through.
pub fn passthrough_keys(capabilities: &ClientCapabilities) -> impl Iterator<Item = &str> {
    capabilities
        .extensions
        .iter()
        .flat_map(|extensions| extensions.keys())
        .chain(
            capabilities
                .experimental
                .iter()
                .flat_map(|experimental| experimental.keys()),
        )
        .map(String::as_str)
        .filter(|key| !is_labby_owned_extension(key))
}

/// Whether an upstream notification may be delivered to a client with these
/// capabilities: it must belong to an extension or experimental key the client
/// declared, and not to one Labby owns.
pub fn client_declares_notification(capabilities: &ClientCapabilities, method: &str) -> bool {
    passthrough_keys(capabilities).any(|key| notification_belongs_to(method, key))
}

/// Tag a notification with the Labby upstream that sent it. An existing value
/// (from a nested Labby) is replaced: the client routes back through this
/// Labby, so this hop's upstream name is the useful one.
pub fn attribute_notification(notification: &mut CustomNotification, upstream: &str) {
    notification.get_meta_mut().0.0.insert(
        UPSTREAM_META_KEY.to_owned(),
        Value::String(upstream.to_owned()),
    );
}

/// Put back the `_meta` rmcp moved off a notification on receipt, so a
/// forwarded notification keeps the sender's own metadata. Entries already on
/// the notification win.
///
/// rmcp moves the notification's extensions into the context before it takes
/// the metadata, so the metadata usually sits in `context.extensions` rather
/// than `context.meta`; both are read.
pub fn restore_notification_meta(
    notification: &mut CustomNotification,
    meta: rmcp::model::NotificationMetaObject,
    extensions: &rmcp::model::Extensions,
) {
    let carried = extensions
        .get::<rmcp::model::NotificationMetaObject>()
        .map(|meta| meta.0.0.clone())
        .unwrap_or_default();
    let target = &mut notification.get_meta_mut().0.0;
    for (key, value) in meta.0.0.into_iter().chain(carried) {
        target.entry(key).or_insert(value);
    }
}

/// A custom notification in comparable form, for the pool's event bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionNotification {
    pub method: String,
    pub params: Option<Value>,
    pub meta: JsonObject,
}

impl From<CustomNotification> for ExtensionNotification {
    fn from(notification: CustomNotification) -> Self {
        let meta = notification.get_meta().0.0.clone();
        Self {
            method: notification.method,
            params: notification.params,
            meta,
        }
    }
}

impl From<ExtensionNotification> for CustomNotification {
    fn from(notification: ExtensionNotification) -> Self {
        let mut custom = CustomNotification::new(notification.method, notification.params);
        if !notification.meta.is_empty() {
            custom.get_meta_mut().0.0.extend(notification.meta);
        }
        custom
    }
}

fn settings_fit(key: &str, settings: &JsonObject) -> bool {
    key.len() <= MAX_PASSTHROUGH_KEY_BYTES
        && serde_json::to_vec(settings)
            .is_ok_and(|bytes| bytes.len() <= MAX_PASSTHROUGH_SETTINGS_BYTES)
}

/// Keep at most [`MAX_PASSTHROUGH_ENTRIES`] entries that fit the key and
/// settings bounds, in key order. `None` when nothing is left.
pub fn bounded_passthrough_map(
    map: Option<BTreeMap<String, JsonObject>>,
) -> Option<BTreeMap<String, JsonObject>> {
    let map = map?
        .into_iter()
        .map(|(key, mut settings)| {
            if key == super::a2ui::A2UI_EXTENSION_ID && !settings_fit(&key, &settings) {
                super::a2ui::without_inline_catalogs(&mut settings, MAX_PASSTHROUGH_SETTINGS_BYTES);
            }
            (key, settings)
        })
        .filter(|(key, settings)| settings_fit(key, settings))
        .take(MAX_PASSTHROUGH_ENTRIES)
        .collect::<BTreeMap<_, _>>();
    (!map.is_empty()).then_some(map)
}

/// One connected upstream's declared extension and experimental capabilities,
/// Labby-owned extensions removed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UpstreamExtensionDeclaration {
    pub upstream: String,
    pub extensions: ExtensionCapabilities,
    pub experimental: ExperimentalCapabilities,
}

impl UpstreamExtensionDeclaration {
    fn keys(&self) -> impl Iterator<Item = &str> {
        self.extensions
            .keys()
            .chain(self.experimental.keys())
            .map(String::as_str)
    }

    /// Client capabilities that declare, with no settings, just the keys that
    /// own `method`, for a caller that speaks for itself.
    pub fn client_capabilities_for(&self, method: &str) -> ClientCapabilities {
        let owning = |map: &BTreeMap<String, JsonObject>| {
            let keys = map
                .keys()
                .filter(|key| method_belongs_to(method, key))
                .map(|key| (key.clone(), JsonObject::new()))
                .collect::<BTreeMap<_, _>>();
            (!keys.is_empty()).then_some(keys)
        };
        let mut capabilities = ClientCapabilities::default();
        capabilities.extensions = owning(&self.extensions);
        capabilities.experimental = owning(&self.experimental);
        capabilities
    }

    /// Whether this upstream declared a key that owns `method`.
    pub fn owns_method(&self, method: &str) -> bool {
        self.keys().any(|key| method_belongs_to(method, key))
    }
}

/// Build a declaration from an upstream's server capabilities, or `None` when
/// it declares nothing Labby passes through now.
pub fn declaration_from_capabilities(
    upstream: &str,
    capabilities: &rmcp::model::ServerCapabilities,
) -> Option<UpstreamExtensionDeclaration> {
    lasting_declaration(upstream, capabilities).and_then(passed_through)
}

/// Like [`declaration_from_capabilities`], but keeps the keys of optional
/// extensions, whose switches can change while the upstream is away. They don't
/// count toward [`MAX_PASSTHROUGH_ENTRIES`], so that one that is dropped later
/// takes no other key's place. Readers apply [`passed_through`].
pub(super) fn lasting_declaration(
    upstream: &str,
    capabilities: &rmcp::model::ServerCapabilities,
) -> Option<UpstreamExtensionDeclaration> {
    let keep = |map: &Option<BTreeMap<String, JsonObject>>| {
        let (optional, other) = map
            .iter()
            .flatten()
            .filter(|(key, _)| !LABBY_OWNED_EXTENSIONS.contains(&key.as_str()))
            .map(|(key, settings)| (key.clone(), settings.clone()))
            .partition(|(key, _)| labby_runtime::mcp_extensions::is_server_key(key));
        let mut kept = bounded_passthrough_map(Some(other)).unwrap_or_default();
        kept.extend(bounded_passthrough_map(Some(optional)).unwrap_or_default());
        kept
    };
    let extensions = keep(&capabilities.extensions);
    let experimental = keep(&capabilities.experimental);
    (!extensions.is_empty() || !experimental.is_empty()).then(|| UpstreamExtensionDeclaration {
        upstream: upstream.to_owned(),
        extensions,
        experimental,
    })
}

/// Drop the keys Labby owns now. `None` when nothing is left.
pub(super) fn passed_through(
    mut declaration: UpstreamExtensionDeclaration,
) -> Option<UpstreamExtensionDeclaration> {
    for map in [&mut declaration.extensions, &mut declaration.experimental] {
        map.retain(|key, _| !is_labby_owned_extension(key));
    }
    (!declaration.extensions.is_empty() || !declaration.experimental.is_empty())
        .then_some(declaration)
}

/// The extension and experimental entries Labby advertises for one caller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AggregatedExtensions {
    pub extensions: ExtensionCapabilities,
    pub experimental: ExperimentalCapabilities,
}

/// Settings entries on which every declarer agrees. One declarer's settings
/// pass unchanged; disagreeing entries are dropped, which can leave `{}`.
fn agreed_settings<'a>(mut declared: impl Iterator<Item = &'a JsonObject>) -> JsonObject {
    let Some(first) = declared.next() else {
        return JsonObject::new();
    };
    let mut agreed = first.clone();
    for settings in declared {
        agreed.retain(|key, value| settings.get(key) == Some(value));
    }
    agreed
}

fn merge_maps<'a>(
    maps: impl Iterator<Item = &'a BTreeMap<String, JsonObject>> + Clone,
) -> BTreeMap<String, JsonObject> {
    let keys = maps
        .clone()
        .flat_map(BTreeMap::keys)
        .collect::<std::collections::BTreeSet<_>>();
    keys.into_iter()
        .take(MAX_PASSTHROUGH_ENTRIES)
        .map(|key| {
            let settings = agreed_settings(maps.clone().filter_map(|map| map.get(key)));
            (key.clone(), settings)
        })
        .collect()
}

/// Union of the declarations of the upstreams `visible` admits.
///
/// Deterministic regardless of order: for each key, settings every declarer
/// agrees on are kept and the rest dropped (a single declarer's settings pass
/// unchanged). Labby-owned keys are already absent from declarations, so
/// Labby's own advertisement for them always wins when the caller merges.
pub fn aggregate_extensions(
    declarations: &[UpstreamExtensionDeclaration],
    visible: impl Fn(&str) -> bool,
) -> AggregatedExtensions {
    let admitted = declarations
        .iter()
        .filter(|declaration| visible(&declaration.upstream))
        .collect::<Vec<_>>();
    AggregatedExtensions {
        extensions: merge_maps(admitted.iter().map(|declaration| &declaration.extensions)),
        experimental: merge_maps(admitted.iter().map(|declaration| &declaration.experimental)),
    }
}

/// Insert aggregated entries into a capability map without replacing any key
/// already present (Labby's own entries win).
pub fn merge_missing(
    target: &mut Option<BTreeMap<String, JsonObject>>,
    entries: BTreeMap<String, JsonObject>,
) {
    if entries.is_empty() {
        return;
    }
    let target = target.get_or_insert_with(BTreeMap::new);
    for (key, settings) in entries {
        target.entry(key).or_insert(settings);
    }
}

/// Where a request for a method Labby does not own should go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionRoute {
    /// No visible upstream declared an extension that owns the method.
    NotExtension,
    /// Exactly one candidate, or the one the hint named.
    Upstream(String),
    /// Several visible upstreams declared it and no hint picked one.
    Ambiguous { candidates: Vec<String> },
    /// The hint named an upstream that is not a visible declarer.
    HintMismatch {
        hint: String,
        candidates: Vec<String>,
    },
}

/// Pick the upstream for an extension method.
pub fn resolve_extension_route(
    method: &str,
    declarations: &[UpstreamExtensionDeclaration],
    visible: impl Fn(&str) -> bool,
    hint: Option<&str>,
) -> ExtensionRoute {
    if is_reserved_method(method) {
        return ExtensionRoute::NotExtension;
    }
    let mut candidates = declarations
        .iter()
        .filter(|declaration| visible(&declaration.upstream) && declaration.owns_method(method))
        .map(|declaration| declaration.upstream.clone())
        .collect::<Vec<_>>();
    candidates.sort();
    candidates.dedup();
    match (hint, candidates.len()) {
        (_, 0) => ExtensionRoute::NotExtension,
        (Some(hint), _) if candidates.iter().any(|candidate| candidate == hint) => {
            ExtensionRoute::Upstream(hint.to_owned())
        }
        (Some(hint), _) => ExtensionRoute::HintMismatch {
            hint: hint.to_owned(),
            candidates,
        },
        (None, 1) => ExtensionRoute::Upstream(candidates.remove(0)),
        (None, _) => ExtensionRoute::Ambiguous { candidates },
    }
}

/// A connected server that offers @-mentions itself.
#[derive(Debug, Clone, PartialEq)]
pub struct MentionSource {
    pub upstream: String,
    /// The tool that answers the search.
    pub search_tool: String,
    /// Everything the server declared for the extension.
    pub settings: JsonObject,
}

/// What a server declares for @-mentions, when it names a search tool.
fn mention_settings(
    capabilities: &rmcp::model::ServerCapabilities,
) -> Option<(String, JsonObject)> {
    let declared = |map: Option<&BTreeMap<String, JsonObject>>| {
        let settings = map?.get(MENTIONS_EXTENSION_ID)?;
        let tool = settings.get("searchTool")?.as_str()?;
        (!tool.trim().is_empty() && settings_fit(MENTIONS_EXTENSION_ID, settings))
            .then(|| (tool.to_owned(), settings.clone()))
    };
    declared(capabilities.extensions.as_ref())
        .or_else(|| declared(capabilities.experimental.as_ref()))
}

impl UpstreamPool {
    /// The connected servers that offer @-mentions themselves. Leaves out the
    /// connections that [`Self::upstream_extension_declarations`] does, and
    /// linked Labbys: each asks its own servers in turn, so two that are linked
    /// to each other would never stop. Their resources are listed here anyway.
    pub async fn upstream_mention_sources(&self) -> Vec<MentionSource> {
        let oauth = self.generic_oauth_subjects.read().await;
        let mut sources = self
            .connections
            .read()
            .await
            .iter()
            .filter(|(name, _)| {
                !name.starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
                    && !oauth.contains_key(name.as_str())
            })
            .filter_map(|(name, connection)| {
                if super::linked::linked_instance(&connection.peer).is_some() {
                    return None;
                }
                let info = connection.peer.peer_info()?;
                let (search_tool, settings) = mention_settings(&info.capabilities)?;
                Some(MentionSource {
                    upstream: name.to_string(),
                    search_tool,
                    settings,
                })
            })
            .collect::<Vec<_>>();
        sources.sort_by(|left, right| left.upstream.cmp(&right.upstream));
        sources
    }

    /// Extension and experimental declarations of the shared upstream
    /// connections, sorted by upstream name.
    ///
    /// Reads the most recent handshake; an upstream that has not been connected
    /// yet contributes once any discovery or call connects it. One whose restart
    /// failed still contributes, so a request for it can reconnect it, unless
    /// it signs in with OAuth. In-process Labby services and connections authenticated as
    /// one OAuth subject are left out, so one caller's identity never shapes
    /// another caller's advertisement or routing.
    pub async fn upstream_extension_declarations(&self) -> Vec<UpstreamExtensionDeclaration> {
        let oauth = self.generic_oauth_subjects.read().await;
        let connections = self.connections.read().await;
        let mut declarations = connections
            .iter()
            .filter(|(name, _)| {
                !name.starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
                    && !oauth.contains_key(name.as_str())
            })
            .filter_map(|(name, connection)| {
                let info = connection.peer.peer_info()?;
                declaration_from_capabilities(name, &info.capabilities)
            })
            .collect::<Vec<_>>();
        declarations.extend(
            self.catalog
                .read()
                .await
                .iter()
                .filter(|(name, _)| {
                    !connections.contains_key(name.as_str())
                        && self
                            .configured_upstreams
                            .get(name.as_str())
                            .is_some_and(|config| config.enabled && config.oauth.is_none())
                })
                .filter_map(|(_, entry)| entry.extensions.clone().and_then(passed_through)),
        );
        declarations.sort_by(|a, b| a.upstream.cmp(&b.upstream));
        declarations
    }

    /// Whether CONFIG's server serves the filesystems extension toward SUBJECT,
    /// and with it whether it lists directories. Labby owns that key while it
    /// serves the extension itself, so it is not among the declarations above.
    /// Connects the server when it is not connected. SUBJECT is whose sign-in to
    /// use, and only for a server that needs one: without a working one the
    /// answer is `NotExposed`.
    pub async fn resource_operations_of(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Result<Option<bool>, super::CapabilityCallError> {
        const KEY: &str = "io.modelcontextprotocol/resource-operations";
        const SKILLS_KEY: &str = "io.modelcontextprotocol/skills";
        let peer = if config.oauth.is_some() {
            let signed_out = || super::CapabilityCallError::NotExposed {
                message: format!(
                    "upstream {} needs this person to sign in first (gateway.oauth.start)",
                    config.name
                ),
            };
            // Never the shared connection, which is Labby's own sign-in.
            let subject = subject.ok_or_else(signed_out)?;
            self.acquire_subject_peer(config, subject)
                .await
                .map_err(|error| {
                    // The reason can quote the server's address or what its
                    // sign-in page answered, so the caller is not told it.
                    let reason = error.to_string();
                    let kind = super::helpers::classify_upstream_error(&reason);
                    tracing::warn!(
                        surface = "gateway",
                        service = "upstream",
                        action = "extension.declared",
                        upstream = %config.name,
                        kind,
                        "could not connect as the person who asked"
                    );
                    self.rate_limited_connect_error(config, subject, &reason)
                        .unwrap_or_else(|| match kind {
                            "auth_failed" | "auth_required" => signed_out(),
                            _ => super::CapabilityCallError::Transport {
                                message: format!("failed to connect upstream `{}`", config.name),
                            },
                        })
                })?
        } else {
            match self
                .acquire_request_peer(
                    &config.name,
                    crate::upstream::types::UpstreamCapability::Resources,
                    "extension.declared",
                )
                .await
            {
                Some(peer) => peer?,
                None => return Ok(None),
            }
        };
        Ok(peer.peer_info().and_then(|info| {
            let extensions = info.capabilities.extensions.as_ref()?;
            let lists = |key: &str| {
                extensions
                    .get(key)
                    .and_then(|settings| settings.get("directoryRead"))
                    == Some(&Value::Bool(true))
            };
            extensions
                .contains_key(KEY)
                .then(|| lists(KEY) || lists(SKILLS_KEY))
        }))
    }
}

#[cfg(test)]
#[path = "extensions_tests.rs"]
mod tests;
