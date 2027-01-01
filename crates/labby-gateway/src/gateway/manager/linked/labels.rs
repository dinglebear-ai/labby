//! What labels need to know about a call to a linked Labby: other names of the
//! tool, and what code that runs over there can use.

use std::collections::BTreeSet;
use std::time::Duration;

use rmcp::model::Tool;
use serde_json::{Map, Value, json};

use super::view::LinkedView;
use super::{GatewayManager, RESOLVE_WAIT};
use crate::gateway::code_mode::native::NATIVE_NAMESPACE;
use crate::labels::{
    CalledTool, LabelRules, Reach, UNDO_SCHEME, Undo, UndoLabel, snippet_action_runs_code,
    undo_label,
};
use crate::upstream::pool::linked::{CODE_MODE_TOOL, LinkedLookup, LinkedState, is_linked_tool};
use labby_codemode::labels::LabelSource;
use labby_runtime::gateway_config::UpstreamConfig;

/// The tools of a Labby that run code, under every name its own ones have.
pub(super) const CODE_TOOLS: [&str; 4] =
    [CODE_MODE_TOOL, "codemode_ui", "snippets", "labby::snippets"];

/// Whether a call of NAME on a linked Labby runs code there that can call other
/// tools. Without ARGUMENTS, whether some call of it can.
pub(crate) fn runs_code(name: &str, arguments: Option<&Map<String, Value>>) -> bool {
    let (namespace, tool) = name.rsplit_once("::").unwrap_or(("", name));
    let own = namespace.is_empty() || namespace.rsplit('.').next() == Some(NATIVE_NAMESPACE);
    let may = arguments.is_none_or(|arguments| {
        let action = arguments.get("action").and_then(Value::as_str);
        action.is_some_and(snippet_action_runs_code)
    });
    matches!(tool, CODE_MODE_TOOL | "codemode_ui") || (own && tool == "snippets" && may)
}

/// Whether the list of what is behind this linked Labby is missing or has gaps.
fn unknown(state: &LinkedState) -> bool {
    state.labby && (state.failure.is_some() || state.catalog.is_none() || state.partial)
}

/// The label of code that may call tools nobody could list.
fn unlisted() -> UndoLabel {
    UndoLabel {
        undo: Undo::Impossible,
        scheme: UNDO_SCHEME,
        value: json!({"undo": "impossible"}),
        source: LabelSource::Labby,
        reaches: Reach::Unlisted,
    }
}

fn impossible(rules: &LabelRules, called: &CalledTool, tool: &Tool) -> Option<UndoLabel> {
    undo_label(rules, called, tool)
        .filter(|label| label.undo == Undo::Impossible)
        .map(|label| UndoLabel {
            reaches: Reach::Tool(called.shown.clone()),
            ..label
        })
}

fn impossible_behind(rules: &LabelRules, view: &LinkedView) -> Option<UndoLabel> {
    view.namespaces.iter().find_map(|namespace| {
        namespace.tools().find_map(|(name, linked)| {
            let tool = &linked.tool.tool;
            let shown = format!("{}::{name}", namespace.name);
            impossible(
                rules,
                &CalledTool::new(&namespace.link, &shown, &tool.name),
                tool,
            )
        })
    })
}

impl GatewayManager {
    async fn one_link(&self, link: &str, subject: Option<&str>, connect: bool) -> LinkedView {
        let only = BTreeSet::from([link.to_owned()]);
        let connect = if connect {
            only.clone()
        } else {
            BTreeSet::new()
        };
        self.linked_view(
            Some(&only),
            Some(link),
            subject,
            LinkedLookup::Connected(RESOLVE_WAIT),
            &connect,
        )
        .await
    }

    pub(crate) async fn is_linked_labby(&self, name: &str, subject: Option<&str>) -> bool {
        let view = self.one_link(name, subject, false).await;
        view.links.get(name).is_some_and(|(_, state)| state.labby)
    }

