//! Code Mode tool resolution: mapping `<upstream>::<tool>` selectors onto live
//! upstream catalog entries for `execute`/`callTool` and the raw tool proxy.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use labby_runtime::gateway_config::UpstreamConfig;

use crate::gateway::code_mode::split_namespaced_id;
use crate::gateway::sign_in::is_sign_in_kind;
use crate::upstream::pool::{
    CatalogKnowledge, UpstreamPool, tool_is_mcp_app_host_visible_for_config,
    upstream_has_mcp_app_ui_owner_for_config,
};
use crate::upstream::types::{UpstreamRuntimeOwner, UpstreamTool};
use labby_runtime::error::ToolError;

use super::GatewayManager;

/// A real, explicitly read-only upstream tool that Code Mode descriptions
/// render as their example call. Only the gateway builds one, from a live
/// catalog entry that passed the read-only check.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeModeExampleTool {
    tool: String,
    input_schema: Arc<serde_json::Map<String, serde_json::Value>>,
}

impl CodeModeExampleTool {
    /// The upstream tool name.
    #[must_use]
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// The tool's input schema.
    #[must_use]
    pub fn input_schema(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.input_schema
    }
}

/// Remembered examples, valid for one runtime config generation.
///
/// Tool descriptors feed the MCP contract hash and `tools/list` cursors, so the
/// example must not flap with upstream health. Stability holds at two levels:
/// an upstream that has supplied an example keeps supplying it (a later
/// connecting upstream does not take over), and each upstream keeps the tool it
/// first chose. Everything resets when the config generation changes; a
/// remembered tool is dropped only when a *healthy* upstream shows it is gone or
/// no longer read-only.
#[derive(Debug, Default)]
pub(super) struct CodeModeExampleMemo {
    generation: u64,
    entries: std::collections::BTreeMap<String, CodeModeExampleTool>,
}

impl CodeModeExampleMemo {
    fn sync(&mut self, generation: u64) {
        if self.generation != generation {
            self.generation = generation;
            self.entries.clear();
        }
    }

    fn get(&mut self, generation: u64, upstream: &str) -> Option<CodeModeExampleTool> {
        self.sync(generation);
        self.entries.get(upstream).cloned()
    }

    fn insert(&mut self, generation: u64, upstream: &str, example: CodeModeExampleTool) {
        self.sync(generation);
        self.entries.insert(upstream.to_string(), example);
    }

    fn remove(&mut self, generation: u64, upstream: &str) {
        self.sync(generation);
        self.entries.remove(upstream);
    }
}

pub(super) type SharedCodeModeExampleMemo = Arc<std::sync::Mutex<CodeModeExampleMemo>>;

