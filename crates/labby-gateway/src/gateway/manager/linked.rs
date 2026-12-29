//! Tools and snippets behind linked Labbys, for one caller.
//!
//! `upstream/pool/linked.rs` keeps what each linked Labby lists;
//! `gateway/linked_names.rs` names it. This module joins the two: which rows a
//! run may see, what a name resolves to, and what this Labby lists in turn to a
//! Labby that links to it.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use labby_codemode::{CodeModeCaller, ToolScope};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::UpstreamConfig;

use super::GatewayManager;
use crate::gateway::code_mode::code_mode_host::oauth_subject;
use crate::gateway::linked_names::public_names;
use crate::upstream::pool::linked::LinkedLookup;
use crate::upstream::types::{UpstreamRuntimeOwner, UpstreamTool};

/// What this Labby lists to one that links to it.
mod list;
mod snippets;
mod view;

pub(crate) use snippets::{snippet_call_link, snippet_code};
use view::{LinkedNamespace, LinkedView};

/// How long discovery waits for the first list of a linked Labby.
const DISCOVERY_WAIT: Duration = Duration::from_secs(5);
/// The same while answering another Labby. Two Labbys linked to each other
/// would otherwise wait for one another.
const RELAYED_WAIT: Duration = Duration::from_millis(750);
/// How long a call waits for a list before it says a name is unknown.
const RESOLVE_WAIT: Duration = Duration::from_secs(10);

/// A tool behind a linked Labby, resolved for a call.
pub(crate) struct LinkedTarget {
    pub(crate) link: String,
    /// The descriptor under the name the link takes it by.
    pub(crate) tool: UpstreamTool,
    /// `<namespace>::<tool>` as this Labby shows it.
    pub(crate) id: String,
}

/// ERROR about a call sent as SENT, told about SHOWN, the id the caller used.
pub(crate) fn with_shown_id(error: ToolError, sent: &str, shown: &str) -> ToolError {
    if sent == shown {
        return error;
    }
    match error {
        ToolError::Sdk { sdk_kind, message } => ToolError::Sdk {
            sdk_kind,
            message: message.replace(sent, shown),
        },
        ToolError::Contract { kind, mut payload } => {
            payload.message = payload.message.replace(sent, shown);
            for value in payload.extra.values_mut() {
                if let serde_json::Value::String(text) = value {
                    *text = text.replace(sent, shown);
                }
            }
            ToolError::Contract { kind, payload }
        }
        other => other,
    }
}

impl GatewayManager {
    /// Links that SCOPE lets a run use.
    pub(crate) async fn scope_links(&self, scope: &ToolScope) -> Option<BTreeSet<String>> {
        if !scope.omits_admin_namespaces() {
            return scope.link_namespaces().cloned();
        }
        let (mut names, _) = self.upstreams_by_audience().await;
        if let Some(allowed) = scope.link_namespaces() {
            names.retain(|name| allowed.contains(name));
        }
        Some(names)
    }

