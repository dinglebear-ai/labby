//! Running a snippet that is saved on a linked Labby.

use std::collections::BTreeSet;

use labby_codemode::{CodeModeCaller, CodeModeSurface, ToolCallOutcome, ToolScope};
use labby_runtime::error::ToolError;

use super::{GatewayManager, RESOLVE_WAIT};
use crate::gateway::code_mode::code_mode_host::oauth_subject;
use crate::gateway::linked_names::qualified;
use crate::upstream::pool::linked::LinkedLookup;

/// Namespace of a link's saved snippets in the ids of the calls that run them.
/// No linked namespace can start with `__`.
const SNIPPETS: &str = "__snippets";

/// A snippet behind a linked Labby, resolved for a run.
pub(crate) struct LinkedSnippetTarget {
    pub(crate) link: String,
    /// Its name there.
    pub(crate) name: String,
    /// Response budget to ask for, when the linked Labby takes one.
    pub(crate) response_bytes: Option<u64>,
}

/// `tool` part of the id of a call that runs a linked snippet, and its
/// namespace. The runner calls it like a tool, so its own limits apply.
fn snippet_call_id(link: &str, name: &str) -> String {
    labby_codemode::namespaced_tool_id(&qualified(link, SNIPPETS), name)
}

/// The link whose snippets NAMESPACE stands for.
pub(crate) fn snippet_call_link(namespace: &str) -> Option<&str> {
    namespace.strip_suffix(SNIPPETS)?.strip_suffix('.')
}

/// Code that runs snippet NAME, which is saved on LINK, over there.
pub(crate) fn snippet_code(target: &LinkedSnippetTarget) -> String {
    let id = serde_json::Value::String(snippet_call_id(&target.link, &target.name));
    format!("async (input) => await callTool({id}, input ?? {{}})")
}

impl GatewayManager {
    /// The snippet NAME behind the linked Labbys, for a run that has no such
    /// snippet here.
    pub(crate) async fn resolve_linked_snippet(
        &self,
        name: &str,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Result<Option<LinkedSnippetTarget>, ToolError> {
        let allowed = self.scope_links(scope).await;
        let link = self.named_link(name).await;
        for lookup in [
            LinkedLookup::Connected(RESOLVE_WAIT),
            LinkedLookup::Refresh(RESOLVE_WAIT),
        ] {
            let mut found = self
                .linked_view(
                    allowed.as_ref(),
                    link.as_deref(),
                    oauth_subject(caller),
                    lookup,
                    &BTreeSet::new(),
                )
                .await
                .snippet(name);
            if found.len() > 1 {
                let names = found
                    .iter()
                    .map(|target| qualified(&target.link, &target.name))
                    .collect::<Vec<_>>();
                return Err(ToolError::Sdk {
                    sdk_kind: "invalid_param".to_string(),
                    message: format!(
                        "snippet `{name}` is saved on more than one linked Labby. Run one of: {}",
                        labby_codemode::backtick_list(names.iter().map(String::as_str))
                    ),
                });
            }
            if let Some(target) = found.pop() {
                return Ok(Some(target));
            }
        }
        Ok(None)
    }

    /// The caller's own reach over one link, for a call that runs a snippet
    /// there. `None` when it has none.
    pub(crate) async fn linked_snippet_call(
        &self,
        link: &str,
        name: &str,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Option<LinkedSnippetTarget> {
        let allowed = self.scope_links(scope).await;
        self.linked_view(
            allowed.as_ref(),
            Some(link),
            oauth_subject(caller),
            LinkedLookup::Connected(RESOLVE_WAIT),
            &BTreeSet::new(),
        )
        .await
        .snippet(&qualified(link, name))
        .into_iter()
        .find(|target| target.link == link)
    }

    /// Run snippet NAME, saved on LINK, over there with PARAMS as its input.
    /// It runs through the link's own `codemode`, so it uses the tools the
    /// caller has there.
    pub(crate) async fn call_linked_snippet(
        &self,
        link: &str,
        name: &str,
        params: serde_json::Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: &labby_codemode::ExecCtx,
        again: bool,
    ) -> Result<ToolCallOutcome, ToolError> {
        let shown = snippet_call_id(link, name);
        if !caller.can_use_snippets()
            || scope.is_read_only()
            || (scope.is_scoped() && !matches!(caller, CodeModeCaller::TrustedLocal))
        {
            return Err(ToolError::Forbidden {
                message: format!("`{shown}` needs a run that may use saved snippets"),
                required_scopes: vec!["lab".to_string(), "lab:admin".to_string()],
            });
        }
        let Some(target) = self.linked_snippet_call(link, name, caller, scope).await else {
            return Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("snippet `{name}` was not found on the linked Labby `{link}`"),
            });
        };
        let code = format!(
            "async () => await codemode.run({}, {params})",
            serde_json::Value::String(target.name)
        );
        let mut outcome = self
            .run_code_on_link(
                &target.link,
                code,
                target.response_bytes,
                caller,
                surface,
                scope,
                ctx,
                again,
            )
            .await?;
        // `codemode` answers with an envelope; the snippet's value is inside.
        if let Some(envelope) = outcome
            .full_result
            .as_ref()
            .and_then(|result| result.pointer("/content/0/text")?.as_str())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        {
            outcome.value = envelope.get("result").cloned().unwrap_or_default();
        }
        outcome.full_result = None;
        Ok(outcome)
    }
}