async fn routed_tool_for_upstream(
    pool: &UpstreamPool,
    config: &UpstreamConfig,
    oauth_subject: Option<&str>,
    name: &str,
) -> Option<UpstreamTool> {
    if config.oauth.is_some() {
        return pool
            .subject_scoped_upstream_tool_allowed(config, oauth_subject?, name)
            .await;
    }
    pool.healthy_tool_for_upstream(&config.name, name).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackToolLookup {
    LegacyAnyExposed,
    DirectMcpApp,
    SiblingOfMcpApp,
}

/// Why no tool could be looked up for a widget's callback.
#[derive(Debug)]
pub struct CallbackLookupError {
    pub error: ToolError,
    /// The server that offered the tool until its sign-in lapsed.
    pub sign_in: Option<String>,
}

impl From<ToolError> for CallbackLookupError {
    fn from(error: ToolError) -> Self {
        Self {
            error,
            sign_in: None,
        }
    }
}

impl GatewayManager {
    pub async fn resolve_widget_callback_tool_candidates_scoped(
        &self,
        tool: &str,
        allowed_upstreams: Option<&BTreeSet<String>>,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        lookup: CallbackToolLookup,
    ) -> Result<Vec<(String, UpstreamTool)>, CallbackLookupError> {
        let (cfg, pool) = self.published_config_and_pool().await;
        let Some(pool) = pool else {
            return Ok(Vec::new());
        };

        let mut matches = Vec::new();
        let mut lapsed = None;
        for upstream in cfg.upstream.iter().filter(|upstream| {
            upstream.enabled
                && is_routable(upstream.priority)
                && allowed_upstreams.is_none_or(|allowed| allowed.contains(&upstream.name))
        }) {
            if upstream.oauth.is_some() && oauth_subject.is_none() {
                continue;
            }
            // Ordinary callback gating is intentionally cache-only: a missing
            // allowed tool must remain `not_found`, not turn into a cold-connect
            // transport error. OAuth is the exception because its catalog is
            // never global; ensure only that subject-scoped cache here.
            if upstream.oauth.is_some() {
                let ready = self
                    .ensure_upstream_tool_runtime_ready(&upstream.name, owner, oauth_subject)
                    .await;
                if let Err(error) = ready {
                    if !is_sign_in_kind(error.kind()) {
                        return Err(error.into());
                    }
                    // Its sign-in is gone. That matters if the tool was its;
                    // otherwise another server may have the tool.
                    if oauth_subject.is_some_and(|subject| {
                        pool.subject_last_saw_tool(&upstream.name, subject, tool)
                    }) {
                        return Err(CallbackLookupError {
                            error,
                            sign_in: Some(upstream.name.clone()),
                        });
                    }
                    lapsed.get_or_insert(error);
                    continue;
                }
            }
            if lookup == CallbackToolLookup::LegacyAnyExposed {
                if let Some(candidate) =
                    routed_tool_for_upstream(&pool, upstream, oauth_subject, tool).await
                {
                    matches.push((upstream.name.clone(), candidate));
                } else {
                    matches.extend(
                        self.linked_callback_candidates(upstream, oauth_subject, tool, lookup)
                            .await,
                    );
                }
                continue;
            }
            let upstream_tools = if upstream.oauth.is_some() {
                let Some(subject) = oauth_subject else {
                    continue;
                };
                pool.subject_scoped_upstream_tools_allowed(
                    std::slice::from_ref(upstream),
                    subject,
                    None,
                )
                .await
            } else {
                pool.healthy_tools_for_upstream(&upstream.name).await
            };
            let Some(candidate) = upstream_tools
                .iter()
                .find(|candidate| candidate.tool.name.as_ref() == tool)
            else {
                matches.extend(
                    self.linked_callback_candidates(upstream, oauth_subject, tool, lookup)
                        .await,
                );
                continue;
            };

            let matched = match lookup {
                CallbackToolLookup::LegacyAnyExposed => true,
                CallbackToolLookup::DirectMcpApp => {
                    tool_is_mcp_app_host_visible_for_config(candidate, &upstream_tools, upstream)
                }
                CallbackToolLookup::SiblingOfMcpApp => {
                    upstream_has_mcp_app_ui_owner_for_config(&upstream_tools, upstream)
                }
            };
            if matched {
                matches.push((upstream.name.clone(), candidate.clone()));
            }
        }
        if matches.is_empty()
            && let Some(error) = lapsed
        {
            return Err(error.into());
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(matches)
    }

    /// The same for what is behind UPSTREAM when it is a linked Labby. A widget
    /// it passed on calls TOOL by the name its own server knows. The rules
    /// apply to the whole server behind the link, as they would to one
    /// configured here.
    async fn linked_callback_candidates(
        &self,
        upstream: &UpstreamConfig,
        oauth_subject: Option<&str>,
        tool: &str,
        lookup: CallbackToolLookup,
    ) -> Vec<(String, UpstreamTool)> {
        self.linked_callback_tools(upstream, oauth_subject, tool)
            .await
            .into_iter()
            .filter(|(candidate, siblings)| match lookup {
                CallbackToolLookup::LegacyAnyExposed => true,
                CallbackToolLookup::DirectMcpApp => {
                    tool_is_mcp_app_host_visible_for_config(candidate, siblings, upstream)
                }
                CallbackToolLookup::SiblingOfMcpApp => {
                    upstream_has_mcp_app_ui_owner_for_config(siblings, upstream)
                }
            })
            .map(|(candidate, _)| (upstream.name.clone(), candidate))
            .collect()
    }

    /// Every upstream tool named `tool` (bare or `<upstream>::<tool>`) that this
    /// caller's route and OAuth subject can reach, read from the published
    /// catalogs only.
    ///
    /// This explains a refused call; it never selects an upstream to run one.
    /// It does not connect to an upstream, and it treats a tool on a disabled,
    /// suppressed, or out-of-scope upstream exactly like a name that does not
    /// exist, so the answer cannot name anything the caller may not see.
    pub async fn published_upstream_tool_candidates_scoped(
        &self,
        tool: &str,
        allowed_upstreams: Option<&BTreeSet<String>>,
        oauth_subject: Option<&str>,
    ) -> Vec<(String, UpstreamTool)> {
        let Ok(selector) = ToolExecuteSelector::parse(tool, None) else {
            return Vec::new();
        };
        let (cfg, pool) = self.published_config_and_pool().await;
        let Some(pool) = pool else {
            return Vec::new();
        };

        let mut matches = Vec::new();
        for upstream in cfg.upstream.iter().filter(|upstream| {
            upstream.enabled
                && is_routable(upstream.priority)
                && allowed_upstreams.is_none_or(|allowed| allowed.contains(&upstream.name))
                && selector
                    .upstream
                    .as_ref()
                    .is_none_or(|name| *name == upstream.name)
        }) {
            if upstream.oauth.is_some() {
                if let Some(subject) = oauth_subject {
                    matches.extend(
                        pool.cached_subject_tool_candidates(
                            std::iter::once(upstream),
                            subject,
                            &selector.tool_name,
                        )
                        .await,
                    );
                }
            } else if let Some(candidate) = pool
                .healthy_tool_for_upstream(&upstream.name, &selector.tool_name)
                .await
            {
                matches.push((upstream.name.clone(), candidate));
            }
        }
        matches
    }

    /// The single upstream whose MCP Apps are trusted on this route, if there
    /// is exactly one.
    ///
    /// Every proxied widget shares Labby's one server connection, so a host
    /// cannot tell which upstream's widget issued a `tools/call`. An app-only
    /// destructive callback can therefore skip the execute-scope requirement
    /// only when its own upstream is the sole trusted UI source (besides
    /// Labby): with two or more, one upstream's widget could drive the
    /// other's app-only tools.
    pub async fn sole_trusted_app_upstream(
        &self,
        allowed_upstreams: Option<&BTreeSet<String>>,
    ) -> Option<String> {
        let cfg = self.config.read().await;
        let mut trusted = cfg.upstream.iter().filter(|upstream| {
            upstream.enabled
                && upstream.proxy_resources
                && upstream.proxy_apps
                && is_routable(upstream.priority)
                && allowed_upstreams.is_none_or(|allowed| allowed.contains(&upstream.name))
        });
        match (trusted.next(), trusted.next()) {
            (Some(only), None) => Some(only.name.clone()),
            _ => None,
        }
    }

    /// The upstreams whose UI the operator lets reach hosts.
    pub async fn trusted_app_upstreams(&self) -> BTreeSet<String> {
        let config = self.config.read().await;
        let trusted = config
            .upstream
            .iter()
            .filter(|upstream| upstream.proxy_resources && upstream.proxy_apps);
        trusted.map(|upstream| upstream.name.clone()).collect()
    }

    /// Whether the operator lets this upstream's UI reach hosts (`proxy_apps`).
    /// Labby's own in-process services always may.
    pub async fn trusts_upstream_ui(&self, upstream: &str) -> bool {
        upstream.starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
            || self.config.read().await.upstream.iter().any(|config| {
                config.name == upstream && config.proxy_resources && config.proxy_apps
            })
    }

    /// `(name, code_mode_hint)` for every enabled upstream, read under the
    /// config lock without cloning the whole configuration.
    pub async fn code_mode_enabled_upstream_hints(&self) -> Vec<(String, Option<String>)> {
        self.config
            .read()
            .await
            .upstream
            .iter()
            .filter(|upstream| upstream.enabled)
            .map(|upstream| (upstream.name.clone(), upstream.code_mode_hint.clone()))
            .collect()
    }

    /// The example tool for Code Mode descriptions, as `(upstream, tool)`.
    ///
    /// Only enabled, routable, non-OAuth upstreams among `upstreams` qualify
    /// (OAuth catalogs are per subject). A previously chosen upstream wins
    /// while its remembered tool is still valid, so the example does not move
    /// when another upstream connects later; otherwise the first upstream in
    /// sorted order with a live read-only tool is chosen and remembered (see
    /// `CodeModeExampleMemo`). Lookups never clone tool lists.
    pub async fn code_mode_example_tool(
        &self,
        upstreams: &BTreeSet<String>,
    ) -> Option<(String, CodeModeExampleTool)> {
        let candidates = {
            let cfg = self.config.read().await;
            cfg.upstream
                .iter()
                .filter(|upstream| {
                    upstream.enabled
                        && upstream.oauth.is_none()
                        && is_routable(upstream.priority)
                        && upstreams.contains(&upstream.name)
                })
                .map(|upstream| upstream.name.clone())
                .collect::<BTreeSet<_>>()
        };
        let generation = self
            .runtime_config_generation
            .load(std::sync::atomic::Ordering::Relaxed);
        let pool = self.current_pool().await;
        let memo = || {
            self.code_mode_example_memo
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };

        for name in &candidates {
            let Some(example) = memo().get(generation, name) else {
                continue;
            };
            let still_valid = match pool.as_ref() {
                // No pool to consult: keep what we have rather than flap.
                None => true,
                Some(pool) => {
                    pool.read_only_tool_still_present(name, &example.tool).await != Some(false)
                }
            };
            if still_valid {
                return Some((name.clone(), example));
            }
            tracing::debug!(
                surface = "dispatch",
                service = "gateway",
                action = "code_mode.example",
                upstream = %name,
                tool = %example.tool,
                "dropping Code Mode description example: tool gone or no longer read-only"
            );
            memo().remove(generation, name);
        }

        let pool = pool?;
        for name in candidates {
            let Some((tool, input_schema)) = pool.read_only_example_tool(&name).await else {
                tracing::debug!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "code_mode.example",
                    upstream = %name,
                    "no live read-only tool for a Code Mode description example"
                );
                continue;
            };
            let example = CodeModeExampleTool { tool, input_schema };
            memo().insert(generation, &name, example.clone());
            return Some((name, example));
        }
        None
    }

    /// Map a `callTool` namespace to the configured upstream it names.
    ///
    /// Discovery renders `claude-macpoo` as `claude_macpoo`, so agents send
    /// either spelling; a unique case/separator alias resolves. Resolution only
    /// considers upstreams the caller can use (enabled, routable, inside
    /// `scope`), so neither a match nor an error ever names anything else. An
    /// in-scope upstream that is disabled gets its own actionable message;
    /// every other miss is `unknown_upstream` with guidance drawn from the
    /// usable set.
    pub async fn canonical_code_mode_upstream(
        &self,
        requested: &str,
        scope: &labby_codemode::ToolScope,
    ) -> Result<String, ToolError> {
        let cfg = self.config.read().await;
        let in_scope = |upstream: &UpstreamConfig| {
            scope
                .allowed_namespaces()
                .is_none_or(|allowed| allowed.contains(&upstream.name))
                && !(scope.omits_admin_namespaces() && upstream.is_admin_only())
        };
        let usable = cfg
            .upstream
            .iter()
            .filter(|upstream| {
                upstream.enabled && is_routable(upstream.priority) && in_scope(upstream)
            })
            .map(|upstream| upstream.name.as_str())
            .collect::<BTreeSet<_>>();
        let shown = labby_codemode::display_name(requested);
        match labby_codemode::resolve_namespace_alias(requested, usable.iter().copied()) {
            labby_codemode::NamespaceResolution::Resolved(name) => Ok(name.to_string()),
            labby_codemode::NamespaceResolution::Ambiguous(matches) => Err(ToolError::Sdk {
                sdk_kind: "invalid_param".to_string(),
                message: labby_codemode::ambiguous_namespace_message(requested, &matches),
            }),
            labby_codemode::NamespaceResolution::Unknown => {
                let usable_names = usable
                    .iter()
                    .map(|name| (*name).to_string())
                    .collect::<BTreeSet<_>>();
                // `enabled = false` and a non-positive priority are the two
                // ways to disable an upstream without removing it, so both
                // get the actionable message rather than "not found".
                let disabled = cfg
                    .upstream
                    .iter()
                    .filter(|upstream| {
                        (!upstream.enabled || !is_routable(upstream.priority)) && in_scope(upstream)
                    })
                    .map(|upstream| upstream.name.as_str());
                if let labby_codemode::NamespaceResolution::Resolved(name) =
                    labby_codemode::resolve_namespace_alias(requested, disabled)
                {
                    return Err(ToolError::Sdk {
                        sdk_kind: "unavailable".to_string(),
                        message: format!(
                            "Code Mode upstream `{name}` is configured but disabled, so its tools cannot be called. Ask the operator to enable it, or use another upstream. {}",
                            labby_codemode::unknown_namespace_guidance(requested, &usable_names)
                        ),
                    });
                }
                Err(ToolError::Sdk {
                    sdk_kind: "unknown_upstream".to_string(),
                    message: format!(
                        "Code Mode upstream `{shown}` is not available to this caller. {} Use codemode.search() to find a valid `upstream::tool` id.",
                        labby_codemode::unknown_namespace_guidance(requested, &usable_names)
                    ),
                })
            }
        }
    }

    /// The configured upstreams that a run under SCOPE can call, for guidance.
    pub(super) async fn canonical_code_mode_names(
        &self,
        scope: &labby_codemode::ToolScope,
    ) -> BTreeSet<String> {
        let allowed = self.scope_upstreams(scope).await;
        self.config
            .read()
            .await
            .upstream
            .iter()
            .filter(|upstream| {
                upstream.enabled
                    && is_routable(upstream.priority)
                    && allowed
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(&upstream.name))
            })
            .map(|upstream| upstream.name.clone())
            .collect()
    }

    /// The configured upstream names in two sets, from one configuration:
    /// those that everybody who may sign in can use, and those that only
    /// administrators can use outside a protected route, because they run with
    /// the installation's access and are not shared (`share_with_members`).
    pub async fn upstreams_by_audience(&self) -> (BTreeSet<String>, BTreeSet<String>) {
        let config = self.config.read().await;
        let (admin_only, open): (Vec<_>, Vec<_>) = config
            .upstream
            .iter()
            .partition(|upstream| upstream.is_admin_only());
        let names = |upstreams: Vec<&UpstreamConfig>| {
            upstreams
                .into_iter()
                .map(|upstream| upstream.name.clone())
                .collect()
        };
        (names(open), names(admin_only))
    }

    /// Whether only administrators may use the configured upstream `name`
    /// outside a protected route. An unconfigured name is not.
    pub async fn is_admin_only_upstream(&self, name: &str) -> bool {
        self.config
            .read()
            .await
            .upstream
            .iter()
            .any(|upstream| upstream.name == name && upstream.is_admin_only())
    }

    /// The upstreams a Code Mode run under `scope` may use now, or `None` for
    /// all of them. Read again for each use, so sharing an upstream or ending
    /// its sharing also counts for a run that already started.
    pub(crate) async fn scope_upstreams(
        &self,
        scope: &labby_codemode::ToolScope,
    ) -> Option<BTreeSet<String>> {
        if !scope.omits_admin_namespaces() {
            return scope.allowed_namespaces().cloned();
        }
        let (mut names, _) = self.upstreams_by_audience().await;
        match scope.allowed_namespaces() {
            Some(allowed) => names.retain(|name| allowed.contains(name)),
            // Labby's own in-process peers are not configured upstreams. They
            // authorize the caller themselves.
            None => names.extend(
                self.builtin_service_registry()
                    .service_names()
                    .into_iter()
                    .map(crate::upstream::pool::in_process_upstream_name),
            ),
        }
        Some(names)
    }

    /// Capture the Code Mode gate, named upstream and pool from one publication.
    pub(crate) async fn published_code_mode_upstream(
        &self,
        name: &str,
    ) -> (bool, Option<UpstreamConfig>, Option<Arc<UpstreamPool>>) {
        let _publication = self.publication_barrier.read().await;
        let cfg = self.config.read().await;
        let upstream = cfg
            .upstream
            .iter()
            .find(|upstream| upstream.enabled && upstream.name == name)
            .cloned();
        (
            cfg.code_mode.enabled,
            upstream,
            self.runtime.current_pool_sync(),
        )
    }

    pub async fn resolve_code_mode_upstream_tool(
        &self,
        upstream: &str,
        tool: &str,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<UpstreamTool, ToolError> {
        let cfg = self.config.read().await;
        // The gateway Code Mode surface is gated by the single `code_mode.enabled`
        // toggle, which also exposes `codemode`. callTool resolution is reachable
        // only from that surface, so reject when it is off.
        if !cfg.code_mode.enabled {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: "the gateway codemode surface is not enabled; \
                    set [code_mode] enabled = true in config"
                    .to_string(),
            });
        }
        let routing = cfg
            .upstream
            .iter()
            .find(|candidate| candidate.name == upstream)
            .map(|config| (config.priority, config.oauth.is_some()));
        drop(cfg);

        let (priority, requires_subject) = routing.unwrap_or((1.0, false));
        if !is_routable(priority) {
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action = "code_mode.resolve_tool",
                upstream = %upstream,
                tool = %tool,
                priority = priority,
                "skipping tool resolution: upstream priority is non-positive (disabled)"
            );
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("upstream tool `{upstream}::{tool}` was not found"),
            });
        }
        if requires_subject && oauth_subject.is_none() {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("upstream tool `{upstream}::{tool}` was not found"),
            });
        }

        self.ensure_upstream_tool_runtime_ready(upstream, owner, oauth_subject)
            .await?;
        // Runtime readiness can race a reload. Re-snapshot both components so
        // execution never combines the old config with the newly published
        // pool (or vice versa).
        let (enabled, upstream_config, pool) = self.published_code_mode_upstream(upstream).await;
        if !enabled {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: "the gateway codemode surface is not enabled; set [code_mode] enabled = true in config".to_string(),
            });
        }
        let pool = pool.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "unknown_tool".to_string(),
            message: format!("upstream tool `{upstream}::{tool}` was not found"),
        })?;

        let Some(upstream_config) = upstream_config else {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("upstream tool `{upstream}::{tool}` was not found"),
            });
        };
        if !is_routable(upstream_config.priority) {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("upstream tool `{upstream}::{tool}` was not found"),
            });
        }
        let selected = routed_tool_for_upstream(&pool, &upstream_config, oauth_subject, tool).await;
        selected.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "unknown_tool".to_string(),
            message: format!("upstream tool `{upstream}::{tool}` was not found"),
        })
    }

    pub async fn resolve_raw_upstream_tool(
        &self,
        tool: &str,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<(String, UpstreamTool), ToolError> {
        self.resolve_raw_upstream_tool_scoped(tool, None, owner, oauth_subject, |_| true)
            .await
    }

    /// Resolve a listed tool name, or `<upstream>::<tool>`. Of the upstreams
    /// that share a bare name, the one it is listed for answers: the first in
    /// alphabetical order whose tool `may_use` accepts.
    pub async fn resolve_raw_upstream_tool_scoped(
        &self,
        tool: &str,
        allowed_upstreams: Option<&BTreeSet<String>>,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        may_use: impl Fn(&rmcp::model::Tool) -> bool + Send,
    ) -> Result<(String, UpstreamTool), ToolError> {
        let selector = ToolExecuteSelector::parse(tool, None)?;
        let (cfg, pool) = self.published_config_and_pool().await;
        let priority_by_upstream: HashMap<String, f32> = cfg
            .upstream
            .iter()
            .map(|upstream| (upstream.name.clone(), upstream.priority))
            .collect();
        let Some(pool) = pool else {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("unknown tool `{}`", selector.display_name()),
            });
        };

        if let Some(upstream_name) = selector.upstream.as_deref() {
            if allowed_upstreams.is_some_and(|allowed| !allowed.contains(upstream_name)) {
                return Err(ToolError::Sdk {
                    sdk_kind: "unknown_tool".to_string(),
                    message: format!("unknown tool `{}`", selector.display_name()),
                });
            }
            let Some(upstream_config) = cfg
                .upstream
                .iter()
                .find(|upstream| upstream.name == upstream_name && upstream.enabled)
            else {
                return Err(ToolError::Sdk {
                    sdk_kind: "unknown_tool".to_string(),
                    message: format!("unknown tool `{}`", selector.display_name()),
                });
            };
            let priority = upstream_config.priority;
            if !is_routable(priority) {
                tracing::warn!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "tool_execute.resolve_tool",
                    upstream = %upstream_name,
                    tool = %selector.tool_name,
                    priority = priority,
                    "skipping tool resolution: upstream priority is non-positive (disabled)"
                );
                return Err(ToolError::Sdk {
                    sdk_kind: "unknown_tool".to_string(),
                    message: format!("unknown tool `{}`", selector.display_name()),
                });
            }
            if upstream_config.oauth.is_some() && oauth_subject.is_none() {
                return Err(ToolError::Sdk {
                    sdk_kind: "unknown_tool".to_string(),
                    message: format!("unknown tool `{}`", selector.display_name()),
                });
            }
            self.ensure_upstream_tool_runtime_ready(upstream_name, owner, oauth_subject)
                .await?;
            return routed_tool_for_upstream(
                &pool,
                upstream_config,
                oauth_subject,
                &selector.tool_name,
            )
            .await
            .map(|tool| (upstream_name.to_string(), tool))
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("unknown tool `{}`", selector.display_name()),
            });
        }

        let visible = cfg.upstream.iter().filter(|upstream| {
            upstream.enabled
                && is_routable(upstream.priority)
                && !upstream
                    .name
                    .starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
                && allowed_upstreams.is_none_or(|allowed| allowed.contains(&upstream.name))
        });
        // Shared upstreams that may offer this tool.
        let mut possible = visible.clone().filter(|upstream| {
            upstream.oauth.is_none()
                && crate::upstream::pool::entries::resolve_request_exposure_policy(
                    &upstream.name,
                    upstream.expose_tools.clone(),
                )
                .matches(&selector.tool_name)
        });
        // Right after a start an upstream that is still loading may be the one
        // the name was listed for. Wait for it as long as a listing would.
        let deadline =
            tokio::time::Instant::now() + super::super::runtime::mcp_runtime_warm_timeout(&cfg);
        let (mut matches, loading) = loop {
            let mut matches = pool
                .find_exposed_tool_candidates_allowed(&selector.tool_name, allowed_upstreams)
                .await;
            matches.retain(|(upstream, _)| {
                is_routable(priority_by_upstream.get(upstream).copied().unwrap_or(1.0))
            });
            let mut loading = Vec::new();
            for upstream in possible.clone() {
                if matches
                    .first()
                    .is_none_or(|(first, _)| upstream.name < *first)
                    && let Some(check) = self.code_mode_upstream_checks.in_progress(&pool, upstream)
                    && match pool.catalog_knowledge(upstream, None).await {
                        CatalogKnowledge::Unknown => true,
                        // Down before, and maybe back now.
                        CatalogKnowledge::Failed => matches.is_empty(),
                        _ => false,
                    }
                {
                    loading.push(check);
                }
            }
            let still_loading = !loading.is_empty();
            if !still_loading
                || tokio::time::timeout_at(deadline, futures::future::select_all(loading))
                    .await
                    .is_err()
            {
                break (matches, still_loading);
            }
        };
        if let Some(subject) = oauth_subject {
            let private = visible.filter(|upstream| upstream.oauth.is_some());
            let mut private = pool
                .cached_subject_tool_candidates(private, subject, &selector.tool_name)
                .await;
            private.sort_by(|(left, _), (right, _)| left.cmp(right));
            matches.extend(private);
        }

        // Before the first tools/list, a bare call can still have exactly one
        // possible shared owner. Never probe a fleet to guess the owner.
        if matches.is_empty() {
            if let Some(upstream) = possible.next()
                && possible.next().is_none()
            {
                if !pool.has_healthy_tools_for_upstream(&upstream.name).await {
                    self.ensure_upstream_tool_runtime_ready(&upstream.name, owner, None)
                        .await?;
                }
                if let Some(tool) = pool
                    .healthy_tool_for_upstream(&upstream.name, &selector.tool_name)
                    .await
                {
                    matches.push((upstream.name.clone(), tool));
                }
            } else if loading {
                return Err(ToolError::Sdk {
                    sdk_kind: "upstream_connect_error".to_string(),
                    message: format!(
                        "tool `{}` was not found on the servers that are ready, and others are still connecting",
                        selector.display_name()
                    ),
                });
            }
        }

        // Shared upstreams in alphabetical order, then the caller's own: the
        // order in which tools/list picks one row for a name.
        let listed = matches
            .iter()
            .position(|(_, tool)| may_use(&tool.tool))
            .unwrap_or_default();
        matches
            .into_iter()
            .nth(listed)
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "unknown_tool".to_string(),
                message: format!("unknown tool `{}`", selector.display_name()),
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolExecuteSelector {
    upstream: Option<String>,
    tool_name: String,
}