    /// What is behind the linked Labbys among ALLOWED (all of them when
    /// `None`), as SUBJECT sees it. Upstreams in CONNECT are connected for
    /// this; others are asked only over an open connection.
    async fn linked_view(
        &self,
        allowed: Option<&BTreeSet<String>>,
        subject: Option<&str>,
        lookup: LinkedLookup,
        connect: &BTreeSet<String>,
    ) -> LinkedView {
        let (cfg, pool) = self.published_config_and_pool().await;
        let Some(pool) = pool else {
            return LinkedView::default();
        };
        let configured = cfg
            .upstream
            .iter()
            .map(|upstream| upstream.name.clone())
            .collect::<Vec<_>>();
        let states = futures::future::join_all(
            cfg.upstream
                .into_iter()
                .filter(|upstream| upstream.enabled && upstream.priority > 0.0)
                .map(|upstream| {
                    let pool = &pool;
                    async move {
                        let lookup = match lookup {
                            LinkedLookup::Connected(wait) if connect.contains(&upstream.name) => {
                                LinkedLookup::Connect(wait)
                            }
                            // Never open a connection only to learn that the
                            // server behind it is not a Labby.
                            LinkedLookup::Refresh(wait)
                                if !connect.contains(&upstream.name)
                                    && !pool.knows_linked(&upstream, subject) =>
                            {
                                LinkedLookup::Connected(wait)
                            }
                            lookup => lookup,
                        };
                        let state = pool.linked_catalog(&upstream, subject, lookup).await;
                        (upstream, state)
                    }
                }),
        )
        .await;
        // Names are worked out over every link, so what a name means does not
        // depend on who asks. Then only the caller's own links are kept.
        let known = states
            .iter()
            .filter_map(|(upstream, state)| {
                let catalog = state.catalog.as_ref()?;
                Some((
                    upstream.name.clone(),
                    catalog.namespaces.keys().cloned().collect(),
                ))
            })
            .collect();
        let names = public_names(configured.iter().map(String::as_str), &known);
        let links = states
            .into_iter()
            .filter(|(upstream, _)| allowed.is_none_or(|allowed| allowed.contains(&upstream.name)))
            .map(|(upstream, state)| (upstream.name.clone(), (upstream, state)))
            .collect::<BTreeMap<_, _>>();
        let namespaces = names
            .into_iter()
            .filter_map(|((link, remote), name)| {
                let catalog = links.get(&link)?.1.catalog.clone()?;
                Some(LinkedNamespace {
                    name,
                    link,
                    remote,
                    catalog,
                })
            })
            .collect();
        LinkedView { links, namespaces }
    }

    /// What discovery shows of the linked Labbys. TOOLS is the caller's own
    /// catalog so far, which can come from a cache while the connection is
    /// closed. A link in it is connected for this: an upstream with a
    /// `codemode` tool is most likely a Labby.
    pub(crate) async fn linked_discovery(
        &self,
        scope: &ToolScope,
        subject: Option<&str>,
        tools: &[UpstreamTool],
    ) -> LinkedView {
        let connect = tools
            .iter()
            .filter(|tool| tool.tool.name.as_ref() == crate::upstream::pool::linked::CODE_MODE_TOOL)
            .map(|tool| tool.upstream_name.to_string())
            .collect();
        let allowed = self.scope_links(scope).await;
        self.linked_view(
            allowed.as_ref(),
            subject,
            LinkedLookup::Connected(DISCOVERY_WAIT),
            &connect,
        )
        .await
    }

    /// Tell SCOPE what is behind the links it names. Only a scope with a
    /// namespace filter needs this; any other lets every name through.
    pub async fn bind_linked_namespaces(
        &self,
        scope: ToolScope,
        subject: Option<&str>,
    ) -> ToolScope {
        if scope.allowed_namespaces().is_none() {
            return scope;
        }
        let allowed = self.scope_links(&scope).await;
        let linked = self
            .linked_view(
                allowed.as_ref(),
                subject,
                LinkedLookup::Connected(DISCOVERY_WAIT),
                &BTreeSet::new(),
            )
            .await
            .namespaces
            .into_iter()
            .map(|namespace| (namespace.name, namespace.link))
            .collect();
        scope.with_linked_namespaces(linked)
    }

    /// Resolve only the requested namespaces, without opening transports or
    /// returning upstream config. The link is a route hint, never a new grant.
    pub async fn preview_loadout(
        &self,
        value: serde_json::Value,
        subject: Option<&str>,
    ) -> Result<serde_json::Value, ToolError> {
        let invalid = |message: &str| ToolError::InvalidParam {
            param: "loadout".into(),
            message: message.into(),
        };
        let file: labby_runtime::gateway_config::LoadoutFile = serde_json::from_value(value)
            .map_err(|_| invalid("invalid loadout file or unsupported page content"))?;
        file.validate().map_err(invalid)?;
        let links = self
            .linked_view(
                None,
                subject,
                LinkedLookup::Connected(DISCOVERY_WAIT),
                &BTreeSet::new(),
            )
            .await;
        let cfg = self.config.read().await;
        let mut local = Vec::new();
        let mut linked = BTreeMap::new();
        let mut missing = Vec::new();
        for server in &file.app.servers {
            let id = &server.id;
            if let Some(upstream) = cfg.upstream.iter().find(|u| u.name == *id) {
                if !upstream.enabled || upstream.priority <= 0.0 {
                    return Err(invalid(&format!(
                        "server {id} is disabled; enable it before opening"
                    )));
                }
                local.push(id);
            } else if let Some(namespace) = links.find(id)? {
                if !links.listed(&namespace.link, &BTreeSet::new()) {
                    return Err(invalid(&format!("link for {id} is unavailable")));
                }
                linked.insert(id, &namespace.link);
            } else if links.namespaces.iter().any(|ns| ns.remote == *id) || links.incomplete() {
                return Err(invalid("linked server list is incomplete or ambiguous"));
            } else {
                missing.push(id);
            }
        }
        Ok(serde_json::json!({"file":file,"local":local,"linked":linked,"missing":missing}))
    }