    /// A linked Labby may list a tool behind it as its own too. Add the names
    /// that TOOL then has over there to CALLED. False means that the server is
    /// not connected, so whether it is a Labby shows only once it is.
    pub(crate) async fn name_linked_copy(
        &self,
        rules: &LabelRules,
        called: &mut CalledTool,
        tool: &Tool,
        subject: Option<&str>,
    ) -> bool {
        if is_linked_tool(tool) || !(rules.cover_any() || runs_code(&tool.name, None)) {
            return true;
        }
        // The call connects it anyway.
        let view = Box::pin(self.one_link(&called.server, subject, true)).await;
        called.unlisted = view
            .links
            .get(&called.server)
            .is_some_and(|(_, state)| unknown(state));
        for namespace in &view.namespaces {
            if namespace.tools().any(|(name, _)| *name == tool.name) {
                called.also(&namespace.remote, &tool.name);
            }
        }
        // Not shown here, but still one of its names.
        let catalog = view
            .links
            .get(&called.server)
            .and_then(|(_, state)| state.catalog.as_deref());
        for hidden in catalog.iter().flat_map(|catalog| &catalog.hidden) {
            if let Some((namespace, name)) = hidden.name.rsplit_once("::")
                && *name == *tool.name
            {
                called.also(namespace, name);
            }
        }
        view.links
            .get(&called.server)
            .is_none_or(|(_, state)| state.connected)
    }

    /// Code that TOOL of LINK runs can call tools without this Labby seeing it.
    /// The label of one that cannot be undone then counts for the whole call.
    pub(crate) async fn code_reaches(
        &self,
        rules: &LabelRules,
        link: &str,
        tool: &Tool,
        arguments: &Map<String, Value>,
        subject: Option<&str>,
    ) -> Option<UndoLabel> {
        if !runs_code(&tool.name, Some(arguments)) {
            return None;
        }
        let view = Box::pin(self.one_link(link, subject, true)).await;
        let (_, state) = view.links.get(link)?;
        let catalog = state.catalog.as_deref();
        let found = impossible_behind(rules, &view).or_else(|| {
            let hidden = catalog.map_or(&[][..], |catalog| &catalog.hidden);
            hidden.iter().find_map(|tool| {
                let shown = format!("{link}.{}", tool.name);
                impossible(rules, &CalledTool::new(link, &shown, &tool.name), tool)
            })
        });
        if found.is_some() {
            return found;
        }
        if unknown(state) || catalog.is_some_and(|catalog| !catalog.gaps.is_empty()) {
            return Some(unlisted());
        }
        if catalog.is_some_and(|catalog| catalog.leads_back) {
            return self.reaches_back(rules, subject).await;
        }
        None
    }

    /// The same for code on a Labby that links back to this one, where it can
    /// call what this Labby has.
    async fn reaches_back(&self, rules: &LabelRules, subject: Option<&str>) -> Option<UndoLabel> {
        // Also Labby's own services can be in the list.
        if let Some(label) = rules.first_irreversible() {
            return Some(label);
        }
        if let Some(pool) = self.current_pool().await {
            for tool in pool.healthy_tools().await {
                let server = tool.upstream_name.as_ref();
                let shown = format!("{server}::{}", tool.tool.name);
                let called = CalledTool::new(server, &shown, &tool.tool.name);
                let label = impossible(rules, &called, &tool.tool);
                if label.is_some() {
                    return label;
                }
            }
        }
        let lookup = LinkedLookup::Connected(Duration::ZERO);
        let view = Box::pin(self.linked_view(None, None, subject, lookup, &BTreeSet::new())).await;
        if let Some(label) = impossible_behind(rules, &view) {
            return Some(label);
        }
        // Another person's sign-in can show other tools, and a server that is
        // down shows none, but can be back before that code calls it.
        if view.links.values().any(|(_, state)| unknown(state)) {
            return Some(unlisted());
        }
        let (config, pool) = self.published_config_and_pool().await;
        let pool = pool?;
        let usable = |upstream: &&UpstreamConfig| upstream.enabled && upstream.priority > 0.0;
        for upstream in config.upstream.iter().filter(usable) {
            if upstream.oauth.is_some() || !pool.lists_tools(&upstream.name).await {
                return Some(unlisted());
            }
        }
        None
    }
}