impl ToolExecuteSelector {
    /// Parse a tool selector of the form `[<upstream>::]<tool>` or a bare tool
    /// name. When an explicit `upstream` hint is provided it takes precedence
    /// over an embedded `<upstream>::` prefix in `name`.
    ///
    /// The `<upstream>::<tool>` splitting is delegated to
    /// [`split_namespaced_id`] (from `labby-codemode`) so the two callers
    /// share one implementation.
    fn parse(name: &str, upstream: Option<&str>) -> Result<Self, ToolError> {
        let explicit_upstream = upstream.map(str::trim).filter(|value| !value.is_empty());
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(ToolError::Sdk {
                sdk_kind: "invalid_param".to_string(),
                message: "tool name must not be empty".to_string(),
            });
        }

        if let Some(upstream_name) = explicit_upstream {
            let tool_name = trimmed_name
                .strip_prefix(upstream_name)
                .and_then(|rest| rest.strip_prefix("::"))
                .unwrap_or(trimmed_name)
                .trim();
            if tool_name.is_empty() {
                return Err(ToolError::Sdk {
                    sdk_kind: "invalid_param".to_string(),
                    message: "tool name must not be empty".to_string(),
                });
            }
            return Ok(Self {
                upstream: Some(upstream_name.to_string()),
                tool_name: tool_name.to_string(),
            });
        }