    /// Names of the namespaces behind the links among ALLOWED.
    pub async fn linked_namespace_names(
        &self,
        allowed: Option<&BTreeSet<String>>,
        subject: Option<&str>,
    ) -> BTreeSet<String> {
        self.linked_view(
            allowed,
            subject,
            LinkedLookup::Connected(DISCOVERY_WAIT),
            &BTreeSet::new(),
        )
        .await
        .names()
    }

    /// Resolve `<namespace>::<tool>` among what is behind the links in ALLOWED.
    /// `Ok(Err(view))` when no link has such a namespace.
    async fn resolve_linked(
        &self,
        namespace: &str,
        tool: &str,
        allowed: Option<&BTreeSet<String>>,
        subject: Option<&str>,
    ) -> Result<Result<LinkedTarget, LinkedView>, ToolError> {
        let mut lookup = LinkedLookup::Connected(RESOLVE_WAIT);
        loop {
            let view = self
                .linked_view(allowed, subject, lookup, &BTreeSet::new())
                .await;
            let found = view.find(namespace)?;
            if let Some(found) = found
                && let Some((_, linked)) = found.tools().find(|(name, _)| name.as_str() == tool)
            {
                return Ok(Ok(LinkedTarget {
                    link: found.link.clone(),
                    tool: linked.tool.clone(),
                    id: labby_codemode::namespaced_tool_id(&found.name, tool),
                }));
            }
            // The list may be older than the tool: ask once more before saying
            // no. The pool turns this into nothing for a list just fetched.
            if matches!(lookup, LinkedLookup::Connected(_)) {
                lookup = LinkedLookup::Refresh(RESOLVE_WAIT);
                continue;
            }
            let Some(found) = found else {
                return Ok(Err(view));
            };
            let id = labby_codemode::namespaced_tool_id(&found.name, tool);
            return Err(match view.failure(&found.link) {
                Some(failure) => ToolError::Sdk {
                    sdk_kind: "upstream_error".to_string(),
                    message: format!(
                        "`{id}` is behind the linked Labby `{}`, which could not be asked for it: {failure}",
                        found.link
                    ),
                },
                None => ToolError::Sdk {
                    sdk_kind: "unknown_tool".to_string(),
                    message: format!(
                        "upstream tool `{id}` was not found. `{}` is behind the linked Labby `{}`; use codemode.search() to find a valid `upstream::tool` id.",
                        found.name, found.link
                    ),
                },
            });
        }
    }

    /// The tool behind a linked Labby that a Code Mode call names. NOT_LOCAL is
    /// why the name is no configured upstream's; it is the answer, with the
    /// linked names added, when no link has it either.
    pub(crate) async fn resolve_linked_call(
        &self,
        namespace: &str,
        tool: &str,
        caller: &CodeModeCaller,
        scope: &ToolScope,
        not_local: ToolError,
    ) -> Result<LinkedTarget, ToolError> {
        if not_local.kind() != "unknown_upstream" {
            return Err(not_local);
        }
        let allowed = self.scope_links(scope).await;
        match self
            .resolve_linked(namespace, tool, allowed.as_ref(), oauth_subject(caller))
            .await?
        {
            Ok(target) => {
                let name = target.id.split("::").next().unwrap_or(namespace);
                if scope.allows(name, tool) || scope.allows(namespace, tool) {
                    Ok(target)
                } else {
                    Err(not_local)
                }
            }
            Err(view) if scope.allowed_namespaces().is_none() && !view.namespaces.is_empty() => {
                let names = view
                    .names()
                    .into_iter()
                    .chain(self.canonical_code_mode_names(scope).await)
                    .collect();
                Err(ToolError::Sdk {
                    sdk_kind: "unknown_upstream".to_string(),
                    message: format!(
                        "Code Mode upstream `{}` is not available to this caller. {} Use codemode.search() to find a valid `upstream::tool` id.",
                        labby_codemode::display_name(namespace),
                        labby_codemode::unknown_namespace_guidance(namespace, &names)
                    ),
                })
            }
            Err(_) => Err(not_local),
        }
    }

