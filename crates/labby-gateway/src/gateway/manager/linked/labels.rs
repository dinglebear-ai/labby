//! What labels need to know about a call to a linked Labby: other names of the
//! tool, and what code that runs over there can use.

use std::collections::BTreeSet;

use rmcp::model::Tool;
use serde_json::json;

use super::view::LinkedView;
use super::{GatewayManager, RESOLVE_WAIT};
use crate::gateway::code_mode::native::NATIVE_NAMESPACE;
use crate::labels::{CalledTool, LabelRules, UNDO_SCHEME, Undo, UndoLabel, undo_label};
use crate::upstream::pool::linked::{CODE_MODE_TOOL, LinkedLookup, is_linked_tool};
use labby_codemode::labels::LabelSource;

/// Whether the tool that a linked Labby takes as NAME runs code there that can
/// call other tools.
fn runs_code(name: &str) -> bool {
    let (namespace, tool) = name.rsplit_once("::").unwrap_or(("", name));
    let own = namespace.is_empty() || namespace.rsplit('.').next() == Some(NATIVE_NAMESPACE);
    matches!(tool, CODE_MODE_TOOL | "codemode_ui") || (own && tool == "snippets")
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
    /// that TOOL then has over there to CALLED.
    pub(crate) async fn name_linked_copy(
        &self,
        called: &mut CalledTool,
        tool: &Tool,
        subject: Option<&str>,
    ) {
        if is_linked_tool(tool) {
            return;
        }
        let view = Box::pin(self.one_link(&called.server, subject, false)).await;
        for namespace in &view.namespaces {
            if namespace.tools().any(|(name, _)| *name == tool.name) {
                called.also(&namespace.remote, &tool.name);
            }
        }
    }

    /// Code that TOOL of LINK runs can call tools without this Labby seeing it.
    /// The label of one that cannot be undone then counts for the whole call.
    pub(crate) async fn code_reaches(
        &self,
        rules: &LabelRules,
        link: &str,
        tool: &Tool,
        subject: Option<&str>,
    ) -> Option<UndoLabel> {
        if !runs_code(&tool.name) {
            return None;
        }
        let view = Box::pin(self.one_link(link, subject, true)).await;
        let (_, state) = view.links.get(link)?;
        for namespace in &view.namespaces {
            for (name, linked) in namespace.tools() {
                let shown = format!("{}::{name}", namespace.name);
                let called = CalledTool::new(link, &shown, &linked.tool.tool.name);
                if let Some(label) = undo_label(rules, &called, &linked.tool.tool)
                    && label.undo == Undo::Impossible
                {
                    return Some(UndoLabel {
                        reaches: Some(shown),
                        ..label
                    });
                }
            }
        }
        // Its list is missing or not complete yet, so nobody can say.
        (state.labby && (state.catalog.is_none() || state.partial)).then(|| UndoLabel {
            undo: Undo::Impossible,
            scheme: UNDO_SCHEME,
            value: json!({"undo": "impossible"}),
            source: LabelSource::Labby,
            reaches: Some(format!("tools of {link} that this Labby could not list")),
        })
    }
}
