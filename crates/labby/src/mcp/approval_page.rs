//! Labby's approval page (`/approve/`) for a Code Mode call that cannot be
//! undone, where the app cannot show the question. It shares the waiting
//! questions of Stash, so the same page and the same rules apply: only the
//! person in their own browser answers, once, within 15 minutes.

use std::fmt;
use std::sync::Arc;

use labby_auth::auth_context::AuthorizedClientId;
use labby_codemode::approval::{ApprovalPage, PageAnswer};
use labby_runtime::mcp_extensions::{McpExtension, enabled};
use rmcp::RoleServer;
use rmcp::service::RequestContext;
use serde_json::{Value, json};

use crate::file_stash::{Asked, FileStashRuntime, PrincipalId};
use crate::mcp::context::{auth_context_from_extensions, verified_identity_from_extensions};
use crate::mcp::server::LabMcpServer;

pub(crate) struct RunApprovalPage {
    runtime: Arc<FileStashRuntime>,
    base: String,
    person: PrincipalId,
    /// Who calls, and by which route: a yes is for this caller alone.
    caller: Value,
}

impl fmt::Debug for RunApprovalPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunApprovalPage").finish_non_exhaustive()
    }
}

impl RunApprovalPage {
    fn binding(&self, question: &str, call: &Value) -> Option<String> {
        labby_runtime::artifacts::canonical_json::digest(&json!({
            "for": "code_mode.undo", "caller": self.caller, "question": question, "call": call,
        }))
        .ok()
    }
}

impl ApprovalPage for RunApprovalPage {
    fn ask(&self, question: &str, call: &Value) -> PageAnswer {
        // Without a binding nothing could tell this call from another.
        let Some(binding) = self.binding(question, call) else {
            return PageAnswer::Declined;
        };
        match self
            .runtime
            .approvals()
            .ask(self.person.as_str(), &binding, question)
        {
            Asked::Approved => PageAnswer::Approved,
            Asked::Declined => PageAnswer::Declined,
            Asked::Full => PageAnswer::Full,
            Asked::Waiting { id, seconds } => PageAnswer::Waiting {
                address: format!("{}/approve/?id={id}", self.base),
                seconds,
            },
        }
    }

    fn answered(&self, question: &str, call: &Value) -> bool {
        self.binding(question, call).is_some_and(|binding| {
            self.runtime
                .approvals()
                .answered(self.person.as_str(), &binding)
        })
    }

    fn withdraw(&self, question: &str, call: &Value) {
        if let Some(binding) = self.binding(question, call) {
            self.runtime
                .approvals()
                .withdraw(self.person.as_str(), &binding);
        }
    }
}

impl LabMcpServer {
    /// The page for a run of this caller. `None` while labels are off, without
    /// `LABBY_PUBLIC_URL`, for a caller that is no person Labby knows, and for a
    /// run that came over a link: whoever signed the link in need not be the
    /// person who started the script.
    pub(crate) async fn run_approval_page(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Option<Arc<dyn ApprovalPage>> {
        if !enabled(McpExtension::Labels)
            || labby_gateway::upstream::pool::linked_wire::marked_hops(Some(&context.meta))
                .is_some()
        {
            return None;
        }
        let base = self.file_stash_runtime.public_url()?.to_owned();
        let identity = verified_identity_from_extensions(&context.extensions)?.clone();
        let person = self
            .access_runtime
            .resolve_file_stash_principal(identity)
            .await
            .ok()?;
        let auth = auth_context_from_extensions(&context.extensions);
        Some(Arc::new(RunApprovalPage {
            runtime: Arc::clone(&self.file_stash_runtime),
            base,
            person,
            caller: json!({
                "issuer": auth.map(|value| value.issuer.as_str()),
                "subject": auth.map(|value| value.sub.as_str()),
                "actor": auth.and_then(|value| value.actor_key.as_deref()),
                "app": context.extensions.get::<AuthorizedClientId>().map(|client| &*client.0),
                "scopes": auth.map(|value| value.scopes.as_slice()),
                "transport": self.transport_label,
                // Each HTTP request has its own, so it would never match again.
                "session": (self.transport_label != "http").then_some(self.relay_session_id),
                "route": format!("{:?}", self.route_scope),
            }),
        }))
    }
}

#[cfg(test)]
#[path = "approval_page_tests.rs"]
mod tests;