    /// The tool that a linked Labby's marked `tools/call` names, with the
    /// upstream to send it to. The name is one this Labby listed to it: a
    /// configured upstream's or one behind a further link. SCOPE and SUBJECT are
    /// the caller's own reach here, as for a Code Mode call.
    pub async fn resolve_marked_tool(
        &self,
        id: &str,
        scope: &ToolScope,
        owner: Option<&UpstreamRuntimeOwner>,
        subject: Option<&str>,
    ) -> Result<(String, UpstreamTool), ToolError> {
        let unknown = || ToolError::Sdk {
            sdk_kind: "unknown_tool".to_string(),
            message: format!(
                "upstream tool `{}` was not found",
                labby_codemode::display_name(id)
            ),
        };
        let (namespace, tool) = labby_codemode::split_namespaced_id(id).ok_or_else(unknown)?;
        match self.canonical_code_mode_upstream(namespace, scope).await {
            Ok(upstream) => {
                return self
                    .resolve_code_mode_upstream_tool(&upstream, tool, owner, subject)
                    .await
                    .map(|resolved| (upstream, resolved));
            }
            Err(error) if error.kind() != "unknown_upstream" => return Err(error),
            Err(_) => {}
        }
        let allowed = self.scope_links(scope).await;
        match self
            .resolve_linked(namespace, tool, allowed.as_ref(), subject)
            .await?
        {
            Ok(target) => Ok((target.link, target.tool)),
            Err(_) => Err(unknown()),
        }
    }

    /// Tools behind CONFIG that a widget it served may call back, by the bare
    /// name the widget knows, each with the other tools of its server.
    pub(super) async fn linked_callback_tools(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
        tool: &str,
    ) -> Vec<(UpstreamTool, Vec<UpstreamTool>)> {
        let Some(pool) = self.current_pool().await else {
            return Vec::new();
        };
        let state = pool
            .linked_catalog(config, subject, LinkedLookup::Connected(RELAYED_WAIT))
            .await;
        state
            .catalog
            .iter()
            .flat_map(|catalog| catalog.namespaces.values())
            .filter_map(|tools| {
                let candidate = tools.get(tool)?.tool.clone();
                Some((
                    candidate,
                    tools.values().map(|linked| linked.tool.clone()).collect(),
                ))
            })
            .collect()
    }

    /// The link and name there of namespace NAME, when it is one behind a
    /// linked Labby that this run may use.
    pub(crate) async fn linked_namespace(
        &self,
        name: &str,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Result<Option<(String, String)>, ToolError> {
        let allowed = self.scope_links(scope).await;
        let view = self
            .linked_view(
                allowed.as_ref(),
                oauth_subject(caller),
                LinkedLookup::Connected(DISCOVERY_WAIT),
                &BTreeSet::new(),
            )
            .await;
        Ok(view
            .find(name)?
            .map(|namespace| (namespace.link.clone(), namespace.remote.clone())))
    }

    /// The linked view used to answer another Labby.
    pub(super) async fn linked_view_for_relay(
        &self,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> LinkedView {
        let allowed = self.scope_links(scope).await;
        self.linked_view(
            allowed.as_ref(),
            oauth_subject(caller),
            LinkedLookup::Connected(RELAYED_WAIT),
            &BTreeSet::new(),
        )
        .await
    }
}