        // Use the shared `<upstream>::<tool>` splitter from `code_mode::types`
        // instead of an inline `split_once("..")` so the two implementations
        // stay in sync (e.g. both reject `a::b::c` and empty segments).
        if trimmed_name.contains("::") {
            return match split_namespaced_id(trimmed_name) {
                Some((upstream_name, tool_name)) => Ok(Self {
                    upstream: Some(upstream_name.to_string()),
                    tool_name: tool_name.to_string(),
                }),
                None => Err(ToolError::Sdk {
                    sdk_kind: "invalid_param".to_string(),
                    message: "qualified tool names must use `<upstream>::<tool>`".to_string(),
                }),
            };
        }

        Ok(Self {
            upstream: None,
            tool_name: trimmed_name.to_string(),
        })
    }

    fn display_name(&self) -> String {
        match &self.upstream {
            Some(upstream) => format!("{upstream}::{}", self.tool_name),
            None => self.tool_name.clone(),
        }
    }
}

/// Returns `true` when `priority` makes an upstream eligible for tool
/// resolution.
///
/// A non-positive priority (`<= 0.0`) is the conventional way to disable an
/// upstream without removing it from the config. The named predicate makes the
/// intent explicit at every check site and avoids the subtle risk of a
/// misread `> 0.0` / `<= 0.0` comparison.
#[inline]
fn is_routable(priority: f32) -> bool {
    priority > 0.0
}
